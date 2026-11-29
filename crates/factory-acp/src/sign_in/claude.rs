//! Claude (`claude-agent-acp`).
//!
//! - `initialize` lists no methods unless the client advertises terminal sign-in
//!   ([`ClientOptions::with_terminal_auth`](crate::client::ClientOptions::with_terminal_auth)).
//!   Then each method names a command in `_meta["terminal-auth"]`:
//!   `claude-agent-acp --cli auth login --claudeai` (or `--console`).
//! - `authenticate` doesn't sign in; the command does. Run without a terminal, it opens the
//!   browser, prints the sign-in URL, waits for the localhost callback, prints "Login successful."
//!   and exits 0. [`AcpConnection::sign_in`](crate::client::AcpConnection::sign_in) runs it with
//!   [`sign_in_options`], so its URL is only shown, and reads `auth/status` afterwards.
//! - Over SSH or with `NO_BROWSER` the subscription method becomes `claude-login`, the
//!   interactive `claude /login`, which needs a terminal Bruk doesn't have. It isn't offered.
//! - The login is Bruk's own: a keychain item named from the private `CLAUDE_CONFIG_DIR`, apart
//!   from the user's Claude Code. ACP `logout` deletes it.

use std::time::Duration;

use factory_module_api::agent::{AuthMethod, AuthMethodKind, AuthStatus};

use crate::client::{AcpAuthStatus, AgentInfo, SignInOptions, UrlOpening};

/// A Claude subscription (Pro, Max, Team or Enterprise).
pub const SUBSCRIPTION_LOGIN: &str = "claude-ai-login";
/// An Anthropic Console account, billed per API use.
pub const CONSOLE_LOGIN: &str = "console-login";
/// What [`SUBSCRIPTION_LOGIN`] becomes over SSH or with `NO_BROWSER`: interactive, so not offered.
pub const INTERACTIVE_LOGIN: &str = "claude-login";

/// How Bruk draws one of Claude's methods; `None` for one it doesn't offer.
pub fn method_kind(method_id: &str) -> Option<AuthMethodKind> {
    match method_id {
        SUBSCRIPTION_LOGIN | CONSOLE_LOGIN => Some(AuthMethodKind::BrowserOAuth),
        _ => None,
    }
}

/// The methods to offer, the subscription first. Only methods with a terminal command can be
/// run.
pub fn methods(info: &AgentInfo) -> Vec<AuthMethod> {
    let runnable = |method_id: &str| {
        info.auth_method(method_id)
            .is_some_and(|method| method.terminal.is_some())
            .then(|| method_kind(method_id))
            .flatten()
    };
    super::offered_methods(info, &[SUBSCRIPTION_LOGIN, CONSOLE_LOGIN], runnable)
}

/// How to sign in: the login command opens the browser itself, so its URLs are only shown.
pub fn sign_in_options(timeout: Option<Duration>) -> SignInOptions {
    SignInOptions::new(timeout).with_terminal_urls(UrlOpening::AlreadyOpened)
}

/// The status for Bruk. The login is Bruk's own, kept apart from the user's Claude Code.
pub fn auth_status(status: &AcpAuthStatus, methods: Vec<AuthMethod>) -> AuthStatus {
    super::stored(status.to_auth_status(methods), false, false)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn only_methods_with_a_command_are_offered() {
        let terminal = |args: &[&str]| json!({ "terminal-auth": { "command": "/opt/claude-agent-acp", "args": args } });
        let info = AgentInfo::from_initialize(json!({
            "protocolVersion": 1,
            "authMethods": [
                { "id": "console-login", "name": "Anthropic Console",
                  "_meta": terminal(&["--cli", "auth", "login", "--console"]) },
                { "id": "claude-ai-login", "name": "Claude subscription",
                  "_meta": terminal(&["--cli", "auth", "login", "--claudeai"]) },
                { "id": "claude-login", "name": "Log in", "_meta": terminal(&["/login"]) },
                { "id": "something-else", "name": "Other" },
            ],
        }));
        let ids: Vec<_> = methods(&info).into_iter().map(|method| method.id).collect();
        assert_eq!(ids, [SUBSCRIPTION_LOGIN, CONSOLE_LOGIN]);

        let bare = AgentInfo::from_initialize(json!({
            "protocolVersion": 1,
            "authMethods": [{ "id": "claude-ai-login", "name": "Claude subscription" }],
        }));
        assert!(methods(&bare).is_empty());
        assert_eq!(
            sign_in_options(None).terminal_urls,
            UrlOpening::AlreadyOpened
        );
    }
}
