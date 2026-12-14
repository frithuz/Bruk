//! One owner per logical turn, including the startup that precedes its first
//! prompt. Provider callbacks can arrive on any thread and never own this span.
use super::*;
use crate::telemetry::{Confidence, Failure, Role, Source, Telemetry};
use factory_module_api::agent::PromptContent;

pub(super) struct SessionTrace {
    telemetry: Telemetry,
    pending: Mutex<Option<Span>>,
    provider: String,
    agent_id: String,
    requested_model: Option<String>,
    role: Role,
}

impl SessionTrace {
    pub(super) fn new(telemetry: &Telemetry, request: &SessionRequest) -> Self {
        let provider = request.provider.as_str();
        Self {
            telemetry: telemetry.clone(),
            pending: Mutex::default(),
            provider: provider.into(),
            agent_id: telemetry.opaque("agent", request.agent_id.as_deref().unwrap_or(provider)),
            requested_model: request.model.clone(),
            role: if request.subagent_id.is_some() {
                Role::Child
            } else {
                Role::Lead
            },
        }
    }

    pub(super) fn start(&self, parent: Option<&Context>) -> Span {
        let mut span = match parent.filter(|p| p.belongs_to(&self.telemetry)) {
            Some(parent) => parent.child(Operation::Turn),
            None => self.telemetry.start(Operation::Turn),
        };
        let id = span.context().context.span_id;
        let f = span.fields();
        f.turn_id = Some(id);
        f.provider = Some(self.provider.clone());
        f.agent_id = Some(self.agent_id.clone());
        f.requested_model = self.requested_model.clone();
        f.role = Some(self.role);
        span
    }

    pub(super) fn bind(&self, operation: Span) {
        *lock(&self.pending) = Some(operation);
    }

    pub(super) fn turn(&self) -> Span {
        // A later prompt on a live session must never inherit the original
        // launch parent. Only refusal recovery reuses the current operation.
        lock(&self.pending)
            .take()
            .unwrap_or_else(|| self.start(None))
    }

    pub(super) fn abandon(&self) {
        let pending = lock(&self.pending).take();
        if let Some(turn) = pending {
            turn.finish(Outcome::Cancelled);
        }
    }
}

pub(super) fn capture_prompt(span: &mut Span, request: &PromptRequest, callbacks: &HostCallbacks) {
    if request.content.len() == 1
        && span.context().captures(|c| c.prompts)
        && let Some(PromptContent::Text { text }) = request.content.first()
    {
        // Attachments, copied files and system instructions are never prompt text.
        span.fields().content.prompt = Some(lock(&callbacks.state).redactor.text(text));
    }
}

pub(super) fn stop(stop: StopReason) -> Outcome {
    match stop {
        StopReason::EndTurn => Outcome::Success,
        StopReason::Refusal => Outcome::Refused,
        StopReason::Cancelled => Outcome::Cancelled,
        StopReason::MaxTokens | StopReason::MaxTurnRequests => Outcome::Interrupted,
        _ => Outcome::Unknown,
    }
}

pub(super) fn error(span: &mut Span, error: &HostError, quiet: bool) -> Outcome {
    let f = span.fields();
    f.incomplete = true;
    let failure = match error {
        _ if quiet => Failure::Timeout,
        _ if error.is_cancelled() => return Outcome::Cancelled,
        HostError::SessionClosed | HostError::ShutDown => return Outcome::Interrupted,
        HostError::Agent(AgentError::Timeout { .. }) => Failure::Timeout,
        HostError::Agent(AgentError::ProcessFailed { exit_code, .. }) => {
            f.exit_code = *exit_code;
            Failure::Process
        }
        HostError::Agent(AgentError::QuotaExceeded { .. }) => Failure::Quota,
        HostError::Agent(AgentError::AuthRequired { .. }) => Failure::Authentication,
        HostError::Agent(AgentError::McpServerFailed { .. }) => Failure::Mcp,
        HostError::Agent(AgentError::Protocol { .. }) => Failure::Protocol,
        HostError::UnknownAgent(_)
        | HostError::ModuleOff { .. }
        | HostError::Agent(AgentError::NotInstalled { .. }) => Failure::Unavailable,
        HostError::Workspace(_) => Failure::Workspace,
        _ => Failure::Other,
    };
    f.failure = Some(failure);
    if failure == Failure::Timeout {
        Outcome::Timeout
    } else {
        Outcome::Failure
    }
}

pub(super) fn complete(mut span: Span, result: &Result<TurnOutcome, TurnError>, quiet: bool) {
    let (status, usage) = match result {
        Ok(turn) => {
            let stop = stop(turn.stop_reason);
            let f = span.fields();
            f.stop = Some(stop);
            let status = if quiet {
                f.failure = Some(Failure::Timeout);
                Outcome::Timeout
            } else if turn.gave_up_after_refusals {
                f.failure = Some(Failure::Refusal);
                Outcome::Refused
            } else if turn
                .read_only_check
                .as_ref()
                .and_then(ReadOnlyCheck::report)
                .is_some()
            {
                f.failure = Some(Failure::Workspace);
                Outcome::Denied
            } else {
                stop
            };
            // A successful transport alone cannot corroborate a provider
            // response. Message text is never promoted to a provider error.
            let uncertain = stop == Outcome::Success
                && (turn.usage.is_none()
                    || f.provider.as_deref() == Some("antigravity")
                        && turn.message_text.contains("⚠ agent executor error:"));
            f.provider_outcome = Some(if uncertain { Outcome::Unknown } else { stop });
            f.confidence = Some(if uncertain {
                Confidence::Uncertain
            } else {
                Confidence::Verified
            });
            f.incomplete = uncertain || stop != Outcome::Success;
            (status, turn.usage.as_ref())
        }
        Err(turn) => {
            let status = error(&mut span, &turn.error, quiet);
            span.fields().provider_outcome = Some(status);
            (status, turn.usage.as_deref())
        }
    };
    let f = span.fields();
    f.source = Some(if f.acp_stop.is_some() {
        Source::Acp
    } else {
        Source::Module
    });
    f.usage = usage
        .filter(|usage| usage.scope == UsageScope::Turn)
        .cloned();
    f.reported_model = f.usage.as_ref().and_then(|u| u.model.clone());
    span.finish(status);
}
