//! Cleanup after workflow runs: a finished run's isolated worktree and branch (Project Settings ›
//! "Clean up worktrees after successful runs", Settings › Advanced › "Keep failed git
//! worktrees"), and, at startup, the `runs/<run_id>` folders older than Settings › Advanced ›
//! "Log retention", with the history of a run among them that never ended (BRUK-165).
//!
//! The safety rules are chat pruning's. Only a run's own worktree is removed, never one with
//! uncommitted changes or submodules, and always through `git worktree remove`. A branch is
//! deleted only when its commits are merged into the base branch, pushed, or in another branch.
//! A run that is still going, such as one waiting at an approval gate, is left alone, and so is
//! a run that worked in the project's checkout. The copies a run's parallel blocks' writing lanes
//! worked in (BRUK-176) aren't a run's worktree: they're Bruk's scratch copies, and go with an old
//! run folder whatever they hold.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, SystemTime},
};

use factory_chat::{
    MergedBranchCleanup, chat_branch_merge_evidence, delete_merged_branch, fetch_base_branch,
    remote_branch_tip, verify_chat_worktree, worktree_has_submodules,
    worktree_has_uncommitted_changes,
};
use factory_modules::worktrees::{
    self, GIT_TIMEOUT, GIT_WORKTREE_REMOVE_TIMEOUT, git_common_dir, locked_git,
};
use factory_runner_api::{LANE_COPY_PREFIX, RUN_WORKTREE_DIR, Runner};
use factory_workflows::RunExecutionState;

/// Whether a run that ended with `status` gives up its worktree: one that succeeded when the
/// project cleans up worktrees after successful runs, and one that failed or was stopped unless
/// failed worktrees are kept.
pub(crate) fn run_worktree_goes(
    status: RunExecutionState,
    clean_up_after_success: bool,
    keep_failed: bool,
) -> bool {
    match status {
        RunExecutionState::Succeeded => clean_up_after_success,
        RunExecutionState::Failed | RunExecutionState::Stopped => !keep_failed,
        // A run held before a step (BRUK-105, BRUK-154), at one that timed out (BRUK-116), or for
        // a merge conflict (BRUK-176) keeps its worktree to go on in.
        RunExecutionState::Running
        | RunExecutionState::Paused
        | RunExecutionState::Pausing
        | RunExecutionState::Resuming
        | RunExecutionState::WaitingForSetup
        | RunExecutionState::NeedsApproval
        | RunExecutionState::Frozen
        | RunExecutionState::NeedsSignIn
        | RunExecutionState::TimedOut
        | RunExecutionState::SettingsChanged
        | RunExecutionState::Interrupted
        | RunExecutionState::MergeConflict => false,
    }
}

/// A run's isolated worktree and the project it was made from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RunCheckout {
    pub project_root: PathBuf,
    pub worktree: PathBuf,
    /// The run's branch, checked out in `worktree`.
    pub branch: String,
    /// The project's default branch, which the run's branch merges into.
    pub base_branch: String,
}

/// What [`clean_up_run_checkout`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RunCheckoutCleanup {
    /// The worktree is gone, and this is what became of its branch.
    Removed(RunBranchCleanup),
    /// The worktree was left alone, for the reason given.
    Kept(String),
    Failed(String),
}

/// What became of a run's branch once its worktree was removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RunBranchCleanup {
    /// Merged into the base branch, so deleted like a pruned chat's branch: locally, and on its
    /// remote when the copy there is at the same commit.
    Merged {
        evidence: String,
        cleanup: MergedBranchCleanup,
    },
    /// Its commits are also where `kept_in` says ("in main", "pushed to origin/…"), so only the
    /// local branch was deleted.
    Deleted {
        kept_in: String,
    },
    /// Kept, for the reason given: it has commits that are nowhere else.
    Kept(String),
    Failed(String),
}

impl RunCheckoutCleanup {
    /// A cleanup error can contain a Git command, hook output or a remote URL.
    /// Only publish the classification in system diagnostics.
    pub(crate) fn log_code(&self) -> &'static str {
        match self {
            Self::Removed(branch) => branch.log_code(),
            Self::Kept(_) => "worktree_kept",
            Self::Failed(_) => "worktree_failed",
        }
    }
}

impl RunBranchCleanup {
    fn log_code(&self) -> &'static str {
        match self {
            Self::Merged { .. } => "branch_merged",
            Self::Deleted { .. } => "branch_deleted",
            Self::Kept(_) => "branch_kept",
            Self::Failed(_) => "branch_failed",
        }
    }
}

/// Removes a finished run's worktree with `git worktree remove`, then deletes its branch when
/// that loses no commits. The worktree stays when it isn't the run's own checkout of its branch
/// any more, has uncommitted changes, or has submodules (whose unpushed commits would go with
/// it).
pub(crate) fn clean_up_run_checkout(
    checkout: &RunCheckout,
    ssh_auth_sock: Option<&str>,
) -> RunCheckoutCleanup {
    let RunCheckout {
        project_root,
        worktree,
        branch,
        base_branch,
    } = checkout;
    if branch.trim().is_empty() || branch == base_branch {
        return RunCheckoutCleanup::Kept(format!("{branch:?} isn't a branch of the run's own"));
    }
    if let Err(reason) = verify_chat_worktree(project_root, worktree, branch) {
        return RunCheckoutCleanup::Kept(reason);
    }
    if worktree_has_submodules(worktree) {
        return RunCheckoutCleanup::Kept(
            "it has submodules, and removing it would lose any of their commits that aren't pushed"
                .to_owned(),
        );
    }
    match worktree_has_uncommitted_changes(worktree) {
        Ok(false) => {}
        Ok(true) => return RunCheckoutCleanup::Kept("it has uncommitted changes".to_owned()),
        Err(err) => {
            return RunCheckoutCleanup::Failed(format!("couldn't read its changes: {err}"));
        }
    }
    // Without --force, git refuses a worktree that has changes by now. Removed and pruned holding
    // the repository's worktree lock (BRUK-190), let go of before the branch's cleanup, which can
    // talk to a remote.
    let worktree_arg = worktree.to_string_lossy();
    let removed = worktrees::with_worktree_lock_in(project_root, || {
        locked_git(
            project_root,
            &["worktree", "remove", &worktree_arg],
            GIT_WORKTREE_REMOVE_TIMEOUT,
        )?;
        let _ = locked_git(project_root, &["worktree", "prune"], GIT_TIMEOUT);
        Ok::<_, String>(())
    });
    if let Err(err) = removed {
        return RunCheckoutCleanup::Failed(err);
    }
    RunCheckoutCleanup::Removed(clean_up_run_branch(
        project_root,
        branch,
        base_branch,
        ssh_auth_sock,
    ))
}

/// Deletes a run's branch when its commits are merged into `base_branch`, in another local
/// branch, or pushed; any other branch is kept.
fn clean_up_run_branch(
    project_root: &Path,
    branch: &str,
    base_branch: &str,
    ssh_auth_sock: Option<&str>,
) -> RunBranchCleanup {
    match chat_branch_merge_evidence(project_root, branch, base_branch, None) {
        Ok(Some(evidence)) => {
            return RunBranchCleanup::Merged {
                evidence: evidence.describe(),
                cleanup: delete_merged_branch(project_root, branch, base_branch, ssh_auth_sock),
            };
        }
        Ok(None) => {}
        Err(err) => return RunBranchCleanup::Failed(err),
    }
    let Ok(tip) = git(
        project_root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}^{{commit}}"),
        ],
    ) else {
        return RunBranchCleanup::Failed(format!("branch {branch} doesn't exist"));
    };
    let kept_in = match other_branch_containing(project_root, branch, base_branch, &tip) {
        Some(other) => format!("in {other}"),
        None => match pushed_copy(project_root, branch, &tip, ssh_auth_sock) {
            Ok(Some(remote)) => format!("pushed to {remote}/{branch}"),
            Ok(None) => {
                return RunBranchCleanup::Kept(
                    "it has commits that aren't merged or pushed".to_owned(),
                );
            }
            Err(err) => {
                return RunBranchCleanup::Kept(format!(
                    "it has commits that aren't merged, and its remote couldn't be checked: {err}"
                ));
            }
        },
    };
    // `git branch -D` refuses a branch checked out anywhere, reading every worktree's `HEAD` to
    // tell, so it holds the repository's worktree lock (BRUK-190).
    let deleted = worktrees::with_worktree_lock_in(project_root, || {
        locked_git(project_root, &["branch", "-D", branch], GIT_TIMEOUT)
    });
    match deleted {
        Ok(_) => RunBranchCleanup::Deleted { kept_in },
        Err(err) => RunBranchCleanup::Failed(err),
    }
}

/// Another local branch whose history has `tip` (the base branch when it's one of them), so
/// `branch`'s commits outlive it.
fn other_branch_containing(
    project_root: &Path,
    branch: &str,
    base_branch: &str,
    tip: &str,
) -> Option<String> {
    let out = git(
        project_root,
        &[
            "for-each-ref",
            "--contains",
            tip,
            "--format=%(refname)",
            "refs/heads/",
        ],
    )
    .ok()?;
    let own = format!("refs/heads/{branch}");
    let others: Vec<&str> = out
        .lines()
        .map(str::trim)
        .filter(|name| !name.is_empty() && *name != own)
        .filter_map(|name| name.strip_prefix("refs/heads/"))
        .collect();
    others
        .iter()
        .find(|name| **name == base_branch)
        .or_else(|| others.first())
        .map(|name| (*name).to_owned())
}

/// The remote (the branch's upstream remote, or `origin`) whose copy of `branch` has `tip`.
/// `Ok(None)` when the branch was never pushed there, or the copy there doesn't have `tip`.
fn pushed_copy(
    project_root: &Path,
    branch: &str,
    tip: &str,
    ssh_auth_sock: Option<&str>,
) -> Result<Option<String>, String> {
    let upstream = git(
        project_root,
        &["config", "--get", &format!("branch.{branch}.remote")],
    )
    .ok()
    .filter(|remote| !remote.is_empty());
    let remote = upstream.clone().unwrap_or_else(|| "origin".to_owned());
    if remote == "." {
        return Ok(None);
    }
    let known_remote = git(project_root, &["remote"])
        .is_ok_and(|out| out.lines().any(|name| name.trim() == remote));
    // A branch never pushed has neither an upstream nor a remote-tracking copy: no need to ask.
    let tracked = upstream.is_some()
        || git(
            project_root,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/remotes/{remote}/{branch}"),
            ],
        )
        .is_ok();
    if !known_remote || !tracked {
        return Ok(None);
    }
    let Some(remote_tip) = remote_branch_tip(project_root, &remote, branch, ssh_auth_sock)? else {
        return Ok(None);
    };
    let has_tip = remote_tip == tip
        || git(
            project_root,
            &["merge-base", "--is-ancestor", tip, &remote_tip],
        )
        .is_ok();
    Ok(has_tip.then_some(remote))
}

/// What the startup sweep of `runs/` works from.
#[derive(Debug, Clone)]
pub(crate) struct RunFolderSweep {
    pub runs_dir: PathBuf,
    /// A run folder nothing touched for longer than this goes.
    pub retention: Duration,
    pub now: SystemTime,
    /// Each project's checkout and default branch.
    pub projects: Vec<(PathBuf, String)>,
    /// Each finished run's branch, by run id.
    pub run_branches: BTreeMap<String, String>,
    pub ssh_auth_sock: Option<String>,
}

/// What [`sweep_run_folders`] did, by run id.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct RunFolderSweepReport {
    pub removed: Vec<String>,
    /// Old folders that stay, with why.
    pub kept: Vec<(String, String)>,
}

/// Deletes the run folders in `runs/` that nothing touched for longer than the retention, except
/// those of runs `is_live` says are still going. A folder holding a worktree goes only once
/// [`clean_up_run_checkout`] has removed the worktree (its branch stays when its commits are
/// nowhere else); otherwise the folder stays with the worktree.
pub(crate) fn sweep_run_folders(
    sweep: &RunFolderSweep,
    runner: &dyn Runner,
    is_live: impl Fn(&str) -> bool,
) -> RunFolderSweepReport {
    let mut report = RunFolderSweepReport::default();
    if sweep.runs_dir.is_symlink() {
        return report;
    }
    let Ok(entries) = fs::read_dir(&sweep.runs_dir) else {
        return report;
    };
    let mut repositories = None;
    let mut fetched = BTreeSet::new();
    for entry in entries.flatten() {
        let run_dir = entry.path();
        // Only folders: not files, and not links, whose targets aren't Bruk's to delete.
        if !fs::symlink_metadata(&run_dir).is_ok_and(|meta| meta.is_dir()) {
            continue;
        }
        let Some(run_id) = run_dir
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_owned)
        else {
            continue;
        };
        if !untouched_for(&run_dir, sweep.retention, sweep.now) {
            continue;
        }
        if is_live(&run_id) {
            report
                .kept
                .push((run_id, "the run is still going".to_owned()));
            continue;
        }
        let worktree = run_dir.join(RUN_WORKTREE_DIR);
        let cleared = if worktree.is_symlink() {
            Err("its worktree folder is a link".to_owned())
        } else if fs::symlink_metadata(worktree.join(".git")).is_ok() {
            let repositories = repositories.get_or_insert_with(|| {
                sweep
                    .projects
                    .iter()
                    .filter_map(|(root, base)| {
                        git_common_dir(root).ok().map(|common| (common, root, base))
                    })
                    .collect::<Vec<_>>()
            });
            remove_run_worktree(sweep, &run_id, &worktree, repositories, &mut fetched)
        } else {
            // A run in the project's checkout, or one whose worktree is already gone.
            Ok(())
        };
        match cleared.and_then(|()| {
            runner.remove_lane_copies(&lane_copies_in(&run_dir));
            fs::remove_dir_all(&run_dir).map_err(|err| format!("couldn't delete it: {err}"))
        }) {
            Ok(()) => {
                log::info!(target: "bruk::workflow", "workflow.run_dir.removed run_id={run_id}");
                report.removed.push(run_id);
            }
            Err(reason) => report.kept.push((run_id, reason)),
        }
    }
    report
}

/// The copies of the run's files that the parallel blocks' writing lanes of the run whose folder
/// is `run_dir` worked in, still there (BRUK-176). They're Bruk's own scratch copies, so they go
/// with the folder whatever they hold, and as worktrees, so their repository forgets them.
fn lane_copies_in(run_dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(run_dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(LANE_COPY_PREFIX))
        })
        .filter(|path| fs::symlink_metadata(path.join(".git")).is_ok_and(|meta| meta.is_file()))
        .collect()
}

/// Removes an old run folder's worktree, or says why it stays.
fn remove_run_worktree(
    sweep: &RunFolderSweep,
    run_id: &str,
    worktree: &Path,
    repositories: &[(PathBuf, &PathBuf, &String)],
    fetched: &mut BTreeSet<PathBuf>,
) -> Result<(), String> {
    if fs::symlink_metadata(worktree).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err("its worktree folder is a link".to_owned());
    }
    let common =
        git_common_dir(worktree).map_err(|err| format!("git couldn't read its worktree: {err}"))?;
    let Some((_, project_root, base_branch)) = repositories
        .iter()
        .find(|(project_common, _, _)| *project_common == common)
    else {
        return Err("its worktree isn't one of a Bruk project's".to_owned());
    };
    // The branch the run made, or, for a run Bruk quit during, the one it has checked out.
    let branch = match sweep
        .run_branches
        .get(run_id)
        .filter(|branch| !branch.trim().is_empty())
    {
        Some(branch) => branch.clone(),
        None => git(worktree, &["symbolic-ref", "--quiet", "--short", "HEAD"])
            .map_err(|_| "its worktree's HEAD is detached".to_owned())?,
    };
    // Brings the base branch up to date once per project, so merges on the remote count.
    if fetched.insert((*project_root).clone())
        && fetch_base_branch(project_root, base_branch, sweep.ssh_auth_sock.as_deref()).is_err()
    {
        log::info!(
            target: "bruk::workflow",
            "workflow.run_dirs.fetch_failed run_id={run_id}"
        );
    }
    let checkout = RunCheckout {
        project_root: (*project_root).clone(),
        worktree: worktree.to_path_buf(),
        branch,
        base_branch: (*base_branch).clone(),
    };
    match clean_up_run_checkout(&checkout, sweep.ssh_auth_sock.as_deref()) {
        RunCheckoutCleanup::Removed(branch) => {
            log::info!(
                target: "bruk::workflow",
                "workflow.run_dir.worktree_removed run_id={run_id} cleanup={}",
                branch.log_code()
            );
            Ok(())
        }
        RunCheckoutCleanup::Kept(reason) => Err(format!("its worktree stays: {reason}")),
        RunCheckoutCleanup::Failed(err) => Err(format!("its worktree couldn't be removed: {err}")),
    }
}

/// Whether nothing touched the run folder for longer than `retention`: not the folder itself,
/// not its worktree folder, and not the worktree's git index (staged or committed work).
fn untouched_for(run_dir: &Path, retention: Duration, now: SystemTime) -> bool {
    let modified = |path: &Path| fs::metadata(path).and_then(|meta| meta.modified()).ok();
    let Some(mut last) = modified(run_dir) else {
        return false;
    };
    let worktree = run_dir.join(RUN_WORKTREE_DIR);
    if fs::symlink_metadata(worktree.join(".git")).is_ok() {
        let index = git(&worktree, &["rev-parse", "--git-path", "index"])
            .ok()
            .map(|index| worktree.join(index));
        for path in [Some(worktree.clone()), index].into_iter().flatten() {
            if let Some(touched) = modified(&path) {
                last = last.max(touched);
            }
        }
    }
    now.duration_since(last).is_ok_and(|age| age > retention)
}

/// Runs git in `dir` without a terminal, returning trimmed stdout, or the end of stderr. For
/// local calls: the ones that talk to a remote go through `factory_chat`, which bounds them.
fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut cmd = Command::new("git");
    cmd.args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .env("GIT_TERMINAL_PROMPT", "0");
    let out = cmd
        .output()
        .map_err(|err| format!("couldn't run git: {err}"))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let tail = lines[lines.len().saturating_sub(3)..].join(" ");
    Err(if tail.is_empty() {
        format!("git {} failed", args.join(" "))
    } else {
        tail.trim_start_matches("fatal: ").to_owned()
    })
}

/// A finished run has already passed through its worktree and branch
/// policy. Keep any checkout it left behind (including uncommitted work)
/// while discarding only Bruk's scratch files. Retry safely after a crash.
pub(super) fn remove_deleted_run_files(
    root: &Path,
    id: &str,
    runner: &dyn Runner,
) -> std::io::Result<()> {
    if Path::new(id).file_name().is_none_or(|name| name != id) || root.is_symlink() {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let folder = root.join(id);
    match fs::symlink_metadata(&folder) {
        Ok(meta) if meta.is_dir() => (),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        _ => return Err(std::io::ErrorKind::InvalidInput.into()),
    }
    runner.remove_lane_copies(&lane_copies_in(&folder));
    let mut kept = false;
    for entry in fs::read_dir(&folder)? {
        let entry = entry?;
        if entry.file_name() == RUN_WORKTREE_DIR {
            kept = true;
            continue;
        }
        if entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())?;
        } else {
            fs::remove_file(entry.path())?;
        }
    }
    if !kept {
        fs::remove_dir(folder)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn git_ok(dir: &Path, args: &[&str]) -> String {
        git(dir, args).unwrap_or_else(|err| panic!("git {args:?}: {err}"))
    }

    fn init_repo(repo: &Path) {
        fs::create_dir_all(repo).unwrap();
        git_ok(repo, &["init", "--quiet", "-b", "main"]);
        for (key, value) in [
            ("user.name", "Test User"),
            ("user.email", "test@example.com"),
            ("commit.gpgsign", "false"),
        ] {
            git_ok(repo, &["config", key, value]);
        }
        fs::write(repo.join("README.md"), "hello\n").unwrap();
        git_ok(repo, &["add", "README.md"]);
        git_ok(repo, &["commit", "--quiet", "-m", "initial commit"]);
    }

    /// A run's worktree in `runs/<run_id>/worktree`, on `agent/<run_id>`, as the runner makes it.
    fn run_checkout(runs_dir: &Path, repo: &Path, run_id: &str) -> RunCheckout {
        let worktree = runs_dir.join(run_id).join(RUN_WORKTREE_DIR);
        fs::create_dir_all(worktree.parent().unwrap()).unwrap();
        let branch = format!("agent/{run_id}");
        git_ok(
            repo,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                &branch,
                &worktree.to_string_lossy(),
                "HEAD",
            ],
        );
        RunCheckout {
            project_root: repo.to_path_buf(),
            worktree,
            branch,
            base_branch: "main".to_owned(),
        }
    }

    fn commit_work(checkout: &RunCheckout) {
        fs::write(checkout.worktree.join("work.txt"), &checkout.branch).unwrap();
        git_ok(&checkout.worktree, &["add", "."]);
        git_ok(&checkout.worktree, &["commit", "--quiet", "-m", "Run work"]);
    }

    fn branch_exists(repo: &Path, branch: &str) -> bool {
        git(
            repo,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{branch}"),
            ],
        )
        .is_ok()
    }

    /// Whether git still lists `path` among the repository's worktrees.
    fn registered(repo: &Path, path: &Path) -> bool {
        let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        git_ok(repo, &["worktree", "list", "--porcelain"])
            .lines()
            .filter_map(|line| line.strip_prefix("worktree "))
            .any(|listed| {
                fs::canonicalize(listed).unwrap_or_else(|_| PathBuf::from(listed)) == path
            })
    }

    /// Runs `f` on a thread of its own; what it returns comes on the receiver.
    fn in_background<T: Send + 'static>(
        f: impl FnOnce() -> T + Send + 'static,
    ) -> std::sync::mpsc::Receiver<T> {
        let (done, outcome) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(f());
        });
        outcome
    }

    #[test]
    fn removing_a_runs_worktree_and_deleting_its_branch_each_wait_for_the_repositorys_lock() {
        const LIMIT: Duration = Duration::from_secs(30);
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);
        let runs = temp.path().join("runs");
        let common = git_common_dir(&repo).unwrap();
        let waits = worktrees::watch_worktree_lock_waits();

        // The worktree's removal waits, and its branch, in main's history, goes once it's let go.
        let checkout = run_checkout(&runs, &repo, "run-locked");
        let held = worktrees::hold_worktree_lock(&common);
        let cleanup = {
            let checkout = checkout.clone();
            in_background(move || clean_up_run_checkout(&checkout, None))
        };
        assert!(waits.wait_for(&common, LIMIT), "removing never waited");
        assert!(cleanup.try_recv().is_err());
        assert!(checkout.worktree.exists());
        held.release();
        assert_eq!(
            cleanup.recv_timeout(LIMIT).unwrap(),
            RunCheckoutCleanup::Removed(RunBranchCleanup::Deleted {
                kept_in: "in main".to_owned()
            })
        );
        assert!(!registered(&repo, &checkout.worktree));

        // Deleting a branch waits on its own.
        git_ok(&repo, &["branch", "agent/run-done"]);
        let held = worktrees::hold_worktree_lock(&common);
        let deleted = {
            let repo = repo.clone();
            in_background(move || clean_up_run_branch(&repo, "agent/run-done", "main", None))
        };
        assert!(waits.wait_for(&common, LIMIT), "deleting never waited");
        assert!(deleted.try_recv().is_err());
        assert!(branch_exists(&repo, "agent/run-done"));
        held.release();
        assert_eq!(
            deleted.recv_timeout(LIMIT).unwrap(),
            RunBranchCleanup::Deleted {
                kept_in: "in main".to_owned()
            }
        );
        assert!(!branch_exists(&repo, "agent/run-done"));
    }

    #[test]
    fn a_runs_worktree_goes_only_when_clean_and_its_branch_only_when_no_commits_go_with_it() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);
        let runs = temp.path().join("runs");
        let origin = temp.path().join("origin.git");
        git_ok(
            temp.path(),
            &["init", "--quiet", "--bare", &origin.to_string_lossy()],
        );
        git_ok(
            &repo,
            &["remote", "add", "origin", &origin.to_string_lossy()],
        );
        git_ok(&repo, &["push", "--quiet", "origin", "main"]);

        // Nothing committed: the branch is still in main's history.
        let fresh = run_checkout(&runs, &repo, "run-fresh");
        assert_eq!(
            clean_up_run_checkout(&fresh, None),
            RunCheckoutCleanup::Removed(RunBranchCleanup::Deleted {
                kept_in: "in main".to_owned()
            })
        );
        assert!(!fresh.worktree.exists());
        assert!(!registered(&repo, &fresh.worktree));
        assert!(!branch_exists(&repo, &fresh.branch));

        // Committed but neither merged nor pushed: the worktree goes, the branch stays.
        let unpushed = run_checkout(&runs, &repo, "run-unpushed");
        commit_work(&unpushed);
        let outcome = clean_up_run_checkout(&unpushed, None);
        assert!(
            matches!(&outcome, RunCheckoutCleanup::Removed(RunBranchCleanup::Kept(reason))
                if reason.contains("aren't merged or pushed")),
            "{outcome:?}"
        );
        assert!(!unpushed.worktree.exists());
        assert!(!registered(&repo, &unpushed.worktree));
        assert!(branch_exists(&repo, &unpushed.branch));

        // Uncommitted changes, staged or not: everything stays.
        let dirty = run_checkout(&runs, &repo, "run-dirty");
        fs::write(dirty.worktree.join("draft.txt"), "draft\n").unwrap();
        assert_eq!(
            clean_up_run_checkout(&dirty, None),
            RunCheckoutCleanup::Kept("it has uncommitted changes".to_owned())
        );
        assert!(dirty.worktree.join("draft.txt").is_file());
        assert!(branch_exists(&repo, &dirty.branch));

        // Pushed but not merged (an open pull request): only the local branch goes.
        let pushed = run_checkout(&runs, &repo, "run-pushed");
        commit_work(&pushed);
        git_ok(
            &pushed.worktree,
            &["push", "--quiet", "-u", "origin", &pushed.branch],
        );
        assert_eq!(
            clean_up_run_checkout(&pushed, None),
            RunCheckoutCleanup::Removed(RunBranchCleanup::Deleted {
                kept_in: "pushed to origin/agent/run-pushed".to_owned()
            })
        );
        assert!(!branch_exists(&repo, &pushed.branch));
        assert!(
            git_ok(&origin, &["branch", "--list", &pushed.branch]).contains(&pushed.branch),
            "the remote branch stays"
        );

        // Committed after the push: those commits are nowhere else.
        let ahead = run_checkout(&runs, &repo, "run-ahead");
        commit_work(&ahead);
        git_ok(
            &ahead.worktree,
            &["push", "--quiet", "-u", "origin", &ahead.branch],
        );
        fs::write(ahead.worktree.join("more.txt"), "more\n").unwrap();
        git_ok(&ahead.worktree, &["add", "."]);
        git_ok(&ahead.worktree, &["commit", "--quiet", "-m", "More"]);
        let outcome = clean_up_run_checkout(&ahead, None);
        assert!(
            matches!(
                &outcome,
                RunCheckoutCleanup::Removed(RunBranchCleanup::Kept(_))
            ),
            "{outcome:?}"
        );
        assert!(branch_exists(&repo, &ahead.branch));

        // Merged into main: deleted like a pruned chat's branch.
        let merged = run_checkout(&runs, &repo, "run-merged");
        commit_work(&merged);
        git_ok(&repo, &["merge", "--quiet", "--ff-only", &merged.branch]);
        let outcome = clean_up_run_checkout(&merged, None);
        assert!(
            matches!(&outcome, RunCheckoutCleanup::Removed(RunBranchCleanup::Merged { cleanup, .. })
                if cleanup.local == Ok(true)),
            "{outcome:?}"
        );
        assert!(!branch_exists(&repo, &merged.branch));
    }

    /// Whether a run's branch was pushed is asked of its remote without stopping at an ssh
    /// prompt: ssh runs in batch mode, so it fails at once rather than ask for a passphrase or
    /// about a host key, and the branch, whose commits may be nowhere else, stays.
    #[cfg(unix)]
    #[test]
    fn a_runs_branch_is_checked_on_its_remote_with_ssh_in_batch_mode() {
        use std::os::unix::fs::PermissionsExt;

        if std::env::var_os("GIT_SSH_COMMAND").is_some() {
            // Git would run the inherited command, not the repository's.
            eprintln!("skipped: GIT_SSH_COMMAND is set");
            return;
        }
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);
        git_ok(
            &repo,
            &[
                "remote",
                "add",
                "origin",
                "ssh://git@example.invalid/acme/demo.git",
            ],
        );
        // The user's own ssh command, named `ssh` so git takes it for OpenSSH. It notes how it
        // was run and fails, as when the host key isn't trusted.
        let ssh = temp.path().join("bin").join("ssh");
        let ssh_log = temp.path().join("ssh.log");
        fs::create_dir_all(ssh.parent().unwrap()).unwrap();
        fs::write(
            &ssh,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\necho 'Host key verification failed.' >&2\nexit 255\n",
                ssh_log.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&ssh, fs::Permissions::from_mode(0o755)).unwrap();
        git_ok(
            &repo,
            &["config", "core.sshCommand", &format!("'{}'", ssh.display())],
        );
        // Committed, and pushed with `-u` as far as the repository knows.
        let runs = temp.path().join("runs");
        let pushed = run_checkout(&runs, &repo, "run-pushed");
        commit_work(&pushed);
        let branch_key = |key: &str| format!("branch.{}.{key}", pushed.branch);
        git_ok(&repo, &["config", &branch_key("remote"), "origin"]);
        git_ok(
            &repo,
            &[
                "config",
                &branch_key("merge"),
                &format!("refs/heads/{}", pushed.branch),
            ],
        );

        let outcome = clean_up_run_checkout(&pushed, None);
        assert!(
            matches!(&outcome, RunCheckoutCleanup::Removed(RunBranchCleanup::Kept(reason))
                if reason.contains("its remote couldn't be checked")),
            "{outcome:?}"
        );
        assert!(branch_exists(&repo, &pushed.branch));
        let args = fs::read_to_string(&ssh_log).unwrap();
        assert!(args.contains("-o BatchMode=yes "), "{args}");
        assert!(args.contains("example.invalid"), "{args}");
    }

    #[test]
    fn only_a_runs_own_checkout_of_its_branch_is_removed() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);
        let runs = temp.path().join("runs");

        // A run in the project's checkout.
        let in_checkout = RunCheckout {
            project_root: repo.clone(),
            worktree: repo.clone(),
            branch: "agent/run-1".to_owned(),
            base_branch: "main".to_owned(),
        };
        git_ok(&repo, &["branch", "agent/run-1"]);
        let outcome = clean_up_run_checkout(&in_checkout, None);
        assert!(
            matches!(&outcome, RunCheckoutCleanup::Kept(reason) if reason.contains("project checkout")),
            "{outcome:?}"
        );
        let on_base = RunCheckout {
            branch: "main".to_owned(),
            ..in_checkout
        };
        assert!(matches!(
            clean_up_run_checkout(&on_base, None),
            RunCheckoutCleanup::Kept(_)
        ));
        assert!(repo.join("README.md").is_file());
        assert!(branch_exists(&repo, "agent/run-1"));

        // Its worktree switched to another branch.
        let switched = run_checkout(&runs, &repo, "run-switched");
        git_ok(&switched.worktree, &["switch", "--quiet", "-c", "mine"]);
        let outcome = clean_up_run_checkout(&switched, None);
        assert!(
            matches!(&outcome, RunCheckoutCleanup::Kept(reason) if reason.contains("mine checked out")),
            "{outcome:?}"
        );
        assert!(registered(&repo, &switched.worktree));
        assert!(branch_exists(&repo, "mine"));
    }

    #[test]
    fn a_run_worktree_goes_by_its_status_and_the_settings() {
        use RunExecutionState::*;
        assert!(run_worktree_goes(Succeeded, true, true));
        assert!(!run_worktree_goes(Succeeded, false, false));
        for ended in [Failed, Stopped] {
            assert!(!run_worktree_goes(ended, true, true));
            assert!(run_worktree_goes(ended, false, false));
        }
        for going in [Running, Paused, NeedsApproval] {
            assert!(!run_worktree_goes(going, true, false));
        }
    }

    /// Cleaning up after successful runs says nothing about failed ones, and keeping failed
    /// worktrees nothing about successful ones.
    #[test]
    fn a_run_worktree_goes_by_the_setting_for_how_the_run_ended_alone() {
        use RunExecutionState::*;
        assert!(run_worktree_goes(Succeeded, true, false));
        assert!(!run_worktree_goes(Succeeded, false, true));
        for ended in [Failed, Stopped] {
            assert!(run_worktree_goes(ended, true, false));
            assert!(!run_worktree_goes(ended, false, true));
        }
    }

    #[test]
    fn old_run_folders_go_unless_their_worktree_or_their_run_has_to_stay() {
        let temp = TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);
        let other_repo = temp.path().join("other");
        init_repo(&other_repo);
        let runs = temp.path().join("runs");

        // A run in the project's checkout leaves only its step folders.
        fs::create_dir_all(runs.join("run-plain/step-000")).unwrap();
        fs::write(runs.join("run-plain/step-000/prompt.md"), "do it\n").unwrap();
        fs::create_dir_all(runs.join("run-live/step-000")).unwrap();
        let committed = run_checkout(&runs, &repo, "run-committed");
        commit_work(&committed);
        let dirty = run_checkout(&runs, &repo, "run-dirty");
        fs::write(dirty.worktree.join("draft.txt"), "draft\n").unwrap();
        // Bruk quit during this one, so the database has no record of its branch.
        let interrupted = run_checkout(&runs, &repo, "run-interrupted");
        let foreign = run_checkout(&runs, &other_repo, "run-foreign");
        // The copies writing lanes worked in (BRUK-176) go whatever they hold, in a run's own
        // worktree or the project's checkout.
        let lane_copies = [
            runs.join("run-committed/lane-checks-lint"),
            runs.join("run-plain/lane-checks-fmt"),
        ];
        for copy in &lane_copies {
            factory_modules::worktrees::register_detached_worktree(
                &repo,
                copy,
                &git_ok(&repo, &["rev-parse", "HEAD"]),
            )
            .unwrap();
            fs::write(copy.join("draft.txt"), "draft\n").unwrap();
        }
        fs::write(runs.join("notes.txt"), "not a run\n").unwrap();

        let sweep_at = |now: SystemTime| {
            let sweep = RunFolderSweep {
                runs_dir: runs.clone(),
                retention: Duration::from_secs(30 * 24 * 60 * 60),
                now,
                projects: vec![(repo.clone(), "main".to_owned())],
                run_branches: BTreeMap::from([
                    ("run-committed".to_owned(), committed.branch.clone()),
                    ("run-dirty".to_owned(), dirty.branch.clone()),
                ]),
                ssh_auth_sock: None,
            };
            sweep_run_folders(&sweep, &factory_runner::LocalRunner, |run_id| {
                run_id == "run-live"
            })
        };

        // The sweeps' times count from when the folders were made, as the file system has it,
        // rather than from the clock now: `runs/` changed last when `notes.txt` went in.
        let made = fs::metadata(&runs).unwrap().modified().unwrap();

        // Nothing is old enough yet.
        assert_eq!(sweep_at(made), RunFolderSweepReport::default());
        assert!(runs.join("run-plain").is_dir());

        let mut report = sweep_at(made + Duration::from_secs(31 * 24 * 60 * 60));
        report.removed.sort();
        report.kept.sort();
        assert_eq!(
            report.removed,
            ["run-committed", "run-interrupted", "run-plain"]
        );
        let kept: Vec<&str> = report.kept.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(kept, ["run-dirty", "run-foreign", "run-live"], "{report:?}");
        assert!(
            report.kept[0].1.contains("uncommitted changes"),
            "{report:?}"
        );
        assert!(
            report.kept[1].1.contains("isn't one of a Bruk project's"),
            "{report:?}"
        );
        assert!(report.kept[2].1.contains("still going"), "{report:?}");

        for gone in ["run-plain", "run-committed", "run-interrupted"] {
            assert!(!runs.join(gone).exists(), "{gone}");
        }
        assert!(!registered(&repo, &committed.worktree));
        assert!(!registered(&repo, &interrupted.worktree));
        for copy in &lane_copies {
            assert!(!registered(&repo, copy), "{}", copy.display());
        }
        assert!(
            branch_exists(&repo, &committed.branch),
            "its commits are only there"
        );
        assert!(!branch_exists(&repo, &interrupted.branch));
        assert!(dirty.worktree.join("draft.txt").is_file());
        assert!(registered(&repo, &dirty.worktree));
        assert!(registered(&other_repo, &foreign.worktree));
        assert!(runs.join("run-live").is_dir());
        assert!(runs.join("notes.txt").is_file());
    }
}
