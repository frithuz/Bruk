//! GitHub issue intake, `gh` CLI integration, and project work queue models.

pub mod github_intake;
pub mod work_queue;

pub use github_intake::{
    AGENT_WORKING_LABEL, DetectedGitRemote, GH_BINARY_NAME, GitHubAuth, GitHubFilterClause,
    GitHubFilterQualifier, GitHubIntakeError, GitHubIssue, GitHubSyncSnapshot, MAX_SYNCED_ISSUES,
    TRUSTED_AUTHOR_ASSOCIATIONS, add_github_issue_label, build_github_search_query,
    comment_on_github_issue, current_unix_seconds, detect_git_remote_info, disable_gh_debug_output,
    fetch_github_open_issues, fetch_github_open_issues_with_filter, format_synced_relative,
    issue_task_prompt, normalize_assignee_handle, normalize_github_repo_slug,
    parse_github_issues_json, parse_github_repo_slug, remove_github_issue_label, resolve_gh_binary,
};
pub use work_queue::{
    GitHubIntakeDiff, IntakeRule, ProjectWorkQueue, ProjectWorkflowSummary, QueueRunOutcome,
    UnmatchedIssue, WorkQueueError, WorkQueueItem, WorkQueueStage, WorkQueueViewMode,
    work_item_name, work_item_reference,
};
