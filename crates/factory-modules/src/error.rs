//! Errors the module host returns to the rest of Bruk.

use factory_module_api::{
    AgentProviderId, ModuleError, ModuleId, agent::AgentError, services::StorageError,
    settings::FieldProblem,
};

/// Why the host couldn't do what Bruk asked.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[non_exhaustive]
pub enum HostError {
    /// No loaded module provides this agent (it isn't built in, or its module failed to load).
    #[error("no module provides the agent `{0}`")]
    UnknownAgent(AgentProviderId),
    /// The module that provides the agent, or whose settings pane this is, is turned off in
    /// Settings › Modules.
    #[error("the {module} module is turned off: turn it on in Settings › Modules")]
    ModuleOff { module: String },
    /// No loaded module provides this issue source (`issues.backend`).
    #[error("no module provides the issue source `{0}`")]
    UnknownIssueSource(String),
    /// No loaded module provides the step type a workflow's `uses:` names (`step.type`).
    #[error("no module provides the step type `{0}`")]
    UnknownStepType(String),
    /// No module that is on lists the command (`<module id>/<command id>`).
    #[error("no module provides the command `{0}`")]
    UnknownCommand(String),
    /// No module that is on lists the view (`<module id>/<view id>`).
    #[error("no module provides the view `{0}`")]
    UnknownView(String),
    /// The module returned a view Bruk can't draw.
    #[error("the view `{view}` isn't one Bruk can draw: {message}")]
    InvalidView { view: String, message: String },
    /// A view action that doesn't fit the view people saw (a control it no longer has, say).
    #[error("{0}")]
    InvalidViewAction(String),
    /// A workflow step's inputs don't fit its step type, so it didn't run.
    #[error(
        "the inputs of this {step_type} step don't fit it: {}",
        problems.iter().map(ToString::to_string).collect::<Vec<_>>().join("; ")
    )]
    InvalidStepInputs {
        step_type: String,
        problems: Vec<FieldProblem>,
    },
    /// No module with this id is loaded.
    #[error("no module `{0}` is loaded")]
    UnknownModule(String),
    /// The module contributes no settings pane.
    #[error("module `{0}` has no settings pane")]
    NoSettingsPane(ModuleId),
    /// The module can't be turned off yet: one of its agents is running a session (a workflow
    /// step or chat turn) or opening one, installing or signing in, or the module is running a
    /// step, a sync or another call to its issue source, a command, a view or a settings pane
    /// action.
    #[error(
        "the {module} module is in use: turn it off once its workflow steps, chats, installs, sign-ins, issue syncs and other issue source calls, commands, views and settings pane actions have finished"
    )]
    ModuleBusy { module: String },
    /// The session's workspace couldn't be prepared or checked, or the repository tracks a file
    /// where the agent writes one of its own
    /// ([`WorkspaceSideEffects::git_exclude_paths`](factory_module_api::agent::WorkspaceSideEffects::git_exclude_paths)),
    /// which it would overwrite, so the session didn't open.
    #[error("{0}")]
    Workspace(String),
    /// Bruk couldn't serve the session the tools of its own it was given
    /// ([`SessionRequest::with_bruk_tools`](crate::SessionRequest::with_bruk_tools)).
    #[error("{0}")]
    BrukTools(String),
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

/// What a session that timed out while opening says, whatever its MCP servers were doing: "Claude
/// didn't open the session within 60 s". Steps and chats offer to try again.
pub fn open_timed_out_message(agent: &str, after_secs: Option<u64>) -> String {
    match after_secs {
        Some(secs) => format!("{agent} didn't open the session within {secs} s"),
        None => format!("{agent} didn't open the session in time"),
    }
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
