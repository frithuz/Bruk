//! One owner per logical turn, including the startup that precedes its first
//! prompt. Provider callbacks can arrive on any thread and never own this span.
use super::*;
use crate::telemetry::{Confidence, Failure, Role, Source, Telemetry};
use factory_module_api::agent::PromptContent;

/// ACP usage metadata must survive even when prompt normalization converts
/// the transport result into an error. It never owns a second charge.
#[derive(Default)]
pub(super) struct AcpEvidence {
    pub messages: transcript::Messages,
    pub codex_message: Option<String>,
    pub stop: Option<StopReason>,
    pub configured: Option<String>,
    pub reported: Option<String>,
    pub tokens_reported: Option<bool>,
    pub snapshot_only: bool,
}

impl AcpEvidence {
    pub(super) fn apply(self, operation: &mut Span, attempt: &mut Span) {
        let f = attempt.fields();
        f.acp_stop = self.stop;
        let Some(tokens) = self.tokens_reported else {
            return;
        };
        f.source = Some(Source::Acp);
        f.configured_model = self.configured.clone();
        f.reported_model = self.reported.clone();
        f.incomplete = self.snapshot_only;

        let f = operation.fields();
        f.acp_stop = self.stop;
        f.configured_model = self.configured;
        // A recovered turn may have used different models. Each prompt
        // retains its own evidence. Only a common model labels the sum.
        if f.tokens_reported.is_none() {
            f.reported_model = self.reported;
        } else if f.reported_model != self.reported {
            f.reported_model = None;
        }
        f.incomplete |= self.snapshot_only || !tokens;
        f.tokens_reported = Some(tokens || f.tokens_reported == Some(true));
    }
}

pub(super) struct SessionTrace {
    telemetry: Telemetry,
    pending: Mutex<Option<Span>>,
    provider: String,
    agent_id: String,
    requested_model: Option<String>,
    role: Role,
    private_artifacts: bool,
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
            private_artifacts: request.private_artifacts,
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
        // Set this even for later turns or a missing/cross-host parent.
        // A provider can start streaming during session startup.
        if self.private_artifacts {
            span.protect_artifacts();
        }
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

impl HostSession {
    /// Apply the same plain-text and session redaction rules to the original
    /// chat request and each individual prompt attempt.
    pub fn trace_prompt(&self, span: &Span, request: &PromptRequest) -> Option<String> {
        if let [PromptContent::Text { text }] = request.content.as_slice()
            && !self.inner.trace.private_artifacts
            && span.context().captures(|c| c.prompts)
        {
            Some(lock(&self.inner.callbacks.state).redactor.text(text))
        } else {
            None
        }
    }
}

pub(super) fn stop(stop: StopReason) -> Outcome {
    match stop {
        StopReason::EndTurn => Outcome::Success,
        StopReason::Suspended => Outcome::Held,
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
        | HostError::Agent(AgentError::NotInstalled { .. } | AgentError::ModelUnavailable { .. }) => {
            Failure::Unavailable
        }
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
                    || f.incomplete
                    || f.provider.as_deref() == Some("antigravity")
                        && turn.message_text.contains("⚠ agent executor error:"));
            f.provider_outcome = Some(if uncertain { Outcome::Unknown } else { stop });
            f.confidence = Some(if uncertain {
                Confidence::Uncertain
            } else {
                Confidence::Verified
            });
            f.incomplete |= uncertain || stop != Outcome::Success;
            (status, turn.usage.as_ref())
        }
        Err(turn) => {
            let status = error(&mut span, &turn.error, quiet);
            span.fields().provider_outcome = Some(status);
            (status, turn.usage.as_deref())
        }
    };
    let f = span.fields();
    f.source = Some(if f.tokens_reported.is_some() || f.acp_stop.is_some() {
        Source::Acp
    } else {
        Source::Module
    });
    f.usage = usage
        .filter(|usage| usage.scope == UsageScope::Turn)
        .filter(|usage| f.tokens_reported != Some(false) || usage.cost_micros.is_some())
        .cloned();
    if f.source == Some(Source::Module) {
        f.reported_model = f.usage.as_ref().and_then(|u| u.model.clone());
    }
    span.finish(status);
}
