//! Shell and module operations have an identity before invoking the host.
//! Only a real result contributes an exit code.
use super::{
    NodePath, RunnerEvent, StepEnv, StepInput, StepTranscriptEntry, TerminalBadgeTone,
    TerminalLine, ToolStatusTone,
};
use factory_workflows::transcript::{EntryId, EntryRecord};

pub(super) struct Operation {
    capture: std::sync::Mutex<Option<factory_workflows::output::Writer>>,
    record: EntryRecord,
    step_index: usize,
    path: NodePath,
    pub target: String,
}

impl Operation {
    pub fn start(env: &StepEnv<'_>, input: &StepInput<'_>, target: &str) -> Self {
        let mut record = EntryRecord::new(EntryId::new_v4());
        record.started_ms = Some(env.tx.now().unix_ms);
        let mut operation = Self {
            capture: Default::default(),
            record,
            step_index: input.index,
            path: input.path.clone(),
            target: preview(&env.redactor.redact(target), 2048),
        };
        let _ = env.tx.send(RunnerEvent::TranscriptAppended {
            step_index: input.index,
            node_path: input.path.clone(),
            entry: operation.entry("running", ToolStatusTone::Running, vec![]),
        });
        if let Some(mut writer) = super::output::start(env, input.index, operation.record.id) {
            use factory_workflows::output::Stream;
            writer.replace(Stream::Target, target);
            writer.replace(Stream::Folder, &env.working_dir.to_string_lossy());
            writer.flush();
            operation.capture = std::sync::Mutex::new(Some(writer));
        }
        operation
    }

    fn entry(
        &self,
        label: &str,
        tone: ToolStatusTone,
        output_lines: Vec<TerminalLine>,
    ) -> StepTranscriptEntry {
        StepTranscriptEntry::ToolCall {
            record: Some(Box::new(self.record.clone())),
            verb: "Run".into(),
            target: self.target.clone(),
            status_text: label.into(),
            status_tone: tone,
            output_lines,
            expanded: tone == ToolStatusTone::Error,
        }
    }

    pub fn finish(
        &self,
        env: &StepEnv<'_>,
        mut entry: StepTranscriptEntry,
        exit_code: Option<i32>,
    ) {
        if let Some(writer) = self
            .capture
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            // A target alone is not a complete process result.
            super::output::finish(env, writer, false);
        }
        let mut record = self.record.clone();
        record.ended_ms = Some(env.tx.now().unix_ms);
        record.exit_code = exit_code;
        *entry.metadata() = Some(Box::new(record));
        let _ = env.tx.send(RunnerEvent::TranscriptReplaced {
            step_index: self.step_index,
            node_path: self.path.clone(),
            entry,
        });
    }

    pub fn result(
        &self,
        env: &StepEnv<'_>,
        status: &str,
        code: Option<i32>,
        lines: Vec<TerminalLine>,
    ) {
        let tone = if code == Some(0) {
            ToolStatusTone::Success
        } else {
            ToolStatusTone::Error
        };
        self.finish(env, self.entry(status, tone, lines), code);
    }

    pub fn failed(&self, env: &StepEnv<'_>, reason: &str, stopped: bool) {
        self.result(
            env,
            if stopped { "stopped" } else { "error" },
            None,
            vec![TerminalLine {
                badge: Some("ERR".into()),
                badge_tone: TerminalBadgeTone::Fail,
                text: preview(&env.redactor.redact(reason), 2048),
                muted_suffix: None,
            }],
        );
    }
}

/// Input is already redacted. Never retain the source allocation.
pub(super) fn preview(text: &str, budget: usize) -> String {
    if text.len() <= budget {
        return text.into();
    }
    let head = text.floor_char_boundary((budget - 3) / 2);
    let tail = text.ceil_char_boundary(text.len() - (budget - 3) / 2);
    format!("{}…{}", &text[..head], &text[tail..])
}
