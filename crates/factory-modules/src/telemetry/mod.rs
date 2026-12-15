//! Explicit operation context. No process-wide subscriber, ambient parent,
//! provider dependencies or exporter calls on the producing thread.
mod delivery;
mod links;
pub use delivery::{DIRECT_LOGS, DIRECT_METRICS, DIRECT_TRACES, Health, valid_endpoint};
pub use links::Viewer;
mod exporters;
mod metrics;
mod workflow_logs;
pub use workflow_logs::{WorkflowEvidence, WorkflowRecording};
pub(crate) mod native;
mod otlp;
pub use exporters::{Offer, endpoint_host};
mod settings;
pub use settings::SettingsPage;
mod privacy;
use crate::{artifacts::ArtifactStep, clock::SharedClock, lock, log::ActiveRedactors};
pub use factory_module_api::telemetry::*;
pub use privacy::{Capture, Grant};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex},
    time::{Instant, UNIX_EPOCH},
};
use uuid::Uuid;

#[derive(Clone)]
pub struct Telemetry(Arc<Runtime>);
struct Runtime {
    clock: SharedClock,
    origin: Instant,
    epoch: u64,
    profile: [u8; 32],
    resource: Resource,
    routes: Mutex<Routes>,
    settings: Mutex<()>,
    receiver: native::Receiver,
    redactors: Arc<ActiveRedactors>,
}
#[derive(Default)]
struct Routes {
    workflows: BTreeMap<String, workflow_logs::Route>,
    closed: bool,
    // Stop is immediate, even while a settings worker is blocked on
    // Keychain or an exporter. Only a newly opened page may resume.
    stopped: bool,
    stop_epoch: u64,
    // An async exporter lookup must not restore a grant narrowed by Apply.
    approval_epoch: u64,
    generation: u64,
    capture: Capture,
    sinks: BTreeMap<String, Subscription>,
}
struct Subscription {
    generation: u64,
    grant: Grant,
    labels: metrics::Labels,
    fingerprint: String,
    sink: Sink,
}
enum Sink {
    Recording(Recording),
    Queue(delivery::Queue),
}
#[derive(Default, Clone)]
pub struct Recording(Arc<Mutex<Vec<Record>>>);
impl Recording {
    pub fn records(&self) -> Vec<Record> {
        lock(&self.0).clone()
    }
    pub fn spans(&self) -> Vec<SpanData> {
        self.records()
            .into_iter()
            .filter_map(|r| match r {
                Record::Trace(s) => Some(*s),
                _ => None,
            })
            .collect()
    }
}
impl Default for Telemetry {
    fn default() -> Self {
        Self::new(
            env!("CARGO_PKG_VERSION"),
            Path::new(&Uuid::new_v4().to_string()),
            SharedClock::default(),
        )
    }
}
impl Telemetry {
    pub(crate) fn new(version: &str, folder: &Path, clock: SharedClock) -> Self {
        Self::with_redactors(version, folder, clock, ActiveRedactors::new())
    }
    pub(crate) fn with_redactors(
        version: &str,
        folder: &Path,
        clock: SharedClock,
        redactors: Arc<ActiveRedactors>,
    ) -> Self {
        let epoch = factory_types::system_time_now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        let profile = Sha256::digest(folder.as_os_str().as_encoded_bytes()).into();
        Self(Arc::new(Runtime {
            redactors,
            origin: clock.now(),
            clock,
            epoch,
            profile,
            resource: Resource {
                service_name: "Bruk".into(),
                service_version: version
                    .chars()
                    .take_while(|c| c.is_ascii_digit() || *c == '.')
                    .take(32)
                    .collect(),
                environment: None,
            },
            routes: Mutex::default(),
            settings: Mutex::default(),
            receiver: native::Receiver::default(),
        }))
    }
    pub fn resource(&self) -> &Resource {
        &self.0.resource
    }
    pub fn now_ns(&self) -> u64 {
        self.0.epoch.saturating_add(
            self.0
                .clock
                .now()
                .saturating_duration_since(self.0.origin)
                .as_nanos() as u64,
        )
    }
    pub fn opaque(&self, kind: &str, id: &str) -> String {
        let bytes = Sha256::new()
            .chain_update(self.0.profile)
            .chain_update(kind)
            .chain_update([0])
            .chain_update(id)
            .finalize();
        format!("{bytes:x}")[..32].to_owned()
    }
    /// Attempt tokens are fresh on retries and rewinds. Use the same opaque
    /// span ID when resolving a confirmed artifact after a restart.
    pub fn step_execution_id(&self, attempt: &str) -> String {
        self.opaque("workflow.attempt", attempt)[..16].to_owned()
    }

    pub(crate) fn workflow_trace_route(
        &self,
        module: &str,
    ) -> Option<(u64, factory_module_api::CancelToken)> {
        self.workflow_trace(module, |sub, queue| (sub.generation, queue.cancel.clone()))
    }

    pub(crate) fn artifact_link_target(
        &self,
        module: &str,
    ) -> Option<factory_module_api::exporter::Destination> {
        self.workflow_trace(module, |_, queue| queue.link_destination.clone())
            .flatten()
    }

    pub(crate) fn workflow_trace_binding(&self, module: &str) -> Option<String> {
        self.workflow_trace(module, |sub, _| sub.fingerprint.clone())
    }

    fn workflow_trace<T>(
        &self,
        module: &str,
        select: impl FnOnce(&Subscription, &delivery::Queue) -> T,
    ) -> Option<T> {
        let routes = lock(&self.0.routes);
        let sub = routes.sinks.get(module)?;
        let Sink::Queue(queue) = &sub.sink else {
            return None;
        };
        (sub.grant.traces && sub.grant.capture.intersect(routes.capture).workflows)
            .then(|| select(sub, queue))
    }

    pub fn record(&self, name: &str) -> Recording {
        self.record_with(
            name,
            Grant {
                traces: true,
                metrics: true,
                ..Grant::default()
            },
        )
    }
    pub fn record_with(&self, name: &str, grant: Grant) -> Recording {
        let sink = Recording::default();
        let mut routes = lock(&self.0.routes);
        if !routes.closed {
            routes.generation += 1;
            let generation = routes.generation;
            let retired = routes.sinks.insert(
                name.into(),
                Subscription {
                    generation,
                    grant,
                    labels: Default::default(),
                    fingerprint: self.opaque("sink", name),
                    sink: Sink::Recording(sink.clone()),
                },
            );
            drop(routes);
            drop(retired);
        }
        sink
    }
    pub fn remove(&self, name: &str) {
        self.retire_exporter(name);
    }
    /// Restore workflows and artifact links only after checking the new
    /// offer. Even chat-only subscriptions may support artifact links.
    pub(crate) fn retire_exporter(&self, name: &str) -> bool {
        let (workflow, retired) = {
            let mut routes = lock(&self.0.routes);
            let workflow = routes.workflows.remove(name);
            if let Some(route) = &workflow {
                route.revoke();
            }
            (workflow, routes.sinks.remove(name))
        };
        workflow.is_some()
            || matches!(retired, Some(Subscription { sink: Sink::Queue(queue), .. }) if queue.link_destination.is_some())
    }
    pub fn enabled(&self) -> bool {
        !lock(&self.0.routes).sinks.is_empty()
    }
    pub fn start(&self, op: Operation) -> Span {
        let context = SpanContext {
            trace_id: Uuid::new_v4().simple().to_string(),
            span_id: span_id(),
        };
        self.resume(context, op, self.now_ns())
    }
    /// Restore the logical root only. Never replay saved children or their usage.
    pub fn resume(&self, context: SpanContext, op: Operation, start_ns: u64) -> Span {
        if !context.valid() {
            return self.start(op);
        }
        let area = match op {
            Operation::Chat => Area::Chat,
            Operation::Run | Operation::Resume => Area::Workflow,
            _ => Area::Agent,
        };
        let generation = lock(&self.0.routes).generation;
        Context {
            workflow: None,
            context,
            telemetry: self.clone(),
            area,
            active_children: Arc::default(),
            inherited: None,
            restricted: None,
            private_artifacts: false,
            generation,
        }
        .open(op, None, start_ns)
    }
}
fn span_id() -> String {
    Uuid::new_v4().simple().to_string()[..16].to_owned()
}

#[derive(Clone)]
pub struct Context {
    workflow: Option<Arc<Mutex<WorkflowEvidence>>>,
    pub context: SpanContext,
    telemetry: Telemetry,
    area: Area,
    active_children: Arc<std::sync::atomic::AtomicU64>,
    inherited: Option<Arc<Fields>>,
    restricted: Option<Arc<Vec<String>>>,
    private_artifacts: bool,
    generation: u64,
}
impl std::fmt::Debug for Context {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.context.fmt(f)
    }
}
impl Context {
    pub fn telemetry(&self) -> &Telemetry {
        &self.telemetry
    }
    pub fn belongs_to(&self, host: &Telemetry) -> bool {
        Arc::ptr_eq(&self.telemetry.0, &host.0)
    }
    pub fn child(&self, op: Operation) -> Span {
        let mut child = self.clone();
        child.context.span_id = span_id();
        child.open(
            op,
            Some(self.context.span_id.clone()),
            self.telemetry.now_ns(),
        )
    }
    fn open(self, operation: Operation, parent_id: Option<String>, start_ns: u64) -> Span {
        let data = SpanData {
            context: self.context.clone(),
            area: self.area,
            parent_id,
            operation,
            start_ns,
            end_ns: start_ns,
            outcome: Outcome::Interrupted,
            fields: self.inherited.as_deref().cloned().unwrap_or_default(),
            events: vec![],
        };
        let concurrency = (operation == Operation::Turn && data.fields.role == Some(Role::Child))
            .then(|| {
                self.active_children
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                    + 1
            });
        Span {
            step: None,
            launch: None,
            concurrency,
            parent: self,
            data: Some(Box::new(data)),
        }
    }
    fn permits(&self, s: &Subscription) -> bool {
        s.generation <= self.generation
            && self
                .restricted
                .as_ref()
                .is_none_or(|ids| ids.contains(&s.fingerprint))
    }
    fn emit(&self, record: Record, concurrency: Option<u64>, step: Option<&ArtifactStep>) {
        let routes = lock(&self.telemetry.0.routes);
        for subscription in routes.sinks.values() {
            if !self.permits(subscription) {
                continue;
            }
            let mut grant = subscription.grant;
            grant.capture = self.limit(grant.capture.intersect(routes.capture));
            if !grant.traces && !grant.metrics {
                continue;
            }
            let traces = grant.traces;
            // A metric-only grant inspects approved metadata inside the
            // host. No trace or content reaches its queue.
            if !traces {
                grant.capture.prompts = false;
                grant.capture.replies = false;
                grant.capture.tool_inputs = false;
                grant.capture.tool_outputs = false;
                grant.traces = true;
            }
            if let Some(approved) = self.telemetry.approved(self.area, &record, grant) {
                if grant.metrics
                    && let Record::Trace(data) = &approved
                {
                    subscription.measure(data, concurrency);
                }
                if traces {
                    subscription.send(approved, step)
                }
            }
        }
    }
}
impl Subscription {
    fn send(&self, record: Record, step: Option<&ArtifactStep>) {
        match &self.sink {
            Sink::Recording(r) => lock(&r.0).push(record),
            Sink::Queue(queue) => queue.send(record, step, &self.fingerprint),
        }
    }
}

/// A single owner closes the operation. Callbacks get cloned contexts, never
/// another guard. An unexpected drop reports interruption, including unwind.
#[derive(Debug)]
pub struct Span {
    step: Option<ArtifactStep>,
    launch: Option<native::Launch>,
    concurrency: Option<u64>,
    parent: Context,
    data: Option<Box<SpanData>>,
}
impl Span {
    pub(crate) fn protect_artifacts(&mut self) {
        self.parent.private_artifacts = true;
    }

    /// Bind before opening children, so they inherit this exact execution.
    pub fn bind_step_attempt(&mut self, attempt: &str) {
        let id = self.parent.telemetry.step_execution_id(attempt);
        self.parent.context.span_id = id.clone();
        let data = self.data.as_mut().unwrap();
        data.context.span_id = id.clone();
        data.fields.step_execution_id = Some(id);
    }

    /// Private host lookup only. Never inherit this on a child operation.
    pub fn bind_artifact_step(&mut self, project: u64, run: &str, attempt: &str) {
        let data = self.data.as_ref().unwrap();
        let t = &self.parent.telemetry;
        if data.operation == Operation::Step
            && data.area == Area::Workflow
            && data.context.trace_id == t.opaque("run", run)
            && data.context.span_id == t.step_execution_id(attempt)
            && data.fields.run_id.as_ref() == Some(&data.context.trace_id)
            && data.fields.step_execution_id.as_ref() == Some(&data.context.span_id)
        {
            self.step = Some(ArtifactStep {
                project,
                run: run.into(),
                attempt: attempt.into(),
            });
        }
    }

    pub fn restrict_routes(&mut self, ids: Vec<String>) {
        self.parent.restricted = Some(Arc::new(ids));
    }
    pub fn context(&self) -> Context {
        let mut context = self.parent.clone();
        let f = &self.data.as_ref().unwrap().fields;
        context.inherited = Some(Arc::new(Fields {
            run_id: f.run_id.clone(),
            workflow_id: f.workflow_id.clone(),
            workflow_version: f.workflow_version.clone(),
            step_execution_id: f.step_execution_id.clone(),
            step_attempt: f.step_attempt,
            step_id: f.step_id.clone(),
            session_id: f.session_id.clone(),
            turn_id: f.turn_id.clone(),
            child_id: f.child_id.clone(),
            agent_id: f.agent_id.clone(),
            role: f.role,
            provider: f.provider.clone(),
            requested_model: f.requested_model.clone(),
            configured_model: f.configured_model.clone(),
            ..Fields::default()
        }));
        context
    }
    pub fn child(&self, op: Operation) -> Span {
        self.context().child(op)
    }
    pub fn fields(&mut self) -> &mut Fields {
        &mut self.data.as_mut().unwrap().fields
    }
    pub fn start_ns(&self) -> u64 {
        self.data.as_ref().unwrap().start_ns
    }
    pub fn event(&mut self, event: Event) {
        let events = &mut self.data.as_mut().unwrap().events;
        if events.len() < 64 {
            events.push(event)
        }
    }
    pub fn finish(mut self, outcome: Outcome) {
        self.close(outcome)
    }
    pub fn suspend(mut self) {
        self.data.take();
    }
    pub fn finish_at(mut self, outcome: Outcome, end_ns: u64) {
        self.close_at(outcome, end_ns)
    }
    fn close(&mut self, outcome: Outcome) {
        self.close_at(outcome, self.parent.telemetry.now_ns())
    }
    fn close_at(&mut self, outcome: Outcome, end_ns: u64) {
        if let Some(mut data) = self.data.take() {
            data.outcome = outcome;
            self.parent.observe_provider(&data);
            data.end_ns = end_ns
                .min(self.parent.telemetry.now_ns())
                .max(data.start_ns);
            // A suspended gate can resume under this same attempt. Only the
            // completed visit should acquire a file association.
            let step = self.step.as_ref().filter(|_| {
                !matches!(
                    outcome,
                    Outcome::Held | Outcome::Skipped | Outcome::Interrupted
                )
            });
            self.parent
                .emit(Record::Trace(data), self.concurrency, step);
        }
    }
}
impl Drop for Span {
    fn drop(&mut self) {
        if let Some(launch) = &self.launch {
            launch.drain();
        }
        if self.concurrency.is_some() {
            self.parent
                .active_children
                .fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
        }
        self.close(Outcome::Interrupted)
    }
}
#[cfg(test)]
mod tests;
