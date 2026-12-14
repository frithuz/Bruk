//! Callbacks and sinks that record what a module sends.

use std::{fmt, sync::Mutex, time::Duration};

use super::{Changes, lock};
use crate::{
    ProgressReport, ProgressSink,
    agent::{
        AgentEvent, AgentSessionCallbacks, AuthEvent, AuthEventSink, PermissionDecision,
        PermissionOptionKind, PermissionRequest, StopReason,
    },
};

type Policy = Box<dyn Fn(&PermissionRequest) -> PermissionDecision + Send + Sync>;

/// [`AgentSessionCallbacks`] that keep every event and permission request, in order, and answer
/// permission requests with a policy. A test waits for what a session sends from another thread
/// with [`RecordingSessionCallbacks::wait_for_event`] or [`RecordingSessionCallbacks::wait_until`].
pub struct RecordingSessionCallbacks {
    events: Mutex<Vec<AgentEvent>>,
    requests: Mutex<Vec<PermissionRequest>>,
    stops: Mutex<Vec<StopReason>>,
    changes: Changes,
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
            stops: Mutex::default(),
            changes: Changes::default(),
            policy: Box::new(policy),
        }
    }

    pub fn events(&self) -> Vec<AgentEvent> {
        lock(&self.events).clone()
    }

    pub fn acp_stops(&self) -> Vec<StopReason> {
        lock(&self.stops).clone()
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
        lock(&self.stops).clear();
        self.changes.note();
    }

    /// Waits up to `timeout` for an event that `matches`, recorded already or still to come, and
    /// returns the first. `None` when none came in time.
    pub fn wait_for_event(
        &self,
        matches: impl Fn(&AgentEvent) -> bool,
        timeout: Duration,
    ) -> Option<AgentEvent> {
        let mut found = None;
        self.changes.wait_until(timeout, || {
            found = lock(&self.events)
                .iter()
                .find(|event| matches(event))
                .cloned();
            found.is_some()
        });
        found
    }

    /// Waits up to `timeout` for `check` to hold, checking again each time an event or a
    /// permission request is recorded, and says whether it did. `check` can read what was
    /// recorded through the other methods (`message_text`, say).
    pub fn wait_until(&self, check: impl FnMut() -> bool, timeout: Duration) -> bool {
        self.changes.wait_until(timeout, check)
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
    fn on_acp_stop(&self, reason: StopReason) {
        lock(&self.stops).push(reason);
        self.changes.note();
    }

    fn on_event(&self, event: AgentEvent) {
        lock(&self.events).push(event);
        self.changes.note();
    }

    fn request_permission(&self, request: PermissionRequest) -> PermissionDecision {
        let decision = (self.policy)(&request);
        lock(&self.requests).push(request);
        self.changes.note();
        decision
    }
}

/// An [`AuthEventSink`] that keeps every event.
#[derive(Debug, Default)]
pub struct RecordingAuthEvents {
    events: Mutex<Vec<AuthEvent>>,
    changes: Changes,
}

impl RecordingAuthEvents {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn events(&self) -> Vec<AuthEvent> {
        lock(&self.events).clone()
    }

    /// Waits up to `timeout` for an event that `matches`, emitted already or still to come, and
    /// returns the first. `None` when none came in time.
    pub fn wait_for_event(
        &self,
        matches: impl Fn(&AuthEvent) -> bool,
        timeout: Duration,
    ) -> Option<AuthEvent> {
        let mut found = None;
        self.changes.wait_until(timeout, || {
            found = lock(&self.events)
                .iter()
                .find(|event| matches(event))
                .cloned();
            found.is_some()
        });
        found
    }
}

impl AuthEventSink for RecordingAuthEvents {
    fn emit(&self, event: AuthEvent) {
        lock(&self.events).push(event);
        self.changes.note();
    }
}

/// A [`ProgressSink`] that keeps every report.
#[derive(Debug, Default)]
pub struct RecordingProgress {
    reports: Mutex<Vec<ProgressReport>>,
    changes: Changes,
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

    /// Waits up to `timeout` for a report that `matches`, made already or still to come, and
    /// returns the first. `None` when none came in time.
    pub fn wait_for_report(
        &self,
        matches: impl Fn(&ProgressReport) -> bool,
        timeout: Duration,
    ) -> Option<ProgressReport> {
        let mut found = None;
        self.changes.wait_until(timeout, || {
            found = lock(&self.reports)
                .iter()
                .find(|report| matches(report))
                .cloned();
            found.is_some()
        });
        found
    }
}

impl ProgressSink for RecordingProgress {
    fn report(&self, report: ProgressReport) {
        lock(&self.reports).push(report);
        self.changes.note();
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Arc, thread};

    use super::*;

    #[test]
    fn waits_for_events_end_when_one_matches_and_give_up_otherwise() {
        let callbacks = Arc::new(RecordingSessionCallbacks::new());
        assert_eq!(
            callbacks.wait_for_event(|_| true, Duration::from_millis(1)),
            None
        );

        let session = {
            let callbacks = callbacks.clone();
            thread::spawn(move || {
                callbacks.on_event(AgentEvent::message("Hello"));
                callbacks.on_event(AgentEvent::message(", world"));
                callbacks.on_event(AgentEvent::warning("done"));
            })
        };
        assert_eq!(
            callbacks.wait_for_event(
                |event| matches!(event, AgentEvent::Warning { .. }),
                Duration::from_secs(30)
            ),
            Some(AgentEvent::warning("done"))
        );
        session.join().unwrap();
        assert!(callbacks.wait_until(
            || callbacks.message_text() == "Hello, world",
            Duration::ZERO
        ));
        assert!(!callbacks.wait_until(
            || callbacks.message_text() == "Bye",
            Duration::from_millis(1)
        ));
    }

    #[test]
    fn auth_events_and_progress_can_be_waited_for() {
        let events = Arc::new(RecordingAuthEvents::new());
        let progress = Arc::new(RecordingProgress::new());
        let signing_in = {
            let (events, progress) = (events.clone(), progress.clone());
            thread::spawn(move || {
                events.emit(AuthEvent::open_url("https://example.com/login"));
                progress.report(ProgressReport::indeterminate("Installing"));
            })
        };
        assert_eq!(
            events.wait_for_event(|_| true, Duration::from_secs(30)),
            Some(AuthEvent::open_url("https://example.com/login"))
        );
        assert!(
            progress
                .wait_for_report(|_| true, Duration::from_secs(30))
                .is_some()
        );
        signing_in.join().unwrap();
        assert_eq!(
            events.wait_for_event(
                |event| matches!(event, AuthEvent::DeviceCode { .. }),
                Duration::from_millis(1)
            ),
            None
        );
    }
}
