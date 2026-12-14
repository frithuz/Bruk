//! Keep a bounded set per prompt. A tool's raw result can arrive in a
//! separate update immediately after "completed". Keep the original end
//! time and dispatch once, outside the callbacks' redaction lock.
use super::*;
use crate::telemetry::ToolKind as Kind;

pub(super) struct Calls {
    parent: Context,
    calls: BTreeMap<String, Call>,
}

struct Call {
    span: Span,
    terminal: Option<(Outcome, u64)>,
}

fn kind(tool: ToolKind) -> Kind {
    match tool {
        ToolKind::Read => Kind::Read,
        ToolKind::Execute => Kind::Command,
        ToolKind::Edit | ToolKind::Delete | ToolKind::Move => Kind::Edit,
        ToolKind::Search => Kind::Search,
        _ => Kind::Other,
    }
}

impl Calls {
    pub(super) fn new(parent: Context) -> Self {
        Self {
            parent,
            calls: BTreeMap::new(),
        }
    }

    fn id(&self, call: &str) -> String {
        self.parent
            .telemetry()
            .opaque(&self.parent.context.span_id, call)
    }

    pub(super) fn event(&mut self, event: &AgentEvent) {
        let (id, status) = match event {
            AgentEvent::ToolCallStarted(call) if !is_subagent_tool_call(call) => {
                let id = self.id(&call.id);
                if self.calls.len() >= 512 || self.calls.contains_key(&id) {
                    return;
                }
                let mut span = self.parent.child(Operation::Tool);
                span.fields().tool_kind = Some(kind(call.kind));
                span.fields().tool_id = Some(id.clone());
                if self.parent.captures(|c| c.tools && c.tool_inputs) {
                    span.fields().content.tool_input = call
                        .raw_input
                        .as_ref()
                        .map(ToString::to_string)
                        .filter(|text| text.len() <= 4096);
                }
                self.calls.insert(
                    id.clone(),
                    Call {
                        span,
                        terminal: None,
                    },
                );
                (id, Some(call.status))
            }
            AgentEvent::ToolCallUpdated(update) => (self.id(&update.id), update.status),
            _ => return,
        };
        let Some(call) = self.calls.get_mut(&id) else {
            return;
        };
        let fields = call.span.fields();
        if let AgentEvent::ToolCallUpdated(update) = event {
            if fields.tool_kind == Some(Kind::Command)
                && let Some(code) = update
                    .raw_output
                    .as_ref()
                    .and_then(|raw| raw.get("exit_code"))
                    .and_then(|code| code.as_i64())
                    .and_then(|code| i32::try_from(code).ok())
                && fields.exit_code.is_none()
            {
                fields.exit_code = Some(code);
            }
            if self.parent.captures(|c| c.tools && c.tool_outputs)
                && let Some(text) = update
                    .output_text
                    .as_ref()
                    .filter(|text| text.len() <= 4096)
            {
                fields.content.tool_output = Some(text.clone());
            }
        }
        if let Some(outcome) = match status {
            Some(ToolCallStatus::Completed) => Some(Outcome::Success),
            Some(ToolCallStatus::Failed) => Some(Outcome::Failure),
            _ => None,
        } {
            call.terminal
                .get_or_insert((outcome, self.parent.telemetry().now_ns()));
        }
    }

    pub(super) fn permission(&self, request: &PermissionRequest) -> Span {
        let id = self.id(&request.tool_call_id);
        let mut span = match self.calls.get(&id) {
            Some(call) => call.span.child(Operation::Permission),
            None => self.parent.child(Operation::Permission),
        };
        span.fields().tool_id = Some(id);
        span.fields().tool_kind = Some(kind(request.kind));
        span
    }

    pub(super) fn deny(&mut self, id: &str) {
        let key = self.id(id);
        if let Some(call) = self.calls.get_mut(&key) {
            call.terminal = Some((Outcome::Denied, self.parent.telemetry().now_ns()));
        }
    }

    pub(super) fn finish(self, cancelled: bool) {
        for mut call in self.calls.into_values() {
            let (mut outcome, end) = call.terminal.unwrap_or_else(|| {
                call.span.fields().incomplete = true;
                (
                    if cancelled {
                        Outcome::Cancelled
                    } else {
                        Outcome::Interrupted
                    },
                    self.parent.telemetry().now_ns(),
                )
            });
            // Preserve the transport completion even if the command failed.
            if call.span.fields().tool_kind == Some(Kind::Command) {
                call.span.fields().stop = call.terminal.map(|(status, _)| status);
            }
            if outcome == Outcome::Success && call.span.fields().exit_code.is_some_and(|v| v != 0) {
                outcome = Outcome::Failure;
            }
            call.span.finish_at(outcome, end);
        }
    }
}
