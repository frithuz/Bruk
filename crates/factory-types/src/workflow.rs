//! Shared workflow, sandbox, issue-source, and unified-diff types.

use serde::{Deserialize, Serialize};

/// The id of the issue source Bruk's GitHub module contributes, which projects use unless they
/// pick another.
pub const GITHUB_ISSUE_SOURCE: &str = "github";

/// The id of the issue source Bruk's It's a Plan module contributes.
pub const ITS_A_PLAN_ISSUE_SOURCE: &str = "itsaplan";

/// Where a project takes its work from.
///
/// Saved as `{ "module": "<source id>" }`. Settings saved before issue sources came from modules
/// say `"git_hub_issues"`, which is GitHub's module source now, or `"its_a_plan"`, the placeholder
/// Bruk showed before It's a Plan had a module, which is that module's source now. The `"module"`
/// (once `"extension"`) placeholder could never be picked, so it reads as GitHub's.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum IssueSourceKind {
    /// An issue source a module contributes (`issues.backend`), by its id (`github`).
    Module(String),
}

impl Default for IssueSourceKind {
    fn default() -> Self {
        Self::github()
    }
}

impl IssueSourceKind {
    /// GitHub Issues, from Bruk's GitHub module.
    pub fn github() -> Self {
        Self::Module(GITHUB_ISSUE_SOURCE.to_owned())
    }

    /// The id of the module's issue source (`github`).
    pub fn module_source(&self) -> &str {
        match self {
            Self::Module(id) => id,
        }
    }

    /// Whether this is the module issue source `id`.
    pub fn is_source(&self, id: &str) -> bool {
        self.module_source() == id
    }

    /// Whether a pull request a run opens can close the run's issue when it's merged ("Closes
    /// #N"), which names an issue of the pull request's repository: only GitHub Issues' issues are
    /// that.
    pub fn pull_requests_close_issues(&self) -> bool {
        self.is_source(GITHUB_ISSUE_SOURCE)
    }
}

impl Serialize for IssueSourceKind {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        match self {
            Self::Module(id) => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("module", id)?;
                map.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for IssueSourceKind {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Saved {
            Name(String),
            Module { module: String },
        }
        Ok(match Saved::deserialize(deserializer)? {
            Saved::Name(name) => match name.as_str() {
                "its_a_plan" => Self::Module(ITS_A_PLAN_ISSUE_SOURCE.to_owned()),
                "git_hub_issues" | "module" | "extension" => Self::github(),
                other => {
                    return Err(serde::de::Error::unknown_variant(
                        other,
                        &["its_a_plan", "git_hub_issues"],
                    ));
                }
            },
            Saved::Module { module } => Self::Module(module),
        })
    }
}

/// Sign-in method used by the GitHub Issues source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueSourceAuthMode {
    #[default]
    GitHubCli,
    PersonalToken,
}

/// Sandbox policy applied to agent steps running inside the project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectSandboxMode {
    ReadOnly,
    #[default]
    WorkspaceWrite,
    FullAccess,
}

impl ProjectSandboxMode {
    pub const ALL: &'static [Self] = &[Self::ReadOnly, Self::WorkspaceWrite, Self::FullAccess];

    pub fn label(self) -> &'static str {
        match self {
            Self::ReadOnly => "Read-only",
            Self::WorkspaceWrite => "Workspace write",
            Self::FullAccess => "Full access",
        }
    }

    /// The narrower of the two modes: read-only, then workspace write, then full access.
    pub fn narrowest(self, other: Self) -> Self {
        let rank = |mode: Self| match mode {
            Self::ReadOnly => 0,
            Self::WorkspaceWrite => 1,
            Self::FullAccess => 2,
        };
        if rank(other) < rank(self) {
            other
        } else {
            self
        }
    }
}

/// How a loop container determines repetition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoopRepeatMode {
    UntilCheckPasses,
    ForEachItem,
    FixedCount,
}

impl LoopRepeatMode {
    pub const ALL: &'static [Self] = &[Self::UntilCheckPasses, Self::ForEachItem, Self::FixedCount];

    pub fn title(self) -> &'static str {
        match self {
            Self::UntilCheckPasses => "Until a check passes",
            Self::ForEachItem => "For each item in a list",
            Self::FixedCount => "A fixed number of times",
        }
    }

    pub fn hint(self) -> Option<&'static str> {
        match self {
            Self::UntilCheckPasses => Some("retry loop"),
            Self::ForEachItem => Some("e.g. each failing test"),
            Self::FixedCount => None,
        }
    }

    pub fn test_id(self) -> &'static str {
        match self {
            Self::UntilCheckPasses => "wfe-repeat-until",
            Self::ForEachItem => "wfe-repeat-foreach",
            Self::FixedCount => "wfe-repeat-fixed",
        }
    }

    pub fn badge_prefix(self) -> &'static str {
        match self {
            Self::UntilCheckPasses => "Repeat until",
            Self::ForEachItem => "For each",
            Self::FixedCount => "Repeat fixed",
        }
    }
}

/// The output of a step a condition reads: a loop's exit conditions and a branch's cases read
/// them alike (BRUK-173). Any output the step gives: its exit code, stdout, stderr, `output` and
/// `status`, a gate's `choice`, or one of a module step type's own outputs, by name.
///
/// Written as the output's name (`exit_code`, `output`, `summary`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ExitField {
    ExitCode,
    Stdout,
    Stderr,
    /// What the step gives as its `output`: an agent's reply, a command's output, a gate's note
    /// (BRUK-173).
    Output,
    /// `ok`, or `failed` once the step failed.
    Status,
    /// What a person picked at an approval gate (BRUK-171): `approve`, `request_changes`, or
    /// the id of one of the gate's own [`GateChoice`]s. Other steps give none.
    Choice,
    /// Another output the step gives, by its name: one a module step's type declares (BRUK-173).
    Named(String),
}

impl ExitField {
    /// The outputs every step Bruk runs itself gives, as the editor offers them.
    pub const ALL: &'static [Self] = &[
        Self::ExitCode,
        Self::Stdout,
        Self::Stderr,
        Self::Output,
        Self::Status,
        Self::Choice,
    ];

    /// Its name, as a workflow writes it and `{{ steps.<id>.<name> }}` reads it.
    pub fn value(&self) -> &str {
        match self {
            Self::ExitCode => "exit_code",
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
            Self::Output => "output",
            Self::Status => "status",
            Self::Choice => "choice",
            Self::Named(name) => name,
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Self::ExitCode => "exit code",
            other => other.value(),
        }
    }

    /// The output named `value`: one every step gives, or another by its name. Empty, it is the
    /// exit code.
    pub fn from_value(value: &str) -> Self {
        match value.trim() {
            "" | "exit_code" => Self::ExitCode,
            "stdout" => Self::Stdout,
            "stderr" => Self::Stderr,
            "output" => Self::Output,
            "status" => Self::Status,
            "choice" => Self::Choice,
            other => Self::Named(other.to_owned()),
        }
    }
}

impl Serialize for ExitField {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.value())
    }
}

impl<'de> Deserialize<'de> for ExitField {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        if name.trim().is_empty() {
            return Err(serde::de::Error::custom(
                "a condition's `field` names one of the step's outputs",
            ));
        }
        Ok(Self::from_value(&name))
    }
}

/// One of an approval gate's own choices (BRUK-171), which it offers in place of Approve and
/// Request Changes: the `label` people pick it by in the Inbox and the run view, and the `id`
/// the gate gives as its `choice` once they do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GateChoice {
    pub id: String,
    pub label: String,
    /// For a choice of a parallel block's lane, which a gate written `choices: lanes` offers
    /// (BRUK-178): the files the lane changed, each with how many lines it gained and lost but
    /// not what changed in it, which the Inbox and the run view show under the choice. Bruk fills
    /// it in; a workflow that writes it doesn't load.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<DiffFileChange>,
}

/// Comparison operator for a loop exit condition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExitOperator {
    Equals,
    NotEquals,
    Contains,
    LessThan,
}

impl ExitOperator {
    pub const ALL: &'static [Self] = &[
        Self::Equals,
        Self::NotEquals,
        Self::Contains,
        Self::LessThan,
    ];

    pub fn value(self) -> &'static str {
        match self {
            Self::Equals => "eq",
            Self::NotEquals => "neq",
            Self::Contains => "contains",
            Self::LessThan => "lt",
        }
    }

    pub fn symbol(self) -> &'static str {
        match self {
            Self::Equals => "=",
            Self::NotEquals => "!=",
            Self::Contains => "~",
            Self::LessThan => "<",
        }
    }

    pub fn from_value(value: &str) -> Self {
        match value {
            "neq" => Self::NotEquals,
            "contains" => Self::Contains,
            "lt" => Self::LessThan,
            _ => Self::Equals,
        }
    }
}

/// Delay between consecutive loop attempts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoopWaitBetween {
    None,
    FiveSeconds,
    FifteenSeconds,
    ThirtySeconds,
    OneMinute,
}

impl LoopWaitBetween {
    pub const ALL: &'static [Self] = &[
        Self::None,
        Self::FiveSeconds,
        Self::FifteenSeconds,
        Self::ThirtySeconds,
        Self::OneMinute,
    ];

    pub fn value(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::FiveSeconds => "5s",
            Self::FifteenSeconds => "15s",
            Self::ThirtySeconds => "30s",
            Self::OneMinute => "1m",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::FiveSeconds => "5 seconds",
            Self::FifteenSeconds => "15 seconds",
            Self::ThirtySeconds => "30 seconds",
            Self::OneMinute => "1 minute",
        }
    }

    /// How long a run waits before each attempt of the loop after the first, in seconds.
    pub fn seconds(self) -> u64 {
        match self {
            Self::None => 0,
            Self::FiveSeconds => 5,
            Self::FifteenSeconds => 15,
            Self::ThirtySeconds => 30,
            Self::OneMinute => 60,
        }
    }

    pub fn from_value(value: &str) -> Self {
        match value {
            "5s" => Self::FiveSeconds,
            "15s" => Self::FifteenSeconds,
            "30s" => Self::ThirtySeconds,
            "1m" => Self::OneMinute,
            _ => Self::None,
        }
    }
}

/// Line polarity inside a unified diff hunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffLineKind {
    Context,
    Added,
    Removed,
}

/// One line inside a file diff preview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub text: String,
}

/// One modified file shown in a run's or chat's Diff tab. A field missing from a saved run
/// takes its default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiffFileChange {
    pub path: String,
    pub additions: usize,
    pub deletions: usize,
    pub hunk_header: String,
    pub lines: Vec<DiffLine>,
}

impl DiffFileChange {
    /// The file's path and how many lines it gained and lost, without what changed in it, as a
    /// run's history keeps it.
    pub fn without_contents(&self) -> Self {
        Self {
            path: self.path.clone(),
            additions: self.additions,
            deletions: self.deletions,
            hunk_header: String::new(),
            lines: Vec::new(),
        }
    }
}

/// Parses a unified git diff string into structured [`DiffFileChange`] entries.
///
/// A file's path is the one it has after the change, without git's `b/` prefix: from its
/// `rename to` or `copy to` line, else its `+++` line, else its `diff --git` header. Paths
/// with spaces come out whole, and paths git quotes (`"b/caf\303\251.txt"`) are decoded.
/// `---` and `+++` lines are file headers only before the file's first `@@` hunk; in a
/// hunk they are a removed or added line that starts with `--` or `++`.
pub fn parse_unified_diff(raw: &str) -> Vec<DiffFileChange> {
    let mut files = Vec::new();
    let mut current: Option<DiffFileChange> = None;
    // Whether the current file's first hunk has started. Before it, every line is a header.
    let mut in_hunks = false;

    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            if let Some(prev) = current.take() {
                files.push(prev);
            }
            current = Some(DiffFileChange {
                path: diff_header_path(rest),
                additions: 0,
                deletions: 0,
                hunk_header: String::new(),
                lines: Vec::new(),
            });
            in_hunks = false;
            continue;
        }
        let Some(file) = current.as_mut() else {
            continue;
        };
        if line.starts_with("@@ ") {
            if file.hunk_header.is_empty() {
                file.hunk_header = line.to_owned();
            }
            in_hunks = true;
            continue;
        }
        if !in_hunks {
            if let Some(path) = extended_header_path(line) {
                file.path = path;
            }
            continue;
        }
        if let Some(added) = line.strip_prefix('+') {
            file.additions += 1;
            if file.lines.len() < 120 {
                file.lines.push(DiffLine {
                    kind: DiffLineKind::Added,
                    text: added.to_owned(),
                });
            }
        } else if let Some(removed) = line.strip_prefix('-') {
            file.deletions += 1;
            if file.lines.len() < 120 {
                file.lines.push(DiffLine {
                    kind: DiffLineKind::Removed,
                    text: removed.to_owned(),
                });
            }
        } else if let Some(ctx_line) = line.strip_prefix(' ')
            && file.lines.len() < 120
        {
            file.lines.push(DiffLine {
                kind: DiffLineKind::Context,
                text: ctx_line.to_owned(),
            });
        }
    }

    if let Some(last) = current {
        files.push(last);
    }
    files
}

/// The path after the change named by a `diff --git a/<old> b/<new>` header, `rest` being
/// what follows `diff --git `.
///
/// git quotes a path with special characters but not one with spaces, so an unquoted header
/// is split where both halves name the same path. A rename's unquoted header can't always be
/// split that way: it is split at the first ` b/`, and the `rename to` line that follows
/// corrects it.
fn diff_header_path(rest: &str) -> String {
    let new = if let Some((_, after_old)) = unquote_git_path(rest) {
        after_old.strip_prefix(' ').unwrap_or(after_old)
    } else if let Some(quote) = rest.find('"') {
        // An unquoted path holds no quote, so the new path is the quoted one.
        &rest[quote..]
    } else if let Some(path) = same_path_twice(rest) {
        return path.to_owned();
    } else {
        rest.find(" b/").map_or(rest, |space| &rest[space + 1..])
    };
    let path = unquote_git_path(new).map_or_else(|| new.to_owned(), |(path, _)| path);
    match path.strip_prefix("b/") {
        Some(stripped) => stripped.to_owned(),
        None => path,
    }
}

/// The path in an unquoted `a/<path> b/<path>` header, the same path on both sides.
fn same_path_twice(rest: &str) -> Option<&str> {
    if rest.len().is_multiple_of(2) {
        return None;
    }
    let (old, new) = rest.split_at_checked(rest.len() / 2)?;
    let new = new.strip_prefix(' ')?;
    let path = new.strip_prefix("b/").unwrap_or(new);
    (old.strip_prefix("a/").unwrap_or(old) == path).then_some(path)
}

/// The path after the change named by a line in a file's headers, before its first hunk:
/// `rename to <path>`, `copy to <path>` or `+++ b/<path>`. A deleted file's `+++ /dev/null`
/// names none.
fn extended_header_path(line: &str) -> Option<String> {
    if let Some(name) = line
        .strip_prefix("rename to ")
        .or_else(|| line.strip_prefix("copy to "))
    {
        return Some(git_path(name));
    }
    let name = line.strip_prefix("+++ ")?;
    if name == "/dev/null" {
        return None;
    }
    let path = git_path(name);
    Some(match path.strip_prefix("b/") {
        Some(stripped) => stripped.to_owned(),
        None => path,
    })
}

/// A path git wrote at the end of a header line: decoded when quoted, and otherwise without
/// the tab git adds after a path that has a space in it.
fn git_path(name: &str) -> String {
    match unquote_git_path(name) {
        Some((path, _)) => path,
        None => name.strip_suffix('\t').unwrap_or(name).to_owned(),
    }
}

/// Decodes the path git quoted at the start of `text`, as it does a path with a quote, a
/// backslash, a control character or (with the default `core.quotePath`) a non-ASCII byte:
/// `"..."` with C escapes and octal bytes. Returns the path and what follows its closing
/// quote, or `None` when `text` doesn't start with a quoted path.
fn unquote_git_path(text: &str) -> Option<(String, &str)> {
    let body = text.strip_prefix('"')?;
    let bytes = body.as_bytes();
    let mut path = Vec::new();
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        at += 1;
        match byte {
            b'"' => return Some((String::from_utf8_lossy(&path).into_owned(), &body[at..])),
            b'\\' => {
                let &escaped = bytes.get(at)?;
                at += 1;
                path.push(match escaped {
                    b'a' => 0x07,
                    b'b' => 0x08,
                    b't' => b'\t',
                    b'n' => b'\n',
                    b'v' => 0x0b,
                    b'f' => 0x0c,
                    b'r' => b'\r',
                    b'"' | b'\\' => escaped,
                    // Three octal digits, at most \377.
                    b'0'..=b'3' => {
                        let digits = bytes.get(at - 1..at + 2)?;
                        at += 2;
                        digits.iter().try_fold(0u8, |value, &digit| {
                            matches!(digit, b'0'..=b'7').then(|| value * 8 + (digit - b'0'))
                        })?
                    }
                    _ => return None,
                });
            }
            _ => path.push(byte),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_loops_wait_between_attempts_is_as_long_as_its_label_says() {
        let waits: Vec<(&str, u64)> = LoopWaitBetween::ALL
            .iter()
            .map(|wait| (wait.label(), wait.seconds()))
            .collect();
        assert_eq!(
            waits,
            [
                ("None", 0),
                ("5 seconds", 5),
                ("15 seconds", 15),
                ("30 seconds", 30),
                ("1 minute", 60),
            ]
        );
    }

    /// A condition reads any output a step gives (BRUK-173): Bruk's own by their names, and any
    /// other, such as a module step type's, by its own.
    #[test]
    fn a_conditions_field_is_any_output_by_its_name() {
        for field in ExitField::ALL {
            let saved = serde_json::to_string(field).unwrap();
            assert_eq!(saved, format!("\"{}\"", field.value()));
            assert_eq!(&serde_json::from_str::<ExitField>(&saved).unwrap(), field);
        }
        assert_eq!(
            serde_json::from_str::<ExitField>("\"output\"").unwrap(),
            ExitField::Output
        );
        let named: ExitField = serde_json::from_str("\"summary\"").unwrap();
        assert_eq!(named, ExitField::Named("summary".to_owned()));
        assert_eq!(named.value(), "summary");
        assert_eq!(serde_json::to_string(&named).unwrap(), "\"summary\"");
        assert!(serde_json::from_str::<ExitField>("\" \"").is_err());
        assert_eq!(ExitField::from_value(""), ExitField::ExitCode);
        assert_eq!(ExitField::ExitCode.label(), "exit code");
    }

    fn paths(files: &[DiffFileChange]) -> Vec<&str> {
        files.iter().map(|file| file.path.as_str()).collect()
    }

    fn texts(file: &DiffFileChange) -> Vec<(DiffLineKind, &str)> {
        file.lines
            .iter()
            .map(|line| (line.kind, line.text.as_str()))
            .collect()
    }

    #[test]
    fn paths_with_spaces_come_out_whole() {
        // As git prints them: a tab after a `---` or `+++` path that has a space.
        let raw = [
            "diff --git a/empty new.txt b/empty new.txt",
            "new file mode 100644",
            "index 0000000..e69de29",
            "diff --git a/old name.txt b/new name.txt",
            "similarity index 100%",
            "rename from old name.txt",
            "rename to new name.txt",
            "diff --git a/docs b/notes.md b/notes.md",
            "similarity index 90%",
            "rename from docs b/notes.md",
            "rename to notes.md",
            "index 1111111..2222222 100644",
            "--- a/docs b/notes.md\t",
            "+++ b/notes.md",
            "@@ -1 +1 @@",
            "-old",
            "+new",
            "diff --git a/to delete.txt b/to delete.txt",
            "deleted file mode 100644",
            "index 286c5f5..0000000",
            "--- a/to delete.txt\t",
            "+++ /dev/null",
            "@@ -1 +0,0 @@",
            "-gone",
            "diff --git a/src dir/with space.rs b/src dir/with space.rs",
            "index 83eb7df..77f4ef5 100644",
            "--- a/src dir/with space.rs\t",
            "+++ b/src dir/with space.rs\t",
            "@@ -1,2 +1,2 @@",
            " keep",
            "-before",
            "+after",
        ]
        .join("\n");

        let files = parse_unified_diff(&raw);

        assert_eq!(
            paths(&files),
            [
                "empty new.txt",
                "new name.txt",
                "notes.md",
                "to delete.txt",
                "src dir/with space.rs",
            ]
        );
        let notes = &files[2];
        assert_eq!((notes.additions, notes.deletions), (1, 1));
        let deleted = &files[3];
        assert_eq!((deleted.additions, deleted.deletions), (0, 1));
        let edited = &files[4];
        assert_eq!((edited.additions, edited.deletions), (1, 1));
        assert_eq!(edited.hunk_header, "@@ -1,2 +1,2 @@");
        assert_eq!(
            texts(edited),
            [
                (DiffLineKind::Context, "keep"),
                (DiffLineKind::Removed, "before"),
                (DiffLineKind::Added, "after"),
            ]
        );
    }

    #[test]
    fn lines_that_start_like_file_headers_inside_a_hunk_are_content() {
        let raw = [
            "diff --git a/notes.md b/notes.md",
            "index 83eb7df..77f4ef5 100644",
            "--- a/notes.md",
            "+++ b/notes.md",
            "@@ -1,4 +1,4 @@",
            " keep",
            "--- removed",
            "-++ old",
            "+++ added",
            "+-- also",
            " end",
            "@@ -10,2 +10,2 @@",
            "--- b/notes.md",
            "+++ b/other.md",
            "\\ No newline at end of file",
        ]
        .join("\n");

        let files = parse_unified_diff(&raw);

        assert_eq!(paths(&files), ["notes.md"]);
        let file = &files[0];
        assert_eq!((file.additions, file.deletions), (3, 3));
        assert_eq!(file.hunk_header, "@@ -1,4 +1,4 @@");
        assert_eq!(
            texts(file),
            [
                (DiffLineKind::Context, "keep"),
                (DiffLineKind::Removed, "-- removed"),
                (DiffLineKind::Removed, "++ old"),
                (DiffLineKind::Added, "++ added"),
                (DiffLineKind::Added, "-- also"),
                (DiffLineKind::Context, "end"),
                (DiffLineKind::Removed, "-- b/notes.md"),
                (DiffLineKind::Added, "++ b/other.md"),
            ]
        );
    }

    #[test]
    fn quoted_paths_are_decoded() {
        // As git prints them with the default `core.quotePath`, then with it off.
        let raw = [
            r#"diff --git "a/caf\303\251.txt" "b/caf\303\251.txt""#,
            "index f2ad6c7..4bcfe98 100644",
            r#"--- "a/caf\303\251.txt""#,
            r#"+++ "b/caf\303\251.txt""#,
            "@@ -1 +1 @@",
            "-c",
            "+d",
            r#"diff --git "a/tab\tname.txt" "b/tab\tname.txt""#,
            "new file mode 100644",
            "index 0000000..e69de29",
            r#"diff --git a/plain.txt "b/plain\303\251.txt""#,
            "similarity index 100%",
            "rename from plain.txt",
            r#"rename to "plain\303\251.txt""#,
            r#"diff --git "a/say \"hi\" \\ bye.txt" "b/say \"hi\" \\ bye.txt""#,
            "index 1111111..2222222 100644",
            concat!(r#"--- "a/say \"hi\" \\ bye.txt""#, "\t"),
            concat!(r#"+++ "b/say \"hi\" \\ bye.txt""#, "\t"),
            "@@ -1 +1 @@",
            "-hi",
            "+bye",
            "diff --git a/café two.txt b/café two.txt",
            "new file mode 100644",
            "index 0000000..e69de29",
            "diff --git a/plain.txt b/plainé.txt",
            "similarity index 100%",
            "rename from plain.txt",
            "rename to plainé.txt",
        ]
        .join("\n");

        let files = parse_unified_diff(&raw);

        assert_eq!(
            paths(&files),
            [
                "café.txt",
                "tab\tname.txt",
                "plainé.txt",
                r#"say "hi" \ bye.txt"#,
                "café two.txt",
                "plainé.txt",
            ]
        );
        assert_eq!((files[0].additions, files[0].deletions), (1, 1));
        assert_eq!((files[3].additions, files[3].deletions), (1, 1));
    }
}
