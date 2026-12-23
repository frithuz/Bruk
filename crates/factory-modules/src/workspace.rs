//! What the host does to a session's workspace: hides the files an agent writes there from git,
//! saying why, and deletes them from the user's own checkout once no session uses them
//! (BRUK-139), checks a read-only step's worktree afterwards for agents that don't enforce
//! read-only themselves, putting back what they changed (the files `git status` shows, the files
//! the step's tool calls named, and commits made on top of where it started: BRUK-131), and makes
//! the throwaway copies that read-only sessions on those agents work in instead when they share
//! their folder with people or other sessions: subagents' (BRUK-122), and chats' and steps' without
//! a worktree of their own (BRUK-150). No copy outlives Bruk: what a Bruk that has ended left is
//! swept at launch.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, Weak, mpsc},
    thread,
    time::{Duration, Instant, SystemTime},
};

use factory_module_api::agent::{
    AgentError, AgentEvent, FileDiff, FileLocation, GitExcludePath, PermissionRequest,
    PromptRequest,
};
use factory_types::ChildCommand;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::worktrees::{
    GIT_TIMEOUT, add_detached_worktree_then, entry_common_dir, with_worktree_lock,
};

mod skills;
pub(crate) use skills::append_repository_skills;
pub use skills::repository_skills;

/// Files up to this size are kept in memory when a read-only step starts, so the host can put
/// back what the agent changed even in files that already had uncommitted changes.
const KEPT_CONTENT_LIMIT: usize = 1024 * 1024;

/// How much content, all told, the host keeps of the files a read-only session's tool calls name
/// (BRUK-131). Past it, it keeps only their hashes, to tell whether they changed.
const NAMED_CONTENT_BUDGET: usize = 32 * 1024 * 1024;

/// The header Bruk wrote above the files it hid from git before it said why each one was there.
/// The entries under it get their comment, and the header goes (BRUK-139).
const OLD_EXCLUDE_HEADER: &str = "# Files Bruk's agent modules write into worktrees";

/// How the comment above each file Bruk hides from git starts ([`exclude_comment`]).
const EXCLUDE_COMMENT: &str = "# Added by Bruk: ";

/// In a host's folder of copies: locked while the host runs, so that a sweep leaves the folder
/// alone.
pub(crate) const LOCK_FILE: &str = ".lock";

/// Beside each copy in a host's folder, named after the copy with this extension: the git
/// folders that record the worktrees in it, one a line.
const RECORD_EXTENSION: &str = "worktrees";

/// How old a host's folder of copies has to be before a sweep takes it for left over, so that
/// one being made right now, before its lock is held, is left alone.
pub(crate) const SWEEP_MIN_AGE: Duration = Duration::from_secs(10);

fn git(dir: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = ChildCommand::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .timeout(GIT_TIMEOUT)
        .new_session()
        .run()
        .map_err(|err| err.to_string())?;
    if output.success() {
        Ok(output.stdout)
    } else {
        Err(format!(
            "`git {}` failed: {}",
            args.join(" "),
            output.stderr_text().trim()
        ))
    }
}

fn git_line(dir: &Path, args: &[&str]) -> Result<String, String> {
    Ok(String::from_utf8_lossy(&git(dir, args)?).trim().to_owned())
}

/// A path relative to the working directory that stays inside it.
fn checked_relative(path: &str) -> Result<&str, String> {
    let trimmed = path.trim().trim_start_matches("./");
    let as_path = Path::new(trimmed);
    if trimmed.is_empty()
        || as_path.is_absolute()
        || as_path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(format!(
            "`{path}` isn't a path inside the working directory"
        ));
    }
    Ok(trimmed.trim_end_matches('/'))
}

/// Gets `working_dir` ready for the files `agent` writes there (BRUK-139). In a git working
/// directory, fails when the repository tracks a file at one of them, which the agent would
/// overwrite, saying why, and otherwise hides them from git ([`add_git_excludes`]). A folder
/// without git needs nothing: the files are only deleted afterwards ([`AgentFiles`]).
pub(crate) fn prepare_agent_files(
    working_dir: &Path,
    agent: &str,
    files: &[GitExcludePath],
) -> Result<(), String> {
    if files.is_empty() {
        return Ok(());
    }
    let paths = files
        .iter()
        .map(|file| checked_relative(&file.path))
        .collect::<Result<Vec<_>, _>>()?;
    if !is_work_tree(working_dir) {
        return Ok(());
    }
    let tracked = tracked_files(working_dir, &paths)?;
    if let Some((file, path)) = files
        .iter()
        .zip(&paths)
        .find(|(_, path)| tracked.contains(**path))
    {
        return Err(format!(
            "{agent} can't work in this folder: the repository tracks `{path}`, and {agent} would overwrite it. {} Move or rename that file to use {agent} here.",
            reason_of(agent, file)
        ));
    }
    add_git_excludes(working_dir, agent, files)
}

/// Whether `dir` is in a git working tree.
fn is_work_tree(dir: &Path) -> bool {
    git_line(dir, &["rev-parse", "--is-inside-work-tree"]).is_ok_and(|answer| answer == "true")
}

/// Those of `paths` (relative to `dir`) the repository tracks, staged ones included.
fn tracked_files(dir: &Path, paths: &[&str]) -> Result<BTreeSet<String>, String> {
    let specs: Vec<String> = paths
        .iter()
        .map(|path| format!(":(literal){path}"))
        .collect();
    let mut args = vec!["ls-files", "-z", "--"];
    args.extend(specs.iter().map(String::as_str));
    Ok(git(dir, &args)?
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
        .map(|path| String::from_utf8_lossy(path).into_owned())
        .collect())
}

/// Why `agent` writes `file`, on one line, as its module says, or else only that it does.
fn reason_of(agent: &str, file: &GitExcludePath) -> String {
    let reason = file.reason.split_whitespace().collect::<Vec<_>>().join(" ");
    if reason.is_empty() {
        format!("{agent} writes this file into the folder it works in.")
    } else {
        reason
    }
}

/// The comment above `file`'s entry in git's exclude file: that Bruk added it, which agent writes
/// the file and why, and that Bruk deletes it.
fn exclude_comment(agent: &str, file: &GitExcludePath) -> [String; 2] {
    [
        format!("{EXCLUDE_COMMENT}{}", reason_of(agent, file)),
        format!(
            "# It isn't part of this repository, and Bruk deletes it when {agent} is done with this folder."
        ),
    ]
}

/// Adds `files` (relative to `working_dir`) to the repository's `info/exclude`, which its
/// worktrees share, so what `agent` writes there stays out of diffs and commits. Each entry goes
/// under its comment ([`exclude_comment`]), once: an entry already there keeps the comment it has,
/// or gets the new one in place of an older one of Bruk's, and one without a comment is the user's
/// own and is left as it is. The entries Bruk wrote under [`OLD_EXCLUDE_HEADER`] that are
/// `agent`'s files, at whatever folder, get their comment, and the header goes.
pub(crate) fn add_git_excludes(
    working_dir: &Path,
    agent: &str,
    files: &[GitExcludePath],
) -> Result<(), String> {
    if files.is_empty() {
        return Ok(());
    }
    let files = files
        .iter()
        .map(|file| Ok((checked_relative(&file.path)?, exclude_comment(agent, file))))
        .collect::<Result<Vec<_>, String>>()?;
    let exclude = PathBuf::from(git_line(
        working_dir,
        &["rev-parse", "--git-path", "info/exclude"],
    )?);
    let exclude = if exclude.is_absolute() {
        exclude
    } else {
        working_dir.join(exclude)
    };
    let prefix = git_line(working_dir, &["rev-parse", "--show-prefix"])?;

    let existing = match fs::read_to_string(&exclude) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(format!("couldn't read {}: {err}", exclude.display())),
    };
    let mut lines: Vec<String> = existing.lines().map(str::to_owned).collect();
    if let Some(header) = lines
        .iter()
        .position(|line| line.trim() == OLD_EXCLUDE_HEADER)
    {
        lines.remove(header);
        let mut at = header;
        while at < lines.len() {
            let entry = lines[at].trim();
            let comment = files
                .iter()
                .find(|(path, _)| entry.starts_with('/') && entry.ends_with(&format!("/{path}")))
                .map(|(_, comment)| comment.clone());
            if let Some(comment) = comment {
                at = comment_entry(&mut lines, at, &comment);
            }
            at += 1;
        }
    }
    for (path, comment) in &files {
        let entry = format!("/{prefix}{path}");
        match lines.iter().position(|line| line.trim() == entry) {
            Some(at) => {
                if bruk_comment_above(&lines, at) {
                    comment_entry(&mut lines, at, comment);
                }
            }
            None => {
                if lines.last().is_some_and(|line| !line.trim().is_empty()) {
                    lines.push(String::new());
                }
                lines.extend(comment.iter().cloned());
                lines.push(entry);
            }
        }
    }
    let mut text = lines.join("\n");
    if !text.is_empty() {
        text.push('\n');
    }
    if text == existing {
        return Ok(());
    }
    if let Some(parent) = exclude.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("couldn't create {}: {err}", parent.display()))?;
    }
    fs::write(&exclude, text).map_err(|err| format!("couldn't write {}: {err}", exclude.display()))
}

/// Puts `comment` right above the entry at `at`, in place of an older comment of Bruk's there,
/// and returns where the entry is now.
fn comment_entry(lines: &mut Vec<String>, at: usize, comment: &[String; 2]) -> usize {
    let above = at.saturating_sub(comment.len());
    if lines[above..at] == comment[..] {
        return at;
    }
    if bruk_comment_above(lines, at) {
        lines.splice(above..at, comment.iter().cloned());
        return at;
    }
    lines.splice(at..at, comment.iter().cloned());
    at + comment.len()
}

/// Whether a comment of Bruk's ([`exclude_comment`]) is right above the line at `at`.
fn bruk_comment_above(lines: &[String], at: usize) -> bool {
    at >= 2 && lines[at - 2].starts_with(EXCLUDE_COMMENT) && lines[at - 1].starts_with('#')
}

/// The files agents write where they work that the host deletes once no open session writes them
/// there (BRUK-139): in the user's own checkout, and in folders without git. Chats, steps and
/// subagents can share a folder, so each file counts the open sessions that write it, and goes
/// when the last of them closes.
#[derive(Debug, Default)]
pub(crate) struct AgentFiles(Mutex<BTreeMap<PathBuf, usize>>);

impl AgentFiles {
    /// Counts a session that writes `files` (relative to `working_dir`) there, until the lease
    /// is dropped.
    pub(crate) fn hold(
        self: &Arc<Self>,
        working_dir: &Path,
        files: &[GitExcludePath],
    ) -> AgentFilesLease {
        // As the system names it, so two sessions reaching it through different links count as
        // one folder.
        let dir = fs::canonicalize(working_dir).unwrap_or_else(|_| working_dir.to_path_buf());
        let files: Vec<PathBuf> = files
            .iter()
            .filter_map(|file| checked_relative(&file.path).ok())
            .map(PathBuf::from)
            .collect();
        let mut open = crate::lock(&self.0);
        for file in &files {
            *open.entry(dir.join(file)).or_default() += 1;
        }
        AgentFilesLease {
            registry: Arc::clone(self),
            dir,
            files,
        }
    }
}

/// A session counted in [`AgentFiles`]. Dropping it deletes the files no other open session
/// writes there.
#[derive(Debug)]
pub(crate) struct AgentFilesLease {
    registry: Arc<AgentFiles>,
    dir: PathBuf,
    /// Relative to `dir`.
    files: Vec<PathBuf>,
}

impl Drop for AgentFilesLease {
    fn drop(&mut self) {
        // Held while deleting, so a session opening there meanwhile counts before or after.
        let mut open = crate::lock(&self.registry.0);
        for file in &self.files {
            let path = self.dir.join(file);
            let Some(count) = open.get_mut(&path) else {
                continue;
            };
            *count = count.saturating_sub(1);
            if *count == 0 {
                open.remove(&path);
                delete_agent_file(&self.dir, file);
            }
        }
    }
}

/// Deletes `file` (relative to `dir`), and the folders above it that that leaves empty, up to
/// `dir`.
fn delete_agent_file(dir: &Path, file: &Path) {
    let path = dir.join(file);
    match fs::remove_file(&path) {
        Ok(()) => log::info!(
            target: "bruk::modules",
            "workspace.agent_file_deleted path={}",
            path.display()
        ),
        Err(err) if err.kind() == io::ErrorKind::NotFound => return,
        Err(err) => {
            log::warn!(
                target: "bruk::modules",
                "workspace.agent_file_delete_failed path={} error={err}",
                path.display()
            );
            return;
        }
    }
    let mut folder = file.parent();
    while let Some(relative) = folder.filter(|relative| !relative.as_os_str().is_empty()) {
        if fs::remove_dir(dir.join(relative)).is_err() {
            break;
        }
        folder = relative.parent();
    }
}

/// What a file looked like when a read-only step started.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Kept {
    Content(Vec<u8>),
    /// Too large to keep: only its hash, to tell whether it changed.
    Hash([u8; 32]),
    /// A file a tool call named that is too large to keep or read through: its size and when it
    /// last changed, to tell whether it changed.
    Large {
        len: u64,
        modified: Option<SystemTime>,
    },
    /// Deleted in the working tree.
    Missing,
}

impl Kept {
    fn of(path: &Path) -> Result<Self, String> {
        Self::of_within(path, KEPT_CONTENT_LIMIT)
    }

    /// [`Kept::of`], keeping the file's content only when it's no larger than `limit`.
    fn of_within(path: &Path, limit: usize) -> Result<Self, String> {
        match fs::read(path) {
            Ok(bytes) => Ok(Self::of_bytes(bytes, limit)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::Missing),
            // A folder (a submodule, say) or something unreadable: compare it by nothing.
            Err(_) if path.is_dir() => Ok(Self::Hash([0; 32])),
            Err(err) => Err(format!("couldn't read {}: {err}", path.display())),
        }
    }

    /// `bytes` as content, when they're no larger than `limit` (or [`KEPT_CONTENT_LIMIT`]),
    /// else as their hash.
    fn of_bytes(bytes: Vec<u8>, limit: usize) -> Self {
        if bytes.len() <= limit.min(KEPT_CONTENT_LIMIT) {
            Self::Content(bytes)
        } else {
            Self::Hash(Sha256::digest(&bytes).into())
        }
    }

    /// A file a tool call named, as [`Kept::of_within`] keeps it, but only by its size and when
    /// it last changed ([`Kept::Large`]) when it's too large to keep, rather than reading it
    /// through.
    fn of_named(path: &Path, limit: usize) -> Result<Self, String> {
        match fs::metadata(path) {
            Ok(meta) if meta.is_file() && meta.len() > KEPT_CONTENT_LIMIT as u64 => {
                Ok(Self::Large {
                    len: meta.len(),
                    modified: meta.modified().ok(),
                })
            }
            _ => Self::of_within(path, limit),
        }
    }

    /// How much content it keeps.
    fn size(&self) -> usize {
        match self {
            Self::Content(bytes) => bytes.len(),
            Self::Hash(_) | Self::Large { .. } | Self::Missing => 0,
        }
    }

    fn same_as(&self, other: &Kept) -> bool {
        match (self, other) {
            (Self::Content(a), Self::Content(b)) => a == b,
            (Self::Missing, Self::Missing) => true,
            (Self::Hash(a), Self::Hash(b)) => a == b,
            (Self::Large { .. }, Self::Large { .. }) => self == other,
            (Self::Content(bytes), Self::Hash(hash)) | (Self::Hash(hash), Self::Content(bytes)) => {
                <[u8; 32]>::from(Sha256::digest(bytes)) == *hash
            }
            _ => false,
        }
    }
}

/// The repository's uncommitted state when a read-only step started.
#[derive(Debug, Clone)]
pub struct WorkspaceSnapshot {
    top: PathBuf,
    /// The working directory, relative to `top` (`""` or `"sub/dir/"`).
    prefix: String,
    head: Option<String>,
    /// The branch checked out (`refs/heads/main`), or `None` for a detached `HEAD`.
    branch: Option<String>,
    /// Every path `git status` reported, relative to `top`.
    dirty: BTreeMap<String, Kept>,
    /// What was staged, as `git update-index -z --index-info` reads it, to stage again once
    /// commits the step made are undone.
    staged: Vec<u8>,
}

/// Paths `git status --porcelain=v1 -z` reports, renames' original paths included.
fn status_paths(output: &[u8]) -> Vec<String> {
    let mut paths = Vec::new();
    let mut records = output
        .split(|byte| *byte == 0)
        .filter(|record| !record.is_empty());
    while let Some(record) = records.next() {
        if record.len() < 4 {
            continue;
        }
        let (code, path) = (&record[..2], &record[3..]);
        paths.push(String::from_utf8_lossy(path).into_owned());
        if (code.contains(&b'R') || code.contains(&b'C'))
            && let Some(original) = records.next()
        {
            paths.push(String::from_utf8_lossy(original).into_owned());
        }
    }
    paths
}

/// Takes the snapshot a read-only step is checked against. Fails outside a git repository.
pub fn snapshot(working_dir: &Path) -> Result<WorkspaceSnapshot, String> {
    let top = PathBuf::from(git_line(working_dir, &["rev-parse", "--show-toplevel"])?);
    let prefix = git_line(working_dir, &["rev-parse", "--show-prefix"])?;
    let head = git_line(&top, &["rev-parse", "--verify", "--quiet", "HEAD"]).ok();
    let branch = git_line(&top, &["symbolic-ref", "--quiet", "HEAD"]).ok();
    let status = git(
        &top,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )?;
    let mut dirty = BTreeMap::new();
    for path in status_paths(&status) {
        let kept = Kept::of(&top.join(&path))?;
        dirty.insert(path, kept);
    }
    let staged = match head {
        Some(_) => git(
            &top,
            &[
                "diff-index",
                "--cached",
                "--raw",
                "-z",
                "--no-renames",
                "HEAD",
            ],
        )
        .map(|raw| index_info(&raw))
        .unwrap_or_default(),
        None => Vec::new(),
    };
    Ok(WorkspaceSnapshot {
        top,
        prefix,
        head,
        branch,
        dirty,
        staged,
    })
}

/// What `git diff-index --raw -z --no-renames` reports, as `git update-index -z --index-info`
/// reads it: each staged path with the mode and object it's staged as, or mode 0 for a path whose
/// removal is staged.
fn index_info(raw: &[u8]) -> Vec<u8> {
    let mut info = Vec::new();
    let mut records = raw.split(|byte| *byte == 0);
    while let (Some(fields), Some(path)) = (records.next(), records.next()) {
        let fields = String::from_utf8_lossy(fields);
        // `:old_mode new_mode old_object new_object status`
        let parts: Vec<&str> = fields.trim_start_matches(':').split(' ').collect();
        let [_, mode, _, object, _] = parts[..] else {
            continue;
        };
        info.extend_from_slice(format!("{mode} {object}\t").as_bytes());
        info.extend_from_slice(path);
        info.push(0);
    }
    info
}

/// The outcome of checking a read-only step's workspace.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReadOnlyCheck {
    /// Files the step changed, created or deleted: relative to the repository root, or as they
    /// are named in full for files outside it.
    pub changed: Vec<String>,
    /// Of those, the ones put back as they were.
    pub reverted: Vec<String>,
    /// Of those, the ones Bruk couldn't put back, with why.
    pub not_reverted: Vec<(String, String)>,
    /// How many commits the step made on top of where it started, on the branch it started on,
    /// which Bruk undid by moving the branch back (BRUK-131). What they changed is among
    /// [`changed`](Self::changed), put back as the rest is.
    pub commits_undone: usize,
    /// What the step did to `HEAD` that Bruk doesn't undo, for people to read after "the agent":
    /// another branch checked out, or the branch's history rewritten
    /// (``checked out `fix` in place of `main` ``). A workflow run is held at the step for it.
    pub head_moved: Option<String>,
    /// Bruk couldn't check the workspace at all (`git` failed), so the step can't be trusted.
    pub error: Option<String>,
}

impl ReadOnlyCheck {
    /// The step left the workspace as it found it.
    pub fn is_clean(&self) -> bool {
        self.changed.is_empty()
            && self.commits_undone == 0
            && self.head_moved.is_none()
            && self.error.is_none()
    }

    /// What people are told of it, unless the step left the workspace as it found it: what the
    /// step changed, and what Bruk put back and couldn't.
    pub fn report(&self) -> Option<String> {
        if self.is_clean() {
            return None;
        }
        if let Some(err) = &self.error {
            return Some(format!(
                "Bruk couldn't check the workspace after a read-only step: {err}"
            ));
        }
        if self.changed.is_empty()
            && self.commits_undone == 0
            && let Some(moved) = &self.head_moved
        {
            return Some(format!(
                "The agent {moved} in a read-only step, which Bruk left as it is."
            ));
        }
        let mut reason = String::from("The agent changed the workspace in a read-only step");
        if !self.changed.is_empty() {
            reason.push_str(&format!(" ({})", self.changed.join(", ")));
        }
        if self.commits_undone > 0 {
            reason.push_str(&format!(" and made {}", commits(self.commits_undone)));
        }
        if self.not_reverted.is_empty() && self.head_moved.is_none() {
            reason.push_str(if self.commits_undone > 0 {
                "; Bruk undid them and put the files back."
            } else {
                "; Bruk put the files back."
            });
            return Some(reason);
        }
        if self.commits_undone > 0 {
            reason.push_str("; Bruk undid the commits");
        }
        let left: Vec<&str> = self
            .not_reverted
            .iter()
            .map(|(path, _)| path.as_str())
            .collect();
        if !left.is_empty() {
            reason.push_str(&format!("; Bruk couldn't put back {}", left.join(", ")));
        }
        if let Some(moved) = &self.head_moved {
            reason.push_str(&format!("; it also {moved}, which Bruk left as it is"));
        }
        reason.push('.');
        Some(reason)
    }
}

/// `"1 commit"` or `"3 commits"`.
fn commits(count: usize) -> String {
    match count {
        1 => "1 commit".to_owned(),
        count => format!("{count} commits"),
    }
}

/// Compares the workspace with `baseline` and puts back every file the step changed: those
/// `git status` shows, and those of `named` (the files the step's tool calls named) that it
/// doesn't, ignored ones and those outside the repository (BRUK-131). Commits the step made on
/// top of where it started, on the branch it started on, are undone first, by moving the branch
/// back, so that what they changed is put back as the rest is. Paths under `ignored` (relative to
/// the working directory: what the agent is known to write, such as its skill files) don't
/// count.
pub(crate) fn check_and_revert(
    baseline: &WorkspaceSnapshot,
    named: Option<&NamedFiles>,
    ignored: &[String],
) -> Result<ReadOnlyCheck, String> {
    let top = &baseline.top;
    let mut check = ReadOnlyCheck::default();
    match check_head(baseline) {
        HeadCheck::Same => {}
        HeadCheck::Undone(commits) => check.commits_undone = commits,
        HeadCheck::Moved(what) => check.head_moved = Some(what),
    }
    let status = git(
        top,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )?;
    let ignored: Vec<String> = ignored
        .iter()
        .filter_map(|path| checked_relative(path).ok())
        .map(|path| format!("{}{path}", baseline.prefix))
        .collect();
    let is_ignored = |path: &str| {
        ignored
            .iter()
            .any(|prefix| path == prefix || path.starts_with(&format!("{prefix}/")))
    };

    let mut current = BTreeMap::new();
    for path in status_paths(&status) {
        let kept = Kept::of(&top.join(&path))?;
        current.insert(path, kept);
    }

    let mut candidates: Vec<&String> = current.keys().chain(baseline.dirty.keys()).collect();
    candidates.sort();
    candidates.dedup();
    for path in candidates {
        if is_ignored(path) {
            continue;
        }
        let changed = match (baseline.dirty.get(path), current.get(path)) {
            (Some(before), Some(now)) => !before.same_as(now),
            // Dirty before and clean now: the step undid someone's change.
            (Some(_), None) => true,
            (None, Some(_)) => true,
            (None, None) => false,
        };
        if !changed {
            continue;
        }
        check.changed.push(path.clone());
        match revert(top, path, baseline.dirty.get(path)) {
            Ok(()) => check.reverted.push(path.clone()),
            Err(reason) => check.not_reverted.push((path.clone(), reason)),
        }
    }
    if let Some(named) = named {
        check_named(top, named, &is_ignored, &mut check);
    }
    Ok(check)
}

/// Compares the workspace with `baseline` and puts back every file changed since, as
/// [`check_and_revert`] does, for steps that say they don't change the run's files (BRUK-175): a
/// shell step with `writes: false`, and the steps that ran beside it.
pub fn check_read_only(baseline: &WorkspaceSnapshot) -> Result<ReadOnlyCheck, String> {
    check_and_revert(baseline, None, &[])
}

/// What became of `HEAD` in a read-only step.
#[derive(Debug, PartialEq, Eq)]
enum HeadCheck {
    Same,
    /// It made this many commits on top of where it started, on the branch it started on, and
    /// Bruk moved the branch back.
    Undone(usize),
    /// It moved in a way Bruk doesn't undo, as [`ReadOnlyCheck::head_moved`] says it.
    Moved(String),
}

/// Undoes the commits a read-only step made on top of where it started, on the branch it started
/// on (or on the detached `HEAD` it started on), by moving the branch back where it was and
/// leaving the files as they are, for the check to put back. Any other move it only describes:
/// another branch checked out, or the branch's history rewritten.
fn check_head(baseline: &WorkspaceSnapshot) -> HeadCheck {
    let top = &baseline.top;
    let head = git_line(top, &["rev-parse", "--verify", "--quiet", "HEAD"]).ok();
    let branch = git_line(top, &["symbolic-ref", "--quiet", "HEAD"]).ok();
    if head == baseline.head && branch == baseline.branch {
        return HeadCheck::Same;
    }
    if branch != baseline.branch {
        return HeadCheck::Moved(format!(
            "checked out {} in place of {}",
            checkout_name(branch.as_deref(), head.as_deref()),
            checkout_name(baseline.branch.as_deref(), baseline.head.as_deref())
        ));
    }
    let name = branch.as_deref().map_or_else(
        || "HEAD".to_owned(),
        |branch| format!("`{}`", short_branch(branch)),
    );
    match (baseline.head.as_deref(), head.as_deref()) {
        (Some(start), Some(now))
            if git(top, &["merge-base", "--is-ancestor", start, now]).is_ok() =>
        {
            let made = git_line(top, &["rev-list", "--count", &format!("{start}..{now}")])
                .ok()
                .and_then(|count| count.parse().ok())
                .unwrap_or(1);
            // The files stay as the commits left them, for the check to see what they changed
            // and put it back, file by file; the index goes back to what was staged.
            match git(
                top,
                &[
                    "-c",
                    "core.hooksPath=/dev/null",
                    "reset",
                    "--mixed",
                    "--quiet",
                    start,
                ],
            ) {
                Ok(_) => {
                    restage(baseline);
                    HeadCheck::Undone(made)
                }
                Err(err) => HeadCheck::Moved(format!(
                    "made {} on {name}, which Bruk couldn't undo: {err}",
                    commits(made)
                )),
            }
        }
        (Some(start), Some(now)) => HeadCheck::Moved(format!(
            "moved {name} from {} to {}, rewriting its history",
            short_commit(start),
            short_commit(now)
        )),
        (None, Some(_)) => HeadCheck::Moved(format!("made commits on {name}, which had none")),
        (Some(start), None) => HeadCheck::Moved(format!(
            "took {name} off its commit {}",
            short_commit(start)
        )),
        (None, None) => HeadCheck::Same,
    }
}

/// Stages again what was staged when the step started.
fn restage(baseline: &WorkspaceSnapshot) {
    if baseline.staged.is_empty() {
        return;
    }
    let restaged = ChildCommand::new("git")
        .args(["update-index", "-z", "--index-info"])
        .current_dir(&baseline.top)
        .env("GIT_TERMINAL_PROMPT", "0")
        .timeout(GIT_TIMEOUT)
        .new_session()
        .stdin_bytes(baseline.staged.clone())
        .run()
        .map_err(|err| err.to_string())
        .and_then(|output| {
            if output.success() {
                Ok(())
            } else {
                Err(output.stderr_text().trim().to_owned())
            }
        });
    if let Err(err) = restaged {
        log::warn!(
            target: "bruk::modules",
            "workspace.restage_failed error={err}"
        );
    }
}

/// A checkout as people read it: the branch's name in backticks, or `commit 1a2b3c4` for a
/// detached `HEAD`.
fn checkout_name(branch: Option<&str>, head: Option<&str>) -> String {
    match (branch, head) {
        (Some(branch), _) => format!("`{}`", short_branch(branch)),
        (None, Some(head)) => format!("commit {}", short_commit(head)),
        (None, None) => "no commit".to_owned(),
    }
}

fn short_branch(branch: &str) -> &str {
    branch.strip_prefix("refs/heads/").unwrap_or(branch)
}

fn short_commit(commit: &str) -> &str {
    commit.get(..7).unwrap_or(commit)
}

fn revert(top: &Path, path: &str, before: Option<&Kept>) -> Result<(), String> {
    let file = top.join(path);
    match before {
        Some(Kept::Content(bytes)) => {
            if let Some(parent) = file.parent() {
                fs::create_dir_all(parent).map_err(|err| err.to_string())?;
            }
            fs::write(&file, bytes).map_err(|err| err.to_string())
        }
        Some(Kept::Missing) => match fs::remove_file(&file) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err.to_string()),
        },
        Some(Kept::Hash(_) | Kept::Large { .. }) => Err(
            "it already had uncommitted changes and is too large for Bruk to have kept a copy"
                .to_owned(),
        ),
        None => {
            let spec = format!("HEAD:{path}");
            if git(top, &["cat-file", "-e", &spec]).is_ok() {
                git(top, &["checkout", "--quiet", "HEAD", "--", path]).map(|_| ())
            } else {
                git(
                    top,
                    &["rm", "--cached", "--quiet", "--ignore-unmatch", "--", path],
                )?;
                match fs::remove_file(&file) {
                    Ok(()) => Ok(()),
                    Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                    Err(err) => Err(err.to_string()),
                }
            }
        }
    }
}

/// The files a read-only session's tool calls named (their locations and diffs), each as it was
/// when a tool call first named it, so that the check after each turn covers those `git status`
/// doesn't see: ignored files, and paths outside the repository (BRUK-131). Other writes there
/// aren't checked: a file no tool call names, or one first named after the agent changed it (unless
/// a diff of the call says what it was before). Keeping a copy of every ignored folder, such as
/// dependencies and build output, would cost too much.
#[derive(Debug)]
pub(crate) struct NamedFiles {
    /// Where relative paths are from: the session's working directory.
    working_dir: PathBuf,
    /// Each file by its path, as [`resolved`] gives it.
    files: BTreeMap<PathBuf, Kept>,
    /// How much content they keep, all told, against [`NAMED_CONTENT_BUDGET`].
    kept: usize,
}

impl NamedFiles {
    pub(crate) fn new(working_dir: &Path) -> Self {
        Self {
            working_dir: working_dir.to_path_buf(),
            files: BTreeMap::new(),
            kept: 0,
        }
    }

    /// Notes the files a tool call, or an update to one, names.
    pub(crate) fn note_event(&mut self, event: &AgentEvent) {
        match event {
            AgentEvent::ToolCallStarted(call) => self.note(&call.locations, &call.diffs),
            AgentEvent::ToolCallUpdated(update) => self.note(&update.locations, &update.diffs),
            _ => {}
        }
    }

    /// Notes the files a permission request names.
    pub(crate) fn note_request(&mut self, request: &PermissionRequest) {
        self.note(&request.locations, &request.diffs);
    }

    fn note(&mut self, locations: &[FileLocation], diffs: &[FileDiff]) {
        let named = locations
            .iter()
            .map(|location| &location.path)
            .chain(diffs.iter().map(|diff| &diff.path));
        for path in named {
            let path = self.resolve(path);
            // A folder (a search's, say) is no file to put back.
            if self.files.contains_key(&path) || path.is_dir() {
                continue;
            }
            let left = NAMED_CONTENT_BUDGET.saturating_sub(self.kept);
            let Ok(now) = Kept::of_named(&path, left) else {
                continue;
            };
            // A diff whose new text the file has already says what it was before: the agent wrote
            // it before the call naming it reached Bruk.
            let before = diffs
                .iter()
                .filter(|diff| diff.old_text.as_deref() != Some(diff.new_text.as_str()))
                .find(|diff| {
                    self.resolve(&diff.path) == path
                        && now.same_as(&Kept::Content(diff.new_text.as_bytes().to_vec()))
                })
                .map_or(now, |diff| match &diff.old_text {
                    Some(text) => Kept::of_bytes(text.as_bytes().to_vec(), left),
                    None => Kept::Missing,
                });
            self.kept += before.size();
            self.files.insert(path, before);
        }
    }

    /// `path` in full, a relative one from the working directory.
    fn resolve(&self, path: &Path) -> PathBuf {
        if path.is_absolute() {
            resolved(path)
        } else {
            resolved(&self.working_dir.join(path))
        }
    }
}

/// `path` (a full one) with `.` and `..` worked out and the symbolic links of the folders it's in
/// resolved (`/private/var` rather than `/var` on macOS), so a file reads the same however it's
/// named, as git names the repository's top folder. The file itself, which may not be there yet,
/// isn't resolved.
fn resolved(path: &Path) -> PathBuf {
    let mut plain = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                plain.pop();
            }
            other => plain.push(other.as_os_str()),
        }
    }
    let Some(name) = plain.file_name().map(ToOwned::to_owned) else {
        return plain;
    };
    // The nearest folder that's there, resolved, then the rest as named.
    let mut folder = plain.parent().map(Path::to_path_buf).unwrap_or_default();
    let mut rest = Vec::new();
    loop {
        if let Ok(mut real) = fs::canonicalize(&folder) {
            real.extend(rest.iter().rev());
            real.push(name);
            return real;
        }
        match (folder.file_name().map(ToOwned::to_owned), folder.parent()) {
            (Some(part), Some(parent)) => {
                rest.push(part);
                folder = parent.to_path_buf();
            }
            _ => return plain,
        }
    }
}

/// Checks the files of `named` that `git status` doesn't see (ignored ones, those in the
/// repository's `.git` folder and those outside the repository), and puts back those that changed.
/// Paths `skipped` says (relative to `top`) don't count.
fn check_named(
    top: &Path,
    named: &NamedFiles,
    skipped: &dyn Fn(&str) -> bool,
    check: &mut ReadOnlyCheck,
) {
    let top = fs::canonicalize(top).unwrap_or_else(|_| top.to_path_buf());
    // Each with how people see it: relative to the repository's top folder, or in full.
    let mut unseen: Vec<(&PathBuf, String)> = Vec::new();
    let mut inside: Vec<(&PathBuf, String)> = Vec::new();
    for path in named.files.keys() {
        match path.strip_prefix(&top) {
            Ok(relative) => {
                let shown = relative.to_string_lossy().into_owned();
                if skipped(&shown) {
                    continue;
                }
                if relative.components().next() == Some(Component::Normal(".git".as_ref())) {
                    unseen.push((path, shown));
                } else {
                    inside.push((path, shown));
                }
            }
            Err(_) => unseen.push((path, path.display().to_string())),
        }
    }
    let relative: Vec<&str> = inside.iter().map(|(_, shown)| shown.as_str()).collect();
    match ignored_by_git(&top, &relative) {
        Ok(ignored) => unseen.extend(
            inside
                .into_iter()
                .filter(|(_, shown)| ignored.contains(shown)),
        ),
        // The rest are left to git status: putting back what git sees as well could undo it.
        Err(err) => log::warn!(
            target: "bruk::modules",
            "workspace.check_ignore_failed error={err}"
        ),
    }
    unseen.sort_by(|a, b| a.1.cmp(&b.1));
    for (path, shown) in unseen {
        let before = &named.files[path];
        let changed = match Kept::of_named(path, KEPT_CONTENT_LIMIT) {
            Ok(now) => !before.same_as(&now),
            Err(_) => true,
        };
        if !changed {
            continue;
        }
        check.changed.push(shown.clone());
        match revert_named(path, before) {
            Ok(()) => check.reverted.push(shown),
            Err(reason) => check.not_reverted.push((shown, reason)),
        }
    }
}

/// Which of `paths` (relative to `top`) git ignores.
fn ignored_by_git(top: &Path, paths: &[&str]) -> Result<BTreeSet<String>, String> {
    if paths.is_empty() {
        return Ok(BTreeSet::new());
    }
    let mut input = Vec::new();
    for path in paths {
        input.extend_from_slice(path.as_bytes());
        input.push(0);
    }
    let output = ChildCommand::new("git")
        .args(["check-ignore", "-z", "--stdin"])
        .current_dir(top)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .timeout(GIT_TIMEOUT)
        .new_session()
        .stdin_bytes(input)
        .run()
        .map_err(|err| err.to_string())?;
    match output.status.code() {
        Some(0) => Ok(output
            .stdout
            .split(|byte| *byte == 0)
            .filter(|path| !path.is_empty())
            .map(|path| String::from_utf8_lossy(path).into_owned())
            .collect()),
        // None of them is.
        Some(1) => Ok(BTreeSet::new()),
        _ => Err(format!(
            "`git check-ignore` failed: {}",
            output.stderr_text().trim()
        )),
    }
}

/// Puts back a file a tool call named as it was when first named.
fn revert_named(path: &Path, before: &Kept) -> Result<(), String> {
    match before {
        Kept::Content(bytes) => {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).map_err(|err| err.to_string())?;
            }
            fs::write(path, bytes).map_err(|err| err.to_string())
        }
        Kept::Missing => match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err.to_string()),
        },
        Kept::Hash(_) | Kept::Large { .. } => {
            Err("it was too large for Bruk to have kept a copy".to_owned())
        }
    }
}

/// A profile's private throwaway copies. Each host holds a lock on its own
/// directory so another host cannot sweep its live copies.
#[derive(Debug)]
pub(crate) struct CopiesDir {
    dir: PathBuf,
    /// This host's folder in it, made with its first copy.
    own: Mutex<Option<Arc<OwnFolder>>>,
}

/// A host's folder of copies, locked for as long as it's held: by its [`CopiesDir`], and by each
/// copy in it.
#[derive(Debug)]
struct OwnFolder {
    path: PathBuf,
    _lock: fs::File,
}

impl CopiesDir {
    pub(crate) fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            own: Mutex::new(None),
        }
    }

    /// This host's folder, made and locked the first time it's needed.
    fn own(&self) -> Result<Arc<OwnFolder>, String> {
        let mut own = crate::lock(&self.own);
        if let Some(folder) = own.as_ref() {
            return Ok(Arc::clone(folder));
        }
        if let Some(parent) = self.dir.parent() {
            crate::storage::private_directory(parent).map_err(|err| err.to_string())?;
        }
        crate::storage::private_directory(&self.dir).map_err(|err| err.to_string())?;
        let unique = uuid::Uuid::new_v4().simple().to_string();
        let path = self
            .dir
            .join(format!("{}-{}", std::process::id(), &unique[..8]));
        fs::create_dir(&path)
            .map_err(|err| format!("couldn't create {}: {err}", path.display()))?;
        let lock_path = path.join(LOCK_FILE);
        let file = fs::File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .map_err(|err| format!("couldn't create {}: {err}", lock_path.display()))?;
        file.try_lock()
            .map_err(|err| format!("couldn't lock {}: {err}", lock_path.display()))?;
        let folder = Arc::new(OwnFolder { path, _lock: file });
        *own = Some(Arc::clone(&folder));
        Ok(folder)
    }

    /// Makes a throwaway copy of `working_dir` in this host's folder, named after `name` (a
    /// subagent's id), or else after the repository's top folder. Fails outside a git repository,
    /// and in one with no commit yet.
    pub(crate) fn copy(
        &self,
        working_dir: &Path,
        name: Option<&str>,
    ) -> Result<ThrowawayCopy, String> {
        let top = PathBuf::from(git_line(working_dir, &["rev-parse", "--show-toplevel"])?);
        let prefix = git_line(working_dir, &["rev-parse", "--show-prefix"])?;
        let head = git_line(&top, &["rev-parse", "--verify", "--quiet", "HEAD"]).map_err(|_| {
            "the repository has no commit yet, so Bruk can't make a worktree of it".to_owned()
        })?;
        let own = self.own()?;
        let name = name.map_or_else(
            || {
                top.file_name().map_or_else(
                    || "copy".to_owned(),
                    |name| name.to_string_lossy().into_owned(),
                )
            },
            str::to_owned,
        );
        let safe: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let unique = uuid::Uuid::new_v4().simple().to_string();
        let file_name = format!("{safe}-{}", &unique[..8]);
        // From here on, a failure drops `folders`, which removes what was made.
        let folders = Arc::new(CopyFolders {
            root: own.path.join(&file_name),
            record: own.path.join(format!("{file_name}.{RECORD_EXTENSION}")),
            state: Mutex::new(CopyState::default()),
            _own: own,
        });
        let root = folders.root.clone();
        // Noted as soon as git has registered it, so that a checkout that fails still removes it.
        add_detached_worktree_then(&top, &root, &head, |path| folders.note_worktree(path))?;
        // Where the agent works: the copy as the system names it, without symbolic links
        // (`/private/var` rather than `/var` on macOS), as agents report paths.
        let resolved = fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
        let working_dir_copy = match prefix.trim_end_matches('/') {
            "" => resolved.clone(),
            relative => resolved.join(relative),
        };
        // The repository's top folder as the working directory names it, for what people see.
        let shown_top = top_as_named(working_dir, &prefix).unwrap_or_else(|| top.clone());
        copy_changes(&top, &resolved)?;
        copy_submodules(&top, &resolved, &folders)?;
        if !working_dir_copy.is_dir() {
            return Err(format!(
                "{} isn't in the repository's last commit or its changes",
                prefix.trim_end_matches('/')
            ));
        }
        Ok(ThrowawayCopy {
            shown: PathMap::new(
                [&resolved, &root]
                    .into_iter()
                    .map(|from| (from.clone(), shown_top.clone())),
            ),
            copied: PathMap::new(
                [&shown_top, &top]
                    .into_iter()
                    .map(|from| (from.clone(), resolved.clone())),
            ),
            working_dir: working_dir_copy,
            folders,
        })
    }

    /// Removes what the hosts that have ended left here: each host's folder whose lock nobody
    /// holds, once it's older than [`SWEEP_MIN_AGE`] at `now`, with the copies in it and the
    /// entries git keeps for their worktrees. Returns how many copies it removed.
    pub(crate) fn sweep(&self, now: SystemTime) -> usize {
        if !self
            .dir
            .parent()
            .is_some_and(|parent| fs::symlink_metadata(parent).is_ok_and(|m| m.is_dir()))
            || !fs::symlink_metadata(&self.dir).is_ok_and(|m| m.is_dir())
        {
            return 0;
        }
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return 0;
        };
        let mut removed = 0;
        for entry in entries.flatten() {
            let folder = entry.path();
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) || !left_over(&folder, now) {
                continue;
            }
            removed += sweep_copies_in(&folder);
            remove_folder(&folder);
        }
        removed
    }
}

/// Sweep this profile only. Legacy global temporary folders have no reliable
/// owner and may still belong to a running older build.
pub(crate) fn sweep_left_over_copies(copies: &CopiesDir) -> usize {
    copies.sweep(factory_types::system_time_now())
}

/// Whether `folder`, a host's folder of copies, was left by a host that has ended: nobody holds
/// its lock, and it isn't one being made right now, as of `now`.
fn left_over(folder: &Path, now: SystemTime) -> bool {
    let old_enough = |path: &Path| {
        fs::metadata(path)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= SWEEP_MIN_AGE)
    };
    let lock = folder.join(LOCK_FILE);
    if fs::symlink_metadata(&lock).is_ok_and(|m| !m.is_file()) {
        return false;
    }
    match fs::File::open(&lock) {
        // Its host holds it until it ends, even one in this process, as each lock is its own.
        // Let go of again as `file` is dropped.
        Ok(file) => file.try_lock().is_ok() && old_enough(&lock),
        // Never locked: its host ended before it made a copy.
        Err(err) if err.kind() == io::ErrorKind::NotFound => old_enough(folder),
        Err(_) => false,
    }
}

/// Removes the copies in `folder` (a host's folder of them, or the old shared one) and the
/// entries git keeps for their worktrees: those each copy's record names, and the copy's own, as
/// its `.git` file names it. An entry only goes when it records a worktree in the copy. Returns
/// how many copies it removed.
fn sweep_copies_in(folder: &Path) -> usize {
    let Ok(entries) = fs::read_dir(folder) else {
        return 0;
    };
    let suffix = format!(".{RECORD_EXTENSION}");
    let mut names = BTreeSet::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some(copy) = name.strip_suffix(&suffix) {
            if !matches!(copy, "" | "." | "..")
                && entry.file_type().is_ok_and(|kind| kind.is_file())
            {
                names.insert(copy.to_owned());
            }
        } else if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            names.insert(name);
        }
    }
    // As the system names it too, as git records where a worktree is.
    let canonical = fs::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
    for name in &names {
        let copy = folder.join(name);
        let record = folder.join(format!("{name}{suffix}"));
        if copy.is_symlink() || record.is_symlink() {
            continue;
        }
        let mut worktrees: Vec<PathBuf> = fs::read_to_string(&record)
            .unwrap_or_default()
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(|line| lexically_normal(Path::new(line)))
            .collect();
        worktrees.extend(worktree_entry(&copy));
        remove_folder(&copy);
        let places = [copy.clone(), canonical.join(name)];
        for entry in worktrees {
            // The copy is gone, so git can't be asked which repository it was of: the entry says.
            with_entry_lock(&entry, || {
                if records_worktree_in(&entry, &places) {
                    remove_folder(&entry);
                }
            });
        }
        let _ = fs::remove_file(&record);
        log::info!(
            target: "bruk::modules",
            "workspace.copy_swept path={}",
            copy.display()
        );
    }
    names.len()
}

/// Whether `entry`, a git folder recording a worktree, records one inside one of `places`.
fn records_worktree_in(entry: &Path, places: &[PathBuf]) -> bool {
    if !entry
        .parent()
        .is_some_and(|parent| parent.ends_with("worktrees"))
        || !fs::symlink_metadata(entry).is_ok_and(|m| m.is_dir())
        || !fs::symlink_metadata(entry.join("gitdir")).is_ok_and(|m| m.is_file())
    {
        return false;
    }
    let Ok(text) = fs::read_to_string(entry.join("gitdir")) else {
        return false;
    };
    let named = lexically_normal(&entry.join(text.trim()));
    places.iter().any(|place| named.starts_with(place))
}

/// The git folder that records the worktree at `path` (`<repository>/.git/worktrees/<name>`), as
/// its `.git` file names it.
fn worktree_entry(path: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(path.join(".git")).ok()?;
    let named = text
        .lines()
        .find_map(|line| line.strip_prefix("gitdir:"))?
        .trim();
    (!named.is_empty()).then(|| lexically_normal(&path.join(named)))
}

/// `path` with its `.` and `..` worked out without asking the system, for paths whose folders
/// may be gone.
fn lexically_normal(path: &Path) -> PathBuf {
    let mut normal = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normal.pop();
            }
            other => normal.push(other),
        }
    }
    normal
}

/// Removes `folder` and everything in it, saying in the log why it couldn't. Whether it's gone.
fn remove_folder(folder: &Path) -> bool {
    match fs::remove_dir_all(folder) {
        Ok(()) => true,
        Err(err) if err.kind() == io::ErrorKind::NotFound => true,
        Err(err) => {
            log::warn!(
                target: "bruk::modules",
                "workspace.copy_remove_failed path={} error={err}",
                folder.display()
            );
            false
        }
    }
}

/// Runs `f` holding the worktree lock of the repository whose worktree `entry` records
/// (`<repository>/.git/worktrees/<name>`), or without a lock when the repository is gone, as it
/// can be by the time a copy goes: then there's nothing left to collide with.
fn with_entry_lock<T>(entry: &Path, f: impl FnOnce() -> T) -> T {
    match entry_common_dir(entry) {
        Some(common_dir) => with_worktree_lock(&common_dir, f),
        None => f(),
    }
}

/// Copies each submodule checked out in `top` into `copy`, a copy of it (BRUK-150): a worktree of
/// the submodule detached at the commit checked out there, with its uncommitted and untracked
/// changes, and the submodules checked out in it in turn. Nothing goes to the network. One that
/// isn't checked out stays the empty folder git leaves for it.
fn copy_submodules(top: &Path, copy: &Path, folders: &CopyFolders) -> Result<(), String> {
    let index = git(top, &["ls-files", "-z", "--stage"])?;
    let mut seen = BTreeSet::new();
    for entry in index.split(|byte| *byte == 0) {
        // `<mode> <object> <stage>\t<path>`, a submodule's mode being 160000.
        if !entry.starts_with(b"160000 ") {
            continue;
        }
        let Some(tab) = entry.iter().position(|byte| *byte == b'\t') else {
            continue;
        };
        let path = String::from_utf8_lossy(&entry[tab + 1..]).into_owned();
        if !seen.insert(path.clone()) {
            continue;
        }
        let checkout = top.join(&path);
        let Some(commit) = checked_out_commit(&checkout) else {
            continue;
        };
        let to = copy.join(&path);
        match fs::remove_dir(&to) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(format!("couldn't make way for submodule {path}: {err}")),
        }
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)
                .map_err(|err| format!("couldn't create {}: {err}", parent.display()))?;
        }
        // The submodule's own lock, taken and let go of before anything else is copied, so that
        // it's never held with another.
        add_detached_worktree_then(&checkout, &to, &commit, |path| folders.note_worktree(path))
            .map_err(|err| format!("couldn't copy submodule {path}: {err}"))?;
        copy_changes(&checkout, &to)?;
        copy_submodules(&checkout, &to, folders)?;
    }
    Ok(())
}

/// The commit checked out in `dir` when it's a submodule's own checkout, rather than the empty
/// folder its superproject has for it until it's checked out.
fn checked_out_commit(dir: &Path) -> Option<String> {
    let top = git_line(dir, &["rev-parse", "--show-toplevel"]).ok()?;
    if fs::canonicalize(top).ok()? != fs::canonicalize(dir).ok()? {
        return None;
    }
    git_line(dir, &["rev-parse", "--verify", "--quiet", "HEAD"]).ok()
}

/// What a throwaway copy made, to remove once it goes: its folder, the entries git keeps for the
/// worktrees in it (its own and its submodules'), and its record of them. Removed once, when its
/// copy is dropped, when the last thing holding it lets go, or before that as its host shuts down
/// ([`LiveCopies::remove_all`]).
#[derive(Debug)]
struct CopyFolders {
    /// The copy's top folder, as git made it.
    root: PathBuf,
    /// Beside it in its host's folder: the git folders recording its worktrees, one a line, so
    /// that a sweep can remove them should Bruk not get to.
    record: PathBuf,
    state: Mutex<CopyState>,
    /// Keeps its host's folder locked while it's there.
    _own: Arc<OwnFolder>,
}

#[derive(Debug, Default)]
struct CopyState {
    /// The git folders recording the copy's worktrees (`<repository>/.git/worktrees/<name>`), its
    /// own first.
    worktrees: Vec<PathBuf>,
    removed: bool,
}

impl CopyFolders {
    /// Notes the worktree git made at `path` in the copy, so its entry goes with the copy.
    fn note_worktree(&self, path: &Path) -> Result<(), String> {
        let entry = worktree_entry(path)
            .ok_or_else(|| format!("git made no worktree at {}", path.display()))?;
        let mut line = entry.to_string_lossy().into_owned();
        line.push('\n');
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.record)
            .and_then(|mut file| io::Write::write_all(&mut file, line.as_bytes()))
            .map_err(|err| format!("couldn't write {}: {err}", self.record.display()))?;
        crate::lock(&self.state).worktrees.push(entry);
        Ok(())
    }

    /// Removes the copy's folder and its worktrees' entries, once.
    fn remove(&self) {
        let mut state = crate::lock(&self.state);
        if std::mem::replace(&mut state.removed, true) {
            return;
        }
        let gone = remove_folder(&self.root);
        for entry in &state.worktrees {
            with_entry_lock(entry, || remove_folder(entry));
        }
        // A folder that wouldn't go stays in the record, for the next launch's sweep.
        if gone {
            let _ = fs::remove_file(&self.record);
        }
    }
}

impl Drop for CopyFolders {
    fn drop(&mut self) {
        self.remove();
    }
}

/// The throwaway copies a host has made that haven't gone yet, so that it removes them as it shuts
/// down, waiting a few seconds at most (BRUK-150).
#[derive(Debug, Default)]
pub(crate) struct LiveCopies(Mutex<Vec<Weak<CopyFolders>>>);

impl LiveCopies {
    /// Counts `copy` until it goes.
    pub(crate) fn add(&self, copy: &ThrowawayCopy) {
        let mut live = crate::lock(&self.0);
        live.retain(|folders| folders.strong_count() > 0);
        live.push(Arc::downgrade(&copy.folders));
    }

    /// Removes every copy still there, on a thread of its own, and waits up to `limit` for it.
    /// Returns how many it removed, and how many it was still removing when the wait ran out:
    /// those are swept at the next launch, should Bruk be quitting.
    pub(crate) fn remove_all(&self, limit: Duration) -> (usize, usize) {
        let live: Vec<Arc<CopyFolders>> = crate::lock(&self.0)
            .drain(..)
            .filter_map(|folders| folders.upgrade())
            .collect();
        let total = live.len();
        if total == 0 {
            return (0, 0);
        }
        let (done, removed) = mpsc::channel();
        let spawned = thread::Builder::new()
            .name("bruk-copy-removal".to_owned())
            .spawn(move || {
                for folders in live {
                    folders.remove();
                    let _ = done.send(());
                }
            });
        if spawned.is_err() {
            return (0, total);
        }
        let deadline = Instant::now() + limit;
        let mut count = 0;
        while count < total {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if removed.recv_timeout(left).is_err() {
                break;
            }
            count += 1;
        }
        (count, total - count)
    }
}

/// A throwaway copy of a working directory, for a read-only session on an agent that doesn't
/// enforce read-only, so that nothing it does reaches the working directory, where people and
/// other sessions may be working meanwhile: a read-only subagent's (BRUK-122), and a read-only
/// chat's or step's without a worktree of its own (BRUK-150). It's a worktree of the repository,
/// detached at the commit checked out there, with the uncommitted and untracked changes copied
/// in, and each checked-out submodule copied the same way. Ignored files, such as dependencies,
/// aren't copied: a read-only session runs no commands.
///
/// Dropping it removes the copy, and git's records of its worktrees.
#[derive(Debug)]
pub(crate) struct ThrowawayCopy {
    folders: Arc<CopyFolders>,
    /// The working directory's copy, where the session works.
    working_dir: PathBuf,
    /// Paths in the copy as they read in the working directory.
    shown: PathMap,
    /// Paths in the working directory as they read in the copy.
    copied: PathMap,
}

/// `working_dir`'s repository's top folder as `working_dir` names it: `working_dir` less the
/// folders of `prefix` (`""` or `"sub/dir/"`).
fn top_as_named(working_dir: &Path, prefix: &str) -> Option<PathBuf> {
    let mut top = working_dir.to_path_buf();
    for folder in prefix.split('/').filter(|folder| !folder.is_empty()).rev() {
        if top.file_name()? != std::ffi::OsStr::new(folder) {
            return None;
        }
        top.pop();
    }
    Some(top)
}

/// Copies what `git status` shows in `top` (changed, deleted and untracked files, not ignored
/// ones) into `copy`, a worktree of the same commit.
fn copy_changes(top: &Path, copy: &Path) -> Result<(), String> {
    let status = git(
        top,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )?;
    for path in status_paths(&status) {
        let from = top.join(&path);
        let to = copy.join(&path);
        let copied = match fs::symlink_metadata(&from) {
            Ok(meta) if meta.file_type().is_symlink() => {
                remove_if_there(&to).and_then(|()| copy_link(&from, &to))
            }
            Ok(meta) if meta.is_file() => remove_if_there(&to).and_then(|()| {
                fs::copy(&from, &to)
                    .map(|_| ())
                    .map_err(|err| err.to_string())
            }),
            // A folder: a submodule, which `copy_submodules` copies.
            Ok(_) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => remove_if_there(&to),
            Err(err) => Err(err.to_string()),
        };
        copied.map_err(|err| format!("couldn't copy {path}: {err}"))?;
    }
    Ok(())
}

/// Removes the file at `path` if there is one, and makes sure its folder is there.
fn remove_if_there(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err.to_string()),
    }
    match path.parent() {
        Some(parent) => fs::create_dir_all(parent).map_err(|err| err.to_string()),
        None => Ok(()),
    }
}

#[cfg(unix)]
fn copy_link(from: &Path, to: &Path) -> Result<(), String> {
    let target = fs::read_link(from).map_err(|err| err.to_string())?;
    std::os::unix::fs::symlink(target, to).map_err(|err| err.to_string())
}

#[cfg(not(unix))]
fn copy_link(from: &Path, to: &Path) -> Result<(), String> {
    fs::copy(from, to)
        .map(|_| ())
        .map_err(|err| err.to_string())
}

impl ThrowawayCopy {
    /// Where the session works: the working directory's copy.
    pub(crate) fn working_dir(&self) -> &Path {
        &self.working_dir
    }

    /// The copy's top folder.
    #[cfg(test)]
    fn root(&self) -> &Path {
        &self.folders.root
    }

    /// Rewrites paths in the copy as the working directory's, for what people and the parent's
    /// agent see.
    pub(crate) fn shown(&self) -> &PathMap {
        &self.shown
    }

    /// Rewrites paths in the working directory as the copy's, for what the session is asked.
    pub(crate) fn copied(&self) -> &PathMap {
        &self.copied
    }
}

impl Drop for ThrowawayCopy {
    fn drop(&mut self) {
        self.folders.remove();
    }
}

/// Rewrites paths under some folders as paths under others, wherever they come in a text.
#[derive(Debug, Clone, Default)]
pub(crate) struct PathMap {
    /// Each folder as text, longest first, with what it's rewritten as.
    pairs: Vec<(String, String)>,
}

impl PathMap {
    fn new(pairs: impl IntoIterator<Item = (PathBuf, PathBuf)>) -> Self {
        let mut pairs: Vec<(String, String)> = pairs
            .into_iter()
            .map(|(from, to)| {
                (
                    from.to_string_lossy().trim_end_matches('/').to_owned(),
                    to.to_string_lossy().trim_end_matches('/').to_owned(),
                )
            })
            .filter(|(from, to)| !from.is_empty() && from != to)
            .collect();
        pairs.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
        pairs.dedup_by(|a, b| a.0 == b.0);
        Self { pairs }
    }

    /// `text` with the folders rewritten.
    pub(crate) fn text(&self, text: &str) -> String {
        self.rewrite(text).unwrap_or_else(|| text.to_owned())
    }

    /// `text` with the folders rewritten, or `None` when none comes in it.
    fn rewrite(&self, text: &str) -> Option<String> {
        let mut changed: Option<String> = None;
        for (from, to) in &self.pairs {
            let current = changed.as_deref().unwrap_or(text);
            if let Some(next) = replace_folder(current, from, to) {
                changed = Some(next);
            }
        }
        changed
    }

    /// Rewrites the folders in every string of `value`, and says whether any changed.
    fn json(&self, value: &mut Value) -> bool {
        match value {
            Value::String(text) => match self.rewrite(text) {
                Some(next) => {
                    *text = next;
                    true
                }
                None => false,
            },
            Value::Array(items) => items
                .iter_mut()
                .fold(false, |changed, item| self.json(item) | changed),
            Value::Object(fields) => fields
                .values_mut()
                .fold(false, |changed, field| self.json(field) | changed),
            _ => false,
        }
    }

    /// `value` with the folders rewritten in every text and path it carries, through its JSON.
    fn via_json<T: Serialize + DeserializeOwned>(&self, value: T) -> T {
        let Ok(mut json) = serde_json::to_value(&value) else {
            return value;
        };
        if !self.json(&mut json) {
            return value;
        }
        serde_json::from_value(json).unwrap_or(value)
    }

    /// `event` with the folders rewritten in every text and path it carries.
    fn event(&self, event: AgentEvent) -> AgentEvent {
        self.via_json(event)
    }

    /// `request` with the folders rewritten in its texts, files and steering notes.
    pub(crate) fn prompt(&self, request: PromptRequest) -> PromptRequest {
        self.via_json(request)
    }

    /// `error` with the folders rewritten in what it says.
    pub(crate) fn error(&self, error: AgentError) -> AgentError {
        self.via_json(error)
    }

    /// `path` rewritten, when it's in one of the folders.
    pub(crate) fn path(&self, path: &Path) -> PathBuf {
        PathBuf::from(self.text(&path.to_string_lossy()))
    }

    /// How much of the end of `text` could be the start of one of the folders, in bytes.
    fn partial_end(&self, text: &str) -> usize {
        self.pairs
            .iter()
            .filter_map(|(from, _)| {
                (1..from.len().min(text.len() + 1))
                    .rev()
                    .filter(|len| from.is_char_boundary(*len))
                    .find(|len| text.ends_with(&from[..*len]))
            })
            .max()
            .unwrap_or(0)
    }
}

/// `text` with each `from` that stands as a whole folder, rather than the middle or start of
/// a longer name, as `to`; `None` when there's none.
fn replace_folder(text: &str, from: &str, to: &str) -> Option<String> {
    if !text.contains(from) {
        return None;
    }
    // A character that continues a name, so that `from` next to it is part of another one.
    let joins = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-');
    let mut out = String::with_capacity(text.len());
    let mut changed = false;
    let mut rest = text;
    let mut before: Option<char> = None;
    while let Some(at) = rest.find(from) {
        let head = &rest[..at];
        let previous = head.chars().next_back().or(before);
        let after = rest[at + from.len()..].chars().next();
        out.push_str(head);
        let whole = !previous.is_some_and(|c| joins(c) || c == '.') && !after.is_some_and(joins);
        if whole {
            out.push_str(to);
            changed = true;
        } else {
            out.push_str(from);
        }
        before = from.chars().next_back();
        rest = &rest[at + from.len()..];
    }
    out.push_str(rest);
    changed.then_some(out)
}

/// Rewrites the paths in a session's events as they come ([`PathMap`]). A message or thought
/// chunk can end in the middle of a path, so the end of one that could start a path is held back
/// until what follows it comes, or until [`EventPaths::flush`].
#[derive(Debug)]
pub(crate) struct EventPaths {
    map: PathMap,
    message: String,
    thought: String,
}

impl EventPaths {
    pub(crate) fn new(map: PathMap) -> Self {
        Self {
            map,
            message: String::new(),
            thought: String::new(),
        }
    }

    /// The events to pass on for `event`, in order.
    pub(crate) fn push(&mut self, event: AgentEvent) -> Vec<AgentEvent> {
        match event {
            AgentEvent::MessageChunk { text } => {
                let ready = Self::hold(&self.map, &mut self.message, &text);
                Self::chunk(ready, AgentEvent::message)
            }
            AgentEvent::ThoughtChunk { text } => {
                let ready = Self::hold(&self.map, &mut self.thought, &text);
                Self::chunk(ready, AgentEvent::thought)
            }
            AgentEvent::MessageBoundary => {
                let mut out = Self::chunk(std::mem::take(&mut self.message), AgentEvent::message);
                out.push(AgentEvent::MessageBoundary);
                out
            }
            AgentEvent::ThoughtBoundary => {
                let mut out = Self::chunk(std::mem::take(&mut self.thought), AgentEvent::thought);
                out.push(AgentEvent::ThoughtBoundary);
                out
            }
            other => {
                let mut out = self.flush();
                out.push(self.map.event(other));
                out
            }
        }
    }

    /// The text held back, as chunks.
    pub(crate) fn flush(&mut self) -> Vec<AgentEvent> {
        let mut out = Self::chunk(std::mem::take(&mut self.message), AgentEvent::message);
        out.extend(Self::chunk(
            std::mem::take(&mut self.thought),
            AgentEvent::thought,
        ));
        out
    }

    /// Adds `text` to what `held` kept back, and returns what's ready, rewritten, keeping back
    /// the end that could start a path.
    fn hold(map: &PathMap, held: &mut String, text: &str) -> String {
        held.push_str(text);
        let keep = map.partial_end(held);
        let rest = held.split_off(held.len() - keep);
        let ready = map.text(held);
        *held = rest;
        ready
    }

    fn chunk(text: String, make: fn(String) -> AgentEvent) -> Vec<AgentEvent> {
        if text.is_empty() {
            Vec::new()
        } else {
            vec![make(text)]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worktrees::{
        add_detached_worktree, git_common_dir, hold_worktree_lock, watch_worktree_lock_waits,
    };

    fn run(dir: &Path, args: &[&str]) {
        git(dir, args).unwrap();
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        run(path, &["init", "--quiet", "--initial-branch=main"]);
        run(path, &["config", "user.email", "test@example.com"]);
        run(path, &["config", "user.name", "Test"]);
        run(path, &["config", "commit.gpgsign", "false"]);
        fs::write(path.join("tracked.txt"), "original\n").unwrap();
        fs::write(path.join("users-work.txt"), "committed\n").unwrap();
        run(path, &["add", "."]);
        run(path, &["commit", "--quiet", "-m", "init"]);
        dir
    }

    #[test]
    fn status_paths_include_renames() {
        let output = b" M a.txt\0R  new.txt\0old.txt\0?? dir/file\0";
        assert_eq!(
            status_paths(output),
            ["a.txt", "new.txt", "old.txt", "dir/file"]
        );
    }

    #[test]
    fn repository_skills_list_only_tracked_direct_children_and_ignore_invalid_headers() {
        let dir = repo();
        let skills = dir.path().join(".agents/skills");
        for (folder, text) in [
            (
                "first",
                "\u{feff}---\r\nname: Alpha\r\ndescription: First skill.\r\nallowed-tools: Bash\r\n---\r\nPrivate body.",
            ),
            ("broken", "---\nname: [\n---\nBroken body."),
            ("nested/child", "---\nname: nested\n---\nBody."),
            ("last", "# No frontmatter\nPrivate body."),
        ] {
            let path = skills.join(folder);
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("SKILL.md"), text).unwrap();
        }
        run(dir.path(), &["add", ".agents/skills"]);
        fs::create_dir(skills.join("local")).unwrap();
        fs::write(skills.join("local/SKILL.md"), "Untracked").unwrap();
        let mut prompt = Some("Declared skill.".to_owned());
        append_repository_skills(dir.path(), &mut prompt, &mut Vec::new());
        let prompt = prompt.unwrap();
        assert!(prompt.starts_with("Declared skill.\n\n"));
        assert!(prompt.contains("Alpha") && prompt.contains("First skill."));
        assert!(prompt.contains(".agents/skills/last/SKILL.md"));
        assert_eq!(prompt.matches("/SKILL.md").count(), 2);
        for excluded in ["Bash", "Private body", "broken", "nested", "local"] {
            assert!(!prompt.contains(excluded), "{prompt}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn repository_skills_never_follow_links_to_personal_skills() {
        use std::os::unix::fs::symlink;

        let dir = repo();
        let home = tempfile::tempdir().unwrap();
        let skill = ".agents/skills/review/SKILL.md";
        for root in [dir.path(), home.path()] {
            fs::create_dir_all(root.join(".agents/skills/review")).unwrap();
            fs::write(root.join(skill), "---\nname: personal\n---\nPrivate.").unwrap();
        }
        run(dir.path(), &["add", skill]);
        for path in [skill, ".agents/skills/review", ".agents/skills", ".agents"] {
            let target = dir.path().join(path);
            if target.is_dir() {
                fs::remove_dir(&target).unwrap();
            } else {
                fs::remove_file(&target).unwrap();
            }
            symlink(home.path().join(path), &target).unwrap();
            let mut prompt = None;
            append_repository_skills(dir.path(), &mut prompt, &mut Vec::new());
            assert_eq!(prompt, None, "{path}");
            fs::remove_file(&target).unwrap();
        }
    }

    #[test]
    fn repository_skills_bound_the_header_and_list_without_cutting_an_entry() {
        let dir = repo();
        for (name, bytes) in [
            ("oversize", 33 * 1024),
            ("review", 16 * 1024),
            ("test", 16 * 1024),
        ] {
            let folder = dir.path().join(".agents/skills").join(name);
            fs::create_dir_all(&folder).unwrap();
            let header = format!(
                "---\nname: {name}\ndescription: {}\n---\nBody.",
                "x".repeat(bytes)
            );
            fs::write(folder.join("SKILL.md"), header).unwrap();
        }
        run(dir.path(), &["add", ".agents/skills"]);
        let mut prompt = None;
        let mut warnings = Vec::new();
        append_repository_skills(dir.path(), &mut prompt, &mut warnings);
        let prompt = prompt.unwrap();
        assert!(prompt.ends_with("(`.agents/skills/review/SKILL.md`)"));
        assert!(!prompt.contains("oversize"));
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("32 KiB"));
    }

    const SKILL: &str = "skills/system/run-workflow/SKILL.md";

    fn skill_file() -> Vec<GitExcludePath> {
        vec![GitExcludePath::new(
            SKILL,
            "Antigravity writes this skill file at the start of every session.",
        )]
    }

    const SKILL_COMMENT: &str = "# Added by Bruk: Antigravity writes this skill file at the start of every session.\n# It isn't part of this repository, and Bruk deletes it when Antigravity is done with this folder.\n";

    #[test]
    fn excludes_are_added_once_with_why_and_relative_to_the_working_directory() {
        let dir = repo();
        let sub = dir.path().join("pkg");
        fs::create_dir(&sub).unwrap();
        fs::create_dir_all(dir.path().join(".git/info")).unwrap();
        fs::write(dir.path().join(".git/info/exclude"), "*.log\n/notes.txt").unwrap();
        prepare_agent_files(dir.path(), "Antigravity", &skill_file()).unwrap();
        prepare_agent_files(dir.path(), "Antigravity", &skill_file()).unwrap();
        // A module built before API 0.3 says no reason.
        add_git_excludes(&sub, "Gemini", &[GitExcludePath::new("GEMINI.md", "")]).unwrap();
        let exclude = fs::read_to_string(dir.path().join(".git/info/exclude")).unwrap();
        assert_eq!(
            exclude,
            format!(
                "*.log\n/notes.txt\n\n{SKILL_COMMENT}/{SKILL}\n\n# Added by Bruk: Gemini writes this file into the folder it works in.\n# It isn't part of this repository, and Bruk deletes it when Gemini is done with this folder.\n/pkg/GEMINI.md\n"
            )
        );

        fs::create_dir_all(dir.path().join("skills/system/run-workflow")).unwrap();
        fs::write(dir.path().join(SKILL), "x").unwrap();
        let status = git(dir.path(), &["status", "--porcelain"]).unwrap();
        assert!(status.is_empty(), "{}", String::from_utf8_lossy(&status));

        // A reason reworded in a newer module replaces the old one, and a line of the user's own
        // gets no comment.
        let reworded = [GitExcludePath::new(SKILL, "Antigravity\nwrites it.")];
        add_git_excludes(dir.path(), "Antigravity", &reworded).unwrap();
        let notes = [GitExcludePath::new(
            "notes.txt",
            "Antigravity writes notes.",
        )];
        add_git_excludes(dir.path(), "Antigravity", &notes).unwrap();
        let exclude = fs::read_to_string(dir.path().join(".git/info/exclude")).unwrap();
        assert!(
            exclude.starts_with(
                "*.log\n/notes.txt\n\n# Added by Bruk: Antigravity writes it.\n# It isn't"
            ),
            "{exclude}"
        );
        assert_eq!(exclude.matches("# Added by Bruk:").count(), 2, "{exclude}");

        for bad in ["../outside", "/abs"] {
            let file = [GitExcludePath::new(bad, "")];
            assert!(add_git_excludes(dir.path(), "Antigravity", &file).is_err());
            assert!(prepare_agent_files(dir.path(), "Antigravity", &file).is_err());
        }
    }

    #[test]
    fn entries_under_the_old_header_get_their_comment_and_the_header_goes() {
        let dir = repo();
        fs::create_dir_all(dir.path().join(".git/info")).unwrap();
        fs::write(
            dir.path().join(".git/info/exclude"),
            format!(
                "# git ls-files --others --exclude-from=.git/info/exclude\n.DS_Store\n{OLD_EXCLUDE_HEADER}\n/{SKILL}\n/pkg/{SKILL}\n/.echo/session.json\n"
            ),
        )
        .unwrap();
        prepare_agent_files(dir.path(), "Antigravity", &skill_file()).unwrap();
        prepare_agent_files(dir.path(), "Antigravity", &skill_file()).unwrap();
        let exclude = fs::read_to_string(dir.path().join(".git/info/exclude")).unwrap();
        assert_eq!(
            exclude,
            format!(
                "# git ls-files --others --exclude-from=.git/info/exclude\n.DS_Store\n{SKILL_COMMENT}/{SKILL}\n{SKILL_COMMENT}/pkg/{SKILL}\n/.echo/session.json\n"
            )
        );
    }

    #[test]
    fn a_file_the_repository_tracks_where_the_agent_writes_is_refused_with_why() {
        let dir = repo();
        fs::create_dir_all(dir.path().join("skills/system/run-workflow")).unwrap();
        fs::write(dir.path().join(SKILL), "the team's own skill\n").unwrap();
        // Staged is tracked too.
        run(dir.path(), &["add", SKILL]);
        let err = prepare_agent_files(dir.path(), "Antigravity", &skill_file()).unwrap_err();
        assert_eq!(
            err,
            format!(
                "Antigravity can't work in this folder: the repository tracks `{SKILL}`, and Antigravity would overwrite it. Antigravity writes this skill file at the start of every session. Move or rename that file to use Antigravity here."
            )
        );
        let exclude = fs::read_to_string(dir.path().join(".git/info/exclude")).unwrap_or_default();
        assert!(!exclude.contains(SKILL), "{exclude}");

        // A file of another name, or in another folder, is no reason not to start.
        let sub = dir.path().join("pkg");
        fs::create_dir(&sub).unwrap();
        prepare_agent_files(&sub, "Antigravity", &skill_file()).unwrap();
    }

    #[test]
    fn outside_git_the_agents_files_need_nothing_before_and_go_after_its_last_session() {
        let dir = tempfile::tempdir().unwrap();
        prepare_agent_files(dir.path(), "Antigravity", &skill_file()).unwrap();
        assert!(!dir.path().join(".git").exists());

        let files = Arc::new(AgentFiles::default());
        let first = files.hold(dir.path(), &skill_file());
        let second = files.hold(dir.path(), &skill_file());
        fs::create_dir_all(dir.path().join("skills/system/run-workflow")).unwrap();
        fs::write(dir.path().join(SKILL), "x").unwrap();
        fs::write(dir.path().join("skills/mine.md"), "kept").unwrap();
        drop(first);
        assert!(
            dir.path().join(SKILL).exists(),
            "another session still writes it"
        );
        drop(second);
        assert!(!dir.path().join(SKILL).exists());
        // The folders it leaves empty go too, but not those with something else in them.
        assert!(!dir.path().join("skills/system").exists());
        assert!(dir.path().join("skills/mine.md").exists());
        assert!(crate::lock(&files.0).is_empty());

        // Gone already, or never written: nothing to do.
        drop(files.hold(dir.path(), &skill_file()));
        assert!(dir.path().join("skills/mine.md").exists());
    }

    #[test]
    fn a_read_only_step_is_put_back_as_it_was() {
        let dir = repo();
        let path = dir.path();
        // Someone's uncommitted work, which the check must keep.
        fs::write(path.join("users-work.txt"), "uncommitted\n").unwrap();
        fs::write(path.join("users-new.txt"), "draft\n").unwrap();
        let baseline = snapshot(path).unwrap();

        // The agent writes anyway.
        fs::write(path.join("tracked.txt"), "changed by the agent\n").unwrap();
        fs::write(path.join("users-work.txt"), "overwritten\n").unwrap();
        fs::remove_file(path.join("users-new.txt")).unwrap();
        fs::write(path.join("created.txt"), "new\n").unwrap();
        fs::create_dir_all(path.join("skills")).unwrap();
        fs::write(path.join("skills/SKILL.md"), "known side effect\n").unwrap();

        let check = check_and_revert(&baseline, None, &["skills".to_owned()]).unwrap();
        assert_eq!(
            check.changed,
            [
                "created.txt",
                "tracked.txt",
                "users-new.txt",
                "users-work.txt"
            ]
        );
        assert_eq!(check.reverted.len(), 4, "{check:?}");
        assert_eq!((check.commits_undone, &check.head_moved), (0, &None));
        assert!(!check.is_clean());
        assert_eq!(
            check.report().unwrap(),
            "The agent changed the workspace in a read-only step (created.txt, tracked.txt, users-new.txt, users-work.txt); Bruk put the files back."
        );

        assert_eq!(
            fs::read_to_string(path.join("tracked.txt")).unwrap(),
            "original\n"
        );
        assert_eq!(
            fs::read_to_string(path.join("users-work.txt")).unwrap(),
            "uncommitted\n"
        );
        assert_eq!(
            fs::read_to_string(path.join("users-new.txt")).unwrap(),
            "draft\n"
        );
        assert!(!path.join("created.txt").exists());

        let again = check_and_revert(&baseline, None, &["skills".to_owned()]).unwrap();
        assert!(again.is_clean(), "{again:?}");
        assert_eq!(again.report(), None);
    }

    #[test]
    fn staged_new_files_are_put_back() {
        let dir = repo();
        let path = dir.path();
        let baseline = snapshot(path).unwrap();
        fs::write(path.join("staged.txt"), "x").unwrap();
        run(path, &["add", "staged.txt"]);
        let check = check_and_revert(&baseline, None, &[]).unwrap();
        assert_eq!(check.reverted, ["staged.txt"]);
        assert!(!path.join("staged.txt").exists());
        let status = git(path, &["status", "--porcelain"]).unwrap();
        assert!(status.is_empty(), "{}", String::from_utf8_lossy(&status));
    }

    fn head(dir: &Path) -> String {
        git_line(dir, &["rev-parse", "HEAD"]).unwrap()
    }

    #[test]
    fn commits_on_top_of_where_the_step_started_are_undone_and_their_files_put_back() {
        let dir = repo();
        let path = dir.path();
        // Someone's uncommitted work, staged and not, which the commits take with them.
        fs::write(path.join("users-work.txt"), "uncommitted\n").unwrap();
        fs::write(path.join("users-new.txt"), "draft\n").unwrap();
        run(path, &["add", "users-new.txt"]);
        let started = head(path);
        let status = git(path, &["status", "--porcelain"]).unwrap();
        let baseline = snapshot(path).unwrap();

        fs::write(path.join("tracked.txt"), "committed by the agent\n").unwrap();
        fs::write(path.join("made.txt"), "new\n").unwrap();
        run(path, &["add", "-A"]);
        run(path, &["commit", "--quiet", "-m", "agent"]);
        fs::remove_file(path.join("users-work.txt")).unwrap();
        run(path, &["commit", "--quiet", "-am", "again"]);

        let check = check_and_revert(&baseline, None, &[]).unwrap();
        assert_eq!(check.commits_undone, 2, "{check:?}");
        assert_eq!(check.head_moved, None);
        assert_eq!(check.changed, ["made.txt", "tracked.txt", "users-work.txt"]);
        assert_eq!(check.reverted, check.changed);
        assert_eq!(head(path), started);
        assert_eq!(
            git_line(path, &["symbolic-ref", "HEAD"]).unwrap(),
            "refs/heads/main"
        );
        assert_eq!(
            fs::read_to_string(path.join("tracked.txt")).unwrap(),
            "original\n"
        );
        assert!(!path.join("made.txt").exists());
        assert_eq!(
            fs::read_to_string(path.join("users-work.txt")).unwrap(),
            "uncommitted\n"
        );
        assert_eq!(
            fs::read_to_string(path.join("users-new.txt")).unwrap(),
            "draft\n"
        );
        // What was staged is staged again, and nothing else.
        assert_eq!(
            String::from_utf8_lossy(&git(path, &["status", "--porcelain"]).unwrap()),
            String::from_utf8_lossy(&status)
        );
        assert_eq!(
            check.report().unwrap(),
            "The agent changed the workspace in a read-only step (made.txt, tracked.txt, users-work.txt) and made 2 commits; Bruk undid them and put the files back."
        );
        assert!(check_and_revert(&baseline, None, &[]).unwrap().is_clean());
    }

    #[test]
    fn another_branch_checked_out_or_history_rewritten_is_described_and_left_as_it_is() {
        let dir = repo();
        let path = dir.path();
        let started = head(path);
        let baseline = snapshot(path).unwrap();
        run(path, &["checkout", "--quiet", "-b", "other"]);
        fs::write(path.join("tracked.txt"), "on the other branch\n").unwrap();
        let check = check_and_revert(&baseline, None, &[]).unwrap();
        assert_eq!(check.commits_undone, 0);
        assert_eq!(
            check.head_moved.as_deref(),
            Some("checked out `other` in place of `main`")
        );
        // The files are put back all the same; the branch stays.
        assert_eq!(check.reverted, ["tracked.txt"]);
        assert_eq!(
            git_line(path, &["symbolic-ref", "HEAD"]).unwrap(),
            "refs/heads/other"
        );
        assert_eq!(
            check.report().unwrap(),
            "The agent changed the workspace in a read-only step (tracked.txt); it also checked out `other` in place of `main`, which Bruk left as it is."
        );

        run(path, &["checkout", "--quiet", "main"]);
        run(path, &["commit", "--quiet", "--amend", "-m", "rewritten"]);
        let rewritten = head(path);
        let check = check_and_revert(&baseline, None, &[]).unwrap();
        assert_eq!(
            check.head_moved,
            Some(format!(
                "moved `main` from {} to {}, rewriting its history",
                &started[..7],
                &rewritten[..7]
            ))
        );
        assert_eq!(head(path), rewritten);
        assert!(check.changed.is_empty());
        assert!(
            check
                .report()
                .unwrap()
                .starts_with("The agent moved `main` from")
        );

        // A detached HEAD that moved on stays a detached HEAD.
        run(path, &["checkout", "--quiet", "--detach", &started]);
        let baseline = snapshot(path).unwrap();
        run(path, &["checkout", "--quiet", "main"]);
        let check = check_and_revert(&baseline, None, &[]).unwrap();
        assert_eq!(
            check.head_moved,
            Some(format!(
                "checked out `main` in place of commit {}",
                &started[..7]
            ))
        );
    }

    #[test]
    fn commits_on_a_detached_head_are_undone_too() {
        let dir = repo();
        let path = dir.path();
        let started = head(path);
        run(path, &["checkout", "--quiet", "--detach"]);
        let baseline = snapshot(path).unwrap();
        fs::write(path.join("tracked.txt"), "committed by the agent\n").unwrap();
        run(path, &["commit", "--quiet", "-am", "agent"]);
        let check = check_and_revert(&baseline, None, &[]).unwrap();
        assert_eq!((check.commits_undone, &check.head_moved), (1, &None));
        assert_eq!(head(path), started);
        assert_eq!(
            fs::read_to_string(path.join("tracked.txt")).unwrap(),
            "original\n"
        );
    }

    #[test]
    fn files_the_tool_calls_named_are_put_back_even_when_ignored_or_outside_the_repository() {
        use factory_module_api::agent::{ToolCall, ToolCallUpdate, ToolKind};

        let dir = repo();
        let path = dir.path();
        fs::write(path.join(".gitignore"), "deps/\n").unwrap();
        run(path, &["add", ".gitignore"]);
        run(path, &["commit", "--quiet", "-m", "ignore deps"]);
        fs::create_dir_all(path.join("deps")).unwrap();
        fs::write(path.join("deps/lib.js"), "lib\n").unwrap();
        fs::write(path.join("deps/late.js"), "before\n").unwrap();
        let outside = tempfile::tempdir().unwrap();
        let elsewhere = outside.path().join("notes.txt");
        fs::write(&elsewhere, "mine\n").unwrap();
        let baseline = snapshot(path).unwrap();

        let mut named = NamedFiles::new(&path.join("deps"));
        // Named as the working directory has them, before the agent writes.
        named.note_event(&AgentEvent::ToolCallStarted(
            ToolCall::new("t1", "Read lib.js", ToolKind::Read)
                .with_location(FileLocation::new("lib.js"))
                .with_location(FileLocation::new(".")),
        ));
        named.note_event(&AgentEvent::ToolCallUpdated(
            ToolCallUpdate::new("t1").with_location(FileLocation::new(&elsewhere)),
        ));
        named.note_request(
            &PermissionRequest::new("t2", "Write made.js", ToolKind::Edit)
                .with_diff(FileDiff::new(path.join("deps/../deps/made.js"), "x")),
        );
        named.note_event(&AgentEvent::ToolCallStarted(
            ToolCall::new("t3", "Edit README", ToolKind::Edit)
                .with_location(FileLocation::new(path.join("tracked.txt"))),
        ));

        fs::write(path.join("deps/lib.js"), "changed\n").unwrap();
        fs::write(&elsewhere, "overwritten\n").unwrap();
        fs::write(path.join("deps/made.js"), "x").unwrap();
        fs::write(path.join("tracked.txt"), "changed\n").unwrap();
        // Written before the call naming it reached Bruk, whose diff says what it was.
        fs::write(path.join("deps/late.js"), "after\n").unwrap();
        named.note_event(&AgentEvent::ToolCallStarted(
            ToolCall::new("t4", "Edit late.js", ToolKind::Edit)
                .with_diff(FileDiff::new("late.js", "after\n").with_old_text("before\n")),
        ));
        // Nothing names this one, so it isn't checked.
        fs::write(path.join("deps/unnamed.js"), "x").unwrap();

        let check = check_and_revert(&baseline, Some(&named), &[]).unwrap();
        let shown_elsewhere = fs::canonicalize(&elsewhere).unwrap().display().to_string();
        let mut expected = vec![
            "tracked.txt".to_owned(),
            shown_elsewhere,
            "deps/late.js".to_owned(),
            "deps/lib.js".to_owned(),
            "deps/made.js".to_owned(),
        ];
        expected[1..].sort();
        assert_eq!(check.changed, expected);
        assert_eq!(check.reverted, check.changed);
        assert_eq!(
            fs::read_to_string(path.join("deps/lib.js")).unwrap(),
            "lib\n"
        );
        assert_eq!(
            fs::read_to_string(path.join("deps/late.js")).unwrap(),
            "before\n"
        );
        assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "mine\n");
        assert!(!path.join("deps/made.js").exists());
        assert!(path.join("deps/unnamed.js").exists());
        assert_eq!(
            fs::read_to_string(path.join("tracked.txt")).unwrap(),
            "original\n"
        );
        assert!(
            check_and_revert(&baseline, Some(&named), &[])
                .unwrap()
                .is_clean()
        );
    }

    #[test]
    fn named_files_past_the_budget_or_too_large_to_keep_are_only_told_apart() {
        let dir = tempfile::tempdir().unwrap();
        let mut named = NamedFiles::new(dir.path());
        named.kept = NAMED_CONTENT_BUDGET - 2;
        fs::write(dir.path().join("over.txt"), "three").unwrap();
        fs::write(
            dir.path().join("large.bin"),
            vec![0_u8; KEPT_CONTENT_LIMIT + 1],
        )
        .unwrap();
        named.note(
            &[
                FileLocation::new("over.txt"),
                FileLocation::new("large.bin"),
            ],
            &[],
        );
        let over = resolved(&dir.path().join("over.txt"));
        let large = resolved(&dir.path().join("large.bin"));
        assert!(matches!(named.files[&over], Kept::Hash(_)));
        assert!(matches!(named.files[&large], Kept::Large { .. }));
        assert!(named.files[&large].same_as(&Kept::of_named(&large, KEPT_CONTENT_LIMIT).unwrap()));
        fs::write(&over, "changed").unwrap();
        fs::write(&large, "now small").unwrap();
        assert!(!named.files[&large].same_as(&Kept::of_named(&large, KEPT_CONTENT_LIMIT).unwrap()));
        assert!(revert_named(&over, &named.files[&over]).is_err());
        assert!(revert_named(&large, &named.files[&large]).is_err());
    }

    fn worktrees(repo: &Path) -> usize {
        String::from_utf8_lossy(&git(repo, &["worktree", "list", "--porcelain"]).unwrap())
            .lines()
            .filter(|line| line.starts_with("worktree "))
            .count()
    }

    /// A folder for a test's throwaway copies, as a host has, out of the way of other tests'.
    fn copies() -> (tempfile::TempDir, CopiesDir) {
        let place = tempfile::tempdir().unwrap();
        let copies = CopiesDir::new(place.path());
        (place, copies)
    }

    #[test]
    fn a_throwaway_copy_has_the_uncommitted_work_but_not_ignored_files_and_goes_when_dropped() {
        let dir = repo();
        let path = dir.path();
        fs::write(path.join(".gitignore"), "deps/\n").unwrap();
        fs::create_dir_all(path.join("pkg")).unwrap();
        fs::write(path.join("pkg/a.txt"), "a\n").unwrap();
        run(path, &["add", "."]);
        run(path, &["commit", "--quiet", "-m", "more"]);
        // Someone's uncommitted work, and dependencies git ignores.
        fs::write(path.join("tracked.txt"), "changed\n").unwrap();
        fs::remove_file(path.join("users-work.txt")).unwrap();
        fs::create_dir_all(path.join("new")).unwrap();
        fs::write(path.join("new/draft.txt"), "draft\n").unwrap();
        fs::write(path.join("staged.txt"), "staged\n").unwrap();
        run(path, &["add", "staged.txt"]);
        fs::create_dir_all(path.join("deps")).unwrap();
        fs::write(path.join("deps/lib.js"), "lib\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("tracked.txt", path.join("link")).unwrap();
        let status = git(path, &["status", "--porcelain"]).unwrap();

        let (_place, copies) = copies();
        let copy = copies.copy(&path.join("pkg"), Some("helper-1")).unwrap();
        let root = copy.working_dir().parent().unwrap().to_path_buf();
        assert_eq!(copy.working_dir().file_name().unwrap(), "pkg");
        assert!(
            root.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("helper-1-"),
            "{}",
            root.display()
        );
        assert_eq!(
            fs::read_to_string(root.join("tracked.txt")).unwrap(),
            "changed\n"
        );
        assert!(!root.join("users-work.txt").exists());
        assert_eq!(
            fs::read_to_string(root.join("new/draft.txt")).unwrap(),
            "draft\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("staged.txt")).unwrap(),
            "staged\n"
        );
        assert_eq!(
            fs::read_to_string(copy.working_dir().join("a.txt")).unwrap(),
            "a\n"
        );
        assert!(!root.join("deps").exists());
        #[cfg(unix)]
        assert_eq!(
            fs::read_link(root.join("link")).unwrap(),
            Path::new("tracked.txt")
        );
        assert_eq!(worktrees(path), 2);

        // What's done in the copy stays there, and copying changed nothing here.
        fs::write(root.join("tracked.txt"), "written in the copy\n").unwrap();
        fs::write(copy.working_dir().join("made.txt"), "x").unwrap();
        assert_eq!(
            fs::read_to_string(path.join("tracked.txt")).unwrap(),
            "changed\n"
        );
        assert!(!path.join("pkg/made.txt").exists());
        assert_eq!(git(path, &["status", "--porcelain"]).unwrap(), status);

        drop(copy);
        assert!(!root.exists());
        assert_eq!(worktrees(path), 1);
        assert_eq!(git(path, &["status", "--porcelain"]).unwrap(), status);
    }

    #[test]
    fn a_throwaway_copy_has_each_checked_out_submodule_with_its_changes() {
        let dir = repo();
        let path = dir.path();
        // A repository to have as a submodule, twice.
        let origin = tempfile::tempdir().unwrap();
        run(origin.path(), &["init", "--quiet", "--initial-branch=main"]);
        run(origin.path(), &["config", "user.email", "test@example.com"]);
        run(origin.path(), &["config", "user.name", "Test"]);
        run(origin.path(), &["config", "commit.gpgsign", "false"]);
        fs::write(origin.path().join("lib.rs"), "committed\n").unwrap();
        run(origin.path(), &["add", "."]);
        run(origin.path(), &["commit", "--quiet", "-m", "lib"]);
        let origin_arg = origin.path().to_string_lossy().into_owned();
        for at in ["vendor/lib", "vendor/other"] {
            run(
                path,
                &[
                    "-c",
                    "protocol.file.allow=always",
                    "submodule",
                    "add",
                    "--quiet",
                    &origin_arg,
                    at,
                ],
            );
        }
        run(path, &["commit", "--quiet", "-m", "add submodules"]);
        // One isn't checked out, and the other has someone's changes in it.
        run(
            path,
            &["submodule", "deinit", "--quiet", "-f", "vendor/other"],
        );
        let sub = path.join("vendor/lib");
        fs::write(sub.join("lib.rs"), "changed\n").unwrap();
        fs::write(sub.join("new.rs"), "new\n").unwrap();

        let (_place, copies) = copies();
        let copy = copies.copy(path, None).unwrap();
        let root = copy.working_dir().to_path_buf();
        // Named after the repository's folder, in characters safe anywhere.
        let repo_name: String = path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        assert!(
            root.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(&format!("{repo_name}-")),
            "{}",
            root.display()
        );
        assert_eq!(
            fs::read_to_string(root.join("vendor/lib/lib.rs")).unwrap(),
            "changed\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("vendor/lib/new.rs")).unwrap(),
            "new\n"
        );
        // A worktree of the submodule, at the commit checked out there.
        assert_eq!(
            git_line(&root.join("vendor/lib"), &["rev-parse", "HEAD"]).unwrap(),
            git_line(&sub, &["rev-parse", "HEAD"]).unwrap()
        );
        assert_eq!(worktrees(&sub), 2);
        // The one that isn't checked out is the empty folder git leaves for it.
        assert_eq!(fs::read_dir(root.join("vendor/other")).unwrap().count(), 0);
        // What's done in the copy stays there.
        fs::write(root.join("vendor/lib/lib.rs"), "written in the copy\n").unwrap();
        assert_eq!(fs::read_to_string(sub.join("lib.rs")).unwrap(), "changed\n");

        drop(copy);
        assert!(!root.exists());
        assert_eq!(worktrees(path), 1);
        assert_eq!(worktrees(&sub), 1);
    }

    /// A host's folder of copies as one that has ended left it: its lock held by nobody, and old
    /// enough at `now`, with a copy whose worktree is in its record. Returns the copy.
    fn left_over_folder(copies: &Path, repo: &Path, name: &str, now: SystemTime) -> PathBuf {
        let folder = copies.join(name);
        fs::create_dir_all(&folder).unwrap();
        fs::File::create(folder.join(LOCK_FILE))
            .unwrap()
            .set_modified(now - SWEEP_MIN_AGE * 2)
            .unwrap();
        let copy = folder.join("repo-12345678");
        let head = git_line(repo, &["rev-parse", "HEAD"]).unwrap();
        add_detached_worktree(repo, &copy, &head).unwrap();
        let entry = worktree_entry(&copy).unwrap();
        fs::write(
            folder.join(format!("repo-12345678.{RECORD_EXTENSION}")),
            format!("{}\n", entry.display()),
        )
        .unwrap();
        copy
    }

    #[test]
    #[cfg(unix)]
    fn a_profile_cannot_create_or_sweep_copies_through_an_alias_to_another() {
        use std::os::unix::fs::symlink;

        let place = tempfile::TempDir::new().unwrap();
        let active = place.path().join("active");
        let other = place.path().join("other");
        fs::create_dir(&active).unwrap();
        fs::create_dir(&other).unwrap();
        let repo = repo();
        let now = factory_types::system_time_now();
        let left = left_over_folder(&other, repo.path(), "ended", now);
        symlink(&other, active.join("copies")).unwrap();
        let copies = CopiesDir::new(active.join("copies"));
        assert!(copies.own().is_err());
        assert_eq!(copies.sweep(now), 0);
        assert!(left.exists());
        assert_eq!(CopiesDir::new(other).sweep(now), 1);
        assert!(!left.exists());
    }

    #[test]
    fn a_sweep_removes_what_processes_that_have_ended_left_and_nothing_else() {
        let dir = repo();
        let path = dir.path();
        let (place, copies) = copies();
        // The sweep's time, which nothing made from here on is older than.
        let now = factory_types::system_time_now();
        // This host's copy: its folder is locked, however old.
        let live = copies.copy(path, Some("live")).unwrap();
        fs::File::options()
            .write(true)
            .open(live.folders._own.path.join(LOCK_FILE))
            .unwrap()
            .set_modified(now - SWEEP_MIN_AGE * 2)
            .unwrap();
        // Another host's in the same place and process, still running: locked too.
        let other = CopiesDir::new(place.path());
        let other_live = other.copy(path, Some("other")).unwrap();
        fs::File::options()
            .write(true)
            .open(other_live.folders._own.path.join(LOCK_FILE))
            .unwrap()
            .set_modified(now - SWEEP_MIN_AGE * 2)
            .unwrap();
        // What a host that has ended left.
        let left = left_over_folder(place.path(), path, "999-ended", now);
        // A host's folder being made right now, before its lock is held.
        let fresh = place.path().join("998-starting");
        fs::create_dir(&fresh).unwrap();
        fs::File::create(fresh.join(LOCK_FILE)).unwrap();
        assert_eq!(worktrees(path), 4);

        assert_eq!(copies.sweep(now), 1);
        assert!(!left.exists());
        assert!(!place.path().join("999-ended").exists());
        assert!(live.working_dir().exists());
        assert!(other_live.working_dir().exists());
        assert!(fresh.exists());
        assert_eq!(worktrees(path), 3);
        drop(live);
        drop(other_live);
        assert_eq!(worktrees(path), 1);
    }

    #[test]
    fn a_sweep_of_the_old_folder_removes_its_copies_and_only_their_worktrees_entries() {
        let dir = repo();
        let path = dir.path();
        let old = tempfile::tempdir().unwrap();
        let head = git_line(path, &["rev-parse", "HEAD"]).unwrap();
        let copy = old.path().join("helper-1-12345678");
        add_detached_worktree(path, &copy, &head).unwrap();
        // Someone's own worktree: a record naming it doesn't get it removed.
        let elsewhere = tempfile::tempdir().unwrap();
        let theirs = elsewhere.path().join("mine");
        add_detached_worktree(path, &theirs, &head).unwrap();
        let entry = worktree_entry(&theirs).unwrap();
        fs::write(
            old.path()
                .join(format!("helper-1-12345678.{RECORD_EXTENSION}")),
            format!("{}\n", entry.display()),
        )
        .unwrap();
        assert_eq!(worktrees(path), 3);

        assert_eq!(sweep_copies_in(old.path()), 1);
        assert!(!copy.exists());
        assert!(entry.exists());
        assert!(theirs.exists());
        assert_eq!(worktrees(path), 2);
    }

    #[test]
    fn copies_still_there_as_the_host_shuts_down_are_removed_within_the_wait() {
        let dir = repo();
        let (_place, copies) = copies();
        let live = LiveCopies::default();
        let first = copies.copy(dir.path(), Some("one")).unwrap();
        let second = copies.copy(dir.path(), Some("two")).unwrap();
        live.add(&first);
        live.add(&second);
        assert_eq!(worktrees(dir.path()), 3);

        assert_eq!(live.remove_all(Duration::from_secs(10)), (2, 0));
        assert!(!first.working_dir().exists());
        assert!(!second.working_dir().exists());
        assert_eq!(worktrees(dir.path()), 1);
        // Dropped afterwards, they have nothing left to remove.
        drop(first);
        drop(second);
        assert_eq!(live.remove_all(Duration::from_secs(10)), (0, 0));
    }

    #[test]
    fn paths_in_a_copy_read_as_the_working_directorys_and_the_tasks_as_the_copys() {
        let dir = repo();
        let path = dir.path();
        let (_place, copies) = copies();
        let copy = copies.copy(path, Some("helper-1")).unwrap();
        let copied = copy.working_dir().display().to_string();
        let original = path.display().to_string();
        assert_eq!(
            copy.shown()
                .text(&format!("Read {copied}/tracked.txt, then {copied}.")),
            format!("Read {original}/tracked.txt, then {original}.")
        );
        assert_eq!(
            copy.copied()
                .text(&format!("Look at {original}/tracked.txt")),
            format!("Look at {copied}/tracked.txt")
        );
        // A longer name that starts the same is another folder.
        let other = format!("{original}-other/x and /x{original}");
        assert_eq!(copy.copied().text(&other), other);
    }

    #[test]
    fn a_path_split_across_chunks_is_still_rewritten() {
        let map = PathMap::new([(PathBuf::from("/tmp/copy-1"), PathBuf::from("/work/repo"))]);
        let mut paths = EventPaths::new(map);
        let mut events = Vec::new();
        for chunk in ["Look at /tmp/co", "py-1/src/a.rs", " now"] {
            events.extend(paths.push(AgentEvent::message(chunk)));
        }
        events.extend(paths.push(AgentEvent::MessageBoundary));
        let text: String = events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::MessageChunk { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "Look at /work/repo/src/a.rs now");
        assert_eq!(events.last(), Some(&AgentEvent::MessageBoundary));

        // A tool call's title, input and locations, after the reply held back so far.
        use factory_module_api::agent::{FileLocation, ToolCall, ToolKind};
        let held = paths.push(AgentEvent::message("Reading /tmp/co"));
        assert_eq!(held, [AgentEvent::message("Reading ")]);
        let call = ToolCall::new("t1", "Read /tmp/copy-1/src/a.rs", ToolKind::Read)
            .with_raw_input(serde_json::json!({ "path": "/tmp/copy-1/src/a.rs" }))
            .with_location(FileLocation::new("/tmp/copy-1/src/a.rs"));
        let out = paths.push(AgentEvent::ToolCallStarted(call));
        assert_eq!(out[0], AgentEvent::message("/tmp/co"));
        let AgentEvent::ToolCallStarted(call) = &out[1] else {
            panic!("{out:?}");
        };
        assert_eq!(call.title, "Read /work/repo/src/a.rs");
        assert_eq!(
            call.raw_input,
            Some(serde_json::json!({ "path": "/work/repo/src/a.rs" }))
        );
        assert_eq!(call.locations[0].path, Path::new("/work/repo/src/a.rs"));

        // What's held back at the end comes out as it was.
        assert_eq!(
            paths.push(AgentEvent::thought("in /tmp/copy")),
            [AgentEvent::thought("in ")]
        );
        assert_eq!(paths.flush(), [AgentEvent::thought("/tmp/copy")]);
    }

    #[test]
    fn a_repository_without_a_commit_has_no_throwaway_copy() {
        let dir = tempfile::tempdir().unwrap();
        run(dir.path(), &["init", "--quiet"]);
        let (_place, copies) = copies();
        let err = copies.copy(dir.path(), Some("helper-1")).unwrap_err();
        assert!(err.contains("no commit yet"), "{err}");
        assert!(
            copies
                .copy(tempfile::tempdir().unwrap().path(), Some("helper-1"))
                .is_err()
        );
    }

    // ---- The repository's worktree lock (BRUK-190) -------------------------------------------

    /// Longer than anything here takes, so that what never happens fails a test rather than hangs
    /// it.
    const LIMIT: Duration = Duration::from_secs(30);

    /// Runs `f` on a thread of its own; what it returns comes on the receiver.
    fn in_background<T: Send + 'static>(
        f: impl FnOnce() -> T + Send + 'static,
    ) -> mpsc::Receiver<T> {
        let (done, outcome) = mpsc::channel();
        thread::spawn(move || {
            let _ = done.send(f());
        });
        outcome
    }

    #[test]
    fn copies_wait_for_their_repositorys_lock_across_hosts_and_linked_worktrees() {
        let dir = repo();
        let path = dir.path().to_path_buf();
        let elsewhere = tempfile::tempdir().unwrap();
        let linked = elsewhere.path().join("linked");
        add_detached_worktree(&path, &linked, "HEAD").unwrap();
        let common = git_common_dir(&path).unwrap();
        let waits = watch_worktree_lock_waits();

        // Held as the linked worktree names it, while two hosts copy the main checkout and the
        // linked worktree.
        let held = hold_worktree_lock(&git_common_dir(&linked).unwrap());
        let (_first_place, first_host) = copies();
        let (_second_place, second_host) = copies();
        let first = {
            let path = path.clone();
            in_background(move || first_host.copy(&path, Some("one")))
        };
        let second = in_background(move || second_host.copy(&linked, Some("two")));
        assert!(waits.wait_for(&common, LIMIT), "a copy never waited");
        assert!(waits.wait_for(&common, LIMIT), "a copy never waited");
        assert!(first.try_recv().is_err() && second.try_recv().is_err());
        held.release();
        let first = first.recv_timeout(LIMIT).unwrap().unwrap();
        let second = second.recv_timeout(LIMIT).unwrap().unwrap();
        assert_eq!(worktrees(&path), 4);

        // Going, a copy's worktree's entry waits too, though its folder goes at once.
        let held = hold_worktree_lock(&common);
        let root = first.root().to_path_buf();
        let entry = worktree_entry(&root).unwrap();
        let gone = in_background(move || drop(first));
        assert!(
            waits.wait_for(&common, LIMIT),
            "removing the copy never waited"
        );
        assert!(gone.try_recv().is_err());
        assert!(entry.exists());
        held.release();
        gone.recv_timeout(LIMIT).unwrap();
        assert!(!root.exists());
        assert!(!entry.exists());
        drop(second);
        assert_eq!(worktrees(&path), 2);
    }

    #[test]
    fn a_sweep_finds_the_lock_of_a_copy_that_is_gone_from_a_record_that_isnt_normal() {
        let dir = repo();
        let path = dir.path().to_path_buf();
        let common = git_common_dir(&path).unwrap();
        let (place, copies) = copies();
        let now = factory_types::system_time_now();
        let copy = left_over_folder(place.path(), &path, "999-ended", now);
        let entry = worktree_entry(&copy).unwrap();
        // Only the record is left, naming the entry the long way round.
        fs::remove_dir_all(&copy).unwrap();
        let name = entry.file_name().unwrap().to_string_lossy().into_owned();
        let roundabout = format!(
            "  {}/../worktrees/./{name}  ",
            entry.parent().unwrap().display()
        );
        fs::write(
            place
                .path()
                .join(format!("999-ended/{name}.{RECORD_EXTENSION}")),
            format!("{roundabout}\n"),
        )
        .unwrap();
        assert_eq!(
            entry_common_dir(&lexically_normal(Path::new(roundabout.trim()))),
            Some(common.clone())
        );
        assert_eq!(worktrees(&path), 2);

        let waits = watch_worktree_lock_waits();
        let held = hold_worktree_lock(&common);
        let sweep = in_background(move || copies.sweep(now));
        assert!(waits.wait_for(&common, LIMIT), "the sweep never waited");
        assert!(sweep.try_recv().is_err());
        assert!(entry.exists());
        held.release();
        assert_eq!(sweep.recv_timeout(LIMIT).unwrap(), 1);
        assert!(!entry.exists());
        assert_eq!(worktrees(&path), 1);
    }

    #[test]
    fn a_copy_that_fails_at_a_submodule_is_removed_without_waiting_on_itself() {
        let dir = repo();
        let path = dir.path().to_path_buf();
        let origin = tempfile::tempdir().unwrap();
        run(origin.path(), &["init", "--quiet", "--initial-branch=main"]);
        run(origin.path(), &["config", "user.email", "test@example.com"]);
        run(origin.path(), &["config", "user.name", "Test"]);
        run(origin.path(), &["config", "commit.gpgsign", "false"]);
        fs::write(origin.path().join("lib.rs"), "committed\n").unwrap();
        fs::write(origin.path().join(".gitattributes"), "*.rs filter=broken\n").unwrap();
        run(origin.path(), &["add", "."]);
        run(origin.path(), &["commit", "--quiet", "-m", "lib"]);
        run(
            &path,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "--quiet",
                &origin.path().to_string_lossy(),
                "vendor/lib",
            ],
        );
        run(&path, &["commit", "--quiet", "-m", "add submodule"]);
        let sub = path.join("vendor/lib");
        let (place, copies) = copies();
        let copies = Arc::new(copies);
        let copy = |copies: &Arc<CopiesDir>| {
            let (copies, path) = (Arc::clone(copies), path.clone());
            in_background(move || copies.copy(&path, Some("broken")).map(drop))
                .recv_timeout(LIMIT)
                .expect("the copy never ended: did it wait on itself?")
        };

        // Its checkout fails, as a Git LFS download can.
        run(&sub, &["config", "filter.broken.clean", "cat"]);
        run(&sub, &["config", "filter.broken.smudge", "false"]);
        run(&sub, &["config", "filter.broken.required", "true"]);
        let err = copy(&copies).unwrap_err();
        assert!(err.contains("couldn't copy submodule vendor/lib"), "{err}");
        assert_eq!(worktrees(&path), 1);
        assert_eq!(worktrees(&sub), 1);

        // Git can't register it at all.
        run(&sub, &["config", "--unset", "filter.broken.required"]);
        let sub_worktrees = git_common_dir(&sub).unwrap().join("worktrees");
        let _ = fs::remove_dir_all(&sub_worktrees);
        fs::write(&sub_worktrees, "in the way").unwrap();
        let err = copy(&copies).unwrap_err();
        assert!(err.contains("couldn't copy submodule vendor/lib"), "{err}");
        assert_eq!(worktrees(&path), 1);

        // Nothing of either is left in the host's folder but its lock.
        let own = copies.own().unwrap();
        let left: Vec<_> = fs::read_dir(&own.path)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .filter(|name| name != LOCK_FILE)
            .collect();
        assert!(left.is_empty(), "{left:?}");
        drop(place);
    }

    #[test]
    fn many_copies_of_one_repository_made_at_once_while_others_go_all_succeed() {
        let dir = repo();
        let path = dir.path().to_path_buf();
        let (_place, first_host) = copies();
        let (_other_place, other_host) = copies();
        let copies = Arc::new(first_host);
        let other_host = Arc::new(other_host);
        let going: Vec<ThrowawayCopy> = (0..8)
            .map(|n| copies.copy(&path, Some(&format!("going-{n}"))).unwrap())
            .collect();
        const MADE: usize = 16;
        let start = Arc::new(std::sync::Barrier::new(going.len() + MADE));
        let removals: Vec<_> = going
            .into_iter()
            .map(|copy| {
                let start = Arc::clone(&start);
                thread::spawn(move || {
                    start.wait();
                    drop(copy);
                })
            })
            .collect();
        let made: Vec<_> = (0..MADE)
            .map(|n| {
                let start = Arc::clone(&start);
                // Half of them by another host.
                let host = Arc::clone(if n % 2 == 0 { &copies } else { &other_host });
                let path = path.clone();
                thread::spawn(move || {
                    start.wait();
                    host.copy(&path, Some(&format!("made-{n}")))
                })
            })
            .collect();
        for removal in removals {
            removal.join().unwrap();
        }
        let made: Vec<ThrowawayCopy> = made
            .into_iter()
            .map(|copy| copy.join().unwrap().unwrap_or_else(|err| panic!("{err}")))
            .collect();
        assert_eq!(worktrees(&path), MADE + 1);
        for copy in &made {
            assert_eq!(
                fs::read_to_string(copy.working_dir().join("tracked.txt")).unwrap(),
                "original\n"
            );
        }
        drop(made);
        assert_eq!(worktrees(&path), 1);
    }

    #[test]
    fn outside_a_repository_there_is_nothing_to_check_against() {
        let dir = tempfile::tempdir().unwrap();
        assert!(snapshot(dir.path()).is_err());
    }
}
