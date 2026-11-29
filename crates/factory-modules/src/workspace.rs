//! What the host does to a session's workspace: hides the files an agent leaves there from git,
//! and checks a read-only step's workspace afterwards for agents that don't enforce read-only
//! themselves, putting back what they changed.

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Component, Path, PathBuf},
    time::Duration,
};

use factory_types::ChildCommand;
use sha2::{Digest, Sha256};

const GIT_TIMEOUT: Duration = Duration::from_secs(30);

/// Files up to this size are kept in memory when a read-only step starts, so the host can put
/// back what the agent changed even in files that already had uncommitted changes.
const KEPT_CONTENT_LIMIT: usize = 1024 * 1024;

const EXCLUDE_HEADER: &str = "# Files Bruk's agent modules write into worktrees";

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

    #[test]
    fn outside_a_repository_there_is_nothing_to_check_against() {
        let dir = tempfile::tempdir().unwrap();
        assert!(snapshot(dir.path()).is_err());
    }
}
