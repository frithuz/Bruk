//! Errors the module host returns to the rest of Bruk.

use factory_module_api::{
    AgentProviderId, ModuleError, agent::AgentError, services::StorageError, settings::FieldProblem,
};

/// Why the host couldn't do what Bruk asked.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum HostError {
    /// No loaded module provides this agent (it isn't built in, or its module failed to load).
    #[error("no module provides the agent `{0}`")]
    UnknownAgent(AgentProviderId),
    /// The agent leaves files in the workspace and the run is in the user's own checkout:
    /// show `warning` and open the session again with
    /// [`SessionRequest::with_user_checkout_confirmed`](crate::SessionRequest::with_user_checkout_confirmed).
    #[error("{warning}")]
    CheckoutWarning { warning: String },
    /// The session's workspace couldn't be prepared or checked.
    #[error("{0}")]
    Workspace(String),
    /// Values that don't fit the agent's settings page.
    #[error("{}", .0.iter().map(ToString::to_string).collect::<Vec<_>>().join("; "))]
    InvalidSettings(Vec<FieldProblem>),
    #[error(transparent)]
    Agent(#[from] AgentError),
    #[error(transparent)]
    Module(#[from] ModuleError),
    #[error(transparent)]
    Storage(#[from] StorageError),
    /// The session was closed.
    #[error("the session has ended")]
    SessionClosed,
    /// The agent is already signing in. Cancel that sign-in
    /// ([`ModuleHost::cancel_sign_in`](crate::ModuleHost::cancel_sign_in)) or wait for it.
    #[error("already signing in to `{0}`: finish or cancel that sign-in first")]
    SignInInProgress(AgentProviderId),
    /// The host has shut down (Bruk is quitting).
    #[error("Bruk's modules have shut down")]
    ShutDown,
}

impl HostError {
    /// Whether the call stopped because it was cancelled.
    pub fn is_cancelled(&self) -> bool {
        match self {
            Self::Agent(AgentError::Cancelled) => true,
            Self::Module(err) => err.is_cancelled(),
            _ => false,
        }
    }
}
