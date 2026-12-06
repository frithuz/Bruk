//! Git inspection, diff capture, commit, pull request, and checkout-apply actions for Chats.
//!
//! Chats can work either in the project's own checkout or in an isolated git worktree under
//! `chats/<chat-id>/worktree`. This module inspects both working-tree changes (staged, unstaged,
//! and untracked) and branch commits ahead of the base branch, and provides safe git operations
//! to commit changes, push & open a GitHub pull request, or apply worktree changes back to the
//! main project checkout.

use std::{
    collections::BTreeSet,
    env,
    ffi::{OsStr, OsString},
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use factory_github::github::{
    GH_DEBUG_ENV_VARS, GitHubAuth, disable_gh_debug_output, resolve_gh_binary,
};
use factory_modules::worktrees;
use factory_secrets::SecretRedactor;
use factory_types::{
    ChildCommand, DiffFileChange, DiffLine, DiffLineKind, SSH_AUTH_SOCK_ENV, parse_unified_diff,
};

/// Maximum number of untracked files expanded into diff cards.
const MAX_UNTRACKED_FILES: usize = 64;
/// Maximum bytes read from an untracked file to generate its diff preview.
const MAX_UNTRACKED_PREVIEW_BYTES: usize = 64 * 1024;
/// Maximum preview lines shown for an untracked file (matches `parse_unified_diff`).
const MAX_DIFF_PREVIEW_LINES: usize = 120;
/// Maximum commits listed in the worktree/branch summary.
const MAX_COMMITS_LISTED: usize = 50;

/// How long the `git fetch` that brings the base branch up to date may take. It waits on the
/// remote, and one that stops answering would otherwise hold Prune Merged Worktrees, and the
/// chats it is checking, until Bruk quits.
const GIT_FETCH_TIMEOUT: Duration = Duration::from_secs(2 * 60);

/// How long `git ls-remote` and `git push --delete` may take, for the same reason as
/// [`GIT_FETCH_TIMEOUT`].
const GIT_REMOTE_TIMEOUT: Duration = Duration::from_secs(60);

/// How long the `gh pr list` that asks GitHub for a branch's merged pull request may take, for
/// the same reason as [`GIT_FETCH_TIMEOUT`].
const GH_PR_LIST_TIMEOUT: Duration = Duration::from_secs(60);

/// What git takes the command it runs ssh with from, ahead of `core.sshCommand` and `GIT_SSH`.
const GIT_SSH_COMMAND_ENV: &str = "GIT_SSH_COMMAND";

/// What [`batch_mode_ssh_command`] adds to the ssh command: ssh fails instead of asking for a
/// passphrase, a password, or whether to trust a host key.
const SSH_BATCH_MODE: &str = "-o BatchMode=yes";

/// Errors returned by chat git operations.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ChatGitError {
    #[error("'{0}' does not exist yet")]
    DirectoryMissing(PathBuf),
    #[error("this directory is not inside a git repository")]
    NotAGitRepository,
    #[error("commit message cannot be empty")]
    EmptyCommitMessage,
    #[error("pull request title cannot be empty")]
    EmptyPrTitle,
    #[error("there are no uncommitted changes to commit")]
    NothingToCommit,
    #[error("there are no changes in this worktree to apply")]
    NothingToApply,
    #[error("apply to checkout is only available for worktree chats")]
    NotAWorktree,
    #[error("{0}")]
    CommandFailed(String),
}

/// One commit on the chat's branch ahead of its base branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatCommitSummary {
    pub short_sha: String,
    pub subject: String,
}

/// Snapshot of git state and diffs for a chat's working directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatGitStatus {
    pub working_dir: PathBuf,
    pub is_worktree: bool,
    pub branch: String,
    pub base_branch: String,
    pub has_remote: bool,
    pub has_upstream: bool,
    pub commits_ahead: usize,
    pub commits: Vec<ChatCommitSummary>,
    /// Uncommitted working-tree + index + untracked file diffs.
    pub uncommitted_diffs: Vec<DiffFileChange>,
    /// File paths in `uncommitted_diffs` that are newly created untracked files.
    pub untracked_paths: BTreeSet<String>,
    /// Diff of branch commits since the merge-base with `base_branch`.
    pub committed_diffs: Vec<DiffFileChange>,
}

impl ChatGitStatus {
    pub fn uncommitted_file_count(&self) -> usize {
        self.uncommitted_diffs.len()
    }

    pub fn uncommitted_additions(&self) -> usize {
        self.uncommitted_diffs.iter().map(|f| f.additions).sum()
    }

    pub fn uncommitted_deletions(&self) -> usize {
        self.uncommitted_diffs.iter().map(|f| f.deletions).sum()
    }

    pub fn committed_file_count(&self) -> usize {
        self.committed_diffs.len()
    }

    pub fn committed_additions(&self) -> usize {
        self.committed_diffs.iter().map(|f| f.additions).sum()
    }

    pub fn committed_deletions(&self) -> usize {
        self.committed_diffs.iter().map(|f| f.deletions).sum()
    }

    pub fn has_uncommitted_changes(&self) -> bool {
        !self.uncommitted_diffs.is_empty()
    }

    pub fn has_any_changes(&self) -> bool {
        self.has_uncommitted_changes() || self.commits_ahead > 0
    }

    /// Whether a pull request can be opened from this branch right now.
    pub fn can_open_pr(&self) -> bool {
        self.commits_ahead > 0
            && !self.branch.is_empty()
            && self.branch != "HEAD"
            && self.branch != self.base_branch
    }

    /// Redacts any known secret values from diff lines and commit subjects.
    pub fn redact(&mut self, redactor: &SecretRedactor) {
        if redactor.is_empty() {
            return;
        }
        redactor.redact_diffs(&mut self.uncommitted_diffs);
        redactor.redact_diffs(&mut self.committed_diffs);
        for commit in &mut self.commits {
            commit.subject = redactor.redact(&commit.subject);
        }
    }
}

/// Result returned after committing changes in a chat's working directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatCommitResult {
    pub short_sha: String,
    pub subject: String,
    pub files_changed: usize,
}

/// Parameters for pushing a chat branch and opening a GitHub pull request.
#[derive(Debug, Clone)]
pub struct ChatPullRequestRequest {
    pub working_dir: PathBuf,
    pub branch: String,
    pub base_branch: Option<String>,
    pub title: String,
    pub body: String,
    pub draft: bool,
    pub github_auth: Option<GitHubAuth>,
    pub gh_binary: Option<PathBuf>,
    pub ssh_auth_sock: Option<String>,
    pub path_env: Option<OsString>,
}

/// Result returned after pushing a branch and opening a GitHub pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatPullRequestResult {
    pub url: String,
    pub branch: String,
    pub draft: bool,
}

/// Result returned after applying a chat worktree's changes to the main project checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatApplyResult {
    pub summary: String,
    pub files_applied: usize,
    pub commits_applied: usize,
}

/// Inspects git state, uncommitted changes (staged, unstaged, untracked), and branch commits
/// ahead of `base_branch` for `working_dir`.
pub fn inspect_chat_git_status(
    working_dir: &Path,
    base_branch: Option<&str>,
    is_worktree: bool,
) -> Result<ChatGitStatus, ChatGitError> {
    if !working_dir.is_dir() {
        return Err(ChatGitError::DirectoryMissing(working_dir.to_path_buf()));
    }
    if git_output(working_dir, &["rev-parse", "--is-inside-work-tree"]).is_err() {
        return Err(ChatGitError::NotAGitRepository);
    }

    // HEAD is read once and every later read compares against that commit, so a commit made
    // while this runs can't show both in the uncommitted files and in the commits ahead.
    let (head, branch) = read_head(working_dir);

    let resolved_base = resolve_base_branch(working_dir, base_branch, &branch);
    let has_remote = git_output(working_dir, &["remote"])
        .map(|out| !out.trim().is_empty())
        .unwrap_or(false);
    let has_upstream = git_output(
        working_dir,
        &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"],
    )
    .is_ok();

    let (uncommitted_diffs, untracked_paths) =
        collect_uncommitted_diffs(working_dir, head.as_deref());

    let (commits_ahead, commits, committed_diffs) = if let Some(head) = head.as_deref()
        && !resolved_base.is_empty()
        && resolved_base != branch
        && let Some(merge_base) = resolve_merge_base(working_dir, &resolved_base, head)
    {
        collect_branch_commits_and_diffs(working_dir, &merge_base, head)
    } else {
        (0, Vec::new(), Vec::new())
    };

    Ok(ChatGitStatus {
        working_dir: working_dir.to_path_buf(),
        is_worktree,
        branch,
        base_branch: resolved_base,
        has_remote,
        has_upstream,
        commits_ahead,
        commits,
        uncommitted_diffs,
        untracked_paths,
        committed_diffs,
    })
}

/// Stages all changes in `working_dir` and creates a git commit with `message`.
pub fn commit_chat_changes(
    working_dir: &Path,
    message: &str,
    ssh_auth_sock: Option<&str>,
) -> Result<ChatCommitResult, ChatGitError> {
    if !working_dir.is_dir() {
        return Err(ChatGitError::DirectoryMissing(working_dir.to_path_buf()));
    }
    if git_output(working_dir, &["rev-parse", "--is-inside-work-tree"]).is_err() {
        return Err(ChatGitError::NotAGitRepository);
    }
    let trimmed = message.trim();
    if trimmed.is_empty() {
        return Err(ChatGitError::EmptyCommitMessage);
    }

    let status_before =
        git_output(working_dir, &["status", "--porcelain"]).map_err(ChatGitError::CommandFailed)?;
    if status_before.trim().is_empty() {
        return Err(ChatGitError::NothingToCommit);
    }

    git_output(working_dir, &["add", "-A"]).map_err(ChatGitError::CommandFailed)?;

    let staged_check = Command::new("git")
        .args(["diff", "--cached", "--quiet"])
        .current_dir(working_dir)
        .status()
        .map_err(|err| ChatGitError::CommandFailed(format!("couldn't run git: {err}")))?;
    if staged_check.success() {
        return Err(ChatGitError::NothingToCommit);
    }

    git_output_with_ssh(working_dir, &["commit", "-m", trimmed], ssh_auth_sock)
        .map_err(ChatGitError::CommandFailed)?;

    let short_sha = git_output(working_dir, &["rev-parse", "--short", "HEAD"])
        .unwrap_or_else(|_| "HEAD".to_owned());
    let files_changed = git_output(
        working_dir,
        &["diff-tree", "--no-commit-id", "--name-only", "-r", "HEAD"],
    )
    .map(|out| out.lines().filter(|l| !l.trim().is_empty()).count())
    .unwrap_or(0);
    let subject = trimmed.lines().next().unwrap_or(trimmed).trim().to_owned();

    log::info!(
        target: "bruk::chat",
        "chat.git.committed sha={short_sha} files={files_changed} dir={}",
        working_dir.display()
    );

    Ok(ChatCommitResult {
        short_sha,
        subject,
        files_changed,
    })
}

/// Pushes the chat's branch to `origin` and opens a GitHub pull request via `gh pr create`.
pub fn open_chat_pull_request(
    request: &ChatPullRequestRequest,
) -> Result<ChatPullRequestResult, ChatGitError> {
    if !request.working_dir.is_dir() {
        return Err(ChatGitError::DirectoryMissing(request.working_dir.clone()));
    }
    let title = request.title.trim();
    if title.is_empty() {
        return Err(ChatGitError::EmptyPrTitle);
    }

    let status =
        inspect_chat_git_status(&request.working_dir, request.base_branch.as_deref(), true)?;
    if status.commits_ahead == 0 {
        if status.has_uncommitted_changes() {
            return Err(ChatGitError::CommandFailed(
                "Commit your changes first before opening a pull request.".to_owned(),
            ));
        }
        return Err(ChatGitError::CommandFailed(format!(
            "Branch '{}' has no commits ahead of '{}'.",
            status.branch, status.base_branch
        )));
    }
    if status.branch == status.base_branch {
        return Err(ChatGitError::CommandFailed(format!(
            "Cannot open a pull request from base branch '{}'.",
            status.branch
        )));
    }

    let branch = if request.branch.trim().is_empty() {
        status.branch.clone()
    } else {
        request.branch.trim().to_owned()
    };

    // Push branch to origin first so `gh pr create` has a remote ref.
    let mut push_cmd = Command::new("git");
    push_cmd
        .args(["push", "-u", "origin", &branch])
        .current_dir(&request.working_dir);
    if let Some(sock) = request
        .ssh_auth_sock
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        push_cmd.env(SSH_AUTH_SOCK_ENV, sock);
    }
    let push_out = push_cmd
        .output()
        .map_err(|err| ChatGitError::CommandFailed(format!("couldn't run git push: {err}")))?;
    if !push_out.status.success() {
        let stderr = String::from_utf8_lossy(&push_out.stderr);
        return Err(ChatGitError::CommandFailed(
            last_lines(&stderr, 3).unwrap_or_else(|| format!("git push -u origin {branch} failed")),
        ));
    }

    let gh_bin = match request.gh_binary.as_ref() {
        Some(bin) => bin.clone(),
        None => resolve_gh_binary(request.path_env.as_deref())
            .map_err(|err| ChatGitError::CommandFailed(err.to_string()))?,
    };

    let mut pr_cmd = Command::new(gh_bin);
    disable_gh_debug_output(&mut pr_cmd);
    pr_cmd.current_dir(&request.working_dir).args([
        "pr",
        "create",
        "--title",
        title,
        "--body",
        request.body.trim(),
    ]);
    if let Some(base) = request
        .base_branch
        .as_deref()
        .map(str::trim)
        .filter(|b| !b.is_empty() && *b != branch)
    {
        pr_cmd.args(["--base", base]);
    }
    if request.draft {
        pr_cmd.arg("--draft");
    }
    if let Some(path_env) = request.path_env.as_ref() {
        pr_cmd.env("PATH", path_env);
    }
    if let Some(GitHubAuth::PersonalToken(token)) = request.github_auth.as_ref() {
        pr_cmd.env("GH_TOKEN", token);
    }

    let pr_out = pr_cmd
        .output()
        .map_err(|err| ChatGitError::CommandFailed(format!("couldn't run gh pr create: {err}")))?;
    if !pr_out.status.success() {
        let redactor = request
            .github_auth
            .as_ref()
            .map(GitHubAuth::redactor)
            .unwrap_or_default();
        let stderr = redactor.redact(&String::from_utf8_lossy(&pr_out.stderr));
        return Err(ChatGitError::CommandFailed(
            last_lines(&stderr, 4).unwrap_or_else(|| "gh pr create failed".to_owned()),
        ));
    }

    let stdout = String::from_utf8_lossy(&pr_out.stdout);
    let url = stdout
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| line.starts_with("https://") || line.starts_with("http://"))
        .unwrap_or_else(|| stdout.trim())
        .to_owned();

    log::info!(
        target: "bruk::chat",
        "chat.git.pr_opened branch={branch} draft={} url={url}",
        request.draft
    );

    Ok(ChatPullRequestResult {
        url,
        branch,
        draft: request.draft,
    })
}

/// Applies changes from a chat's isolated worktree back to `project_root`.
///
/// - If the worktree has **uncommitted changes only**, checks for conflicts and applies the
///   tracked patch + untracked files into `project_root` without modifying the worktree.
/// - If the worktree has **commits ahead only**, verifies `project_root` is clean and fast-forward
///   merges (or cherry-picks) those commits onto the checkout's current branch.
/// - If the worktree has **both** commits and uncommitted edits, asks the user to commit first so
///   the full change set applies atomically.
pub fn apply_chat_worktree_to_checkout(
    project_root: &Path,
    worktree_dir: &Path,
    base_branch: Option<&str>,
    ssh_auth_sock: Option<&str>,
) -> Result<ChatApplyResult, ChatGitError> {
    if !worktree_dir.is_dir() {
        return Err(ChatGitError::DirectoryMissing(worktree_dir.to_path_buf()));
    }
    if !project_root.is_dir() {
        return Err(ChatGitError::DirectoryMissing(project_root.to_path_buf()));
    }
    if canonical_or_raw(project_root) == canonical_or_raw(worktree_dir) {
        return Err(ChatGitError::NotAWorktree);
    }

    let status = inspect_chat_git_status(worktree_dir, base_branch, true)?;
    if !status.has_any_changes() {
        return Err(ChatGitError::NothingToApply);
    }

    if status.has_uncommitted_changes() && status.commits_ahead > 0 {
        return Err(ChatGitError::CommandFailed(
            "This worktree has both commits and uncommitted edits. Commit the remaining changes first so all commits can be applied cleanly together.".to_owned(),
        ));
    }

    if status.has_uncommitted_changes() {
        apply_uncommitted_worktree_changes(project_root, worktree_dir, &status)
    } else {
        apply_committed_worktree_branch(project_root, worktree_dir, &status, ssh_auth_sock)
    }
}

/// Opens `dir` in Terminal.app on macOS.
pub fn open_dir_in_terminal(dir: &Path) -> Result<(), ChatGitError> {
    if !dir.is_dir() {
        return Err(ChatGitError::DirectoryMissing(dir.to_path_buf()));
    }
    #[cfg(target_os = "macos")]
    {
        let status = Command::new("/usr/bin/open")
            .args(["-a", "Terminal"])
            .arg(dir)
            .status()
            .map_err(|err| ChatGitError::CommandFailed(format!("couldn't open Terminal: {err}")))?;
        if status.success() {
            Ok(())
        } else {
            Err(ChatGitError::CommandFailed(
                "Terminal could not open this folder.".to_owned(),
            ))
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = dir;
        Err(ChatGitError::CommandFailed(
            "Opening Terminal is only supported on macOS.".to_owned(),
        ))
    }
}

/// Opens an `http://` or `https://` URL in the default macOS browser.
pub fn open_url_in_browser(url: &str) -> Result<(), ChatGitError> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return Err(ChatGitError::CommandFailed(
            "Only http:// and https:// links can be opened.".to_owned(),
        ));
    }
    #[cfg(target_os = "macos")]
    {
        let status = Command::new("/usr/bin/open")
            .arg(trimmed)
            .status()
            .map_err(|err| ChatGitError::CommandFailed(format!("couldn't open link: {err}")))?;
        if status.success() {
            Ok(())
        } else {
            Err(ChatGitError::CommandFailed(
                "Could not open link in browser.".to_owned(),
            ))
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = trimmed;
        Err(ChatGitError::CommandFailed(
            "Opening browser links is only supported on macOS.".to_owned(),
        ))
    }
}

// --- Internals --------------------------------------------------------------------------

/// How a chat branch's work is known to have reached the base branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchMergeEvidence {
    /// The branch's commits are in the base branch's history (merge commit or fast-forward).
    InHistory { base: String },
    /// Each of the branch's commits has an identical patch on the base branch (rebase or
    /// cherry-pick merge).
    Rebased { base: String },
    /// The branch's whole change landed as one commit on the base branch (squash merge).
    Squashed { base: String },
    /// GitHub reports a merged pull request from the branch at its current commit.
    PullRequest { url: String },
}

impl BranchMergeEvidence {
    /// "merged into origin/main", "merged in #42", … for logs and summaries.
    pub fn describe(&self) -> String {
        match self {
            Self::InHistory { base } => format!("merged into {base}"),
            Self::Rebased { base } => format!("rebased onto {base}"),
            Self::Squashed { base } => format!("squash-merged into {base}"),
            Self::PullRequest { url } => format!("merged pull request {url}"),
        }
    }
}

/// How to ask GitHub whether a branch's pull request merged.
#[derive(Debug, Clone)]
pub struct GitHubPullRequestLookup {
    pub gh_binary: PathBuf,
    pub github_auth: GitHubAuth,
    pub path_env: Option<OsString>,
}

/// Brings `origin/<base_branch>` up to date so merges done on the remote are seen. Does
/// nothing when the repository has no `origin` remote.
///
/// It doesn't hold the repository's worktree lock (BRUK-190), though a fetch's connectivity check
/// can read `.git/worktrees/`: it talks to the remote for up to [`GIT_FETCH_TIMEOUT`], too long
/// to keep worktrees waiting, and its callers already carry on when it fails.
pub fn fetch_base_branch(
    project_root: &Path,
    base_branch: &str,
    ssh_auth_sock: Option<&str>,
) -> Result<(), String> {
    let remotes = git_output(project_root, &["remote"])?;
    if !remotes.lines().any(|remote| remote.trim() == "origin") {
        return Ok(());
    }
    let refspec = format!("+refs/heads/{base_branch}:refs/remotes/origin/{base_branch}");
    git_remote_command(
        project_root,
        &["fetch", "--quiet", "--no-tags", "origin", &refspec],
        ssh_auth_sock,
        GIT_FETCH_TIMEOUT,
    )
    .map(|_| ())
}

/// Whether the work on `branch` has reached `base_branch` (locally or on `origin`), and how.
/// `Ok(None)` when it hasn't, or when the branch has no commits of its own yet.
///
/// Checks, in order: the branch is in the base's history (only once a commit was made on it, so
/// a fresh branch, or one only fast-forwarded to the base, isn't taken for merged); every commit
/// was rebased onto the base; its whole change was squashed into one base commit; GitHub has a
/// pull request from it merged into the base that includes its current commit. Commits added
/// after a merge keep the branch unmerged.
pub fn chat_branch_merge_evidence(
    project_root: &Path,
    branch: &str,
    base_branch: &str,
    github: Option<&GitHubPullRequestLookup>,
) -> Result<Option<BranchMergeEvidence>, String> {
    let branch_ref = format!("refs/heads/{branch}");
    let tip = git_output(
        project_root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{branch_ref}^{{commit}}"),
        ],
    )
    .map_err(|_| format!("branch {branch} doesn't exist"))?;

    // Falls back to main or master when the configured branch doesn't exist.
    let base_branch = resolve_base_branch(project_root, Some(base_branch), "");
    let bases: Vec<String> = [format!("origin/{base_branch}"), base_branch.clone()]
        .into_iter()
        .filter(|base| {
            !base_branch.is_empty() && base != branch && git_ref_exists(project_root, base)
        })
        .collect();

    for base in &bases {
        let in_history =
            git_output(project_root, &["merge-base", "--is-ancestor", &tip, base]).is_ok();
        if in_history {
            // A branch nobody committed to also sits in the base's history: a fresh one, or
            // one that was only fast-forwarded (or reset) to the base's commits.
            if branch_has_own_commits(project_root, &branch_ref) {
                return Ok(Some(BranchMergeEvidence::InHistory { base: base.clone() }));
            }
            continue;
        }
        let Ok(cherry) = git_output(project_root, &["cherry", base, &tip]) else {
            continue;
        };
        let marks: Vec<&str> = cherry.lines().filter(|l| !l.trim().is_empty()).collect();
        if !marks.is_empty() && marks.iter().all(|line| line.starts_with('-')) {
            return Ok(Some(BranchMergeEvidence::Rebased { base: base.clone() }));
        }
        if branch_squashed_into(project_root, &tip, base) {
            return Ok(Some(BranchMergeEvidence::Squashed { base: base.clone() }));
        }
    }

    if let Some(github) = github
        && !base_branch.is_empty()
        && branch_was_pushed(project_root, branch)
        && let Some(url) = merged_pull_request_url(project_root, branch, &base_branch, &tip, github)
    {
        return Ok(Some(BranchMergeEvidence::PullRequest { url }));
    }
    Ok(None)
}

/// What happened to a merged branch's copy on its remote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteBranchCleanup {
    /// The branch has no remote (its upstream is a local branch, or the repository has no such
    /// remote), or the remote has no such branch (never pushed, or already deleted, as GitHub
    /// does after a merge).
    NotOnRemote,
    /// The remote was left alone without looking at it, for the reason given: the branch's
    /// upstream is another branch (such as the base branch), or the local branch couldn't be
    /// deleted.
    Skipped(String),
    /// The remote branch was at the local branch's commit and is deleted.
    Deleted {
        remote: String,
        branch: String,
    },
    /// The remote branch is at another commit, so it was left alone.
    Diverged {
        remote: String,
        branch: String,
    },
    Failed(String),
}

/// What [`delete_merged_branch`] did, locally and on the remote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedBranchCleanup {
    /// `Ok(true)` when the local branch was deleted, `Ok(false)` when it was already gone.
    pub local: Result<bool, String>,
    pub remote: RemoteBranchCleanup,
}

/// Deletes a branch already known to be merged into `base_branch`: locally (forced, since a
/// squash-merged branch isn't merged as far as `git branch -d` can tell), and then on its
/// remote when the remote branch is still at the same commit as the local one. A remote branch
/// with other commits is kept.
///
/// The remote is the branch's upstream remote (or `origin` when it has none), and only a
/// remote branch with the same name as the local one is ever deleted, never the base branch.
/// A branch whose upstream is local (`.`) or another branch has nothing on the remote to
/// delete, and the remote isn't touched at all unless the local branch was deleted.
pub fn delete_merged_branch(
    project_root: &Path,
    branch: &str,
    base_branch: &str,
    ssh_auth_sock: Option<&str>,
) -> MergedBranchCleanup {
    let branch_ref = format!("refs/heads/{branch}");
    let Ok(tip) = git_output(
        project_root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{branch_ref}^{{commit}}"),
        ],
    ) else {
        return MergedBranchCleanup {
            local: Ok(false),
            remote: RemoteBranchCleanup::NotOnRemote,
        };
    };
    // Read the upstream before `git branch -D` drops the branch's config.
    let remote = merged_branch_remote(project_root, branch, base_branch);

    // `git branch -D` reads every worktree's `HEAD`, so it holds the repository's worktree lock
    // (BRUK-190), and only for that: not for the checks above, nor for the remote below.
    let local = worktrees::with_worktree_lock_in(project_root, || {
        worktrees::locked_git(
            project_root,
            &["branch", "-D", branch],
            worktrees::GIT_TIMEOUT,
        )
    })
    .map(|_| true);
    if local.is_ok() {
        log::info!(target: "bruk::chat", "chat.git.branch_deleted branch={branch} tip={tip}");
    }

    let remote_outcome = match (&local, remote) {
        (Err(_), _) => {
            RemoteBranchCleanup::Skipped("the local branch couldn't be deleted".to_owned())
        }
        (Ok(_), Err(reason)) => RemoteBranchCleanup::Skipped(reason),
        (Ok(_), Ok(None)) => RemoteBranchCleanup::NotOnRemote,
        (Ok(_), Ok(Some(remote))) => {
            delete_remote_branch_at(project_root, &remote, branch, &tip, ssh_auth_sock)
        }
    };
    MergedBranchCleanup {
        local,
        remote: remote_outcome,
    }
}

/// The remote whose same-named copy of `branch` [`delete_merged_branch`] may delete:
/// `Ok(None)` when the branch has no remote (its upstream is local, or the remote doesn't
/// exist), and `Err` with the reason when its upstream is the base branch or a branch with
/// another name, which must be left alone.
fn merged_branch_remote(
    project_root: &Path,
    branch: &str,
    base_branch: &str,
) -> Result<Option<String>, String> {
    let config = |key: &str| {
        git_output(
            project_root,
            &["config", "--get", &format!("branch.{branch}.{key}")],
        )
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
    };
    // A branch pushed without `-u` has no upstream, but its copy would be on `origin`.
    let remote = config("remote").unwrap_or_else(|| "origin".to_owned());
    if remote == "." {
        return Ok(None);
    }
    let remote_branch = match config("merge") {
        Some(merge) => merge
            .strip_prefix("refs/heads/")
            .unwrap_or(&merge)
            .to_owned(),
        None => branch.to_owned(),
    };
    let base = base_branch.trim();
    let resolved_base = resolve_base_branch(project_root, Some(base), "");
    if [base, resolved_base.as_str()]
        .iter()
        .any(|base| !base.is_empty() && *base == remote_branch)
    {
        return Err(format!(
            "its upstream {remote}/{remote_branch} is the base branch"
        ));
    }
    if remote_branch != branch {
        return Err(format!(
            "its upstream is {remote}/{remote_branch}, not {remote}/{branch}"
        ));
    }
    let has_remote = git_output(project_root, &["remote"])
        .is_ok_and(|out| out.lines().any(|r| r.trim() == remote));
    Ok(has_remote.then_some(remote))
}

/// Deletes `branch` on `remote` when it's there at `tip`.
fn delete_remote_branch_at(
    project_root: &Path,
    remote: &str,
    branch: &str,
    tip: &str,
    ssh_auth_sock: Option<&str>,
) -> RemoteBranchCleanup {
    let remote_ref = format!("refs/heads/{branch}");
    match remote_branch_tip(project_root, remote, branch, ssh_auth_sock) {
        Err(err) => RemoteBranchCleanup::Failed(err),
        Ok(None) => {
            // Forget a stale remote-tracking ref of a branch the remote already deleted.
            let _ = git_output(
                project_root,
                &[
                    "update-ref",
                    "-d",
                    &format!("refs/remotes/{remote}/{branch}"),
                ],
            );
            RemoteBranchCleanup::NotOnRemote
        }
        Ok(Some(sha)) if sha != tip => RemoteBranchCleanup::Diverged {
            remote: remote.to_owned(),
            branch: branch.to_owned(),
        },
        Ok(Some(_)) => {
            match git_remote_command(
                project_root,
                &["push", "--quiet", remote, "--delete", &remote_ref],
                ssh_auth_sock,
                GIT_REMOTE_TIMEOUT,
            ) {
                Ok(_) => {
                    log::info!(
                        target: "bruk::chat",
                        "chat.git.remote_branch_deleted remote={remote} branch={branch}"
                    );
                    RemoteBranchCleanup::Deleted {
                        remote: remote.to_owned(),
                        branch: branch.to_owned(),
                    }
                }
                Err(err) => RemoteBranchCleanup::Failed(err),
            }
        }
    }
}

/// The commit `branch` is at on `remote`, asked of the remote with `git ls-remote`, or
/// `Ok(None)` when the remote has no such branch. Like every call here that talks to a remote,
/// it never stops to ask for credentials or about a host key, and gives up after a minute.
pub fn remote_branch_tip(
    project_root: &Path,
    remote: &str,
    branch: &str,
    ssh_auth_sock: Option<&str>,
) -> Result<Option<String>, String> {
    let remote_ref = format!("refs/heads/{branch}");
    let listed = git_remote_command(
        project_root,
        &["ls-remote", remote, &remote_ref],
        ssh_auth_sock,
        GIT_REMOTE_TIMEOUT,
    )?;
    Ok(listed
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .find(|(_, name)| name.trim() == remote_ref)
        .map(|(sha, _)| sha.trim().to_owned()))
}

/// Runs a git command that talks to a remote. It never stops to ask for credentials: git
/// doesn't prompt, ssh runs in batch mode, and neither has a terminal to ask on. Once `timeout`
/// passes, git and everything it started are stopped.
fn git_remote_command(
    dir: &Path,
    args: &[&str],
    ssh_auth_sock: Option<&str>,
    timeout: Duration,
) -> Result<String, String> {
    let mut cmd = ChildCommand::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .timeout(timeout)
        .new_session();
    if let Some(ssh_command) = git_ssh_command_for(dir) {
        cmd = cmd.env(GIT_SSH_COMMAND_ENV, ssh_command);
    }
    if let Some(sock) = ssh_auth_sock.map(str::trim).filter(|s| !s.is_empty()) {
        cmd = cmd.env(SSH_AUTH_SOCK_ENV, sock);
    }
    let output = cmd
        .run()
        .map_err(|err| format!("couldn't run git {}: {err}", args[0]))?;
    if output.success() {
        Ok(output.stdout_text().trim().to_owned())
    } else {
        Err(last_lines(&output.stderr_text(), 3)
            .map(|text| text.trim_start_matches("fatal: ").to_owned())
            .unwrap_or_else(|| format!("git {} failed", args.join(" "))))
    }
}

/// [`batch_mode_ssh_command`] for a git call in `dir`, from Bruk's environment and, when that
/// sets no ssh command, the repository's `core.sshCommand`.
fn git_ssh_command_for(dir: &Path) -> Option<OsString> {
    let inherited = env::var_os(GIT_SSH_COMMAND_ENV);
    let configured = if inherited.as_deref().is_some_and(is_set) {
        None
    } else {
        git_output(dir, &["config", "--get", "core.sshCommand"]).ok()
    };
    batch_mode_ssh_command(
        inherited.as_deref(),
        configured.as_deref(),
        env::var_os("GIT_SSH").as_deref(),
    )
}

/// The `GIT_SSH_COMMAND` for a git call that talks to a remote, so ssh fails rather than wait
/// for an answer nobody can give: the ssh command git would use anyway (the inherited
/// `GIT_SSH_COMMAND`, or else `core.sshCommand`) with `-o BatchMode=yes` added, so the user's
/// own command and its options still apply, or `ssh -o BatchMode=yes` when neither is set.
/// `None` when only `GIT_SSH` names the ssh program, which can be one that takes no `-o` (such
/// as PuTTY's `plink`), so git is left to run it as it is.
fn batch_mode_ssh_command(
    inherited: Option<&OsStr>,
    configured: Option<&str>,
    git_ssh: Option<&OsStr>,
) -> Option<OsString> {
    let mut command = match inherited
        .filter(|command| is_set(command))
        .or(configured.map(OsStr::new).filter(|command| is_set(command)))
    {
        Some(command) => command.to_os_string(),
        None if git_ssh.is_some_and(is_set) => return None,
        None => OsString::from("ssh"),
    };
    command.push(" ");
    command.push(SSH_BATCH_MODE);
    Some(command)
}

/// Whether an ssh command or program setting holds more than whitespace.
fn is_set(value: &OsStr) -> bool {
    !value.to_string_lossy().trim().is_empty()
}

/// Whether `dir` has modified, staged, or untracked (not ignored) files.
pub fn worktree_has_uncommitted_changes(dir: &Path) -> Result<bool, String> {
    git_output(dir, &["status", "--porcelain", "--untracked-files=normal"])
        .map(|out| !out.trim().is_empty())
}

/// Checks that `path` is still a chat's own checkout of `branch`: the top folder of a linked
/// worktree of the project's repository, with `branch` checked out. Run before removing a chat's
/// worktree and deleting its branch, so a stale record (a folder that's gone, or that now holds
/// another branch, a detached `HEAD` or another checkout) can't take other work with it. The
/// error says what's wrong, as in "Left 'chat' alone: {error}".
pub fn verify_chat_worktree(project_root: &Path, path: &Path, branch: &str) -> Result<(), String> {
    if !path.is_dir() {
        return Err(format!("its worktree folder {} is gone", path.display()));
    }
    if canonical_or_raw(path) == canonical_or_raw(project_root) {
        return Err(format!(
            "its worktree folder {} is the project checkout",
            path.display()
        ));
    }
    let [top, git_dir] = git_rev_parse_paths(path, ["--show-toplevel", "--git-dir"])
        .map_err(|err| format!("couldn't read its worktree: {err}"))?;
    let common_dir = worktrees::git_common_dir(path)
        .map_err(|err| format!("couldn't read its worktree: {err}"))?;
    if top != canonical_or_raw(path) {
        return Err(format!(
            "its worktree folder {} is inside another checkout, not a worktree of its own",
            path.display()
        ));
    }
    if git_dir == common_dir {
        return Err(format!(
            "its worktree folder {} is a repository's main checkout, not a worktree",
            path.display()
        ));
    }
    let project_common_dir = worktrees::git_common_dir(project_root)
        .map_err(|err| format!("couldn't read the project's repository: {err}"))?;
    if common_dir != project_common_dir {
        return Err(format!(
            "its worktree folder {} belongs to another repository",
            path.display()
        ));
    }
    let expected = format!("refs/heads/{branch}");
    match git_output(path, &["symbolic-ref", "--quiet", "HEAD"]) {
        Ok(head) if head == expected => Ok(()),
        Ok(head) => Err(format!(
            "its worktree has {} checked out, not {branch}",
            head.strip_prefix("refs/heads/").unwrap_or(&head)
        )),
        Err(_) => Err(format!("its worktree's HEAD is detached, not on {branch}")),
    }
}

/// The paths `git rev-parse` prints for `options` in `dir`, made absolute and canonical.
fn git_rev_parse_paths<const N: usize>(
    dir: &Path,
    options: [&str; N],
) -> Result<[PathBuf; N], String> {
    let mut args = vec!["rev-parse"];
    args.extend(options);
    let out = git_output(dir, &args)?;
    let paths: Vec<PathBuf> = out
        .lines()
        .map(|line| canonical_or_raw(&dir.join(line.trim())))
        .collect();
    paths
        .try_into()
        .map_err(|_| format!("git rev-parse printed {out:?}"))
}

/// Whether a commit was ever made on the branch, going by its reflog. A commit, amend,
/// cherry-pick, revert, `git am` or merge commit counts. Being fast-forwarded, reset or rebased
/// doesn't, since that only brings in commits made elsewhere, and a branch fast-forwarded to the
/// base would otherwise look merged. Without a reflog (expired, or disabled) the answer is "no",
/// so the branch isn't taken for merged.
fn branch_has_own_commits(project_root: &Path, branch_ref: &str) -> bool {
    git_output(
        project_root,
        &["reflog", "show", "--format=%gs", branch_ref],
    )
    .is_ok_and(|log| log.lines().any(reflog_entry_made_a_commit))
}

/// Whether a reflog entry, going by its subject ("commit: Add x", "merge main: Fast-forward",
/// "reset: moving to main", …), recorded a commit made on the branch.
fn reflog_entry_made_a_commit(subject: &str) -> bool {
    let (action, detail) = subject
        .split_once(':')
        .map_or((subject.trim(), ""), |(action, detail)| {
            (action.trim(), detail.trim())
        });
    // "commit", "commit (amend)", "commit (merge)", "commit (initial)".
    if action == "commit" || action.starts_with("commit (") {
        return true;
    }
    // `git merge` and `git pull` either fast-forward or make a merge commit.
    if action.starts_with("merge ") || action == "pull" || action.starts_with("pull ") {
        return detail.contains("Merge made by");
    }
    matches!(action, "cherry-pick" | "revert" | "am")
}

/// Whether the branch's net change since it left `base` matches one commit on `base`: builds
/// a throwaway commit holding that change and asks `git cherry` whether `base` has it.
fn branch_squashed_into(project_root: &Path, tip: &str, base: &str) -> bool {
    let Ok(merge_base) = git_output(project_root, &["merge-base", base, tip]) else {
        return false;
    };
    // An empty net change (work that was reverted) proves nothing.
    if git_output(project_root, &["diff", "--quiet", &merge_base, tip]).is_ok() {
        return false;
    }
    let tree = format!("{tip}^{{tree}}");
    let Ok(squashed) = git_output(
        project_root,
        &[
            "commit-tree",
            &tree,
            "-p",
            &merge_base,
            "-m",
            "bruk: squash probe",
        ],
    ) else {
        return false;
    };
    git_output(project_root, &["cherry", base, &squashed])
        .is_ok_and(|out| out.trim_start().starts_with('-'))
}

/// Whether the branch ever had a remote: it tracks one, or `origin/<branch>` exists.
fn branch_was_pushed(project_root: &Path, branch: &str) -> bool {
    git_output(
        project_root,
        &["config", "--get", &format!("branch.{branch}.remote")],
    )
    .is_ok()
        || git_ref_exists(project_root, &format!("refs/remotes/origin/{branch}"))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MergedPullRequest {
    #[serde(default)]
    url: String,
    #[serde(default)]
    head_ref_oid: String,
    #[serde(default)]
    base_ref_name: String,
}

/// The URL of a pull request from `branch` merged into `base_branch` that includes the local
/// `tip`, if GitHub has one. A pull request merged into another branch doesn't count. Any
/// failure (no `gh`, not a GitHub repository, offline) counts as "none".
fn merged_pull_request_url(
    project_root: &Path,
    branch: &str,
    base_branch: &str,
    tip: &str,
    github: &GitHubPullRequestLookup,
) -> Option<String> {
    let mut cmd = ChildCommand::new(&github.gh_binary)
        .current_dir(project_root)
        .args([
            "pr",
            "list",
            "--head",
            branch,
            "--base",
            base_branch,
            "--state",
            "merged",
            "--limit",
            "10",
            "--json",
            "url,headRefOid,baseRefName",
        ])
        .env("GH_PROMPT_DISABLED", "1")
        .timeout(GH_PR_LIST_TIMEOUT)
        .new_session();
    for var in GH_DEBUG_ENV_VARS {
        cmd = cmd.env_remove(var);
    }
    if let Some(path_env) = github.path_env.as_ref() {
        cmd = cmd.env("PATH", path_env);
    }
    if let GitHubAuth::PersonalToken(token) = &github.github_auth {
        cmd = cmd.env("GH_TOKEN", token);
    }
    let output = match cmd.run() {
        Ok(output) => output,
        Err(err) => {
            log::debug!(
                target: "bruk::chat",
                "chat.git.pr_lookup_failed branch={branch} err={err}"
            );
            return None;
        }
    };
    if !output.success() {
        let stderr = github.github_auth.redactor().redact(&output.stderr_text());
        log::debug!(
            target: "bruk::chat",
            "chat.git.pr_lookup_failed branch={branch} err={}",
            last_lines(&stderr, 2).unwrap_or_default()
        );
        return None;
    }
    let prs: Vec<MergedPullRequest> = serde_json::from_slice(&output.stdout).ok()?;
    prs.into_iter()
        .find(|pr| {
            pr.base_ref_name == base_branch
                && !pr.head_ref_oid.is_empty()
                && (pr.head_ref_oid == tip
                    || git_output(
                        project_root,
                        &["merge-base", "--is-ancestor", tip, &pr.head_ref_oid],
                    )
                    .is_ok())
        })
        .map(|pr| pr.url)
}

fn canonical_or_raw(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn resolve_base_branch(
    working_dir: &Path,
    requested: Option<&str>,
    current_branch: &str,
) -> String {
    if let Some(base) = requested.map(str::trim).filter(|s| !s.is_empty())
        && (git_ref_exists(working_dir, base)
            || git_ref_exists(working_dir, &format!("origin/{base}")))
    {
        return base.to_owned();
    }
    for candidate in ["main", "master"] {
        if git_ref_exists(working_dir, candidate)
            || git_ref_exists(working_dir, &format!("origin/{candidate}"))
        {
            return candidate.to_owned();
        }
    }
    current_branch.to_owned()
}

fn git_ref_exists(working_dir: &Path, reference: &str) -> bool {
    git_output(
        working_dir,
        &["rev-parse", "--verify", "--quiet", reference],
    )
    .is_ok()
}

/// The commit `HEAD` points at, `None` before the branch's first commit, and the checked-out
/// branch's name, `HEAD` when detached or before the first commit. One git call reads both, so
/// the name always belongs to that commit.
fn read_head(working_dir: &Path) -> (Option<String>, String) {
    let Ok(out) = git_output(working_dir, &["rev-parse", "HEAD", "--abbrev-ref", "HEAD"]) else {
        return (None, "HEAD".to_owned());
    };
    let mut lines = out.lines().map(str::trim).filter(|line| !line.is_empty());
    let sha = lines.next().map(str::to_owned);
    let branch = lines.next().unwrap_or("HEAD").to_owned();
    (sha, branch)
}

/// Where `head` (a commit, or `HEAD`) forked from `base_branch`, or from its `origin` copy
/// when there's no local branch.
fn resolve_merge_base(working_dir: &Path, base_branch: &str, head: &str) -> Option<String> {
    if git_ref_exists(working_dir, base_branch)
        && let Ok(sha) = git_output(working_dir, &["merge-base", base_branch, head])
        && !sha.is_empty()
    {
        return Some(sha);
    }
    let remote_ref = format!("origin/{base_branch}");
    if git_ref_exists(working_dir, &remote_ref)
        && let Ok(sha) = git_output(working_dir, &["merge-base", &remote_ref, head])
        && !sha.is_empty()
    {
        return Some(sha);
    }
    None
}

/// Changes in `working_dir` since `head`, staged or not, plus its new files. With no `head`
/// (no commit yet) it's whatever is staged plus what isn't.
fn collect_uncommitted_diffs(
    working_dir: &Path,
    head: Option<&str>,
) -> (Vec<DiffFileChange>, BTreeSet<String>) {
    let mut diffs = if let Some(head) = head {
        run_git_diff(working_dir, &["diff", head])
    } else {
        let mut combined = run_git_diff(working_dir, &["diff", "--cached"]);
        let unstaged = run_git_diff(working_dir, &["diff"]);
        let seen: BTreeSet<String> = combined.iter().map(|f| f.path.clone()).collect();
        for file in unstaged {
            if !seen.contains(&file.path) {
                combined.push(file);
            }
        }
        combined
    };

    let existing_paths: BTreeSet<String> = diffs.iter().map(|f| f.path.clone()).collect();
    let mut untracked_paths = BTreeSet::new();

    if let Ok(raw_list) = Command::new("git")
        .args(["ls-files", "--others", "--exclude-standard", "-z"])
        .current_dir(working_dir)
        .output()
        && raw_list.status.success()
    {
        for entry in raw_list.stdout.split(|&b| b == 0) {
            if entry.is_empty() || untracked_paths.len() >= MAX_UNTRACKED_FILES {
                continue;
            }
            let rel = String::from_utf8_lossy(entry).into_owned();
            if existing_paths.contains(&rel) {
                continue;
            }
            let full_path = working_dir.join(&rel);
            let diff = match new_entry(&full_path) {
                Some(NewEntry::File) => build_untracked_file_diff(&rel, &full_path),
                Some(NewEntry::Symlink(target)) => build_untracked_symlink_diff(&rel, &target),
                None => continue,
            };
            untracked_paths.insert(rel);
            diffs.push(diff);
        }
    }

    (diffs, untracked_paths)
}

/// What git keeps of a new path: a file, or a symbolic link as the path it points at (a file, a
/// folder or nothing). Folders, nested repositories among them, aren't entries of their own.
#[derive(Debug, Clone, PartialEq, Eq)]
enum NewEntry {
    File,
    Symlink(PathBuf),
}

/// The entry at `path`, without following a symbolic link; `None` for a folder or a path that
/// can't be read.
fn new_entry(path: &Path) -> Option<NewEntry> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() {
        fs::read_link(path).ok().map(NewEntry::Symlink)
    } else {
        meta.is_file().then_some(NewEntry::File)
    }
}

/// A new symbolic link as git shows one: a single line, the path it points at.
fn build_untracked_symlink_diff(rel_path: &str, target: &Path) -> DiffFileChange {
    DiffFileChange {
        path: rel_path.to_owned(),
        additions: 1,
        deletions: 0,
        hunk_header: "@@ -0,0 +1 @@ (new symbolic link)".to_owned(),
        lines: vec![DiffLine {
            kind: DiffLineKind::Added,
            text: target.to_string_lossy().into_owned(),
        }],
    }
}

fn build_untracked_file_diff(rel_path: &str, full_path: &Path) -> DiffFileChange {
    let Ok(bytes) = read_untracked_preview(full_path) else {
        return DiffFileChange {
            path: rel_path.to_owned(),
            additions: 0,
            deletions: 0,
            hunk_header: "@@ new file @@".to_owned(),
            lines: Vec::new(),
        };
    };

    let sample = &bytes[..bytes.len().min(8192)];
    if sample.contains(&0) {
        return DiffFileChange {
            path: rel_path.to_owned(),
            additions: 0,
            deletions: 0,
            hunk_header: "Binary file (new)".to_owned(),
            lines: Vec::new(),
        };
    }

    let truncated = bytes.len() > MAX_UNTRACKED_PREVIEW_BYTES;
    let slice = &bytes[..bytes.len().min(MAX_UNTRACKED_PREVIEW_BYTES)];
    let text = String::from_utf8_lossy(slice);
    let total_lines = text.lines().count();
    let lines: Vec<DiffLine> = text
        .lines()
        .take(MAX_DIFF_PREVIEW_LINES)
        .map(|line| DiffLine {
            kind: DiffLineKind::Added,
            text: line.to_owned(),
        })
        .collect();
    let hunk_header = if truncated {
        format!("@@ -0,0 +1,{total_lines}+ @@ (new file, truncated)")
    } else if total_lines == 0 {
        "@@ -0,0 +0,0 @@ (empty new file)".to_owned()
    } else {
        format!("@@ -0,0 +1,{total_lines} @@ (new file)")
    };

    DiffFileChange {
        path: rel_path.to_owned(),
        additions: total_lines,
        deletions: 0,
        hunk_header,
        lines,
    }
}

/// The start of the file at `path` a new file's preview shows: one byte more than
/// [`MAX_UNTRACKED_PREVIEW_BYTES`] at most, which tells a longer file from one that just fits,
/// so that a large file isn't read whole.
fn read_untracked_preview(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(MAX_UNTRACKED_PREVIEW_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// The commits from `merge_base` up to `head`, how many there are, and their combined diff.
fn collect_branch_commits_and_diffs(
    working_dir: &Path,
    merge_base: &str,
    head: &str,
) -> (usize, Vec<ChatCommitSummary>, Vec<DiffFileChange>) {
    let range = format!("{merge_base}..{head}");
    let count = git_output(working_dir, &["rev-list", "--count", &range])
        .ok()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(0);
    if count == 0 {
        return (0, Vec::new(), Vec::new());
    }

    let max_arg = format!("-n{MAX_COMMITS_LISTED}");
    let commits = git_output(working_dir, &["log", &max_arg, "--format=%h%x09%s", &range])
        .map(|out| {
            out.lines()
                .filter_map(|line| {
                    let (sha, subject) = line.split_once('\t')?;
                    Some(ChatCommitSummary {
                        short_sha: sha.trim().to_owned(),
                        subject: subject.trim().to_owned(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let committed_diffs = run_git_diff(working_dir, &["diff", &range]);
    (count, commits, committed_diffs)
}

fn run_git_diff(working_dir: &Path, diff_args: &[&str]) -> Vec<DiffFileChange> {
    let mut args = vec![
        "-c",
        "diff.noprefix=false",
        "-c",
        "diff.mnemonicPrefix=false",
    ];
    args.extend_from_slice(diff_args);
    args.extend_from_slice(&["--no-ext-diff", "--no-color", "--unified=3"]);
    let Ok(output) = Command::new("git")
        .args(&args)
        .current_dir(working_dir)
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    parse_unified_diff(&String::from_utf8_lossy(&output.stdout))
}

/// Every untracked, not ignored file and symbolic link in `working_dir`. The status keeps only
/// the first [`MAX_UNTRACKED_FILES`] of them, for its preview.
fn list_untracked_files(working_dir: &Path) -> Result<Vec<String>, ChatGitError> {
    let output = Command::new("git")
        .args(["ls-files", "--others", "--exclude-standard", "-z"])
        .current_dir(working_dir)
        .output()
        .map_err(|err| ChatGitError::CommandFailed(format!("couldn't list new files: {err}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(ChatGitError::CommandFailed(
            last_lines(&stderr, 3).unwrap_or_else(|| "couldn't list new files".to_owned()),
        ));
    }
    Ok(output
        .stdout
        .split(|&b| b == 0)
        .filter(|entry| !entry.is_empty())
        .map(|entry| String::from_utf8_lossy(entry).into_owned())
        .filter(|rel| new_entry(&working_dir.join(rel)).is_some())
        .collect())
}

/// What a new path holds, compared without following symbolic links: a file's bytes, or the
/// path a link points at. `None` when nothing is there or it can't be read.
#[derive(PartialEq, Eq)]
enum EntryContents {
    File(Vec<u8>),
    Symlink(PathBuf),
}

fn entry_contents(path: &Path) -> Option<EntryContents> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() {
        fs::read_link(path).ok().map(EntryContents::Symlink)
    } else {
        fs::read(path).ok().map(EntryContents::File)
    }
}

/// Copies a new path from the worktree to the checkout: a file's contents, or a symbolic link
/// as a link to the same path (dangling or a folder's included), as git would check it out.
fn copy_new_entry(src: &Path, dst: &Path) -> std::io::Result<()> {
    match new_entry(src) {
        Some(NewEntry::Symlink(target)) => {
            if fs::read_link(dst).is_ok_and(|existing| existing == target) {
                return Ok(());
            }
            std::os::unix::fs::symlink(&target, dst)
        }
        _ => fs::copy(src, dst).map(|_| ()),
    }
}

fn apply_uncommitted_worktree_changes(
    project_root: &Path,
    worktree_dir: &Path,
    status: &ChatGitStatus,
) -> Result<ChatApplyResult, ChatGitError> {
    // Capture tracked diff (staged + unstaged against HEAD) as raw binary-safe patch.
    let patch_out = Command::new("git")
        .args([
            "-c",
            "diff.noprefix=false",
            "-c",
            "diff.mnemonicPrefix=false",
            "diff",
            "HEAD",
            "--binary",
            "--no-ext-diff",
            "--no-color",
        ])
        .current_dir(worktree_dir)
        .output()
        .map_err(|err| ChatGitError::CommandFailed(format!("couldn't generate patch: {err}")))?;
    if !patch_out.status.success() {
        let stderr = String::from_utf8_lossy(&patch_out.stderr);
        return Err(ChatGitError::CommandFailed(
            last_lines(&stderr, 3).unwrap_or_else(|| "couldn't generate diff patch".to_owned()),
        ));
    }

    // Verify untracked files won't clobber different files already in the main checkout.
    let untracked = list_untracked_files(worktree_dir)?;
    for rel in &untracked {
        let src = worktree_dir.join(rel);
        let dst = project_root.join(rel);
        // A dangling link in the checkout is in the way too.
        if fs::symlink_metadata(&dst).is_ok() {
            let same = entry_contents(&src) == entry_contents(&dst);
            if !same {
                return Err(ChatGitError::CommandFailed(format!(
                    "'{rel}' already exists with different contents in the project checkout."
                )));
            }
        }
    }

    // Dry-run check the tracked patch before mutating `project_root`.
    if !patch_out.stdout.is_empty() {
        run_git_apply(project_root, &["apply", "--check"], &patch_out.stdout).map_err(|err| {
            ChatGitError::CommandFailed(format!(
                "Patch does not apply cleanly to the project checkout: {err}"
            ))
        })?;
        run_git_apply(project_root, &["apply"], &patch_out.stdout)
            .map_err(ChatGitError::CommandFailed)?;
    }

    // Copy untracked files into the project checkout.
    for rel in &untracked {
        let src = worktree_dir.join(rel);
        let dst = project_root.join(rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).map_err(|err| {
                ChatGitError::CommandFailed(format!(
                    "couldn't create folder '{}': {err}",
                    parent.display()
                ))
            })?;
        }
        copy_new_entry(&src, &dst).map_err(|err| {
            ChatGitError::CommandFailed(format!("couldn't copy '{rel}' to checkout: {err}"))
        })?;
    }

    let tracked_files = status
        .uncommitted_diffs
        .iter()
        .filter(|diff| !status.untracked_paths.contains(&diff.path))
        .count();
    let files_applied = tracked_files + untracked.len();
    let noun = if files_applied == 1 { "file" } else { "files" };
    let summary = format!("Applied {files_applied} {noun} to the project checkout.");

    log::info!(
        target: "bruk::chat",
        "chat.git.applied_patch files={files_applied} checkout={}",
        project_root.display()
    );

    Ok(ChatApplyResult {
        summary,
        files_applied,
        commits_applied: 0,
    })
}

fn apply_committed_worktree_branch(
    project_root: &Path,
    worktree_dir: &Path,
    status: &ChatGitStatus,
    ssh_auth_sock: Option<&str>,
) -> Result<ChatApplyResult, ChatGitError> {
    let checkout_dirty = git_output(project_root, &["status", "--porcelain"])
        .map_err(ChatGitError::CommandFailed)?;
    if !checkout_dirty.trim().is_empty() {
        return Err(ChatGitError::CommandFailed(
            "Your project checkout has uncommitted changes. Commit or stash them before applying commits from this worktree.".to_owned(),
        ));
    }

    let files_applied = status.committed_file_count();
    let commits_applied = status.commits_ahead;

    // Prefer fast-forward merge when the checkout hasn't diverged.
    if git_output(project_root, &["merge", "--ff-only", &status.branch]).is_ok() {
        let noun = if commits_applied == 1 {
            "commit"
        } else {
            "commits"
        };
        let summary = format!(
            "Fast-forwarded project checkout with {commits_applied} {noun} from '{}'.",
            status.branch
        );
        log::info!(
            target: "bruk::chat",
            "chat.git.applied_ff branch={} commits={commits_applied}",
            status.branch
        );
        return Ok(ChatApplyResult {
            summary,
            files_applied,
            commits_applied,
        });
    }

    // Otherwise cherry-pick the worktree's commits onto the checkout's current HEAD.
    let merge_base =
        resolve_merge_base(worktree_dir, &status.base_branch, "HEAD").ok_or_else(|| {
            ChatGitError::CommandFailed(format!(
                "Couldn't find merge-base between '{}' and '{}'.",
                status.base_branch, status.branch
            ))
        })?;
    let range = format!("{merge_base}..{}", status.branch);
    if let Err(err) = git_output_with_ssh(project_root, &["cherry-pick", &range], ssh_auth_sock) {
        let _ = git_output(project_root, &["cherry-pick", "--abort"]);
        return Err(ChatGitError::CommandFailed(format!(
            "Cherry-pick conflicted and was aborted cleanly: {err}"
        )));
    }

    let noun = if commits_applied == 1 {
        "commit"
    } else {
        "commits"
    };
    let summary = format!(
        "Cherry-picked {commits_applied} {noun} from '{}' into the project checkout.",
        status.branch
    );
    log::info!(
        target: "bruk::chat",
        "chat.git.applied_cherry_pick branch={} commits={commits_applied}",
        status.branch
    );
    Ok(ChatApplyResult {
        summary,
        files_applied,
        commits_applied,
    })
}

fn run_git_apply(dir: &Path, args: &[&str], patch: &[u8]) -> Result<(), String> {
    let mut child = Command::new("git")
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("couldn't run git {}: {err}", args.join(" ")))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(patch)
            .map_err(|err| format!("couldn't pipe patch to git apply: {err}"))?;
    }
    let output = child
        .wait_with_output()
        .map_err(|err| format!("couldn't wait for git apply: {err}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(last_lines(&stderr, 3).unwrap_or_else(|| "git apply failed".to_owned()))
    }
}

fn git_output(dir: &Path, args: &[&str]) -> Result<String, String> {
    git_output_with_ssh(dir, args, None)
}

fn git_output_with_ssh(
    dir: &Path,
    args: &[&str],
    ssh_auth_sock: Option<&str>,
) -> Result<String, String> {
    let mut cmd = Command::new("git");
    cmd.args(args).current_dir(dir);
    if let Some(sock) = ssh_auth_sock.map(str::trim).filter(|s| !s.is_empty()) {
        cmd.env(SSH_AUTH_SOCK_ENV, sock);
    }
    let output = cmd
        .output()
        .map_err(|err| format!("couldn't run git: {err}"))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(last_lines(&stderr, 3)
            .map(|text| text.trim_start_matches("fatal: ").to_owned())
            .unwrap_or_else(|| format!("git {} failed", args.join(" "))))
    }
}

fn last_lines(text: &str, count: usize) -> Option<String> {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .collect();
    if lines.is_empty() {
        return None;
    }
    let start = lines.len().saturating_sub(count);
    Some(lines[start..].join("\n"))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use tempfile::TempDir;

    use super::*;

    #[test]
    fn a_new_files_preview_reads_no_more_than_it_can_show() {
        let dir = TempDir::new().unwrap();
        let fits = dir.path().join("fits.txt");
        fs::write(&fits, "a".repeat(MAX_UNTRACKED_PREVIEW_BYTES)).unwrap();
        let over = dir.path().join("over.txt");
        fs::write(&over, "a".repeat(MAX_UNTRACKED_PREVIEW_BYTES + 1)).unwrap();
        let large = dir.path().join("large.txt");
        fs::write(&large, "line\n".repeat(MAX_UNTRACKED_PREVIEW_BYTES)).unwrap();

        assert_eq!(
            read_untracked_preview(&large).unwrap().len(),
            MAX_UNTRACKED_PREVIEW_BYTES + 1
        );
        assert_eq!(
            build_untracked_file_diff("fits.txt", &fits).hunk_header,
            "@@ -0,0 +1,1 @@ (new file)"
        );
        assert_eq!(
            build_untracked_file_diff("over.txt", &over).hunk_header,
            "@@ -0,0 +1,1+ @@ (new file, truncated)"
        );
        let shown = build_untracked_file_diff("large.txt", &large);
        let lines = MAX_UNTRACKED_PREVIEW_BYTES / "line\n".len();
        assert_eq!(
            shown.hunk_header,
            format!("@@ -0,0 +1,{}+ @@ (new file, truncated)", lines + 1)
        );
        assert_eq!(shown.lines.len(), (lines + 1).min(MAX_DIFF_PREVIEW_LINES));
    }

    fn init_git_repo(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        git_output(dir, &["init", "-b", "main"]).unwrap();
        git_output(dir, &["config", "user.name", "Test User"]).unwrap();
        git_output(dir, &["config", "user.email", "test@example.com"]).unwrap();
        git_output(dir, &["config", "commit.gpgsign", "false"]).unwrap();
        git_output(dir, &["config", "tag.gpgsign", "false"]).unwrap();
        fs::write(dir.join("README.md"), "hello\n").unwrap();
        git_output(dir, &["add", "README.md"]).unwrap();
        git_output(dir, &["commit", "-m", "initial commit"]).unwrap();
    }

    fn add_worktree(repo: &Path, worktree: &Path, branch: &str) {
        let path = worktree.to_string_lossy().into_owned();
        git_output(repo, &["worktree", "add", "-b", branch, &path, "HEAD"]).unwrap();
    }

    #[test]
    fn deleting_a_merged_branch_waits_for_the_repositorys_worktree_lock() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_git_repo(&repo);
        git_output(&repo, &["branch", "agent/chat-done"]).unwrap();
        let common = worktrees::git_common_dir(&repo).unwrap();
        let waits = worktrees::watch_worktree_lock_waits();
        let held = worktrees::hold_worktree_lock(&common);
        let (done, deleted) = std::sync::mpsc::channel();
        let deleting = repo.clone();
        std::thread::spawn(move || {
            let _ = done.send(delete_merged_branch(
                &deleting,
                "agent/chat-done",
                "main",
                None,
            ));
        });
        assert!(
            waits.wait_for(&common, Duration::from_secs(30)),
            "deleting the branch never waited"
        );
        assert!(deleted.try_recv().is_err());
        assert!(git_ref_exists(&repo, "refs/heads/agent/chat-done"));
        held.release();
        let cleanup = deleted.recv_timeout(Duration::from_secs(30)).unwrap();
        assert_eq!(cleanup.local, Ok(true));
        assert_eq!(cleanup.remote, RemoteBranchCleanup::NotOnRemote);
        assert!(!git_ref_exists(&repo, "refs/heads/agent/chat-done"));
    }

    #[test]
    fn inspects_modified_staged_and_untracked_files() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_git_repo(&repo);

        fs::write(repo.join("README.md"), "hello\nworld\n").unwrap();
        fs::write(repo.join("new_file.rs"), "fn main() {}\n").unwrap();

        let status = inspect_chat_git_status(&repo, Some("main"), false).unwrap();
        assert_eq!(status.branch, "main");
        assert_eq!(status.uncommitted_file_count(), 2);
        assert!(status.untracked_paths.contains("new_file.rs"));
        assert!(!status.untracked_paths.contains("README.md"));
        assert_eq!(status.uncommitted_additions(), 2);
        assert_eq!(status.uncommitted_deletions(), 0);
        assert_eq!(status.commits_ahead, 0);
        assert!(!status.can_open_pr());
    }

    #[test]
    fn commits_changes_and_reports_commits_ahead_on_worktree_branch() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        let worktree = temp.path().join("wt");
        init_git_repo(&repo);
        add_worktree(&repo, &worktree, "agent/chat-add-greeting");

        fs::write(worktree.join("README.md"), "hello\ngreeting\n").unwrap();
        fs::write(worktree.join("notes.txt"), "line 1\nline 2\n").unwrap();

        let commit = commit_chat_changes(&worktree, "Add greeting and notes", None).unwrap();
        assert!(!commit.short_sha.is_empty());
        assert_eq!(commit.subject, "Add greeting and notes");
        assert_eq!(commit.files_changed, 2);

        let status = inspect_chat_git_status(&worktree, Some("main"), true).unwrap();
        assert!(!status.has_uncommitted_changes());
        assert_eq!(status.commits_ahead, 1);
        assert_eq!(status.commits.len(), 1);
        assert_eq!(status.commits[0].subject, "Add greeting and notes");
        assert_eq!(status.committed_file_count(), 2);
        assert!(status.can_open_pr());
    }

    #[test]
    fn reads_head_commit_and_branch_together() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        git_output(&repo, &["init", "-b", "main"]).unwrap();
        assert_eq!(read_head(&repo), (None, "HEAD".to_owned()));

        fs::remove_dir_all(&repo).unwrap();
        init_git_repo(&repo);
        let sha = git_output(&repo, &["rev-parse", "HEAD"]).unwrap();
        assert_eq!(read_head(&repo), (Some(sha.clone()), "main".to_owned()));

        git_output(&repo, &["checkout", "--detach"]).unwrap();
        assert_eq!(read_head(&repo), (Some(sha), "HEAD".to_owned()));
    }

    #[test]
    fn a_commit_made_after_head_was_read_shows_once_as_uncommitted() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        let worktree = temp.path().join("wt");
        init_git_repo(&repo);
        add_worktree(&repo, &worktree, "agent/chat-mid-read");
        let base = git_output(&repo, &["rev-parse", "main"]).unwrap();

        commit_file(
            &worktree,
            "first.txt",
            "one
",
            "First",
        );
        let (head, branch) = read_head(&worktree);
        let head = head.unwrap();
        assert_eq!(branch, "agent/chat-mid-read");
        // The agent commits again while the status is still being read.
        commit_file(
            &worktree,
            "second.txt",
            "two
",
            "Second",
        );

        let (uncommitted, untracked) = collect_uncommitted_diffs(&worktree, Some(&head));
        let merge_base = resolve_merge_base(&worktree, "main", &head).unwrap();
        assert_eq!(merge_base, base);
        let (ahead, commits, committed) =
            collect_branch_commits_and_diffs(&worktree, &merge_base, &head);

        let paths = |diffs: &[DiffFileChange]| -> Vec<String> {
            diffs.iter().map(|diff| diff.path.clone()).collect()
        };
        assert_eq!(paths(&uncommitted), vec!["second.txt"]);
        assert!(untracked.is_empty());
        assert_eq!(ahead, 1);
        assert_eq!(commits.len(), 1);
        assert_eq!(commits[0].subject, "First");
        assert_eq!(paths(&committed), vec!["first.txt"]);
    }

    /// The merge base is where the head that was read forked from the base, wherever `HEAD`
    /// is by then: merging the base into the branch mid-read moves `HEAD`'s merge base.
    #[test]
    fn the_merge_base_is_read_from_the_head_that_was_read() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        let worktree = temp.path().join("wt");
        init_git_repo(&repo);
        bare_origin_for(&repo, temp.path());
        add_worktree(&repo, &worktree, "agent/chat-merged-mid-read");
        let base = git_output(&repo, &["rev-parse", "main"]).unwrap();
        commit_file(&worktree, "first.txt", "one\n", "First");
        let (head, _) = read_head(&worktree);
        let head = head.unwrap();

        // While the status is still being read, the base moves on, here and on `origin` (as
        // `trunk`, which has no local branch), and the agent merges it into the chat's branch.
        commit_file(&repo, "upstream.txt", "up\n", "Upstream");
        git_output(&repo, &["push", "origin", "main", "main:trunk"]).unwrap();
        git_output(&repo, &["fetch", "origin"]).unwrap();
        assert!(!git_ref_exists(&worktree, "refs/heads/trunk"));
        git_output(&worktree, &["merge", "--no-ff", "-m", "Merge main", "main"]).unwrap();
        for moved in ["main", "origin/trunk"] {
            let now = git_output(&worktree, &["merge-base", moved, "HEAD"]).unwrap();
            assert_ne!(now, base, "the merge moved HEAD's merge base with {moved}");
        }

        for base_branch in ["main", "trunk"] {
            let merge_base = resolve_merge_base(&worktree, base_branch, &head).unwrap();
            assert_eq!(merge_base, base, "{base_branch}");
            let (ahead, commits, committed) =
                collect_branch_commits_and_diffs(&worktree, &merge_base, &head);
            assert_eq!(ahead, 1, "{base_branch}");
            assert_eq!(commits[0].subject, "First");
            let paths: Vec<&str> = committed.iter().map(|diff| diff.path.as_str()).collect();
            assert_eq!(paths, ["first.txt"], "{base_branch}");
        }
    }

    #[test]
    fn applies_uncommitted_worktree_changes_including_untracked_files_to_checkout() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        let worktree = temp.path().join("wt");
        init_git_repo(&repo);
        add_worktree(&repo, &worktree, "agent/chat-patch");

        fs::write(worktree.join("README.md"), "hello\nfrom worktree\n").unwrap();
        fs::create_dir_all(worktree.join("src")).unwrap();
        fs::write(
            worktree.join("src/helper.rs"),
            "pub fn ok() -> bool { true }\n",
        )
        .unwrap();

        let applied =
            apply_chat_worktree_to_checkout(&repo, &worktree, Some("main"), None).unwrap();
        assert_eq!(applied.files_applied, 2);
        assert_eq!(applied.commits_applied, 0);
        assert_eq!(
            fs::read_to_string(repo.join("README.md")).unwrap(),
            "hello\nfrom worktree\n"
        );
        assert_eq!(
            fs::read_to_string(repo.join("src/helper.rs")).unwrap(),
            "pub fn ok() -> bool { true }\n"
        );
    }

    #[test]
    fn applies_every_new_file_not_just_those_the_preview_shows() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        let worktree = temp.path().join("wt");
        init_git_repo(&repo);
        add_worktree(&repo, &worktree, "agent/chat-many-files");

        fs::write(worktree.join("README.md"), "hello\nfrom worktree\n").unwrap();
        let new_files = MAX_UNTRACKED_FILES + 6;
        fs::create_dir_all(worktree.join("gen")).unwrap();
        for n in 0..new_files {
            fs::write(
                worktree.join(format!("gen/file_{n:03}.txt")),
                format!("{n}\n"),
            )
            .unwrap();
        }

        let status = inspect_chat_git_status(&worktree, Some("main"), true).unwrap();
        assert_eq!(status.untracked_paths.len(), MAX_UNTRACKED_FILES);

        let applied =
            apply_chat_worktree_to_checkout(&repo, &worktree, Some("main"), None).unwrap();
        assert_eq!(applied.files_applied, new_files + 1);
        for n in 0..new_files {
            assert_eq!(
                fs::read_to_string(repo.join(format!("gen/file_{n:03}.txt"))).unwrap(),
                format!("{n}\n")
            );
        }
    }

    #[test]
    fn applies_new_symbolic_links_as_links_dangling_and_folder_ones_included() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        let worktree = temp.path().join("wt");
        init_git_repo(&repo);
        add_worktree(&repo, &worktree, "agent/chat-links");

        fs::create_dir_all(worktree.join("docs")).unwrap();
        fs::write(worktree.join("docs/guide.md"), "guide\n").unwrap();
        symlink("README.md", worktree.join("readme-link")).unwrap();
        symlink("missing.txt", worktree.join("dangling")).unwrap();
        symlink("docs", worktree.join("docs-link")).unwrap();
        // The checkout already has the same link, which stays as it is.
        symlink("README.md", repo.join("readme-link")).unwrap();

        let status = inspect_chat_git_status(&worktree, Some("main"), true).unwrap();
        for path in ["readme-link", "dangling", "docs-link", "docs/guide.md"] {
            assert!(
                status.untracked_paths.contains(path),
                "{path}: {:?}",
                status.untracked_paths
            );
        }
        let dangling = status
            .uncommitted_diffs
            .iter()
            .find(|diff| diff.path == "dangling")
            .unwrap();
        assert_eq!(dangling.additions, 1);
        assert_eq!(dangling.lines[0].text, "missing.txt");

        let applied =
            apply_chat_worktree_to_checkout(&repo, &worktree, Some("main"), None).unwrap();
        assert_eq!(applied.files_applied, 4);
        for (link, target) in [
            ("readme-link", "README.md"),
            ("dangling", "missing.txt"),
            ("docs-link", "docs"),
        ] {
            assert_eq!(
                fs::read_link(repo.join(link)).unwrap(),
                Path::new(target),
                "{link}"
            );
        }
        assert_eq!(
            fs::read_to_string(repo.join("docs/guide.md")).unwrap(),
            "guide\n"
        );

        // A file in the checkout where the worktree has a link is in the way, even one holding
        // what the link points at.
        symlink("README.md", worktree.join("clash")).unwrap();
        fs::write(repo.join("clash"), "hello\n").unwrap();
        let err = apply_chat_worktree_to_checkout(&repo, &worktree, Some("main"), None)
            .unwrap_err()
            .to_string();
        assert!(err.contains("'clash' already exists"), "{err}");
        assert_eq!(fs::read_to_string(repo.join("clash")).unwrap(), "hello\n");
    }

    /// A dangling link in the checkout where the chat adds a file is in the way too: copying the
    /// file over it would write it where the link points.
    #[test]
    fn a_dangling_link_in_the_checkout_stops_apply() {
        use std::os::unix::fs::symlink;

        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        let worktree = temp.path().join("wt");
        init_git_repo(&repo);
        add_worktree(&repo, &worktree, "agent/chat-dangling-dest");
        fs::write(worktree.join("notes.txt"), "notes\n").unwrap();
        symlink("missing", repo.join("notes.txt")).unwrap();

        let err = apply_chat_worktree_to_checkout(&repo, &worktree, Some("main"), None)
            .unwrap_err()
            .to_string();

        assert!(err.contains("'notes.txt' already exists"), "{err}");
        assert_eq!(
            fs::read_link(repo.join("notes.txt")).unwrap(),
            Path::new("missing")
        );
        assert!(fs::symlink_metadata(repo.join("missing")).is_err());
    }

    #[test]
    fn applies_committed_worktree_branch_via_ff_and_cherry_pick() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        let worktree = temp.path().join("wt");
        init_git_repo(&repo);
        add_worktree(&repo, &worktree, "agent/chat-commit");

        fs::write(worktree.join("feature.txt"), "shipped\n").unwrap();
        commit_chat_changes(&worktree, "Add feature", None).unwrap();

        // Advance main on a different file so cherry-pick path is exercised too.
        fs::write(repo.join("other.txt"), "main moved\n").unwrap();
        git_output(&repo, &["add", "other.txt"]).unwrap();
        git_output(&repo, &["commit", "-m", "main commit"]).unwrap();

        let applied =
            apply_chat_worktree_to_checkout(&repo, &worktree, Some("main"), None).unwrap();
        assert_eq!(applied.commits_applied, 1);
        assert_eq!(
            fs::read_to_string(repo.join("feature.txt")).unwrap(),
            "shipped\n"
        );
        assert_eq!(
            fs::read_to_string(repo.join("other.txt")).unwrap(),
            "main moved\n"
        );
    }

    #[test]
    fn refuses_apply_when_worktree_has_both_commits_and_uncommitted_edits() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        let worktree = temp.path().join("wt");
        init_git_repo(&repo);
        add_worktree(&repo, &worktree, "agent/chat-mixed");

        fs::write(worktree.join("a.txt"), "one\n").unwrap();
        commit_chat_changes(&worktree, "Commit one", None).unwrap();
        fs::write(worktree.join("b.txt"), "uncommitted\n").unwrap();

        let err =
            apply_chat_worktree_to_checkout(&repo, &worktree, Some("main"), None).unwrap_err();
        assert!(
            err.to_string()
                .contains("both commits and uncommitted edits")
        );
    }

    #[cfg(unix)]
    #[test]
    fn pushes_branch_and_opens_pull_request_via_gh() {
        let temp = TempDir::new().unwrap();
        let bare = temp.path().join("origin.git");
        fs::create_dir_all(&bare).unwrap();
        git_output(&bare, &["init", "--bare"]).unwrap();

        let repo = temp.path().join("repo");
        init_git_repo(&repo);
        git_output(&repo, &["remote", "add", "origin", &bare.to_string_lossy()]).unwrap();
        git_output(&repo, &["push", "-u", "origin", "main"]).unwrap();

        let worktree = temp.path().join("wt");
        add_worktree(&repo, &worktree, "agent/chat-pr");
        fs::write(worktree.join("README.md"), "hello\npr\n").unwrap();
        commit_chat_changes(&worktree, "Add PR line", None).unwrap();

        let bin_dir = temp.path().join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let gh_log = temp.path().join("gh.log");
        let gh_bin = bin_dir.join("gh");
        fs::write(
            &gh_bin,
            format!(
                "#!/bin/sh\necho \"$*\" > '{}'\necho 'https://github.com/acme/repo/pull/42'\n",
                gh_log.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&gh_bin, fs::Permissions::from_mode(0o755)).unwrap();

        let result = open_chat_pull_request(&ChatPullRequestRequest {
            working_dir: worktree.clone(),
            branch: "agent/chat-pr".to_owned(),
            base_branch: Some("main".to_owned()),
            title: "Add PR line".to_owned(),
            body: "Summary from chat".to_owned(),
            draft: true,
            github_auth: Some(GitHubAuth::GitHubCli),
            gh_binary: Some(gh_bin),
            ssh_auth_sock: None,
            path_env: None,
        })
        .unwrap();

        assert_eq!(result.url, "https://github.com/acme/repo/pull/42");
        assert!(result.draft);
        let args = fs::read_to_string(&gh_log).unwrap();
        assert!(args.contains("pr create"));
        assert!(args.contains("--draft"));
        assert!(args.contains("--base main"));

        // Confirm branch was pushed to bare origin.
        let remote_heads = git_output(&bare, &["branch", "--list"]).unwrap();
        assert!(remote_heads.contains("agent/chat-pr"));
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_pull_request_never_shows_the_personal_token() {
        let temp = TempDir::new().unwrap();
        let bare = temp.path().join("origin.git");
        fs::create_dir_all(&bare).unwrap();
        git_output(&bare, &["init", "--bare"]).unwrap();

        let repo = temp.path().join("repo");
        init_git_repo(&repo);
        git_output(&repo, &["remote", "add", "origin", &bare.to_string_lossy()]).unwrap();
        git_output(&repo, &["push", "-u", "origin", "main"]).unwrap();

        let worktree = temp.path().join("wt");
        add_worktree(&repo, &worktree, "agent/chat-pr-fail");
        fs::write(worktree.join("README.md"), "hello\npr\n").unwrap();
        commit_chat_changes(&worktree, "Add PR line", None).unwrap();

        let bin_dir = temp.path().join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let gh_bin = bin_dir.join("gh");
        fs::write(
            &gh_bin,
            "#!/bin/sh\necho \"HTTP 403: token $GH_TOKEN can't create pull requests\" >&2\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(&gh_bin, fs::Permissions::from_mode(0o755)).unwrap();

        let token = "ghp_leaky_secret_1234567890";
        let err = open_chat_pull_request(&ChatPullRequestRequest {
            working_dir: worktree,
            branch: "agent/chat-pr-fail".to_owned(),
            base_branch: Some("main".to_owned()),
            title: "Add PR line".to_owned(),
            body: "Summary from chat".to_owned(),
            draft: false,
            github_auth: Some(GitHubAuth::PersonalToken(token.to_owned())),
            gh_binary: Some(gh_bin),
            ssh_auth_sock: None,
            path_env: None,
        })
        .unwrap_err()
        .to_string();

        assert!(!err.contains(token), "{err}");
        assert!(
            err.contains("token [secret:GH_TOKEN] can't create"),
            "{err}"
        );
    }

    fn commit_file(dir: &Path, name: &str, contents: &str, message: &str) -> String {
        fs::write(dir.join(name), contents).unwrap();
        git_output(dir, &["add", name]).unwrap();
        git_output(dir, &["commit", "-m", message]).unwrap();
        git_output(dir, &["rev-parse", "HEAD"]).unwrap()
    }

    fn merge_state(repo: &Path, branch: &str) -> Option<BranchMergeEvidence> {
        chat_branch_merge_evidence(repo, branch, "main", None).unwrap()
    }

    #[test]
    fn a_branch_without_commits_of_its_own_is_not_merged() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_git_repo(&repo);
        add_worktree(&repo, &temp.path().join("wt"), "agent/chat-fresh");
        // Even once the base branch moves on.
        commit_file(&repo, "other.txt", "other\n", "Unrelated work");

        assert_eq!(merge_state(&repo, "agent/chat-fresh"), None);
    }

    #[test]
    fn a_branch_only_fast_forwarded_to_the_base_is_not_merged() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        let worktree = temp.path().join("wt");
        init_git_repo(&repo);
        add_worktree(&repo, &worktree, "agent/chat-synced");
        // Brought up to date with the base, by merge or by reset, with no work of its own.
        commit_file(&repo, "other.txt", "other\n", "Unrelated work");
        git_output(&worktree, &["merge", "--ff-only", "main"]).unwrap();
        commit_file(&repo, "more.txt", "more\n", "More unrelated work");
        git_output(&worktree, &["reset", "--hard", "main"]).unwrap();
        assert_eq!(merge_state(&repo, "agent/chat-synced"), None);

        // Its own commit, once fast-forwarded into the base, is merged.
        commit_file(&worktree, "mine.txt", "mine\n", "Chat work");
        assert_eq!(merge_state(&repo, "agent/chat-synced"), None);
        git_output(&repo, &["merge", "--ff-only", "agent/chat-synced"]).unwrap();
        assert_eq!(
            merge_state(&repo, "agent/chat-synced"),
            Some(BranchMergeEvidence::InHistory {
                base: "main".to_owned()
            })
        );
    }

    #[test]
    fn tells_commits_made_on_a_branch_from_commits_brought_in() {
        for subject in [
            "commit: Add x",
            "commit: fix: a subject with a colon",
            "commit:",
            "commit (amend): Add x",
            "commit (merge): Merge branch 'main'",
            "commit (initial): Start",
            "cherry-pick: Add x",
            "revert: Revert \"Add x\"",
            "am: Add x",
            "merge main: Merge made by the 'ort' strategy.",
            "pull origin main: Merge made by the 'ort' strategy.",
            "pull git@github.com:acme/repo.git main: Merge made by the 'ort' strategy.",
        ] {
            assert!(reflog_entry_made_a_commit(subject), "{subject}");
        }
        for subject in [
            "",
            "branch: Created from HEAD",
            "branch: Reset to main",
            "merge main: Fast-forward",
            "pull: Fast-forward",
            "pull -q . main: Fast-forward",
            "reset: moving to origin/main",
            "rebase (finish): refs/heads/agent/chat-x onto 0123abcd",
            "pull --rebase (finish): refs/heads/agent/chat-x onto 0123abcd",
        ] {
            assert!(!reflog_entry_made_a_commit(subject), "{subject}");
        }
    }

    #[test]
    fn detects_merge_commits_and_fast_forwards() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        let worktree = temp.path().join("wt");
        init_git_repo(&repo);
        add_worktree(&repo, &worktree, "agent/chat-merged");
        commit_file(&worktree, "feature.txt", "feature\n", "Add feature");
        assert_eq!(merge_state(&repo, "agent/chat-merged"), None);

        git_output(
            &repo,
            &["merge", "--no-ff", "-m", "Merge", "agent/chat-merged"],
        )
        .unwrap();
        assert_eq!(
            merge_state(&repo, "agent/chat-merged"),
            Some(BranchMergeEvidence::InHistory {
                base: "main".to_owned()
            })
        );

        // Work added after the merge isn't merged.
        commit_file(&worktree, "more.txt", "more\n", "More work");
        assert_eq!(merge_state(&repo, "agent/chat-merged"), None);
    }

    #[test]
    fn detects_rebased_and_squashed_branches() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_git_repo(&repo);
        commit_file(&repo, "base.txt", "base\n", "Base moves on");

        let rebased = temp.path().join("rebased");
        add_worktree(&repo, &rebased, "agent/chat-rebased");
        git_output(&rebased, &["reset", "--hard", "HEAD~1"]).unwrap();
        let first = commit_file(&rebased, "a.txt", "a\n", "Add a");
        let second = commit_file(&rebased, "b.txt", "b\n", "Add b");
        git_output(&repo, &["cherry-pick", &first, &second]).unwrap();
        assert_eq!(
            merge_state(&repo, "agent/chat-rebased"),
            Some(BranchMergeEvidence::Rebased {
                base: "main".to_owned()
            })
        );

        let squashed = temp.path().join("squashed");
        add_worktree(&repo, &squashed, "agent/chat-squashed");
        commit_file(&squashed, "c.txt", "c\n", "Add c");
        commit_file(&squashed, "c.txt", "c\nd\n", "Extend c");
        assert_eq!(merge_state(&repo, "agent/chat-squashed"), None);
        git_output(&repo, &["merge", "--squash", "agent/chat-squashed"]).unwrap();
        git_output(&repo, &["commit", "-m", "Squashed c (#7)"]).unwrap();
        assert_eq!(
            merge_state(&repo, "agent/chat-squashed"),
            Some(BranchMergeEvidence::Squashed {
                base: "main".to_owned()
            })
        );
    }

    #[test]
    fn prefers_the_remote_base_branch_after_fetching_it() {
        let temp = TempDir::new().unwrap();
        let bare = temp.path().join("origin.git");
        fs::create_dir_all(&bare).unwrap();
        git_output(&bare, &["init", "--bare", "-b", "main"]).unwrap();
        let repo = temp.path().join("repo");
        init_git_repo(&repo);
        git_output(&repo, &["remote", "add", "origin", &bare.to_string_lossy()]).unwrap();
        git_output(&repo, &["push", "-u", "origin", "main"]).unwrap();

        let worktree = temp.path().join("wt");
        add_worktree(&repo, &worktree, "agent/chat-remote");
        commit_file(&worktree, "r.txt", "r\n", "Remote work");
        // Merged on the remote; the local main stays behind.
        git_output(&repo, &["push", "origin", "agent/chat-remote:main"]).unwrap();
        git_output(&repo, &["update-ref", "refs/remotes/origin/main", "main"]).unwrap();
        assert_eq!(merge_state(&repo, "agent/chat-remote"), None);

        fetch_base_branch(&repo, "main", None).unwrap();
        assert_eq!(
            merge_state(&repo, "agent/chat-remote"),
            Some(BranchMergeEvidence::InHistory {
                base: "origin/main".to_owned()
            })
        );
    }

    #[cfg(unix)]
    #[test]
    fn asks_github_about_pushed_branches_and_requires_the_merged_commit() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        let worktree = temp.path().join("wt");
        init_git_repo(&repo);
        add_worktree(&repo, &worktree, "agent/chat-pr");
        let tip = commit_file(&worktree, "pr.txt", "pr\n", "PR work");
        // Rewritten on merge, so only GitHub knows.
        commit_file(&repo, "pr.txt", "pr, edited on merge\n", "PR work (#9)");
        git_output(&repo, &["config", "branch.agent/chat-pr.remote", "origin"]).unwrap();

        let bin_dir = temp.path().join("bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let gh_bin = bin_dir.join("gh");
        let gh_args = bin_dir.join("gh.args");
        let write_gh = |oid: &str, base: &str| {
            fs::write(
                &gh_bin,
                format!(
                    "#!/bin/sh\necho \"$*\" > '{}'\necho '[{{\"url\":\"https://github.com/acme/repo/pull/9\",\"headRefOid\":\"{oid}\",\"baseRefName\":\"{base}\"}}]'\n",
                    gh_args.display()
                ),
            )
            .unwrap();
            fs::set_permissions(&gh_bin, fs::Permissions::from_mode(0o755)).unwrap();
        };
        let lookup = GitHubPullRequestLookup {
            gh_binary: gh_bin.clone(),
            github_auth: GitHubAuth::GitHubCli,
            path_env: None,
        };

        write_gh(&tip, "main");
        assert_eq!(
            chat_branch_merge_evidence(&repo, "agent/chat-pr", "main", Some(&lookup)).unwrap(),
            Some(BranchMergeEvidence::PullRequest {
                url: "https://github.com/acme/repo/pull/9".to_owned()
            })
        );
        let args = fs::read_to_string(&gh_args).unwrap();
        assert!(
            args.contains("--head agent/chat-pr --base main ")
                && args.contains("url,headRefOid,baseRefName"),
            "{args}"
        );

        // A pull request merged into another branch didn't reach the base.
        write_gh(&tip, "release");
        assert_eq!(
            chat_branch_merge_evidence(&repo, "agent/chat-pr", "main", Some(&lookup)).unwrap(),
            None
        );
        write_gh(&tip, "main");

        // The pull request merged an older commit; newer work is still unmerged.
        commit_file(&worktree, "later.txt", "later\n", "Later work");
        assert_eq!(
            chat_branch_merge_evidence(&repo, "agent/chat-pr", "main", Some(&lookup)).unwrap(),
            None
        );
    }

    #[test]
    fn reports_uncommitted_changes_in_a_worktree() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        let worktree = temp.path().join("wt");
        init_git_repo(&repo);
        add_worktree(&repo, &worktree, "agent/chat-dirty");
        assert!(!worktree_has_uncommitted_changes(&worktree).unwrap());
        fs::write(worktree.join("scratch.txt"), "notes\n").unwrap();
        assert!(worktree_has_uncommitted_changes(&worktree).unwrap());
    }

    #[test]
    fn trusts_only_a_worktree_of_the_project_with_the_chat_branch_checked_out() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_git_repo(&repo);
        let worktree = temp.path().join("wt");
        add_worktree(&repo, &worktree, "agent/chat-own");
        assert_eq!(
            verify_chat_worktree(&repo, &worktree, "agent/chat-own"),
            Ok(())
        );

        // Switched to another branch, or detached.
        git_output(&worktree, &["switch", "-c", "agent/other"]).unwrap();
        assert_eq!(
            verify_chat_worktree(&repo, &worktree, "agent/chat-own"),
            Err("its worktree has agent/other checked out, not agent/chat-own".to_owned())
        );
        git_output(&worktree, &["switch", "--detach", "agent/chat-own"]).unwrap();
        assert_eq!(
            verify_chat_worktree(&repo, &worktree, "agent/chat-own"),
            Err("its worktree's HEAD is detached, not on agent/chat-own".to_owned())
        );

        // The project checkout, or a folder in it, even with the branch checked out.
        git_output(&repo, &["switch", "agent/chat-own"]).unwrap();
        let err = verify_chat_worktree(&repo, &repo, "agent/chat-own").unwrap_err();
        assert!(err.contains("is the project checkout"), "{err}");
        let err = verify_chat_worktree(&worktree, &repo, "agent/chat-own").unwrap_err();
        assert!(err.contains("main checkout"), "{err}");
        let inside = repo.join("docs");
        fs::create_dir_all(&inside).unwrap();
        let err = verify_chat_worktree(&repo, &inside, "agent/chat-own").unwrap_err();
        assert!(err.contains("inside another checkout"), "{err}");

        // Another repository's worktree, on a branch of the same name.
        let other = temp.path().join("other");
        init_git_repo(&other);
        let other_worktree = temp.path().join("other-wt");
        add_worktree(&other, &other_worktree, "agent/chat-own");
        let err = verify_chat_worktree(&repo, &other_worktree, "agent/chat-own").unwrap_err();
        assert!(err.contains("another repository"), "{err}");

        // Gone.
        let gone = temp.path().join("gone");
        assert_eq!(
            verify_chat_worktree(&repo, &gone, "agent/chat-own"),
            Err(format!("its worktree folder {} is gone", gone.display()))
        );
    }

    #[test]
    fn keeps_a_worktree_with_submodules_and_their_unpushed_commits() {
        use crate::chat::{remove_chat_worktree, worktree_has_submodules};

        let temp = TempDir::new().unwrap();
        let sub = temp.path().join("sub");
        init_git_repo(&sub);
        let repo = temp.path().join("repo");
        init_git_repo(&repo);
        let plain = temp.path().join("plain");
        add_worktree(&repo, &plain, "agent/chat-plain");
        assert!(!worktree_has_submodules(&plain));

        let file_transport = ["-c", "protocol.file.allow=always"];
        let sub_url = sub.to_string_lossy().into_owned();
        let mut add = file_transport.to_vec();
        add.extend(["submodule", "add", "--quiet", &sub_url, "sub"]);
        git_output(&repo, &add).unwrap();
        git_output(&repo, &["commit", "-m", "Add sub"]).unwrap();

        let worktree = temp.path().join("wt");
        add_worktree(&repo, &worktree, "agent/chat-sub");
        // Declared, but not checked out here: nothing of its own to lose.
        assert!(!worktree_has_submodules(&worktree));
        let mut update = file_transport.to_vec();
        update.extend(["submodule", "update", "--quiet", "--init"]);
        git_output(&worktree, &update).unwrap();
        assert!(worktree_has_submodules(&worktree));
        let checkout = worktree.join("sub");
        for (key, value) in [
            ("user.name", "Test User"),
            ("user.email", "test@example.com"),
            ("commit.gpgsign", "false"),
        ] {
            git_output(&checkout, &["config", key, value]).unwrap();
        }
        let unpushed = commit_file(&checkout, "s.txt", "s\n", "Unpushed submodule work");

        let err = remove_chat_worktree(&repo, &worktree).unwrap_err();
        assert!(err.contains("has submodules"), "{err}");
        assert_eq!(
            git_output(&checkout, &["rev-parse", "HEAD"]).unwrap(),
            unpushed
        );
        assert!(
            git_output(&repo, &["worktree", "list"])
                .unwrap()
                .contains("agent/chat-sub")
        );

        // One without goes as before.
        remove_chat_worktree(&repo, &plain).unwrap();
        assert!(!plain.exists());
    }

    fn bare_origin_for(repo: &Path, temp: &Path) -> PathBuf {
        let bare = temp.join("origin.git");
        fs::create_dir_all(&bare).unwrap();
        git_output(&bare, &["init", "--bare", "-b", "main"]).unwrap();
        git_output(repo, &["remote", "add", "origin", &bare.to_string_lossy()]).unwrap();
        git_output(repo, &["push", "-u", "origin", "main"]).unwrap();
        bare
    }

    #[test]
    fn deletes_a_merged_branch_locally_and_on_the_remote_when_even() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_git_repo(&repo);
        let bare = bare_origin_for(&repo, temp.path());
        let worktree = temp.path().join("wt");
        add_worktree(&repo, &worktree, "agent/chat-even");
        commit_file(&worktree, "e.txt", "e\n", "Even work");
        git_output(&worktree, &["push", "-u", "origin", "agent/chat-even"]).unwrap();
        git_output(
            &repo,
            &["merge", "--no-ff", "-m", "Merge", "agent/chat-even"],
        )
        .unwrap();
        git_output(&repo, &["worktree", "remove", &worktree.to_string_lossy()]).unwrap();

        let cleanup = delete_merged_branch(&repo, "agent/chat-even", "main", None);
        assert_eq!(cleanup.local, Ok(true));
        assert_eq!(
            cleanup.remote,
            RemoteBranchCleanup::Deleted {
                remote: "origin".to_owned(),
                branch: "agent/chat-even".to_owned()
            }
        );
        assert!(!git_ref_exists(&repo, "refs/heads/agent/chat-even"));
        assert!(!git_ref_exists(
            &repo,
            "refs/remotes/origin/agent/chat-even"
        ));
        assert!(!git_ref_exists(&bare, "refs/heads/agent/chat-even"));
        assert!(git_ref_exists(&bare, "refs/heads/main"));
    }

    #[test]
    fn keeps_a_remote_branch_at_another_commit_and_skips_unpushed_ones() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_git_repo(&repo);
        let bare = bare_origin_for(&repo, temp.path());

        let ahead = temp.path().join("ahead");
        add_worktree(&repo, &ahead, "agent/chat-ahead");
        commit_file(&ahead, "a.txt", "a\n", "Pushed work");
        git_output(&ahead, &["push", "-u", "origin", "agent/chat-ahead"]).unwrap();
        commit_file(&ahead, "a.txt", "a\nmore\n", "Unpushed work");
        git_output(&repo, &["worktree", "remove", &ahead.to_string_lossy()]).unwrap();

        let cleanup = delete_merged_branch(&repo, "agent/chat-ahead", "main", None);
        assert_eq!(cleanup.local, Ok(true));
        assert_eq!(
            cleanup.remote,
            RemoteBranchCleanup::Diverged {
                remote: "origin".to_owned(),
                branch: "agent/chat-ahead".to_owned()
            }
        );
        assert!(git_ref_exists(&bare, "refs/heads/agent/chat-ahead"));

        let local_only = temp.path().join("local");
        add_worktree(&repo, &local_only, "agent/chat-local");
        commit_file(&local_only, "l.txt", "l\n", "Local work");
        git_output(
            &repo,
            &["worktree", "remove", &local_only.to_string_lossy()],
        )
        .unwrap();
        let cleanup = delete_merged_branch(&repo, "agent/chat-local", "main", None);
        assert_eq!(cleanup.local, Ok(true));
        assert_eq!(cleanup.remote, RemoteBranchCleanup::NotOnRemote);

        // Already gone.
        let cleanup = delete_merged_branch(&repo, "agent/chat-local", "main", None);
        assert_eq!(cleanup.local, Ok(false));
    }

    /// Gives `branch` a commit, fast-forwards `main` to it and pushes `main`, so
    /// `origin/main` is at the branch's tip, then removes the worktree.
    fn fast_forward_main_to(repo: &Path, worktree: &Path, branch: &str) {
        add_worktree(repo, worktree, branch);
        commit_file(worktree, "ff.txt", "ff\n", "Chat work");
        git_output(repo, &["merge", "--ff-only", branch]).unwrap();
        git_output(repo, &["push", "origin", "main"]).unwrap();
        git_output(repo, &["worktree", "remove", &worktree.to_string_lossy()]).unwrap();
    }

    #[test]
    fn never_deletes_origin_main_for_a_branch_tracking_the_local_main() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_git_repo(&repo);
        let bare = bare_origin_for(&repo, temp.path());
        fast_forward_main_to(&repo, &temp.path().join("wt"), "agent/chat-dot");
        // What `branch.autoSetupMerge=always` gives a branch made from the local `main`.
        git_output(
            &repo,
            &["branch", "--set-upstream-to=main", "agent/chat-dot"],
        )
        .unwrap();
        assert_eq!(
            git_output(&repo, &["config", "branch.agent/chat-dot.remote"]).unwrap(),
            "."
        );
        let main_tip = git_output(&bare, &["rev-parse", "refs/heads/main"]).unwrap();

        let cleanup = delete_merged_branch(&repo, "agent/chat-dot", "main", None);
        assert_eq!(cleanup.local, Ok(true));
        assert_eq!(cleanup.remote, RemoteBranchCleanup::NotOnRemote);
        assert_eq!(
            git_output(&bare, &["rev-parse", "refs/heads/main"]).unwrap(),
            main_tip
        );
        assert!(git_ref_exists(&repo, "refs/remotes/origin/main"));
    }

    #[test]
    fn leaves_alone_an_upstream_that_is_the_base_or_another_branch() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_git_repo(&repo);
        let bare = bare_origin_for(&repo, temp.path());

        // What `branch.autoSetupMerge=inherit` gives a branch made from `main`.
        fast_forward_main_to(&repo, &temp.path().join("wt"), "agent/chat-inherit");
        git_output(
            &repo,
            &[
                "branch",
                "--set-upstream-to=origin/main",
                "agent/chat-inherit",
            ],
        )
        .unwrap();
        let cleanup = delete_merged_branch(&repo, "agent/chat-inherit", "main", None);
        assert_eq!(cleanup.local, Ok(true));
        assert_eq!(
            cleanup.remote,
            RemoteBranchCleanup::Skipped("its upstream origin/main is the base branch".to_owned())
        );
        assert!(git_ref_exists(&bare, "refs/heads/main"));
        assert!(git_ref_exists(&repo, "refs/remotes/origin/main"));

        // An upstream with another name, even at the same commit, isn't this branch's copy.
        let other = temp.path().join("other");
        add_worktree(&repo, &other, "agent/chat-other");
        commit_file(&other, "o.txt", "o\n", "Other work");
        git_output(
            &other,
            &["push", "-u", "origin", "agent/chat-other:agent/shared"],
        )
        .unwrap();
        git_output(&repo, &["worktree", "remove", &other.to_string_lossy()]).unwrap();
        let cleanup = delete_merged_branch(&repo, "agent/chat-other", "main", None);
        assert_eq!(cleanup.local, Ok(true));
        assert_eq!(
            cleanup.remote,
            RemoteBranchCleanup::Skipped(
                "its upstream is origin/agent/shared, not origin/agent/chat-other".to_owned()
            )
        );
        assert!(git_ref_exists(&bare, "refs/heads/agent/shared"));
    }

    #[test]
    fn never_deletes_the_base_branch_on_the_remote() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_git_repo(&repo);
        let bare = bare_origin_for(&repo, temp.path());
        let worktree = temp.path().join("wt");
        add_worktree(&repo, &worktree, "release");
        commit_file(&worktree, "r.txt", "r\n", "Release work");
        git_output(&worktree, &["push", "-u", "origin", "release"]).unwrap();
        git_output(&repo, &["worktree", "remove", &worktree.to_string_lossy()]).unwrap();

        let cleanup = delete_merged_branch(&repo, "release", "release", None);
        assert_eq!(cleanup.local, Ok(true));
        assert_eq!(
            cleanup.remote,
            RemoteBranchCleanup::Skipped(
                "its upstream origin/release is the base branch".to_owned()
            )
        );
        assert!(git_ref_exists(&bare, "refs/heads/release"));
    }

    /// With no base branch given, or one that doesn't exist, the base is the one the status
    /// falls back to (`main`), and that is never deleted on the remote either.
    #[test]
    fn never_deletes_the_fallback_base_branch_on_the_remote() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_git_repo(&repo);
        let bare = bare_origin_for(&repo, temp.path());
        // A remote whose default branch is another one, which lets a push delete `main`.
        git_output(&bare, &["branch", "release", "main"]).unwrap();
        git_output(&bare, &["symbolic-ref", "HEAD", "refs/heads/release"]).unwrap();
        // So the local `main` can be deleted.
        git_output(&repo, &["checkout", "--detach"]).unwrap();

        for base in ["", "trunk"] {
            assert_eq!(resolve_base_branch(&repo, Some(base), ""), "main");
            let cleanup = delete_merged_branch(&repo, "main", base, None);
            assert_eq!(cleanup.local, Ok(true), "base {base:?}");
            assert_eq!(
                cleanup.remote,
                RemoteBranchCleanup::Skipped(
                    "its upstream origin/main is the base branch".to_owned()
                ),
                "base {base:?}"
            );
            assert!(git_ref_exists(&bare, "refs/heads/main"), "base {base:?}");
            git_output(&repo, &["branch", "--track", "main", "origin/main"]).unwrap();
        }
    }

    #[test]
    fn adds_batch_mode_to_the_ssh_command_git_would_use() {
        let batch = |inherited: Option<&str>, configured: Option<&str>, git_ssh: Option<&str>| {
            batch_mode_ssh_command(
                inherited.map(OsStr::new),
                configured,
                git_ssh.map(OsStr::new),
            )
            .map(|command| command.to_string_lossy().into_owned())
        };
        assert_eq!(
            batch(None, None, None).as_deref(),
            Some("ssh -o BatchMode=yes")
        );
        // The user's own command, and its options, still apply.
        assert_eq!(
            batch(Some("ssh -i ~/.ssh/work"), Some("ssh -p 2222"), None).as_deref(),
            Some("ssh -i ~/.ssh/work -o BatchMode=yes")
        );
        assert_eq!(
            batch(None, Some("ssh -p 2222"), Some("/usr/bin/ssh")).as_deref(),
            Some("ssh -p 2222 -o BatchMode=yes")
        );
        assert_eq!(
            batch(Some("  "), None, None).as_deref(),
            Some("ssh -o BatchMode=yes")
        );
        // A program named by GIT_SSH may take no `-o`, so it's left as it is.
        assert_eq!(batch(None, None, Some("/opt/putty/plink")), None);
    }

    #[cfg(unix)]
    #[test]
    fn remote_calls_run_ssh_in_batch_mode_and_give_up_on_a_silent_remote() {
        if env::var_os(GIT_SSH_COMMAND_ENV).is_some() {
            // Git would run the inherited command, not the repository's.
            eprintln!("skipped: {GIT_SSH_COMMAND_ENV} is set");
            return;
        }
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_git_repo(&repo);
        git_output(
            &repo,
            &[
                "remote",
                "add",
                "origin",
                "ssh://git@bruk.invalid/acme/demo.git",
            ],
        )
        .unwrap();
        // The user's own ssh command, named `ssh` so git takes it for OpenSSH.
        let bin = temp.path().join("bin");
        fs::create_dir_all(&bin).unwrap();
        let ssh = bin.join("ssh");
        let ssh_log = temp.path().join("ssh.log");
        let write_ssh = |body: &str| {
            fs::write(
                &ssh,
                format!(
                    "#!/bin/sh\necho \"$*\" >> '{}'\n{body}\n",
                    ssh_log.display()
                ),
            )
            .unwrap();
            fs::set_permissions(&ssh, fs::Permissions::from_mode(0o755)).unwrap();
        };
        git_output(
            &repo,
            &[
                "config",
                "core.sshCommand",
                &format!("'{}' -o ConnectTimeout=5", ssh.display()),
            ],
        )
        .unwrap();

        write_ssh("echo 'Host key verification failed.' >&2\nexit 255");
        assert!(remote_branch_tip(&repo, "origin", "agent/chat-x", None).is_err());
        let args = fs::read_to_string(&ssh_log).unwrap();
        assert!(
            args.starts_with("-o ConnectTimeout=5 -o BatchMode=yes "),
            "the user's command keeps its options and gains batch mode: {args}"
        );
        assert!(args.contains("bruk.invalid"), "{args}");

        // A remote that never answers is given up on, and ssh stopped with git.
        write_ssh("exec sleep 30");
        let err = git_remote_command(
            &repo,
            &["ls-remote", "origin"],
            None,
            Duration::from_millis(100),
        )
        .unwrap_err();
        assert_eq!(
            err,
            "couldn't run git ls-remote: `git` didn't finish within 100ms"
        );
    }

    #[test]
    fn keeps_the_remote_branch_when_the_local_one_cannot_be_deleted() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_git_repo(&repo);
        let bare = bare_origin_for(&repo, temp.path());
        let worktree = temp.path().join("wt");
        add_worktree(&repo, &worktree, "agent/chat-busy");
        commit_file(&worktree, "b.txt", "b\n", "Busy work");
        git_output(&worktree, &["push", "-u", "origin", "agent/chat-busy"]).unwrap();

        // Still checked out in its worktree, so `git branch -D` refuses.
        let cleanup = delete_merged_branch(&repo, "agent/chat-busy", "main", None);
        assert!(cleanup.local.is_err(), "{:?}", cleanup.local);
        assert_eq!(
            cleanup.remote,
            RemoteBranchCleanup::Skipped("the local branch couldn't be deleted".to_owned())
        );
        assert!(git_ref_exists(&repo, "refs/heads/agent/chat-busy"));
        assert!(git_ref_exists(&bare, "refs/heads/agent/chat-busy"));
        assert!(git_ref_exists(&repo, "refs/remotes/origin/agent/chat-busy"));
    }
}
