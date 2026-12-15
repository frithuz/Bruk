//! SQLite persistence (`bruk.db`), plaintext-to-keychain secret migration, and
//! dashboard analytics backed by persisted runs and chat usage.

pub mod dashboard;
pub mod secrets_migration;
pub mod storage;

pub use dashboard::{
    DashboardDataset, DashboardGranularity, DashboardInsight, DashboardQuery, DashboardSnapshot,
    HighTokenRun, InboxItem, InboxRequestKind, MachineNode, MachineStatus, ProjectActivityRow,
    ProjectColor, ProjectTokens, ProviderUsage, TokenBucket, WaitMetrics, format_axis_tokens,
    format_currency, format_tenths_hours, format_tokens, format_wait_minutes,
};
pub use secrets_migration::{
    MCP_ONLY_SECRETS_NOTICE_V1_KEY, MigrationReport, PathChangeResolution,
    mcp_only_secrets_notice_body, migrate_plaintext_secrets, take_mcp_only_secrets_for_notice,
};
pub use storage::{
    ArchivedVersion, ArtifactAttempt, ArtifactOutcome, ArtifactProgress, ArtifactRecipient,
    ArtifactRemoval, ArtifactReview, ArtifactStepLink, ArtifactTransfer, ArtifactUsage,
    ArtifactVersion, AuditPreferences, AuditStatus, ChatUsageRecord, JournalStore,
    MAX_PENDING_ARTIFACTS, PersistedChatUsage, PersistedWorkflowRun, ProjectDatabase,
    SavedRunEvent, StorageError, TwoStoreSecrets, WorkflowRunFilter, WorkflowRunSummary,
    WorkflowRunSummaryPage, run_matches_search,
};
