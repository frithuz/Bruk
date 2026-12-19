//! A bounded, trace-only loopback endpoint shared by concurrent launches
//! in a profile. The opaque listener path is stable while Codex sessions
//! overlap. Only a walk to an active Bruk span establishes ownership.
#[cfg(test)]
mod tests;
mod wire;
use super::*;
use factory_module_api::agent::NativeTrace;
use std::{
    collections::{BTreeSet, HashMap},
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Weak,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};

const DRAIN: Duration = Duration::from_secs(3);
const MAX_AGE: Duration = Duration::from_secs(4 * 3600);
const MAX_BODY: usize = 1024 * 1024;
const MAX_BATCH: usize = 1024;
const MAX_NODES: usize = 8192;
const MAX_LAUNCHES: usize = 32;

#[derive(Default)]
pub(super) struct Receiver {
    hub: Mutex<Weak<Hub>>,
    lost: AtomicU64,
}
impl Telemetry {
    pub fn native_losses(&self) -> u64 {
        self.0.receiver.lost.load(Ordering::Relaxed)
    }
}
struct Hub {
    endpoint: String,
    path: String,
    sessions: Mutex<Vec<Launch>>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Claude,
    Codex,
}
#[derive(Clone, Debug)]
pub(crate) struct Launch {
    kind: Kind,
    parent: Context,
    phase: Arc<Mutex<Phase>>,
    main: Arc<std::sync::OnceLock<String>>,
}
#[derive(Debug)]
enum Phase {
    Pending,
    Active(Instant),
    Draining(Instant),
    Closed,
}
impl Span {
    pub(crate) fn native_launch(&mut self, module: &str, provider: &str) -> Option<Launch> {
        let kind = match (module, provider) {
            ("bruk.claude", "claude") => Kind::Claude,
            ("bruk.codex", "codex") => Kind::Codex,
            _ => return None,
        };
        let parent = self.context();
        if !parent.captures(|c| c.native) {
            return None;
        }
        let launch = Launch {
            kind,
            parent,
            phase: Arc::new(Mutex::new(Phase::Pending)),
            main: Arc::default(),
        };
        self.launch = Some(launch.clone());
        Some(launch)
    }
}
// Compare within the established trace only. Never publish either provider
// identifier and never use this tag to infer or repair ancestry.
fn conversation(trace: &str, session: &str) -> String {
    hex::encode(
        Sha256::new()
            .chain_update(trace)
            .chain_update(session)
            .finalize(),
    )
}
impl Launch {
    pub(crate) fn session_opened(&self, session: &str) {
        if self.kind == Kind::Codex && !session.is_empty() {
            let _ = self
                .main
                .set(conversation(&self.parent.context.trace_id, session));
        }
    }
    pub(crate) fn start(
        &self,
        adapter: &str,
        runtime: &str,
        sdk: Option<&str>,
    ) -> Option<NativeTrace> {
        if !cfg!(all(target_os = "macos", target_arch = "aarch64"))
            || !matches!(
                (self.kind, adapter, runtime, sdk),
                (Kind::Claude, "0.117.1", "2.1.341", Some("0.3.341"))
                    | (Kind::Codex, "2.14.1", "0.177.4", None)
                    | (Kind::Codex, "2.16.1", "0.178.0", None)
            )
        {
            return None;
        }
        self.listen()
    }
    fn listen(&self) -> Option<NativeTrace> {
        if !self.parent.captures(|c| c.native) {
            return None;
        }
        let runtime = &self.parent.telemetry.0;
        let mut weak = lock(&runtime.receiver.hub);
        let hub = if let Some(hub) = weak.upgrade() {
            hub
        } else {
            let listener = TcpListener::bind(("127.0.0.1", 0)).ok()?;
            listener.set_nonblocking(true).ok()?;
            let path = format!("/{}/v1/traces", Uuid::new_v4().simple());
            let endpoint = format!("http://{}{path}", listener.local_addr().ok()?);
            let hub = Arc::new(Hub {
                endpoint,
                path,
                sessions: Mutex::default(),
            });
            let worker = hub.clone();
            let owner = Arc::downgrade(runtime);
            thread::Builder::new()
                .name("bruk-native-traces".into())
                .spawn(move || worker.serve(listener, owner))
                .ok()?;
            *weak = Arc::downgrade(&hub);
            hub
        };
        let mut sessions = lock(&hub.sessions);
        let mut phase = lock(&self.phase);
        if sessions.len() >= MAX_LAUNCHES || !matches!(*phase, Phase::Pending) {
            return None;
        }
        *phase = Phase::Active(runtime.clock.now() + MAX_AGE);
        sessions.push(self.clone());
        let resource = Uuid::new_v4().simple().to_string();
        Some(NativeTrace {
            traceparent: self.parent.context.traceparent(),
            tracestate: format!("bruk={resource}"),
            resource,
            endpoint: hub.endpoint.clone(),
        })
    }
    pub(crate) fn live(&self) -> bool {
        let now = self.parent.telemetry.0.clock.now();
        matches!(*lock(&self.phase), Phase::Active(end) | Phase::Draining(end) if now < end)
            && self.parent.captures(|c| c.native)
    }
    pub(crate) fn drain(&self) {
        let mut phase = lock(&self.phase);
        *phase = match *phase {
            Phase::Active(end) => {
                Phase::Draining(end.min(self.parent.telemetry.0.clock.now() + DRAIN))
            }
            _ => Phase::Closed,
        };
    }
    pub(crate) fn check_turn(&self, current: &SpanContext) {
        if current != &self.parent.context {
            *lock(&self.phase) = Phase::Closed;
        }
    }
}
impl Hub {
    fn serve(&self, listener: TcpListener, owner: Weak<Runtime>) {
        let mut graph = Graph::default();
        while let Some(runtime) = owner.upgrade() {
            {
                let mut hub = lock(&runtime.receiver.hub);
                let mut active = lock(&self.sessions);
                active.retain(Launch::live);
                if active.is_empty() {
                    *hub = Weak::new();
                    runtime
                        .receiver
                        .lost
                        .fetch_add(graph.relevant().len() as u64, Ordering::Relaxed);
                    break;
                }
            }

            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_write_timeout(Some(Duration::from_millis(80)));
                    let request = read(&mut stream, &self.path)
                        .and_then(|(kind, bytes)| Some((kind, wire::decode(kind, bytes)?)));
                    let response = if let Some((kind, spans)) = request {
                        // Include launches registered while the socket was blocked.
                        let current = lock(&self.sessions).clone();
                        graph.prune(&current, &runtime.receiver);
                        let losses = graph.accept(kind, spans, &current);
                        runtime.receiver.lost.fetch_add(losses, Ordering::Relaxed);
                        match kind {
                            Kind::Claude => {
                                "200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}"
                            }
                            Kind::Codex => {
                                "200 OK\r\nContent-Type: application/x-protobuf\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            }
                        }
                    } else {
                        runtime.receiver.lost.fetch_add(1, Ordering::Relaxed);
                        "400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    };
                    let _ = write!(stream, "HTTP/1.1 {response}");
                }
                // A nonblocking socket keeps idle, revoked launches from
                // pinning a listener indefinitely when the peer goes away.
                Err(_) => thread::park_timeout(Duration::from_millis(12)),
            }
        }
    }
}
fn read(stream: &mut TcpStream, path: &str) -> Option<(Kind, Vec<u8>)> {
    // On macOS the peer inherits O_NONBLOCK from the listener. Deadlines
    // only govern blocking reads, including a split header or body.
    stream.set_nonblocking(false).ok()?;
    let end = Instant::now() + Duration::from_millis(500);
    let mut head = [0u8; 8192];
    let mut used = 0;
    let (offset, length, kind) = loop {
        stream
            .set_read_timeout(Some(end.checked_duration_since(Instant::now())?))
            .ok()?;
        let n = stream.read(&mut head[used..]).ok()?;
        if n == 0 {
            return None;
        }
        used += n;
        let mut headers = [httparse::EMPTY_HEADER; 48];
        let mut request = httparse::Request::new(&mut headers);
        let httparse::Status::Complete(offset) = request.parse(&head[..used]).ok()? else {
            continue;
        };
        if request.method != Some("POST") || request.path != Some(path) {
            return None;
        }
        let mut length = None;
        let mut kind = None;
        for header in request.headers.iter() {
            match header.name.to_ascii_lowercase().as_str() {
                "content-length" if length.is_none() => {
                    length = Some(
                        std::str::from_utf8(header.value)
                            .ok()?
                            .parse::<usize>()
                            .ok()?,
                    )
                }
                "content-type" if kind.is_none() => {
                    kind = Some(match header.value.split(|b| *b == b';').next()? {
                        b"application/json" => Kind::Claude,
                        b"application/x-protobuf" => Kind::Codex,
                        _ => return None,
                    })
                }
                "content-length" | "content-type" | "transfer-encoding" | "content-encoding" => {
                    return None;
                }
                _ => {}
            }
        }
        break (offset, length?, kind?);
    };
    if length == 0 || length > MAX_BODY || used - offset > length {
        return None;
    }
    let mut body = vec![0; length];
    let mut pos = used - offset;
    body[..pos].copy_from_slice(&head[offset..used]);
    while pos < length {
        stream
            .set_read_timeout(Some(end.checked_duration_since(Instant::now())?))
            .ok()?;
        let n = stream.read(&mut body[pos..]).ok()?;
        if n == 0 {
            return None;
        }
        pos += n;
    }
    Some((kind, body))
}

#[derive(Default)]
struct Graph {
    pending: HashMap<String, (Kind, SpanData)>,
    // A released ID belongs to exactly one parent until its lease expires.
    released: HashMap<String, (String, bool)>,
    conflicts: BTreeSet<String>,
}
impl Graph {
    // A Codex turn can emit thousands of low-level implementation spans.
    // Preserve every edge on paths to observable work, including request
    // events that arrive in a later batch, without flooding every exporter.
    fn relevant(&self) -> BTreeSet<&str> {
        let mut wanted = BTreeSet::new();
        for (id, (_, span)) in &self.pending {
            if span.operation == Operation::ProviderDetail && span.events.is_empty() {
                continue;
            }
            let mut next = Some(id.as_str());
            while let Some(key) = next
                && let Some((_, node)) = self.pending.get(key)
                && wanted.insert(key)
            {
                next = node.parent_id.as_deref();
            }
        }
        wanted
    }
    fn prune(&mut self, active: &[Launch], receiver: &Receiver) {
        let before = self.relevant().len();
        self.pending.retain(|_, (kind, s)| {
            active
                .iter()
                .any(|a| a.kind == *kind && s.context.trace_id == a.parent.context.trace_id)
        });
        receiver
            .lost
            .fetch_add((before - self.relevant().len()) as u64, Ordering::Relaxed);
        self.released
            .retain(|_, (id, _)| active.iter().any(|a| a.parent.context.span_id == *id));
    }
    fn accept(&mut self, kind: Kind, input: Vec<SpanData>, active: &[Launch]) -> u64 {
        let mut losses = 0;
        for span in input {
            let id = span.context.span_id.clone();
            if !span.context.valid()
                || span.start_ns == 0
                || span.end_ns < span.start_ns
                || !span
                    .parent_id
                    .as_ref()
                    .is_some_and(|p| valid_id(p, 16) && *p != id)
                || active.iter().any(|a| a.parent.context.span_id == id)
                || !active.iter().any(|a| {
                    a.kind == kind && span.context.trace_id == a.parent.context.trace_id && a.live()
                })
                || self.conflicts.contains(&id)
                || self.released.contains_key(&id)
                || self.released.len() + self.pending.len() + self.conflicts.len() >= MAX_NODES
            {
                losses += 1;
                continue;
            }
            if let Some((k, previous)) = self.pending.get(&id) {
                if *k != kind || previous != &span {
                    self.pending.remove(&id);
                    self.conflicts.insert(id);
                    losses += 2;
                }
                continue;
            }
            self.pending.insert(id, (kind, span));
        }
        // Breadth first. Cycles and missing parents have no path from a
        // trusted root and expire without being sent to any subscriber.
        let mut children: HashMap<String, Vec<String>> = HashMap::new();
        for id in self.relevant() {
            let span = &self.pending[id].1;
            children
                .entry(span.parent_id.clone().unwrap())
                .or_default()
                .push(id.to_owned());
        }
        for launch in active {
            let parent = &launch.parent;
            let root = &parent.context.span_id;
            let mut ready = vec![root.clone()];
            ready.extend(
                children
                    .keys()
                    .filter(|id| self.released.get(*id).is_some_and(|(key, _)| key == root))
                    .cloned(),
            );
            while let Some(id) = ready.pop() {
                for child in children.remove(&id).unwrap_or_default() {
                    let Some((kind, mut span)) = self.pending.remove(&child) else {
                        continue;
                    };
                    if launch.kind != kind
                        || parent.context.trace_id != span.context.trace_id
                        || !launch.live()
                    {
                        losses += 1;
                        continue;
                    }
                    let native = span.fields;
                    let auxiliary = self.released.get(&id).is_some_and(|(_, aux)| *aux)
                        || (kind == Kind::Codex
                            && launch
                                .main
                                .get()
                                .zip(native.session_id.as_ref())
                                .is_some_and(|(main, observed)| main != observed));
                    // This pinned adapter uses a separate ephemeral thread
                    // for title work. The model alone is insufficient.
                    if auxiliary
                        && span.operation == Operation::ModelRequest
                        && native.requested_model.as_deref() == Some("gpt-5.6-luna")
                    {
                        span.operation = Operation::Title;
                    }
                    let mut fields = parent.inherited.as_deref().cloned().unwrap_or_default();
                    fields.source = Some(Source::Native);
                    fields.confidence = Some(Confidence::Verified);
                    fields.requested_model = native.requested_model;
                    fields.reported_model = native.reported_model;
                    fields.attempt = native.attempt;
                    fields.http_status = native.http_status;
                    span.fields = fields;
                    span.area = parent.area;
                    self.released
                        .insert(child.clone(), (root.clone(), auxiliary));
                    ready.push(child);
                    parent.emit(Record::Trace(Box::new(span)), None, None);
                }
            }
        }
        losses
    }
}
