//! Codex (`codex-acp`).
//!
//! - `initialize` lists `api-key` always, `chat-gpt` unless `NO_BROWSER` is set, and
//!   `chat-gpt-device-code` only when the client advertises URL elicitation
//!   ([`ClientOptions::with_elicitation_url`](crate::client::ClientOptions::with_elicitation_url)).
//!   `gateway` isn't offered.
//! - **The device code** (preferred): the adapter sends `elicitation/create` (mode `url`) with
//!   `https://auth.openai.com/codex/device` and the one-time code in its message, which the
//!   client shows as an [`AuthEvent::DeviceCode`]. Declining ends `authenticate` with "Sign-in did
//!   not complete".
//! - **The browser login** opens the default browser itself and waits for the callback on
//!   `127.0.0.1:1455`, a fixed port another Codex sign-in (the Codex CLI's own, say) may hold
//!   ([`classify_error`] says so). Bruk may never see its URL, so the module shows
//!   [`sign_in_status`] while it waits; Cancel and the timeout send `$/cancel_request`, which
//!   stops the login and frees the port.
//! - **An API key** goes in `authenticate`'s `_meta["api-key"].apiKey` ([`sign_in_options`]).
//! - **The user's own login**: when the user's Codex keeps its login in a file, `auth.json` in
//!   their `CODEX_HOME` or `~/.codex` ([`user_auth_files`], [`find_user_auth_file`]), Bruk links
//!   it into its private `CODEX_HOME`, never copying it ([`link_user_login`]), and records that
//!   the private home's login came from there. The private config keeps a linked login in the file
//!   store (`cli_auth_credentials_store = "file"`): Codex 0.172 saves refreshed tokens by renaming
//!   a new file over the one the link points to, so the link survives and both sides keep sharing
//!   one file, while the keyring store would delete the link. A login the user's Codex keeps in the
//!   keyring is stored under the name of their own `CODEX_HOME`, which the private home can't see,
//!   so it isn't used. Codex's `logout` also revokes the tokens with OpenAI, which would sign
//!   the user out of their own Codex, so signing out of the user's login only removes it from the
//!   private home ([`sign_out`]) and Bruk doesn't link it again until it's chosen with
//!   [`USER_LOGIN`]. That holds after Codex has saved refreshed tokens by renaming a new file over
//!   the link ([`PrivateLogin::ReplacedLink`]), and for any file holding the user's tokens
//!   ([`holds_user_login`]). Before Codex signs in inside the private home, the link goes
//!   ([`prepare_private_sign_in`]): a new login would otherwise be written through it into the
//!   user's file. Codex reads the login when it starts, so start a new connection after linking
//!   or unlinking.
//! - **Sign-in errors** ([`classify_error`]): a sign-in that fails answers `authenticate` with
//!   `-32000` ("Sign-in did not complete"), which is a failed sign-in, not a sign-out. With revoked
//!   or expired tokens, opening a session answers `-32603`: codex-acp logs Codex out (which
//!   revokes the tokens and removes a linked login from the private home) and says so
//!   ([`LOGGED_OUT`]), which is a sign-out.
//! - **A linked login found dead** ([`classify_linked_error`]): the user's file still holds the
//!   tokens codex-acp revoked, and linking it again would only fail the same way, while
//!   codex-acp's status, which goes over the network, may still call it signed in. So Bruk records
//!   which login it was, by a hash of its refresh token ([`record_dead_user_login`]), and doesn't
//!   link that file again until its refresh token changes: once the user signs their own Codex in
//!   again (`codex login`), the next start links the new login by itself
//!   ([`dead_user_login_reason`] says so). Codex's "cloud requirements" error ends in the same
//!   "Please log out and sign in again", on which codex-acp revokes a login that worked; it's
//!   recorded the same way, since its tokens are revoked by then.

use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
};

use factory_module_api::{
    agent::{AgentError, AuthEvent, AuthMethod, AuthMethodKind, AuthStatus, SignInRequest},
    secret::SecretString,
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::client::{
    AcpAuthStatus, AgentInfo, ErrorContext, RpcError, SignInOptions, UrlOpening, url_events,
};

/// ChatGPT with a one-time code, entered at OpenAI's device page.
pub const DEVICE_CODE: &str = "chat-gpt-device-code";
/// ChatGPT in the browser, which the adapter opens itself.
pub const BROWSER_LOGIN: &str = "chat-gpt";
/// An OpenAI API key.
pub const API_KEY: &str = "api-key";
/// A gateway login, offered only to clients that ask for it. Not offered.
pub const GATEWAY: &str = "gateway";
/// Not one of Codex's methods but Bruk's: link the user's own Codex login into the private home.
pub const USER_LOGIN: &str = "bruk-codex-user-login";

/// The port Codex's browser login waits on for its callback.
pub const BROWSER_LOGIN_PORT: u16 = 1455;

/// The file Codex keeps its login in, in `CODEX_HOME`.
pub const AUTH_FILE: &str = "auth.json";

/// Left in the private home when the user signs out of a linked login, so it isn't linked again.
const UNLINKED_MARKER: &str = ".bruk-user-login-unlinked";

/// Left in the private home once Bruk has linked the user's login there, so a file that later
/// takes the link's place is still known to be theirs. Only a sign-in of Bruk's own removes it.
const SOURCE_MARKER: &str = ".bruk-user-login-linked";

/// Left in the private home when a session finds the user's linked login dead (codex-acp logged
/// Codex out of it), holding that login's fingerprint ([`login_fingerprint`]), so the same login
/// isn't linked again. A login with another refresh token takes its place.
const DEAD_MARKER: &str = ".bruk-user-login-dead";

/// How Bruk draws one of Codex's methods (or [`USER_LOGIN`]); `None` for one it doesn't offer.
pub fn method_kind(method_id: &str) -> Option<AuthMethodKind> {
    match method_id {
        DEVICE_CODE => Some(AuthMethodKind::DeviceCode),
        BROWSER_LOGIN => Some(AuthMethodKind::BrowserOAuth),
        API_KEY => Some(AuthMethodKind::ApiKey),
        USER_LOGIN => Some(AuthMethodKind::Other),
        _ => None,
    }
}

/// The methods to offer: the user's own Codex login first when `user_auth_file` has one to
/// link, then the device code (nothing has to listen on a fixed port), the browser and an API key.
pub fn methods(info: &AgentInfo, user_auth_file: Option<&Path>) -> Vec<AuthMethod> {
    let mut methods = Vec::new();
    if let Some(file) = user_auth_file.filter(|file| file.is_file()) {
        methods.push(user_login_method(file));
    }
    methods.extend(super::offered_methods(
        info,
        &[DEVICE_CODE, BROWSER_LOGIN, API_KEY],
        method_kind,
    ));
    methods
}

/// [`USER_LOGIN`], linking `user_auth_file`, for the settings page.
pub fn user_login_method(user_auth_file: &Path) -> AuthMethod {
    AuthMethod::new(USER_LOGIN, "Use your Codex login", AuthMethodKind::Other).with_description(
        format!(
            "Links {} into Bruk's Codex folder instead of copying it. Signing out here only removes the link, and leaves you signed in to Codex.",
            user_auth_file.display()
        ),
    )
}

/// How to sign in with one of Codex's methods: an API key goes in `_meta`, and every method
/// gives up after the request's timeout.
pub fn sign_in_options(request: &SignInRequest) -> Result<SignInOptions, AgentError> {
    let options = SignInOptions::new(Some(request.timeout()));
    if request.method_id != API_KEY {
        return Ok(options);
    }
    let key = request
        .secret_input
        .as_ref()
        .filter(|key| !key.expose().trim().is_empty())
        .ok_or_else(|| AgentError::other("Enter an OpenAI API key to sign in with one."))?;
    Ok(options.with_meta(api_key_meta(key)))
}

/// `_meta` for signing in with an API key.
pub fn api_key_meta(key: &SecretString) -> Map<String, Value> {
    let mut meta = Map::new();
    meta.insert(
        "api-key".to_owned(),
        json!({ "apiKey": key.expose().trim() }),
    );
    meta
}

/// What to show for a line Codex prints while signing in: the browser login's URLs, which the
/// adapter has opened already. The device code's page comes by elicitation, so nothing else is
/// shown.
pub fn sign_in_output_events(method_id: &str, line: &str) -> Vec<AuthEvent> {
    match method_id {
        BROWSER_LOGIN => url_events(line, UrlOpening::AlreadyOpened),
        _ => Vec::new(),
    }
}

/// What to show while a method starts, before Codex says anything itself.
pub fn sign_in_status(method_id: &str) -> Option<AuthEvent> {
    let message = match method_id {
        BROWSER_LOGIN => "Codex opened your browser. Finish signing in to ChatGPT there.",
        DEVICE_CODE => "Asking OpenAI for a sign-in code…",
        _ => return None,
    };
    Some(AuthEvent::Status {
        message: message.to_owned(),
    })
}

/// What codex-acp adds to Codex's error when it has logged Codex out because its tokens no longer
/// work (Codex's own says "…Please log out and sign in again."), as codex-acp 2.13.0 words it
/// (2.12.1 the same). It comes as the `data` of a `-32603` "Internal error".
pub const LOGGED_OUT: &str = "You have been logged out. Please try again.";

/// The `message` an `authenticate` that didn't sign in ends with (`-32000`), after ACP's
/// "Authentication required: ".
pub const SIGN_IN_DID_NOT_COMPLETE: &str = "Sign-in did not complete";

/// Corrects what Bruk makes of Codex's errors, for
/// [`AcpAdapter::classify_error`](crate::client::AcpAdapter::classify_error):
///
/// - a failed sign-in: `authenticate` answers `-32000` when the sign-in didn't complete, which
///   is a failed sign-in rather than a sign-out, and its browser login couldn't listen on
///   [`BROWSER_LOGIN_PORT`] because another sign-in holds it;
/// - a sign-out despite another code: a session codex-acp answers with [`LOGGED_OUT`] found the
///   tokens revoked or expired and has logged Codex out, so it is
///   [`AgentError::AuthRequired`].
pub fn classify_error(error: &RpcError, context: &ErrorContext<'_>) -> Option<AgentError> {
    if context.method != "authenticate" {
        let detail = error.detail();
        return detail
            .contains(LOGGED_OUT)
            .then(|| AgentError::AuthRequired {
                message: one_line(detail.strip_prefix("Internal error: ").unwrap_or(&detail)),
            });
    }
    if error.code == RpcError::AUTH_REQUIRED {
        return Some(AgentError::other(
            "Codex didn't finish signing in. Try again, or sign in another way.",
        ));
    }
    let text = error.detail().to_lowercase();
    let port = BROWSER_LOGIN_PORT.to_string();
    let port_taken = text.contains("address already in use")
        || text.contains("eaddrinuse")
        || text.contains("os error 48")
        || (text.contains(&port) && (text.contains("in use") || text.contains("bind")));
    port_taken.then(|| {
        AgentError::other(format!(
            "Codex couldn't start its browser sign-in: port {port} is in use, probably by another Codex sign-in (the Codex CLI's own, say). Finish or cancel that one and try again, or sign in with a code instead."
        ))
    })
}

/// `text` on one line: Codex's messages and codex-acp's addition come a blank line apart.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// [`classify_error`] for a session that started with the user's own login, linked from
/// `user_auth_file` into `codex_home`. When codex-acp logged Codex out of it ([`LOGGED_OUT`]), it
/// revoked those tokens, which the user's file still holds: the login is recorded as dead
/// ([`record_dead_user_login`]), so Bruk doesn't link it again until it changes, and the sign-out
/// says to run `codex login` ([`dead_user_login_reason`]), followed by what Codex said.
pub fn classify_linked_error(
    error: &RpcError,
    context: &ErrorContext<'_>,
    codex_home: &Path,
    user_auth_file: &Path,
) -> Option<AgentError> {
    match classify_error(error, context) {
        Some(AgentError::AuthRequired { message }) => {
            // Without the record, the next start links the same file and fails again: say what
            // to do all the same.
            match record_dead_user_login(codex_home, user_auth_file) {
                Ok(true) => {
                    log::info!(target: "bruk::modules", "codex.login.mark_dead marked=true")
                }
                Ok(false) => {
                    log::warn!(target: "bruk::modules", "codex.login.mark_dead_failed err=unreadable")
                }
                Err(err) => {
                    log::warn!(target: "bruk::modules", "codex.login.mark_dead_failed err={:?}", err.kind())
                }
            }
            Some(AgentError::AuthRequired {
                message: format!(
                    "{} Codex said: {message}",
                    dead_user_login_reason(user_auth_file)
                ),
            })
        }
        other => other,
    }
}

/// Where the user's own Codex may keep its login when it uses a file, in the order Bruk looks:
/// `auth.json` in `CODEX_HOME` when Bruk's environment sets it (to an absolute path), the folder
/// their Codex then uses, and in `~/.codex`, its default. Empty with neither.
///
/// A login their Codex keeps in the keyring (`cli_auth_credentials_store` set to `keyring`, or
/// `auto` where there's a keyring) has no file here and isn't used: it's stored under the name of
/// their own `CODEX_HOME`, which Bruk's private home can't see.
pub fn user_auth_files() -> Vec<PathBuf> {
    user_auth_files_from(std::env::var_os("CODEX_HOME"), std::env::var_os("HOME"))
}

fn user_auth_files_from(codex_home: Option<OsString>, home: Option<OsString>) -> Vec<PathBuf> {
    let dirs = [
        codex_home
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute()),
        home.filter(|home| !home.is_empty())
            .map(|home| PathBuf::from(home).join(".codex")),
    ];
    let mut files = Vec::new();
    for file in dirs.into_iter().flatten().map(|dir| dir.join(AUTH_FILE)) {
        if !files.contains(&file) {
            files.push(file);
        }
    }
    files
}

/// The user's login to link into `codex_home`, from `candidates` ([`user_auth_files`]): the
/// first that's there, or else the first, so a link to a login that has gone is still removed.
/// Never one in `codex_home` itself, as when Bruk was started by a command Codex ran there, with
/// `CODEX_HOME` set to the private home. `None` without candidates.
pub fn find_user_auth_file(candidates: &[PathBuf], codex_home: &Path) -> Option<PathBuf> {
    let private = codex_home.canonicalize().ok();
    let theirs = candidates
        .iter()
        .filter(|file| {
            let dir = file.parent().and_then(|dir| dir.canonicalize().ok());
            dir.is_none() || dir != private
        })
        .collect::<Vec<_>>();
    theirs
        .iter()
        .find(|file| file.is_file())
        .or(theirs.first())
        .map(|file| file.to_path_buf())
}

/// What the private home's `auth.json` is.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PrivateLogin {
    /// There's no login in the private home.
    None,
    /// A link to the user's own login at `target`.
    Linked { target: PathBuf },
    /// The user's own login in a file that took the link's place: Codex may save refreshed tokens
    /// by renaming a new file over the link. It's still theirs, so signing out only removes it.
    ReplacedLink,
    /// Bruk's own login, signed in inside the private home.
    Own,
}

impl PrivateLogin {
    /// What `codex_home`'s `auth.json` is now.
    pub fn read(codex_home: &Path) -> io::Result<Self> {
        let path = codex_home.join(AUTH_FILE);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_symlink() => Ok(Self::Linked {
                target: fs::read_link(&path)?,
            }),
            Ok(_) if codex_home.join(SOURCE_MARKER).try_exists()? => Ok(Self::ReplacedLink),
            Ok(_) => Ok(Self::Own),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::None),
            Err(err) => Err(err),
        }
    }

    /// Whether this is the user's own login: the link, or a file that replaced it.
    pub fn is_user_login(&self) -> bool {
        matches!(self, Self::Linked { .. } | Self::ReplacedLink)
    }
}

/// Whether `codex_home`'s login is the user's own, which signing out must only remove: the link,
/// a file that replaced it, or a file holding the same login as `user_auth_file` that Bruk has no
/// record of linking (a version before it kept that record could leave one).
pub fn holds_user_login(codex_home: &Path, user_auth_file: Option<&Path>) -> io::Result<bool> {
    Ok(match PrivateLogin::read(codex_home)? {
        PrivateLogin::Own => {
            user_auth_file.is_some_and(|file| same_login(&codex_home.join(AUTH_FILE), file))
        }
        login => login.is_user_login(),
    })
}

/// Whether `file` holds the login in the user's `user_auth_file`: the same bytes, or the same
/// refresh token, which a refresh can keep while it renews the other tokens.
fn same_login(file: &Path, user_auth_file: &Path) -> bool {
    let (Ok(ours), Ok(theirs)) = (fs::read(file), fs::read(user_auth_file)) else {
        return false;
    };
    if ours == theirs {
        return true;
    }
    refresh_token(&ours).is_some_and(|token| refresh_token(&theirs) == Some(token))
}

/// The refresh token in a Codex `auth.json`'s `bytes`, if it has one.
fn refresh_token(bytes: &[u8]) -> Option<String> {
    serde_json::from_slice::<Value>(bytes)
        .ok()?
        .pointer("/tokens/refresh_token")?
        .as_str()
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
}

/// Keep a digest of each stable identity the adapter can report in the
/// private home. Token refreshes, display labels and subscription changes
/// are not identities. Neither credentials nor raw account labels are saved.
/// A different identity must use a new Bruk account and new sessions.
pub fn check_identity(home: &Path, reported: Option<&AcpAuthStatus>) -> Result<(), AgentError> {
    let unreadable = || AgentError::AuthRequired {
        message: "Bruk couldn't verify the selected Codex login. Check its account folder.".into(),
    };
    let changed = || {
        AgentError::AuthRequired {
        message: "Codex reported a different account or workspace. Restore the original login or add a new account in Settings › Providers.".into(),
    }
    };
    // The adapter can replace a link with a refreshed file. Check both
    // identities before letting an existing session submit another prompt.
    let account_id = |file: &Path| -> Option<String> {
        let value = serde_json::from_slice::<Value>(&fs::read(file).ok()?).ok()?;
        value
            .pointer("/tokens/account_id")?
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
    };
    let local = account_id(&home.join(AUTH_FILE));
    let linked = linked_source(home).map_err(|_| unreadable())?;
    let external = linked.as_deref().and_then(account_id);
    if matches!((&local,&external), (Some(a),Some(b)) if a != b) {
        return Err(changed());
    }
    let status = reported.filter(|s| s.is_signed_in());
    let account = status.and_then(AcpAuthStatus::active_account);
    let email = status
        .and_then(|s| s.email.as_deref())
        .or_else(|| account.and_then(|a| a.email.as_deref()))
        .map(str::to_lowercase);
    let org = account.and_then(|a| a.organization.as_deref());
    // Simultaneous sessions may learn the identity at the same time.
    // Check every available field before committing any new information.
    let lock = fs::File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(home.join(".bruk-identity.lock"))
        .map_err(|_| unreadable())?;
    lock.lock().map_err(|_| unreadable())?;
    let mut missing = Vec::new();
    for (field, value) in [
        ("account", local.as_deref().or(external.as_deref())),
        ("identity", email.as_deref()),
        ("workspace", org),
    ] {
        let Some(value) = value.filter(|value| !value.trim().is_empty()) else {
            continue;
        };
        let file = home.join(format!(".bruk-{field}"));
        let digest = format!("{:x}", Sha256::digest(value.trim().as_bytes()));
        match fs::read_to_string(&file) {
            Ok(expected) if expected != digest => return Err(changed()),
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => missing.push((file, digest)),
            Err(_) => return Err(unreadable()),
        }
    }
    for (file, digest) in missing {
        crate::fsutil::write_atomically(&file, digest.as_bytes()).map_err(|_| unreadable())?;
    }
    Ok(())
}

/// What tells the login in `file` from another: the SHA-256 of its refresh token, in lowercase
/// hex, which signing in again (`codex login`) replaces while a refresh may keep it; or of the
/// whole file, for one without a refresh token. `None` when it can't be read.
fn login_fingerprint(file: &Path) -> Option<String> {
    let bytes = fs::read(file).ok()?;
    let digest = match refresh_token(&bytes) {
        Some(token) => Sha256::digest(token.as_bytes()),
        None => Sha256::digest(&bytes),
    };
    Some(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Records that the user's login in `user_auth_file`, linked into `codex_home`, is dead: a
/// session found codex-acp had logged Codex out of it ([`LOGGED_OUT`]), revoking its tokens. Until
/// its refresh token changes, [`link_user_login`] doesn't link it again, and [`use_user_login`]
/// refuses to. Written whole, since the session that finds it holds no lock on the private home.
/// Says whether it recorded one: not when the file can't be read.
pub fn record_dead_user_login(codex_home: &Path, user_auth_file: &Path) -> io::Result<bool> {
    let Some(fingerprint) = login_fingerprint(user_auth_file) else {
        return Ok(false);
    };
    crate::fsutil::write_atomically(&codex_home.join(DEAD_MARKER), fingerprint.as_bytes())?;
    Ok(true)
}

/// Whether `user_auth_file` holds the login recorded as dead in `codex_home`
/// ([`record_dead_user_login`]). Without a record, or with one of another login, it doesn't.
fn found_dead(codex_home: &Path, user_auth_file: &Path) -> io::Result<bool> {
    let recorded = match fs::read_to_string(codex_home.join(DEAD_MARKER)) {
        Ok(recorded) => recorded,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
    };
    Ok(login_fingerprint(user_auth_file).is_some_and(|ours| ours == recorded.trim()))
}

/// Whether Bruk would link the user's login in `user_auth_file` into `codex_home` but for its
/// having been found dead ([`record_dead_user_login`]): the private home has no login (once
/// [`link_user_login`] has removed a dead link), the user hasn't signed out of the link here, and
/// the file still holds the same login. Then Codex needs signing in, and
/// [`dead_user_login_reason`] says how.
pub fn dead_user_login(codex_home: &Path, user_auth_file: &Path) -> io::Result<bool> {
    if codex_home.join(UNLINKED_MARKER).exists()
        || PrivateLogin::read(codex_home)? != PrivateLogin::None
    {
        return Ok(false);
    }
    found_dead(codex_home, user_auth_file)
}

/// Why Codex needs signing in while the user's login in `user_auth_file` is found dead
/// ([`dead_user_login`]), for its page and the banners of the runs and chats it holds.
pub fn dead_user_login_reason(user_auth_file: &Path) -> String {
    format!(
        "Your Codex login in {} no longer works, and Codex has signed it out. Run codex login in your own Codex to sign in again: Bruk picks up the new login by itself.",
        user_auth_file.display()
    )
}

/// Links the user's login (`user_auth_file`) into `codex_home`, as Bruk does before starting
/// Codex: unless the private home has a login of its own, the user signed out of the link here,
/// or the login was found dead ([`record_dead_user_login`]) and its refresh token hasn't changed
/// since. A link whose target has gone is removed, and so is a file that replaced it, and a link
/// to a dead login. Never copies the file: with a link there's one set of tokens, which Codex
/// refreshes in the user's own file.
pub fn link_user_login(codex_home: &Path, user_auth_file: &Path) -> io::Result<PrivateLogin> {
    let mut current = PrivateLogin::read(codex_home)?;
    if current == PrivateLogin::Own && same_login(&codex_home.join(AUTH_FILE), user_auth_file) {
        // The user's login in a file Bruk has no record of linking: theirs, not Bruk's own.
        record_source(codex_home, user_auth_file)?;
        current = PrivateLogin::ReplacedLink;
    }
    if current == PrivateLogin::Own || codex_home.join(UNLINKED_MARKER).exists() {
        return Ok(current);
    }
    if !user_auth_file.is_file() {
        if current.is_user_login() {
            fs::remove_file(codex_home.join(AUTH_FILE))?;
            log::info!(target: "bruk::modules", "codex.login.unlinked reason=missing");
        }
        return Ok(PrivateLogin::None);
    }
    // Linking again would drop the file, whose tokens may be newer than the user's.
    if current == PrivateLogin::ReplacedLink {
        return Ok(current);
    }
    if found_dead(codex_home, user_auth_file)? {
        // codex-acp's logout removes the link; one it left behind goes too.
        if matches!(current, PrivateLogin::Linked { .. }) {
            fs::remove_file(codex_home.join(AUTH_FILE))?;
            log::info!(target: "bruk::modules", "codex.login.unlinked reason=dead");
        }
        return Ok(PrivateLogin::None);
    }
    // Signed in again since a login was found dead: the new one is linked.
    remove_if_present(&codex_home.join(DEAD_MARKER))?;
    match &current {
        // A link made before Bruk recorded where its login came from gets the record now.
        PrivateLogin::Linked { target } if target == user_auth_file => {
            record_source(codex_home, user_auth_file)?;
            Ok(current)
        }
        _ => replace_with_link(codex_home, user_auth_file),
    }
}

/// Links the user's login because they chose [`USER_LOGIN`], also after they signed out of the
/// link here. Refuses while the private home has Bruk's own login: sign out of that first. Refuses
/// a login found dead ([`record_dead_user_login`]) too, until the user signs their own Codex in
/// again.
pub fn use_user_login(codex_home: &Path, user_auth_file: &Path) -> io::Result<PrivateLogin> {
    if PrivateLogin::read(codex_home)? == PrivateLogin::Own {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "Bruk is signed in to Codex with a login of its own; sign out of it first",
        ));
    }
    if !user_auth_file.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("there's no Codex login in {}", user_auth_file.display()),
        ));
    }
    if found_dead(codex_home, user_auth_file)? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            dead_user_login_reason(user_auth_file),
        ));
    }
    remove_if_present(&codex_home.join(UNLINKED_MARKER))?;
    replace_with_link(codex_home, user_auth_file)
}

fn replace_with_link(codex_home: &Path, user_auth_file: &Path) -> io::Result<PrivateLogin> {
    fs::create_dir_all(codex_home)?;
    let staged = codex_home.join(".auth.json.bruk-link");
    remove_if_present(&staged)?;
    symlink(user_auth_file, &staged)?;
    // Record where the login comes from first, so the link is never in place without the record.
    let linked = record_source(codex_home, user_auth_file)
        .and_then(|()| fs::rename(&staged, codex_home.join(AUTH_FILE)));
    if let Err(err) = linked {
        let _ = fs::remove_file(&staged);
        return Err(err);
    }
    log::info!(target: "bruk::modules", "codex.login.linked");
    Ok(PrivateLogin::Linked {
        target: user_auth_file.to_owned(),
    })
}

/// Records that the private home's login is the user's, for [`PrivateLogin::ReplacedLink`].
fn record_source(codex_home: &Path, user_auth_file: &Path) -> io::Result<()> {
    let marker = codex_home.join(SOURCE_MARKER);
    let target = user_auth_file.to_str().unwrap_or_default().as_bytes();
    if fs::read(&marker).is_ok_and(|current| current == target) {
        return Ok(());
    }
    crate::fsutil::write_atomically(&marker, target)
}

/// The original CLI file, including when refresh replaced or removed the link.
/// Older markers identified ownership alone and contain no path.
pub fn linked_source(codex_home: &Path) -> io::Result<Option<PathBuf>> {
    if codex_home.join(UNLINKED_MARKER).try_exists()? {
        return Ok(None);
    }
    match fs::read_to_string(codex_home.join(SOURCE_MARKER)) {
        Ok(source) => Ok(Some(PathBuf::from(source)).filter(|path| path.is_absolute())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(not(unix))]
fn symlink(_target: &Path, _link: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "linking the Codex login needs symbolic links",
    ))
}

/// Removes the user's login from the private home ([`holds_user_login`], with `user_auth_file`
/// to compare against) without revoking it, and remembers not to link it again until it's chosen
/// with [`USER_LOGIN`]. Says whether there was one. Leaves a login of Bruk's own alone.
pub fn unlink_user_login(codex_home: &Path, user_auth_file: Option<&Path>) -> io::Result<bool> {
    if !holds_user_login(codex_home, user_auth_file)? && linked_source(codex_home)?.is_none() {
        return Ok(false);
    }
    fs::write(codex_home.join(UNLINKED_MARKER), b"")?;
    remove_if_present(&codex_home.join(AUTH_FILE))?;
    log::info!(target: "bruk::modules", "codex.login.unlinked reason=user");
    Ok(true)
}

/// Gets the private home ready for signing in with one of Codex's own methods: removes a link to
/// the user's login, so the new login lands in the private home rather than being written through
/// the link into the user's file, and forgets that the private home's login was the user's.
pub fn prepare_private_sign_in(codex_home: &Path) -> io::Result<()> {
    fs::create_dir_all(codex_home)?;
    if !unlink_user_login(codex_home, None)? {
        // A private keyring login has no auth.json. Remember the choice even when
        // the user has no CLI login yet, so a later one cannot shadow it.
        fs::write(codex_home.join(UNLINKED_MARKER), b"")?;
    }
    // The login signed in from here is Bruk's own.
    remove_if_present(&codex_home.join(SOURCE_MARKER))
}

/// How [`sign_out`] signed out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SignedOut {
    /// The user's login was removed from the private home, without `logout`: the link, or a file
    /// holding their tokens. They're still signed in to their own Codex.
    Unlinked,
    /// Bruk's own login was signed out with ACP `logout`.
    LoggedOut,
}

/// Signs out. The user's own login ([`holds_user_login`], compared against `user_auth_file`) is
/// only removed from the private home, and `logout` isn't called: Codex's `logout` also revokes
/// the tokens with OpenAI, which would sign the user out of their own Codex. Any other login is
/// signed out with `logout` (usually `|| connection.logout(&cancel)`).
pub fn sign_out(
    codex_home: &Path,
    user_auth_file: Option<&Path>,
    logout: impl FnOnce() -> Result<(), AgentError>,
) -> Result<SignedOut, AgentError> {
    let io = |err: io::Error| {
        AgentError::other(format!(
            "couldn't read Codex's login in {}: {err}",
            codex_home.display()
        ))
    };
    if unlink_user_login(codex_home, user_auth_file).map_err(io)? {
        return Ok(SignedOut::Unlinked);
    }
    logout()?;
    Ok(SignedOut::LoggedOut)
}

/// The status for Bruk: the user's own login, linked from their Codex, says so, so the settings
/// page can tell them that signing out here only unlinks it.
pub fn auth_status(
    status: &AcpAuthStatus,
    login: &PrivateLogin,
    methods: Vec<AuthMethod>,
) -> AuthStatus {
    let kind = status.account_kind.as_deref();
    let mut status = super::stored(status.to_auth_status(methods), false, login.is_user_login());
    if let AuthStatus::SignedIn {
        method_id,
        linked_login: false,
        ..
    } = &mut status
    {
        *method_id = match kind {
            Some("api_key" | "apiKey" | "api-key") => Some(API_KEY.into()),
            Some("account" | "chatgpt" | "chat_gpt" | "chat-gpt") => Some(BROWSER_LOGIN.into()),
            // A linked login was already identified from its source marker.
            // Never infer management from a missing or unrecognized method.
            _ => None,
        };
    }
    match status {
        AuthStatus::SignedIn {
            method_id: None,
            account_label,
            plan,
            shared_machine_wide,
            linked_login: true,
        } => AuthStatus::SignedIn {
            method_id: Some(USER_LOGIN.to_owned()),
            account_label,
            plan,
            shared_machine_wide,
            linked_login: true,
        },
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::client::AcpAuthState;

    fn homes() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let user = dir.path().join("home/.codex");
        fs::create_dir_all(&user).unwrap();
        fs::write(user.join(AUTH_FILE), r#"{"tokens":"user"}"#).unwrap();
        let private = dir.path().join("modules/codex/data/codex-home");
        fs::create_dir_all(&private).unwrap();
        (dir, user.join(AUTH_FILE), private)
    }

    #[test]
    fn the_users_login_is_linked_never_copied() {
        let (_dir, user, private) = homes();
        let login = link_user_login(&private, &user).unwrap();
        assert_eq!(
            login,
            PrivateLogin::Linked {
                target: user.clone()
            }
        );
        let path = private.join(AUTH_FILE);
        assert!(
            fs::symlink_metadata(&path)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_link(&path).unwrap(), user);
        // Linking again changes nothing.
        assert_eq!(link_user_login(&private, &user).unwrap(), login);
        assert_eq!(PrivateLogin::read(&private).unwrap(), login);
    }

    #[test]
    fn a_login_of_bruks_own_is_left_alone() {
        let (_dir, user, private) = homes();
        fs::write(private.join(AUTH_FILE), r#"{"tokens":"bruk"}"#).unwrap();
        assert_eq!(link_user_login(&private, &user).unwrap(), PrivateLogin::Own);
        assert_eq!(
            fs::read_to_string(private.join(AUTH_FILE)).unwrap(),
            r#"{"tokens":"bruk"}"#
        );
        assert_eq!(
            use_user_login(&private, &user).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
    }

    #[test]
    fn a_link_whose_login_has_gone_is_removed() {
        let (_dir, user, private) = homes();
        link_user_login(&private, &user).unwrap();
        fs::remove_file(&user).unwrap();
        assert_eq!(
            link_user_login(&private, &user).unwrap(),
            PrivateLogin::None
        );
        assert!(fs::symlink_metadata(private.join(AUTH_FILE)).is_err());
    }

    #[test]
    fn signing_out_of_a_linked_login_only_unlinks_it_and_never_logs_out() {
        let (_dir, user, private) = homes();
        link_user_login(&private, &user).unwrap();
        let logged_out = Cell::new(false);
        let signed_out = sign_out(&private, Some(&user), || {
            logged_out.set(true);
            Ok(())
        })
        .unwrap();
        assert_eq!(signed_out, SignedOut::Unlinked);
        assert!(!logged_out.get(), "logout would revoke the user's tokens");
        assert_eq!(fs::read_to_string(&user).unwrap(), r#"{"tokens":"user"}"#);
        assert_eq!(PrivateLogin::read(&private).unwrap(), PrivateLogin::None);

        // It isn't linked again by itself, only when chosen.
        assert_eq!(
            link_user_login(&private, &user).unwrap(),
            PrivateLogin::None
        );
        assert!(
            use_user_login(&private, &user).unwrap().is_user_login(),
            "choosing the user's login links it again"
        );
        assert!(link_user_login(&private, &user).unwrap().is_user_login());
    }

    #[test]
    fn bruks_own_login_is_signed_out_with_logout() {
        let (_dir, user, private) = homes();
        fs::write(private.join(AUTH_FILE), "{}").unwrap();
        let logged_out = Cell::new(false);
        let signed_out = sign_out(&private, Some(&user), || {
            logged_out.set(true);
            Ok(())
        })
        .unwrap();
        assert_eq!(signed_out, SignedOut::LoggedOut);
        assert!(logged_out.get());
    }

    /// Codex saving refreshed tokens the way an atomic write does: a new file renamed over the link.
    #[cfg(unix)]
    fn replace_link_with_refreshed_copy(private: &Path) {
        let staged = private.join("auth.json.tmp");
        fs::write(&staged, r#"{"tokens":"user, refreshed"}"#).unwrap();
        fs::rename(&staged, private.join(AUTH_FILE)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_link_is_still_the_users_login_and_is_never_logged_out() {
        let (_dir, user, private) = homes();
        link_user_login(&private, &user).unwrap();
        replace_link_with_refreshed_copy(&private);
        assert_eq!(
            PrivateLogin::read(&private).unwrap(),
            PrivateLogin::ReplacedLink
        );
        // Starting Codex again keeps the file, whose tokens may be newer than the user's.
        assert_eq!(
            link_user_login(&private, &user).unwrap(),
            PrivateLogin::ReplacedLink
        );
        assert_eq!(
            fs::read_to_string(private.join(AUTH_FILE)).unwrap(),
            r#"{"tokens":"user, refreshed"}"#
        );

        let logged_out = Cell::new(false);
        let signed_out = sign_out(&private, Some(&user), || {
            logged_out.set(true);
            Ok(())
        })
        .unwrap();
        assert_eq!(signed_out, SignedOut::Unlinked);
        assert!(!logged_out.get(), "logout would revoke the user's tokens");
        assert_eq!(fs::read_to_string(&user).unwrap(), r#"{"tokens":"user"}"#);
        assert_eq!(PrivateLogin::read(&private).unwrap(), PrivateLogin::None);
        assert_eq!(
            link_user_login(&private, &user).unwrap(),
            PrivateLogin::None
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_link_goes_with_the_users_login() {
        let (_dir, user, private) = homes();
        link_user_login(&private, &user).unwrap();
        replace_link_with_refreshed_copy(&private);
        fs::remove_file(&user).unwrap();
        assert_eq!(
            link_user_login(&private, &user).unwrap(),
            PrivateLogin::None
        );
        assert!(fs::symlink_metadata(private.join(AUTH_FILE)).is_err());
    }

    #[test]
    fn a_file_with_the_users_tokens_is_theirs_even_without_a_record_of_the_link() {
        let (_dir, user, private) = homes();
        let login = |access: &str, refresh: &str| {
            json!({"tokens": {"access_token": access, "refresh_token": refresh}}).to_string()
        };
        fs::write(&user, login("a1", "r1")).unwrap();
        let file = private.join(AUTH_FILE);

        // A copy, or a refresh that kept the refresh token: the user's.
        for theirs in [login("a1", "r1"), login("a2", "r1")] {
            fs::write(&file, theirs).unwrap();
            assert_eq!(PrivateLogin::read(&private).unwrap(), PrivateLogin::Own);
            assert!(holds_user_login(&private, Some(&user)).unwrap());
            assert!(!holds_user_login(&private, None).unwrap());
            let signed_out = sign_out(&private, Some(&user), || {
                panic!("logout would revoke the user's tokens")
            })
            .unwrap();
            assert_eq!(signed_out, SignedOut::Unlinked);
            assert_eq!(fs::read_to_string(&user).unwrap(), login("a1", "r1"));
            assert!(!file.exists());
        }

        // Starting Codex records it as the user's, so it stays theirs after the tokens diverge.
        fs::write(&file, login("a1", "r1")).unwrap();
        assert_eq!(
            link_user_login(&private, &user).unwrap(),
            PrivateLogin::ReplacedLink
        );
        fs::write(&file, login("a3", "r3")).unwrap();
        assert!(holds_user_login(&private, Some(&user)).unwrap());

        // Bruk's own login to the same account has tokens of its own, and gets logout.
        prepare_private_sign_in(&private).unwrap();
        fs::write(&file, login("b1", "rb")).unwrap();
        assert!(!holds_user_login(&private, Some(&user)).unwrap());
        assert_eq!(
            sign_out(&private, Some(&user), || Ok(())).unwrap(),
            SignedOut::LoggedOut
        );
    }

    fn tokens(access: &str, refresh: &str) -> String {
        json!({"tokens": {"access_token": access, "refresh_token": refresh}}).to_string()
    }

    /// How codex-acp 2.13.0 answers `session/new` once it has logged Codex out of revoked tokens.
    fn logged_out() -> RpcError {
        RpcError::new(RpcError::INTERNAL_ERROR, "Internal error").with_data(json!(format!(
            "Your access token could not be refreshed because your refresh token was revoked. Please log out and sign in again.\n\n{LOGGED_OUT}"
        )))
    }

    fn opening() -> ErrorContext<'static> {
        ErrorContext {
            method: "session/new",
            mcp_servers: &[],
            opening: true,
        }
    }

    #[test]
    fn a_dead_linked_login_isnt_linked_again_until_its_refresh_token_changes() {
        let (_dir, user, private) = homes();
        fs::write(&user, tokens("a1", "r1")).unwrap();
        link_user_login(&private, &user).unwrap();

        // A session finds it dead: codex-acp logged Codex out, revoking the tokens and removing
        // the link, and the sign-out says to run codex login.
        fs::remove_file(private.join(AUTH_FILE)).unwrap();
        match classify_linked_error(&logged_out(), &opening(), &private, &user) {
            Some(AgentError::AuthRequired { message }) => {
                assert!(
                    message.starts_with(&dead_user_login_reason(&user)),
                    "{message}"
                );
                assert!(message.contains("Run codex login"), "{message}");
                assert!(message.contains("refresh token was revoked"), "{message}");
            }
            other => panic!("expected a sign-out, got {other:?}"),
        }

        // The file is still there, but it isn't linked again, nor can it be chosen.
        assert_eq!(
            link_user_login(&private, &user).unwrap(),
            PrivateLogin::None
        );
        assert!(dead_user_login(&private, &user).unwrap());
        assert_eq!(
            use_user_login(&private, &user).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        // A refresh that kept the refresh token is the same login.
        fs::write(&user, tokens("a2", "r1")).unwrap();
        assert_eq!(
            link_user_login(&private, &user).unwrap(),
            PrivateLogin::None
        );
        // A link codex-acp left behind goes.
        symlink(&user, &private.join(AUTH_FILE)).unwrap();
        assert_eq!(
            link_user_login(&private, &user).unwrap(),
            PrivateLogin::None
        );
        assert!(fs::symlink_metadata(private.join(AUTH_FILE)).is_err());

        // Signed in again with codex login: a new refresh token, linked by itself.
        fs::write(&user, tokens("b1", "r2")).unwrap();
        assert!(!dead_user_login(&private, &user).unwrap());
        let linked = PrivateLogin::Linked {
            target: user.clone(),
        };
        assert_eq!(link_user_login(&private, &user).unwrap(), linked);
        fs::write(&user, tokens("a1", "r1")).unwrap();
        assert_eq!(
            link_user_login(&private, &user).unwrap(),
            linked,
            "the record went once a new login was linked"
        );
    }

    #[test]
    fn only_a_logged_out_session_records_its_login_dead() {
        let (_dir, user, private) = homes();
        fs::write(&user, tokens("a1", "r1")).unwrap();
        link_user_login(&private, &user).unwrap();
        let other = RpcError::new(RpcError::INTERNAL_ERROR, "Something else broke");
        assert_eq!(
            classify_linked_error(&other, &opening(), &private, &user),
            None
        );
        let taken = RpcError::new(
            RpcError::INTERNAL_ERROR,
            "failed to start login server: Address already in use (os error 48)",
        );
        let signing_in = ErrorContext {
            method: "authenticate",
            ..opening()
        };
        assert_eq!(
            classify_linked_error(&taken, &signing_in, &private, &user),
            classify_error(&taken, &signing_in)
        );
        assert!(!private.join(DEAD_MARKER).exists());
        assert!(!dead_user_login(&private, &user).unwrap());
        assert!(link_user_login(&private, &user).unwrap().is_user_login());
    }

    #[test]
    fn a_dead_login_doesnt_stand_in_for_a_sign_out_or_a_login_of_bruks_own() {
        let (_dir, user, private) = homes();
        fs::write(&user, tokens("a1", "r1")).unwrap();
        assert!(record_dead_user_login(&private, &user).unwrap());
        assert!(dead_user_login(&private, &user).unwrap());
        // Signed out of the link here: it isn't linked anyway, and isn't dead for that.
        unlink_user_login(&private, Some(&user)).unwrap();
        fs::write(private.join(UNLINKED_MARKER), b"").unwrap();
        assert!(!dead_user_login(&private, &user).unwrap());
        // Bruk's own login.
        prepare_private_sign_in(&private).unwrap();
        fs::write(private.join(AUTH_FILE), tokens("b1", "rb")).unwrap();
        assert!(!dead_user_login(&private, &user).unwrap());
        // Nothing to read, nothing recorded.
        assert!(!record_dead_user_login(&private, Path::new("/nowhere/auth.json")).unwrap());
    }

    #[test]
    fn a_private_sign_in_drops_the_link_first_so_it_cant_write_through_it() {
        let (_dir, user, private) = homes();
        link_user_login(&private, &user).unwrap();
        prepare_private_sign_in(&private).unwrap();
        assert_eq!(PrivateLogin::read(&private).unwrap(), PrivateLogin::None);
        // What Codex writes now lands in the private home.
        fs::write(private.join(AUTH_FILE), r#"{"tokens":"bruk"}"#).unwrap();
        assert_eq!(fs::read_to_string(&user).unwrap(), r#"{"tokens":"user"}"#);
        assert_eq!(PrivateLogin::read(&private).unwrap(), PrivateLogin::Own);
    }

    #[test]
    fn statuses_say_when_the_login_is_linked() {
        let signed_in = AcpAuthStatus::new(AcpAuthState::Authenticated);
        let linked = PrivateLogin::Linked {
            target: "/Users/me/.codex/auth.json".into(),
        };
        assert_eq!(
            auth_status(&signed_in, &linked, Vec::new()),
            AuthStatus::SignedIn {
                method_id: Some(USER_LOGIN.into()),
                account_label: None,
                plan: None,
                shared_machine_wide: false,
                linked_login: true,
            }
        );
        assert_eq!(
            auth_status(&signed_in, &PrivateLogin::ReplacedLink, Vec::new()),
            auth_status(&signed_in, &linked, Vec::new())
        );
        assert_eq!(
            auth_status(&signed_in, &PrivateLogin::Own, Vec::new()),
            AuthStatus::signed_in()
        );
    }

    #[test]
    fn the_users_login_is_looked_for_in_codex_home_then_in_dot_codex() {
        let os = |s: &str| Some(OsString::from(s));
        assert_eq!(
            user_auth_files_from(os("/Users/me/codex"), os("/Users/me")),
            [
                PathBuf::from("/Users/me/codex/auth.json"),
                PathBuf::from("/Users/me/.codex/auth.json")
            ]
        );
        // Codex's default home, named twice, is looked in once.
        assert_eq!(
            user_auth_files_from(os("/Users/me/.codex/"), os("/Users/me")),
            [PathBuf::from("/Users/me/.codex/auth.json")]
        );
        // An empty or relative CODEX_HOME names no folder of the user's.
        for codex_home in [os(""), os("codex"), None] {
            assert_eq!(
                user_auth_files_from(codex_home, os("/Users/me")),
                [PathBuf::from("/Users/me/.codex/auth.json")]
            );
        }
        assert_eq!(
            user_auth_files_from(os("/Users/me/codex"), os("")),
            [PathBuf::from("/Users/me/codex/auth.json")]
        );
        assert!(user_auth_files_from(None, None).is_empty());
    }

    #[test]
    fn the_first_login_there_is_the_one_to_link_and_never_one_in_the_private_home() {
        let (dir, default, private) = homes();
        let codex_home = dir.path().join("elsewhere/codex");
        fs::create_dir_all(&codex_home).unwrap();
        let theirs = codex_home.join(AUTH_FILE);
        let candidates = [theirs.clone(), default.clone()];

        // CODEX_HOME's login comes first once it's there.
        assert_eq!(
            find_user_auth_file(&candidates, &private),
            Some(default.clone())
        );
        fs::write(&theirs, r#"{"tokens":"user, in CODEX_HOME"}"#).unwrap();
        assert_eq!(
            find_user_auth_file(&candidates, &private),
            Some(theirs.clone())
        );
        assert_eq!(
            link_user_login(&private, &theirs).unwrap(),
            PrivateLogin::Linked {
                target: theirs.clone()
            }
        );

        // With neither there, the first still comes back, so the link to it is removed.
        fs::remove_file(&theirs).unwrap();
        fs::remove_file(&default).unwrap();
        assert_eq!(
            find_user_auth_file(&candidates, &private),
            Some(theirs.clone())
        );
        assert_eq!(
            link_user_login(&private, &theirs).unwrap(),
            PrivateLogin::None
        );
        assert_eq!(find_user_auth_file(&[], &private), None);

        // CODEX_HOME set to the private home itself (Bruk started from a command Codex ran)
        // would link the private login to itself.
        fs::write(private.join(AUTH_FILE), r#"{"tokens":"bruk"}"#).unwrap();
        fs::write(&default, r#"{"tokens":"user"}"#).unwrap();
        let ours = private.join("..").join("codex-home").join(AUTH_FILE);
        assert_eq!(
            find_user_auth_file(&[ours.clone(), default.clone()], &private),
            Some(default.clone())
        );
        assert_eq!(find_user_auth_file(&[ours], &private), None);
    }

    #[test]
    fn methods_put_the_users_login_and_the_device_code_first() {
        let (_dir, user, _private) = homes();
        let info = AgentInfo::from_initialize(json!({
            "protocolVersion": 1,
            "authMethods": [
                { "id": "api-key", "name": "API key" },
                { "id": "chat-gpt", "name": "ChatGPT" },
                { "id": "gateway", "name": "Gateway" },
                { "id": "chat-gpt-device-code", "name": "ChatGPT (device code)" },
            ],
        }));
        let ids = |methods: Vec<AuthMethod>| -> Vec<String> {
            methods.into_iter().map(|method| method.id).collect()
        };
        assert_eq!(
            ids(methods(&info, Some(&user))),
            [USER_LOGIN, DEVICE_CODE, BROWSER_LOGIN, API_KEY]
        );
        // It names the file it links.
        let description = methods(&info, Some(&user))[0].description.clone().unwrap();
        assert!(
            description.starts_with(&format!("Links {} into", user.display())),
            "{description}"
        );
        assert_eq!(
            ids(methods(&info, Some(Path::new("/nowhere/auth.json")))),
            [DEVICE_CODE, BROWSER_LOGIN, API_KEY]
        );
    }

    #[test]
    fn an_api_key_goes_in_meta_and_is_required() {
        let request = SignInRequest::new(API_KEY).with_secret_input(" sk-test ");
        let options = sign_in_options(&request).unwrap();
        assert_eq!(
            options.meta.unwrap()["api-key"],
            json!({ "apiKey": "sk-test" })
        );
        assert!(sign_in_options(&SignInRequest::new(API_KEY)).is_err());
        let browser =
            sign_in_options(&SignInRequest::new(BROWSER_LOGIN).with_timeout_secs(60)).unwrap();
        assert_eq!(browser.meta, None);
        assert_eq!(browser.timeout, Some(std::time::Duration::from_secs(60)));
    }

    #[test]
    fn only_the_browser_logins_printed_urls_are_shown_as_already_opened() {
        let line =
            "Opening https://auth.openai.com/oauth/authorize?originator=bruk in your browser";
        assert_eq!(
            sign_in_output_events(BROWSER_LOGIN, line),
            [AuthEvent::already_opened_url(
                "https://auth.openai.com/oauth/authorize?originator=bruk"
            )]
        );
        assert!(sign_in_output_events(DEVICE_CODE, line).is_empty());
    }

    #[test]
    fn a_taken_port_is_explained() {
        let context = ErrorContext {
            method: "authenticate",
            mcp_servers: &[],
            opening: false,
        };
        let taken = RpcError::new(
            RpcError::INTERNAL_ERROR,
            "failed to start login server: Address already in use (os error 48)",
        );
        let err = classify_error(&taken, &context).unwrap();
        assert!(err.to_string().contains("port 1455 is in use"), "{err}");
        let other = RpcError::new(RpcError::INTERNAL_ERROR, "Something else broke");
        assert_eq!(classify_error(&other, &context), None);
        let session = ErrorContext {
            method: "session/new",
            ..context
        };
        assert_eq!(classify_error(&taken, &session), None);
    }

    #[test]
    fn a_sign_in_that_didnt_complete_is_a_failed_sign_in_not_a_sign_out() {
        let context = ErrorContext {
            method: "authenticate",
            mcp_servers: &[],
            opening: false,
        };
        // How codex-acp 2.13.0 answers an `authenticate` that didn't sign in.
        let failed = RpcError::new(
            RpcError::AUTH_REQUIRED,
            format!("Authentication required: {SIGN_IN_DID_NOT_COMPLETE}"),
        )
        .with_data(json!({ "methodId": DEVICE_CODE }));
        match classify_error(&failed, &context) {
            Some(AgentError::Other { message }) => {
                assert_eq!(
                    message,
                    "Codex didn't finish signing in. Try again, or sign in another way."
                );
            }
            other => panic!("expected a failed sign-in, got {other:?}"),
        }
    }

    #[test]
    fn a_session_codex_acp_logged_out_of_is_signed_out() {
        // How codex-acp 2.13.0 (and 2.12.1) answers `session/new` with revoked or expired tokens:
        // Codex's error and its own addition, as the data of an internal error.
        let logged_out = RpcError::new(RpcError::INTERNAL_ERROR, "Internal error").with_data(json!(
            format!("Your access token could not be refreshed because your refresh token was revoked. Please log out and sign in again.\n\n{LOGGED_OUT}")
        ));
        for method in ["session/new", "session/load", "session/prompt"] {
            let context = ErrorContext {
                method,
                mcp_servers: &[],
                opening: method != "session/prompt",
            };
            assert_eq!(
                classify_error(&logged_out, &context),
                Some(AgentError::AuthRequired {
                    message: format!(
                        "Your access token could not be refreshed because your refresh token was revoked. Please log out and sign in again. {LOGGED_OUT}"
                    )
                }),
                "{method}"
            );
        }
        // Codex's own words alone, or anything else, are left to the usual rules.
        let context = ErrorContext {
            method: "session/new",
            mcp_servers: &[],
            opening: true,
        };
        let unwrapped = RpcError::new(
            RpcError::INTERNAL_ERROR,
            "linear: Please log out and sign in again.",
        );
        assert_eq!(classify_error(&unwrapped, &context), None);
    }
}
