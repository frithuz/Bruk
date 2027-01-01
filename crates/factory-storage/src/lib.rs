//! SQLite persistence (`bruk.db`), profile-local secret bindings, and
//! dashboard analytics backed by persisted runs and chat usage.

pub mod dashboard;
pub mod storage;

pub use dashboard::{
    DashboardDataset, DashboardGranularity, DashboardInsight, DashboardQuery, DashboardSnapshot,
    HighTokenRun, InboxItem, InboxRequestKind, MachineNode, MachineStatus, ProjectActivityRow,
    ProjectColor, ProjectTokens, ProviderUsage, TokenBucket, WaitMetrics, format_axis_tokens,
    format_currency, format_tenths_hours, format_tokens, format_wait_minutes,
};
pub use storage::{
    ArchivedVersion, ArtifactAttempt, ArtifactOutcome, ArtifactProgress, ArtifactRecipient,
    ArtifactRemoval, ArtifactReview, ArtifactStepLink, ArtifactTransfer, ArtifactUsage,
    ArtifactVersion, AuditPreferences, AuditStatus, ChatUsageRecord, DeletedRunUsage, JournalStore,
    MAX_PENDING_ARTIFACTS, OutputRemoval, OutputUsage, PersistedChatUsage, PersistedWorkflowRun,
    ProjectDatabase, RunRemovalImpact, SavedRunEvent, StorageError, TwoStoreSecrets,
    WorkflowRunFilter, WorkflowRunSummary, WorkflowRunSummaryPage, run_matches_search,
};
