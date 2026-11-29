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

use factory_module_api::agent::{AuthEvent, AuthMethod, AuthMethodKind, AuthStatus};

use crate::client::{AcpAuthStatus, AgentInfo, UrlOpening, url_events};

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
