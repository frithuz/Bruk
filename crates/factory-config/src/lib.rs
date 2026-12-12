//! Application configuration, Bruk home folder management, MCP resolution,
//! project settings (with their sandbox network policy), preferences, how many subagents run at
//! once, and inbox attention models.

pub mod bruk_home;
pub mod inbox;
pub mod mcp;
pub mod parallel_steps;
pub mod preferences;
pub mod project_settings;
pub mod project_sources;
pub mod reset;
pub mod sandbox_policy;
pub mod subagents;

pub use bruk_home::{
    BRUK_HOME_ENV, BrukHome, CloneError, CloneSource, ClonedRepository, DEFAULT_HOME_DIR_NAME,
    HOME_DATABASE_FILE, HomeEnvironment, HomeError, HomeResolution, HomeSetup, InitRepositoryError,
    InitRepositoryOptions, InitializedRepository, clone_repository, display_with_tilde,
    init_local_repository, parse_clone_source, project_dir_name,
    resolve_new_repository_destination, resolve_system_home, validate_branch_name,
};
pub use factory_types::{IntakeError, IntakeId, IntakeRoute, ProjectIntake, ProjectIntakes};
pub use inbox::{
    AgentsMovedDetail, AlwaysAllowScope, AnsweredInboxItem, AttentionRequest, AttentionRequestBody,
    AttentionRequestKind, AutoStartOffDetail, InboxFilter, InboxState, LoopAttemptSummary,
    LoopExhaustedDetail, McpProblemDetail, ModuleNoticeDetail, PermissionDetail, PermissionRiskTag,
    QuestionDetail, QuestionOption, ReviewDetail, ReviewFileStat, RunHeldDetail,
    SecretProblemDetail, WaitingRulesConfig,
};
pub use parallel_steps::{DEFAULT_PARALLEL_STEPS, MAX_PARALLEL_STEPS, parallel_steps_at_once};
pub use preferences::{
    AdvancedSettings, AgentAccount, AgentModuleCheck, AgentModuleSettings, AppPreferences,
    AppearanceMode, AppearanceSettings, DEFAULT_MONO_FONT_FAMILY, DEFAULT_UI_FONT_FAMILY,
    DefaultLandingView, FontPreference, GeneralSettings, MachinesSettings, ModulesSettings,
    PreferencesError, PreferencesTab, SSH_AGENT_PRESETS, SSH_AUTH_SOCK_ENV, SshAgentPreset,
    detected_ssh_auth_sock, format_dollars_cents, format_whole_or_cents,
};
pub use project_settings::{
    DEFAULT_ISSUE_CHECK_MINUTES, DEFAULT_STEP_TIMEOUT_MINUTES, FAILED_RUNS_BEFORE_AUTO_START_OFF,
    FailedRun, IssueSourceAuthMode, IssueSourceKind, MAX_ISSUE_CHECK_MINUTES,
    MAX_STEP_TIMEOUT_MINUTES, MIN_ISSUE_CHECK_MINUTES, MIN_STEP_TIMEOUT_MINUTES, ProjectEnvVar,
    ProjectIntakeRule, ProjectSandboxMode, ProjectSettings, ProjectSettingsError,
    ProjectSettingsTab, ProjectWorkflowSetting,
};
pub use project_sources::{ProjectSource, ProjectSources, SourceError, SourceSettings};
pub use reset::LeftBehind;
pub use sandbox_policy::{SandboxNetworkPolicy, SandboxRequestAnswer, TrustedHostError};
pub use subagents::{DEFAULT_SUBAGENTS_AT_ONCE, MAX_SUBAGENTS_AT_ONCE, subagents_at_once};
