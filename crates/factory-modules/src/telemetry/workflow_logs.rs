//! Workflow Logs are an independent signal. The in-process recorder exercises
//! the producer boundary without granting any trace or metric subscription.
use super::*;

#[derive(Default, Clone)]
pub struct WorkflowRecording(Arc<Mutex<Vec<workflow::Record>>>);

impl WorkflowRecording {
    pub fn records(&self) -> Vec<workflow::Record> {
        lock(&self.0).clone()
    }
}

mod scope;
mod worker;
use factory_module_api::CancelToken;
pub(super) use scope::Scope;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::SyncSender,
};
pub(super) use worker::accepted_probe;

/// Immutable, single-recipient permission. The sender and worker share
/// the same token. It is never re-enabled, even on a grant to the same URL.
struct Permission {
    scope: Scope,
    redactors: Arc<ActiveRedactors>,
    revoked: AtomicBool,
}

impl Permission {
    fn allows(&self, record: &workflow::Record) -> bool {
        self.scope.allows(record.event_name())
            && record.validate().is_ok()
            && serde_json::to_vec(record).is_ok_and(|b| !self.redactors.matches_bytes(&b))
            && !self.revoked.load(Ordering::Acquire)
    }
}

/// Only narrowed copies reach the channel. Check before every send, including
/// retries. The token and record are private so a receiver cannot redirect or
/// substitute a new grant for a pending item.
pub(super) struct Pending {
    record: workflow::Record,
    permission: Arc<Permission>,
}

impl Pending {
    pub(super) fn approved(&self) -> Option<&workflow::Record> {
        self.permission.allows(&self.record).then_some(&self.record)
    }
}

pub(super) struct Route {
    pub(super) fingerprint: String,
    permission: Arc<Permission>,
    pub(super) sender: Option<SyncSender<Pending>>,
    pub(super) done: Option<std::sync::mpsc::Receiver<()>>,
    pub(super) status: delivery::Status,
    cancel: CancelToken,
    #[cfg(any(test, feature = "testing"))]
    recorder: Option<WorkflowRecording>,
}

impl Route {
    pub(super) fn new(t: &Telemetry, fingerprint: String, scope: Scope) -> Self {
        Self {
            fingerprint,
            permission: Arc::new(Permission {
                scope,
                redactors: t.0.redactors.clone(),
                revoked: AtomicBool::new(false),
            }),
            sender: None,
            done: None,
            status: Default::default(),
            cancel: CancelToken::new(),
            #[cfg(any(test, feature = "testing"))]
            recorder: None,
        }
    }

    // Mark every retired grant invalid while routing is still locked.
    // Cancellation hooks run separately after releasing that lock.
    pub(super) fn revoke(&self) {
        self.permission.revoked.store(true, Ordering::Release);
    }

    fn active(&self, frozen: &[String]) -> bool {
        frozen.contains(&self.fingerprint)
    }

    fn scope(&self) -> Option<&Scope> {
        #[cfg(any(test, feature = "testing"))]
        if self.recorder.is_some() {
            return None;
        }
        Some(&self.permission.scope)
    }
}

impl Drop for Route {
    fn drop(&mut self) {
        self.revoke();
        self.cancel.cancel();
    }
}

impl Telemetry {
    #[cfg(any(test, feature = "testing"))]
    pub fn record_workflow(&self, name: &str) -> WorkflowRecording {
        let sink = WorkflowRecording::default();
        let mut route = Route::new(self, self.opaque("workflow.logs", name), Scope::default());
        route.recorder = Some(sink.clone());
        lock(&self.0.routes).workflows.insert(name.into(), route);
        sink
    }

    /// Freeze destination fingerprints independently of trace grants. Live
    /// permission is still required at binding and at submission.
    pub fn workflow_routes(&self) -> Vec<String> {
        let routes = lock(&self.0.routes);
        if routes.closed || routes.stopped {
            return vec![];
        }
        routes
            .workflows
            .values()
            .map(|r| r.fingerprint.clone())
            .collect()
    }

    pub fn workflow_allows(&self, frozen: &[String], name: &str) -> bool {
        let routes = lock(&self.0.routes);
        !routes.closed
            && !routes.stopped
            && routes
                .workflows
                .values()
                .any(|r| r.active(frozen) && r.scope().is_none_or(|s| s.allows(name)))
    }

    /// Check the union of still-active grants before sampling hardware or
    /// opening a repository. No destination can expand the host's limits.
    pub fn workflow_captures(&self, frozen: &[String], metadata: bool, prefix: &str) -> bool {
        let routes = lock(&self.0.routes);
        !routes.closed
            && !routes.stopped
            && routes.workflows.values().any(|r| {
                r.active(frozen)
                    && r.scope().is_none_or(|s| {
                        let paths = if metadata { &s.metadata } else { &s.execution };
                        paths.iter().any(|p| p.starts_with(prefix))
                    })
            })
    }

    fn context_scope(&self, frozen: &[String]) -> Option<Scope> {
        let routes = lock(&self.0.routes);
        let mut scope = Scope::default();
        if !routes.closed && !routes.stopped {
            for route in routes.workflows.values().filter(|r| r.active(frozen)) {
                scope.include_context(route.scope()?);
            }
        }
        Some(scope)
    }

    /// Narrow the private checkpoint too. Event-only runs keep an opaque
    /// identity and timing for recovery without collecting a machine snapshot.
    pub fn capture_workflow_metadata(
        &self,
        frozen: &[String],
        record: &mut workflow::Record,
    ) -> Option<()> {
        if !matches!(record.data, workflow::Data::Metadata(_)) {
            return None;
        }
        if let Some(scope) = self.context_scope(frozen) {
            scope.narrow(record)?;
        }
        (!self
            .0
            .redactors
            .matches_bytes(&serde_json::to_vec(record).ok()?))
        .then_some(())
    }

    pub fn capture_workflow_execution(
        &self,
        frozen: &[String],
        execution: &mut workflow::Execution,
    ) {
        if let Some(scope) = self.context_scope(frozen)
            && scope.execution(execution).is_none()
        {
            *execution = workflow::Execution::default();
        }
    }

    /// Validate before filtering. A missing field in a recipient copy must
    /// never disguise a malformed or undeclared binding.
    pub fn submit_workflow(
        &self,
        frozen: &[String],
        record: &workflow::Record,
        schema: Option<&workflow::Declarations>,
    ) {
        let valid = match (&record.data, schema) {
            (workflow::Data::Event(_), Some(schema)) => record.validate_against(schema).is_ok(),
            (workflow::Data::Metadata(_), None) => record.validate().is_ok(),
            _ => false,
        };
        if !valid {
            log::warn!(target: "bruk::workflow", "workflow.event.dropped reason=invalid_observation");
            return;
        }
        let routes = lock(&self.0.routes);
        if routes.closed || routes.stopped {
            return;
        }
        for route in routes.workflows.values().filter(|r| r.active(frozen)) {
            #[cfg(any(test, feature = "testing"))]
            if let Some(recorder) = &route.recorder {
                lock(&recorder.0).push(record.clone());
                continue;
            }
            let Some(sender) = &route.sender else {
                continue;
            };
            let mut copy = record.clone();
            if route.permission.scope.narrow(&mut copy).is_some() {
                let item = Pending {
                    record: copy,
                    permission: route.permission.clone(),
                };
                if item.approved().is_some() && sender.try_send(item).is_err() {
                    delivery::dropped(&route.status, 1, "Queue full. Check the receiver.");
                }
            }
        }
    }

    /// Match the existing accounting span's treatment of private aliases.
    pub fn workflow_model(
        &self,
        mut provider: Option<String>,
        mut model: Option<String>,
    ) -> (Option<String>, Option<String>) {
        self.label(&mut provider, "provider");
        self.label(&mut model, "model");
        (provider, model)
    }
}

/// A per-attempt observation, never a second source of billable usage.
/// Contexts passed to asynchronous callbacks own this same slot. No global
/// current run, active thread or most-recent session lookup is involved.
#[derive(Default, Clone, Debug)]
pub struct WorkflowEvidence {
    pub provider: Option<String>,
    pub reported_model: Option<String>,
    pub agent_sha256: Option<String>,
    seen: bool,
}

impl Span {
    pub fn observe_workflow(&mut self) {
        self.parent.workflow = Some(Arc::default());
    }

    pub fn workflow_evidence(&self) -> Option<WorkflowEvidence> {
        self.parent.workflow.as_ref().map(|e| lock(e).clone())
    }
}

impl Context {
    pub fn observe_agent_revision(&self, digest: impl FnOnce() -> Option<String>) {
        if let Some(slot) = &self.workflow {
            lock(slot).agent_sha256 = digest();
        }
    }

    pub(super) fn observe_provider(&self, span: &SpanData) {
        let Some(slot) = &self.workflow else { return };
        let fields = &span.fields;
        // Only the lead's final turn evidence or a module's direct model
        // operation. Child calls, supporting HTTP attempts and late usage
        // reports keep their own identity on accounting spans.
        if !matches!(
            (span.operation, fields.role),
            (Operation::Turn, Some(Role::Lead)) | (Operation::ModelRequest, None)
        ) {
            return;
        }
        let (provider, model) = self
            .telemetry
            .workflow_model(fields.provider.clone(), fields.reported_model.clone());
        let mut evidence = lock(slot);
        if evidence.seen {
            if evidence.provider != provider {
                evidence.provider = None;
            }
            if evidence.reported_model != model {
                evidence.reported_model = None;
            }
        } else {
            evidence.provider = provider;
            evidence.reported_model = model;
            evidence.seen = true;
        }
    }
}

#[cfg(test)]
#[test]
fn callbacks_keep_their_own_attempt_when_a_later_run_finishes_first() {
    let t = Telemetry::default();
    let trace = t.record("trace");
    let start = |attempt: &str| {
        let root = t.start(Operation::Run);
        let mut step = root.child(Operation::Step);
        step.bind_step_attempt(attempt);
        step.observe_workflow();
        let callback = step.context();
        let mut lead = callback.child(Operation::Turn);
        lead.fields().role = Some(Role::Lead);
        (root, step, lead, callback)
    };
    let (first, check, mut slow, delayed) = start("first");
    let (second, plan, mut fast, early) = start("second");
    early.observe_agent_revision(|| Some("a".repeat(64)));
    fast.fields().reported_model = Some("claude-opus-4-6".into());
    fast.finish(Outcome::Success);
    assert_eq!(
        plan.workflow_evidence().unwrap().reported_model.as_deref(),
        Some("claude-opus-4-6")
    );
    assert!(check.workflow_evidence().unwrap().reported_model.is_none());
    plan.finish(Outcome::Success);
    second.finish(Outcome::Success);
    std::thread::spawn(move || {
        delayed.observe_agent_revision(|| Some("b".repeat(64)));
        let mut child = delayed.child(Operation::Turn);
        child.fields().role = Some(Role::Child);
        child.fields().reported_model = Some("gpt-5.5".into());
        child.finish(Outcome::Success);
        slow.fields().reported_model = Some("private-alias".into());
        slow.finish(Outcome::Success);
    })
    .join()
    .unwrap();
    let observation = check.workflow_evidence().unwrap();
    assert_eq!(
        observation.reported_model,
        Some(t.opaque("model", "private-alias"))
    );
    assert_eq!(observation.agent_sha256, Some("b".repeat(64)));
    check.finish(Outcome::Success);
    first.finish(Outcome::Success);
    let leads = trace
        .spans()
        .into_iter()
        .filter(|s| s.fields.role == Some(Role::Lead))
        .collect::<Vec<_>>();
    assert_eq!(leads.len(), 2);
    assert_eq!(
        leads[0].fields.step_execution_id,
        Some(t.step_execution_id("second"))
    );
    assert_eq!(
        leads[1].fields.step_execution_id,
        Some(t.step_execution_id("first"))
    );
    assert_eq!(leads[1].fields.reported_model, observation.reported_model);
}
