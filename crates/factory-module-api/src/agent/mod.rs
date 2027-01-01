//! The `agent.provider` contribution point: an agent Bruk can install, sign in to, configure,
//! and run sessions with.
//!
//! The shapes follow the Agent Client Protocol (sessions, prompt turns, streamed updates, tool
//! calls, permission requests) so ACP agents map onto them directly, but nothing here depends on
//! an ACP crate. Bruk's runner and chats talk to every agent through [`AgentProvider`] and
//! [`AgentSession`].
//!
//! The host stands between a session and the rest of Bruk. It redacts secrets from every
//! [`AgentEvent`] (see the event's docs for the streaming rules), answers
//! [`AgentSessionCallbacks::request_permission`] from the session's [`SandboxMode`] and its agent's
//! tool lists ([`ToolPolicy`]), and checks a read-only step's workspace afterwards when the agent
//! doesn't enforce read-only itself.

mod account;
mod auth;
mod descriptor;
mod error;
mod events;
mod install;
mod model;
mod permission;
mod session;
mod tools;

use std::sync::Arc;

pub use account::{AccountMethod, AccountRef, LoginOwnership};
pub use auth::{AuthEvent, AuthEventSink, AuthMethod, AuthMethodKind, AuthStatus, SignInRequest};
pub use descriptor::{
    AgentCapabilities, AgentDescriptor, GitExcludePath, IconRef, PromptCapabilities,
    WorkspaceSideEffects,
};
pub use error::AgentError;
pub use events::{
    AgentEvent, AgentSessionCallbacks, EditOperation, FileDiff, FileLocation, McpServerState,
    NativeTrace, PlanEntry, PlanEntryStatus, PlanPriority, ToolCall, ToolCallStatus,
    ToolCallUpdate, ToolEvidence, ToolKind, UsageReport, UsageScope,
};
pub use install::{AgentStatus, DownloadPreview, InstallRequest, InstallStatus};
pub use model::{offered_model, pins_model_version};
pub use permission::{
    PermissionDecision, PermissionOption, PermissionOptionKind, PermissionRequest,
};
pub use session::{
    AgentSession, BRUK_MCP_SERVER, BRUK_MCP_TOKEN_ENV, BRUK_MCP_TOOL_TIMEOUT_SECS, McpServerConfig,
    McpServerTransport, PromptContent, PromptOutcome, PromptRequest, SandboxMode,
    SessionConfigOption, SessionStartRequest, StopReason, file_uri,
};
pub use tools::{
    COMMAND_TOOLS, EDIT_TOOLS, ToolCheck, ToolPolicy, ToolRule, claude_mcp_server_name,
    claude_tools_for, is_mcp_tool, is_mcp_tool_of, mcp_server_name_reads_as, mcp_tool_name,
    mcp_tool_server,
};

use crate::{
    CancelToken, ModuleContext, ModuleError, ProgressSink,
    settings::{SettingActionOutcome, SettingsMap, SettingsSchema},
};

/// An agent a module contributes.
///
/// Bruk calls these from worker threads, never the UI thread, and may call them concurrently, so
/// implementations synchronise their own state. Only [`AgentProvider::descriptor`],
/// [`AgentProvider::status`] and [`AgentProvider::open_session`] are required; the rest default
/// to [`ModuleError::Unsupported`] or an empty settings page.
pub trait AgentProvider: Send + Sync {
    /// Who the agent is and what it supports. Called when the module loads; return the same
    /// descriptor every time.
    fn descriptor(&self) -> AgentDescriptor;

    /// The agent's settings page. The host stores the values (see
    /// [`SettingsStore`](crate::services::SettingsStore)); fields with a
    /// [`session_option_key`](crate::settings::Field::session_option_key) become the defaults of
    /// the matching [`SessionStartRequest`] fields. Called again after
    /// [`SettingActionOutcome::RefreshSchema`].
    fn settings_schema(&self, _ctx: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        Ok(SettingsSchema::default())
    }

    /// Runs one of the schema's [`SettingAction`](crate::settings::SettingAction) buttons, with
    /// the values currently on the page.
    fn invoke_setting_action(
        &self,
        _ctx: &ModuleContext,
        action_id: &str,
        _values: &SettingsMap,
    ) -> Result<SettingActionOutcome, ModuleError> {
        Err(ModuleError::unsupported(format!(
            "the setting action `{action_id}`"
        )))
    }

    /// Whether the agent is installed and signed in, and which models and effort levels it offers,
    /// as its sessions offer them where the module can tell. The host calls it off the UI thread
    /// and ignores answers that arrive after a newer request, so it may open a session to read
    /// them.
    fn status(&self, ctx: &ModuleContext) -> Result<AgentStatus, ModuleError>;

    /// Installs, updates or checks for an update, reporting progress.
    fn install_or_update(
        &self,
        _ctx: &ModuleContext,
        _request: InstallRequest,
        _progress: &dyn ProgressSink,
        _cancel: &CancelToken,
    ) -> Result<InstallStatus, ModuleError> {
        Err(ModuleError::unsupported("installing this agent"))
    }

    /// Keeps the agent at `version`, or lets it update again with `None`. Offered when
    /// [`AgentCapabilities::supports_version_pinning`] is set.
    fn pin_version(
        &self,
        _ctx: &ModuleContext,
        _version: Option<String>,
    ) -> Result<InstallStatus, ModuleError> {
        Err(ModuleError::unsupported("pinning this agent's version"))
    }

    /// Goes back to the version installed before the last update. Offered when
    /// [`AgentCapabilities::supports_rollback`] is set.
    fn rollback_version(&self, _ctx: &ModuleContext) -> Result<InstallStatus, ModuleError> {
        Err(ModuleError::unsupported("rolling this agent back"))
    }

    /// Signs in with one of the methods from [`AuthStatus`], streaming URLs to open and device
    /// codes to show through `events` as they come. Give up, stopping whatever the sign-in
    /// started (a login command, a browser login waiting for its callback), when `cancel` fires
    /// or [`SignInRequest::timeout`] passes.
    ///
    /// The host runs it on a thread of its own and fires `cancel` when people press Cancel, when
    /// the timeout passes and when Bruk quits. A sign-in still running a few seconds after that
    /// is left behind, so it can't keep the agent's sign-in state busy.
    fn sign_in(
        &self,
        _ctx: &ModuleContext,
        _request: SignInRequest,
        _events: &dyn AuthEventSink,
        _cancel: &CancelToken,
    ) -> Result<AuthStatus, ModuleError> {
        Err(ModuleError::unsupported("signing in to this agent"))
    }

    /// Signs out. Offered when [`AgentCapabilities::supports_sign_out`] is set. Bruk calls it too
    /// when people reset all of Bruk, for a login that no other app shares and that isn't the
    /// user's own.
    fn sign_out(&self, _ctx: &ModuleContext) -> Result<AuthStatus, ModuleError> {
        Err(ModuleError::unsupported("signing out of this agent"))
    }

    /// Deletes the secrets the module keeps for the agent
    /// ([`SecretsService`](crate::services::SecretsService)), such as an API key it signs in
    /// with, so the agent isn't signed in with them when it's added again. Bruk calls it when
    /// people remove the agent in Settings › Providers, and for every agent when they reset
    /// Settings. Leave what's installed, and a login the agent keeps itself, alone, and never
    /// touch another app's. Say what goes in [`AgentDescriptor::removal_note`]. Since API 0.3; by
    /// default nothing goes.
    fn forget_secrets(&self, _ctx: &ModuleContext) -> Result<(), ModuleError> {
        Ok(())
    }

    /// Starts a session (or loads one, with [`SessionStartRequest::resume_session_id`]).
    ///
    /// The session sends everything it reports through `callbacks`, which it keeps until it is
    /// closed. `cancel` covers starting up only; each prompt gets its own token.
    fn open_session(
        &self,
        ctx: &ModuleContext,
        request: SessionStartRequest,
        callbacks: Arc<dyn AgentSessionCallbacks>,
        cancel: &CancelToken,
    ) -> Result<Arc<dyn AgentSession>, AgentError>;
}
