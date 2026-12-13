//! GitHub as the place a project's code lives (`gh`, the sign-in pull requests are opened with,
//! repository names), and each project's work queue.
//!
//! The work queue takes issues from whichever issue source the project uses (`issues.backend`),
//! as the module API's [`Issue`](factory_module_api::issues::Issue)s; GitHub Issues is one such
//! source, in `factory-module-github`.

pub mod github;
pub mod work_queue;

pub use github::{
    AGENT_WORKING_LABEL, DetectedGitRemote, GH_BINARY_NAME, GH_DEBUG_ENV_VARS, GitHubAuth,
    GitHubError, current_unix_seconds, detect_git_remote_info, disable_gh_debug_output,
    format_synced_relative, issue_input_values, issue_task_prompt, normalize_github_repo_slug,
    one_line, parse_github_repo_slug, resolve_gh_binary,
};
pub use work_queue::{
    IntakeDiff, IntakeExample, IntakePreview, NextIssueCheck, ProjectWorkQueue,
    ProjectWorkflowSummary, QueueRunOutcome, UnmatchedIssue, WorkQueueError, WorkQueueItem,
    WorkQueueStage, WorkQueueViewMode,
};
