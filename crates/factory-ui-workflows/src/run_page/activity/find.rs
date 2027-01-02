//! Find reads the view's redacted preview, without opening a result.
use super::*;
use factory_workflows::{StepTranscriptEntry as Entry, ToolStatusTone, run_description::Location};
use nav::{Filters, Show};
use std::{borrow::Cow, ops::Range};

pub fn matches(
    f: &Filters,
    r: &WorkflowRunViewData,
    d: &Description,
    loc: &Location,
    query: &str,
) -> bool {
    if let Some(step) = &f.step {
        let owner = loc
            .visit
            .and_then(|i| d.visits.get(i))
            .or_else(|| d.at_row(loc.row));
        if owner.is_none_or(|v| &d.steps[v.step].key != step) {
            return false;
        }
    }
    let Some(e) = loc.get(r) else { return false };
    let kind = match f.show {
        Show::Everything => true,
        Show::Running => {
            e.running()
                || matches!(e,Entry::Subagent{run,..} if run.status==factory_types::SubagentStatus::Running)
        }
        Show::Messages => matches!(e, Entry::AgentTurn { .. } | Entry::UserSteering { .. }),
        Show::Problems => match e {
            Entry::Failure { .. }
            | Entry::McpProblem { .. }
            | Entry::SecretProblem { .. }
            | Entry::Notice { .. } => true,
            Entry::ToolCall { status_tone, .. } => {
                *status_tone == ToolStatusTone::Error
                    || e.record().and_then(|m| m.exit_code).is_some_and(|n| n != 0)
                    || e.id().is_some_and(|id| {
                        r.facts.partial_output.contains(&id)
                            || r.facts.storage.is_some_and(|p| p.entry == id)
                    })
            }
            Entry::Subagent { run, .. } => run.status == factory_types::SubagentStatus::Failed,
            _ => false,
        },
        show => match e {
            Entry::ToolCall { verb, .. } => matches!(
                (show, verb.as_str()),
                (Show::Commands, "Run" | "Ran" | "Execute")
                    | (
                        Show::Edits,
                        "Edit" | "Edited" | "Move" | "Moved" | "Delete" | "Deleted"
                    )
                    | (
                        Show::Reads,
                        "Read" | "Search" | "Searched" | "Fetch" | "Fetched"
                    )
            ),
            _ => false,
        },
    };
    kind && (query.is_empty()
        || find(e, query).is_some()
        || (loc.path.len() > 1 && children::owner(r, loc).to_lowercase().contains(query)))
}

fn find<'a>(e: &'a Entry, query: &str) -> Option<Cow<'a, str>> {
    let contains = |s: &str| s.to_lowercase().contains(query);
    let hit = |s: &'a str| contains(s).then_some(Cow::Borrowed(s));
    match e {
        Entry::ToolCall {
            verb,
            target,
            output_lines,
            status_text,
            ..
        } => hit(target)
            .or_else(|| hit(verb))
            .or_else(|| hit(status_text))
            .or_else(|| {
                output_lines.iter().find_map(|l| {
                    hit(&l.text)
                        .or_else(|| l.badge.as_deref().and_then(hit))
                        .or_else(|| l.muted_suffix.as_deref().and_then(hit))
                })
            }),
        Entry::AgentTurn {
            body,
            attempt_banner,
            ..
        } => hit(body).or_else(|| {
            attempt_banner
                .as_ref()
                .and_then(|b| hit(&b.summary).or_else(|| hit(&b.details)))
        }),
        Entry::Failure { message, .. }
        | Entry::UserSteering { message, .. }
        | Entry::Notice { message, .. } => hit(message),
        Entry::McpProblem { problem, .. } => {
            hit(&problem.reason).or_else(|| problem.server.as_deref().and_then(hit))
        }
        Entry::SecretProblem { problem, .. } => {
            hit(&problem.reason).or_else(|| problem.secret_name.as_deref().and_then(hit))
        }
        Entry::Subagent { run, .. } => hit(&run.task)
            .or_else(|| hit(&run.name))
            .or_else(|| hit(&run.report))
            .or_else(|| hit(&run.child_id)),
        Entry::SubagentWait { wait, .. } => std::iter::once(wait.headline())
            .chain(wait.lines())
            .find(|s| contains(s))
            .map(Cow::Owned),
    }
}

// A lowercase mapping can expand one source letter to several code
// points. Convert match offsets back before slicing the original phrase.
fn original(text: &str, range: Range<usize>) -> Range<usize> {
    if text.is_ascii() {
        return range;
    }
    let mut from = 0;
    let mut offset = 0;
    for (at, c) in text.char_indices() {
        if offset <= range.start {
            from = at
        }
        offset += c.to_lowercase().map(char::len_utf8).sum::<usize>();
        if offset >= range.end {
            return from..at + c.len_utf8();
        }
    }
    from..text.len()
}

#[derive(Clone, PartialEq, Eq)]
pub struct Hit {
    pub before: String,
    pub value: String,
    pub after: String,
}

impl Hit {
    pub fn new(entry: &Entry, owner: &str, query: &str) -> Option<Self> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return None;
        }
        let field = find(entry, &q).unwrap_or(Cow::Borrowed(owner));
        let at = field.to_lowercase().find(&q)?;
        let range = original(&field, at..at + q.len());
        let left = &field[..range.start];
        let right = &field[range.end..];
        let mut before = left.lines().last().unwrap_or_default();
        if let Some((i, _)) = before.char_indices().rev().nth(35) {
            before = &before[i..];
        }
        let mut after = right.lines().next().unwrap_or_default();
        if let Some((i, _)) = after.char_indices().nth(50) {
            after = &after[..i];
        }
        let clean = store::tool_output::reader::plain_text;
        Some(Self {
            before: clean(before),
            value: clean(&field[range]),
            after: clean(after),
        })
    }
    pub fn render(self) -> Text {
        text("")
            .test_id("rp-search-hit")
            .child(text(self.before))
            .child(
                text(self.value)
                    .test_id("rp-match")
                    .underline()
                    .font_weight(FontWeight::BOLD)
                    .text_color(palette::accent_text()),
            )
            .child(text(self.after))
            .text_size(px(13.5))
            .shrink_and_wrap()
            .text_color(palette::text_primary())
    }
}
