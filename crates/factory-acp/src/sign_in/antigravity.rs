//! Antigravity (`agy_acp_server`).
//!
//! - A session won't start until a sign-in method is chosen, with `authenticate` (or `auth.type`
//!   in its `settings.json`, which the module writes after signing in).
//! - The Google login (`oauth-personal`) prints its sign-in URL on stderr and finishes in the
//!   browser, with a localhost redirect. It doesn't open the browser itself, so Bruk does: the
//!   client's default
//!   [`sign_in_output_events`](crate::client::AcpAdapter::sign_in_output_events) turns each URL
//!   it prints during `authenticate` into an [`AuthEvent::open_url`](factory_module_api::agent::AuthEvent::open_url).
//!   Leave that hook alone, or call [`sign_in_output_events`] from it.
//! - The token goes in the macOS login keychain (service `gemini`, account `antigravity-acp`),
//!   whatever `GEMINI_HOME` says: it is shared machine-wide with every app that runs this server,
//!   so the status says so ([`auth_status`]).
//! - `gemini-api-key` is left out until it's known how the key reaches the server.
//! - **Sign-in errors** ([`classify_error`], checked against 1.5.2): the server answers `-32000`
//!   for every failure to authenticate, with what went wrong in `data.reason`, and for settings
//!   problems with only a message. Only a login that's gone (`logged_out`), onboarding that failed
//!   (`onboarding_failed`) and no sign-in method chosen ([`NO_METHOD`]) are fixed by signing in;
//!   a Gemini Enterprise licence failure (`ge_license_failed`, a network failure included) or a
//!   settings problem isn't.
//! - **A login it can't refresh**: opening a session (or a turn) with an expired or revoked
//!   refresh token starts a Google sign-in by itself, opening the browser with Python's
//!   `webbrowser` and waiting up to 300 s, and prints [`SIGN_IN_PROMPT`] on stderr. A session's
//!   server gets [`NO_BROWSER`], which `webbrowser` runs instead of a browser, so the module
//!   only has to notice the prompt ([`starts_sign_in`]). A login revoked mid-session ends the
//!   turn normally instead, with the server's error as its last message, which says so
//!   ([`reply_reports_lost_login`]).

use factory_module_api::agent::{AgentError, AuthEvent, AuthMethod, AuthMethodKind, AuthStatus};
use serde_json::Value;

use crate::client::{AcpAuthStatus, AgentInfo, ErrorContext, RpcError, UrlOpening, url_events};

/// Google login: the URL is printed on stderr for Bruk to open.
pub const GOOGLE_LOGIN: &str = "oauth-personal";
/// Gemini Enterprise; needs `gcp.project` and `gcp.location` in its settings.
pub const ENTERPRISE_LOGIN: &str = "oauth-business";
/// Agent Platform (formerly Vertex AI).
pub const AGENT_PLATFORM: &str = "agent-platform";
/// A Gemini API key. Not offered (see the [module docs](self)).
pub const API_KEY: &str = "gemini-api-key";

/// How Bruk draws one of Antigravity's methods; `None` for one it doesn't offer.
pub fn method_kind(method_id: &str) -> Option<AuthMethodKind> {
    match method_id {
        GOOGLE_LOGIN => Some(AuthMethodKind::BrowserOAuth),
        ENTERPRISE_LOGIN => Some(AuthMethodKind::EnterpriseOAuth),
        AGENT_PLATFORM => Some(AuthMethodKind::Other),
        _ => None,
    }
}

/// The methods to offer, Google login first.
pub fn methods(info: &AgentInfo) -> Vec<AuthMethod> {
    super::offered_methods(
        info,
        &[GOOGLE_LOGIN, ENTERPRISE_LOGIN, AGENT_PLATFORM],
        method_kind,
    )
}

/// What to show for a line the server prints while signing in: its URLs, for Bruk to open.
pub fn sign_in_output_events(line: &str) -> Vec<AuthEvent> {
    url_events(line, UrlOpening::HostOpens)
}

/// The status for Bruk: a login is always shared machine-wide.
pub fn auth_status(status: &AcpAuthStatus, methods: Vec<AuthMethod>) -> AuthStatus {
    super::stored(status.to_auth_status(methods), true, false)
}

/// The `data.reason`s of a `-32000` that signing in fixes: the login was cleared
/// (`logged_out`), or onboarding after the Google login failed (`onboarding_failed`, which
/// clears it). Every other reason (`ge_license_failed` and the other Gemini Enterprise ones)
/// isn't fixed by signing in.
pub const SIGN_IN_REASONS: &[&str] = &["logged_out", "onboarding_failed"];

/// How antigravity-acp 1.5.2's message for a `-32000` without a reason begins when no sign-in
/// method is chosen, which signing in fixes. Its other messages without a reason are settings
/// problems (`settings.json` that can't be read, an unknown or unusable `auth.type`, a gateway
/// that can't be used), which signing in doesn't fix.
pub const NO_METHOD: &str = "No authentication method selected.";

/// ACP's own wording for `-32000`, with nothing of the server's added.
const BARE_AUTH_REQUIRED: &str = "Authentication required";

/// What the server prints on stderr when it starts a Google sign-in (antigravity-acp 1.5.2), in
/// `authenticate` or by itself, with a login it can't refresh, while opening a session or during
/// a turn.
pub const SIGN_IN_PROMPT: &str = "Open the following link to authenticate the ACP server:";

/// The variable a session's server gets so that the sign-in it may start by itself never opens a
/// browser: Python's `webbrowser`, which it opens the page with, runs `BROWSER` instead, and
/// `true` does nothing.
pub const NO_BROWSER: (&str, &str) = ("BROWSER", "/usr/bin/true");

/// How antigravity-acp 1.5.2 words a turn's failure, which it sends as the turn's last message,
/// when it isn't an API error it can read (`Agent execution error: …`).
pub const EXECUTION_ERROR: &str = "Agent execution error:";

/// What the server's error says when the login a turn used was revoked mid-session
/// (antigravity-acp 1.5.2): its model proxy's answer when it can't get a token, or Google's 401, as
/// the server words them.
pub const LOST_LOGIN_REPLIES: &[&str] = &[
    "Failed to acquire OAuth token",
    "Request had invalid authentication credentials.",
];

/// Whether a line the server printed on stderr is the start of a Google sign-in
/// ([`SIGN_IN_PROMPT`]).
pub fn starts_sign_in(line: &str) -> bool {
    line.contains(SIGN_IN_PROMPT)
}

/// Whether the server's error, which it sends as a failed turn's last message, says that the login
/// the turn used no longer works ([`LOST_LOGIN_REPLIES`]): the whole message, as the server words
/// a turn's failure, not the model quoting it. Only for a message known to be the server's error
/// (the module checks that the server logged one during the turn): a reply can start the same way.
pub fn reply_reports_lost_login(text: &str) -> bool {
    let text = text.trim_start();
    match text.strip_prefix(EXECUTION_ERROR) {
        Some(raw) => LOST_LOGIN_REPLIES.iter().any(|reply| raw.contains(reply)),
        None => LOST_LOGIN_REPLIES
            .iter()
            .any(|reply| text.starts_with(reply)),
    }
}

/// Corrects what Bruk makes of the server's `-32000`, for
/// [`AcpAdapter::classify_error`](crate::client::AcpAdapter::classify_error): only
/// [`SIGN_IN_REASONS`] and no sign-in method chosen ([`NO_METHOD`]) mean it isn't signed in.
/// The rest fail as errors, with the server's message. `None` leaves the error to the usual
/// rules.
pub fn classify_error(error: &RpcError, _context: &ErrorContext<'_>) -> Option<AgentError> {
    if error.code != RpcError::AUTH_REQUIRED {
        return None;
    }
    let data = error.data.as_ref();
    let field = |key: &str| data.and_then(|data| data.get(key)).and_then(Value::as_str);
    let signed_out = match (field("reason"), field("message")) {
        (Some(reason), _) => SIGN_IN_REASONS.contains(&reason),
        (None, Some(message)) => message.trim_start().starts_with(NO_METHOD),
        // ACP's bare wording is the general sign of a sign-out; a message of the server's own
        // without data is a settings problem's (a missing `GEMINI_API_KEY`).
        (None, None) => {
            let message = error.message.trim();
            message == BARE_AUTH_REQUIRED || message.starts_with(NO_METHOD)
        }
    };
    if signed_out {
        return None;
    }
    let message = field("message")
        .filter(|message| !message.trim().is_empty())
        .unwrap_or(&error.message);
    Some(AgentError::other(message.trim()))
}

#[cfg(test)]
mod tests {
    use factory_module_api::agent::AuthEvent;
    use serde_json::json;

    use super::*;
    use crate::client::AcpAuthState;

    #[test]
    fn google_login_comes_first_and_the_api_key_is_left_out() {
        let info = AgentInfo::from_initialize(json!({
            "protocolVersion": 1,
            "authMethods": [
                { "id": "gemini-api-key", "name": "API key" },
                { "id": "agent-platform", "name": "Agent Platform" },
                { "id": "oauth-business", "name": "Gemini Enterprise" },
                { "id": "oauth-personal", "name": "Sign in with Google" },
            ],
        }));
        let methods = methods(&info);
        let ids: Vec<_> = methods.iter().map(|method| method.id.as_str()).collect();
        assert_eq!(ids, [GOOGLE_LOGIN, ENTERPRISE_LOGIN, AGENT_PLATFORM]);
        assert_eq!(methods[0].kind, AuthMethodKind::BrowserOAuth);
        assert_eq!(methods[1].kind, AuthMethodKind::EnterpriseOAuth);
    }

    fn context() -> ErrorContext<'static> {
        ErrorContext {
            method: "session/new",
            mcp_servers: &[],
            opening: true,
        }
    }

    #[test]
    fn only_a_login_thats_gone_counts_as_signed_out() {
        // How antigravity-acp 1.5.2 answers a session it can't start for want of a login.
        let reason = |reason: &str, message: &str| {
            RpcError::new(RpcError::AUTH_REQUIRED, message).with_data(json!({ "reason": reason }))
        };
        for signed_out in [
            reason(
                "logged_out",
                "Logged out. Sign in again to continue; the previous session's credentials were cleared.",
            ),
            reason("onboarding_failed", "Onboarding failed: ineligible account"),
            RpcError::new(RpcError::AUTH_REQUIRED, "Authentication required").with_data(json!({
                "message": "No authentication method selected. Either call the `authenticate` method (supports oauth-personal, gemini-api-key, agent-platform), or set `auth.type` in settings.json."
            })),
        ] {
            assert_eq!(classify_error(&signed_out, &context()), None, "{signed_out}");
        }

        // Signing in again doesn't fix a licence that can't be had, or the network.
        let licence = reason(
            "ge_license_failed",
            "Gemini Enterprise license resolution failed to reach the backend: timed out",
        );
        assert_eq!(
            classify_error(&licence, &context()),
            Some(AgentError::other(
                "Gemini Enterprise license resolution failed to reach the backend: timed out"
            ))
        );
        // Nor a settings problem, which comes with only a message.
        let settings = RpcError::new(RpcError::AUTH_REQUIRED, "Authentication required").with_data(
            json!({ "message": "settings.json (/x/settings.json) could not be read, so no auth method was selected: bad JSON. Fix the file and start a new session." }),
        );
        assert_eq!(
            classify_error(&settings, &context()),
            Some(AgentError::other(
                "settings.json (/x/settings.json) could not be read, so no auth method was selected: bad JSON. Fix the file and start a new session."
            ))
        );
        let api_key = RpcError::new(
            RpcError::AUTH_REQUIRED,
            "auth.type is set to 'gemini-api-key' in settings.json (/x) but the GEMINI_API_KEY environment variable is not set.",
        );
        assert!(matches!(
            classify_error(&api_key, &context()),
            Some(AgentError::Other { .. })
        ));
        // A bare `-32000` is the general sign of a sign-out.
        assert_eq!(
            classify_error(
                &RpcError::new(RpcError::AUTH_REQUIRED, "Authentication required"),
                &context()
            ),
            None
        );
        // Other codes are left to the usual rules.
        assert_eq!(
            classify_error(&RpcError::new(RpcError::INTERNAL_ERROR, "boom"), &context()),
            None
        );
    }

    #[test]
    fn the_sign_in_it_starts_and_a_login_lost_mid_turn_are_recognised() {
        assert!(starts_sign_in(
            "Open the following link to authenticate the ACP server: https://accounts.google.com/o/oauth2/v2/auth?x=1"
        ));
        assert!(!starts_sign_in("listening on stdio"));

        // The server's error: the proxy's answer, as the server words a failure it can't read, or the
        // API message.
        assert!(reply_reports_lost_login(
            "Agent execution error: rpc error: code = Unknown desc = 500 Internal Server Error: Failed to acquire OAuth token"
        ));
        assert!(reply_reports_lost_login("Failed to acquire OAuth token"));
        // Google's 401, as the server reads it out of the API error.
        assert!(reply_reports_lost_login(
            "Request had invalid authentication credentials. Expected OAuth 2 access token, login cookie or other valid authentication credential."
        ));
        // Text that only quotes it, or another failure, isn't.
        assert!(!reply_reports_lost_login(
            "The log says \"Failed to acquire OAuth token\" when the proxy can't refresh."
        ));
        assert!(!reply_reports_lost_login(
            "Agent execution error: model overloaded"
        ));
    }

    #[test]
    fn printed_urls_are_for_bruk_to_open_and_logins_are_machine_wide() {
        assert_eq!(
            sign_in_output_events(
                "Please visit https://accounts.google.com/o/oauth2/auth?client_id=x&state=y to sign in."
            ),
            [AuthEvent::open_url(
                "https://accounts.google.com/o/oauth2/auth?client_id=x&state=y"
            )]
        );
        let signed_in = auth_status(&AcpAuthStatus::new(AcpAuthState::Authenticated), Vec::new());
        assert!(matches!(
            signed_in,
            AuthStatus::SignedIn {
                shared_machine_wide: true,
                linked_login: false,
                ..
            }
        ));
        assert_eq!(
            auth_status(
                &AcpAuthStatus::new(AcpAuthState::Unauthenticated),
                Vec::new()
            ),
            AuthStatus::signed_out([])
        );
    }
}
