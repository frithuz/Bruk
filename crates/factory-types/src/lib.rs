//! Lightweight shared domain types, identifiers, and pure helpers used across
//! all Software Factory crates, plus the shared child-process helper
//! ([`child_process`]) they all start processes through.
//!
//! Keeping these types in a small, dependency-light leaf crate breaks inter-module
//! cycles and lets downstream domain and UI crates compile and cache independently.

pub mod agent_settings;
pub mod appearance;
mod channel;
pub use channel::Channel;
pub mod child_process;
pub mod intake;
pub mod model;
pub mod outside;
pub mod provider;
pub mod secrets;
pub mod self_host;
pub mod subagents;
pub mod util;
pub mod work;
pub mod workflow;

pub use agent_settings::{
    AGENT_SETTINGS_PATHS, AgentSettingsChange, AgentSettingsSnapshot, ChangedSettingsFile,
    SettingsFileContent, is_agent_settings_path,
};
pub use appearance::{
    AppearanceMode, AppearanceSettings, DEFAULT_MONO_FONT_FAMILY, DEFAULT_UI_FONT_FAMILY,
    FontPreference, ProjectColor,
};
pub use child_process::{
    ChildCommand, ChildError, ChildOutput, ChildTerminator, CommandPath, PipedChild,
    ResolvedCommandPath, TerminatedChildren, kill_process_tree, login_shell_path, lossy_lines,
    terminate_all_children, terminate_process_tree,
};
pub use intake::{
    CheckoutRetrySettings, IntakeError, IntakeId, IntakeRoute, ProjectIntake, ProjectIntakes,
};
pub use model::{Project, ProjectId};
pub use provider::{
    AgentProviderId, ClaudeModelOption, DEFAULT_PROVIDER, ProviderLabel, RETIRED_PROVIDERS,
    SSH_AUTH_SOCK_ENV, agent_names_version, default_provider, is_retired_provider,
    model_family_from_id, remember_agent_names,
};
pub use secrets::{
    AGENTS_MCP_CONFIG_PATH, CredentialKind, EnvScope, Exposure, InternalPurpose, ManagerId, McpFix,
    McpOrigin, McpProblem, ProjectMcpFile, ROOT_MCP_JSON_PATH, SecretFailure, SecretFix, SecretId,
    SecretKind, SecretProblem, SecretSource, SecretState, Sharing, env_references,
};
pub use subagents::{SubagentEnd, SubagentRef, SubagentRun, SubagentStatus, SubagentWait};
pub use util::{
    BRUK_APP_VERSION, BRUK_DATA_SCHEMA, cents_to_micros, current_unix_millis, current_unix_seconds,
    expand_tilde, format_cost_cents, format_cost_micros, format_dollars_cents, format_span,
    format_whole_or_cents, is_executable_file, metadata_is_executable, micros_to_cents,
    system_time_now,
};
pub use work::{ProjectSourceId, WorkKey, WorkKind};
pub use workflow::{
    AgentQuestion, DiffFileChange, DiffLine, DiffLineKind, GITHUB_ISSUE_SOURCE, GateChoice,
    ITS_A_PLAN_ISSUE_SOURCE, IssueSourceAuthMode, IssueSourceKind, ProjectSandboxMode,
    parse_unified_diff,
};
