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
//! - **An API key, Amazon Bedrock and Google Vertex AI** (0.113.0): `authenticate` takes only a
//!   gateway (`gateway`, `gateway-bedrock`, offered to clients that ask), and the bundled CLI's
//!   `auth login` takes no key. Both read them from the environment the adapter starts with, as
//!   Claude Code does: `ANTHROPIC_API_KEY`, or `CLAUDE_CODE_USE_BEDROCK` (with `AWS_REGION` and
//!   `AWS_PROFILE`, and the AWS credentials in `~/.aws`) or `CLAUDE_CODE_USE_VERTEX` (with
//!   `CLOUD_ML_REGION` and `ANTHROPIC_VERTEX_PROJECT_ID`, and Google's application default
//!   credentials). So Bruk offers them as methods of its own ([`API_KEY_LOGIN`],
//!   [`BEDROCK_LOGIN`], [`VERTEX_LOGIN`]): the module keeps the key in the Keychain, or the cloud
//!   settings on its page, and starts the adapter with them. `auth/status` runs
//!   `claude auth status` in that environment and names what it found: the account's
//!   `_meta.claudeCode.kind` is `api_key` (label "Anthropic API key") or `external` ("AWS
//!   Bedrock", "Google Vertex AI"), which [`reports_login`] checks. A key helper (`apiKeyHelper`),
//!   Microsoft Foundry and the cloud credential refresh commands aren't offered.

use std::time::Duration;

use factory_module_api::agent::{AuthMethod, AuthMethodKind, AuthStatus};

use crate::client::{AcpAuthStatus, AgentInfo, SignInOptions, UrlOpening};

/// A Claude subscription (Pro, Max, Team or Enterprise).
pub const SUBSCRIPTION_LOGIN: &str = "claude-ai-login";
/// An Anthropic Console account, billed per API use.
pub const CONSOLE_LOGIN: &str = "console-login";
/// What [`SUBSCRIPTION_LOGIN`] becomes over SSH or with `NO_BROWSER`: interactive, so not offered.
pub const INTERACTIVE_LOGIN: &str = "claude-login";
/// Not one of Claude's methods but Bruk's: an Anthropic API key, kept in the Keychain and given to
/// Claude as `ANTHROPIC_API_KEY`.
pub const API_KEY_LOGIN: &str = "bruk-claude-api-key";
/// Bruk's: Claude through Amazon Bedrock (`CLAUDE_CODE_USE_BEDROCK`).
pub const BEDROCK_LOGIN: &str = "bruk-claude-bedrock";
/// Bruk's: Claude through Google Vertex AI (`CLAUDE_CODE_USE_VERTEX`).
pub const VERTEX_LOGIN: &str = "bruk-claude-vertex";

/// How Bruk draws one of Claude's methods, or one of its own; `None` for one it doesn't offer.
pub fn method_kind(method_id: &str) -> Option<AuthMethodKind> {
    match method_id {
        SUBSCRIPTION_LOGIN | CONSOLE_LOGIN => Some(AuthMethodKind::BrowserOAuth),
        API_KEY_LOGIN => Some(AuthMethodKind::ApiKey),
        BEDROCK_LOGIN | VERTEX_LOGIN => Some(AuthMethodKind::Other),
        _ => None,
    }
}

/// The methods to offer: the subscription and the Console, when the adapter lists them with a
/// terminal command to run, then Bruk's own ([`own_methods`]), which need nothing from it.
pub fn methods(info: &AgentInfo) -> Vec<AuthMethod> {
    let runnable = |method_id: &str| {
        info.auth_method(method_id)
            .is_some_and(|method| method.terminal.is_some())
            .then(|| method_kind(method_id))
            .flatten()
            .filter(|kind| *kind == AuthMethodKind::BrowserOAuth)
    };
    let mut methods = super::offered_methods(info, &[SUBSCRIPTION_LOGIN, CONSOLE_LOGIN], runnable);
    methods.extend(own_methods());
    methods
}

/// Bruk's own methods: an API key, Amazon Bedrock and Google Vertex AI.
pub fn own_methods() -> [AuthMethod; 3] {
    [
        AuthMethod::new(API_KEY_LOGIN, "Anthropic API key", AuthMethodKind::ApiKey)
            .with_description(
                "A key from the Anthropic Console, billed per use. Bruk keeps it in your Keychain and starts Claude with it as ANTHROPIC_API_KEY.",
            ),
        AuthMethod::new(BEDROCK_LOGIN, "Amazon Bedrock", AuthMethodKind::Other).with_description(
            "Claude through your AWS account, in the region and with the profile set under Amazon Bedrock below. Sign in with the AWS CLI first (aws sso login, say).",
        ),
        AuthMethod::new(VERTEX_LOGIN, "Google Vertex AI", AuthMethodKind::Other).with_description(
            "Claude through your Google Cloud project, with the project and region set under Google Vertex AI below. Sign in with gcloud auth application-default login first.",
        ),
    ]
}

/// Whether `status` shows Claude using the login `method_id` makes: an API key for
/// [`API_KEY_LOGIN`], Bedrock or Vertex for theirs. Any login counts for Claude's own methods,
/// which it doesn't tell apart.
pub fn reports_login(method_id: &str, status: &AcpAuthStatus) -> bool {
    if !status.is_signed_in() {
        return false;
    }
    let account = status.active_account();
    let kind = status.account_kind.as_deref();
    let label = account.map_or(String::new(), |account| account.label.to_lowercase());
    match method_id {
        API_KEY_LOGIN => kind.map_or(label.contains("api key"), |kind| kind == "api_key"),
        BEDROCK_LOGIN => kind.is_none_or(|kind| kind == "external") && label.contains("bedrock"),
        VERTEX_LOGIN => kind.is_none_or(|kind| kind == "external") && label.contains("vertex"),
        _ => true,
    }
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
        assert_eq!(
            ids,
            [
                SUBSCRIPTION_LOGIN,
                CONSOLE_LOGIN,
                API_KEY_LOGIN,
                BEDROCK_LOGIN,
                VERTEX_LOGIN
            ]
        );

        // Bruk's own need nothing from the adapter.
        let bare = AgentInfo::from_initialize(json!({
            "protocolVersion": 1,
            "authMethods": [{ "id": "claude-ai-login", "name": "Claude subscription" }],
        }));
        let kinds: Vec<_> = methods(&bare)
            .into_iter()
            .map(|method| (method.id, method.kind))
            .collect();
        assert_eq!(
            kinds,
            [
                (API_KEY_LOGIN.to_owned(), AuthMethodKind::ApiKey),
                (BEDROCK_LOGIN.to_owned(), AuthMethodKind::Other),
                (VERTEX_LOGIN.to_owned(), AuthMethodKind::Other),
            ]
        );
        assert_eq!(
            sign_in_options(None).terminal_urls,
            UrlOpening::AlreadyOpened
        );
    }

    /// `auth/status` as claude-agent-acp answers it for a login of `kind` labelled `label`.
    fn reported(kind: &str, label: &str) -> AcpAuthStatus {
        let mut status = AcpAuthStatus::default();
        status.merge_standard(&json!({
            "state": "authenticated",
            "accounts": [{ "label": label, "active": true, "_meta": { "claudeCode": { "kind": kind } } }],
        }));
        status
    }

    #[test]
    fn the_status_has_to_show_the_login_bruk_made() {
        let key = reported("api_key", "Anthropic API key");
        let bedrock = reported("external", "AWS Bedrock");
        let vertex = reported("external", "Google Vertex AI");
        let subscription = reported("account", "Claude Max");
        assert!(reports_login(API_KEY_LOGIN, &key));
        assert!(!reports_login(API_KEY_LOGIN, &subscription));
        assert!(reports_login(BEDROCK_LOGIN, &bedrock));
        assert!(!reports_login(BEDROCK_LOGIN, &vertex));
        assert!(reports_login(VERTEX_LOGIN, &vertex));
        assert!(!reports_login(VERTEX_LOGIN, &key));
        // Claude's own logins aren't told apart.
        assert!(reports_login(SUBSCRIPTION_LOGIN, &subscription));
        assert!(reports_login(CONSOLE_LOGIN, &key));
        // Nothing is reported for a status that isn't signed in.
        let signed_out = AcpAuthStatus::new(crate::client::AcpAuthState::Unauthenticated);
        assert!(!reports_login(API_KEY_LOGIN, &signed_out));
        assert!(!reports_login(SUBSCRIPTION_LOGIN, &signed_out));
    }
}
