//! What the host does to a session's workspace: hides the files an agent leaves there from git,
//! checks a read-only step's workspace afterwards for agents that don't enforce read-only
//! themselves, putting back what they changed, and makes the throwaway copies that read-only
//! subagents on those agents work in instead (BRUK-122).

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Component, Path, PathBuf},
    time::Duration,
};

use factory_module_api::agent::AgentEvent;
use factory_types::ChildCommand;
use serde_json::Value;
use sha2::{Digest, Sha256};

const GIT_TIMEOUT: Duration = Duration::from_secs(30);

/// Files up to this size are kept in memory when a read-only step starts, so the host can put
/// back what the agent changed even in files that already had uncommitted changes.
const KEPT_CONTENT_LIMIT: usize = 1024 * 1024;

const EXCLUDE_HEADER: &str = "# Files Bruk's agent modules write into worktrees";

/// The folder of the system's temporary one that throwaway copies go in.
const COPIES_DIR: &str = "bruk-subagent-copies";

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

/// Adds `paths` (relative to `working_dir`) to the repository's `info/exclude`, so what an agent
/// writes there stays out of diffs and commits. Paths already listed aren't added again.
pub(crate) fn add_git_excludes(working_dir: &Path, paths: &[String]) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }
    let paths = paths
        .iter()
        .map(|path| checked_relative(path))
        .collect::<Result<Vec<_>, _>>()?;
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
    let listed: Vec<&str> = existing.lines().map(str::trim).collect();
    let missing: Vec<String> = paths
        .iter()
        .map(|path| format!("/{prefix}{path}"))
        .filter(|entry| !listed.contains(&entry.as_str()))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let has_header = listed.contains(&EXCLUDE_HEADER);
    let mut text = existing;
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    if !has_header {
        text.push_str(EXCLUDE_HEADER);
        text.push('\n');
    }
    for entry in missing {
        text.push_str(&entry);
        text.push('\n');
    }
    if let Some(parent) = exclude.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("couldn't create {}: {err}", parent.display()))?;
    }
    fs::write(&exclude, text).map_err(|err| format!("couldn't write {}: {err}", exclude.display()))
}

/// What a file looked like when a read-only step started.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Kept {
    Content(Vec<u8>),
    /// Too large to keep: only its hash, to tell whether it changed.
    Hash([u8; 32]),
    /// Deleted in the working tree.
    Missing,
}

impl Kept {
    fn of(path: &Path) -> Result<Self, String> {
        match fs::read(path) {
            Ok(bytes) if bytes.len() <= KEPT_CONTENT_LIMIT => Ok(Self::Content(bytes)),
            Ok(bytes) => Ok(Self::Hash(Sha256::digest(&bytes).into())),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::Missing),
            // A folder (a submodule, say) or something unreadable: compare it by nothing.
            Err(_) if path.is_dir() => Ok(Self::Hash([0; 32])),
            Err(err) => Err(format!("couldn't read {}: {err}", path.display())),
        }
    }

    fn same_as(&self, other: &Kept) -> bool {
        match (self, other) {
            (Self::Content(a), Self::Content(b)) => a == b,
            (Self::Missing, Self::Missing) => true,
            (Self::Hash(a), Self::Hash(b)) => a == b,
            (Self::Content(bytes), Self::Hash(hash)) | (Self::Hash(hash), Self::Content(bytes)) => {
                <[u8; 32]>::from(Sha256::digest(bytes)) == *hash
            }
            _ => false,
        }
    }
}

/// The repository's uncommitted state when a read-only step started.
#[derive(Debug, Clone)]
pub(crate) struct WorkspaceSnapshot {
    top: PathBuf,
    /// The working directory, relative to `top` (`""` or `"sub/dir/"`).
    prefix: String,
    head: Option<String>,
    /// Every path `git status` reported, relative to `top`.
    dirty: BTreeMap<String, Kept>,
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
pub(crate) fn snapshot(working_dir: &Path) -> Result<WorkspaceSnapshot, String> {
    let top = PathBuf::from(git_line(working_dir, &["rev-parse", "--show-toplevel"])?);
    let prefix = git_line(working_dir, &["rev-parse", "--show-prefix"])?;
    let head = git_line(&top, &["rev-parse", "--verify", "--quiet", "HEAD"]).ok();
    let status = git(
        &top,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )?;
    let mut dirty = BTreeMap::new();
    for path in status_paths(&status) {
        let kept = Kept::of(&top.join(&path))?;
        dirty.insert(path, kept);
    }
    Ok(WorkspaceSnapshot {
        top,
        prefix,
        head,
        dirty,
    })
}

/// The outcome of checking a read-only step's workspace.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReadOnlyCheck {
    /// Files the step changed, created or deleted, relative to the repository root.
    pub changed: Vec<String>,
    /// Of those, the ones put back as they were.
    pub reverted: Vec<String>,
    /// Of those, the ones Bruk couldn't put back, with why.
    pub not_reverted: Vec<(String, String)>,
    /// The step made commits (or moved `HEAD`), which Bruk doesn't undo.
    pub head_moved: bool,
    /// Bruk couldn't check the workspace at all (`git` failed), so the step can't be trusted.
    pub error: Option<String>,
}

impl ReadOnlyCheck {
    /// The step left the workspace as it found it.
    pub fn is_clean(&self) -> bool {
        self.changed.is_empty() && !self.head_moved && self.error.is_none()
    }
}

/// Compares the workspace with `baseline` and puts back every file the step changed. Paths
/// under `ignored` (relative to the working directory: what the agent is known to write, such as
/// its skill files) don't count.
pub(crate) fn check_and_revert(
    baseline: &WorkspaceSnapshot,
    ignored: &[String],
) -> Result<ReadOnlyCheck, String> {
    let top = &baseline.top;
    let head = git_line(top, &["rev-parse", "--verify", "--quiet", "HEAD"]).ok();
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

    let mut check = ReadOnlyCheck {
        head_moved: head != baseline.head,
        ..ReadOnlyCheck::default()
    };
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
    Ok(check)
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
        Some(Kept::Hash(_)) => Err(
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

/// A throwaway copy of a working directory, for a read-only subagent on an agent that doesn't
/// enforce read-only (BRUK-122), so that nothing it does reaches the working directory, where its
/// parent and its other subagents may be working: a worktree of the repository, detached at the
/// commit checked out there, with the uncommitted and untracked changes copied in. Ignored files,
/// such as dependencies, aren't copied: a read-only session runs no commands.
///
/// Dropping it removes the copy, and git's record of it.
#[derive(Debug)]
pub(crate) struct ThrowawayCopy {
    /// The repository's top folder, where git keeps its record of the copy.
    repo: PathBuf,
    /// The copy's top folder, as git made it.
    root: PathBuf,
    /// The working directory's copy, where the session works.
    working_dir: PathBuf,
    /// Paths in the copy as they read in the working directory.
    shown: PathMap,
    /// Paths in the working directory as they read in the copy.
    copied: PathMap,
    removed: bool,
}

/// Makes a throwaway copy of `working_dir`, named after `name` (a subagent's id). Fails outside a
/// git repository, and in one with no commit yet.
pub(crate) fn throwaway_copy(working_dir: &Path, name: &str) -> Result<ThrowawayCopy, String> {
    let top = PathBuf::from(git_line(working_dir, &["rev-parse", "--show-toplevel"])?);
    let prefix = git_line(working_dir, &["rev-parse", "--show-prefix"])?;
    let head = git_line(&top, &["rev-parse", "--verify", "--quiet", "HEAD"]).map_err(|_| {
        "the repository has no commit yet, so Bruk can't make a worktree of it".to_owned()
    })?;
    let parent = std::env::temp_dir().join(COPIES_DIR);
    fs::create_dir_all(&parent)
        .map_err(|err| format!("couldn't create {}: {err}", parent.display()))?;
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
    let root = parent.join(format!("{safe}-{}", &unique[..8]));
    let root_arg = root.to_string_lossy().into_owned();
    // The repository's hooks don't run for a copy nobody keeps.
    git(
        &top,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "worktree",
            "add",
            "--detach",
            "--quiet",
            &root_arg,
            &head,
        ],
    )?;
    // Where the agent works: the copy as the system names it, without symbolic links
    // (`/private/var` rather than `/var` on macOS), as agents report paths.
    let resolved = fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
    let working_dir_copy = match prefix.trim_end_matches('/') {
        "" => resolved.clone(),
        folders => resolved.join(folders),
    };
    // The repository's top folder as the working directory names it, for what people see.
    let shown_top = top_as_named(working_dir, &prefix).unwrap_or_else(|| top.clone());
    let mut copy = ThrowawayCopy {
        repo: top.clone(),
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
        root,
        working_dir: working_dir_copy,
        removed: false,
    };
    // From here on, a failure drops the copy, which removes it.
    copy_changes(&top, &resolved)?;
    if !copy.working_dir.is_dir() {
        copy.remove();
        return Err(format!(
            "{} isn't in the repository's last commit or its changes",
            prefix.trim_end_matches('/')
        ));
    }
    Ok(copy)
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
            // A folder: a submodule, which the copy has as git checks it out.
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

    /// Rewrites paths in the copy as the working directory's, for what people and the parent's
    /// agent see.
    pub(crate) fn shown(&self) -> &PathMap {
        &self.shown
    }

    /// Rewrites paths in the working directory as the copy's, for what the session is asked.
    pub(crate) fn copied(&self) -> &PathMap {
        &self.copied
    }

    /// Removes the copy and git's record of it.
    fn remove(&mut self) {
        if std::mem::replace(&mut self.removed, true) {
            return;
        }
        let root = self.root.to_string_lossy().into_owned();
        if git(&self.repo, &["worktree", "remove", "--force", &root]).is_ok() && !self.root.exists()
        {
            return;
        }
        match fs::remove_dir_all(&self.root) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => log::warn!(
                target: "bruk::modules",
                "workspace.copy_remove_failed path={} error={err}",
                self.root.display()
            ),
        }
        let _ = git(&self.repo, &["worktree", "prune"]);
    }
}

impl Drop for ThrowawayCopy {
    fn drop(&mut self) {
        self.remove();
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

    /// `event` with the folders rewritten in every text and path it carries.
    fn event(&self, event: AgentEvent) -> AgentEvent {
        let Ok(mut json) = serde_json::to_value(&event) else {
            return event;
        };
        if !self.json(&mut json) {
            return event;
        }
        serde_json::from_value(json).unwrap_or(event)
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
    fn excludes_are_added_once_and_relative_to_the_working_directory() {
        let dir = repo();
        let sub = dir.path().join("pkg");
        fs::create_dir(&sub).unwrap();
        let paths = vec!["skills/system/run-workflow/SKILL.md".to_owned()];
        add_git_excludes(dir.path(), &paths).unwrap();
        add_git_excludes(dir.path(), &paths).unwrap();
        add_git_excludes(&sub, &["GEMINI.md".to_owned()]).unwrap();
        let exclude = fs::read_to_string(dir.path().join(".git/info/exclude")).unwrap();
        assert_eq!(
            exclude
                .matches("/skills/system/run-workflow/SKILL.md")
                .count(),
            1
        );
        assert!(exclude.contains("/pkg/GEMINI.md"), "{exclude}");
        assert_eq!(exclude.matches(EXCLUDE_HEADER).count(), 1);

        fs::create_dir_all(dir.path().join("skills/system/run-workflow")).unwrap();
        fs::write(dir.path().join("skills/system/run-workflow/SKILL.md"), "x").unwrap();
        let status = git(dir.path(), &["status", "--porcelain"]).unwrap();
        assert!(status.is_empty(), "{}", String::from_utf8_lossy(&status));

        assert!(add_git_excludes(dir.path(), &["../outside".to_owned()]).is_err());
        assert!(add_git_excludes(dir.path(), &["/abs".to_owned()]).is_err());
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

        let check = check_and_revert(&baseline, &["skills".to_owned()]).unwrap();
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
        assert!(!check.head_moved);
        assert!(!check.is_clean());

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

        let again = check_and_revert(&baseline, &["skills".to_owned()]).unwrap();
        assert!(again.is_clean(), "{again:?}");
    }

    #[test]
    fn staged_new_files_and_commits_are_noticed() {
        let dir = repo();
        let path = dir.path();
        let baseline = snapshot(path).unwrap();
        fs::write(path.join("staged.txt"), "x").unwrap();
        run(path, &["add", "staged.txt"]);
        let check = check_and_revert(&baseline, &[]).unwrap();
        assert_eq!(check.reverted, ["staged.txt"]);
        assert!(!path.join("staged.txt").exists());
        let status = git(path, &["status", "--porcelain"]).unwrap();
        assert!(status.is_empty(), "{}", String::from_utf8_lossy(&status));

        fs::write(path.join("tracked.txt"), "committed by the agent\n").unwrap();
        run(path, &["commit", "--quiet", "-am", "agent"]);
        let check = check_and_revert(&baseline, &[]).unwrap();
        assert!(check.head_moved);
    }

    fn worktrees(repo: &Path) -> usize {
        String::from_utf8_lossy(&git(repo, &["worktree", "list", "--porcelain"]).unwrap())
            .lines()
            .filter(|line| line.starts_with("worktree "))
            .count()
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

        let copy = throwaway_copy(&path.join("pkg"), "helper-1").unwrap();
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
    fn paths_in_a_copy_read_as_the_working_directorys_and_the_tasks_as_the_copys() {
        let dir = repo();
        let path = dir.path();
        let copy = throwaway_copy(path, "helper-1").unwrap();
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
        let err = throwaway_copy(dir.path(), "helper-1").unwrap_err();
        assert!(err.contains("no commit yet"), "{err}");
        assert!(throwaway_copy(tempfile::tempdir().unwrap().path(), "helper-1").is_err());
    }

    #[test]
    fn outside_a_repository_there_is_nothing_to_check_against() {
        let dir = tempfile::tempdir().unwrap();
        assert!(snapshot(dir.path()).is_err());
    }
}
