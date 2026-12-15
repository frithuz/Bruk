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

impl Telemetry {
    #[cfg(any(test, feature = "testing"))]
    pub fn record_workflow(&self, name: &str) -> WorkflowRecording {
        let sink = WorkflowRecording::default();
        lock(&self.0.routes)
            .workflows
            .insert(self.opaque("workflow.logs", name), sink.clone());
        sink
    }

    /// Freeze destination fingerprints independently of trace grants. Live
    /// permission is still required at binding and at submission.
    pub fn workflow_routes(&self) -> Vec<String> {
        let routes = lock(&self.0.routes);
        if routes.closed || routes.stopped {
            return vec![];
        }
        routes.workflows.keys().cloned().collect()
    }

    pub fn workflow_allows(&self, frozen: &[String], _name: &str) -> bool {
        let routes = lock(&self.0.routes);
        !routes.closed
            && !routes.stopped
            && frozen.iter().any(|id| routes.workflows.contains_key(id))
    }

    /// Called only for a committed occurrence. A workflow never selects a
    /// route and a legacy signal subscriber cannot receive this record.
    pub fn submit_workflow(&self, frozen: &[String], record: &workflow::Record) {
        if record.validate().is_err() {
            return;
        }
        let routes = lock(&self.0.routes);
        if routes.closed || routes.stopped {
            return;
        }
        for (id, sink) in &routes.workflows {
            if frozen.contains(id) {
                lock(&sink.0).push(record.clone());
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
