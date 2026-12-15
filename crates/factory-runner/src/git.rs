//! Git for a run: the commands its setup and steps run without a terminal, and the run's diff,
//! taken against the PR merge base or the initial working directory, without ever writing the
//! repository's own index.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use factory_types::{ChildCommand, ChildError, ChildOutput, DiffFileChange, parse_unified_diff};

/// `git` with `args` in `dir`, in a session of its own so it can't prompt on a terminal.
pub(crate) fn git_command(dir: &Path, args: &[&str]) -> ChildCommand {
    ChildCommand::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .new_session()
}

/// Runs `git` in `dir` without a terminal, returning trimmed stdout, or the end of stderr.
pub(crate) fn run_git(dir: &Path, args: &[&str]) -> Result<String, String> {
    git_output(git_command(dir, args).run(), args)
}

/// What a `git` call with `args` ended with: its trimmed stdout, or the end of its stderr.
pub(crate) fn git_output(
    result: Result<ChildOutput, ChildError>,
    args: &[&str],
) -> Result<String, String> {
    let out = result.map_err(|err| format!("couldn't run git {}: {err}", args[0]))?;
    if out.success() {
        return Ok(out.stdout_text().trim().to_owned());
    }
    let stderr = out.stderr_text();
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let tail = lines[lines.len().saturating_sub(3)..].join(" ");
    Err(if tail.is_empty() {
        format!("git {} failed", args.join(" "))
    } else {
        format!("git {}: {tail}", args[0])
    })
}

pub(crate) struct PullRequestCheckout {
    pub head: String,
    pub merge_base: String,
}

/// Fetch both tips in one request. Neither the provider's listed commit nor
/// the local tracking branch is necessarily current when the run starts.
pub(crate) fn fetch_pull_request(
    dir: &Path,
    pr: &factory_module_api::issues::PullRequest,
    ssh_auth_sock: Option<&str>,
    cancel: &factory_module_api::CancelToken,
) -> Result<PullRequestCheckout, String> {
    let fetch_ref = &pr.fetch_ref;
    if !fetch_ref.starts_with("refs/") || run_git(dir, &["check-ref-format", fetch_ref]).is_err() {
        return Err("Invalid pull request fetch ref. Expected a full Git ref.".into());
    }
    let base_ref = format!("refs/heads/{}", pr.base);
    if run_git(dir, &["check-ref-format", &base_ref]).is_err() {
        return Err("Invalid pull request base branch.".into());
    }
    // Without a configured remote Git would also accept a local folder called origin.
    if run_git(dir, &["remote", "get-url", "origin"]).is_err() {
        return Err("Couldn't find the project's origin remote for this pull request.".into());
    }
    // FETCH_HEAD is shared with concurrent fetches. Give each fetch its own
    // destination and skip the remote's usual tracking refs and tags.
    static NEXT_FETCH: AtomicU64 = AtomicU64::new(0);
    let id = NEXT_FETCH.fetch_add(1, Ordering::Relaxed);
    let destination = format!("refs/bruk/fetch/{}-{id}", std::process::id());
    let head = format!("{destination}/head");
    let base = format!("{destination}/base");
    let args = [
        "fetch",
        "--quiet",
        "--no-tags",
        "--no-recurse-submodules",
        "--no-write-fetch-head",
        "--refmap=",
        "origin",
        &format!("+{fetch_ref}:{head}"),
        &format!("+{base_ref}:{base}"),
    ];
    let mut fetch = git_command(dir, &args).timeout(Duration::from_secs(5 * 60));
    if let Some(sock) = ssh_auth_sock.filter(|s| !s.is_empty()) {
        fetch = fetch.env("SSH_AUTH_SOCK", sock);
    }
    // Remote diagnostics can contain credentials from the URL.
    let result = git_output(fetch.run_with_cancel(cancel), &args)
        .map_err(|_| {
            format!("Couldn't fetch pull request ref {fetch_ref} and base {base_ref} from origin.")
        })
        .and_then(|_| {
            let head = run_git(
                dir,
                &["rev-parse", "--verify", &format!("{head}^{{commit}}")],
            )
            .map_err(|_| format!("Pull request ref {fetch_ref} didn't resolve to a commit."))?;
            let merge_base = run_git(dir, &["merge-base", &head, &base]).map_err(|_| {
                format!("Couldn't find a common ancestor of {fetch_ref} and {base_ref}.")
            })?;
            Ok(PullRequestCheckout { head, merge_base })
        });
    for reference in [&head, &base] {
        if run_git(dir, &["update-ref", "--no-deref", "-d", reference]).is_err() {
            log::warn!("workflow.git.fetch_ref_cleanup_failed fetch_id={id}");
        }
    }
    result
}

/// What a run's diff is taken against, captured before its first step.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RunDiffBase {
    /// The PR merge base or initial HEAD. Absent outside Git or before the first commit.
    pub(crate) commit: Option<String>,
    /// A git tree of the working directory as it was when the run started, untracked files
    /// included, for a run that started with changes there (a run in the project's checkout,
    /// with the user's uncommitted work), so that its diff leaves them out.
    pub(crate) snapshot: Option<String>,
    /// Where the run builds the scratch git index its diffs are taken with.
    pub(crate) scratch_index: PathBuf,
}

impl RunDiffBase {
    /// Where `working_dir` stands now: its `HEAD`, and a snapshot of its changes when it has
    /// any (or has no commit yet).
    pub(crate) fn capture(working_dir: &Path, scratch_index: PathBuf, run_id: &str) -> Self {
        let commit = run_diff_git(working_dir, &["rev-parse", "--verify", "--quiet", "HEAD"])
            .ok()
            .filter(|sha| !sha.is_empty());
        let snapshot = match run_diff_git(
            working_dir,
            &["status", "--porcelain", "--untracked-files=normal"],
        ) {
            // Not a git repository: there is nothing to diff.
            Err(_) => None,
            Ok(changes) if changes.is_empty() && commit.is_some() => None,
            Ok(_) => snapshot_working_tree(working_dir, &scratch_index)
                .inspect_err(|_| {
                    log::warn!(target: "bruk::workflow", "workflow.diff.snapshot_failed run_id={} code=baseline_unavailable", run_id.escape_debug())
                })
                .ok(),
        };
        Self {
            commit,
            snapshot,
            scratch_index,
        }
    }

    /// The PR and run changes in `working_dir`, or nothing outside Git.
    pub(crate) fn collect(&self, working_dir: &Path, run_id: &str) -> Vec<DiffFileChange> {
        match self.snapshot.as_deref().or(self.commit.as_deref()) {
            Some(base) => run_diffs(working_dir, base, &self.scratch_index, run_id),
            None => Vec::new(),
        }
    }
}

/// Everything changed in `working_dir` since `base`, the baseline commit or tree, as
/// [`DiffFileChange`] cards for the Diff tab: commits made since, staged and unstaged changes,
/// deleted files, and new files git doesn't ignore.
///
/// New files are shown by marking them to be added (`git add --intent-to-add`) in a scratch
/// copy of the repository's index at `scratch_index`, so nothing is written to the repository's
/// own index or object store. Without that copy, the diff leaves new files out.
pub fn collect_git_diffs(
    working_dir: &Path,
    base: &str,
    scratch_index: &Path,
) -> Vec<DiffFileChange> {
    run_diffs(working_dir, base, scratch_index, "-")
}

pub(crate) fn run_diffs(
    working_dir: &Path,
    base: &str,
    scratch_index: &Path,
    run_id: &str,
) -> Vec<DiffFileChange> {
    let index = match mark_untracked_files(working_dir, scratch_index) {
        Ok(()) => Some(scratch_index),
        Err(_) => {
            log::warn!(target: "bruk::workflow", "workflow.diff.untracked_failed run_id={} code=scratch_index_unavailable", run_id.escape_debug());
            None
        }
    };
    let args = [
        "-c",
        "diff.noprefix=false",
        "-c",
        "diff.mnemonicPrefix=false",
        "diff",
        "--no-ext-diff",
        "--no-color",
        "--unified=3",
        base,
        "--",
    ];
    let output = diff_git_command(working_dir, &args, index).run();
    let _ = fs::remove_file(scratch_index);
    match output {
        Ok(out) if out.success() => parse_unified_diff(&out.stdout_text()),
        failed => {
            // Git stderr can include contents or command arguments from an external tool.
            let (exit, cause) = match failed {
                Ok(out) => (out.status.code(), "git_diff"),
                Err(ChildError::NotFound { .. }) => (None, "git_not_found"),
                Err(ChildError::TimedOut { .. }) => (None, "timeout"),
                Err(ChildError::Wait { .. }) => (None, "wait"),
                Err(_) => (None, "execution"),
            };
            log::warn!(target: "bruk::workflow",
                "workflow.diff.failed run_id={} dir={} exit={exit:?} err={cause}",
                run_id.escape_debug(), working_dir.display());
            Vec::new()
        }
    }
}

/// Builds the scratch index at `scratch_index`: the repository's own, with every file git
/// neither tracks nor ignores marked to be added, so `git diff` shows it as a new file without
/// it being written to the object store.
pub(crate) fn mark_untracked_files(working_dir: &Path, scratch_index: &Path) -> Result<(), String> {
    seed_scratch_index(working_dir, scratch_index)?;
    let list_args = [
        "ls-files",
        "--others",
        "--exclude-standard",
        "-z",
        "--full-name",
        ":/",
    ];
    let listed = diff_git_command(working_dir, &list_args, None)
        .run()
        .map_err(|err| format!("couldn't run git ls-files: {err}"))?;
    if !listed.success() {
        return git_output(Ok(listed), &list_args).map(drop);
    }
    // Each path from the top of the repository, taken literally rather than as a pattern.
    let mut pathspecs = Vec::new();
    for path in listed.stdout.split(|&b| b == 0).filter(|p| !p.is_empty()) {
        pathspecs.extend_from_slice(b":(top,literal)");
        pathspecs.extend_from_slice(path);
        pathspecs.push(0);
    }
    if pathspecs.is_empty() {
        return Ok(());
    }
    let add_args = [
        "-c",
        "advice.addEmbeddedRepo=false",
        "add",
        "--intent-to-add",
        "--pathspec-from-file=-",
        "--pathspec-file-nul",
    ];
    let added = diff_git_command(working_dir, &add_args, Some(scratch_index))
        .stdin_bytes(pathspecs)
        .run();
    git_output(added, &add_args[2..]).map(drop)
}

/// A git tree of `working_dir` as it is now: what `git stash create` would record, with the
/// files git neither tracks nor ignores added. It is built in the scratch index at
/// `scratch_index`, so the changed files are written to the object store, as a stash writes
/// them, but the repository's own index is left alone.
fn snapshot_working_tree(working_dir: &Path, scratch_index: &Path) -> Result<String, String> {
    let tree = seed_scratch_index(working_dir, scratch_index).and_then(|()| {
        let add_args = ["-c", "advice.addEmbeddedRepo=false", "add", "--all"];
        git_output(
            diff_git_command(working_dir, &add_args, Some(scratch_index)).run(),
            &add_args[2..],
        )?;
        git_output(
            diff_git_command(working_dir, &["write-tree"], Some(scratch_index)).run(),
            &["write-tree"],
        )
    });
    let _ = fs::remove_file(scratch_index);
    tree
}

/// Copies the repository's index to `scratch_index`, so that git given the copy doesn't read
/// unchanged files again. A repository with no index yet leaves the copy empty.
pub(crate) fn seed_scratch_index(working_dir: &Path, scratch_index: &Path) -> Result<(), String> {
    let _ = fs::remove_file(scratch_index);
    let index = working_dir.join(run_diff_git(
        working_dir,
        &["rev-parse", "--git-path", "index"],
    )?);
    if index.is_file() {
        copy_index(&index, scratch_index)
            .map_err(|err| format!("couldn't copy the git index: {err}"))?;
    }
    Ok(())
}

/// Git rechecks the contents of files as new as the index. Giving the copy a
/// later timestamp can hide an edit made in the same clock tick with no size
/// change. Read both the timestamp and bytes from the same open index in case
/// another Git command replaces it while we copy.
pub(crate) fn copy_index(index: &Path, destination: &Path) -> std::io::Result<()> {
    let mut source = fs::File::open(index)?;
    let metadata = source.metadata()?;
    let mut options = fs::File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        options.mode(metadata.permissions().mode());
    }
    let mut copy = options.open(destination)?;
    std::io::copy(&mut source, &mut copy)?;
    copy.set_modified(metadata.modified()?)
}

/// `git` with `args` in `dir`, for taking a run's diff: without a terminal, without the locks
/// git can do without (so an agent's own git commands never find the index locked), and given
/// the scratch index at `index` in place of the repository's own when there is one.
pub(crate) fn diff_git_command(dir: &Path, args: &[&str], index: Option<&Path>) -> ChildCommand {
    let command = git_command(dir, args).env("GIT_OPTIONAL_LOCKS", "0");
    match index {
        Some(index) => command.env(
            "GIT_INDEX_FILE",
            std::path::absolute(index).unwrap_or_else(|_| index.to_path_buf()),
        ),
        None => command,
    }
}

/// Runs [`diff_git_command`] with the repository's own index, returning trimmed stdout, or the
/// end of stderr.
fn run_diff_git(dir: &Path, args: &[&str]) -> Result<String, String> {
    git_output(diff_git_command(dir, args, None).run(), args)
}
