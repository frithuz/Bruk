//! Each destination has one worker, a finite in-memory backlog and a distinct
//! cancellation token. A user change drops queued work. A normal quit allows a
//! short drain shared by all routes, even when a module stops answering.
use super::*;
use crate::{
    HostError, ModuleHost,
    artifacts::{self, LinkPlan},
    host::HostContext,
    http::HttpTransport,
};
use factory_module_api::{
    CancelToken, ModuleError,
    exporter::{Ack, Batch, Destination, Exporter, MAX_BYTES},
    secret::SecretString,
    services::HttpMethod,
};
use std::{
    io::Read,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::mpsc::{self, Receiver, SyncSender},
    thread,
    time::Duration,
};

pub(super) const CAPACITY: usize = 256;
pub(super) const AGE: Duration = Duration::from_millis(100);
pub(super) const TIMEOUT: Duration = Duration::from_secs(4);
const FLUSH: Duration = Duration::from_millis(300);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Health {
    pub last_success_ns: Option<u64>,
    pub dropped: u64,
    pub rejected: u64,
    pub uncertain: u64,
    pub retries: u64,
    pub error: Option<&'static str>,
}
pub(super) type Status = Arc<Mutex<Health>>;
pub(super) fn dropped(status: &Status, count: usize, error: &'static str) {
    let mut state = lock(status);
    state.dropped = state.dropped.saturating_add(count as u64);
    state.error = Some(error);
}

pub(super) fn post_json(
    transport: &dyn HttpTransport,
    endpoint: &str,
    authorization: Option<&SecretString>,
    json: &[u8],
    workflow_logs: bool,
) -> Result<crate::http::TransportResponse, factory_module_api::services::HttpError> {
    let mut headers = BTreeMap::from([("content-type".into(), "application/json".into())]);
    if workflow_logs {
        // The default User-Agent includes the app version. Logs require
        // a separate grant to disclose that field in run.metadata.
        headers.insert("user-agent".into(), "Bruk".into());
    }
    if let Some(key) = authorization {
        headers.insert("authorization".into(), key.expose().into());
    }
    transport.send(
        HttpMethod::Post,
        endpoint,
        &headers,
        Some(json),
        Some(TIMEOUT),
    )
}

pub(super) fn retry_after(value: &str) -> Option<u64> {
    if let Ok(secs) = value.trim().parse::<u64>() {
        return Some(secs.saturating_mul(1000));
    }
    let date = httpdate::parse_http_date(value).ok()?;
    let delay = date
        .duration_since(factory_types::system_time_now())
        .unwrap_or_default();
    Some(delay.as_millis() as u64)
}

struct Queued {
    record: Record,
    step: Option<Box<(artifacts::Grant, ArtifactStep)>>,
}

pub(super) struct Queue {
    pub(super) link_destination: Option<Destination>,
    links: Option<(String, Arc<artifacts::Grants>)>,
    pub(super) receipts: Option<Arc<links::Receipts>>,
    sender: Option<SyncSender<Queued>>,
    pub(super) cancel: CancelToken,
    status: Status,
    done: Receiver<()>,
}
impl Queue {
    fn new(worker: Worker) -> Result<Self, HostError> {
        let (sender, rx) = mpsc::sync_channel(CAPACITY);
        let (end, done) = mpsc::channel();
        let links = match &worker.target {
            Target::Module(module) => module
                .links
                .clone()
                .map(|g| (module.offer.module.clone(), g)),
            _ => None,
        };
        let link_destination = links.as_ref().map(|_| worker.destination.clone());
        let status = worker.status.clone();
        let receipts = worker.receipts.clone();
        let cancel = worker.cancel.clone();
        thread::Builder::new()
            .name("bruk-telemetry".into())
            .spawn(move || {
                worker.run(rx);
                let _ = end.send(());
            })
            .map_err(|_| ModuleError::other("Cannot start the telemetry worker."))?;
        Ok(Self {
            receipts,
            link_destination,
            links,
            sender: Some(sender),
            cancel,
            status,
            done,
        })
    }
    pub(super) fn send(&self, record: Record, step: Option<&ArtifactStep>, route: &str) {
        // Capture the grant revision at emission. Never enqueue private
        // identifiers for direct OTLP, recordings or other recipients.
        let step = self.links.as_ref().and_then(|(module, grants)| {
            let step = step?;
            let grant = grants.link_grant(step.project, module, route)?;
            Some(Box::new((grant, step.clone())))
        });
        if let Some(tx) = &self.sender
            && tx.try_send(Queued { record, step }).is_err()
        {
            dropped(&self.status, 1, "Queue full. Check the receiver.")
        }
    }
    pub(super) fn finish(&mut self) {
        self.sender.take();
    }
}
impl Drop for Queue {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

struct ModuleRoute {
    links: Option<Arc<artifacts::Grants>>,
    ctx: HostContext,
    handler: Arc<dyn Exporter>,
    offer: Offer,
    approval_epoch: u64,
}
enum Target {
    Direct {
        traces: bool,
        authorization: Option<SecretString>,
    },
    Module(Box<ModuleRoute>),
}
struct Worker {
    receipts: Option<Arc<links::Receipts>>,
    destination: Destination,
    resource: Resource,
    target: Target,
    transport: Arc<dyn HttpTransport>,
    cancel: CancelToken,
    status: Status,
}
impl Worker {
    fn run(&self, rx: Receiver<Queued>) {
        while let Ok(first) = rx.recv() {
            if self.cancel.is_cancelled() {
                break;
            }
            let start = Instant::now();
            let mut records = vec![];
            let mut size = 0;
            let mut next = first;
            loop {
                if self.cancel.is_cancelled() {
                    break;
                }
                let n = serde_json::to_vec(&next.record).map_or(MAX_BYTES, |b| b.len());
                if n > MAX_BYTES - 4096 {
                    dropped(&self.status, 1, "Record too large. Reduce content capture.");
                    break;
                }
                if size + n > MAX_BYTES - 4096 {
                    self.deliver(std::mem::take(&mut records));
                    size = 0;
                }
                size += n;
                records.push(next);
                if records.len() >= factory_module_api::exporter::MAX_RECORDS
                    || start.elapsed() >= AGE
                {
                    break;
                }
                match rx.recv_timeout(AGE.saturating_sub(start.elapsed())) {
                    Ok(record) => next = record,
                    Err(_) => break,
                }
            }
            if !records.is_empty() {
                self.deliver(records)
            }
        }
        if let Target::Module(module) = &self.target {
            let _ = catch_unwind(AssertUnwindSafe(|| {
                if !self.cancel.is_cancelled() {
                    module.handler.flush(&self.cancel)
                }
                module.handler.shutdown()
            }));
        }
    }
    fn deliver(&self, queued: Vec<Queued>) {
        let count = queued.len();
        let mut records = Vec::with_capacity(count);
        let mut links = Vec::new();
        let mut delivered = Vec::new();
        for item in queued {
            if let Some(step) = item.step
                && let Record::Trace(span) = &item.record
                && let Target::Module(module) = &self.target
                && let Some(grants) = &module.links
            {
                let LinkPlan {
                    ready,
                    delivered: pending,
                } = grants.resolve(&step.0, &step.1, span.end_ns);
                links.extend(ready);
                delivered.extend(pending);
            }
            records.push(item.record);
        }
        let batch = Batch {
            resource: self.resource.clone(),
            scope: SCOPE.into(),
            version: SCHEMA_VERSION,
            destination: self.destination.clone(),
            records,
        };
        for attempt in 0..=3 {
            if self.cancel.is_cancelled() {
                return;
            }
            let result = catch_unwind(AssertUnwindSafe(|| self.attempt(&batch, &links)))
                .unwrap_or(Ack::Rejected {});
            if self.cancel.is_cancelled() {
                return;
            }
            match result {
                Ack::Delivered {} => {
                    for acknowledge in delivered {
                        acknowledge();
                    }
                    if let Some(receipts) = &self.receipts {
                        receipts.delivered(&batch);
                    }
                    let mut status = lock(&self.status);
                    status.error = None;
                    status.last_success_ns = Some(
                        factory_types::system_time_now()
                            .duration_since(UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_nanos() as u64,
                    );
                }
                Ack::Partial { rejected } => dropped(
                    &self.status,
                    (rejected as usize).clamp(1, count),
                    "Some records were rejected. Check the receiver schema.",
                ),
                Ack::Unauthorized {} => dropped(
                    &self.status,
                    count,
                    "Access denied. Check credentials and project.",
                ),
                Ack::Retry { after_ms } if attempt < 3 && after_ms.unwrap_or(0) <= 10_000 => {
                    lock(&self.status).retries += 1;
                    let delay = Duration::from_millis(after_ms.unwrap_or(0).max(100 << attempt));
                    if self.cancel.wait_timeout(delay) {
                        return;
                    }
                    continue;
                }
                Ack::Retry { .. } => dropped(
                    &self.status,
                    count,
                    "Receiver unavailable. Check its address and network.",
                ),
                _ => dropped(
                    &self.status,
                    count,
                    "Delivery rejected. Check the destination and signal.",
                ),
            }
            return;
        }
    }
    fn attempt(&self, batch: &Batch, links: &[artifacts::ConfirmedLink]) -> Ack {
        match &self.target {
            Target::Direct {
                traces,
                authorization,
            } => self.post(
                otlp::encode(batch, *traces).to_string(),
                authorization.as_ref(),
                true,
            ),
            Target::Module(module) => {
                if module.ctx.check_active().is_err()
                    || !batch.valid(module.offer.signals)
                    || module
                        .handler
                        .destination(&module.ctx)
                        .ok()
                        .flatten()
                        .as_ref()
                        != Some(&self.destination)
                    || self.cancel.is_cancelled()
                {
                    return Ack::Rejected {};
                }
                if !links.is_empty()
                    && let Some(handler) = module.handler.artifact_links()
                {
                    let current: Vec<_> = links
                        .iter()
                        .map(|entry| &entry.link)
                        .filter(|link| !link.revoked.is_cancelled())
                        .collect();
                    return handler.export_linked(&module.ctx, batch, &current, &self.cancel);
                }
                match module.handler.export(&module.ctx, batch, &self.cancel) {
                    Ack::Post { json }
                        if module.ctx.check_active().is_ok()
                            && serde_json::from_str::<serde_json::Value>(&json).is_ok() =>
                    {
                        self.post(json, None, false)
                    }
                    ack => ack,
                }
            }
        }
    }
    fn post(&self, json: String, auth: Option<&SecretString>, otlp: bool) -> Ack {
        if json.len() > MAX_BYTES || self.cancel.is_cancelled() {
            return Ack::Rejected {};
        }
        let Ok(response) = post_json(
            self.transport.as_ref(),
            &self.destination.endpoint,
            auth,
            json.as_bytes(),
            false,
        ) else {
            return Ack::Retry { after_ms: None };
        };
        match response.status {
            200..=299 if !otlp => Ack::Delivered {},
            200..=299 => {
                let mut bytes = vec![];
                if response.body.take(65537).read_to_end(&mut bytes).is_err() || bytes.len() > 65536
                {
                    return Ack::Rejected {};
                }
                if bytes.is_empty() {
                    return Ack::Delivered {};
                }
                let Ok(reply) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
                    return Ack::Rejected {};
                };
                for field in ["rejectedSpans", "rejectedDataPoints"] {
                    let value = &reply["partialSuccess"][field];
                    if !value.is_null() {
                        let rejected = value
                            .as_u64()
                            .or_else(|| value.as_str()?.parse().ok())
                            .unwrap_or(u64::MAX);
                        if rejected != 0 {
                            return Ack::Partial {
                                rejected: rejected.min(u32::MAX.into()) as u32,
                            };
                        }
                    }
                }
                if reply.is_object() {
                    Ack::Delivered {}
                } else {
                    Ack::Rejected {}
                }
            }
            401 | 403 => Ack::Unauthorized {},
            408 | 429 | 502 | 503 | 504 => Ack::Retry {
                after_ms: response
                    .headers
                    .get("retry-after")
                    .and_then(|s| retry_after(s)),
            },
            _ => Ack::Rejected {},
        }
    }
}

pub const DIRECT_LOGS: &str = "@logs";
pub const DIRECT_TRACES: &str = "@traces";
pub const DIRECT_METRICS: &str = "@metrics";
fn invalid() -> HostError {
    ModuleError::invalid_input("Check the telemetry destination, signal and access.").into()
}
pub fn valid_endpoint(endpoint: &str, traces: bool) -> bool {
    endpoint_host(endpoint).is_some()
        && endpoint.ends_with(if traces { "/v1/traces" } else { "/v1/metrics" })
}

impl ModuleHost {
    pub fn direct_otlp(
        &self,
        endpoint: &str,
        environment: &str,
        grant: Grant,
        authorization: Option<SecretString>,
    ) -> Result<(), HostError> {
        // An ad hoc key has no stable account binding across registrations.
        let revision = authorization.as_ref().map(|_| Uuid::new_v4().to_string());
        self.direct_otlp_with_revision(
            endpoint,
            environment,
            grant,
            authorization,
            revision.as_deref(),
        )
    }
    pub(super) fn direct_otlp_with_revision(
        &self,
        endpoint: &str,
        environment: &str,
        grant: Grant,
        authorization: Option<SecretString>,
        revision: Option<&str>,
    ) -> Result<(), HostError> {
        if grant.traces == grant.metrics
            || authorization.is_some() != revision.is_some()
            || !valid_endpoint(endpoint, grant.traces)
            || environment.len() > 64
            || !environment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            || authorization
                .as_ref()
                .is_some_and(|v| v.is_empty() || v.expose().contains(char::is_control))
        {
            return Err(invalid());
        }
        let id = if grant.traces {
            DIRECT_TRACES
        } else {
            DIRECT_METRICS
        };
        if let Some(key) = &authorization {
            self.redact_telemetry_authorization(key.expose());
        }
        let target = Target::Direct {
            traces: grant.traces,
            authorization,
        };
        let destination = Destination {
            endpoint: endpoint.into(),
            project: environment.into(),
        };
        self.subscribe(id, grant, target, destination, environment, revision)
    }
    /// Settings must show the exact offer that was approved. Re-read the
    /// endpoint from the live registration before starting a worker.
    pub fn approve_exporter(&self, offer: &Offer, grant: Grant) -> Result<(), HostError> {
        let epoch = lock(&self.telemetry.0.routes).approval_epoch;
        self.approve_exporter_at(offer, grant, epoch)
    }
    pub(super) fn approve_exporter_at(
        &self,
        offer: &Offer,
        grant: Grant,
        approval_epoch: u64,
    ) -> Result<(), HostError> {
        let id = &offer.module;
        let entry = self.entry(id)?;
        if !offer.allows(grant) || self.exporter_offer(id)?.as_ref() != Some(offer) {
            return Err(invalid());
        }
        let running = lock(&entry.running);
        let handler = running
            .as_ref()
            .and_then(|r| r.exporter.clone())
            .ok_or_else(invalid)?;
        let links = (grant.traces
            && entry.manifest.contributions.artifact_exporter.is_some()
            && crate::host::guard("checking artifact links", || {
                handler.artifact_links().is_some()
            })?)
        .then(|| self.artifact_grants.clone());
        let target = Target::Module(Box::new(ModuleRoute {
            links,
            ctx: entry.ctx.clone(),
            handler,
            offer: offer.clone(),
            approval_epoch,
        }));
        self.subscribe(id, grant, target, offer.destination.clone(), "", None)
    }
    fn subscribe(
        &self,
        id: &str,
        grant: Grant,
        target: Target,
        destination: Destination,
        environment: &str,
        revision: Option<&str>,
    ) -> Result<(), HostError> {
        let mut resource = self.telemetry.resource().clone();
        resource.environment = (!environment.is_empty()).then(|| environment.into());
        // A collector can select a different tenant solely by Authorization.
        // Persist only an opaque binding to the random account revision.
        // Preserve existing module receipts and anonymous route IDs.
        let binding = match revision {
            Some(revision) => serde_json::to_string(&(&destination, grant, revision)),
            None => serde_json::to_string(&(&destination, grant)),
        }
        .map_err(|_| invalid())?;
        let fingerprint = self.telemetry.opaque(id, &binding);
        let receipts = match &target {
            Target::Module(module) if grant.traces && module.offer.signals.links => Some(
                links::Receipts::load(&self.shared.modules_dir, &module.offer, &fingerprint),
            ),
            _ => None,
        };
        let mut r = lock(&self.telemetry.0.routes);
        if r.closed
            || r.stopped
            || matches!(&target, Target::Module(m) if m.approval_epoch != r.approval_epoch)
        {
            return Err(invalid());
        }
        let queue = Queue::new(Worker {
            receipts,
            target,
            destination,
            resource,
            transport: self.shared.transport.clone(),
            cancel: CancelToken::new(),
            status: Status::default(),
        })?;
        r.generation += 1;
        let generation = r.generation;
        let retired = r.sinks.insert(
            id.into(),
            Subscription {
                labels: Default::default(),
                grant,
                generation,
                fingerprint,
                sink: Sink::Queue(queue),
            },
        );
        drop(r);
        drop(retired);
        Ok(())
    }
}
impl Telemetry {
    pub fn workflow_health(&self, id: &str) -> Option<Health> {
        let routes = lock(&self.0.routes);
        let route = routes.workflows.get(id)?;
        Some(*lock(&route.status))
    }
    pub fn health(&self, id: &str) -> Option<Health> {
        if id == DIRECT_LOGS {
            return self.workflow_health(id);
        }
        match &lock(&self.0.routes).sinks.get(id)?.sink {
            Sink::Queue(q) => Some(*lock(&q.status)),
            _ => None,
        }
    }
    pub fn route_ids(&self) -> Vec<String> {
        lock(&self.0.routes)
            .sinks
            .values()
            .map(|s| s.fingerprint.clone())
            .collect()
    }
    pub fn stop_delivery(&self) {
        let retired = {
            let mut routes = lock(&self.0.routes);
            routes.stop_epoch += 1;
            routes.approval_epoch += 1;
            routes.stopped = true;
            for route in routes.workflows.values() {
                route.revoke();
            }
            (
                std::mem::take(&mut routes.workflows),
                std::mem::take(&mut routes.sinks),
            )
        };
        // Cancellation can run a module's hooks. Release the routing lock first.
        drop(retired);
    }
    pub fn shutdown(&self) {
        self.drain(FLUSH);
    }

    /// Tests comparing all exported records need worker completion, even when
    /// scheduling a loopback receiver takes longer than the app's quit budget.
    #[cfg(any(test, feature = "testing"))]
    pub fn shutdown_and_wait_for_tests(&self) {
        assert!(self.drain(TIMEOUT), "telemetry worker did not finish");
    }

    fn drain(&self, limit: Duration) -> bool {
        let (mut workflows, mut sinks) = {
            let mut r = lock(&self.0.routes);
            r.closed = true;
            (
                std::mem::take(&mut r.workflows),
                std::mem::take(&mut r.sinks),
            )
        };
        let start = Instant::now();
        for route in workflows.values_mut() {
            route.sender.take();
        }
        for s in sinks.values_mut() {
            if let Sink::Queue(q) = &mut s.sink {
                q.finish()
            }
        }
        let mut finished = true;
        for route in workflows.values() {
            if let Some(done) = &route.done {
                finished &= done
                    .recv_timeout(limit.saturating_sub(start.elapsed()))
                    .is_ok();
            }
        }
        for s in sinks.values() {
            if let Sink::Queue(q) = &s.sink {
                finished &= q
                    .done
                    .recv_timeout(limit.saturating_sub(start.elapsed()))
                    .is_ok();
            }
        }
        finished
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ModuleHostConfig, http::TransportResponse};
    use factory_module_api::{
        Capability, Module, ModuleContext, ModuleId, ModuleManifest, exporter::Contribution,
        services::HttpError,
    };
    use serde_json::{Value, json};

    struct ReceiverScript {
        inbound: mpsc::Sender<(String, Value)>,
        replies: Mutex<Vec<u16>>,
    }
    impl HttpTransport for ReceiverScript {
        fn send(
            &self,
            method: HttpMethod,
            url: &str,
            headers: &BTreeMap<String, String>,
            body: Option<&[u8]>,
            timeout: Option<Duration>,
        ) -> Result<TransportResponse, HttpError> {
            assert_eq!(method, HttpMethod::Post);
            assert_eq!(timeout, Some(TIMEOUT));
            assert_eq!(headers["content-type"], "application/json");
            let status = lock(&self.replies).pop().unwrap_or(200);
            let bytes = body.unwrap();
            assert!(!String::from_utf8_lossy(bytes).contains("private"));
            self.inbound
                .send((url.into(), serde_json::from_slice(bytes).unwrap()))
                .unwrap();
            let body = if status == 206 {
                json!({"partialSuccess":{"rejectedSpans":"1"}})
            } else {
                json!({})
            };
            Ok(TransportResponse {
                status,
                headers: BTreeMap::new(),
                body: Box::new(std::io::Cursor::new(body.to_string())),
            })
        }
    }
    struct TestModule(&'static str, mpsc::Sender<String>);
    impl Module for TestModule {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::new(ModuleId::from_static(self.0), self.0, "1")
                .with_capability(Capability::network(["example.com"]))
                .with_exporter(Contribution {
                    version: 1,
                    traces: true,
                    metrics: false,
                    links: false,
                })
        }
        fn exporter(&self) -> Option<Arc<dyn Exporter>> {
            Some(Arc::new(Self(self.0, self.1.clone())))
        }
    }
    impl Exporter for TestModule {
        fn destination(&self, _: &ModuleContext) -> Result<Option<Destination>, ModuleError> {
            Ok(Some(Destination {
                endpoint: "https://example.com/export".into(),
                project: self.0.into(),
            }))
        }
        fn export(&self, _: &ModuleContext, batch: &Batch, cancel: &CancelToken) -> Ack {
            let Record::Trace(data) = &batch.records[0] else {
                unreachable!()
            };
            self.1.send(data.context.trace_id.clone()).unwrap();
            if self.0 == "test.slow" {
                cancel.wait_timeout(Duration::from_secs(10));
            }
            Ack::Delivered {}
        }
    }
    fn traces() -> Grant {
        Grant {
            traces: true,
            ..Grant::default()
        }
    }
    #[test]
    fn stop_and_reset_win_over_pending_settings_and_exporter_activation() {
        let (tx, _rx) = mpsc::channel();
        let dir = tempfile::tempdir().unwrap();
        let host = ModuleHost::start(
            ModuleHostConfig::new(dir.path()),
            vec![Arc::new(TestModule("test.fast", tx))],
        );
        host.set_module_enabled("test.fast", true).unwrap();
        let offer = host.exporter_offer("test.fast").unwrap().unwrap();
        let save = |page: &SettingsPage| {
            host.save_telemetry(page, [SecretString::new(""), SecretString::new("")])
        };
        for reset in [false, true] {
            let mut page = host.telemetry_page().unwrap();
            page.values.insert("enabled".into(), json!(true));
            page.values
                .insert("module.test.fast.traces".into(), json!(true));
            page.values.insert("metrics.metrics".into(), json!(true));
            page.values.insert(
                "metrics.endpoint".into(),
                json!("https://collector.invalid/v1/metrics"),
            );
            save(&page).unwrap();
            assert_eq!(host.telemetry.route_ids().len(), 2);
            host.set_module_enabled("test.fast", false).unwrap();
            assert_eq!(host.telemetry.route_ids().len(), 1);
            host.set_module_enabled("test.fast", true).unwrap();
            assert_eq!(host.telemetry.route_ids().len(), 2);
            let pending = host.telemetry_page().unwrap();
            let epoch = lock(&host.telemetry.0.routes).approval_epoch;

            // The UI stops delivery immediately. A native restart can
            // finish before the settings worker persists that choice.
            host.telemetry.stop_delivery();
            host.restore_exporter("test.fast");
            assert!(host.telemetry.route_ids().is_empty());
            host.stop_telemetry(reset).unwrap();
            assert!(save(&pending).is_err());
            host.set_module_enabled("test.fast", false).unwrap();
            host.set_module_enabled("test.fast", true).unwrap();
            assert!(host.telemetry.route_ids().is_empty());

            // A fresh page can re-enable delivery. An old destination
            // lookup finishing now must not resurrect its earlier grant.
            let mut fresh = host.telemetry_page().unwrap();
            assert_ne!(fresh.values.get("enabled"), Some(&json!(true)));
            assert_eq!(fresh.values.contains_key("metrics.endpoint"), !reset);
            fresh.values.insert("enabled".into(), json!(true));
            fresh
                .values
                .insert("module.test.fast.traces".into(), json!(false));
            save(&fresh).unwrap();
            assert!(host.approve_exporter_at(&offer, traces(), epoch).is_err());
            assert!(host.telemetry.health("test.fast").is_none());
            assert_eq!(host.telemetry.health(DIRECT_METRICS).is_none(), reset);

            // Revoking one module also supersedes a pending activation,
            // even if global delivery stays on throughout.
            fresh
                .values
                .insert("module.test.fast.traces".into(), json!(true));
            save(&fresh).unwrap();
            let epoch = lock(&host.telemetry.0.routes).approval_epoch;
            fresh
                .values
                .insert("module.test.fast.traces".into(), json!(false));
            save(&fresh).unwrap();
            assert!(host.approve_exporter_at(&offer, traces(), epoch).is_err());
            assert!(host.telemetry.health("test.fast").is_none());
        }
    }
    #[test]
    fn approve_one_module_without_configuring_direct_export() {
        let (tx, rx) = mpsc::channel();
        let dir = tempfile::tempdir().unwrap();
        let host = ModuleHost::start(
            ModuleHostConfig::new(dir.path()),
            vec![Arc::new(TestModule("test.fast", tx))],
        );
        host.set_module_enabled("test.fast", true).unwrap();
        let mut page = host.telemetry_page().unwrap();
        page.values.insert("enabled".into(), json!(true));
        page.values
            .insert("module.test.fast.traces".into(), json!(true));
        page.values
            .insert("module.test.fast.chats".into(), json!(false));
        host.save_telemetry(&page, [SecretString::new(""), SecretString::new("")])
            .unwrap();
        assert_eq!(host.telemetry.route_ids().len(), 1);
        host.telemetry
            .start(Operation::Chat)
            .finish(Outcome::Success);
        let run = host.telemetry.start(Operation::Run);
        let id = run.context().context.trace_id;
        run.finish(Outcome::Success);
        assert_eq!(rx.recv_timeout(TIMEOUT).unwrap(), id);
        host.set_module_enabled("test.fast", false).unwrap();
        assert!(host.telemetry.route_ids().is_empty());
        assert!(host.telemetry.capture().chats);
    }
    #[test]
    fn slow_module_does_not_block_retry_or_another_subscriber() {
        let (tx, rx) = mpsc::channel();
        let (slow_tx, slow) = mpsc::channel();
        let (fast_tx, fast) = mpsc::channel();
        let dir = tempfile::tempdir().unwrap();
        let transport = ReceiverScript {
            inbound: tx,
            replies: Mutex::new(vec![200, 429]),
        };
        let host = ModuleHost::start(
            ModuleHostConfig::new(dir.path()).with_transport(Arc::new(transport)),
            vec![
                Arc::new(TestModule("test.slow", slow_tx)),
                Arc::new(TestModule("test.fast", fast_tx)),
            ],
        );
        for id in ["test.slow", "test.fast"] {
            host.set_module_enabled(id, true).unwrap();
            let offer = host.exporter_offer(id).unwrap().unwrap();
            host.approve_exporter(&offer, traces()).unwrap();
        }
        let endpoint = "http://127.0.0.1:4318/v1/traces";
        host.direct_otlp(endpoint, "test", traces(), None).unwrap();
        let mut run = host.telemetry.start(Operation::Run);
        run.fields().content.prompt = Some("private".into());
        let id = run.context().context.trace_id;
        run.finish(Outcome::Success);
        assert_eq!(slow.recv_timeout(TIMEOUT).unwrap(), id);
        assert_eq!(fast.recv_timeout(TIMEOUT).unwrap(), id);
        let first = rx.recv_timeout(TIMEOUT).unwrap();
        assert_eq!(first.0, endpoint);
        assert_eq!(
            first.1["resourceSpans"][0]["scopeSpans"][0]["spans"][0]["traceId"],
            id
        );
        assert_eq!(first, rx.recv_timeout(TIMEOUT).unwrap());
        assert_eq!(host.telemetry.health(DIRECT_TRACES).unwrap().retries, 1);
        host.set_module_enabled("test.slow", false).unwrap();
        let second = host.telemetry.start(Operation::Chat);
        let chat = second.context().context.trace_id;
        second.finish(Outcome::Success);
        assert_eq!(fast.recv_timeout(TIMEOUT).unwrap(), chat);
        rx.recv_timeout(TIMEOUT).unwrap();
        host.shutdown();
        assert!(slow.try_recv().is_err());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn credentials_partial_success_and_redirects_do_not_replay() {
        for status in [401, 403, 206, 307, 400] {
            let (tx, rx) = mpsc::channel();
            let dir = tempfile::tempdir().unwrap();
            let transport = ReceiverScript {
                inbound: tx,
                replies: Mutex::new(vec![status; 2]),
            };
            let host = ModuleHost::start(
                ModuleHostConfig::new(dir.path()).with_transport(Arc::new(transport)),
                vec![],
            );
            host.direct_otlp(
                "https://example.com/v1/traces",
                "",
                traces(),
                Some("private".into()),
            )
            .unwrap();
            let root = host.telemetry.start(Operation::Run);
            root.child(Operation::Step).finish(Outcome::Failure);
            root.finish(Outcome::Success);
            host.telemetry.shutdown_and_wait_for_tests();
            let mut spans = Vec::new();
            for (_, payload) in rx.try_iter() {
                let batch = &payload["resourceSpans"][0]["scopeSpans"][0]["spans"];
                spans.extend_from_slice(batch.as_array().unwrap());
            }
            assert_eq!(spans.len(), 2, "unexpected replay for HTTP {status}");
            assert_eq!(spans[0]["parentSpanId"], spans[1]["spanId"]);
        }
    }
}
