//! Redacting a session's events before Bruk shows or stores them (BRUK-2).
//!
//! Message and thought text arrive in chunks and a secret can be split across them, so each
//! stream goes through its own [`StreamingRedactor`], which holds back the end of the stream until
//! it knows no secret continues there. A stream is flushed only at its own boundary
//! ([`AgentEvent::MessageBoundary`], [`AgentEvent::ThoughtBoundary`]) and when the turn ends;
//! metadata (usage, tool calls, plans, mode changes) never flushes either. Text that arrives
//! outside a turn, like a reopened session's replayed history, is closed off when the session has
//! opened and before each turn, so it never ends up in a turn's reply. Everything else is redacted
//! field by field.

use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use factory_module_api::agent::{AgentError, AgentEvent, FileDiff, FileLocation, ToolCallUpdate};
use factory_secrets::{SecretRedactor, StreamingRedactor};
use serde::{Serialize, de::DeserializeOwned};

/// One session's redaction state.
pub(crate) struct EventRedactor {
    redactor: Arc<SecretRedactor>,
    message: StreamingRedactor,
    thought: StreamingRedactor,
    results: BTreeMap<String, StreamingRedactor>,
    message_open: bool,
    thought_open: bool,
    /// The redacted reply text of the turn so far.
    turn_text: String,
    message_start: usize,
    last_message: Option<std::ops::Range<usize>>,
}

impl EventRedactor {
    pub(crate) fn new(redactor: Arc<SecretRedactor>) -> Self {
        Self {
            message: StreamingRedactor::new(Arc::clone(&redactor)),
            thought: StreamingRedactor::new(Arc::clone(&redactor)),
            redactor,
            results: Default::default(),
            message_open: false,
            thought_open: false,
            turn_text: String::new(),
            message_start: 0,
            last_message: None,
        }
    }

    pub(crate) fn text(&self, text: &str) -> String {
        self.redactor.redact(text)
    }

    fn path(&self, path: &mut PathBuf) {
        let shown = path.to_string_lossy();
        let redacted = self.redactor.redact(&shown);
        if redacted != shown {
            *path = PathBuf::from(redacted);
        }
    }

    fn diffs(&self, diffs: &mut [FileDiff]) {
        for diff in diffs {
            self.path(&mut diff.path);
            if let Some(old) = &mut diff.old_path {
                self.path(old);
            }
            if let Some(old) = &mut diff.old_text {
                *old = self.redactor.redact_lines(old);
            }
            diff.new_text = self.redactor.redact_lines(&diff.new_text);
        }
    }

    fn locations(&self, locations: &mut [FileLocation]) {
        for location in locations {
            self.path(&mut location.path);
        }
    }

    pub(crate) fn arguments(&self, value: &serde_json::Value) -> String {
        let mut value = value.clone();
        self.redactor.redact_json_value(&mut value);
        // Also redact object keys and fields reserved for serde tags in events.
        self.text(&serde_json::to_string_pretty(&value).expect("JSON value"))
    }

    fn json(&self, value: &mut Option<serde_json::Value>) {
        if let Some(value) = value {
            self.redactor.redact_json_value(value);
        }
    }

    /// Redacts any value by its JSON form; `None` if it doesn't survive the round trip.
    fn via_json<T: Serialize + DeserializeOwned>(&self, value: &T) -> Option<T> {
        let mut json = serde_json::to_value(value).ok()?;
        self.redactor.redact_json_value(&mut json);
        serde_json::from_value(json).ok()
    }

    /// The events to pass on for `event`: none while a chunk is held back, the safe part of a
    /// chunk, or a stream's held-back end before its boundary.
    pub(crate) fn event(&mut self, event: AgentEvent) -> Vec<AgentEvent> {
        match event {
            AgentEvent::MessageChunk { text } => {
                self.message_open = true;
                let safe = self.message.push(&text);
                self.turn_text.push_str(&safe);
                non_empty(safe, false)
            }
            AgentEvent::MessageBoundary => {
                let rest = self.message.flush();
                self.message_open = false;
                self.turn_text.push_str(&rest);
                let range = self.message_start..self.turn_text.len();
                if !self.turn_text[range.clone()].trim().is_empty() {
                    self.last_message = Some(range);
                }
                self.message_start = self.turn_text.len();
                let mut out = non_empty(rest, false);
                out.push(AgentEvent::MessageBoundary);
                out
            }
            AgentEvent::ThoughtChunk { text } => {
                self.thought_open = true;
                non_empty(self.thought.push(&text), true)
            }
            AgentEvent::ThoughtBoundary => {
                let rest = self.thought.flush();
                self.thought_open = false;
                let mut out = non_empty(rest, true);
                out.push(AgentEvent::ThoughtBoundary);
                out
            }
            AgentEvent::ToolCallStarted(mut call) => {
                call.title = self.text(&call.title);
                call.mcp_server = call.mcp_server.map(|name| self.text(&name));
                self.json(&mut call.raw_input);
                self.locations(&mut call.locations);
                self.diffs(&mut call.diffs);
                vec![AgentEvent::ToolCallStarted(call)]
            }
            AgentEvent::ToolCallUpdated(mut update) => {
                update.mcp_server = update.mcp_server.map(|name| self.text(&name));
                if let Some(title) = &mut update.title {
                    *title = self.redactor.redact(title);
                }
                if let Some(output) = &mut update.output_text
                    && !self.redactor.is_empty()
                {
                    // Terminal status can precede the last output delta. Only
                    // a replacement or the turn boundary closes this stream.
                    if !update.append_output {
                        self.results.remove(&update.id);
                    }
                    if update.append_output || self.redactor.needs_lookahead(output, "") {
                        let stream = self
                            .results
                            .entry(update.id.clone())
                            .or_insert_with(|| StreamingRedactor::new(self.redactor.clone()));
                        *output = stream.push(output);
                    } else {
                        *output = self.redactor.redact(output);
                    }
                }
                self.json(&mut update.raw_output);
                self.locations(&mut update.locations);
                self.diffs(&mut update.diffs);
                vec![AgentEvent::ToolCallUpdated(update)]
            }
            AgentEvent::PlanUpdated { mut entries } => {
                for entry in &mut entries {
                    entry.content = self.redactor.redact(&entry.content);
                }
                vec![AgentEvent::PlanUpdated { entries }]
            }
            AgentEvent::Warning { message } => vec![AgentEvent::warning(self.text(&message))],
            AgentEvent::McpServerStatus {
                server_name,
                state,
                message,
            } => vec![AgentEvent::McpServerStatus {
                server_name,
                state,
                message: message.map(|message| self.text(&message)),
            }],
            event @ (AgentEvent::Usage(_) | AgentEvent::ModeChanged { .. }) => vec![event],
            other => match self.via_json(&other) {
                Some(redacted) => vec![redacted],
                None => {
                    log::warn!(
                        target: "bruk::modules",
                        "event.withheld reason=redaction_failed"
                    );
                    Vec::new()
                }
            },
        }
    }

    /// Ends the turn: flushes both streams, closing a block the agent left open with its
    /// boundary, and returns those events with the turn's redacted reply text.
    pub(crate) fn finish_turn(
        &mut self,
    ) -> (Vec<AgentEvent>, String, Option<std::ops::Range<usize>>) {
        let mut out = Vec::new();
        if self.thought_open {
            out.extend(self.event(AgentEvent::ThoughtBoundary));
        }
        if self.message_open {
            out.extend(self.event(AgentEvent::MessageBoundary));
        }
        for (id, mut result) in std::mem::take(&mut self.results) {
            let tail = result.flush();
            if !tail.is_empty() {
                out.push(AgentEvent::ToolCallUpdated(
                    ToolCallUpdate::new(id).with_output_delta(tail),
                ));
            }
        }
        self.message_start = 0;
        (
            out,
            std::mem::take(&mut self.turn_text),
            self.last_message.take(),
        )
    }

    /// Closes the streams that text from outside a turn left open (a reopened session's replayed
    /// history, say) and returns their held-back ends and boundaries. That text is shown, but it
    /// isn't part of the next turn's reply.
    pub(crate) fn close_streams(&mut self) -> Vec<AgentEvent> {
        self.finish_turn().0
    }

    /// `err` with secrets removed from every message in it.
    pub(crate) fn error(&self, err: AgentError) -> AgentError {
        self.via_json(&err)
            .unwrap_or_else(|| AgentError::other(self.text(&err.to_string())))
    }
}

/// A message or thought chunk of `text`, unless it is empty.
fn non_empty(text: String, thought: bool) -> Vec<AgentEvent> {
    if text.is_empty() {
        Vec::new()
    } else if thought {
        vec![AgentEvent::ThoughtChunk { text }]
    } else {
        vec![AgentEvent::MessageChunk { text }]
    }
}

#[cfg(test)]
mod tests {
    use factory_module_api::agent::{ToolCall, ToolKind, UsageReport, UsageScope};

    use super::*;

    const SECRET: &str = "sk-live-ABCDEFGHIJKLMNOP";

    fn redactor() -> EventRedactor {
        EventRedactor::new(Arc::new(SecretRedactor::from_raw_pairs([(
            "OPENAI_API_KEY".to_owned(),
            SECRET.to_owned(),
        )])))
    }

    fn shown(events: &[AgentEvent]) -> String {
        events
            .iter()
            .map(|event| match event {
                AgentEvent::MessageChunk { text } | AgentEvent::ThoughtChunk { text } => {
                    text.clone()
                }
                _ => String::new(),
            })
            .collect()
    }

    #[test]
    fn a_secret_split_across_chunks_with_metadata_between_never_shows() {
        let mut redactor = redactor();
        let mut out = Vec::new();
        out.extend(redactor.event(AgentEvent::message("the key is sk-live-ABC")));
        out.extend(redactor.event(AgentEvent::Usage(UsageReport::new(UsageScope::Turn))));
        out.extend(redactor.event(AgentEvent::ToolCallStarted(ToolCall::new(
            "t1",
            "Read",
            ToolKind::Read,
        ))));
        out.extend(redactor.event(AgentEvent::message("DEFGHIJKLMNOP, keep it safe")));
        out.extend(redactor.event(AgentEvent::MessageBoundary));

        let text = shown(&out);
        assert!(!text.contains("sk-live"), "{text}");
        assert!(text.contains("[secret:OPENAI_API_KEY]"), "{text}");
        assert_eq!(out.last(), Some(&AgentEvent::MessageBoundary));
        let (_, persisted, _) = redactor.finish_turn();
        assert_eq!(persisted, text);
    }

    #[test]
    fn metadata_does_not_flush_the_message_stream() {
        let mut redactor = redactor();
        let first = redactor.event(AgentEvent::message("sk-live-ABCD"));
        assert!(
            shown(&first).is_empty(),
            "a possible secret start was let through"
        );
        let usage = redactor.event(AgentEvent::Usage(UsageReport::new(UsageScope::Turn)));
        assert_eq!(usage.len(), 1, "metadata is passed on, and flushes nothing");
        assert!(shown(&usage).is_empty());
    }

    #[test]
    fn the_turn_end_closes_open_streams() {
        let mut redactor = redactor();
        redactor.event(AgentEvent::thought("thinking about it"));
        redactor.event(AgentEvent::message("done"));
        let (events, text, _) = redactor.finish_turn();
        assert_eq!(shown(&events), "thinking about itdone");
        assert!(events.contains(&AgentEvent::ThoughtBoundary));
        assert!(events.contains(&AgentEvent::MessageBoundary));
        assert_eq!(text, "done");
        assert!(redactor.finish_turn().0.is_empty());
    }

    #[test]
    fn text_from_outside_a_turn_is_shown_but_left_out_of_its_reply() {
        let mut redactor = redactor();
        assert!(shown(&redactor.event(AgentEvent::message("an earlier reply"))).is_empty());
        let closed = redactor.close_streams();
        assert_eq!(shown(&closed), "an earlier reply");
        assert_eq!(closed.last(), Some(&AgentEvent::MessageBoundary));
        assert!(redactor.close_streams().is_empty());

        redactor.event(AgentEvent::message("this turn's reply"));
        assert_eq!(redactor.finish_turn().1, "this turn's reply");
    }

    #[test]
    fn tool_calls_warnings_and_errors_are_redacted() {
        let mut redactor = redactor();
        let call = ToolCall::new(
            "t1",
            format!("curl -H 'Bearer {SECRET}'"),
            ToolKind::Execute,
        )
        .with_raw_input(serde_json::json!({ "command": format!("echo {SECRET}") }))
        .with_diff(FileDiff::new("config.env", format!("KEY={SECRET}")));
        let out = redactor.event(AgentEvent::ToolCallStarted(call));
        let update = redactor.event(AgentEvent::ToolCallUpdated(
            ToolCallUpdate::new("t1").with_output_text(format!("got {SECRET}")),
        ));
        let warning = redactor.event(AgentEvent::warning(format!("leaked {SECRET}")));
        for event in out.iter().chain(&update).chain(&warning) {
            let json = serde_json::to_string(event).unwrap();
            assert!(!json.contains(SECRET), "{json}");
        }

        let err = redactor.error(AgentError::ProcessFailed {
            message: format!("exited: {SECRET}"),
            exit_code: Some(1),
        });
        assert!(!err.to_string().contains(SECRET));
        assert!(matches!(
            err,
            AgentError::ProcessFailed {
                exit_code: Some(1),
                ..
            }
        ));
    }

    #[test]
    fn keep_independent_tool_streams_until_the_last_delta() {
        let mut redactor = redactor();
        let delta = |id, text: &str| {
            AgentEvent::ToolCallUpdated(ToolCallUpdate::new(id).with_output_delta(text))
        };
        let snapshot = |id, text: &str| {
            AgentEvent::ToolCallUpdated(ToolCallUpdate::new(id).with_output_text(text))
        };
        let mut events = vec![];
        for event in [
            delta("a", "a"),
            snapshot("b", "a"),
            delta("a", "ab"),
            snapshot("b", "ab"),
            delta("c", &SECRET[..3]),
            snapshot("d", &SECRET[..7]),
            delta("c", &SECRET[3..]),
            delta("d", &SECRET[7..]),
        ] {
            events.extend(redactor.event(event));
        }
        events.extend(redactor.finish_turn().0);
        let mut fields = BTreeMap::<String, String>::new();
        for event in events {
            let AgentEvent::ToolCallUpdated(update) = event else {
                panic!()
            };
            let field = fields.entry(update.id).or_default();
            if !update.append_output {
                field.clear()
            }
            field.push_str(&update.output_text.unwrap());
        }
        assert_eq!(fields["a"], "aab");
        assert_eq!(fields["b"], "ab");
        for id in ["c", "d"] {
            assert!(!fields[id].contains(SECRET));
            assert!(fields[id].starts_with("[secret:"));
        }
        assert!(redactor.finish_turn().0.is_empty());
    }
}
