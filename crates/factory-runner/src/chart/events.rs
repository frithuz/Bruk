//! Translate only observations from the turn just committed. No history
//! scan can create an event, including on resume or a manual retry.
use super::*;
use factory_modules::telemetry::{Failure, SpanContext, Telemetry};
use factory_workflow_runtime::{
    checkpoint::{OperationObservation, WorkflowLogs},
    execution::{Execution, VisitResult},
    journal::RecoveryEvents,
};
use factory_workflows::{
    events::{
        self as log, Attribute, BindingPolicy, Data, Declarations, Observation, Occurrence, Record,
    },
    frozen::Frozen,
    registry::Registry,
};

mod machine;
mod metadata;

struct Policy {
    telemetry: Telemetry,
    routes: Vec<String>,
    run: String,
}

impl std::fmt::Debug for Policy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WorkflowBindings")
    }
}

impl BindingPolicy for Policy {
    fn allows(&self, name: &str) -> bool {
        self.telemetry.workflow_allows(&self.routes, name)
    }
    fn opaque(&self, namespace: &str, key: &str) -> String {
        self.telemetry.opaque(namespace, key)
    }
    fn artifact_version(&self, run: &str, _: &str) -> bool {
        // The current result is still pending here. Check the producing
        // visit after commitment, before the record leaves the runner.
        run == self.run
    }
}

pub(super) struct Logs {
    policy: Arc<Policy>,
    workflow: Option<Declarations>,
    composites: BTreeMap<String, Declarations>,
    root: Option<SpanContext>,
    run_id: String,
    workflow_id: String,
    version: String,
    finished: BTreeMap<String, OperationObservation>,
}

impl Logs {
    pub(super) fn prepare(
        frozen: &Frozen,
        run: &str,
        registry: &mut Registry,
        previous: Option<&Journal>,
        trace: &trace::Trace,
    ) -> Option<Self> {
        let root = trace.root_context()?;
        let context = root.captures(|c| c.workflows).then(|| root.context.clone());
        let logs = Self::new(frozen, run, previous, root.telemetry(), context)?;
        *registry = registry.clone().with_event_bindings(logs.policy.clone());
        Some(logs)
    }

    fn new(
        frozen: &Frozen,
        run: &str,
        previous: Option<&Journal>,
        t: &Telemetry,
        root: Option<SpanContext>,
    ) -> Option<Self> {
        let run_id = t.opaque("run", run);
        let routes = match previous {
            Some(journal) => {
                let saved = journal.checkpoint().host().workflow_logs.as_ref()?;
                if saved.metadata.run_id != run_id {
                    return None;
                }
                saved.routes.clone()
            }
            None => t.workflow_routes(),
        };
        if routes.is_empty() {
            return None;
        }
        // A workflow and a composite can have the same canonical ID.
        let workflow = frozen
            .workflow
            .document()
            .ok()?
            .metadata()
            .telemetry
            .clone();
        let mut composites = BTreeMap::new();
        for definition in frozen.composites.values() {
            if let Some(schema) = &definition.document().ok()?.metadata().telemetry {
                composites.insert(definition.canonical_id.clone(), schema.clone());
            }
        }
        if workflow.is_none() && composites.is_empty() {
            return None;
        }
        let policy = Arc::new(Policy {
            telemetry: t.clone(),
            routes,
            run: run.into(),
        });
        if !policy.allows(log::METADATA_EVENT)
            && !workflow
                .iter()
                .chain(composites.values())
                .any(|schema| schema.events.keys().any(|name| policy.allows(name)))
        {
            return None;
        }
        let workflow_id = workflow
            .as_ref()
            .and_then(|s| s.workflow_id.clone())
            .unwrap_or_else(|| t.opaque("workflow", &frozen.workflow.canonical_id));
        let version = t.opaque("workflow.version", &frozen.workflow.source);
        Some(Self {
            policy,
            workflow,
            composites,
            run_id,
            workflow_id,
            version,
            root,
            finished: BTreeMap::new(),
        })
    }

    fn submit(&self, record: &Record, schema: Option<&Declarations>) {
        self.policy
            .telemetry
            .submit_workflow(&self.policy.routes, record, schema);
    }

    fn schema(&self, composite: Option<&str>) -> Option<&Declarations> {
        match composite {
            Some(id) => self.composites.get(id),
            None => self.workflow.as_ref(),
        }
    }

    // The launch catalog describes each definition once, including when
    // several call sites invoke it. Keep caller paths in composite_path.
    fn step_id(&self, composite: Option<&str>, local: &str) -> String {
        if let Some(id) = self.schema(composite).and_then(|s| s.steps.get(local)) {
            return id.clone();
        }
        let t = &self.policy.telemetry;
        match composite {
            Some(id) => t.opaque("composite.step", &format!("{id}\0{local}")),
            None => t.opaque("step", local),
        }
    }

    pub(super) fn launched(&mut self, host: &HostState, session: &mut Session, revision: u64) {
        if let Some(saved) = &host.workflow_logs {
            self.submit(&saved.metadata, None);
        }
        // An always transition or a child can settle at startup, even if
        // the run is interrupted before checkout or the first dispatch.
        self.committed(session, revision);
    }

    /// A blocked sibling may finish before a gate or an agent hold
    /// resolves. Preserve the original measurement until the result commits.
    pub(super) fn buffer(&mut self, host: &mut HostState, id: &WorkId) {
        if let Some(fact) = self.finished.remove(&id.attempt)
            && let Some(saved) = host.workflow_logs.as_mut()
        {
            saved.buffered.insert(id.attempt.clone(), fact);
        }
    }

    pub(super) fn restore_buffer(&mut self, host: &mut HostState) {
        if let Some(saved) = host.workflow_logs.as_mut() {
            self.finished.append(&mut saved.buffered);
        }
    }

    pub(super) fn completed(&mut self, id: &WorkId, attempt: &trace::Attempt) {
        let t = &self.policy.telemetry;
        let occurred_ns = t.now_ns();
        let Some((start, evidence)) = attempt.observation() else {
            return;
        };
        let captures = |prefix: &str| t.workflow_captures(&self.policy.routes, false, prefix);
        let mut execution = log::Execution {
            duration_ns: Some(occurred_ns.saturating_sub(start)),
            provider: evidence.provider,
            reported_model: evidence.reported_model,
            agent_sha256: evidence.agent_sha256,
            conditions: captures("conditions.")
                .then(|| machine::conditions(occurred_ns, &captures)),
            ..Default::default()
        };
        t.capture_workflow_execution(&self.policy.routes, &mut execution);
        self.finished.insert(
            id.attempt.clone(),
            OperationObservation {
                occurred_ns,
                execution,
            },
        );
    }

    fn publish(
        &self,
        runtime: &Execution,
        revision: u64,
        index: usize,
        observed: Observation,
    ) -> Option<()> {
        let fields = observed.fields.ok()?;
        for value in fields.values() {
            if let Attribute::ArtifactVersion(id) = value
                && !runtime.produced_version(id)
            {
                return None;
            }
        }
        let t = &self.policy.telemetry;
        let frozen = runtime.frozen();
        let mut composite = None;
        let mut path = Vec::new();
        let mut prefix = observed.parent.clone();
        while !prefix.is_empty() {
            if let Some(visit) = runtime
                .history()
                .iter()
                .rev()
                .find(|v| v.work.id.path == prefix)
                && let Some(Operation::Composite(id)) = frozen.bindings.get(&visit.work.src)
            {
                if path.is_empty() {
                    composite = Some(id.as_str());
                }
                path.push(t.opaque("step", &prefix.to_string()));
            }
            prefix.pop();
        }
        path.reverse();
        path.truncate(32);
        let schema = self.schema(composite)?;
        let fact = observed
            .work
            .as_ref()
            .and_then(|id| self.finished.get(&id.attempt));
        let observed_ns = t.now_ns();
        let mut execution = fact.map(|f| f.execution.clone()).unwrap_or_default();
        execution.workflow_id = Some(self.workflow_id.clone());
        execution.workflow_version = Some(self.version.clone());
        execution.composite_path = path;
        execution.lane_id = observed.lane_id;
        let mut trace = self.root.clone();
        if let Some(id) = &observed.work {
            let visits = runtime.history();
            let n = visits.iter().rposition(|v| &v.work.id == id)?;
            let visit = &visits[n];
            let operation = frozen.bindings.get(&visit.work.src)?;
            let local = observed.state.child(&visit.work.invoke_id).to_string();
            execution.step_id = Some(self.step_id(composite, &local));
            let attempt = t.step_execution_id(&id.attempt);
            execution.step_execution_id = Some(attempt.clone());
            execution.step_attempt = Some(trace::attempt_number(&visits[..=n], id));
            execution.gate_id = visit.work.gate_id().map(|gate| t.opaque("gate", &gate));
            let outcome = match &visit.result {
                VisitResult::Completed(data) => trace::outcome(data, operation),
                VisitResult::Failed(_) => End::Failure,
                VisitResult::Canceled => End::Timeout,
                VisitResult::Pending => return None,
            };
            execution.outcome = Some(outcome);
            execution.failure = match (outcome, &visit.result) {
                (End::Timeout, _) => Some(Failure::Timeout),
                (End::Failure, VisitResult::Failed(error)) => Some(match error["code"].as_str() {
                    Some("workspace" | "artifact_input") => Failure::Workspace,
                    Some("destination") => Failure::Unavailable,
                    _ => Failure::Other,
                }),
                (End::Failure, _) if operation == &Operation::Shell => Some(Failure::Process),
                (End::Failure, _) => Some(Failure::Other),
                _ => None,
            };
            // A shell process or workspace service runs here. Provider and
            // module operations can execute elsewhere, including by proxy.
            if matches!(
                operation,
                Operation::Shell
                    | Operation::Merge
                    | Operation::VerifyResolution
                    | Operation::AwaitStops
            ) {
                execution.environment = Some(log::Environment::Local);
            }
            if let Some(context) = &mut trace
                && (fact.is_some() || matches!(operation, Operation::Composite(_)))
            {
                context.span_id = attempt;
            }
        }
        let record = Record {
            schema_version: log::SCHEMA_VERSION,
            run_id: self.run_id.clone(),
            event_id: t.opaque(
                "workflow.event.v1",
                &format!("{}:{revision}:{index}", self.run_id),
            ),
            occurred_ns: fact.map_or(observed_ns, |f| f.occurred_ns),
            observed_ns,
            trace,
            data: Data::Event(Box::new(Occurrence {
                name: observed.name,
                kind: observed.kind,
                provenance: observed.provenance,
                execution,
                fields,
            })),
        };
        self.submit(&record, Some(schema));
        Some(())
    }
}

pub(crate) fn recovery(t: &Telemetry, journal: &Journal) -> Option<Box<dyn RecoveryEvents>> {
    let checkpoint = journal.checkpoint();
    let host = checkpoint.host();
    let saved = host.workflow_logs.as_ref()?;
    let root = host.trace.as_ref().and_then(|trace| {
        let root = factory_runner_api::telemetry::root(
            t,
            journal.run_id(),
            trace,
            &checkpoint.frozen().workflow.source,
        );
        let context = root.context();
        root.suspend();
        context.captures(|c| c.workflows).then_some(context.context)
    });
    let mut logs = Logs::new(
        checkpoint.frozen(),
        journal.run_id(),
        Some(journal),
        t,
        root,
    )?;
    logs.finished.clone_from(&saved.buffered);
    Some(Box::new(logs))
}

impl RecoveryEvents for Logs {
    fn bindings(&self) -> Arc<dyn BindingPolicy> {
        self.policy.clone()
    }

    fn committed(&mut self, session: &mut Session, revision: u64) {
        let runtime = &mut session.execution;
        for (index, observation) in runtime.take_observations().into_iter().enumerate() {
            if self
                .publish(runtime, revision, index, observation)
                .is_none()
            {
                ::log::warn!(target: "bruk::workflow", "workflow.event.dropped reason=invalid_observation");
            }
        }
        self.finished.clear();
    }
}

impl Driver<'_> {
    pub(super) fn committed(&mut self) {
        for event in self.after_commit.drain(..) {
            let _ = self.live.send(event);
        }
        if let Some(logs) = &mut self.logs {
            logs.committed(&mut self.session, self.journal.revision());
        }
    }
}
