//! Shell and module operations have an identity before invoking the host.
//! Only a real result contributes an exit code.
use super::{
    NodePath, RunnerEvent, StepEnv, StepInput, StepTranscriptEntry, TerminalBadgeTone,
    TerminalLine, ToolStatusTone,
};
use factory_workflows::transcript::{EntryId, EntryRecord};

use factory_types::{ChildCommand, child_process::Pipe};
use factory_workflows::output::{Stream, Writer};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

struct Capture {
    writer: Writer,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    last: Option<Instant>,
}

impl Capture {
    // UTF-8 can straddle two reads. Only the incomplete last character is
    // carried. Replace invalid sequences exactly as from_utf8_lossy does.
    fn read(&mut self, pipe: Pipe, bytes: &[u8]) {
        let (stream, pending) = match pipe {
            Pipe::Stdout => (Stream::Stdout, &mut self.stdout),
            Pipe::Stderr => (Stream::Stderr, &mut self.stderr),
        };
        pending.extend_from_slice(bytes);
        let mut at = 0;
        while at < pending.len() {
            match std::str::from_utf8(&pending[at..]) {
                Ok(text) => {
                    self.writer.push(stream, text);
                    at = pending.len();
                }
                Err(error) => {
                    let cut = at + error.valid_up_to();
                    self.writer.push(
                        stream,
                        std::str::from_utf8(&pending[at..cut]).expect("valid prefix"),
                    );
                    at = cut;
                    let Some(n) = error.error_len() else { break };
                    self.writer.push(stream, "�");
                    at += n;
                }
            }
        }
        pending.drain(..at);
        self.publish();
    }

    // The writer also sends a chunk whenever its byte budget is full.
    fn publish(&mut self) {
        if self
            .last
            .is_none_or(|last| last.elapsed() >= Duration::from_millis(100))
        {
            self.writer.flush();
            self.last = Some(Instant::now());
        }
    }
}

pub(super) struct Operation {
    capture: Arc<Mutex<Option<Capture>>>,
    record: EntryRecord,
    step_index: usize,
    path: NodePath,
    pub target: String,
}

impl Operation {
    pub fn start(env: &StepEnv<'_>, input: &StepInput<'_>, target: &str) -> Self {
        let mut record = EntryRecord::new(EntryId::new_v4());
        record.started_ms = Some(env.tx.now().unix_ms);
        let operation = Self {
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
            writer.replace(Stream::Target, target);
            writer.replace(Stream::Folder, &env.working_dir.to_string_lossy());
            writer.flush();
            *operation.capture.lock().expect("new capture") = Some(Capture {
                writer,
                stdout: vec![],
                stderr: vec![],
                last: None,
            });
        }
        operation
    }

    pub fn observe(&self, command: ChildCommand) -> ChildCommand {
        let capture = self.capture.clone();
        command.on_output(move |pipe, bytes| {
            if let Some(c) = capture
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_mut()
            {
                c.read(pipe, bytes);
            }
        })
    }

    pub fn write(&self, stream: Stream, fields: &[&str]) {
        if let Some(c) = self
            .capture
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_mut()
        {
            for text in fields {
                c.writer.push(stream, text);
            }
            c.publish();
        }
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
        complete: bool,
    ) {
        if let Some(mut c) = self
            .capture
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            for (stream, tail) in [(Stream::Stdout, c.stdout), (Stream::Stderr, c.stderr)] {
                if !tail.is_empty() {
                    c.writer.push(stream, "�");
                }
            }
            super::output::finish(env, c.writer, complete);
        }
        let mut record = self.record.clone();
        record.ended_ms = Some(env.tx.now().unix_ms);
        record.exit_code = exit_code;
        record.step_error = matches!(
            &entry,
            StepTranscriptEntry::ToolCall { status_text, .. } if status_text == "error"
        );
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
        self.finish(env, self.entry(status, tone, lines), code, code.is_some());
    }

    pub fn failed(&self, env: &StepEnv<'_>, reason: &str, stopped: bool) {
        self.write(Stream::Result, &[reason]);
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

#[cfg(test)]
mod tests {
    use super::*;
    use factory_secrets::SecretRedactor;

    #[test]
    fn pipe_reads_preserve_crlf_and_split_characters_and_hide_split_secrets() {
        let parts = Arc::new(Mutex::new(Vec::new()));
        let saved = parts.clone();
        let token = "a-complicated-token";
        let redactor = SecretRedactor::from_raw_pairs([("KEY".into(), token.into())]);
        let mut capture = Capture {
            stdout: vec![],
            stderr: vec![],
            last: None,
            writer: Writer::new(EntryId::new_v4(), Arc::new(redactor), move |chunk| {
                saved
                    .lock()
                    .unwrap()
                    .push((chunk.stream, chunk.text().to_owned()))
            }),
        };
        for byte in format!("🌊\r\n\n{token}日本語").as_bytes() {
            capture.read(Pipe::Stdout, &[*byte]);
            capture.read(Pipe::Stderr, b"x");
            capture.writer.flush();
        }
        capture.read(Pipe::Stderr, b"\xffz");
        assert!(capture.stdout.is_empty());
        assert!(!capture.writer.finish(false).complete);
        let stream = |pipe| {
            parts
                .lock()
                .unwrap()
                .iter()
                .filter(|p| p.0 == pipe)
                .map(|p| p.1.as_str())
                .collect::<String>()
        };
        assert_eq!(stream(Stream::Stdout), "🌊\r\n\n[secret:KEY]日本語");
        assert!(stream(Stream::Stderr).ends_with("�z"));
    }
}
