//! Workflow Logs share the HTTP transport and shutdown budget, never the
//! subscriptions, receipts or retry state of other signals.
use super::*;
use crate::{
    HostError, ModuleHost,
    host::HostContext,
    http::{HttpTransport, TransportResponse},
};
use delivery::{AGE, CAPACITY, Status, dropped, post_json, retry_after};
use factory_module_api::{
    ModuleError,
    exporter::{
        Ack, Contribution, Destination, Exporter, LOGS_VERSION, LogBatch, MAX_BYTES, MAX_RECORDS,
    },
    secret::SecretString,
};
use serde_json::Value;
use std::{
    io::Read,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::mpsc::{self, Receiver},
    thread,
    time::Duration,
};

struct Module {
    ctx: HostContext,
    handler: Arc<dyn Exporter>,
    signals: Contribution,
}

struct Worker {
    destination: Destination,
    module: Option<Module>,
    authorization: Option<SecretString>,
    transport: Arc<dyn HttpTransport>,
    cancel: CancelToken,
    status: Status,
}

impl Route {
    pub(in crate::telemetry) fn start(
        &mut self,
        host: &ModuleHost,
        destination: Destination,
        authorization: Option<SecretString>,
        offer: Option<&Offer>,
    ) -> Result<(), HostError> {
        let module = if let Some(offer) = offer {
            let entry = host.entry(&offer.module)?;
            if entry.manifest.contributions.exporter != Some(offer.signals)
                || !offer.signals.supports_logs()
            {
                return Err(
                    ModuleError::invalid_input("Review the current workflow exporter.").into(),
                );
            }
            let handler = lock(&entry.running)
                .as_ref()
                .and_then(|r| r.exporter.clone())
                .ok_or_else(|| ModuleError::other("The workflow exporter stopped."))?;
            Some(Module {
                handler,
                ctx: entry.ctx.clone(),
                signals: offer.signals,
            })
        } else {
            None
        };
        let worker = Worker {
            destination,
            module,
            authorization,
            transport: host.shared.transport.clone(),
            cancel: self.cancel.clone(),
            status: self.status.clone(),
        };
        let (tx, rx) = mpsc::sync_channel(CAPACITY);
        let (end, done) = mpsc::channel();
        thread::Builder::new()
            .name("bruk-workflow-logs".into())
            .spawn(move || {
                worker.run(rx);
                let _ = end.send(());
            })
            .map_err(|_| ModuleError::other("Cannot start the workflow event worker."))?;
        self.sender = Some(tx);
        self.done = Some(done);
        Ok(())
    }
}

enum Reply {
    Ack(Ack),
    Lost,
    Unconfirmed,
}

// A partial response, even one reporting zero rejects, is final. Never
// include the receiver's diagnostic text in health or application logs.
fn response(reply: TransportResponse, otlp: bool) -> Reply {
    match reply.status {
        200..=299 if !otlp => Reply::Ack(Ack::Delivered {}),
        200 => {
            if !reply.headers.get("content-type").is_some_and(|value| {
                value
                    .split(';')
                    .next()
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
            }) {
                return Reply::Unconfirmed;
            }
            let mut bytes = vec![];
            if reply.body.take(65537).read_to_end(&mut bytes).is_err() || bytes.len() > 65536 {
                return Reply::Unconfirmed;
            }
            let Ok(Value::Object(fields)) = serde_json::from_slice(&bytes) else {
                return Reply::Unconfirmed;
            };
            let Some(partial) = fields.get("partialSuccess") else {
                // OTLP/JSON ignores unfamiliar protobuf fields.
                return Reply::Ack(Ack::Delivered {});
            };
            let Some(partial) = partial.as_object() else {
                return Reply::Unconfirmed;
            };
            if partial.get("errorMessage").is_some_and(|m| !m.is_string()) {
                return Reply::Unconfirmed;
            }
            let Some(n) = partial.get("rejectedLogRecords") else {
                return Reply::Ack(Ack::Delivered {});
            };
            match n.as_u64().or_else(|| n.as_str()?.parse().ok()) {
                Some(0) => Reply::Ack(Ack::Delivered {}),
                Some(n) if n <= MAX_RECORDS as u64 => {
                    Reply::Ack(Ack::Partial { rejected: n as u32 })
                }
                _ => Reply::Unconfirmed,
            }
        }
        201..=299 => Reply::Unconfirmed,
        401 | 403 => Reply::Ack(Ack::Unauthorized {}),
        408 | 429 | 502 | 503 | 504 => Reply::Ack(Ack::Retry {
            after_ms: reply
                .headers
                .get("retry-after")
                .and_then(|s| retry_after(s)),
        }),
        _ => Reply::Ack(Ack::Rejected {}),
    }
}

pub(in crate::telemetry) fn accepted_probe(reply: TransportResponse) -> bool {
    matches!(response(reply, true), Reply::Ack(Ack::Delivered {}))
}

impl Worker {
    fn run(&self, rx: Receiver<Pending>) {
        let mut throttle = None;
        while let Ok(first) = rx.recv() {
            if self.cancel.is_cancelled() {
                break;
            }
            let start = Instant::now();
            let mut items = Vec::new();
            let mut size = 0;
            let mut next = first;
            loop {
                let bytes = serde_json::to_vec(&next.record).map_or(MAX_BYTES, |b| b.len());
                if !items.is_empty() && size + bytes > MAX_BYTES - 4096 {
                    self.deliver(&items, &mut throttle);
                    items.clear();
                    size = 0;
                }
                items.push(next);
                size += bytes;
                if self.cancel.is_cancelled()
                    || items.len() == MAX_RECORDS
                    || start.elapsed() >= AGE
                {
                    break;
                }
                match rx.recv_timeout(AGE.saturating_sub(start.elapsed())) {
                    Ok(item) => next = item,
                    Err(_) => break,
                }
            }
            self.deliver(&items, &mut throttle);
        }
        if let Some(m) = &self.module {
            let _ = catch_unwind(AssertUnwindSafe(|| {
                if !self.cancel.is_cancelled() {
                    m.handler.flush_logs(&self.cancel);
                }
                m.handler.shutdown_logs();
            }));
        }
    }

    fn approved(&self, items: &[Pending]) -> bool {
        items.iter().all(|item| item.approved().is_some()) && !self.cancel.is_cancelled()
    }

    fn deliver(&self, items: &[Pending], throttle: &mut Option<(Instant, Duration)>) {
        let count = items.len();
        if !self.approved(items) {
            dropped(
                &self.status,
                count,
                "Access changed. Review workflow permissions.",
            );
            return;
        }
        let batch = LogBatch {
            version: LOGS_VERSION,
            scope: SCOPE.into(),
            destination: self.destination.clone(),
            records: items.iter().map(|item| item.record.clone()).collect(),
        };
        let wire = batch.otlp_json();
        // AnyValue wrappers can make the OTLP message larger than the
        // logical module batch. Split only between whole occurrences.
        if wire.len() > MAX_BYTES {
            if count == 1 {
                dropped(&self.status, count, "Workflow event too large.");
                return;
            }
            let (left, right) = items.split_at(count / 2);
            self.deliver(left, throttle);
            self.deliver(right, throttle);
            return;
        }
        let mut lost = false;
        for attempt in 0..=3 {
            if let Some((start, delay)) = *throttle {
                let remaining = delay.saturating_sub(start.elapsed());
                if remaining > Duration::from_secs(10) {
                    dropped(&self.status, count, "Receiver throttled. Try later.");
                    return;
                }
                if self.cancel.wait_timeout(remaining) {
                    return;
                }
                *throttle = None;
            }
            if !self.approved(items) {
                dropped(
                    &self.status,
                    count,
                    "Access changed. Review workflow permissions.",
                );
                return;
            }
            let reply = catch_unwind(AssertUnwindSafe(|| self.attempt(items, &batch, &wire)))
                .unwrap_or(Reply::Unconfirmed);
            let mut health = lock(&self.status);
            let now = || {
                Some(
                    factory_types::system_time_now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_nanos() as u64,
                )
            };
            match reply {
                Reply::Ack(Ack::Delivered {}) => {
                    health.last_success_ns = now();
                    health.error = None;
                }
                Reply::Ack(Ack::Partial { rejected }) if (1..=count as u32).contains(&rejected) => {
                    if (rejected as usize) < count {
                        health.last_success_ns = now();
                    }
                    if lost {
                        health.uncertain += u64::from(rejected);
                    } else {
                        health.rejected += u64::from(rejected);
                    }
                    health.error = Some("Records rejected. Check the receiver schema.");
                }
                Reply::Ack(ack @ (Ack::Rejected {} | Ack::Unauthorized {})) => {
                    if lost {
                        health.uncertain += count as u64;
                    } else {
                        health.rejected += count as u64;
                    }
                    health.error = Some(if matches!(ack, Ack::Unauthorized {}) {
                        "Access denied. Check credentials and project."
                    } else {
                        "Delivery rejected. Check the destination and signal."
                    });
                }
                Reply::Lost | Reply::Ack(Ack::Retry { .. }) => {
                    let hint = match reply {
                        Reply::Ack(Ack::Retry { after_ms }) => after_ms,
                        _ => {
                            lost = true;
                            None
                        }
                    };
                    let base = 100 << attempt;
                    let delay = hint
                        .unwrap_or(0)
                        .max(base + u64::from(Uuid::new_v4().as_bytes()[0]) % (base / 2));
                    *throttle = Some((Instant::now(), Duration::from_millis(delay)));
                    if attempt < 3 && delay <= 10_000 {
                        health.retries += 1;
                        health.error = Some("Receiver unavailable. Retrying.");
                        continue;
                    }
                    if lost {
                        health.uncertain += count as u64;
                    } else {
                        health.dropped += count as u64;
                    }
                    health.error = Some("Receiver unavailable. Check its address and network.");
                }
                _ => {
                    health.uncertain += count as u64;
                    health.error = Some("Delivery unconfirmed. Check the receiver response.");
                }
            }
            return;
        }
    }

    fn attempt(&self, items: &[Pending], batch: &LogBatch, wire: &str) -> Reply {
        let post;
        let (json, otlp) = if let Some(module) = &self.module {
            if module.ctx.check_active().is_err()
                || !batch.valid(module.signals)
                || module
                    .handler
                    .destination(&module.ctx)
                    .ok()
                    .flatten()
                    .as_ref()
                    != Some(&self.destination)
                || module.ctx.check_active().is_err()
                || !self.approved(items)
            {
                return Reply::Ack(Ack::Rejected {});
            }
            match module.handler.export_logs(&module.ctx, batch, &self.cancel) {
                Ok(Ack::Post { json })
                    if json.len() <= MAX_BYTES && module.ctx.check_active().is_ok() =>
                {
                    let Ok(value) = serde_json::from_str::<Value>(&json) else {
                        return Reply::Ack(Ack::Rejected {});
                    };
                    post = json;
                    (post.as_str(), value.get("resourceLogs").is_some())
                }
                Ok(ack) => return Reply::Ack(ack),
                Err(_) => return Reply::Unconfirmed,
            }
        } else {
            (wire, true)
        };
        if !self.approved(items) {
            return Reply::Ack(Ack::Rejected {});
        }
        match post_json(
            self.transport.as_ref(),
            &self.destination.endpoint,
            self.authorization.as_ref(),
            json.as_bytes(),
            true,
        ) {
            Ok(reply) => response(reply, otlp),
            Err(_) => Reply::Lost,
        }
    }
}
