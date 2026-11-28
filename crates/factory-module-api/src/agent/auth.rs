//! Signing in to an agent.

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
        /// The login is shared with the user's own copy of the agent (it lives in their keychain
        /// or home folder), so signing out here signs them out there too.
        #[serde(default)]
        shared_machine_wide: bool,
    },
    SignedOut {
        #[serde(default)]
        methods: Vec<AuthMethod>,
    },
    /// The module couldn't tell (the agent isn't installed yet, say).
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
        }
    }

    pub fn signed_out(methods: impl IntoIterator<Item = AuthMethod>) -> Self {
        Self::SignedOut {
            methods: methods.into_iter().collect(),
        }
    }

    pub fn is_signed_in(&self) -> bool {
        matches!(self, Self::SignedIn { .. })
    }

    /// The methods offered for signing in.
    pub fn methods(&self) -> &[AuthMethod] {
        match self {
            Self::SignedOut { methods } | Self::Unknown { methods, .. } => methods,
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
    #[serde(default)]
    pub timeout_secs: Option<u64>,
}

impl SignInRequest {
    pub fn new(method_id: impl Into<String>) -> Self {
        Self {
            method_id: method_id.into(),
            secret_input: None,
            timeout_secs: None,
        }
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
    /// Open this URL in the browser.
    OpenUrl { url: String },
    /// Show this code and where to enter it.
    DeviceCode {
        code: String,
        verification_url: String,
    },
    /// Progress, for people (`"Waiting for the browser…"`).
    Status { message: String },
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
