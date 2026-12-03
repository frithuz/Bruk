//! Signing in to an agent.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::secret::SecretString;

/// How a sign-in method works, so the host can draw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum AuthMethodKind {
    /// Opens a browser; see [`AuthEvent::OpenUrl`].
    BrowserOAuth,
    /// Shows a code to enter on another page; see [`AuthEvent::DeviceCode`].
    DeviceCode,
    /// Asks for a key, sent as [`SignInRequest::secret_input`].
    ApiKey,
    EnterpriseOAuth,
    Other,
}

/// One way to sign in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct AuthMethod {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
    pub kind: AuthMethodKind,
}

impl AuthMethod {
    pub fn new(id: impl Into<String>, label: impl Into<String>, kind: AuthMethodKind) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            description: None,
            kind,
        }
    }
}

setters!(AuthMethod {
    with_description(description): some String;
});

/// Whether the agent is signed in.
///
/// The host acts on it: [`AuthStatus::SignedOut`] stops runs with a step of the agent ahead before
/// their next step (they wait for Resume), locks its chats as needing sign-in and holds back new
/// runs of workflows that use it, until it is signed in again; [`AuthStatus::Unknown`] never does,
/// since the agent may well be signed in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[non_exhaustive]
pub enum AuthStatus {
    SignedIn {
        #[serde(default)]
        method_id: Option<String>,
        /// Who is signed in (an email address or an organisation), for display.
        #[serde(default)]
        account_label: Option<String>,
        #[serde(default)]
        plan: Option<String>,
        /// The login is kept machine-wide (in the user's keychain or home folder) and shared with
        /// other apps that run the same agent, so signing out here signs them out too.
        #[serde(default)]
        shared_machine_wide: bool,
        /// The login is the user's own, linked into the agent's private folder rather than
        /// copied (Codex's `~/.codex/auth.json`). Signing out here only removes the link: the
        /// user stays signed in to their own copy of the agent.
        #[serde(default)]
        linked_login: bool,
    },
    /// It needs signing in: it has no login, or the module judges that the one it has can't work
    /// (a cloud sign-in missing a setting, or the agent reporting another login than the one
    /// chosen).
    SignedOut {
        #[serde(default)]
        methods: Vec<AuthMethod>,
        /// What it lacks, when there's more to say than that it isn't signed in, for people
        /// (`"Claude signs in with Amazon Bedrock, but its AWS region isn't set"`). Since API 0.3.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// The module couldn't tell (the agent isn't installed yet, say). It never holds a run or
    /// freezes a chat.
    Unknown {
        reason: String,
        #[serde(default)]
        methods: Vec<AuthMethod>,
    },
}

impl AuthStatus {
    /// [`AuthStatus::SignedIn`] with nothing else known.
    pub fn signed_in() -> Self {
        Self::SignedIn {
            method_id: None,
            account_label: None,
            plan: None,
            shared_machine_wide: false,
            linked_login: false,
        }
    }

    pub fn signed_out(methods: impl IntoIterator<Item = AuthMethod>) -> Self {
        Self::SignedOut {
            methods: methods.into_iter().collect(),
            reason: None,
        }
    }

    /// [`AuthStatus::SignedOut`] saying what it lacks: a login the module judges can't work.
    /// Since API 0.3.
    pub fn needs_sign_in(
        reason: impl Into<String>,
        methods: impl IntoIterator<Item = AuthMethod>,
    ) -> Self {
        Self::SignedOut {
            methods: methods.into_iter().collect(),
            reason: Some(reason.into()),
        }
    }

    pub fn is_signed_out(&self) -> bool {
        matches!(self, Self::SignedOut { .. })
    }

    /// Why it is signed out or unknown, when the module says.
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::SignedOut { reason, .. } => reason.as_deref(),
            Self::Unknown { reason, .. } => Some(reason),
            Self::SignedIn { .. } => None,
        }
    }

    pub fn is_signed_in(&self) -> bool {
        matches!(self, Self::SignedIn { .. })
    }

    /// The methods offered for signing in.
    pub fn methods(&self) -> &[AuthMethod] {
        match self {
            Self::SignedOut { methods, .. } | Self::Unknown { methods, .. } => methods,
            Self::SignedIn { .. } => &[],
        }
    }
}

/// What [`AgentProvider::sign_in`](super::AgentProvider::sign_in) should do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct SignInRequest {
    /// One of the [`AuthMethod::id`]s the status offered.
    pub method_id: String,
    /// What the user typed, for [`AuthMethodKind::ApiKey`].
    #[serde(default)]
    pub secret_input: Option<SecretString>,
    /// How long the whole sign-in may take, browser and device code included. The host always
    /// sets it ([`SignInRequest::DEFAULT_TIMEOUT_SECS`] unless asked for another), so an
    /// abandoned sign-in ends by itself; [`SignInRequest::timeout`] reads it.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

impl SignInRequest {
    /// How long a sign-in may take when nobody says otherwise: 15 minutes, as long as an OpenAI
    /// device code stays valid, and plenty for a browser login.
    pub const DEFAULT_TIMEOUT_SECS: u64 = 15 * 60;

    pub fn new(method_id: impl Into<String>) -> Self {
        Self {
            method_id: method_id.into(),
            secret_input: None,
            timeout_secs: None,
        }
    }

    /// How long the sign-in may take: [`SignInRequest::timeout_secs`], or
    /// [`SignInRequest::DEFAULT_TIMEOUT_SECS`] when it isn't set.
    pub fn timeout(&self) -> Duration {
        Duration::from_secs(self.timeout_secs.unwrap_or(Self::DEFAULT_TIMEOUT_SECS))
    }
}

setters!(SignInRequest {
    with_secret_input(secret_input): some SecretString;
    with_timeout_secs(timeout_secs): some_exact u64;
});

/// Something to show while signing in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
#[non_exhaustive]
pub enum AuthEvent {
    /// A page to sign in at. The host shows the URL so people can open it again or copy it, and
    /// opens it in the default browser unless `already_opened` is set.
    OpenUrl {
        url: String,
        /// The agent opened the page in the default browser itself (Claude's and Codex's logins
        /// do), so the host only shows the URL rather than opening a second tab. Leave it unset
        /// when the agent just prints the URL for someone else to open (Antigravity).
        #[serde(default)]
        already_opened: bool,
    },
    /// Show this code and where to enter it.
    DeviceCode {
        code: String,
        verification_url: String,
    },
    /// Progress, for people (`"Waiting for the browser…"`).
    Status { message: String },
}

impl AuthEvent {
    /// [`AuthEvent::OpenUrl`] for a page the host should open.
    pub fn open_url(url: impl Into<String>) -> Self {
        Self::OpenUrl {
            url: url.into(),
            already_opened: false,
        }
    }

    /// [`AuthEvent::OpenUrl`] for a page the agent has already opened, which the host only shows.
    pub fn already_opened_url(url: impl Into<String>) -> Self {
        Self::OpenUrl {
            url: url.into(),
            already_opened: true,
        }
    }
}

/// Receives [`AuthEvent`]s as sign-in goes. Closures `Fn(AuthEvent)` are sinks too.
pub trait AuthEventSink: Send + Sync {
    fn emit(&self, event: AuthEvent);
}

impl<F> AuthEventSink for F
where
    F: Fn(AuthEvent) + Send + Sync,
{
    fn emit(&self, event: AuthEvent) {
        self(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_url_says_whether_the_agent_opened_the_browser() {
        assert_eq!(
            serde_json::to_value(AuthEvent::open_url("https://example.com/login")).unwrap(),
            serde_json::json!({
                "event": "open_url",
                "url": "https://example.com/login",
                "already_opened": false,
            })
        );
        assert_eq!(
            serde_json::to_value(AuthEvent::already_opened_url("https://example.com/login"))
                .unwrap(),
            serde_json::json!({
                "event": "open_url",
                "url": "https://example.com/login",
                "already_opened": true,
            })
        );
    }

    #[test]
    fn statuses_from_before_linked_logins_read_as_not_linked() {
        let status: AuthStatus = serde_json::from_value(serde_json::json!({
            "state": "signed_in",
            "account_label": "me@example.com",
            "shared_machine_wide": true,
        }))
        .unwrap();
        assert_eq!(
            status,
            AuthStatus::SignedIn {
                method_id: None,
                account_label: Some("me@example.com".into()),
                plan: None,
                shared_machine_wide: true,
                linked_login: false,
            }
        );
    }

    #[test]
    fn a_sign_out_may_say_what_the_login_lacks() {
        let lacking = AuthStatus::needs_sign_in("the AWS region isn't set", []);
        assert!(lacking.is_signed_out());
        assert_eq!(lacking.reason(), Some("the AWS region isn't set"));
        let value = serde_json::to_value(&lacking).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "state": "signed_out",
                "methods": [],
                "reason": "the AWS region isn't set",
            })
        );
        assert_eq!(
            serde_json::from_value::<AuthStatus>(value).unwrap(),
            lacking
        );
        // A plain sign-out, as modules built before API 0.3 send it.
        let plain: AuthStatus =
            serde_json::from_value(serde_json::json!({ "state": "signed_out" })).unwrap();
        assert_eq!(plain, AuthStatus::signed_out([]));
        assert_eq!(plain.reason(), None);
        assert_eq!(
            serde_json::to_value(&plain).unwrap(),
            serde_json::json!({ "state": "signed_out", "methods": [] })
        );
    }

    #[test]
    fn sign_ins_without_a_timeout_get_the_default() {
        assert_eq!(
            SignInRequest::new("browser").timeout(),
            Duration::from_secs(SignInRequest::DEFAULT_TIMEOUT_SECS)
        );
        assert_eq!(
            SignInRequest::new("browser")
                .with_timeout_secs(30)
                .timeout(),
            Duration::from_secs(30)
        );
    }

    #[test]
    fn open_url_without_already_opened_is_for_the_host_to_open() {
        let event: AuthEvent = serde_json::from_value(serde_json::json!({
            "event": "open_url",
            "url": "https://example.com/login",
        }))
        .unwrap();
        assert_eq!(event, AuthEvent::open_url("https://example.com/login"));
    }
}
