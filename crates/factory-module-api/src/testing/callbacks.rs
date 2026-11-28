//! Callbacks and sinks that record what a module sends.

use std::{fmt, sync::Mutex};

use super::lock;
use crate::{
    ProgressReport, ProgressSink,
    agent::{
        AgentEvent, AgentSessionCallbacks, AuthEvent, AuthEventSink, PermissionDecision,
        PermissionOptionKind, PermissionRequest,
    },
};

type Policy = Box<dyn Fn(&PermissionRequest) -> PermissionDecision + Send + Sync>;

/// [`AgentSessionCallbacks`] that keep every event and permission request, in order, and answer
/// permission requests with a policy.
pub struct RecordingSessionCallbacks {
    events: Mutex<Vec<AgentEvent>>,
    requests: Mutex<Vec<PermissionRequest>>,
    policy: Policy,
}

impl RecordingSessionCallbacks {
    /// Refuses every permission request (with [`PermissionOptionKind::RejectOnce`], or
    /// [`PermissionDecision::Cancelled`] when the agent doesn't offer it).
    pub fn new() -> Self {
        Self::with_policy(|request| request.choose(&[PermissionOptionKind::RejectOnce]))
    }

    /// Allows every permission request once ([`PermissionOptionKind::AllowOnce`]), as Bruk does
    /// for a full-access session. Like every Bruk policy, it still refuses the kinds that
    /// [`ToolKind::always_refused`](crate::agent::ToolKind::always_refused) names (a
    /// [`ToolKind::SwitchMode`](crate::agent::ToolKind::SwitchMode)).
    pub fn allowing_once() -> Self {
        Self::with_policy(|request| {
            if request.kind.always_refused() {
                request.choose(&[PermissionOptionKind::RejectOnce])
            } else {
                request.choose(&[PermissionOptionKind::AllowOnce])
            }
        })
    }

    /// Answers permission requests with `policy`.
    pub fn with_policy<F>(policy: F) -> Self
    where
        F: Fn(&PermissionRequest) -> PermissionDecision + Send + Sync + 'static,
    {
        Self {
            events: Mutex::default(),
            requests: Mutex::default(),
            policy: Box::new(policy),
        }
    }

    pub fn events(&self) -> Vec<AgentEvent> {
        lock(&self.events).clone()
    }

    pub fn permission_requests(&self) -> Vec<PermissionRequest> {
        lock(&self.requests).clone()
    }

    /// Every [`AgentEvent::MessageChunk`] joined together.
    pub fn message_text(&self) -> String {
        lock(&self.events)
            .iter()
            .filter_map(|event| match event {
                AgentEvent::MessageChunk { text } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    /// Every [`AgentEvent::ThoughtChunk`] joined together.
    pub fn thought_text(&self) -> String {
        lock(&self.events)
            .iter()
            .filter_map(|event| match event {
                AgentEvent::ThoughtChunk { text } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    /// Forgets what was recorded.
    pub fn clear(&self) {
        lock(&self.events).clear();
        lock(&self.requests).clear();
    }
}

impl Default for RecordingSessionCallbacks {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for RecordingSessionCallbacks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecordingSessionCallbacks")
            .field("events", &lock(&self.events).len())
            .field("permission_requests", &lock(&self.requests).len())
            .finish_non_exhaustive()
    }
}

impl AgentSessionCallbacks for RecordingSessionCallbacks {
    fn on_event(&self, event: AgentEvent) {
        lock(&self.events).push(event);
    }

    fn request_permission(&self, request: PermissionRequest) -> PermissionDecision {
        let decision = (self.policy)(&request);
        lock(&self.requests).push(request);
        decision
    }
}

/// An [`AuthEventSink`] that keeps every event.
#[derive(Debug, Default)]
pub struct RecordingAuthEvents {
    events: Mutex<Vec<AuthEvent>>,
}

impl RecordingAuthEvents {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn events(&self) -> Vec<AuthEvent> {
        lock(&self.events).clone()
    }
}

impl AuthEventSink for RecordingAuthEvents {
    fn emit(&self, event: AuthEvent) {
        lock(&self.events).push(event);
    }
}

/// A [`ProgressSink`] that keeps every report.
#[derive(Debug, Default)]
pub struct RecordingProgress {
    reports: Mutex<Vec<ProgressReport>>,
}

impl RecordingProgress {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reports(&self) -> Vec<ProgressReport> {
        lock(&self.reports).clone()
    }

    pub fn last(&self) -> Option<ProgressReport> {
        lock(&self.reports).last().cloned()
    }
}

impl ProgressSink for RecordingProgress {
    fn report(&self, report: ProgressReport) {
        lock(&self.reports).push(report);
    }
}
