//! Changing an issue from workflow steps: commenting on it, setting its labels and moving it to
//! another column. Each call finds the issue by Bruk's number for it, its `sequenceNumber`, and
//! changes it by It's a Plan's internal id.

use factory_module_api::{CancelToken, ModuleError, services::LogLevel};
use serde_json::{Value, json};

use crate::{
    api::{ApiError, Client, Route, sentence},
    check::{self, ProjectAccess},
    project::{Column, ProjectSetup, text},
};

/// The most characters a comment can have, as It's a Plan counts them: in UTF-16 code units, as
/// JavaScript does, which are never fewer than the characters.
pub(crate) const MAX_COMMENT_CHARS: usize = 50_000;

/// What ends a comment cut to [`MAX_COMMENT_CHARS`].
pub(crate) const CUT_NOTE: &str =
    "\n\n*Bruk cut this comment short: It's a Plan takes at most 50,000 characters.*";

/// What goes after a handle's `@` so that it mentions no one: a zero-width space.
pub(crate) const MENTION_BREAK: char = '\u{200B}';

/// The state types of It's a Plan's columns, in a board's order.
const STATE_TYPES: [&str; 5] = ["backlog", "unstarted", "started", "completed", "canceled"];

/// A comment as It's a Plan gets it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Comment {
    pub(crate) text: String,
    /// How many handles were broken.
    pub(crate) broken: usize,
    /// Whether it was cut to fit.
    pub(crate) cut: bool,
}

impl Comment {
    /// `body` with every `@handle` in it broken, cut to [`MAX_COMMENT_CHARS`] with a line saying so.
    /// A blank one is invalid input: It's a Plan takes no comment without text.
    ///
    /// In It's a Plan, an `@username` in a comment notifies that member, and one naming an AI agent
    /// starts a run of it on the issue. Bruk's comments carry what an agent wrote, so no handle in
    /// one may stand: every `@` before a character a handle can start with gets
    /// [`MENTION_BREAK`] after it, in code as well as in text. It reads the same.
    pub(crate) fn new(body: &str) -> Result<Self, ModuleError> {
        if body.trim().is_empty() {
            return Err(ModuleError::invalid_input(
                "The comment is empty, and It's a Plan takes only comments with text in them.",
            ));
        }
        let (text, broken) = break_mentions(body);
        let (text, cut) = cut(text);
        Ok(Self { text, broken, cut })
    }
}

/// `text` with [`MENTION_BREAK`] after each `@` that starts a handle, and how many there were.
fn break_mentions(text: &str) -> (String, usize) {
    let mut out = String::with_capacity(text.len());
    let mut broken = 0;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        out.push(c);
        if c == '@' && chars.peek().copied().is_some_and(starts_handle) {
            out.push(MENTION_BREAK);
            broken += 1;
        }
    }
    (out, broken)
}

/// Whether a handle can start with `c`. It's a Plan's usernames are letters, digits, `.`, `_` and `-`;
/// any letter counts, to be safe.
fn starts_handle(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '.' | '_' | '-')
}

/// How long It's a Plan counts `text`: in UTF-16 code units.
fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `text` cut to [`MAX_COMMENT_CHARS`], ending with [`CUT_NOTE`] after a fence that closes the code block
/// the cut left open, if it left one, so the note reads as text; and whether it was cut.
fn cut(text: String) -> (String, bool) {
    if utf16_len(&text) <= MAX_COMMENT_CHARS {
        return (text, false);
    }
    let room = MAX_COMMENT_CHARS - utf16_len(CUT_NOTE);
    let mut budget = room;
    loop {
        let kept = prefix(&text, budget).trim_end();
        let close = open_fence(kept).map_or_else(String::new, |fence| format!("\n{fence}"));
        if utf16_len(kept) + utf16_len(&close) <= room {
            return (format!("{kept}{close}{CUT_NOTE}"), true);
        }
        budget = budget.saturating_sub(utf16_len(&close));
    }
}

/// The longest start of `text` that's at most `units` UTF-16 code units long, cut between characters.
fn prefix(text: &str, units: usize) -> &str {
    let mut used = 0;
    for (at, c) in text.char_indices() {
        used += c.len_utf16();
        if used > units {
            return &text[..at];
        }
    }
    text
}

/// The fence of the code block still open at the end of `text` (`"```"`), if one is.
fn open_fence(text: &str) -> Option<&str> {
    let mut open: Option<&str> = None;
    for line in text.lines() {
        let line = line.trim_start();
        let Some(fence) = fence_of(line) else {
            continue;
        };
        match open {
            None => open = Some(fence),
            // A closing fence is as long as the opening one or longer, with nothing after it.
            Some(current)
                if fence.starts_with(current) && line[fence.len()..].trim().is_empty() =>
            {
                open = None;
            }
            Some(_) => {}
        }
    }
    open
}

/// The run of three or more backticks or tildes `line` starts with, which fences a code block.
fn fence_of(line: &str) -> Option<&str> {
    let mark = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let run = line.len() - line.trim_start_matches(mark).len();
    (run >= 3).then(|| &line[..run])
}

/// What a workflow step asks of an issue's labels, by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LabelChange {
    add: Vec<String>,
    remove: Vec<String>,
}

impl LabelChange {
    /// The labels to add and to remove, each trimmed and named once, ignoring case. One named in
    /// both is removed, as it would be after adding it. `None` when there's nothing to change.
    pub(crate) fn new(add: &[String], remove: &[String]) -> Option<Self> {
        let remove = names(remove, &[]);
        let add = names(add, &remove);
        (!add.is_empty() || !remove.is_empty()).then_some(Self { add, remove })
    }
}

/// `labels`, trimmed, without blanks, repeats or any in `except`, ignoring case.
fn names(labels: &[String], except: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for label in labels.iter().map(|label| label.trim()) {
        if !label.is_empty()
            && !out
                .iter()
                .chain(except)
                .any(|seen| seen.eq_ignore_ascii_case(label))
        {
            out.push(label.to_owned());
        }
    }
    out
}

/// The column `status` moves an issue to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Target<'a> {
    pub(crate) column: &'a Column,
    /// The state type `status` named, when it named one rather than a column: an issue in any
    /// column of that type has the status already.
    pub(crate) state: Option<&'a str>,
}

impl<'a> Target<'a> {
    /// Where `status` moves an issue in `project`, whose setup is `setup`: a state type (`started`) to the
    /// first column of that type on the board, else a column's name to that column, ignoring case,
    /// else GitHub's words for a status, so one workflow works with either source: `open` is
    /// `unstarted`, `closed` is `completed` and `not_planned` is `canceled`. Anything else is invalid
    /// input naming what there is.
    pub(crate) fn find(
        setup: &'a ProjectSetup,
        project: &str,
        status: &str,
    ) -> Result<Self, ModuleError> {
        let wanted = status.trim();
        let word = wanted.to_ascii_lowercase().replace([' ', '-'], "_");
        let state = STATE_TYPES.into_iter().find(|state| *state == word);
        if state.is_none()
            && !wanted.is_empty()
            && let Some(column) = setup
                .columns
                .iter()
                .find(|column| column.name.trim().to_lowercase() == wanted.to_lowercase())
        {
            return Ok(Self {
                column,
                state: None,
            });
        }
        let Some(state) = state.or_else(|| github_state(&word)) else {
            return Err(ModuleError::invalid_input(unknown_status(
                setup, project, wanted,
            )));
        };
        match setup.columns.iter().find(|column| column.state == state) {
            Some(column) => Ok(Self {
                column,
                state: Some(state),
            }),
            None => Err(ModuleError::invalid_input(format!(
                "{project} has no {state} column to move the issue to (`{wanted}`)."
            ))),
        }
    }

    /// Whether an issue in column `column` has the status already.
    fn holds(&self, setup: &ProjectSetup, column: Option<u64>) -> bool {
        match self.state {
            Some(state) => column
                .and_then(|id| setup.column(id))
                .is_some_and(|column| column.state == state),
            None => column == Some(self.column.id),
        }
    }
}

/// The state type GitHub's word for a status means: the words GitHub's source takes.
fn github_state(word: &str) -> Option<&'static str> {
    match word {
        "open" | "reopen" | "reopened" => Some("unstarted"),
        "closed" | "close" | "done" => Some("completed"),
        "not_planned" => Some("canceled"),
        _ => None,
    }
}

/// Why `status` moves no issue in `project`, and what would.
fn unknown_status(setup: &ProjectSetup, project: &str, status: &str) -> String {
    let what = if status.is_empty() {
        "No status was given".to_owned()
    } else {
        format!("It's a Plan issues can't be moved to `{status}`")
    };
    let states = or_list(STATE_TYPES.iter().map(|state| format!("`{state}`")));
    let columns: Vec<String> = setup
        .columns
        .iter()
        .map(|column| column.name.trim())
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect();
    let columns = if columns.is_empty() {
        String::new()
    } else {
        format!(
            " one of {project}'s columns by name ({}),",
            or_list(columns)
        )
    };
    format!(
        "{what}. Use a state ({states}),{columns} or GitHub's `open`, `closed` or `not_planned`."
    )
}

/// `items` joined for reading, the last after "or" (`a, b or c`).
fn or_list(items: impl IntoIterator<Item = String>) -> String {
    let items: Vec<String> = items.into_iter().collect();
    match items.split_last() {
        None => String::new(),
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
    }
}

/// An issue, as `GET /projects/{projectKey}/issues/{sequenceNumber}` gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Found {
    /// It's a Plan's internal id, which changes go to.
    id: u64,
    /// The project it's in now, which isn't the one asked about once it was moved to another.
    project_id: Option<u64>,
    /// How people know it now: `MKT-12`, or `OPS-4` once moved to another project.
    identifier: String,
    column_id: Option<u64>,
    label_ids: Vec<u64>,
}

impl Found {
    /// The issue in `answer`, asked for as `asked` (`MKT-12`).
    fn parse(answer: &Value, asked: &str) -> Option<Self> {
        let issue = answer
            .get("issue")
            .filter(|issue| issue.is_object())
            .unwrap_or(answer);
        Some(Self {
            id: issue["id"].as_u64()?,
            project_id: issue["projectId"].as_u64(),
            identifier: text(&issue["identifier"]).unwrap_or_else(|| asked.to_owned()),
            column_id: issue["columnId"].as_u64(),
            label_ids: issue["labelIds"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_u64)
                .collect(),
        })
    }
}

/// Changes to the issues of one project, through one client.
pub(crate) struct Changes<'a> {
    pub(crate) client: &'a Client<'a>,
    /// The project as it's set for Bruk's project: its `ref` (`acme.MKT`) or key (`MKT`).
    pub(crate) project: &'a str,
    /// Where the server and key came from, for errors people can act on in the settings.
    pub(crate) sources: &'a str,
    pub(crate) cancel: &'a CancelToken,
}

impl Changes<'_> {
    /// Posts `comment` on issue `number`, wherever it is now: an issue moved to another project
    /// still answers to its old number.
    pub(crate) fn comment(&self, number: u32, comment: &Comment) -> Result<(), ModuleError> {
        let found = self.find(self.project, key_of(self.project), number)?;
        self.client
            .call(
                &Route::comment(found.id, &found.identifier, &comment.text),
                self.cancel,
            )
            .map_err(|err| self.fail(err))?;
        self.client.log(
            LogLevel::Info,
            &format!(
                "itsaplan.comment.posted {} issue={} chars={} handles_broken={} cut={}",
                self.client.context(),
                found.identifier,
                comment.text.chars().count(),
                comment.broken,
                comment.cut
            ),
        );
        Ok(())
    }

    /// Adds and removes the labels `change` names on issue `number`, matching names to the project's
    /// labels ignoring case and creating each label to add that the project hasn't got. The
    /// issue's labels are set by id, all at once, so one `PATCH` carries the whole set. A label
    /// that couldn't be created is reported in the error while the other changes still apply.
    pub(crate) fn update_labels(
        &self,
        number: u32,
        change: &LabelChange,
    ) -> Result<(), ModuleError> {
        let mut access = self.project()?;
        let found = self.find(&access.project, &access.setup.key, number)?;
        self.refuse_moved(&found, &access, number, "so Bruk left its labels alone")?;

        let mut labels = found.label_ids.clone();
        let mut added = Vec::new();
        let mut failures = Vec::new();
        for name in &change.add {
            let mut ids = access.setup.label_ids(name);
            if ids.is_empty() {
                match self.create_label(&mut access, name) {
                    Ok(id) => ids.push(id),
                    Err(err) if err.is_cancelled() => return Err(err),
                    Err(err) => {
                        failures.push(format!("couldn't add '{name}': {err}"));
                        continue;
                    }
                }
            }
            if !ids.iter().any(|id| labels.contains(id)) {
                labels.push(ids[0]);
                added.push(format!("add '{name}'"));
            }
        }
        let mut removed = Vec::new();
        for name in &change.remove {
            let ids = access.setup.label_ids(name);
            let before = labels.len();
            labels.retain(|id| !ids.contains(id));
            if labels.len() < before {
                removed.push(format!("remove '{name}'"));
            }
        }

        let changed = added.len() + removed.len();
        if changed > 0 {
            let route =
                Route::update_issue(found.id, &found.identifier, json!({ "labelIds": labels }));
            if let Err(err) = self.client.call(&route, self.cancel) {
                if err.is_cancelled() {
                    return Err(ModuleError::Cancelled);
                }
                let tried = or_list(added.iter().chain(&removed).cloned());
                failures.push(format!("couldn't {tried}: {}", err.describe()));
            }
        }
        self.client.log(
            if failures.is_empty() {
                LogLevel::Info
            } else {
                LogLevel::Warn
            },
            &format!(
                "itsaplan.labels.updated {} issue={} added={} removed={} failed={}",
                self.client.context(),
                found.identifier,
                added.len(),
                removed.len(),
                failures.len()
            ),
        );
        if failures.is_empty() {
            Ok(())
        } else {
            Err(ModuleError::other(failures.join("; ")))
        }
    }

    /// Moves issue `number` to the column `status` names ([`Target::find`]). An issue that has
    /// the status already stays where it is.
    pub(crate) fn set_status(&self, number: u32, status: &str) -> Result<(), ModuleError> {
        let access = self.project()?;
        let target = Target::find(&access.setup, &access.project, status)?;
        let found = self.find(&access.project, &access.setup.key, number)?;
        self.refuse_moved(&found, &access, number, "so Bruk didn't move it")?;
        let column = target.column;
        if target.holds(&access.setup, found.column_id) {
            self.client.log(
                LogLevel::Info,
                &format!(
                    "itsaplan.status.unchanged {} issue={} column={}",
                    self.client.context(),
                    found.identifier,
                    found.column_id.unwrap_or(column.id)
                ),
            );
            return Ok(());
        }
        let name = column_name(column);
        let route = Route::update_issue(
            found.id,
            &found.identifier,
            json!({ "columnId": column.id }),
        )
        .with_conflict(
            "wip_limit_exceeded",
            format!(
                "{name} is at its WIP limit, so {} stays where it is.",
                found.identifier
            ),
        )
        .with_conflict(
            "checklist_open",
            format!(
                "{} has open checklist items, so it can't move to {name}.",
                found.identifier
            ),
        );
        self.client
            .call(&route, self.cancel)
            .map_err(|err| self.fail(err))?;
        self.client.log(
            LogLevel::Info,
            &format!(
                "itsaplan.status.set {} issue={} column={} state={}",
                self.client.context(),
                found.identifier,
                column.id,
                column.state
            ),
        );
        Ok(())
    }

    /// The project's setup, and what the key may do in it.
    fn project(&self) -> Result<ProjectAccess, ModuleError> {
        check::project_access(self.client, self.project, self.cancel).map_err(|err| self.fail(err))
    }

    /// Issue `number` of `project`, whose key is `key`. One It's a Plan doesn't know is not found.
    fn find(&self, project: &str, key: &str, number: u32) -> Result<Found, ModuleError> {
        let asked = format!("{key}-{number}");
        match self
            .client
            .call(&Route::issue(project, key, u64::from(number)), self.cancel)
        {
            Ok(answer) => {
                Found::parse(&answer, &asked).ok_or_else(|| self.fail(self.client.not_its_a_plan()))
            }
            Err(ApiError::Status { status: 404, .. }) => {
                Err(ModuleError::not_found(format!("{asked} in {project}")))
            }
            Err(err) => Err(self.fail(err)),
        }
    }

    /// Makes the label `name` in the project and gives its id. When It's a Plan answers that the
    /// project has it (409), someone has just made it: the project's labels are read again, into
    /// `access`, for its id.
    fn create_label(&self, access: &mut ProjectAccess, name: &str) -> Result<u64, ModuleError> {
        match self
            .client
            .call(&Route::create_label(&access.project, name), self.cancel)
        {
            Ok(answer) => {
                let id = answer["id"]
                    .as_u64()
                    .ok_or_else(|| self.client.not_its_a_plan().into_module_error())?;
                self.client.log(
                    LogLevel::Info,
                    &format!(
                        "itsaplan.label.created {} label={name:?} id={id}",
                        self.client.context()
                    ),
                );
                Ok(id)
            }
            Err(ApiError::Status { status: 409, .. }) => {
                *access = check::project_access(self.client, &access.project, self.cancel)
                    .map_err(ApiError::into_module_error)?;
                access.setup.label_ids(name).first().copied().ok_or_else(|| {
                    ModuleError::other(format!(
                        "It's a Plan says {} has a label called {name} already, but doesn't list it.",
                        access.project
                    ))
                })
            }
            Err(err) => Err(err.into_module_error()),
        }
    }

    /// An error when `found` was moved from the project to another: its labels and columns are
    /// another project's now, so setting the project's ids on it would be wrong. It names the
    /// issue as it was and as it is, and ends with `outcome`.
    fn refuse_moved(
        &self,
        found: &Found,
        access: &ProjectAccess,
        number: u32,
        outcome: &str,
    ) -> Result<(), ModuleError> {
        match (found.project_id, access.setup.id) {
            (Some(now), Some(asked)) if now != asked => Err(ModuleError::invalid_input(format!(
                "{}-{number} was moved out of {} and is now {}, {outcome}.",
                access.setup.key, access.project, found.identifier
            ))),
            _ => Ok(()),
        }
    }

    /// The error `err` gives, saying where the server and key came from when it's one people can
    /// act on in the settings.
    fn fail(&self, err: ApiError) -> ModuleError {
        match err.into_module_error() {
            ModuleError::InvalidInput { message } => {
                ModuleError::invalid_input(format!("{} {}", sentence(&message), self.sources))
            }
            other => other,
        }
    }
}

/// The key in a project's `ref` (`MKT` in `acme.MKT`), or the key it is.
fn key_of(project: &str) -> &str {
    project.rsplit_once('.').map_or(project, |(_, key)| key)
}

/// How messages name `column`.
fn column_name(column: &Column) -> String {
    match column.name.trim() {
        "" => format!("Column {}", column.id),
        name => name.to_owned(),
    }
}
