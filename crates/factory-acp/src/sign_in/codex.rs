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
//! - **The user's own login**: when `~/.codex/auth.json` exists, Bruk links it into its private
//!   `CODEX_HOME`, never copying it ([`link_user_login`]). Codex's `logout` also revokes the
//!   tokens with OpenAI, which would sign the user out of their own Codex, so signing out of a
//!   linked login only removes the link ([`sign_out`]) and Bruk doesn't link it again until it's
//!   chosen with [`USER_LOGIN`]. Before Codex signs in inside the private home, the link goes
//!   ([`prepare_private_sign_in`]): a new login would otherwise be written through it into the
//!   user's file. Codex reads the login when it starts, so start a new connection after linking
//!   or unlinking.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use factory_module_api::{
    agent::{AgentError, AuthEvent, AuthMethod, AuthMethodKind, AuthStatus, SignInRequest},
    secret::SecretString,
};
use serde_json::{Map, Value, json};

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
    if user_auth_file.is_some_and(Path::is_file) {
        methods.push(user_login_method());
    }
    methods.extend(super::offered_methods(
        info,
        &[DEVICE_CODE, BROWSER_LOGIN, API_KEY],
        method_kind,
    ));
    methods
}

/// [`USER_LOGIN`], for the settings page.
pub fn user_login_method() -> AuthMethod {
    AuthMethod::new(USER_LOGIN, "Use your Codex login", AuthMethodKind::Other).with_description(
        "Links ~/.codex/auth.json into Bruk's Codex folder instead of copying it. Signing out here only removes the link, and leaves you signed in to Codex.",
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

/// Turns an `authenticate` error that needs explaining into a clearer [`AgentError`], for
/// [`AcpAdapter::classify_error`](crate::client::AcpAdapter::classify_error): the browser login
/// couldn't listen on [`BROWSER_LOGIN_PORT`] because another sign-in holds it.
pub fn classify_error(error: &RpcError, context: &ErrorContext<'_>) -> Option<AgentError> {
    if context.method != "authenticate" {
        return None;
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

/// Where the user's own Codex keeps its login when it uses a file: `~/.codex/auth.json`.
/// `None` without a `HOME`.
pub fn user_auth_file() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| PathBuf::from(home).join(".codex").join(AUTH_FILE))
}

/// What the private home's `auth.json` is.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PrivateLogin {
    /// There's no login in the private home.
    None,
    /// A link to the user's own login at `target`.
    Linked { target: PathBuf },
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
            Ok(_) => Ok(Self::Own),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::None),
            Err(err) => Err(err),
        }
    }

    pub fn is_linked(&self) -> bool {
        matches!(self, Self::Linked { .. })
    }
}

/// Links the user's login (`user_auth_file`) into `codex_home`, as Bruk does before starting
/// Codex: unless the private home has a login of its own, or the user signed out of the link
/// here. A link whose target has gone is removed. Never copies the file: with a link there's one
/// set of tokens, which Codex refreshes in the user's own file.
pub fn link_user_login(codex_home: &Path, user_auth_file: &Path) -> io::Result<PrivateLogin> {
    let current = PrivateLogin::read(codex_home)?;
    if current == PrivateLogin::Own || codex_home.join(UNLINKED_MARKER).exists() {
        return Ok(current);
    }
    if !user_auth_file.is_file() {
        if current.is_linked() {
            fs::remove_file(codex_home.join(AUTH_FILE))?;
        }
        return Ok(PrivateLogin::None);
    }
    if matches!(&current, PrivateLogin::Linked { target } if target == user_auth_file) {
        return Ok(current);
    }
    replace_with_link(codex_home, user_auth_file)
}

/// Links the user's login because they chose [`USER_LOGIN`], also after they signed out of the
/// link here. Refuses while the private home has Bruk's own login: sign out of that first.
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
    match fs::remove_file(codex_home.join(UNLINKED_MARKER)) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
        _ => {}
    }
    replace_with_link(codex_home, user_auth_file)
}

fn replace_with_link(codex_home: &Path, user_auth_file: &Path) -> io::Result<PrivateLogin> {
    fs::create_dir_all(codex_home)?;
    let staged = codex_home.join(".auth.json.bruk-link");
    match fs::remove_file(&staged) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
        _ => {}
    }
    symlink(user_auth_file, &staged)?;
    if let Err(err) = fs::rename(&staged, codex_home.join(AUTH_FILE)) {
        let _ = fs::remove_file(&staged);
        return Err(err);
    }
    Ok(PrivateLogin::Linked {
        target: user_auth_file.to_owned(),
    })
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

/// Removes the link to the user's login, and remembers not to link it again until it's chosen
/// with [`USER_LOGIN`]. Says whether there was a link. Leaves a login of Bruk's own alone.
pub fn unlink_user_login(codex_home: &Path) -> io::Result<bool> {
    if !PrivateLogin::read(codex_home)?.is_linked() {
        return Ok(false);
    }
    fs::write(codex_home.join(UNLINKED_MARKER), b"")?;
    fs::remove_file(codex_home.join(AUTH_FILE))?;
    Ok(true)
}

/// Gets the private home ready for signing in with one of Codex's own methods: removes a link to
/// the user's login, so the new login lands in the private home rather than being written through
/// the link into the user's file.
pub fn prepare_private_sign_in(codex_home: &Path) -> io::Result<()> {
    fs::create_dir_all(codex_home)?;
    if !unlink_user_login(codex_home)? {
        // A private keyring login has no auth.json. Remember the choice even when
        // the user has no CLI login yet, so a later one cannot shadow it.
        fs::write(codex_home.join(UNLINKED_MARKER), b"")?;
    }
    Ok(())
}

/// How [`sign_out`] signed out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SignedOut {
    /// The link to the user's login was removed. They're still signed in to their own Codex.
    Unlinked,
    /// Bruk's own login was signed out with ACP `logout`.
    LoggedOut,
}

/// Signs out. A linked login only loses its link, and `logout` isn't called: Codex's `logout`
/// also revokes the tokens with OpenAI, which would sign the user out of their own Codex. Any other
/// login is signed out with `logout` (usually `|| connection.logout(&cancel)`).
pub fn sign_out(
    codex_home: &Path,
    logout: impl FnOnce() -> Result<(), AgentError>,
) -> Result<SignedOut, AgentError> {
    let io = |err: io::Error| {
        AgentError::other(format!(
            "couldn't read Codex's login in {}: {err}",
            codex_home.display()
        ))
    };
    if PrivateLogin::read(codex_home).map_err(io)?.is_linked() {
        unlink_user_login(codex_home).map_err(io)?;
        return Ok(SignedOut::Unlinked);
    }
    logout()?;
    Ok(SignedOut::LoggedOut)
}

/// The status for Bruk: a login linked from the user's own Codex says so, so the settings page
/// can tell them that signing out here only unlinks it.
pub fn auth_status(
    status: &AcpAuthStatus,
    login: &PrivateLogin,
    methods: Vec<AuthMethod>,
) -> AuthStatus {
    let status = super::stored(status.to_auth_status(methods), false, login.is_linked());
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
        let signed_out = sign_out(&private, || {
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
            use_user_login(&private, &user).unwrap().is_linked(),
            "choosing the user's login links it again"
        );
        assert!(link_user_login(&private, &user).unwrap().is_linked());
    }

    #[test]
    fn bruks_own_login_is_signed_out_with_logout() {
        let (_dir, _user, private) = homes();
        fs::write(private.join(AUTH_FILE), "{}").unwrap();
        let logged_out = Cell::new(false);
        let signed_out = sign_out(&private, || {
            logged_out.set(true);
            Ok(())
        })
        .unwrap();
        assert_eq!(signed_out, SignedOut::LoggedOut);
        assert!(logged_out.get());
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
            auth_status(&signed_in, &PrivateLogin::Own, Vec::new()),
            AuthStatus::signed_in()
        );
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
        let other = RpcError::new(RpcError::INTERNAL_ERROR, "Sign-in did not complete");
        assert_eq!(classify_error(&other, &context), None);
        let session = ErrorContext {
            method: "session/new",
            ..context
        };
        assert_eq!(classify_error(&taken, &session), None);
    }
}
