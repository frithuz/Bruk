//! Host restrictions intersect each route's grant before any queue or callback.
use super::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Capture {
    pub workflows: bool,
    pub chats: bool,
    pub tools: bool,
    pub native: bool,
    pub transcript: bool,
    pub codex_rollout: bool,
    pub prompts: bool,
    pub replies: bool,
    pub tool_inputs: bool,
    pub tool_outputs: bool,
}
impl Default for Capture {
    fn default() -> Self {
        Self {
            workflows: true,
            chats: true,
            tools: true,
            native: false,
            transcript: false,
            codex_rollout: false,
            prompts: false,
            replies: false,
            tool_inputs: false,
            tool_outputs: false,
        }
    }
}
impl Capture {
    pub fn intersect(self, other: Self) -> Self {
        Self {
            workflows: self.workflows && other.workflows,
            chats: self.chats && other.chats,
            tools: self.tools && other.tools,
            native: self.native && other.native,
            transcript: self.transcript && other.transcript,
            codex_rollout: self.codex_rollout && other.codex_rollout,
            prompts: self.prompts && other.prompts,
            replies: self.replies && other.replies,
            tool_inputs: self.tool_inputs && other.tool_inputs,
            tool_outputs: self.tool_outputs && other.tool_outputs,
        }
    }
    pub(super) fn permits(self, area: Area, op: Operation) -> bool {
        (match area {
            Area::Workflow => self.workflows,
            Area::Chat => self.chats,
            Area::Agent => self.chats && self.workflows,
        }) && (self.tools || !matches!(op, Operation::Tool | Operation::Permission))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct Grant {
    pub traces: bool,
    pub metrics: bool,
    pub capture: Capture,
}

impl Context {
    // A session exchanging private files can echo them through tools,
    // recovery prompts or replies. Keep usage and outcome observations,
    // but never start an auxiliary collector or enqueue any content.
    pub(super) fn limit(&self, mut capture: Capture) -> Capture {
        if self.private_artifacts {
            capture.prompts = false;
            capture.replies = false;
            capture.tool_inputs = false;
            capture.tool_outputs = false;
            capture.native = false;
            capture.transcript = false;
            capture.codex_rollout = false;
        }
        capture
    }

    /// Check before opening any input or allocating buffers. Check again on dispatch.
    pub fn captures(&self, consent: impl Fn(Capture) -> bool) -> bool {
        let r = lock(&self.telemetry.0.routes);
        r.sinks.values().any(|s| {
            let c = self.limit(s.grant.capture.intersect(r.capture));
            self.permits(s) && s.grant.traces && c.permits(self.area, Operation::Turn) && consent(c)
        })
    }
}

impl Telemetry {
    pub fn set_capture(&self, capture: Capture) {
        let mut r = lock(&self.0.routes);
        if r.capture != capture {
            // Queued records cannot be rewritten after a grant is narrowed.
            let retired: Vec<_> = r
                .sinks
                .extract_if(.., |_, s| matches!(s.sink, Sink::Queue(_)))
                .collect();
            r.capture = capture;
            r.generation += 1;
            let generation = r.generation;
            for sink in r.sinks.values_mut() {
                sink.generation = generation;
            }
            // Queue cancellation can close a linked artifact reader.
            drop(r);
            drop(retired);
        }
    }
    pub fn capture(&self) -> Capture {
        lock(&self.0.routes).capture
    }
    pub(super) fn label(&self, label: &mut Option<String>, kind: &str) {
        if let Some(value) = label {
            let known = matches!(
                value.as_str(),
                "claude"
                    | "codex"
                    | "antigravity"
                    | "openrouter"
                    | "bruk.claude"
                    | "bruk.codex"
                    | "bruk.antigravity"
                    | "bruk.openrouter"
                    | "claude-fable-5-2"
                    | "claude-haiku-5-5"
                    | "claude-sonnet-5-5"
                    | "claude-sonnet-4-6"
                    | "claude-opus-5-5"
                    | "claude-opus-4-6"
                    | "gpt-5.5"
                    | "gpt-5.6-luna"
                    | "gpt-6.2-sol"
                    | "gpt-6.2-astra"
                    | "gpt-6.1-terra"
                    | "gemini-3.8-flash"
                    | "gemini-3.6-flash"
                    | "gemini-4-neon"
            );
            // Model aliases and third-party IDs may include project names, URLs
            // and even API keys. Keep equality within a profile, never the text.
            if !known {
                *value = self.opaque(kind, value);
            }
        }
    }
    fn text(&self, value: &mut Option<String>, allowed: bool) {
        if !allowed {
            *value = None;
            return;
        }
        if let Some(v) = value {
            // Input is a whole prompt or a fully stream-redacted event. Run
            // the live secret set before truncation, never on split prefixes.
            let safe = self.0.redactors.redact(v);
            let lower = safe.to_ascii_lowercase();
            if [
                "authorization",
                "api_key",
                "api-key",
                "password",
                "bearer ",
                "private key",
                "access_token",
                "secret=",
                "sk-",
                "https://",
                "http://",
            ]
            .iter()
            .any(|needle| lower.contains(needle))
            {
                *value = None;
            } else {
                *v = safe[..safe.floor_char_boundary(4096)].into()
            }
        }
    }
    pub(super) fn approved(&self, area: Area, record: &Record, grant: Grant) -> Option<Record> {
        let c = grant.capture;
        match record {
            Record::Trace(span) if grant.traces && c.permits(area, span.operation) => {
                if !span.context.valid()
                    || span.parent_id.as_ref().is_some_and(|s| !valid_id(s, 16))
                {
                    return None;
                }
                let mut s = span.clone();
                let f = &mut s.fields;
                if !c.tools && f.tool_kind.is_some() {
                    return None;
                }
                let permitted = |source| match source {
                    Source::Native => c.native,
                    Source::Transcript => c.transcript,
                    Source::CodexRollout => c.codex_rollout,
                    _ => true,
                };
                if !f.source.is_none_or(permitted) {
                    return None;
                }
                s.events
                    .retain(|event| c.permits(area, event.operation) && permitted(event.source));
                for id in [
                    &mut f.run_id,
                    &mut f.workflow_id,
                    &mut f.workflow_version,
                    &mut f.step_execution_id,
                    &mut f.step_id,
                    &mut f.session_id,
                    &mut f.turn_id,
                    &mut f.child_id,
                    &mut f.tool_id,
                    &mut f.agent_id,
                ] {
                    if let Some(v) = id
                        && !valid_id(v, 32)
                        && !valid_id(v, 16)
                    {
                        *v = self.opaque("id", v);
                    }
                }
                for provider in [&mut f.provider, &mut f.reported_provider] {
                    self.label(provider, "provider")
                }
                for model in [
                    &mut f.configured_model,
                    &mut f.requested_model,
                    &mut f.reported_model,
                ] {
                    self.label(model, "model")
                }
                if let Some(usage) = &mut f.usage {
                    usage.model = None;
                    usage.context_used_tokens = None;
                    usage.context_window_tokens = None;
                }
                let host_content = !matches!(
                    f.source,
                    Some(Source::Native | Source::Transcript | Source::CodexRollout)
                );
                self.text(&mut f.content.prompt, host_content && c.prompts);
                self.text(&mut f.content.reply, host_content && c.replies);
                self.text(
                    &mut f.content.tool_input,
                    host_content && c.tools && c.tool_inputs,
                );
                let output_allowed = host_content && c.tools && c.tool_outputs;
                let provided = f.content.tool_output.is_some();
                self.text(&mut f.content.tool_output, output_allowed);
                if s.operation == Operation::Tool && f.tool_id.is_some() {
                    f.tool_output_status = Some(match f.content.tool_output.as_deref() {
                        _ if !output_allowed => ToolOutput::Withheld,
                        Some("") => ToolOutput::Empty,
                        Some(_) => ToolOutput::Captured,
                        None if provided => ToolOutput::Filtered,
                        None => f.tool_output_status.unwrap_or(ToolOutput::Missing),
                    });
                }
                Some(Record::Trace(s))
            }
            _ => None,
        }
    }
}
