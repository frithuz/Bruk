//! How Claude, Codex and Antigravity sign in over ACP (BRUK-19): which of their methods Bruk
//! offers and how each is drawn, who opens the browser, what goes with the request, and where the
//! login ends up, for the status Bruk shows.
//!
//! [`AcpConnection::sign_in`](crate::client::AcpConnection::sign_in) runs any of them, with a
//! timeout and Cancel: a terminal command is stopped, and `authenticate` is cancelled with
//! `$/cancel_request`. The host gives every sign-in a timeout, a Cancel button and a thread of its
//! own, so an abandoned browser or device-code login can't keep an agent signing in until Bruk
//! restarts.
//!
//! | | Claude | Codex | Antigravity |
//! |---|---|---|---|
//! | Methods offered | Claude subscription, Anthropic Console; and Bruk's own: an API key, Amazon Bedrock, Google Vertex AI | your Codex login (linked), ChatGPT device code, ChatGPT in the browser, API key | Google login, Gemini Enterprise, Agent Platform |
//! | How | runs the method's terminal command, which opens the browser itself and waits for the callback; Bruk's own start Claude with the key or the cloud settings in its environment | `authenticate`: the device code comes as a URL elicitation; the browser login is opened by the adapter and waits on port 1455; the key goes in `_meta["api-key"]` | `authenticate`, which prints the Google sign-in URL on stderr for Bruk to open |
//! | URLs | shown only (already opened) | the device page and code shown; the browser login's URL shown only | opened by Bruk, and shown |
//! | Cancel | stops the command | `$/cancel_request` (frees port 1455), or declines the elicitation | `$/cancel_request` |
//! | Where the login lives | a keychain item named from Bruk's private config folder: Bruk's own; an API key in a Keychain item of Bruk's, cloud logins with the AWS or Google CLI | Bruk's private `CODEX_HOME`, or the user's `auth.json` (in their `CODEX_HOME` or `~/.codex`) linked into it, kept in the file store; never a login the user's Codex keeps in the keyring | the login keychain, machine-wide, shared with every app that runs the server |
//! | Signing out | ACP `logout`, and Bruk forgets its own method and key | a linked login only loses its link; Bruk's own gets ACP `logout` | ACP `logout` |
//! | Sign-in errors (`classify_error`) | `-32000` for a session refused for its organization isn't a sign-out; Bedrock or Vertex credentials failing (`-32603`) are | `-32000` from `authenticate` is a failed sign-in; a session codex-acp logged out of (`-32603`) is a sign-out | only `logged_out`, `onboarding_failed` and no method chosen are sign-outs; a sign-in it starts by itself, or a reply saying the login is lost, are too |
//!
//! When a new version of an agent changes how it signs in, re-check its module here against the
//! spike notes ("Claude ACP adapter", "Codex ACP adapter" and "Antigravity ACP server: observed
//! behaviour and workarounds").

pub mod antigravity;
pub mod claude;
pub mod codex;

use factory_module_api::{
    ModuleContext, ModuleError,
    agent::{AgentStatus, AuthMethod, AuthMethodKind, AuthStatus, InstallStatus},
};

use crate::client::AgentInfo;

/// Test hosts use scripted agents. Block a real adapter even when a fixture contains
/// a complete installation, before a status check could discover an account.
pub fn require_live(ctx: &ModuleContext) -> Result<(), ModuleError> {
    if ctx.host().provider_logins.allows_live() {
        Ok(())
    } else {
        Err(ModuleError::denied(
            "Live providers are disabled in this isolated test.",
        ))
    }
}

/// A provider whose login cannot be isolated in this host.
pub fn unavailable(reason: impl Into<String>) -> AgentStatus {
    let reason = reason.into();
    AgentStatus::new(
        InstallStatus::NotInstalled {
            download_preview: None,
        },
        AuthStatus::needs_sign_in(reason, []),
    )
}

/// The methods `info` lists that `kind` draws, in the order of `order` (methods it doesn't name
/// go last, in the agent's order).
pub(crate) fn offered_methods(
    info: &AgentInfo,
    order: &[&str],
    kind: impl Fn(&str) -> Option<AuthMethodKind>,
) -> Vec<AuthMethod> {
    let mut methods: Vec<(usize, AuthMethod)> = info
        .auth_methods
        .iter()
        .filter_map(|method| {
            let kind = kind(&method.id)?;
            let rank = order
                .iter()
                .position(|id| *id == method.id)
                .unwrap_or(order.len());
            Some((rank, method.to_auth_method(kind)))
        })
        .collect();
    methods.sort_by_key(|(rank, _)| *rank);
    methods.into_iter().map(|(_, method)| method).collect()
}

/// `status` with where its login lives, when it's signed in.
pub(crate) fn stored(
    status: AuthStatus,
    shared_machine_wide: bool,
    linked_login: bool,
) -> AuthStatus {
    match status {
        AuthStatus::SignedIn {
            method_id,
            account_label,
            plan,
            ..
        } => AuthStatus::SignedIn {
            method_id,
            account_label,
            plan,
            shared_machine_wide,
            linked_login,
        },
        other => other,
    }
}

fn identity_changed(provider: &str) -> factory_module_api::agent::AgentError {
    factory_module_api::agent::AgentError::AuthRequired {
        message: format!(
            "{provider} reported a different account or workspace. Restore the original login or add a new account in Settings › Providers."
        ),
    }
}

/// Verify only stable account fields, never labels, plans, tokens or API keys.
/// Keep digests inside the selected account so reconnecting a different
/// identity cannot expose an existing conversation.
pub fn check_reported_identity(
    provider: &str,
    home: &std::path::Path,
    account_id: Option<&str>,
    reported: Option<&crate::client::AcpAuthStatus>,
) -> Result<(), factory_module_api::agent::AgentError> {
    use crate::client::AcpAuthStatus;
    use factory_module_api::agent::AgentError;
    use sha2::{Digest, Sha256};
    use std::{fs, io};
    let unreadable = || AgentError::AuthRequired {
        message: format!(
            "Bruk couldn't verify the selected {provider} login. Check its account folder."
        ),
    };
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
        ("account", account_id),
        ("identity", email.as_deref()),
        ("workspace", org),
    ] {
        let Some(value) = value.filter(|value| !value.trim().is_empty()) else {
            continue;
        };
        let file = home.join(format!(".bruk-{field}"));
        let digest = format!("{:x}", Sha256::digest(value.trim().as_bytes()));
        match fs::read_to_string(&file) {
            Ok(expected) if expected != digest => return Err(identity_changed(provider)),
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
