//! The copies of the run's files a parallel block's writing lanes work in (BRUK-176), and how their
//! changes come back at the block's join.
//!
//! As a block starts, Bruk takes a git tree of the directory it works in (the run's, or the copy of
//! the lane it is in), as a run's diff base is taken: in a scratch index seeded from the
//! directory's own, with every file git neither tracks nor ignores added. Each lane that changes
//! files gets a worktree of the run's repository of its own, registered detached at the
//! directory's `HEAD` without a checkout or a hook, in the run's folder beside its worktree
//! (`<run>/lane-<block>-<lane>`), and the directory's files go into it as clones (`clonefile(2)`,
//! which costs no space until a file changes), its index a copy of the directory's. On a disk that
//! can't clone, the copy is checked out at the block's start instead, and gets the directory's
//! ignored files, but not its ignored folders (build caches). For a run in the project's checkout,
//! the relative symbolic links that leave the checkout are pointed again from the copy, and keep
//! their targets in what the lane changed.
//!
//! At the join, each lane's tree is taken the same way, and what it changed is the difference
//! from the block's start. The kept lanes' trees are merged in lane order (`git merge-tree`, from
//! commits of the trees that no branch names), the files that conflict are merged again so their
//! markers name the lanes, and the result goes into the directory as a two-way checkout from the
//! block's start, in a scratch index: the directory's own index and branch never change. Nothing
//! here writes a ref, so the lanes and the run share theirs.

use std::{
    fs,
    path::{Component, Path, PathBuf},
};

use factory_modules::worktrees;
use factory_types::{DiffFileChange, SettingsFileContent, parse_unified_diff};
use factory_workflows::{
    node_path::NodePath,
    run_hold::{ConflictFile, ConflictLane, LaneCopy, MergeConflict},
};

use crate::git::{copy_index, diff_git_command, git_command, git_output, seed_scratch_index};

/// Why a block's writing lanes can't get their copies of `dir`, if they can't: it isn't in a git
/// repository, isn't the top of one, or the repository has no commit yet.
pub(crate) fn needs_git(dir: &Path) -> Option<String> {
    let top = match run(dir, &["rev-parse", "--show-toplevel"], None) {
        Ok(top) => top,
        Err(_) => return Some(format!("{} isn't in a git repository", dir.display())),
    };
    let same = match (fs::canonicalize(&top), fs::canonicalize(dir)) {
        (Ok(top), Ok(dir)) => top == dir,
        _ => false,
    };
    if !same {
        return Some(format!(
            "{} isn't the top of its git repository ({top} is)",
            dir.display()
        ));
    }
    if run(dir, &["rev-parse", "--verify", "--quiet", "HEAD"], None).is_err() {
        return Some(format!(
            "the git repository of {} has no commit yet",
            dir.display()
        ));
    }
    None
}

/// A git tree of `dir` as it is now, untracked files included and ignored ones left out, taken in
/// the scratch index at `scratch`, which goes again. Each of `links` (a link's path, and the target
/// it had before the copy pointed it again) keeps the target it had while it still points where
/// the copy pointed it.
pub(crate) fn tree_of(
    dir: &Path,
    scratch: &Path,
    links: &[(String, String)],
) -> Result<String, String> {
    let tree = seed_scratch_index(dir, scratch).and_then(|()| {
        run(
            dir,
            &["-c", "advice.addEmbeddedRepo=false", "add", "--all"],
            Some(scratch),
        )?;
        for (path, original) in links {
            let pointed = fs::read_link(dir.join(path)).ok();
            if pointed.is_none_or(|now| now.as_os_str() == original.as_str()) {
                continue;
            }
            let blob = run_with_input(
                dir,
                &["hash-object", "-w", "--stdin"],
                original.as_bytes().to_vec(),
            )?;
            let info = format!("120000,{blob},{path}");
            run(
                dir,
                &["update-index", "--add", "--cacheinfo", &info],
                Some(scratch),
            )?;
        }
        run(dir, &["write-tree"], Some(scratch))
    });
    let _ = fs::remove_file(scratch);
    tree
}

/// Makes the copy of `parent` that lane `lane` of the parallel block at `block` works in, at `at`,
/// holding what `parent` held when the block started (its tree `start`): a worktree of the
/// repository, detached at `parent`'s `HEAD`, its files cloned from `parent` or checked out from
/// `start`, and its index `parent`'s. `scratch` is where a scratch index can go meanwhile. A copy
/// that can't be made is removed again.
pub(crate) fn make_copy(
    parent: &Path,
    at: &Path,
    start: &str,
    block: &NodePath,
    lane: &str,
    scratch: &Path,
) -> Result<LaneCopy, String> {
    let head = run(parent, &["rev-parse", "--verify", "HEAD"], None)?;
    worktrees::register_detached_worktree(parent, at, &head)?;
    let checked_out = match fill_copy(parent, at, start, scratch) {
        Ok(checked_out) => checked_out,
        Err(err) => {
            remove_copy(at);
            return Err(err);
        }
    };
    let links = if same_depth(parent, at) {
        Vec::new()
    } else {
        match point_links_again(parent, at) {
            Ok(links) => links,
            Err(err) => {
                remove_copy(at);
                return Err(err);
            }
        }
    };
    Ok(LaneCopy {
        block: block.clone(),
        lane: lane.to_owned(),
        dir: at.to_path_buf(),
        start: start.to_owned(),
        checked_out,
        links,
    })
}

/// Puts `parent`'s files in the registered copy at `at`: clones of them, or where the disk can't
/// clone, a checkout of `start` with `parent`'s ignored files. Returns whether it checked out.
fn fill_copy(parent: &Path, at: &Path, start: &str, scratch: &Path) -> Result<bool, String> {
    match clone_entries(parent, at) {
        Ok(()) => {
            let parent_index = git_path(parent, "index")?;
            if parent_index.is_file() {
                let index = git_path(at, "index")?;
                copy_index(&parent_index, &index)
                    .map_err(|err| format!("couldn't copy the git index: {err}"))?;
            }
            // The clones' times differ from what the index says: git reads each file once here,
            // rather than at every look later.
            let _ = run(at, &["update-index", "-q", "--refresh"], None);
            Ok(false)
        }
        Err(NoClone::Unsupported) => {
            check_out_copy(parent, at, start, scratch)?;
            Ok(true)
        }
        Err(NoClone::Failed(err)) => Err(err),
    }
}

/// Why the files of a directory weren't cloned.
enum NoClone {
    /// The disk can't clone them, or not to where the copy is.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Unsupported,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Failed(String),
}

/// Clones each entry of `parent` but `.git` into `at`; on failure, removes what it cloned.
#[cfg(target_os = "macos")]
fn clone_entries(parent: &Path, at: &Path) -> Result<(), NoClone> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};

    /// `CLONE_NOFOLLOW` of `<sys/clonefile.h>`: a link is cloned as a link.
    const CLONE_NOFOLLOW: u32 = 0x0001;
    let entries = fs::read_dir(parent)
        .map_err(|err| NoClone::Failed(format!("couldn't list {}: {err}", parent.display())))?;
    let mut cloned: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|err| NoClone::Failed(err.to_string()))?;
        let name = entry.file_name();
        if name == ".git" {
            continue;
        }
        let src = entry.path();
        let dst = at.join(&name);
        let (Ok(src_c), Ok(dst_c)) = (
            CString::new(src.as_os_str().as_bytes()),
            CString::new(dst.as_os_str().as_bytes()),
        ) else {
            continue;
        };
        // SAFETY: both are NUL-terminated paths that outlive the call.
        let done = unsafe { libc::clonefile(src_c.as_ptr(), dst_c.as_ptr(), CLONE_NOFOLLOW) };
        if done != 0 {
            let err = std::io::Error::last_os_error();
            let unsupported = matches!(err.raw_os_error(), Some(libc::ENOTSUP | libc::EXDEV));
            for gone in cloned {
                let _ = remove_entry(&gone);
            }
            return Err(if unsupported {
                NoClone::Unsupported
            } else {
                NoClone::Failed(format!("couldn't copy {}: {err}", src.display()))
            });
        }
        cloned.push(dst);
    }
    Ok(())
}

/// Elsewhere nothing clones, so every copy is checked out.
#[cfg(not(target_os = "macos"))]
fn clone_entries(_parent: &Path, _at: &Path) -> Result<(), NoClone> {
    Err(NoClone::Unsupported)
}

/// Removes the file, link or folder at `path`.
fn remove_entry(path: &Path) -> std::io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(err) => Err(err),
    }
}

/// Checks the copy at `at` out at `start`, with `parent`'s index, and copies `parent`'s ignored
/// files in, but not its ignored folders.
fn check_out_copy(parent: &Path, at: &Path, start: &str, scratch: &Path) -> Result<(), String> {
    run(
        at,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "read-tree",
            "--reset",
            "-u",
            start,
        ],
        None,
    )?;
    // The index says what `parent`'s says: what is staged there is staged here.
    seed_scratch_index(parent, scratch)?;
    let staged = run(parent, &["write-tree"], Some(scratch));
    let _ = fs::remove_file(scratch);
    if let Ok(staged) = staged {
        run(at, &["read-tree", &staged], None)?;
    }
    let _ = run(at, &["update-index", "-q", "--refresh"], None);
    let ignored = run_raw(
        parent,
        &[
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
        ],
    )?;
    for path in ignored.split(|&b| b == 0).filter(|path| !path.is_empty()) {
        let path = String::from_utf8_lossy(path);
        // An ignored folder is listed as itself, ending in a slash.
        if path.ends_with('/') {
            continue;
        }
        let dst = at.join(path.as_ref());
        if let Some(folder) = dst.parent() {
            let _ = fs::create_dir_all(folder);
        }
        let src = parent.join(path.as_ref());
        let copied = match fs::symlink_metadata(&src) {
            Ok(meta) if meta.file_type().is_symlink() => {
                fs::read_link(&src).and_then(|target| std::os::unix::fs::symlink(target, &dst))
            }
            Ok(_) => fs::copy(&src, &dst).map(drop),
            Err(err) => Err(err),
        };
        if let Err(err) = copied {
            log::warn!("workflow.lane.ignored_copy_failed code={:?}", err.kind());
        }
    }
    Ok(())
}

/// Whether `a` and `b` are in the same folder, so a relative link leaves both the same way.
fn same_depth(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a.parent() == b.parent(),
        _ => false,
    }
}

/// Points the relative links in the copy at `copy` that leave `parent` (git tracks them, or would
/// add them) at where they point from `parent`, as absolute links: each with its path and the
/// target it had.
fn point_links_again(parent: &Path, copy: &Path) -> Result<Vec<(String, String)>, String> {
    let parent = fs::canonicalize(parent)
        .map_err(|err| format!("couldn't resolve {}: {err}", parent.display()))?;
    let listed = run_raw(
        copy,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    )?;
    let mut links = Vec::new();
    for path in listed.split(|&b| b == 0).filter(|path| !path.is_empty()) {
        let path = String::from_utf8_lossy(path).into_owned();
        let at = copy.join(&path);
        let Ok(target) = fs::read_link(&at) else {
            continue;
        };
        if target.is_absolute() {
            continue;
        }
        let from = parent.join(&path);
        let resolved = normalize(&from.parent().unwrap_or(&parent).join(&target));
        if resolved.starts_with(&parent) {
            continue;
        }
        fs::remove_file(&at)
            .and_then(|()| std::os::unix::fs::symlink(&resolved, &at))
            .map_err(|err| format!("couldn't point {path} again: {err}"))?;
        links.push((path, target.to_string_lossy().into_owned()));
    }
    Ok(links)
}

/// `path` with its `.` and `..` worked out, without following links.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// Removes the copy at `dir`, changes and all: it's Bruk's own scratch copy, so no rule about
/// uncommitted changes keeps it.
pub(crate) fn remove_copy(dir: &Path) {
    if worktrees::remove_scratch_worktree(dir).is_err() {
        log::warn!("workflow.lane.copy_remove_failed");
    }
}

/// What a lane changed in its copy, from where its block started.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LaneChanges {
    /// The files it changed, as git names them from the top of the copy.
    pub(crate) paths: Vec<String>,
    /// What `lanes.<lane>.changes` gives: [`NO_CHANGES`], or `3 files changed (+120 −14):
    /// src/app.ts, src/db.ts, tests/db.test.ts`.
    pub(crate) summary: String,
    /// Its whole diff, as `lanes.<lane>.diff` gives it.
    pub(crate) diff: String,
    /// Its diff as the Diff tab shows it.
    pub(crate) files: Vec<DiffFileChange>,
}

/// What a lane that changed nothing gives as its changes.
pub(crate) const NO_CHANGES: &str = "no files changed";

/// The most files `lanes.<lane>.changes` names before it says how many more.
const NAMED_FILES: usize = 10;

/// What changed from the tree `start` to the tree `tree`, asked of git in `dir`.
pub(crate) fn changes_between(dir: &Path, start: &str, tree: &str) -> Result<LaneChanges, String> {
    if start == tree {
        return Ok(LaneChanges {
            summary: NO_CHANGES.to_owned(),
            ..LaneChanges::default()
        });
    }
    let numstat = run_raw(
        dir,
        &[
            "diff-tree",
            "-r",
            "--no-renames",
            "--numstat",
            "-z",
            start,
            tree,
        ],
    )?;
    let (mut added, mut deleted) = (0u64, 0u64);
    let mut paths = Vec::new();
    for record in numstat.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        let record = String::from_utf8_lossy(record);
        let mut parts = record.splitn(3, '\t');
        let (Some(a), Some(d), Some(path)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        added += a.parse::<u64>().unwrap_or(0);
        deleted += d.parse::<u64>().unwrap_or(0);
        paths.push(path.to_owned());
    }
    let diff_args = [
        "-c",
        "diff.noprefix=false",
        "-c",
        "diff.mnemonicPrefix=false",
        "diff",
        "--no-ext-diff",
        "--no-color",
        "--unified=3",
        start,
        tree,
        "--",
    ];
    let diff = String::from_utf8_lossy(&run_raw(dir, &diff_args)?).into_owned();
    let summary = if paths.is_empty() {
        NO_CHANGES.to_owned()
    } else {
        let count = paths.len();
        let mut named: Vec<String> = paths.iter().take(NAMED_FILES).cloned().collect();
        if count > NAMED_FILES {
            named.push(format!("and {} more", count - NAMED_FILES));
        }
        format!(
            "{count} file{} changed (+{added} \u{2212}{deleted}): {}",
            if count == 1 { "" } else { "s" },
            named.join(", ")
        )
    };
    let files = parse_unified_diff(&diff);
    Ok(LaneChanges {
        paths,
        summary,
        diff,
        files,
    })
}

/// A kept lane's changes, for [`merge_into`].
pub(crate) struct KeptLane<'l> {
    pub(crate) lane: &'l str,
    /// A git tree of its files as it ended.
    pub(crate) tree: &'l str,
    /// The files it changed.
    pub(crate) paths: &'l [String],
}

/// Brings the changes of `kept` (in lane order), each from the tree `start`, into `dir`, which is
/// as it was at `start`: merged in that order, the files that conflict with conflict markers that
/// name the lanes. `scratch` is where a scratch index goes, and `work` a folder for the files
/// merged again. Returns what conflicts, naming the parallel block `block`.
pub(crate) fn merge_into(
    dir: &Path,
    start: &str,
    kept: &[KeptLane<'_>],
    block: &str,
    scratch: &Path,
    work: &Path,
) -> Result<Option<MergeConflict>, String> {
    let Some((first, rest)) = kept.split_first() else {
        return Ok(None);
    };
    let mut merged = first.tree.to_owned();
    let mut so_far = vec![first.lane];
    let mut conflicted: Vec<String> = Vec::new();
    let base = if rest.is_empty() {
        String::new()
    } else {
        commit(dir, start, None)?
    };
    for lane in rest {
        let ours = commit(dir, &merged, Some(&base))?;
        let theirs = commit(dir, lane.tree, Some(&base))?;
        let args = [
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            "-z",
            &ours,
            &theirs,
        ];
        let out = git_command(dir, &args)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .run()
            .map_err(|err| format!("couldn't run git merge-tree: {err}"))?;
        let clean = match out.status.code() {
            Some(0) => true,
            Some(1) => false,
            _ => return Err(git_output(Ok(out), &args).err().unwrap_or_default()),
        };
        let mut fields = out.stdout.split(|&b| b == 0);
        let tree = fields
            .next()
            .map(|tree| String::from_utf8_lossy(tree).trim().to_owned())
            .filter(|tree| !tree.is_empty())
            .ok_or_else(|| "git merge-tree gave no tree".to_owned())?;
        if clean {
            merged = tree;
        } else {
            let paths: Vec<String> = fields
                .take_while(|path| !path.is_empty())
                .map(|path| String::from_utf8_lossy(path).into_owned())
                .collect();
            let ours_label = so_far.join(", ");
            let base_label = format!("where '{block}' started");
            let labels = [ours_label.as_str(), base_label.as_str(), lane.lane];
            let sides = [merged.as_str(), start, lane.tree];
            merged = relabel(dir, &tree, &paths, sides, labels, scratch, work)?;
            for path in paths {
                if !conflicted.contains(&path) {
                    conflicted.push(path);
                }
            }
        }
        so_far.push(lane.lane);
    }
    apply(dir, start, &merged, scratch)?;
    if conflicted.is_empty() {
        return Ok(None);
    }
    let files = conflicted
        .into_iter()
        .map(|path| ConflictFile {
            lanes: kept
                .iter()
                .filter(|lane| lane.paths.contains(&path))
                .map(|lane| lane.lane.to_owned())
                .collect(),
            path,
        })
        .collect();
    Ok(Some(MergeConflict {
        block: block.to_owned(),
        dir: dir.to_path_buf(),
        files,
        lanes: kept
            .iter()
            .map(|lane| ConflictLane {
                lane: lane.lane.to_owned(),
                tree: lane.tree.to_owned(),
            })
            .collect(),
    }))
}

/// A commit of the tree `tree` (with the commit `parent` before it), which no branch names: what
/// `git merge-tree` merges.
fn commit(dir: &Path, tree: &str, parent: Option<&str>) -> Result<String, String> {
    let mut args = vec!["commit-tree", tree, "-m", "bruk lane"];
    if let Some(parent) = parent {
        args.extend(["-p", parent]);
    }
    let out = git_command(dir, &args)
        .env("GIT_AUTHOR_NAME", "Bruk")
        .env("GIT_AUTHOR_EMAIL", "bruk@localhost")
        .env("GIT_COMMITTER_NAME", "Bruk")
        .env("GIT_COMMITTER_EMAIL", "bruk@localhost")
        .run();
    git_output(out, &args)
}

/// The tree `tree` git merged, with each of `paths` that the three sides (ours, the base, theirs)
/// have as text merged again, its markers naming `labels`.
fn relabel(
    dir: &Path,
    tree: &str,
    paths: &[String],
    sides: [&str; 3],
    labels: [&str; 3],
    scratch: &Path,
    work: &Path,
) -> Result<String, String> {
    let mut entries = Vec::new();
    fs::create_dir_all(work).map_err(|err| format!("couldn't make {}: {err}", work.display()))?;
    for path in paths {
        let Some(mode) = mode_of(dir, tree, path) else {
            continue;
        };
        let mut files = Vec::new();
        for (side, name) in sides.iter().zip(["ours", "base", "theirs"]) {
            let Ok(bytes) = run_raw(dir, &["cat-file", "blob", &format!("{side}:{path}")]) else {
                break;
            };
            let file = work.join(name);
            fs::write(&file, bytes)
                .map_err(|err| format!("couldn't write {}: {err}", file.display()))?;
            files.push(file.to_string_lossy().into_owned());
        }
        let [ours, base, theirs] = files.as_slice() else {
            continue;
        };
        let args = [
            "merge-file",
            "-p",
            "-L",
            labels[0],
            "-L",
            labels[1],
            "-L",
            labels[2],
            ours,
            base,
            theirs,
        ];
        let out = git_command(dir, &args)
            .run()
            .map_err(|err| format!("couldn't run git merge-file: {err}"))?;
        // A negative exit (shown as 255 and up) is a file it can't merge, such as a binary one.
        if !out
            .status
            .code()
            .is_some_and(|code| (0..128).contains(&code))
        {
            continue;
        }
        let blob = run_with_input(dir, &["hash-object", "-w", "--stdin"], out.stdout)?;
        entries.push(format!("{mode},{blob},{path}"));
    }
    let _ = fs::remove_dir_all(work);
    if entries.is_empty() {
        return Ok(tree.to_owned());
    }
    let _ = fs::remove_file(scratch);
    let relabelled = run(dir, &["read-tree", tree], Some(scratch)).and_then(|_| {
        for entry in &entries {
            run(dir, &["update-index", "--cacheinfo", entry], Some(scratch))?;
        }
        run(dir, &["write-tree"], Some(scratch))
    });
    let _ = fs::remove_file(scratch);
    relabelled
}

/// The file of the agents' settings at `path` in `tree`, as Git has it, to put it back. `None` when
/// the tree has no file there.
pub(crate) fn settings_in(
    dir: &Path,
    tree: &str,
    path: &str,
    redact: impl Fn(&str) -> String,
) -> Result<Option<SettingsFileContent>, String> {
    let listed = run(
        dir,
        &["--literal-pathspecs", "ls-tree", "-l", tree, "--", path],
        None,
    )?;
    let mut fields = listed.split_whitespace();
    let (Some(mode), Some("blob"), Some(blob)) = (fields.next(), fields.next(), fields.next())
    else {
        return Ok(None);
    };
    // Ask Git for the size before reading the blob. A selected lane
    // can contribute a file too large for a settings snapshot.
    let size = fields
        .next()
        .and_then(|n| n.parse::<u64>().ok())
        .ok_or("couldn't read the size of a settings file")?;
    if size > factory_types::agent_settings::MAX_KEPT_FILE_BYTES {
        return Ok(Some(SettingsFileContent::TooLarge));
    }
    let bytes = run_raw(dir, &["cat-file", "blob", blob])?;
    if mode != "120000" {
        return Ok(Some(SettingsFileContent::from_git(
            bytes,
            mode == "100755",
            redact,
        )));
    }
    let target = String::from_utf8(bytes).map_err(|_| "a link's target isn't text")?;
    Ok(Some(if redact(&target) == target {
        SettingsFileContent::Link { target }
    } else {
        SettingsFileContent::Sensitive
    }))
}

/// The mode of `path` in `tree`, when it's a file there.
fn mode_of(dir: &Path, tree: &str, path: &str) -> Option<String> {
    let listed = run(dir, &["ls-tree", tree, "--", path], None).ok()?;
    let mode = listed.split_whitespace().next()?;
    matches!(mode, "100644" | "100755").then(|| mode.to_owned())
}

/// Puts `dir`, as it was at the tree `start`, as the tree `merged` has it: a two-way checkout in a
/// scratch index of what `dir` holds, so its own index stays as it was.
fn apply(dir: &Path, start: &str, merged: &str, scratch: &Path) -> Result<(), String> {
    if start == merged {
        return Ok(());
    }
    let applied = seed_scratch_index(dir, scratch).and_then(|()| {
        run(
            dir,
            &["-c", "advice.addEmbeddedRepo=false", "add", "--all"],
            Some(scratch),
        )?;
        run(
            dir,
            &[
                "-c",
                "core.hooksPath=/dev/null",
                "read-tree",
                "-m",
                "-u",
                start,
                merged,
            ],
            Some(scratch),
        )
    });
    let _ = fs::remove_file(scratch);
    applied.map(drop)
}

/// The files of `conflict` that still hold conflict markers, as people resolve them: a line that
/// starts with `<<<<<<< ` and one with `>>>>>>> `. A file that's gone, or that git couldn't mark
/// (a binary one), holds none.
pub fn conflicts_left(conflict: &MergeConflict) -> Vec<ConflictFile> {
    conflict
        .files
        .iter()
        .filter(|file| {
            let Ok(bytes) = fs::read(conflict.dir.join(&file.path)) else {
                return false;
            };
            let text = String::from_utf8_lossy(&bytes);
            let starts = text.lines().any(|line| line.starts_with("<<<<<<< "));
            let ends = text.lines().any(|line| line.starts_with(">>>>>>> "));
            starts && ends
        })
        .cloned()
        .collect()
}

/// Puts lane `lane`'s version of each file of `conflict` it changed in place of what the merge left
/// there (Keep <lane>'s version): as the lane left it, or gone, when the lane deleted it. Returns
/// the files it put back.
pub fn keep_lane_version(conflict: &MergeConflict, lane: &str) -> Result<Vec<String>, String> {
    let tree = conflict
        .lanes
        .iter()
        .find(|kept| kept.lane == lane)
        .map(|kept| kept.tree.clone())
        .ok_or_else(|| format!("lane '{lane}' isn't one of the lanes that conflict"))?;
    let paths: Vec<String> = conflict
        .files
        .iter()
        .filter(|file| file.lanes.iter().any(|of| of == lane))
        .map(|file| file.path.clone())
        .collect();
    let dir = &conflict.dir;
    // A private index. A recycled pid cannot select a stale file from another Bruk.
    let scratch_dir = tempfile::Builder::new()
        .prefix("bruk-keep-lane-")
        .tempdir()
        .map_err(|error| format!("Could not create a temporary Git index ({error})"))?;
    let scratch = scratch_dir.path().join("index");
    let kept = run(dir, &["read-tree", &tree], Some(&scratch)).and_then(|_| {
        for path in &paths {
            if run(dir, &["cat-file", "-e", &format!("{tree}:{path}")], None).is_ok() {
                run(dir, &["checkout-index", "-f", "--", path], Some(&scratch))?;
            } else {
                let _ = remove_entry(&dir.join(path));
            }
        }
        Ok(())
    });
    kept.map(|()| paths)
}

/// Removes those of `copies` that are still there: the lanes' copies a run kept until it ended,
/// once it ends in a way that lets them go.
pub fn remove_lane_copies(copies: &[PathBuf]) {
    for copy in copies.iter().filter(|copy| copy.exists()) {
        remove_copy(copy);
    }
}

/// Whether git leaves `path` out of `dir`'s trees: it's ignored there, and not tracked.
pub(crate) fn is_ignored(dir: &Path, path: &str) -> Result<bool, String> {
    let args = ["check-ignore", "--quiet", "--", path];
    let out = diff_git_command(dir, &args, None)
        .run()
        .map_err(|err| format!("couldn't run git check-ignore: {err}"))?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err("git check-ignore failed".to_owned()),
    }
}

/// Where git keeps `name` (`index`) for the worktree at `dir`.
fn git_path(dir: &Path, name: &str) -> Result<PathBuf, String> {
    Ok(dir.join(run(dir, &["rev-parse", "--git-path", name], None)?))
}

/// Runs git with `args` in `dir`, with the scratch index `index` when there is one, returning its
/// trimmed stdout, or the end of its stderr.
fn run(dir: &Path, args: &[&str], index: Option<&Path>) -> Result<String, String> {
    git_output(diff_git_command(dir, args, index).run(), args)
}

/// [`run`] with the repository's own index, giving git `input` on its stdin.
fn run_with_input(dir: &Path, args: &[&str], input: Vec<u8>) -> Result<String, String> {
    git_output(
        diff_git_command(dir, args, None).stdin_bytes(input).run(),
        args,
    )
}

/// Runs git with `args` in `dir` and returns its stdout as it is.
fn run_raw(dir: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = diff_git_command(dir, args, None)
        .run()
        .map_err(|err| format!("couldn't run git {}: {err}", args[0]))?;
    if out.success() {
        Ok(out.stdout)
    } else {
        Err(git_output(Ok(out), args).err().unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    /// A repository at `<temp>/repo` with one commit of `files`, and a folder for its lanes'
    /// copies and scratch files beside it.
    fn repo(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "--quiet", "-b", "main"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        for (path, content) in files {
            fs::write(repo.join(path), content).unwrap();
        }
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "--quiet", "-m", "init"]);
        let run = temp.path().join("run");
        fs::create_dir_all(&run).unwrap();
        (temp, repo, run)
    }

    /// Lane `lane`'s copy of `repo` at `<run>/lane-<lane>`, from the tree `start`.
    fn copy(repo: &Path, run: &Path, start: &str, lane: &str) -> LaneCopy {
        make_copy(
            repo,
            &run.join(format!("lane-{lane}")),
            start,
            &NodePath::new().child("checks"),
            lane,
            &run.join(format!("{lane}.index")),
        )
        .unwrap()
    }

    /// What lane `copy` changed: its tree, and its changes.
    fn ended(copy: &LaneCopy, run: &Path) -> (String, LaneChanges) {
        let tree = tree_of(&copy.dir, &run.join("end.index"), &copy.links).unwrap();
        let changes = changes_between(&copy.dir, &copy.start, &tree).unwrap();
        (tree, changes)
    }

    #[test]
    fn settings_from_a_merged_lane_respect_snapshot_limits_and_redaction() {
        let path = ".mcp.json";
        let (_temp, project, _run) = repo(&[(path, "private")]);
        let redact = |s: &str| s.replace("private", "***");
        assert_eq!(
            settings_in(&project, "HEAD", path, redact).unwrap(),
            Some(SettingsFileContent::Sensitive)
        );
        let file = fs::File::create(project.join(path)).unwrap();
        file.set_len(factory_types::agent_settings::MAX_KEPT_FILE_BYTES + 1)
            .unwrap();
        drop(file);
        git(&project, &["add", path]);
        let tree = git(&project, &["write-tree"]);
        assert_eq!(
            settings_in(&project, &tree, path, redact).unwrap(),
            Some(SettingsFileContent::TooLarge)
        );
    }

    #[test]
    fn writing_lanes_need_the_top_of_a_git_repository_with_a_commit() {
        let temp = tempfile::tempdir().unwrap();
        let plain = temp.path().join("plain");
        fs::create_dir_all(&plain).unwrap();
        assert!(
            needs_git(&plain).is_some_and(|why| why.ends_with("isn't in a git repository")),
            "{:?}",
            needs_git(&plain)
        );
        let empty = temp.path().join("empty");
        fs::create_dir_all(empty.join("sub")).unwrap();
        git(&empty, &["init", "--quiet"]);
        assert!(needs_git(&empty).is_some_and(|why| why.ends_with("has no commit yet")));
        assert!(
            needs_git(&empty.join("sub"))
                .is_some_and(|why| why.contains("isn't the top of its git repository"))
        );
        let (_temp, repo, _) = repo(&[("a.txt", "a\n")]);
        assert_eq!(needs_git(&repo), None);
    }

    /// A lane's copy holds the directory's files as the block started, untracked ones too, and
    /// what the lane changes there stays there; the directory's own index and `HEAD` don't move.
    /// Once removed, the copy is gone, and so is its worktree.
    #[test]
    fn a_lanes_copy_holds_the_directorys_files_and_keeps_its_changes_to_itself() {
        let (_temp, repo, run) = repo(&[("a.txt", "a\n"), (".gitignore", "build/\n")]);
        fs::write(repo.join("draft.txt"), "draft\n").unwrap();
        fs::create_dir_all(repo.join("build")).unwrap();
        fs::write(repo.join("build/out.o"), "obj").unwrap();
        let start = tree_of(&repo, &run.join("start.index"), &[]).unwrap();
        let lane = copy(&repo, &run, &start, "fmt");
        assert_eq!(
            fs::read_to_string(lane.dir.join("draft.txt")).unwrap(),
            "draft\n"
        );
        assert_eq!(git(&lane.dir, &["status", "--porcelain"]), "?? draft.txt");

        fs::write(lane.dir.join("a.txt"), "A\n").unwrap();
        let (tree, changes) = ended(&lane, &run);
        assert_ne!(tree, start);
        assert_eq!(changes.paths, ["a.txt"]);
        assert_eq!(changes.summary, "1 file changed (+1 \u{2212}1): a.txt");
        assert!(changes.diff.contains("-a\n+A\n"), "{}", changes.diff);
        assert_eq!(changes.files.len(), 1);
        assert_eq!(fs::read_to_string(repo.join("a.txt")).unwrap(), "a\n");
        assert_eq!(git(&repo, &["status", "--porcelain"]), "?? draft.txt");

        remove_copy(&lane.dir);
        assert!(!lane.dir.exists());
        assert!(!git(&repo, &["worktree", "list"]).contains("lane-fmt"));
    }

    #[test]
    fn a_same_size_edit_in_the_index_clock_tick_survives_a_snapshot() {
        use std::time::{Duration, UNIX_EPOCH};

        let (_temp, repo, run) = repo(&[("a.txt", "a\n")]);
        // Model a filesystem where the write and Git's index update share a
        // timestamp. Ignore ctime so the test can reproduce it on fast clocks.
        git(&repo, &["config", "core.trustctime", "false"]);
        let stamp = |path: &Path| {
            fs::File::open(path)
                .unwrap()
                .set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
                .unwrap();
        };
        let file = repo.join("a.txt");
        stamp(&file);
        git(&repo, &["add", "a.txt"]);
        stamp(&repo.join(".git/index"));
        fs::write(&file, "A\n").unwrap();
        stamp(&file);

        let tree = tree_of(&repo, &run.join("snapshot.index"), &[]).unwrap();
        assert_eq!(git(&repo, &["show", &format!("{tree}:a.txt")]), "A");
        assert_eq!(git(&repo, &["show", ":a.txt"]), "a");
    }

    /// A lane that changed nothing says so, and one that changed many files names the first ten.
    #[test]
    fn what_a_lane_changed_names_at_most_ten_files() {
        let (_temp, repo, run) = repo(&[("a.txt", "a\n")]);
        let start = tree_of(&repo, &run.join("start.index"), &[]).unwrap();
        let lane = copy(&repo, &run, &start, "many");
        assert_eq!(ended(&lane, &run).1.summary, NO_CHANGES);
        for at in 1..=12 {
            fs::write(lane.dir.join(format!("f{at:02}.txt")), "new\n").unwrap();
        }
        let summary = ended(&lane, &run).1.summary;
        assert_eq!(
            summary,
            "12 files changed (+12 \u{2212}0): f01.txt, f02.txt, f03.txt, f04.txt, f05.txt, f06.txt, f07.txt, f08.txt, f09.txt, f10.txt, and 2 more"
        );
    }

    /// Lanes that changed different files, or different parts of one, merge into the directory
    /// in lane order, a file one deleted included, and the directory's index and `HEAD` stay as
    /// they were.
    #[test]
    fn lanes_that_dont_conflict_merge_into_the_directory() {
        let lines = "1\n2\n3\n4\n5\n6\n7\n8\n";
        let (_temp, repo, run) = repo(&[("a.txt", lines), ("gone.txt", "bye\n")]);
        let start = tree_of(&repo, &run.join("start.index"), &[]).unwrap();
        let one = copy(&repo, &run, &start, "one");
        let two = copy(&repo, &run, &start, "two");
        fs::write(one.dir.join("a.txt"), lines.replace("1\n", "one\n")).unwrap();
        fs::remove_file(one.dir.join("gone.txt")).unwrap();
        fs::write(two.dir.join("a.txt"), lines.replace("8\n", "two\n")).unwrap();
        fs::write(two.dir.join("new.txt"), "new\n").unwrap();
        let (one_tree, one_changes) = ended(&one, &run);
        let (two_tree, two_changes) = ended(&two, &run);
        let kept = [
            KeptLane {
                lane: "one",
                tree: &one_tree,
                paths: &one_changes.paths,
            },
            KeptLane {
                lane: "two",
                tree: &two_tree,
                paths: &two_changes.paths,
            },
        ];
        let head = git(&repo, &["rev-parse", "HEAD"]);
        let conflict = merge_into(
            &repo,
            &start,
            &kept,
            "Checks",
            &run.join("merge.index"),
            &run.join("merge-files"),
        )
        .unwrap();
        assert_eq!(conflict, None);
        assert_eq!(
            fs::read_to_string(repo.join("a.txt")).unwrap(),
            lines.replace("1\n", "one\n").replace("8\n", "two\n")
        );
        assert!(!repo.join("gone.txt").exists());
        assert_eq!(fs::read_to_string(repo.join("new.txt")).unwrap(), "new\n");
        assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head);
        assert_eq!(git(&repo, &["diff", "--cached", "--name-only"]), "");
    }

    /// Lanes whose changes conflict leave markers that name them, in a file they both changed,
    /// and one one deleted that another changed is a conflict too. Keeping a lane's version puts
    /// it in place of the markers, or deletes the file when the lane did; once no markers are
    /// left, nothing conflicts.
    #[test]
    fn a_conflict_names_its_lanes_and_keeping_a_lanes_version_resolves_it() {
        let (_temp, repo, run) = repo(&[("a.txt", "a\n"), ("b.txt", "b\n")]);
        let start = tree_of(&repo, &run.join("start.index"), &[]).unwrap();
        let one = copy(&repo, &run, &start, "one");
        let two = copy(&repo, &run, &start, "two");
        fs::write(one.dir.join("a.txt"), "one\n").unwrap();
        fs::remove_file(one.dir.join("b.txt")).unwrap();
        fs::write(two.dir.join("a.txt"), "two\n").unwrap();
        fs::write(two.dir.join("b.txt"), "b two\n").unwrap();
        let (one_tree, one_changes) = ended(&one, &run);
        let (two_tree, two_changes) = ended(&two, &run);
        let kept = [
            KeptLane {
                lane: "one",
                tree: &one_tree,
                paths: &one_changes.paths,
            },
            KeptLane {
                lane: "two",
                tree: &two_tree,
                paths: &two_changes.paths,
            },
        ];
        let conflict = merge_into(
            &repo,
            &start,
            &kept,
            "Checks",
            &run.join("merge.index"),
            &run.join("merge-files"),
        )
        .unwrap()
        .expect("the lanes conflict");
        assert_eq!(conflict.block, "Checks");
        assert_eq!(conflict.dir, repo);
        assert_eq!(conflict.lines(), "a.txt (one, two)\nb.txt (one, two)");
        let a = fs::read_to_string(repo.join("a.txt")).unwrap();
        assert_eq!(a, "<<<<<<< one\none\n=======\ntwo\n>>>>>>> two\n");
        assert_eq!(conflicts_left(&conflict).len(), 1);
        assert_eq!(git(&repo, &["diff", "--cached", "--name-only"]), "");

        assert_eq!(
            keep_lane_version(&conflict, "one").unwrap(),
            ["a.txt", "b.txt"]
        );
        assert_eq!(fs::read_to_string(repo.join("a.txt")).unwrap(), "one\n");
        assert!(!repo.join("b.txt").exists());
        assert!(conflicts_left(&conflict).is_empty());
        assert_eq!(
            keep_lane_version(&conflict, "two").unwrap(),
            ["a.txt", "b.txt"]
        );
        assert_eq!(fs::read_to_string(repo.join("b.txt")).unwrap(), "b two\n");
    }
}
