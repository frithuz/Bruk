//! Multi-turn agent chat sessions, attachments, worktrees, and git actions.

pub mod chat;
pub mod chat_attachment;
pub mod chat_git;
mod chat_module;
#[cfg(test)]
mod chat_module_tests;

pub use chat::{
    ChatAccount, ChatContextCategory, ChatContextGroup, ChatContextItem, ChatContextKind,
    ChatContextUsage, ChatEntry, ChatEvent, ChatMcpStatus, ChatNoticeTone, ChatProviderTotals,
    ChatSession, ChatSessionStatus, ChatSessionSummary, ChatSubagentRun, ChatTokenBreakdown,
    ChatToolStatus, ChatTurnControl, ChatTurnError, ChatTurnRequest, ChatUsageDelta, ChatWorkspace,
    ChatWorktree, ChatWorktreeSetup, PausedChatTurn, TokenScope, UNTITLED_CHAT_TITLE,
    UnreadableProvider, UsageCount, chat_title_from_message, chat_worktree_branch,
    execute_chat_turn_blocking, remove_chat_worktree, spawn_chat_turn, spawn_chat_turn_from,
    worktree_has_submodules,
};
pub use chat_attachment::{
    CHAT_ATTACHMENT_MAX_BYTES, CHAT_ATTACHMENTS_DIR, ChatAttachment, ChatAttachmentUpload,
    attachment_mime_type, format_bytes, is_model_image_type, plan_chat_attachments,
};
pub use chat_git::{
    BranchMergeEvidence, ChatApplyResult, ChatCommitResult, ChatCommitSummary, ChatGitError,
    ChatGitStatus, GitHubPullRequestLookup, MergedBranchCleanup, RemoteBranchCleanup,
    apply_chat_worktree_to_checkout, chat_branch_merge_evidence, commit_chat_changes,
    delete_merged_branch, fetch_base_branch, inspect_chat_git_status, open_dir_in_terminal,
    remote_branch_tip, verify_chat_worktree, worktree_has_uncommitted_changes,
};
