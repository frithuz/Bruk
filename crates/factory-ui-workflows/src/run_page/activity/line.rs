use super::*;
use chrono::{DateTime, Local};
use factory_workflows::{
    StepTranscriptEntry as Entry, ToolStatusTone as Tone, output::Failure,
    run_description::Location,
};

pub(super) fn stamp(t: i64) -> Option<String> {
    DateTime::from_timestamp_millis(t)
        .map(|time| time.with_timezone(&Local).format("%H:%M:%S").to_string())
}

#[derive(Default, Clone, PartialEq, Eq)]
pub(super) struct Line {
    pub time: String,
    pub owner: String,
    pub depth: usize,
    pub verb: &'static str,
    pub target: String,
    pub status: String,
    pub note: String,
    pub error: bool,
    pub since: Option<i64>,
}

fn start(text: &str) -> String {
    let first = text
        .trim_start()
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(240)
        .collect::<String>();
    store::tool_output::reader::plain_text(&first)
}

fn action(tool: &str) -> &'static str {
    match tool {
        "Read" => "Read",
        "Edit" | "Edited" => "Edited",
        "Delete" => "Deleted",
        "Move" => "Moved",
        "Search" | "Searched" => "Searched",
        "Run" | "Ran" => "Ran",
        "Fetch" => "Fetched",
        "Think" => "Thought",
        "Switch mode" => "Switched mode",
        _ => "Used",
    }
}

impl Line {
    pub fn new(r: &WorkflowRunViewData, loc: &Location) -> Option<Self> {
        let entry = loc.get(r)?;
        let mut line = Self {
            owner: children::owner(r, loc),
            depth: loc.path.len().saturating_sub(1),
            ..Self::default()
        };
        if let Some(m) = entry.record() {
            line.time = stamp(m.recorded_ms).unwrap_or_default();
            let mut notes = Vec::new();
            if let Some(pause) = r.facts.storage.filter(|pause| pause.entry == m.id) {
                notes.push(match pause.reason {
                    Failure::DiskFull => "Paused for storage. The disk is full.",
                    Failure::Unavailable => "Paused for storage. Couldn’t save the output.",
                    Failure::Lost => "Paused for storage. Some output was lost.",
                });
            }
            if r.facts.storage_resumed.contains(&m.id) {
                notes.push("Resumed after a storage pause.");
            }
            if r.facts.partial_output.contains(&m.id) {
                notes.push("Incomplete capture.");
            }
            line.note = notes.join(" ");
        }
        let (verb, target) = match entry {
            Entry::AgentTurn {
                body,
                attempt_banner,
                ..
            } => {
                if let Some(b) = attempt_banner {
                    line.status = b.summary.clone();
                }
                ("Said", start(body))
            }
            Entry::ToolCall {
                verb,
                target,
                status_text,
                status_tone,
                ..
            } => {
                let code = entry.record().and_then(|m| m.exit_code);
                line.error = *status_tone == Tone::Error || code.is_some_and(|c| c != 0);
                line.status = if entry.running() {
                    line.since = entry.record().and_then(|m| m.started_ms);
                    "Running".into()
                } else {
                    match status_text.as_str() {
                        "done" => "Done".into(),
                        "failed" => "Failed".into(),
                        "stopped" => "Stopped".into(),
                        s => s.to_owned(),
                    }
                };
                if let Some(code) = code {
                    let code = format!("exit {code}");
                    if !line.status.to_lowercase().contains(&code) {
                        if !line.status.is_empty() {
                            line.status.push_str(" · ");
                        }
                        line.status.push_str(&code);
                    }
                }
                let action = action(verb);
                let mut target = start(target);
                if action == "Used"
                    && verb != "Tool"
                    && !verb.is_empty()
                    && !target.starts_with(verb)
                {
                    target = format!("{verb} {target}");
                }
                (action, target)
            }
            Entry::UserSteering { message, .. } => ("You said", start(message)),
            Entry::Notice { message, .. } => ("Notice", start(message)),
            Entry::Failure { message, .. } => {
                line.error = true;
                ("Failed", start(message))
            }
            Entry::McpProblem { problem, .. } => {
                line.error = true;
                (
                    "MCP problem",
                    format!(
                        "{} {}",
                        problem.server.as_deref().unwrap_or("Server"),
                        start(&problem.reason)
                    ),
                )
            }
            Entry::SecretProblem { problem, .. } => {
                line.error = true;
                (
                    "Secret problem",
                    format!(
                        "{} {}",
                        problem.secret_name.as_deref().unwrap_or("Secret"),
                        start(&problem.reason)
                    ),
                )
            }
            Entry::Subagent { run, .. } => {
                use factory_types::SubagentStatus;
                let n = loc.child_calls;
                line.status = format!(
                    "{} · {n} tool call{}",
                    run.status_line(),
                    if n == 1 { "" } else { "s" }
                );
                if run.status == SubagentStatus::Running {
                    line.since = entry.record().and_then(|m| m.started_ms);
                }
                line.error = run.status == SubagentStatus::Failed;
                (
                    "Delegated",
                    format!("{} — {}", run.label(), start(&run.task)),
                )
            }
            Entry::SubagentWait { wait, .. } => ("Waited", wait.headline()),
        };
        line.verb = verb;
        line.target = target;
        Some(line)
    }
    pub fn sentence(&self) -> String {
        [
            self.time.as_str(),
            &self.owner,
            self.verb,
            &self.target,
            &self.status,
            &self.note,
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
    }

    pub fn render(self, open: bool, hit: Option<find::Hit>) -> View {
        let row = view()
            .min_w(px(0.))
            .flex_row()
            .flex_wrap()
            .gap(px(8.))
            .items_center()
            .child((!self.time.is_empty()).then(|| {
                text(self.time)
                    .test_id("rp-entry-time")
                    .tabular_nums()
                    .min_w(px(66.))
                    .flex_shrink_0()
                    .text_size(px(13.))
                    .text_color(palette::text_secondary())
            }))
            .child(
                text(self.verb)
                    .min_w(px(67.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(px(13.))
                    .text_color(palette::text_primary()),
            )
            .child(
                text(self.target)
                    .shrink_and_truncate_middle()
                    .flex_grow(1.)
                    .basis(px(115.))
                    .text_size(px(13.5))
                    .text_color(palette::text_primary()),
            )
            .child((!self.status.is_empty()).then(|| {
                text(self.status)
                    .shrink_and_wrap()
                    .font_weight(FontWeight::MEDIUM)
                    .text_size(px(13.))
                    .text_color(if self.error {
                        palette::destructive_text()
                    } else {
                        palette::text_secondary()
                    })
            }))
            .child(self.since.map(latest::elapsed))
            .child(if open {
                icons::chevron_down(palette::text_secondary())
            } else {
                icons::chevron_right(palette::text_secondary())
            });
        // Most previews have one line. Only group rows that include
        // a child agent, a search match or a storage notice.
        let preview = if self.owner.is_empty() && self.note.is_empty() && hit.is_none() {
            row
        } else {
            view()
                .min_w(px(0.))
                .gap(px(4.))
                .child((!self.owner.is_empty()).then(|| {
                    text(self.owner)
                        .shrink_and_wrap()
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(palette::text_secondary())
                }))
                .child(row)
                .child(hit.map(find::Hit::render))
                .child((!self.note.is_empty()).then(|| {
                    text(self.note)
                        .shrink_and_wrap()
                        .text_size(px(13.))
                        .text_color(palette::warning_text())
                }))
        };
        preview
            .ml(px(self.depth.min(3) as f32 * 12.))
            .accessibility_elements_hidden(true)
    }
}
