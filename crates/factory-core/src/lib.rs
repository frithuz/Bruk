//! Core domain model and workflow execution engine for Software Factory.
//!
//! This crate is intentionally independent of any UI or platform framework so
//! workflow orchestration, persistence, and agent integrations can be tested
//! and reused across the macOS app, CLI tools, or background daemons.

pub use factory_chat::{chat, chat_attachment, chat_git};
pub use factory_config::{bruk_home, inbox, mcp, preferences, project_settings};
pub use factory_github::{github_intake, work_queue};
pub use factory_machines as machines;
pub use factory_runner as runner;
pub use factory_storage::{dashboard, secrets_migration, storage};
pub use factory_types::model;
pub use factory_workflows::{
    definitions, engine, step_context, workflow_editor, workflow_run, workflows_overview,
};
pub mod secrets {
    pub use factory_runner::{WorkflowSecretRequirements, collect_workflow_secret_requirements};
    pub use factory_secrets::*;
    pub use factory_storage::secrets_migration as migration;
    pub use factory_storage::secrets_migration::{
        LEGACY_DATABASE_SIDE_EXTENSIONS, MigrationReport, PathChangeResolution,
        delete_legacy_database_files, find_legacy_database_files, migrate_plaintext_secrets,
    };
}

pub use bruk_home::{
    BRUK_HOME_ENV, BrukHome, CloneError, CloneSource, ClonedRepository, DEFAULT_HOME_DIR_NAME,
    HOME_DATABASE_FILE, HomeEnvironment, HomeError, HomeResolution, HomeSetup, InitRepositoryError,
    InitRepositoryOptions, InitializedRepository, clone_repository, display_with_tilde,
    init_local_repository, parse_clone_source, project_dir_name,
    resolve_new_repository_destination, resolve_system_home, validate_branch_name,
};
pub use chat::{
    ChatContextCategory, ChatContextGroup, ChatContextItem, ChatContextKind, ChatContextUsage,
    ChatEntry, ChatEvent, ChatNoticeTone, ChatProviderTotals, ChatSession, ChatSessionStatus,
    ChatSessionSummary, ChatTokenBreakdown, ChatToolStatus, ChatTurnControl, ChatTurnError,
    ChatTurnRequest, ChatUsageDelta, ChatWorkspace, ChatWorktree, ChatWorktreeSetup, TokenScope,
    UNTITLED_CHAT_TITLE, UsageCount, chat_title_from_message, chat_worktree_branch,
    execute_chat_turn_blocking, remove_chat_worktree, spawn_chat_turn,
};
pub use chat_attachment::{
    CHAT_ATTACHMENT_MAX_BYTES, CHAT_ATTACHMENTS_DIR, ChatAttachment, ChatAttachmentUpload,
    attachment_mime_type, format_bytes, is_model_image_type, plan_chat_attachments,
};
pub use chat_git::{
    ChatApplyResult, ChatCommitResult, ChatCommitSummary, ChatGitError, ChatGitStatus,
    ChatPullRequestRequest, ChatPullRequestResult, apply_chat_worktree_to_checkout,
    commit_chat_changes, inspect_chat_git_status, open_chat_pull_request, open_dir_in_terminal,
    open_url_in_browser,
};
pub use dashboard::{
    DashboardDataset, DashboardGranularity, DashboardInsight, DashboardQuery, DashboardSnapshot,
    HighTokenRun, InboxItem, InboxRequestKind, MachineNode, MachineStatus, ProjectActivityRow,
    ProjectColor, ProjectTokens, ProviderUsage, TokenBucket, WaitMetrics, format_axis_tokens,
    format_currency, format_tenths_hours, format_tokens, format_wait_minutes,
};
pub use definitions::{
    AgentDef, AgentTaskStepDef, AgentToolsPolicy, ApprovalGateStepDef, BRUK_AGENTS_SUBDIR,
    BRUK_COMPOSITES_SUBDIR, BRUK_CONFIG_DIR, BRUK_MANIFEST_FILE, BRUK_SKILLS_SUBDIR,
    BRUK_WORKFLOWS_SUBDIR, BUILTIN_NAMESPACE, BrukCatalog, BrukManifest, CatalogDiagnostic,
    CatalogError, CatalogLoadOptions, CommentOnIssueStepDef, CompositeDef, CompositeStepDef,
    ConditionStepDef, DefinitionOrigin, DefinitionRef, DiagnosticSeverity, InputParamDef,
    LoadedModuleInfo, LoopExitConditionDef, LoopNodeDef, ModuleDecl, ModuleFetchPolicy,
    ModuleSource, OpenPullRequestStepDef, PROJECT_NAMESPACE, ResolvedAgent, SetIssueStatusStepDef,
    ShellCommandStepDef, SkillDef, WorkflowDef, WorkflowNodeDef, WorkflowTriggersDef,
    default_module_cache_dir, sync_project_workflows_from_catalog, validate_identifier,
};
pub use engine::{DryRunExecutor, FactoryError, FactoryState, StepExecutor, StepOutcome};
pub use github_intake::{
    AGENT_WORKING_LABEL, DetectedGitRemote, GH_BINARY_NAME, GitHubAuth, GitHubFilterClause,
    GitHubFilterQualifier, GitHubIntakeError, GitHubIssue, GitHubSyncSnapshot,
    add_github_issue_label, build_github_search_query, comment_on_github_issue,
    current_unix_seconds, detect_git_remote_info, fetch_github_open_issues,
    fetch_github_open_issues_with_filter, format_synced_relative, normalize_assignee_handle,
    normalize_github_repo_slug, parse_github_issues_json, parse_github_repo_slug,
    remove_github_issue_label, resolve_gh_binary,
};
pub use inbox::{
    AgentBadge, AlwaysAllowScope, AnsweredInboxItem, AttentionRequest, AttentionRequestBody,
    AttentionRequestKind, InboxFilter, InboxState, LoopAttemptSummary, LoopExhaustedDetail,
    McpProblemDetail, PermissionDetail, PermissionRiskTag, QuestionDetail, QuestionOption,
    ReviewDetail, ReviewFileStat, SecretProblemDetail, WaitingRulesConfig,
};
pub use machines::{
    BRUK_APP_VERSION, BRUK_DATA_SCHEMA, CoreUpdatePolicy, MachineAgentKind, MachineCatchUpSummary,
    MachineConnectionStatus, MachinePlatform, MachineRecord, MachineSession, MachinesError,
    MachinesFleet, NewMachineDraft, SchemaCompatibility, SessionNowTone,
};
pub use model::{
    LogEntry, LogLevel, Project, ProjectId, RunId, RunStatus, StepKind, StepRun, StepRunStatus,
    Workflow, WorkflowId, WorkflowRun, WorkflowStep,
};
pub use preferences::{
    AdvancedSettings, AgentAccount, AppPreferences, AppearanceMode, AppearanceSettings,
    DEFAULT_MONO_FONT_FAMILY, DEFAULT_UI_FONT_FAMILY, DefaultLandingView, FontPreference,
    GeneralSettings, MachinesSettings, ModuleEntry, ModulesSettings, PreferencesError,
    PreferencesTab, ProviderKind, SSH_AGENT_PRESETS, SSH_AUTH_SOCK_ENV, SshAgentPreset,
    detected_ssh_auth_sock, format_dollars_cents, format_whole_or_cents,
};
pub use project_settings::{
    IssueSourceAuthMode, IssueSourceKind, ProjectEnvVar, ProjectIntakeRule, ProjectSandboxMode,
    ProjectSettings, ProjectSettingsError, ProjectSettingsTab, ProjectWorkflowSetting,
};
pub use runner::{
    GateDecision, PlannedStepSummary, RunControlHandle, RunOutcomeSummary, RunnerError,
    RunnerEvent, WorkflowRunRequest, apply_runner_event_to_view_data, collect_git_diffs,
    execute_workflow_blocking, parse_unified_diff, spawn_workflow_run,
};
pub use secrets::{
    BRUK_KEYCHAIN_SERVICE, BUILT_IN_COMMAND_MANAGER_PRESETS, CancellationToken, ChatSecretsCache,
    CommandManagerConfig, CommandManagerPreset, CommandSecretManager, EnvScope, Exposure,
    InternalPurpose, ManagerId, ManagerRegistry, ManagerStatus, MemoryStore, MigrationReport,
    ONE_PASSWORD_MANAGER_ID, OnePasswordAuthMode, OnePasswordConfig, OnePasswordManager,
    RunSecretsCache, SecretError, SecretFailure, SecretFix, SecretId, SecretKind, SecretManager,
    SecretProblem, SecretRecord, SecretRedactor, SecretResolver, SecretSource, SecretState,
    SecretStore, SecretsMetadataSnapshot, SecretsSettings, Sharing, StoreStatus, StreamingRedactor,
    WorkflowSecretRequirements, collect_workflow_secret_requirements, compute_preview,
    contains_env_reference, default_secret_store, delete_legacy_database_files,
    find_legacy_database_files, has_surrounding_whitespace, is_ambient_credential_var_name,
    looks_like_secret_key, migrate_plaintext_secrets, sanitize_env_segment, validate_env_name,
    validate_op_reference, validate_secret_value,
};
pub use step_context::{
    StepContextBundle, StepContextError, SubagentContextSpec, TemplateContext,
    compile_step_context, default_step_runtime_dir,
};
pub use storage::{
    ChatUsageRecord, PersistedChatUsage, PersistedWorkflowRun, ProjectDatabase, StorageError,
};
pub use work_queue::{
    GitHubIntakeDiff, IntakeRule, ProjectWorkQueue, ProjectWorkflowSummary, UnmatchedIssue,
    WorkQueueError, WorkQueueItem, WorkQueueStage, WorkQueueViewMode,
};
pub use workflow_editor::{
    EditorFallbackStep, EditorLoopBlock, EditorNode, EditorRevision, EditorSelection, EditorStep,
    EditorTriggerConfig, ExitField, ExitOperator, LoopExhaustedAction, LoopExitCondition,
    LoopRepeatMode, LoopWaitBetween, PaletteCategory, StepTypeKind, ValidationReport,
    WorkflowEditorDocument,
};
pub use workflow_run::{
    AttemptBanner, BudgetGuardState, CoverageFileRow, DeployWatchEntry, DiffFileChange, DiffLine,
    DiffLineKind, RunDetailTab, RunExecutionState, RunStepDetail, RunStepStatus, StepAgentInfo,
    StepGitInfo, StepIoBinding, StepOutputChip, StepProgressInfo, StepTranscriptEntry,
    TerminalBadgeTone, TerminalLine, ToolStatusTone, WorkflowRunError, WorkflowRunViewData,
};
pub use workflows_overview::{
    ProjectWorkflowsOverview, RecentRunStatus, RunOutcomeDot, WorkflowNowTone,
    WorkflowOverviewEntry, WorkflowRecentRun, WorkflowStepGroup, WorkflowStepPreview,
    WorkflowTemplateKind, WorkflowTriggerKind, WorkflowTriggerLine, WorkflowsFilter,
    WorkflowsOverviewError, WorkflowsSort,
};
