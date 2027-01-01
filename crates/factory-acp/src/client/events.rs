//! What a session reports: `session/update`s turned into [`AgentEvent`]s.
//!
//! Message and thought text get explicit boundaries, so the host's redaction flushes a stream
//! only when its block is complete: when the other stream starts, when the agent starts a new
//! message (a new `messageId`), when a tool call starts, when the user's turn is replayed, and
//! when the turn ends. Tool calls are remembered by id, so a permission request or an update that
//! leaves fields out still says what the call is.

use std::collections::HashMap;

use agent_client_protocol::v1::schema as acp;
use factory_module_api::agent::{
    AgentEvent, FileDiff, FileLocation, PlanEntry, PlanEntryStatus, PlanPriority, ToolCall,
    ToolCallStatus, ToolCallUpdate, ToolKind,
};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stream {
    Message,
    Thought,
}

/// What a session remembers about a tool call.
#[derive(Debug, Clone)]
pub(crate) struct ToolInfo {
    pub(crate) title: String,
    pub(crate) kind: ToolKind,
    pub(crate) raw_input: Option<Value>,
    pub(crate) locations: Vec<FileLocation>,
}

/// A session's streams and tool calls.
#[derive(Debug, Default)]
pub(crate) struct EventState {
    open: Option<Stream>,
    message_id: Option<String>,
    tools: HashMap<String, ToolInfo>,
    /// Some agents identify the MCP tool only when asking permission. Associate the name
    /// with the call, so it can accompany the result even if the title was generic.
    pub(super) mcp_tools: HashMap<String, String>,
}

impl EventState {
    /// A provider may reuse short message and tool identifiers on the
    /// next prompt. Never let an old call fill a new permission request.
    pub(crate) fn begin_turn(&mut self) {
        // The host has already closed late streams before this prompt.
        *self = Self::default();
    }

    /// Boundaries for the stream that is open, closing it.
    pub(crate) fn close_streams(&mut self) -> Vec<AgentEvent> {
        self.message_id = None;
        match self.open.take() {
            Some(Stream::Message) => vec![AgentEvent::MessageBoundary],
            Some(Stream::Thought) => vec![AgentEvent::ThoughtBoundary],
            None => Vec::new(),
        }
    }

    fn open(&mut self, stream: Stream, message_id: Option<&str>, out: &mut Vec<AgentEvent>) {
        let new_message = match (self.message_id.as_deref(), message_id) {
            (Some(open), Some(next)) => open != next,
            _ => false,
        };
        if self.open != Some(stream) || new_message {
            out.extend(self.close_streams());
        }
        self.open = Some(stream);
        if let Some(message_id) = message_id {
            self.message_id = Some(message_id.to_owned());
        }
    }

    pub(crate) fn tool(&self, id: &str) -> Option<&ToolInfo> {
        self.tools.get(id)
    }

    /// Remembers a tool call first seen in a permission request, and says whether it is new.
    pub(crate) fn remember_tool(&mut self, id: &str, info: ToolInfo) -> bool {
        if self.tools.contains_key(id) {
            return false;
        }
        self.tools.insert(id.to_owned(), info);
        true
    }
}

/// The text a content block shows in a reply.
pub(crate) fn block_text(block: &acp::ContentBlock) -> Option<String> {
    match block {
        acp::ContentBlock::Text(text) => Some(text.text.clone()),
        acp::ContentBlock::ResourceLink(link) => Some(format!(
            "[{}]({})",
            link.title.as_deref().unwrap_or(&link.name),
            link.uri
        )),
        _ => None,
    }
}

pub(crate) fn tool_kind(kind: &acp::ToolKind) -> ToolKind {
    match kind {
        acp::ToolKind::Read => ToolKind::Read,
        acp::ToolKind::Edit => ToolKind::Edit,
        acp::ToolKind::Delete => ToolKind::Delete,
        acp::ToolKind::Move => ToolKind::Move,
        acp::ToolKind::Search => ToolKind::Search,
        acp::ToolKind::Execute => ToolKind::Execute,
        acp::ToolKind::Think => ToolKind::Think,
        acp::ToolKind::Fetch => ToolKind::Fetch,
        acp::ToolKind::SwitchMode => ToolKind::SwitchMode,
        _ => ToolKind::Other,
    }
}

fn tool_status(status: &acp::ToolCallStatus) -> ToolCallStatus {
    match status {
        acp::ToolCallStatus::InProgress => ToolCallStatus::InProgress,
        acp::ToolCallStatus::Completed => ToolCallStatus::Completed,
        acp::ToolCallStatus::Failed => ToolCallStatus::Failed,
        _ => ToolCallStatus::Pending,
    }
}

pub(crate) fn locations(locations: &[acp::ToolCallLocation]) -> Vec<FileLocation> {
    locations
        .iter()
        .map(|location| {
            let out = FileLocation::new(location.path.clone());
            match location.line {
                Some(line) => out.with_line(line),
                None => out,
            }
        })
        .collect()
}

// A reference to a terminal, non-text media or unknown content cannot
// stand in for an empty result. Providers can supply terminal data later.
fn unsupported(content: &[acp::ToolCallContent]) -> bool {
    content.iter().any(|item| match item {
        acp::ToolCallContent::Content(c) => !matches!(
            c.content,
            acp::ContentBlock::Text(_) | acp::ContentBlock::ResourceLink(_)
        ),
        acp::ToolCallContent::Diff(_) => false,
        _ => true,
    })
}

/// A tool call's text output and diffs.
pub(crate) fn tool_content(content: &[acp::ToolCallContent]) -> (Option<String>, Vec<FileDiff>) {
    let mut text = Vec::new();
    let mut diffs = Vec::new();
    for item in content {
        match item {
            acp::ToolCallContent::Content(content) => {
                if let Some(block) = block_text(&content.content) {
                    text.push(block);
                }
            }
            acp::ToolCallContent::Diff(diff) => {
                let out = FileDiff::new(diff.path.clone(), diff.new_text.clone());
                diffs.push(match &diff.old_text {
                    Some(old) => out.with_old_text(old.clone()),
                    None => out,
                });
            }
            _ => {}
        }
    }
    let text = (!text.is_empty()).then(|| text.join("\n"));
    (text, diffs)
}

fn plan_entry(entry: &acp::PlanEntry) -> PlanEntry {
    let priority = match entry.priority {
        acp::PlanEntryPriority::High => PlanPriority::High,
        acp::PlanEntryPriority::Low => PlanPriority::Low,
        _ => PlanPriority::Medium,
    };
    let status = match entry.status {
        acp::PlanEntryStatus::InProgress => PlanEntryStatus::InProgress,
        acp::PlanEntryStatus::Completed => PlanEntryStatus::Completed,
        _ => PlanEntryStatus::Pending,
    };
    PlanEntry::new(entry.content.clone())
        .with_priority(priority)
        .with_status(status)
}

fn started(id: &str, info: &ToolInfo, status: ToolCallStatus, diffs: &[FileDiff]) -> AgentEvent {
    let mut call = ToolCall::new(id, info.title.clone(), info.kind).with_status(status);
    if let Some(raw) = &info.raw_input {
        call = call.with_raw_input(raw.clone());
    }
    for location in &info.locations {
        call = call.with_location(location.clone());
    }
    for diff in diffs {
        call = call.with_diff(diff.clone());
    }
    AgentEvent::ToolCallStarted(call)
}

/// The events for one content update: message and thought chunks, tool calls and plans. Mode,
/// option, usage and notice updates are the session's to handle.
pub(crate) fn convert(update: &acp::SessionUpdate, state: &mut EventState) -> Vec<AgentEvent> {
    let mut out = Vec::new();
    match update {
        acp::SessionUpdate::AgentMessageChunk(chunk) => {
            let message_id = chunk.message_id.as_ref().map(ToString::to_string);
            state.open(Stream::Message, message_id.as_deref(), &mut out);
            if let Some(text) = block_text(&chunk.content).filter(|text| !text.is_empty()) {
                out.push(AgentEvent::message(text));
            }
        }
        acp::SessionUpdate::AgentThoughtChunk(chunk) => {
            let message_id = chunk.message_id.as_ref().map(ToString::to_string);
            state.open(Stream::Thought, message_id.as_deref(), &mut out);
            if let Some(text) = block_text(&chunk.content).filter(|text| !text.is_empty()) {
                out.push(AgentEvent::thought(text));
            }
        }
        acp::SessionUpdate::UserMessageChunk(_) => out.extend(state.close_streams()),
        acp::SessionUpdate::ToolCall(call) => {
            out.extend(state.close_streams());
            let id = call.tool_call_id.to_string();
            let info = ToolInfo {
                title: call.title.clone(),
                kind: tool_kind(&call.kind),
                raw_input: call.raw_input.clone(),
                locations: locations(&call.locations),
            };
            let (text, diffs) = tool_content(&call.content);
            out.push(started(&id, &info, tool_status(&call.status), &diffs));
            if text.is_some() || call.raw_output.is_some() || unsupported(&call.content) {
                let mut update = ToolCallUpdate::new(&id);
                update.unsupported_output = unsupported(&call.content);
                if let Some(text) = text {
                    update = update.with_output_text(text);
                }
                if let Some(raw) = &call.raw_output {
                    update = update.with_raw_output(raw.clone());
                }
                out.push(AgentEvent::ToolCallUpdated(update));
            }
            state.tools.insert(id, info);
        }
        acp::SessionUpdate::ToolCallUpdate(update) => {
            let id = update.tool_call_id.to_string();
            let fields = &update.fields;
            let (text, diffs) = fields
                .content
                .as_deref()
                .map(tool_content)
                .unwrap_or_default();
            let new_locations = fields
                .locations
                .as_deref()
                .map(locations)
                .unwrap_or_default();
            let known = state.tools.contains_key(&id);
            let info = state.tools.entry(id.clone()).or_insert_with(|| ToolInfo {
                title: fields
                    .title
                    .clone()
                    .unwrap_or_else(|| "Tool call".to_owned()),
                kind: fields.kind.as_ref().map(tool_kind).unwrap_or_default(),
                raw_input: fields.raw_input.clone(),
                locations: new_locations.clone(),
            });
            if known {
                if let Some(title) = &fields.title {
                    info.title = title.clone();
                }
                if let Some(kind) = &fields.kind {
                    info.kind = tool_kind(kind);
                }
                if fields.raw_input.is_some() {
                    info.raw_input = fields.raw_input.clone();
                }
                if fields.locations.is_some() {
                    info.locations.clone_from(&new_locations);
                }
            } else {
                // An update for a call the agent never announced: announce it first.
                out.extend(state_close(&mut state.open, &mut state.message_id));
                let info = &state.tools[&id];
                let status = fields.status.as_ref().map(tool_status).unwrap_or_default();
                let mut event = started(&id, info, status, &[]);
                if let AgentEvent::ToolCallStarted(call) = &mut event {
                    call.update_only = true;
                }
                out.push(event);
            }
            let mut event = ToolCallUpdate::new(&id);
            if let Some(status) = &fields.status {
                event = event.with_status(tool_status(status));
            }
            if let Some(title) = &fields.title {
                event = event.with_title(title.clone());
            }
            // ACP content replaces the previous collection, even when
            // the replacement is empty. Omission leaves it alone.
            if let Some(content) = fields.content.as_deref() {
                event.replace_diffs = true;
                event.unsupported_output = unsupported(content);
                event.output_text = Some(text.unwrap_or_default());
            }
            if let Some(raw) = &fields.raw_output {
                event = event.with_raw_output(raw.clone());
            }
            for location in new_locations {
                event = event.with_location(location);
            }
            for diff in diffs {
                event = event.with_diff(diff);
            }
            out.push(AgentEvent::ToolCallUpdated(event));
        }
        acp::SessionUpdate::Plan(plan) => out.push(AgentEvent::PlanUpdated {
            entries: plan.entries.iter().map(plan_entry).collect(),
        }),
        _ => {}
    }
    out
}

fn state_close(open: &mut Option<Stream>, message_id: &mut Option<String>) -> Vec<AgentEvent> {
    *message_id = None;
    match open.take() {
        Some(Stream::Message) => vec![AgentEvent::MessageBoundary],
        Some(Stream::Thought) => vec![AgentEvent::ThoughtBoundary],
        None => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn update(value: Value) -> acp::SessionUpdate {
        serde_json::from_value(value).unwrap()
    }

    fn run(state: &mut EventState, updates: Vec<Value>) -> Vec<AgentEvent> {
        updates
            .into_iter()
            .flat_map(|value| convert(&update(value), state))
            .collect()
    }

    #[test]
    fn streams_get_boundaries_when_their_block_ends() {
        let mut state = EventState::default();
        let events = run(
            &mut state,
            vec![
                json!({ "sessionUpdate": "agent_thought_chunk", "content": { "type": "text", "text": "hmm" } }),
                json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "Hel" } }),
                json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "lo" } }),
                json!({ "sessionUpdate": "tool_call", "toolCallId": "t1", "title": "Read a.rs", "kind": "read" }),
                json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "Done" } }),
            ],
        );
        assert_eq!(
            events,
            [
                AgentEvent::thought("hmm"),
                AgentEvent::ThoughtBoundary,
                AgentEvent::message("Hel"),
                AgentEvent::message("lo"),
                AgentEvent::MessageBoundary,
                AgentEvent::ToolCallStarted(ToolCall::new("t1", "Read a.rs", ToolKind::Read)),
                AgentEvent::message("Done"),
            ]
        );
        assert_eq!(state.close_streams(), [AgentEvent::MessageBoundary]);
        assert!(state.close_streams().is_empty());
    }

    #[test]
    fn a_new_message_id_starts_a_new_block() {
        let mut state = EventState::default();
        let events = run(
            &mut state,
            vec![
                json!({ "sessionUpdate": "agent_message_chunk", "messageId": "m1", "content": { "type": "text", "text": "a" } }),
                json!({ "sessionUpdate": "agent_message_chunk", "messageId": "m1", "content": { "type": "text", "text": "b" } }),
                json!({ "sessionUpdate": "agent_message_chunk", "messageId": "m2", "content": { "type": "text", "text": "c" } }),
            ],
        );
        assert_eq!(
            events,
            [
                AgentEvent::message("a"),
                AgentEvent::message("b"),
                AgentEvent::MessageBoundary,
                AgentEvent::message("c"),
            ]
        );
    }

    #[test]
    fn tool_calls_carry_diffs_output_and_remembered_fields() {
        let mut state = EventState::default();
        let events = run(
            &mut state,
            vec![
                json!({
                    "sessionUpdate": "tool_call", "toolCallId": "t1", "title": "Edit a.rs", "kind": "edit",
                    "status": "pending", "rawInput": { "path": "a.rs" },
                    "locations": [{ "path": "/w/a.rs", "line": 3 }],
                    "content": [{ "type": "diff", "path": "/w/a.rs", "oldText": "x", "newText": "y" }]
                }),
                json!({
                    "sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed",
                    "content": [{ "type": "content", "content": { "type": "text", "text": "ok" } }]
                }),
            ],
        );
        let AgentEvent::ToolCallStarted(call) = &events[0] else {
            panic!("{events:?}")
        };
        assert_eq!(call.kind, ToolKind::Edit);
        assert_eq!(
            call.diffs,
            [FileDiff::new("/w/a.rs", "y").with_old_text("x")]
        );
        assert_eq!(call.locations, [FileLocation::new("/w/a.rs").with_line(3)]);
        assert_eq!(call.raw_input, Some(json!({ "path": "a.rs" })));
        let AgentEvent::ToolCallUpdated(update) = &events[1] else {
            panic!("{events:?}")
        };
        assert_eq!(update.status, Some(ToolCallStatus::Completed));
        assert_eq!(update.output_text.as_deref(), Some("ok"));
        assert_eq!(state.tool("t1").unwrap().title, "Edit a.rs");
    }

    #[test]
    fn reused_ids_do_not_carry_tool_or_message_state_to_the_next_prompt() {
        let mut state = EventState::default();
        run(
            &mut state,
            vec![
                json!({"sessionUpdate":"tool_call","toolCallId":"t1","title":"Previous","kind":"execute","rawInput":{"command":"private"}}),
                json!({"sessionUpdate":"agent_message_chunk","messageId":"step-1","content":{"type":"text","text":"previous"}}),
            ],
        );
        state.begin_turn();
        assert!(state.close_streams().is_empty());
        let events = run(
            &mut state,
            vec![
                json!({"sessionUpdate":"tool_call_update","toolCallId":"t1","status":"in_progress"}),
            ],
        );
        assert!(
            matches!(&events[0], AgentEvent::ToolCallStarted(call) if call.title=="Tool call" && call.raw_input.is_none())
        );
    }

    #[test]
    fn updates_for_unannounced_calls_announce_them() {
        let mut state = EventState::default();
        let events = run(
            &mut state,
            vec![json!({
                "sessionUpdate": "tool_call_update", "toolCallId": "t9", "title": "Run ls",
                "kind": "execute", "status": "in_progress"
            })],
        );
        assert_eq!(events.len(), 2);
        assert!(
            matches!(&events[0], AgentEvent::ToolCallStarted(call) if call.update_only && call.status == ToolCallStatus::InProgress && call.kind == ToolKind::Execute && call.title == "Run ls")
        );
        assert!(
            matches!(&events[1], AgentEvent::ToolCallUpdated(update) if update.status == Some(ToolCallStatus::InProgress))
        );
    }

    #[test]
    fn plans_replace_the_previous_one() {
        let mut state = EventState::default();
        let events = run(
            &mut state,
            vec![json!({
                "sessionUpdate": "plan",
                "entries": [
                    { "content": "Read", "priority": "high", "status": "completed" },
                    { "content": "Write", "priority": "low", "status": "pending" }
                ]
            })],
        );
        assert_eq!(
            events,
            [AgentEvent::PlanUpdated {
                entries: vec![
                    PlanEntry::new("Read")
                        .with_priority(PlanPriority::High)
                        .with_status(PlanEntryStatus::Completed),
                    PlanEntry::new("Write").with_priority(PlanPriority::Low),
                ]
            }]
        );
    }
}
