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
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::secrets::ROOT_MCP_JSON_PATH;
use crate::util::metadata_is_executable;
use crate::workflow::{DiffFileChange, DiffLine, DiffLineKind};

mod undo;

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
pub const MAX_KEPT_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// How much a snapshot keeps in all; files read after that are only told apart.
const MAX_KEPT_BYTES: u64 = 32 * 1024 * 1024;
/// How many files a snapshot looks at in each settings folder.
const MAX_FILES_PER_FOLDER: usize = 20_000;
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
        mode: Option<u32>,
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
    /// First unchecked path in each truncated folder, in component-wise traversal order.
    truncated: BTreeMap<String, PathBuf>,
    max_files_per_folder: usize,
    /// What files too large to keep are hashed with, the same for the snapshot taken to compare.
    hasher: RandomState,
}

impl AgentSettingsSnapshot {
    /// The agents' settings in `working_dir` now. What can't be read is left out.
    pub fn take(working_dir: &Path) -> Self {
        Self::take_with(working_dir, RandomState::new(), MAX_FILES_PER_FOLDER)
    }

    fn take_with(working_dir: &Path, hasher: RandomState, max_files_per_folder: usize) -> Self {
        let mut walk = Walk::new(working_dir, &hasher);
        let mut truncated = BTreeMap::new();
        for path in AGENT_SETTINGS_PATHS {
            let end = walk.files.len() + max_files_per_folder;
            if let Some(first_unchecked) = walk.visit(path, end) {
                truncated.insert((*path).to_owned(), first_unchecked);
            }
        }
        let files = walk.files;
        Self {
            root: working_dir.to_path_buf(),
            files,
            truncated,
            max_files_per_folder,
            hasher,
        }
    }

    /// The working directory it was taken in.
    pub fn working_dir(&self) -> &Path {
        &self.root
    }

    /// What changed in the agents' settings since the snapshot was taken, with each changed file as
    /// it was then, and any folders that exceeded the scan limit in either snapshot.
    pub fn changes(&self) -> Option<AgentSettingsChange> {
        self.changes_redacted(str::to_owned)
    }

    /// Scrub both sides before building the diff, including multi-line credentials that would
    /// otherwise be split across lines or truncated. Never put a placeholder back on disk.
    pub fn changes_redacted(&self, redact: impl Fn(&str) -> String) -> Option<AgentSettingsChange> {
        let now = Self::take_with(&self.root, self.hasher.clone(), self.max_files_per_folder);
        let paths: BTreeSet<&String> = self.files.keys().chain(now.files.keys()).collect();
        let files: Vec<ChangedSettingsFile> = paths
            .into_iter()
            .filter_map(|path| {
                let before = self.files.get(path);
                let after = now.files.get(path);
                // Absence past a scan's cutoff can't establish an addition or deletion.
                if !self.checked(path) || !now.checked(path) || same(before, after, &self.hasher) {
                    return None;
                }
                let display = redact(path);
                let saved = before.map(Seen::content);
                let protected = display != *path
                    || saved
                        .as_ref()
                        .is_some_and(|content| content.sensitive(&redact));
                Some(ChangedSettingsFile {
                    diff: file_diff(&display, before, after, &redact),
                    path: display,
                    before: if protected {
                        Some(SettingsFileContent::Sensitive)
                    } else {
                        saved
                    },
                })
            })
            .collect();
        let truncated: BTreeMap<_, _> = self
            .truncated
            .keys()
            .chain(now.truncated.keys())
            .map(|folder| (folder.clone(), !self.truncated.contains_key(folder)))
            .collect();
        (!files.is_empty() || !truncated.is_empty())
            .then_some(AgentSettingsChange { files, truncated })
    }

    fn checked(&self, path: &str) -> bool {
        let folder = path.split('/').next().unwrap_or(path);
        self.truncated
            .get(folder)
            .is_none_or(|cutoff| Path::new(path) < cutoff)
    }
}

/// Reads the agents' settings under a working directory into a snapshot.
struct Walk<'a> {
    root: &'a Path,
    hasher: &'a RandomState,
    files: BTreeMap<String, Seen>,
    kept_bytes: u64,
}

impl<'a> Walk<'a> {
    fn new(root: &'a Path, hasher: &'a RandomState) -> Self {
        Self {
            root,
            hasher,
            files: BTreeMap::new(),
            kept_bytes: 0,
        }
    }

    /// Stops at the first file beyond this folder's budget. Empty directories don't count.
    fn visit(&mut self, relative: &str, end: usize) -> Option<PathBuf> {
        if relative == ".claude/worktrees" {
            return None;
        }
        let path = self.root.join(relative);
        let metadata = fs::symlink_metadata(&path).ok()?;
        let kind = metadata.file_type();
        if (kind.is_file() || kind.is_symlink())
            && self.files.len() >= end
            && relative != ROOT_MCP_JSON_PATH
        {
            return Some(PathBuf::from(relative));
        }
        if kind.is_symlink() {
            if let Ok(target) = fs::read_link(&path) {
                self.files.insert(relative.to_owned(), Seen::Link(target));
            }
        } else if kind.is_dir() {
            let entries = fs::read_dir(&path).ok()?;
            let mut names: Vec<String> = entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            return names
                .into_iter()
                .find_map(|name| self.visit(&format!("{relative}/{name}"), end));
        } else if kind.is_file() {
            let len = metadata.len();
            let content = if len <= MAX_KEPT_FILE_BYTES && self.kept_bytes + len <= MAX_KEPT_BYTES {
                let bytes = fs::read(&path).ok()?;
                self.kept_bytes += bytes.len() as u64;
                Kept::Whole(bytes)
            } else {
                fingerprint(&path, self.hasher).ok()?
            };
            self.files.insert(
                relative.to_owned(),
                Seen::File {
                    content,
                    executable: metadata_is_executable(&metadata),
                    mode: file_mode(&metadata),
                },
            );
        }
        None
    }
}

#[cfg(unix)]
fn file_mode(metadata: &fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    Some(metadata.mode() & 0o777)
}

#[cfg(not(unix))]
fn file_mode(_: &fs::Metadata) -> Option<u32> {
    None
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
                mode: a_mode,
            }),
            Some(Seen::File {
                content: b,
                executable: b_exec,
                mode: b_mode,
            }),
        ) => {
            a_exec == b_exec
                && a_mode.zip(*b_mode).is_none_or(|(a, b)| a == b)
                && same_content(a, b, hasher)
        }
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
                mode,
            } => match String::from_utf8(bytes.clone()) {
                Ok(text) => SettingsFileContent::Text {
                    text,
                    executable: *executable,
                    mode: *mode,
                },
                Err(_) => SettingsFileContent::Bytes {
                    bytes: bytes.clone(),
                    executable: *executable,
                    mode: *mode,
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
    /// Each folder that exceeded the scan limit. True if it first exceeded it during a turn
    /// covered by this change, in which case even an empty file diff needs review.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub truncated: BTreeMap<String, bool>,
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
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<u32>,
    },
    Bytes {
        bytes: Vec<u8>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        executable: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<u32>,
    },
    /// A symbolic link to `target`.
    Link { target: String },
    /// A file too large for Bruk to have kept, which can't be put back.
    TooLarge,
    /// The path or original content contained a credential. No undo copy was kept.
    Sensitive,
    /// More than one parallel lane had changed the file, each change kept by then, when a later
    /// change to it came in with theirs at the join: no one version was there before (BRUK-924).
    Merged,
}

impl AgentSettingsChange {
    /// Whether the turn changed a checked file or pushed a settings folder past the limit.
    pub fn requires_review(&self) -> bool {
        !self.files.is_empty() || self.truncated.values().any(|&new| new)
    }

    /// Include every scan limit in the transcript, review prompt or Undo result.
    pub fn with_limit_notes(&self, mut message: String) -> String {
        for folder in self.truncated.keys() {
            if !message.is_empty() {
                message.push(' ');
            }
            message.push_str(&format!(
                "`{folder}` had more files than Bruk could check. Changes past the limit aren't shown or undone."
            ));
        }
        message
    }

    /// Describe the checked changes and scan limits. Include the prompt only if review is needed.
    pub fn review_notice(&self, agent: &str, review_prompt: &str) -> String {
        let mut message = self.with_limit_notes(if self.files.is_empty() {
            String::new()
        } else {
            format!(
                "{agent} changed the agents' settings, hooks or rules: {}.",
                self.listed()
            )
        });
        if self.requires_review() {
            message.push(' ');
            message.push_str(review_prompt);
        }
        message
    }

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
        self.merge_limits(later.truncated);
        for file in later.files {
            match self.files.iter().position(|kept| kept.path == file.path) {
                None => self.files.push(file),
                Some(index) => {
                    let before = self.files[index].before.clone();
                    if matches!(
                        before,
                        Some(SettingsFileContent::Sensitive | SettingsFileContent::Merged)
                    ) {
                        self.files[index].diff = file.diff;
                        continue;
                    }
                    let mut walk = Walk::new(working_dir, &hasher);
                    walk.visit(&file.path, 1);
                    let now = walk.files.remove(&file.path);
                    let was = before.as_ref().and_then(SettingsFileContent::seen);
                    if before
                        .as_ref()
                        .is_some_and(|before| matches!(before, SettingsFileContent::TooLarge))
                        || !same(was.as_ref(), now.as_ref(), &hasher)
                    {
                        self.files[index].diff =
                            file_diff(&file.path, was.as_ref(), now.as_ref(), str::to_owned);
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
        self.merge_limits(later.truncated);
        for file in later.files {
            match self.files.iter_mut().find(|kept| kept.path == file.path) {
                Some(kept) => kept.diff = file.diff,
                None => self.files.push(file),
            }
        }
        self.files.sort_by(|a, b| a.path.cmp(&b.path));
    }

    fn merge_limits(&mut self, later: BTreeMap<String, bool>) {
        for (folder, new) in later {
            *self.truncated.entry(folder).or_default() |= new;
        }
    }
}

impl SettingsFileContent {
    /// What Git has of a file, which is its content and whether it's executable, without anything
    /// `redact` finds a credential in.
    pub fn from_git(bytes: Vec<u8>, executable: bool, redact: impl Fn(&str) -> String) -> Self {
        if bytes.len() as u64 > MAX_KEPT_FILE_BYTES {
            return Self::TooLarge;
        }
        let content = Seen::File {
            content: Kept::Whole(bytes),
            executable,
            mode: None,
        }
        .content();
        if content.sensitive(redact) {
            Self::Sensitive
        } else {
            content
        }
    }

    /// Whether Bruk has a copy of it to put back.
    pub fn is_kept(&self) -> bool {
        matches!(
            self,
            Self::Text { .. } | Self::Bytes { .. } | Self::Link { .. }
        )
    }

    /// Whether two versions of a file, `None` for no file, are the same one. Those Bruk kept no copy
    /// of never are.
    pub fn same_version(a: Option<&Self>, b: Option<&Self>) -> bool {
        let seen = |content: Option<&Self>| match content {
            None => Some(None),
            Some(content) => content.seen().map(Some),
        };
        match (seen(a), seen(b)) {
            (Some(a), Some(b)) => same(a.as_ref(), b.as_ref(), &RandomState::new()),
            _ => false,
        }
    }

    fn sensitive(&self, redact: impl Fn(&str) -> String) -> bool {
        match self {
            Self::Text { text, .. } | Self::Link { target: text } => redact(text) != *text,
            Self::Bytes { bytes, .. } => {
                let text = String::from_utf8_lossy(bytes);
                redact(&text) != text
            }
            Self::TooLarge | Self::Sensitive | Self::Merged => false,
        }
    }

    /// What a snapshot would see of it, when it was kept.
    fn seen(&self) -> Option<Seen> {
        match self {
            Self::Text {
                text,
                executable,
                mode,
            } => Some(Seen::File {
                mode: *mode,
                content: Kept::Whole(text.clone().into_bytes()),
                executable: *executable,
            }),
            Self::Bytes {
                bytes,
                executable,
                mode,
            } => Some(Seen::File {
                mode: *mode,
                content: Kept::Whole(bytes.clone()),
                executable: *executable,
            }),
            Self::Link { target } => Some(Seen::Link(PathBuf::from(target))),
            Self::TooLarge | Self::Sensitive | Self::Merged => None,
        }
    }
}

/// How a file changed, as a run's Diff tab shows a file: its lines, for text, or what changed
/// about it otherwise.
fn file_diff(
    path: &str,
    before: Option<&Seen>,
    after: Option<&Seen>,
    redact: impl Fn(&str) -> String,
) -> DiffFileChange {
    let note = |hunk_header: &str| DiffFileChange {
        path: path.to_owned(),
        hunk_header: hunk_header.to_owned(),
        ..DiffFileChange::default()
    };
    match (shown(before), shown(after)) {
        (Shown::TooLarge, _) | (_, Shown::TooLarge) => note("Too large for Bruk to show"),
        (Shown::Binary, _) | (_, Shown::Binary) => note("Binary file changed"),
        (Shown::Text(old), Shown::Text(new)) => {
            let mut diff = line_diff(path, &redact(&old), &redact(&new));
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
                    (
                        Some(Seen::File {
                            mode: Some(old), ..
                        }),
                        Some(Seen::File {
                            mode: Some(new), ..
                        }),
                    ) if old != new => {
                        format!("Permissions changed from {old:04o} to {new:04o}")
                    }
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
                executable: false,
                mode: file_mode(&fs::metadata(root.join(".claude/settings.json")).unwrap()),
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
                executable: false,
                mode: file_mode(&fs::metadata(root.join(".claude/settings.json")).unwrap()),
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
    fn each_settings_folder_has_its_own_limit() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for name in ["a", "b", "c"] {
            write(root, &format!(".claude/{name}"), "x");
        }
        let paths = [
            ".agents/hooks.json",
            ".codex/config.toml",
            ".gemini/settings.json",
            ".mcp.json",
        ];
        for path in paths {
            write(root, path, "before");
        }
        let snapshot = AgentSettingsSnapshot::take_with(root, RandomState::new(), 2);
        let warning = snapshot.changes().unwrap();
        assert!(!warning.requires_review());
        assert_eq!(warning.truncated.get(".claude"), Some(&false));
        assert!(warning.files.is_empty());
        assert!(
            !warning
                .review_notice("Claude", "Review required.")
                .contains("Review required.")
        );
        for path in paths {
            write(root, path, "after");
        }
        let change = snapshot.changes().unwrap();
        assert!(change.requires_review());
        assert_eq!(change.paths().collect::<Vec<_>>(), paths);
        change.undo(root).unwrap();
        for path in paths {
            assert_eq!(read(root, path).as_deref(), Some("before"));
        }
        assert!(root.join(".claude/c").is_file());
    }

    #[test]
    fn only_new_truncation_needs_review_and_undo_leaves_unchecked_files_alone() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for path in [".claude/a", ".claude/b"] {
            write(root, path, "old");
        }
        let before = AgentSettingsSnapshot::take_with(root, RandomState::new(), 2);
        assert!(before.changes().is_none(), "exactly at the limit");
        write(root, ".claude/c", "unchecked");
        let change = before.changes().unwrap();
        assert!(change.requires_review());
        assert_eq!(change.truncated.get(".claude"), Some(&true));
        assert!(change.files.is_empty());
        let saved = serde_json::to_string(&change).unwrap();
        let restored: AgentSettingsChange = serde_json::from_str(&saved).unwrap();
        assert_eq!(change, restored);
        restored.undo(root).unwrap();
        assert_eq!(read(root, ".claude/c").as_deref(), Some("unchecked"));

        let warning = AgentSettingsSnapshot::take_with(root, RandomState::new(), 2)
            .changes()
            .unwrap();
        for merge in [true, false] {
            let mut pending = change.clone();
            if merge {
                pending.merge(warning.clone(), root);
            } else {
                pending.absorb(warning.clone());
            }
            assert_eq!(pending, change);
            let mut earlier = warning.clone();
            if merge {
                earlier.merge(change.clone(), root);
            } else {
                earlier.absorb(change.clone());
            }
            assert_eq!(earlier, change);
        }
    }

    #[test]
    fn crossing_the_cutoff_never_turns_an_unchecked_file_into_an_addition_or_removal() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, ".claude/a-b", "original");
        let before = AgentSettingsSnapshot::take_with(root, RandomState::new(), 1);
        // Directory "a" sorts before "a-b" in the walk, even though '/' sorts after '-'.
        write(root, ".claude/a/file", "new");
        let change = before.changes().unwrap();
        assert_eq!(change.paths().collect::<Vec<_>>(), [".claude/a/file"]);
        let during = AgentSettingsSnapshot::take_with(root, RandomState::new(), 1);
        change.undo(root).unwrap();
        let reverse = during.changes().unwrap();
        assert_eq!(reverse.paths().collect::<Vec<_>>(), [".claude/a/file"]);
        reverse.undo(root).unwrap();
        assert_eq!(read(root, ".claude/a-b").as_deref(), Some("original"));
    }

    #[test]
    fn claude_worktrees_never_count_toward_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, ".claude/worktrees/one/.claude/settings.json", "x");
        write(root, ".claude/z/settings.json", "tracked");
        let snapshot = AgentSettingsSnapshot::take_with(root, RandomState::new(), 1);
        write(root, ".claude/worktrees/two/.mcp.json", "another checkout");
        assert!(snapshot.changes().is_none());
        write(root, ".claude/z/settings.json", "changed");
        let change = snapshot.changes().unwrap();
        assert_eq!(
            change.paths().collect::<Vec<_>>(),
            [".claude/z/settings.json"]
        );
        assert!(change.truncated.is_empty());
    }

    #[test]
    fn restoring_a_file_cannot_remove_unchecked_contents_of_a_directory_in_its_place() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, ".claude/hook", "original");
        let snapshot = AgentSettingsSnapshot::take_with(root, RandomState::new(), 1);
        fs::remove_file(root.join(".claude/hook")).unwrap();
        write(root, ".claude/hook/nested/a", "added");
        write(root, ".claude/hook/nested/b", "unchecked");
        let change = snapshot.changes().unwrap();
        let error = change.undo(root).unwrap_err();
        assert!(
            error.contains("couldn't put back `.claude/hook`"),
            "{error}"
        );
        assert!(!root.join(".claude/hook/nested/a").exists());
        assert_eq!(
            read(root, ".claude/hook/nested/b").as_deref(),
            Some("unchecked")
        );
        fs::rename(root.join(".claude/hook/nested/b"), root.join("kept")).unwrap();
        change.undo(root).unwrap();
        assert_eq!(read(root, ".claude/hook").as_deref(), Some("original"));
    }

    /// A look at another copy of the files never leaves it through a link, and never takes a path
    /// it can't look at for one that isn't there (BRUK-924).
    #[cfg(unix)]
    #[test]
    fn a_copy_is_compared_within_itself_and_never_guessed_at() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        write(&root, ".claude/sub/saved", "before");
        let snapshot = AgentSettingsSnapshot::take(&root);
        write(&root, ".claude/sub/saved", "after");
        write(&root, ".claude/sub/added", "after");
        let change = snapshot.changes().unwrap();
        let both = vec![".claude/sub/added", ".claude/sub/saved"];
        assert_eq!(change.differing_in(&root), Ok(both));

        let copy = dir.path().join("copy");
        fs::create_dir(&copy).unwrap();
        assert_eq!(change.differing_in(&copy), Ok(vec![".claude/sub/saved"]));
        write(&copy, ".claude/sub/saved", "before");
        assert_eq!(change.differing_in(&copy), Ok(vec![]));
        fs::write(copy.join(".claude/sub/added"), "after").unwrap();
        assert_eq!(change.differing_in(&copy), Ok(vec![".claude/sub/added"]));

        // The linked folder has the files just as they were, but it isn't the copy's.
        let linked = dir.path().join("linked");
        fs::create_dir_all(linked.join(".claude")).unwrap();
        let outside = dir.path().join("outside");
        write(&outside, "saved", "before");
        symlink(&outside, linked.join(".claude/sub")).unwrap();
        let error = change.differing_in(&linked).unwrap_err();
        assert!(error.contains("is a symbolic link"), "{error}");

        let sub = copy.join(".claude/sub");
        fs::set_permissions(&sub, fs::Permissions::from_mode(0o000)).unwrap();
        let hidden = change.differing_in(&copy);
        fs::set_permissions(&sub, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(hidden.is_err(), "{hidden:?}");
        assert!(change.differing_in(&dir.path().join("gone")).is_err());
    }

    /// The run can fail to go on after an Undo, and the same change is undone again (BRUK-924). That
    /// works for files, folders and links that took each other's place, and after an Undo that got
    /// only partway, and it leaves what else is there alone.
    #[cfg(unix)]
    #[test]
    fn undoing_again_leaves_what_is_back_as_it_is() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        let outside = dir.path().join("outside");
        write(&outside, "kept", "outside");
        // A folder, a file and a link, each to be replaced by another kind.
        write(&root, ".claude/settings.json", "{}\n");
        fs::set_permissions(
            root.join(".claude/settings.json"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        write(&root, ".codex/hook", "original");
        fs::create_dir_all(root.join(".agents")).unwrap();
        symlink(&outside, root.join(".agents/rules")).unwrap();
        let snapshot = AgentSettingsSnapshot::take(&root);
        let replace = || {
            fs::remove_dir_all(root.join(".claude")).unwrap();
            symlink(&outside, root.join(".claude")).unwrap();
            fs::remove_file(root.join(".codex/hook")).unwrap();
            write(&root, ".codex/hook/nested/added", "added");
            fs::remove_file(root.join(".agents/rules")).unwrap();
            write(&root, ".agents/rules/added", "added");
        };
        replace();
        let change = snapshot.changes().unwrap();
        let saved = serde_json::to_string(&change).unwrap();
        let change: AgentSettingsChange = serde_json::from_str(&saved).unwrap();
        for _ in 0..3 {
            change.undo(&root).unwrap();
            assert_eq!(snapshot.changes(), None);
            assert_eq!(change.differing_in(&root), Ok(vec![]));
            assert_eq!(read(&outside, "kept").as_deref(), Some("outside"));
            write(&root, ".claude/later", "mine");
            assert_eq!(read(&root, ".claude/later").as_deref(), Some("mine"));
            change.undo(&root).unwrap();
            assert_eq!(read(&root, ".claude/later").as_deref(), Some("mine"));
            fs::remove_file(root.join(".claude/later")).unwrap();
        }

        // One file is in the way the first time, after the others are back.
        replace();
        write(&root, ".codex/hook/nested/mine", "mine");
        let error = change.undo(&root).unwrap_err();
        assert!(error.contains("couldn't put back `.codex/hook`"), "{error}");
        assert_eq!(change.differing_in(&root), Ok(vec![".codex/hook"]));
        fs::remove_file(root.join(".codex/hook/nested/mine")).unwrap();
        change.undo(&root).unwrap();
        assert_eq!(snapshot.changes(), None);
    }

    #[cfg(unix)]
    #[test]
    fn undo_reports_a_replaced_parent_for_both_removal_and_restore() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        let outside = dir.path().join("outside");
        write(&root, ".claude/sub/saved", "before");
        let snapshot = AgentSettingsSnapshot::take(&root);
        write(&root, ".claude/sub/saved", "modified");
        write(&root, ".claude/sub/added", "added");
        let change = snapshot.changes().unwrap();
        fs::rename(root.join(".claude/sub"), &outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join(".claude/sub")).unwrap();
        let err = change.undo(&root).unwrap_err();
        assert!(err.contains("couldn't remove `.claude/sub/added`"), "{err}");
        assert!(
            err.contains("couldn't put back `.claude/sub/saved`"),
            "{err}"
        );
        assert_eq!(read(&outside, "added").as_deref(), Some("added"));
        assert_eq!(read(&outside, "saved").as_deref(), Some("modified"));
        assert!(root.join(".claude/sub").is_symlink());
    }

    #[cfg(unix)]
    #[test]
    fn undo_restores_private_and_executable_modes_including_permission_only_changes() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, ".mcp.json", "private");
        write(root, ".claude/hooks/check", "");
        let private = root.join(".mcp.json");
        let hook = root.join(".claude/hooks/check");
        fs::write(&hook, [0xff]).unwrap();
        fs::set_permissions(&private, fs::Permissions::from_mode(0o600)).unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o751)).unwrap();
        let snapshot = AgentSettingsSnapshot::take(root);
        fs::set_permissions(&private, fs::Permissions::from_mode(0o640)).unwrap();
        fs::remove_file(&hook).unwrap();
        let change = snapshot.changes().unwrap();
        assert_eq!(
            change.paths().collect::<Vec<_>>(),
            [".claude/hooks/check", ".mcp.json"]
        );
        assert_eq!(
            change.files[1].diff.hunk_header,
            "Permissions changed from 0600 to 0640"
        );
        let saved = serde_json::to_string(&change).unwrap();
        let change: AgentSettingsChange = serde_json::from_str(&saved).unwrap();
        change.undo(root).unwrap();
        assert_eq!(fs::read(&hook).unwrap(), [0xff]);
        assert_eq!(file_mode(&fs::metadata(&hook).unwrap()), Some(0o751));
        assert_eq!(file_mode(&fs::metadata(&private).unwrap()), Some(0o600));
        assert!(snapshot.changes().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn legacy_records_compare_and_restore_using_the_executable_flag() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let hasher = RandomState::new();
        for old in [
            serde_json::json!({"kind":"text", "text":"hook", "executable":true}),
            serde_json::json!({"kind":"bytes", "bytes":[104,111,111,107], "executable":true}),
        ] {
            let saved = serde_json::json!({"files":[{
                "path":".mcp.json", "before":old, "diff":DiffFileChange::default()
            }]});
            let change: AgentSettingsChange = serde_json::from_value(saved).unwrap();
            change.undo(root).unwrap();
            let was = change.files[0].before.as_ref().unwrap().seen();
            let now = AgentSettingsSnapshot::take_with(root, hasher.clone(), 1);
            assert!(same(was.as_ref(), now.files.get(".mcp.json"), &hasher));
            assert!(metadata_is_executable(
                &fs::metadata(root.join(".mcp.json")).unwrap()
            ));
        }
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
            truncated: BTreeMap::new(),
            files: vec![
                ChangedSettingsFile {
                    path: "../outside.txt".to_owned(),
                    before: Some(SettingsFileContent::Text {
                        text: "x".to_owned(),
                        executable: false,
                        mode: None,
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
