//! One log per session and turn. Provider IDs never leave this map.
//! Start, result and terminal status can arrive independently.
use super::{
    NodePath, RunnerEvent, StepEnv, StepTranscriptEntry, changed_lines, emit_live_diffs,
    results::Recording, tool_verb,
};
use factory_module_api::agent::{FileDiff, ToolCall, ToolCallStatus, ToolCallUpdate, ToolKind};
use factory_workflows::{
    transcript::{EntryId, EntryRecord},
    workflow_run::{TerminalBadgeTone, TerminalLine, ToolStatusTone},
};
use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

pub(super) const WINDOW: Duration = Duration::from_millis(100);
pub(super) const PREVIEW_BYTES: usize = 8192;
const PREVIEW_LINES: usize = 20;
const MAX_PATHS: usize = 10;

pub(super) struct Destination<'a, 'b> {
    pub env: &'a StepEnv<'b>,
    pub step_index: usize,
    pub path: &'a NodePath,
    pub child: Option<&'a str>,
}

impl Destination<'_, '_> {
    pub fn publish(&self, entry: StepTranscriptEntry, replace: bool) {
        let step_index = self.step_index;
        let node_path = self.path.clone();
        let _ = self.env.tx.send(if replace {
            RunnerEvent::TranscriptReplaced {
                step_index,
                node_path,
                entry,
            }
        } else if let Some(child_id) = self.child {
            RunnerEvent::SubagentTranscriptAppended {
                step_index,
                node_path,
                child_id: child_id.into(),
                entry,
            }
        } else {
            RunnerEvent::TranscriptAppended {
                step_index,
                node_path,
                entry,
            }
        });
    }
}

#[derive(Default)]
pub(super) struct ToolLog {
    calls: HashMap<String, Call>,
    recordings: HashMap<String, Recording>,
    hidden: HashSet<String>,
    dirty: HashSet<String>,
    pub deadline: Option<Instant>,
}

impl ToolLog {
    pub fn register(&mut self, id: String, recording: Recording) {
        self.recordings.insert(id, recording);
    }
    pub fn hide(&mut self, id: String) {
        self.hidden.insert(id);
    }

    pub fn new_call(&self, id: &str) -> bool {
        !self.calls.contains_key(id) && !self.hidden.contains(id)
    }

    pub fn start(&mut self, to: Destination<'_, '_>, call: ToolCall) {
        if !self.new_call(&call.id) {
            return;
        }
        let mut tool = Call::new(&to, self.recordings.get(&call.id));
        if !call.update_only {
            tool.record.started_ms = Some(to.env.tx.now().unix_ms);
        }
        tool.title = bounded(call.title, 1024);
        tool.kind = call.kind;
        tool.status = call.status;
        tool.edits(call.diffs);
        self.insert(to, call.id, tool);
    }

    fn insert(&mut self, to: Destination<'_, '_>, id: String, mut tool: Call) {
        if tool.done() {
            tool.record.ended_ms = Some(to.env.tx.now().unix_ms);
        }
        to.publish(tool.entry(None), false);
        if tool.done() && tool.changes_files() {
            emit_live_diffs(to.env);
        }
        self.calls.insert(id, tool);
    }

    pub fn update(&mut self, to: Destination<'_, '_>, update: ToolCallUpdate) {
        let id = update.id.clone();
        if self.hidden.contains(&update.id) {
            return;
        }
        let Some(tool) = self.calls.get_mut(&update.id) else {
            let mut tool = Call::new(&to, self.recordings.get(&id));
            tool.apply(update);
            self.insert(to, id, tool);
            return;
        };
        let done = tool.done();
        let edits = !update.diffs.is_empty();
        if !tool.apply(update) {
            return;
        }
        if !done && tool.done() {
            tool.record.ended_ms = Some(to.env.tx.now().unix_ms);
            to.publish(tool.entry(None), true);
            self.dirty.remove(&id);
            if tool.changes_files() {
                emit_live_diffs(to.env);
            }
        } else {
            if done && edits {
                emit_live_diffs(to.env);
            }
            self.dirty.insert(id);
            self.deadline.get_or_insert_with(|| Instant::now() + WINDOW);
        }
    }

    pub fn flush_due(&mut self, to: Destination<'_, '_>, now: Instant) {
        if self.deadline.is_some_and(|at| at <= now) {
            for id in self.dirty.drain() {
                to.publish(self.calls[&id].entry(None), true);
            }
            self.deadline = None;
        }
    }

    pub fn finish(&mut self, to: Destination<'_, '_>, stopped: bool) {
        for (id, recording) in self.recordings.drain() {
            recording.finish(to.env, self.calls.get(&id).is_some_and(Call::done));
        }
        for (id, mut tool) in self.calls.drain() {
            if !tool.done() || self.dirty.contains(&id) {
                tool.record
                    .ended_ms
                    .get_or_insert_with(|| to.env.tx.now().unix_ms);
                to.publish(tool.entry(Some(stopped)), true);
            }
        }
        self.hidden.clear();
        self.dirty.clear();
        self.deadline = None;
    }
}

pub(super) fn bounded(mut text: String, bytes: usize) -> String {
    if text.len() > bytes {
        text.truncate(text.floor_char_boundary(bytes - 3));
        text.push('…');
        text.shrink_to_fit();
    }
    text
}

struct Call {
    record: EntryRecord,
    title: String,
    kind: ToolKind,
    status: ToolCallStatus,
    output: String,
    paths: Vec<TerminalLine>,
    omitted: usize,
}

impl Call {
    fn new(to: &Destination<'_, '_>, recording: Option<&Recording>) -> Self {
        let mut record = EntryRecord::new(recording.map_or_else(EntryId::new_v4, |r| r.entry));
        record.child = to.child.map(str::to_owned);
        Self {
            record,
            title: "Tool call".into(),
            kind: ToolKind::Other,
            status: ToolCallStatus::Pending,
            output: String::new(),
            paths: vec![],
            omitted: 0,
        }
    }

    fn done(&self) -> bool {
        matches!(
            self.status,
            ToolCallStatus::Completed | ToolCallStatus::Failed
        )
    }

    fn changes_files(&self) -> bool {
        !self.paths.is_empty()
            || matches!(
                self.kind,
                ToolKind::Edit | ToolKind::Delete | ToolKind::Move
            )
    }

    fn edits(&mut self, diffs: Vec<FileDiff>) {
        for diff in diffs {
            if self.paths.len() == MAX_PATHS {
                self.omitted += 1;
                continue;
            }
            let (added, removed) = changed_lines(diff.old_text.as_deref(), &diff.new_text);
            self.paths.push(TerminalLine {
                badge: Some(
                    if diff.old_text.is_none() {
                        "New"
                    } else {
                        "Edit"
                    }
                    .into(),
                ),
                badge_tone: TerminalBadgeTone::Info,
                text: bounded(diff.path.display().to_string(), 512),
                muted_suffix: Some(format!("+{added} −{removed}")),
            });
        }
    }

    fn apply(&mut self, update: ToolCallUpdate) -> bool {
        let ToolCallUpdate {
            title,
            status,
            output_text: output,
            diffs,
            append_output,
            exit_code,
            ..
        } = update;
        let mut changed = !diffs.is_empty();
        if self.record.exit_code.is_none() && exit_code.is_some() {
            self.record.exit_code = exit_code;
            changed = true;
        }
        if let Some(title) = title {
            let title = bounded(title, 1024);
            changed |= self.title != title;
            self.title = title;
        }
        if let Some(status) = status
            && !self.done()
        {
            changed |= self.status != status;
            self.status = status;
        }
        if let Some(text) = output {
            if append_output {
                if !text.is_empty() && self.output.len() < PREVIEW_BYTES {
                    self.output.push_str(&text);
                    self.output = bounded(std::mem::take(&mut self.output), PREVIEW_BYTES);
                    changed = true;
                }
            } else {
                let text = bounded(text, PREVIEW_BYTES);
                changed |= self.output != text;
                self.output = text;
            }
        }
        self.edits(diffs);
        changed
    }

    fn entry(&self, ended: Option<bool>) -> StepTranscriptEntry {
        let (status_text, status_tone) = match self.status {
            ToolCallStatus::Completed => ("done", ToolStatusTone::Success),
            ToolCallStatus::Failed => ("failed", ToolStatusTone::Error),
            _ if ended == Some(true) => ("stopped", ToolStatusTone::Neutral),
            _ if ended.is_some() => ("didn't finish", ToolStatusTone::Neutral),
            ToolCallStatus::Pending => ("pending", ToolStatusTone::Running),
            _ => ("running", ToolStatusTone::Running),
        };
        let mut output_lines = self.paths.clone();
        let mut line = |text| {
            output_lines.push(TerminalLine {
                badge: None,
                badge_tone: TerminalBadgeTone::Info,
                text,
                muted_suffix: None,
            })
        };
        if self.omitted > 0 {
            line(format!("… {} more edits", self.omitted));
        }
        let mut lines = self.output.lines();
        for text in lines.by_ref().take(PREVIEW_LINES) {
            line(text.into());
        }
        if lines.next().is_some() {
            line("…".into());
        }
        StepTranscriptEntry::ToolCall {
            record: Some(Box::new(self.record.clone())),
            verb: tool_verb(self.kind).into(),
            target: self.title.clone(),
            status_text: status_text.into(),
            status_tone,
            output_lines,
            expanded: false,
        }
    }
}
