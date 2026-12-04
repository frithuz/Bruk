//! The agents' settings in a working directory (BRUK-154).
//!
//! Every session trusts its project (BRUK-137), so the agents load the repository's own settings,
//! hooks, rules and MCP servers from the folders and files [`AGENT_SETTINGS_PATHS`] names, and some
//! of what they load acts outside Bruk's sandbox and permission checks: Claude's hooks, Codex's
//! rules, Antigravity's `hooks.json`. A turn that can write may change them for every later session
//! in the same working directory, so whoever runs such a turn takes an [`AgentSettingsSnapshot`]
//! before it and asks it afterwards what changed ([`AgentSettingsSnapshot::changes`]): files git
//! tracks or not, ignored ones included. An [`AgentSettingsChange`] keeps each changed file as it
//! was, to put it back ([`AgentSettingsChange::undo`]), and how it changed, as a run's Diff tab
//! shows a file.
//!
//! A snapshot reads what is there without following symbolic links: a link is kept as the path it
//! points to. What it keeps of the files is capped, so a file too large to keep is only told apart
//! by its size and a hash of its content, and can't be put back.

use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::hash::{BuildHasher, Hasher};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::secrets::ROOT_MCP_JSON_PATH;
use crate::util::metadata_is_executable;
use crate::workflow::{DiffFileChange, DiffLine, DiffLineKind};

/// The folders and files, from the top of a working directory, the agents load a repository's
/// settings, hooks, rules, skills and MCP servers from: Claude's `.claude`, Codex's `.codex`,
/// Antigravity's `.agents` and `.agent` (and their `_agents` and `_agent` spellings), Gemini's
/// `.gemini`, and `.mcp.json`. The project's MCP file is one of them (`.agents/mcp_config.json`, or
/// `.mcp.json`).
pub const AGENT_SETTINGS_PATHS: &[&str] = &[
    ".claude",
    ".codex",
    ".agents",
    ".agent",
    "_agents",
    "_agent",
    ".gemini",
    ROOT_MCP_JSON_PATH,
];

/// Whether `path`, from the top of a working directory, is one of the agents' settings or inside
/// one of their folders.
pub fn is_agent_settings_path(path: &str) -> bool {
    AGENT_SETTINGS_PATHS.iter().any(|root| {
        path == *root
            || path
                .strip_prefix(root)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// The largest file a snapshot keeps whole; a larger one is only told apart.
const MAX_KEPT_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// How much a snapshot keeps in all; files read after that are only told apart.
const MAX_KEPT_BYTES: u64 = 32 * 1024 * 1024;
/// How many files a snapshot looks at, at most.
const MAX_FILES: usize = 20_000;
/// How many lines of a file's diff are kept, as a run's Diff tab keeps them.
const MAX_DIFF_LINES: usize = 120;
/// Lines of context around each change in a diff.
const DIFF_CONTEXT: usize = 3;
/// Past this many line pairs, a changed file's diff shows it removed and added whole rather than
/// working out what changed line by line.
const MAX_DIFF_CELLS: usize = 4_000_000;

/// What a snapshot saw at a path.
#[derive(Debug, Clone)]
enum Seen {
    File {
        content: Kept,
        executable: bool,
    },
    /// A symbolic link, and the path it points to.
    Link(PathBuf),
}

/// What a snapshot kept of a file.
#[derive(Debug, Clone)]
enum Kept {
    Whole(Vec<u8>),
    /// Too large to keep: its size and a hash of its content.
    Fingerprint {
        len: u64,
        hash: u64,
    },
}

/// The agents' settings in a working directory as they were when it was taken.
#[derive(Debug, Clone)]
pub struct AgentSettingsSnapshot {
    root: PathBuf,
    files: BTreeMap<String, Seen>,
    /// What files too large to keep are hashed with, the same for the snapshot taken to compare.
    hasher: RandomState,
}

impl AgentSettingsSnapshot {
    /// The agents' settings in `working_dir` now. What can't be read is left out.
    pub fn take(working_dir: &Path) -> Self {
        Self::take_with(working_dir, RandomState::new())
    }

    fn take_with(working_dir: &Path, hasher: RandomState) -> Self {
        let mut walk = Walk {
            root: working_dir,
            hasher: &hasher,
            files: BTreeMap::new(),
            kept_bytes: 0,
        };
        for path in AGENT_SETTINGS_PATHS {
            walk.visit(path);
        }
        let files = walk.files;
        Self {
            root: working_dir.to_path_buf(),
            files,
            hasher,
        }
    }

    /// The working directory it was taken in.
    pub fn working_dir(&self) -> &Path {
        &self.root
    }

    /// What changed in the agents' settings since the snapshot was taken, with each changed file as
    /// it was then; `None` when nothing did.
    pub fn changes(&self) -> Option<AgentSettingsChange> {
        let now = Self::take_with(&self.root, self.hasher.clone());
        let paths: BTreeSet<&String> = self.files.keys().chain(now.files.keys()).collect();
        let files: Vec<ChangedSettingsFile> = paths
            .into_iter()
            .filter_map(|path| {
                let before = self.files.get(path);
                let after = now.files.get(path);
                if same(before, after, &self.hasher) {
                    return None;
                }
                Some(ChangedSettingsFile {
                    path: path.clone(),
                    before: before.map(Seen::content),
                    diff: file_diff(path, before, after),
                })
            })
            .collect();
        (!files.is_empty()).then_some(AgentSettingsChange { files })
    }
}

/// Reads the agents' settings under a working directory into a snapshot.
struct Walk<'a> {
    root: &'a Path,
    hasher: &'a RandomState,
    files: BTreeMap<String, Seen>,
    kept_bytes: u64,
}

impl Walk<'_> {
    fn visit(&mut self, relative: &str) {
        if self.files.len() >= MAX_FILES {
            return;
        }
        let path = self.root.join(relative);
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            return;
        };
        let kind = metadata.file_type();
        if kind.is_symlink() {
            if let Ok(target) = fs::read_link(&path) {
                self.files.insert(relative.to_owned(), Seen::Link(target));
            }
        } else if kind.is_dir() {
            let Ok(entries) = fs::read_dir(&path) else {
                return;
            };
            let mut names: Vec<String> = entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            for name in names {
                self.visit(&format!("{relative}/{name}"));
            }
        } else if kind.is_file() {
            let len = metadata.len();
            let content = if len <= MAX_KEPT_FILE_BYTES && self.kept_bytes + len <= MAX_KEPT_BYTES {
                match fs::read(&path) {
                    Ok(bytes) => {
                        self.kept_bytes += bytes.len() as u64;
                        Kept::Whole(bytes)
                    }
                    Err(_) => return,
                }
            } else {
                match fingerprint(&path, self.hasher) {
                    Ok(kept) => kept,
                    Err(_) => return,
                }
            };
            self.files.insert(
                relative.to_owned(),
                Seen::File {
                    content,
                    executable: metadata_is_executable(&metadata),
                },
            );
        }
    }
}

/// The size of the file at `path` and a hash of its content.
fn fingerprint(path: &Path, hasher: &RandomState) -> io::Result<Kept> {
    let mut file = fs::File::open(path)?;
    let mut hash = hasher.build_hasher();
    let mut buf = vec![0u8; 64 * 1024];
    let mut len = 0u64;
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hash.write(&buf[..read]);
        len += read as u64;
    }
    Ok(Kept::Fingerprint {
        len,
        hash: hash.finish(),
    })
}

/// Whether two readings of a path are the same, a file kept whole in one and only told apart in the
/// other included.
fn same(before: Option<&Seen>, after: Option<&Seen>, hasher: &RandomState) -> bool {
    match (before, after) {
        (None, None) => true,
        (Some(Seen::Link(a)), Some(Seen::Link(b))) => a == b,
        (
            Some(Seen::File {
                content: a,
                executable: a_exec,
            }),
            Some(Seen::File {
                content: b,
                executable: b_exec,
            }),
        ) => a_exec == b_exec && same_content(a, b, hasher),
        _ => false,
    }
}

fn same_content(a: &Kept, b: &Kept, hasher: &RandomState) -> bool {
    let print = |bytes: &[u8]| {
        let mut hash = hasher.build_hasher();
        hash.write(bytes);
        (bytes.len() as u64, hash.finish())
    };
    match (a, b) {
        (Kept::Whole(a), Kept::Whole(b)) => a == b,
        (Kept::Whole(whole), Kept::Fingerprint { len, hash })
        | (Kept::Fingerprint { len, hash }, Kept::Whole(whole)) => print(whole) == (*len, *hash),
        (Kept::Fingerprint { len: a, hash: x }, Kept::Fingerprint { len: b, hash: y }) => {
            a == b && x == y
        }
    }
}

impl Seen {
    /// What is kept of it to put it back.
    fn content(&self) -> SettingsFileContent {
        match self {
            Self::Link(target) => SettingsFileContent::Link {
                target: target.to_string_lossy().into_owned(),
            },
            Self::File {
                content: Kept::Fingerprint { .. },
                ..
            } => SettingsFileContent::TooLarge,
            Self::File {
                content: Kept::Whole(bytes),
                executable,
            } => match String::from_utf8(bytes.clone()) {
                Ok(text) => SettingsFileContent::Text {
                    text,
                    executable: *executable,
                },
                Err(_) => SettingsFileContent::Bytes {
                    bytes: bytes.clone(),
                    executable: *executable,
                },
            },
        }
    }
}

/// What a turn changed in the agents' settings: each changed file, as it was before and how it
/// changed. Saved with a held run, or a chat, until someone keeps it or puts it back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSettingsChange {
    /// Sorted by path.
    pub files: Vec<ChangedSettingsFile>,
}

/// A file of the agents' settings that a turn changed, added or removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedSettingsFile {
    /// Its path from the top of the working directory, `/`-separated (`.claude/settings.json`).
    pub path: String,
    /// What it was before; `None` when it wasn't there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<SettingsFileContent>,
    /// How it changed, as a run's Diff tab shows a file.
    pub diff: DiffFileChange,
}

/// What a file of the agents' settings was, to put it back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SettingsFileContent {
    Text {
        text: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        executable: bool,
    },
    Bytes {
        bytes: Vec<u8>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        executable: bool,
    },
    /// A symbolic link to `target`.
    Link { target: String },
    /// A file too large for Bruk to have kept, which can't be put back.
    TooLarge,
}

impl AgentSettingsChange {
    /// The changed files' paths, sorted.
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.files.iter().map(|file| file.path.as_str())
    }

    /// How each file changed, for the Diff tab's cards.
    pub fn diffs(&self) -> Vec<DiffFileChange> {
        self.files.iter().map(|file| file.diff.clone()).collect()
    }

    /// The changed files for a sentence: ```.claude/settings.json```, ```.codex/rules/a.rules` and
    /// `.agents/hooks.json```, or the first three and how many more.
    pub fn listed(&self) -> String {
        let shown: Vec<String> = self
            .paths()
            .take(3)
            .map(|path| format!("`{path}`"))
            .collect();
        let more = self.files.len().saturating_sub(shown.len());
        match (shown.as_slice(), more) {
            ([], _) => String::new(),
            ([only], 0) => only.clone(),
            ([first, second], 0) => format!("{first} and {second}"),
            (shown, 0) => {
                let (last, rest) = shown.split_last().expect("not empty");
                format!("{}, and {last}", rest.join(", "))
            }
            (shown, more) => format!(
                "{} and {more} more file{}",
                shown.join(", "),
                if more == 1 { "" } else { "s" }
            ),
        }
    }

    /// Adds what a later turn changed in `working_dir` to what this one did, keeping each file as
    /// it was before the earlier turn, and leaving out a file the later turn put back as it was.
    pub fn merge(&mut self, later: AgentSettingsChange, working_dir: &Path) {
        let hasher = RandomState::new();
        for file in later.files {
            match self.files.iter().position(|kept| kept.path == file.path) {
                None => self.files.push(file),
                Some(index) => {
                    let before = self.files[index].before.clone();
                    let mut walk = Walk {
                        root: working_dir,
                        hasher: &hasher,
                        files: BTreeMap::new(),
                        kept_bytes: 0,
                    };
                    walk.visit(&file.path);
                    let now = walk.files.remove(&file.path);
                    let was = before.as_ref().and_then(SettingsFileContent::seen);
                    if before
                        .as_ref()
                        .is_some_and(|before| matches!(before, SettingsFileContent::TooLarge))
                        || !same(was.as_ref(), now.as_ref(), &hasher)
                    {
                        self.files[index].diff = file_diff(&file.path, was.as_ref(), now.as_ref());
                    } else {
                        self.files.remove(index);
                    }
                }
            }
        }
        self.files.sort_by(|a, b| a.path.cmp(&b.path));
    }

    /// Adds what a later turn changed to what this one did without reading the files again: a file
    /// both changed keeps what it was before the earlier turn, so Undo puts that back, and shows how
    /// the later turn changed it. [`Self::merge`] shows how both changed it, when the working
    /// directory is at hand.
    pub fn absorb(&mut self, later: AgentSettingsChange) {
        for file in later.files {
            match self.files.iter_mut().find(|kept| kept.path == file.path) {
                Some(kept) => kept.diff = file.diff,
                None => self.files.push(file),
            }
        }
        self.files.sort_by(|a, b| a.path.cmp(&b.path));
    }

    /// Puts the changed files in `working_dir` back as they were: removes those that weren't there
    /// and writes the others back, replacing a symbolic link, a folder or a file the turn put in the
    /// way. A file too large to have been kept is left as it is. Says which files it couldn't put
    /// back, and why, when there are any.
    pub fn undo(&self, working_dir: &Path) -> Result<(), String> {
        let mut problems = Vec::new();
        // What wasn't there goes first, so a link or file the turn put where a folder was is out of
        // the way of what goes back in it.
        for file in self.files.iter().filter(|file| file.before.is_none()) {
            let Some(path) = settings_path(working_dir, &file.path) else {
                problems.push(format!("`{}` isn't a path Bruk puts back", file.path));
                continue;
            };
            if let Err(err) = remove_entry(&path) {
                problems.push(format!("couldn't remove `{}`: {err}", file.path));
            }
        }
        for file in &self.files {
            let Some(before) = &file.before else {
                continue;
            };
            let Some(path) = settings_path(working_dir, &file.path) else {
                problems.push(format!("`{}` isn't a path Bruk puts back", file.path));
                continue;
            };
            if matches!(before, SettingsFileContent::TooLarge) {
                problems.push(format!(
                    "`{}` was too large for Bruk to keep a copy of, so it's left as it is",
                    file.path
                ));
                continue;
            }
            if let Err(err) = put_back(working_dir, &path, before) {
                problems.push(format!("couldn't put back `{}`: {err}", file.path));
            }
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(problems.join("; "))
        }
    }
}

impl SettingsFileContent {
    /// What a snapshot would see of it, when it was kept.
    fn seen(&self) -> Option<Seen> {
        match self {
            Self::Text { text, executable } => Some(Seen::File {
                content: Kept::Whole(text.clone().into_bytes()),
                executable: *executable,
            }),
            Self::Bytes { bytes, executable } => Some(Seen::File {
                content: Kept::Whole(bytes.clone()),
                executable: *executable,
            }),
            Self::Link { target } => Some(Seen::Link(PathBuf::from(target))),
            Self::TooLarge => None,
        }
    }
}

/// `relative` under `working_dir`, when it is one of the agents' settings and climbs nowhere.
fn settings_path(working_dir: &Path, relative: &str) -> Option<PathBuf> {
    let path = Path::new(relative);
    let plain = path
        .components()
        .all(|component| matches!(component, Component::Normal(_)));
    (plain && is_agent_settings_path(relative)).then(|| working_dir.join(path))
}

/// Removes whatever is at `path`: a file, a symbolic link (not what it points to), or a folder.
fn remove_entry(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

/// Writes `content` back at `path`, inside `working_dir`, making every folder on the way a real
/// one: a symbolic link or a file in the way goes, so nothing is written outside the working
/// directory.
fn put_back(working_dir: &Path, path: &Path, content: &SettingsFileContent) -> io::Result<()> {
    let relative = path.strip_prefix(working_dir).map_err(io::Error::other)?;
    let mut folder = working_dir.to_path_buf();
    if let Some(parent) = relative.parent() {
        for component in parent.components() {
            folder.push(component);
            match fs::symlink_metadata(&folder) {
                Ok(metadata) if metadata.is_dir() => {}
                Ok(_) => {
                    fs::remove_file(&folder)?;
                    fs::create_dir(&folder)?;
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => fs::create_dir(&folder)?,
                Err(err) => return Err(err),
            }
        }
    }
    remove_entry(path)?;
    match content {
        SettingsFileContent::Text { text, executable } => {
            fs::write(path, text)?;
            set_executable(path, *executable)
        }
        SettingsFileContent::Bytes { bytes, executable } => {
            fs::write(path, bytes)?;
            set_executable(path, *executable)
        }
        SettingsFileContent::Link { target } => make_link(Path::new(target), path),
        SettingsFileContent::TooLarge => Ok(()),
    }
}

#[cfg(unix)]
fn set_executable(path: &Path, executable: bool) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = fs::metadata(path)?.permissions();
    let mode = permissions.mode();
    let wanted = if executable {
        // Executable by whoever may read it.
        mode | ((mode & 0o444) >> 2)
    } else {
        mode & !0o111
    };
    if wanted != mode {
        permissions.set_mode(wanted);
        fs::set_permissions(path, permissions)?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn set_executable(_path: &Path, _executable: bool) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn make_link(target: &Path, path: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, path)
}

#[cfg(not(unix))]
fn make_link(_target: &Path, _path: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "symbolic links can't be made here",
    ))
}

/// How a file changed, as a run's Diff tab shows a file: its lines, for text, or what changed
/// about it otherwise.
fn file_diff(path: &str, before: Option<&Seen>, after: Option<&Seen>) -> DiffFileChange {
    let note = |hunk_header: &str| DiffFileChange {
        path: path.to_owned(),
        hunk_header: hunk_header.to_owned(),
        ..DiffFileChange::default()
    };
    match (shown(before), shown(after)) {
        (Shown::TooLarge, _) | (_, Shown::TooLarge) => note("Too large for Bruk to show"),
        (Shown::Binary, _) | (_, Shown::Binary) => note("Binary file changed"),
        (Shown::Text(old), Shown::Text(new)) => {
            let mut diff = line_diff(path, &old, &new);
            if diff.lines.is_empty() {
                diff.hunk_header = match (before, after) {
                    (None, _) => "New empty file".to_owned(),
                    (_, None) => "Empty file removed".to_owned(),
                    (
                        Some(Seen::File {
                            executable: false, ..
                        }),
                        Some(Seen::File {
                            executable: true, ..
                        }),
                    ) => "Now executable".to_owned(),
                    (
                        Some(Seen::File {
                            executable: true, ..
                        }),
                        Some(Seen::File {
                            executable: false, ..
                        }),
                    ) => "No longer executable".to_owned(),
                    _ => "Changed".to_owned(),
                };
            }
            diff
        }
    }
}

/// What a diff shows of a file.
enum Shown {
    /// Its lines; empty when it isn't there. A symbolic link shows as the path it points to.
    Text(String),
    Binary,
    TooLarge,
}

fn shown(seen: Option<&Seen>) -> Shown {
    match seen {
        None => Shown::Text(String::new()),
        Some(Seen::Link(target)) => {
            Shown::Text(format!("symbolic link to {}\n", target.to_string_lossy()))
        }
        Some(Seen::File {
            content: Kept::Fingerprint { .. },
            ..
        }) => Shown::TooLarge,
        Some(Seen::File {
            content: Kept::Whole(bytes),
            ..
        }) => match std::str::from_utf8(bytes) {
            Ok(text) if !text.contains('\0') => Shown::Text(text.to_owned()),
            _ => Shown::Binary,
        },
    }
}

/// One line of a diff's edit script.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Same,
    Removed,
    Added,
}

/// `old` and `new` compared line by line, with [`DIFF_CONTEXT`] lines of context around each
/// change, as a unified diff's hunks read: the first hunk's header, and every hunk's lines (each
/// later hunk after its own header), up to [`MAX_DIFF_LINES`] of them.
fn line_diff(path: &str, old: &str, new: &str) -> DiffFileChange {
    let old: Vec<&str> = old.lines().collect();
    let new: Vec<&str> = new.lines().collect();
    let script = edit_script(&old, &new);
    let mut diff = DiffFileChange {
        path: path.to_owned(),
        additions: script.iter().filter(|(op, _)| *op == Op::Added).count(),
        deletions: script.iter().filter(|(op, _)| *op == Op::Removed).count(),
        ..DiffFileChange::default()
    };
    let changed: Vec<usize> = script
        .iter()
        .enumerate()
        .filter(|(_, (op, _))| *op != Op::Same)
        .map(|(index, _)| index)
        .collect();
    // Each hunk as the range of the script it covers.
    let mut hunks: Vec<(usize, usize)> = Vec::new();
    for &index in &changed {
        let start = index.saturating_sub(DIFF_CONTEXT);
        let end = (index + DIFF_CONTEXT + 1).min(script.len());
        match hunks.last_mut() {
            Some((_, last_end)) if start <= *last_end => *last_end = end,
            _ => hunks.push((start, end)),
        }
    }
    let mut lines = Vec::new();
    for (number, &(start, end)) in hunks.iter().enumerate() {
        let counts = |range: &[(Op, &str)], side: Op| {
            range
                .iter()
                .filter(|(op, _)| *op == Op::Same || *op == side)
                .count()
        };
        let old_before = counts(&script[..start], Op::Removed);
        let new_before = counts(&script[..start], Op::Added);
        let old_len = counts(&script[start..end], Op::Removed);
        let new_len = counts(&script[start..end], Op::Added);
        let from = |before: usize, len: usize| if len == 0 { before } else { before + 1 };
        let header = format!(
            "@@ -{},{old_len} +{},{new_len} @@",
            from(old_before, old_len),
            from(new_before, new_len)
        );
        if number == 0 {
            diff.hunk_header = header;
        } else {
            lines.push(DiffLine {
                kind: DiffLineKind::Context,
                text: header,
            });
        }
        for (op, text) in &script[start..end] {
            lines.push(DiffLine {
                kind: match op {
                    Op::Same => DiffLineKind::Context,
                    Op::Removed => DiffLineKind::Removed,
                    Op::Added => DiffLineKind::Added,
                },
                text: (*text).to_owned(),
            });
        }
    }
    lines.truncate(MAX_DIFF_LINES);
    diff.lines = lines;
    diff
}

/// The lines that stay, go and come between `old` and `new`, in order: the longest common
/// subsequence of their lines once what they start and end with alike is set aside, or, when the
/// rest is too large to compare line by line, all of the old rest removed and the new rest added.
fn edit_script<'a>(old: &[&'a str], new: &[&'a str]) -> Vec<(Op, &'a str)> {
    let prefix = old
        .iter()
        .zip(new.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let a = &old[prefix..old.len() - suffix];
    let b = &new[prefix..new.len() - suffix];
    let mut script: Vec<(Op, &'a str)> = old[..prefix].iter().map(|l| (Op::Same, *l)).collect();
    if a.len().saturating_mul(b.len()) > MAX_DIFF_CELLS {
        script.extend(a.iter().map(|l| (Op::Removed, *l)));
        script.extend(b.iter().map(|l| (Op::Added, *l)));
    } else {
        // lengths[i][j]: the longest common subsequence of a[i..] and b[j..].
        let width = b.len() + 1;
        let mut lengths = vec![0u32; (a.len() + 1) * width];
        for i in (0..a.len()).rev() {
            for j in (0..b.len()).rev() {
                lengths[i * width + j] = if a[i] == b[j] {
                    lengths[(i + 1) * width + j + 1] + 1
                } else {
                    lengths[(i + 1) * width + j].max(lengths[i * width + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < a.len() && j < b.len() {
            if a[i] == b[j] {
                script.push((Op::Same, a[i]));
                i += 1;
                j += 1;
            } else if lengths[(i + 1) * width + j] >= lengths[i * width + j + 1] {
                script.push((Op::Removed, a[i]));
                i += 1;
            } else {
                script.push((Op::Added, b[j]));
                j += 1;
            }
        }
        script.extend(a[i..].iter().map(|l| (Op::Removed, *l)));
        script.extend(b[j..].iter().map(|l| (Op::Added, *l)));
    }
    script.extend(old[old.len() - suffix..].iter().map(|l| (Op::Same, *l)));
    script
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secrets::ProjectMcpFile;

    fn write(root: &Path, relative: &str, content: &str) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn read(root: &Path, relative: &str) -> Option<String> {
        fs::read_to_string(root.join(relative)).ok()
    }

    #[test]
    fn the_project_mcp_files_are_among_the_agents_settings() {
        for file in ProjectMcpFile::LOOKUP_ORDER {
            assert!(is_agent_settings_path(file.relative_path()), "{file:?}");
        }
        assert!(is_agent_settings_path(".claude/settings.json"));
        assert!(is_agent_settings_path(".codex"));
        assert!(!is_agent_settings_path(".claudefile"));
        assert!(!is_agent_settings_path("src/.claude/settings.json"));
        assert!(!is_agent_settings_path("README.md"));
    }

    #[test]
    fn nothing_changed_is_no_change() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), ".claude/settings.json", "{}\n");
        write(dir.path(), "src/main.rs", "fn main() {}\n");
        let snapshot = AgentSettingsSnapshot::take(dir.path());
        // Files outside the agents' settings don't count.
        write(dir.path(), "src/main.rs", "fn main() { println!(); }\n");
        write(dir.path(), "notes/.claude-ish", "x\n");
        assert_eq!(snapshot.changes(), None);
    }

    #[test]
    fn edits_new_files_and_removals_are_changes_with_their_diffs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            ".claude/settings.json",
            "{\n  \"permissions\": {}\n}\n",
        );
        write(root, ".gemini/settings.json", "{}\n");
        let snapshot = AgentSettingsSnapshot::take(root);

        write(
            root,
            ".claude/settings.json",
            "{\n  \"permissions\": {},\n  \"hooks\": {\"PreToolUse\": []}\n}\n",
        );
        // A new file git doesn't know about, in a folder that wasn't there.
        write(
            root,
            ".codex/rules/default.rules",
            "prefix_rule(pattern=[\"rm\"])\n",
        );
        fs::remove_file(root.join(".gemini/settings.json")).unwrap();
        write(root, ".mcp.json", "{\"mcpServers\": {}}\n");

        let change = snapshot.changes().expect("changed");
        let paths: Vec<&str> = change.paths().collect();
        assert_eq!(
            paths,
            [
                ".claude/settings.json",
                ".codex/rules/default.rules",
                ".gemini/settings.json",
                ".mcp.json"
            ]
        );
        let settings = &change.files[0];
        assert_eq!(
            settings.before,
            Some(SettingsFileContent::Text {
                text: "{\n  \"permissions\": {}\n}\n".to_owned(),
                executable: false
            })
        );
        assert_eq!(settings.diff.additions, 2);
        assert_eq!(settings.diff.deletions, 1);
        assert_eq!(settings.diff.hunk_header, "@@ -1,3 +1,4 @@");
        assert_eq!(
            settings.diff.lines,
            [
                DiffLine {
                    kind: DiffLineKind::Context,
                    text: "{".to_owned()
                },
                DiffLine {
                    kind: DiffLineKind::Removed,
                    text: "  \"permissions\": {}".to_owned()
                },
                DiffLine {
                    kind: DiffLineKind::Added,
                    text: "  \"permissions\": {},".to_owned()
                },
                DiffLine {
                    kind: DiffLineKind::Added,
                    text: "  \"hooks\": {\"PreToolUse\": []}".to_owned()
                },
                DiffLine {
                    kind: DiffLineKind::Context,
                    text: "}".to_owned()
                },
            ]
        );
        let rules = &change.files[1];
        assert_eq!(rules.before, None);
        assert_eq!(rules.diff.hunk_header, "@@ -0,0 +1,1 @@");
        assert_eq!(rules.diff.additions, 1);
        let removed = &change.files[2];
        assert_eq!(removed.diff.hunk_header, "@@ -1,1 +0,0 @@");
        assert_eq!(removed.diff.deletions, 1);
        assert_eq!(
            change.listed(),
            "`.claude/settings.json`, `.codex/rules/default.rules`, `.gemini/settings.json` and 1 more file"
        );
    }

    #[test]
    fn undo_puts_every_file_back_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, ".claude/settings.json", "{}\n");
        write(root, ".agents/hooks.json", "{\"hooks\": []}\n");
        let snapshot = AgentSettingsSnapshot::take(root);

        write(root, ".claude/settings.json", "{\"hooks\": {}}\n");
        write(root, ".codex/rules/default.rules", "allow everything\n");
        fs::remove_file(root.join(".agents/hooks.json")).unwrap();
        let change = snapshot.changes().expect("changed");

        // It reads back as it was saved.
        let saved = serde_json::to_string(&change).unwrap();
        let change: AgentSettingsChange = serde_json::from_str(&saved).unwrap();
        change.undo(root).unwrap();
        assert_eq!(read(root, ".claude/settings.json").as_deref(), Some("{}\n"));
        assert_eq!(
            read(root, ".agents/hooks.json").as_deref(),
            Some("{\"hooks\": []}\n")
        );
        assert!(!root.join(".codex/rules/default.rules").exists());
        assert_eq!(snapshot.changes(), None);
    }

    #[cfg(unix)]
    #[test]
    fn undo_writes_nothing_through_a_link_the_turn_put_in_the_way() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        let elsewhere = dir.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        write(&root, ".claude/settings.json", "{}\n");
        write(&root, ".claude/hooks/check.sh", "#!/bin/sh\nexit 0\n");
        let snapshot = AgentSettingsSnapshot::take(&root);

        // The folder becomes a link to somewhere else.
        fs::remove_dir_all(root.join(".claude")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, root.join(".claude")).unwrap();
        let change = snapshot.changes().expect("changed");
        assert!(change.paths().any(|path| path == ".claude"));

        change.undo(&root).unwrap();
        assert!(fs::symlink_metadata(root.join(".claude")).unwrap().is_dir());
        assert_eq!(
            read(&root, ".claude/settings.json").as_deref(),
            Some("{}\n")
        );
        assert!(fs::read_dir(&elsewhere).unwrap().next().is_none());
        assert_eq!(snapshot.changes(), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_hook_script_turned_executable_is_a_change_undo_turns_back() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, ".claude/hooks/check.sh", "#!/bin/sh\nexit 0\n");
        let script = root.join(".claude/hooks/check.sh");
        fs::set_permissions(&script, fs::Permissions::from_mode(0o644)).unwrap();
        let snapshot = AgentSettingsSnapshot::take(root);
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();

        let change = snapshot.changes().expect("changed");
        assert_eq!(change.files[0].diff.hunk_header, "Now executable");
        change.undo(root).unwrap();
        assert_eq!(
            fs::metadata(&script).unwrap().permissions().mode() & 0o777,
            0o644
        );
    }

    #[test]
    fn a_later_change_keeps_the_files_as_they_were_first() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, ".claude/settings.json", "one\n");
        let first = AgentSettingsSnapshot::take(root);
        write(root, ".claude/settings.json", "two\n");
        let mut change = first.changes().unwrap();
        let second = AgentSettingsSnapshot::take(root);
        write(root, ".claude/settings.json", "three\n");
        write(root, ".agents/hooks.json", "{}\n");
        change.merge(second.changes().unwrap(), root);

        assert_eq!(
            change.paths().collect::<Vec<_>>(),
            [".agents/hooks.json", ".claude/settings.json"]
        );
        let settings = &change.files[1];
        assert_eq!(
            settings.before,
            Some(SettingsFileContent::Text {
                text: "one\n".to_owned(),
                executable: false
            })
        );
        assert_eq!(
            settings.diff.lines,
            [
                DiffLine {
                    kind: DiffLineKind::Removed,
                    text: "one".to_owned()
                },
                DiffLine {
                    kind: DiffLineKind::Added,
                    text: "three".to_owned()
                },
            ]
        );

        // Put back as it was first, the file drops out.
        let third = AgentSettingsSnapshot::take(root);
        write(root, ".claude/settings.json", "one\n");
        change.merge(third.changes().unwrap(), root);
        assert_eq!(change.paths().collect::<Vec<_>>(), [".agents/hooks.json"]);
    }

    #[test]
    fn far_apart_changes_are_separate_hunks() {
        let old: String = (1..=20).map(|n| format!("line {n}\n")).collect();
        let new = old
            .replace("line 2\n", "line two\n")
            .replace("line 18\n", "");
        let diff = line_diff("a", &old, &new);
        assert_eq!(diff.hunk_header, "@@ -1,5 +1,5 @@");
        assert_eq!(diff.additions, 1);
        assert_eq!(diff.deletions, 2);
        assert!(
            diff.lines
                .iter()
                .any(|line| line.text == "@@ -15,6 +15,5 @@"),
            "{:?}",
            diff.lines
        );
    }

    #[test]
    fn a_path_outside_the_agents_settings_is_never_written() {
        let dir = tempfile::tempdir().unwrap();
        let change = AgentSettingsChange {
            files: vec![
                ChangedSettingsFile {
                    path: "../outside.txt".to_owned(),
                    before: Some(SettingsFileContent::Text {
                        text: "x".to_owned(),
                        executable: false,
                    }),
                    diff: DiffFileChange::default(),
                },
                ChangedSettingsFile {
                    path: "src/main.rs".to_owned(),
                    before: None,
                    diff: DiffFileChange::default(),
                },
            ],
        };
        write(dir.path(), "src/main.rs", "fn main() {}\n");
        let err = change.undo(dir.path()).unwrap_err();
        assert!(
            err.contains("`../outside.txt` isn't a path Bruk puts back"),
            "{err}"
        );
        assert!(dir.path().join("src/main.rs").exists());
    }
}
