//! Delivery references never decide a run's identity. Index only positively
//! acknowledged traces, separately for each profile, destination and grant.
//! The UI reads a snapshot. Disk access and module callbacks stay off the UI.
use super::*;
use crate::ModuleHost;
use factory_module_api::exporter::{Batch, Link};
use std::{collections::VecDeque, fs, path::PathBuf};

const MAX_RECEIPTS: usize = 4096;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Viewer {
    pub module: String,
    pub name: String,
    pub project: String,
    generation: u64,
    fingerprint: String,
    target: Option<Link>,
}
impl Viewer {
    pub fn available(&self) -> bool {
        self.target.is_some()
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
struct Receipt {
    trace: String,
    session: Option<String>,
}

pub(super) struct Receipts {
    path: PathBuf,
    offer: Offer,
    entries: Mutex<VecDeque<Receipt>>,
}

impl Receipts {
    pub(super) fn load(folder: &Path, offer: &Offer, fingerprint: &str) -> Arc<Self> {
        let path = folder.join(format!(".bruk-traces-{fingerprint}.json"));
        let entries = fs::symlink_metadata(&path)
            .ok()
            .filter(|m| m.is_file() && m.len() <= 1024 * 1024)
            .and_then(|_| fs::read(&path).ok())
            .and_then(|data| serde_json::from_slice::<VecDeque<Receipt>>(&data).ok())
            .filter(|rows| rows.len() <= MAX_RECEIPTS)
            .unwrap_or_default();
        Arc::new(Self {
            path,
            offer: offer.clone(),
            entries: Mutex::new(entries),
        })
    }

    pub(super) fn delivered(&self, batch: &Batch) {
        let rows = {
            let mut entries = lock(&self.entries);
            let mut added = false;
            for record in &batch.records {
                let Record::Trace(span) = record else {
                    continue;
                };
                let id = &span.context.trace_id;
                let session = &span.fields.session_id;
                if entries
                    .iter()
                    .rev()
                    .any(|r| &r.trace == id && &r.session == session)
                {
                    continue;
                }
                entries.push_back(Receipt {
                    trace: id.clone(),
                    session: session.clone(),
                });
                if entries.len() > MAX_RECEIPTS {
                    entries.pop_front();
                }
                added = true;
            }
            if !added {
                return;
            }
            entries.clone()
        };
        if self.persist(&rows).is_err() {
            log::warn!(target:"bruk::telemetry","trace.receipts.unavailable");
        }
    }

    fn persist(&self, rows: &VecDeque<Receipt>) -> std::io::Result<()> {
        let dir = self.path.parent().unwrap();
        fs::create_dir_all(dir)?;
        let file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(file.as_file(), rows)?;
        file.persist(&self.path)?;
        Ok(())
    }

    fn find(&self, id: &str, chat: bool) -> Option<Link> {
        let entries = lock(&self.entries);
        let record = entries.iter().rev().find(|r| {
            if chat {
                r.session.as_deref() == Some(id)
            } else {
                r.trace == id
            }
        })?;
        Some(Link {
            destination: self.offer.destination.clone(),
            trace_id: record.trace.clone(),
            session_id: if chat { Some(id.into()) } else { None },
        })
    }
}

impl Telemetry {
    pub fn viewers(&self, id: &str, chat: bool) -> Vec<Viewer> {
        let key = self.opaque(if chat { "chat" } else { "run" }, id);
        let routes = lock(&self.0.routes);
        routes
            .sinks
            .values()
            .filter_map(|s| {
                let Sink::Queue(q) = &s.sink else { return None };
                let receipts = q.receipts.as_ref()?;
                let scope = s.grant.capture.intersect(routes.capture);
                if !(if chat { scope.chats } else { scope.workflows }) {
                    return None;
                }
                Some(Viewer {
                    module: receipts.offer.module.clone(),
                    name: receipts.offer.name.clone(),
                    project: receipts.offer.destination.project.clone(),
                    generation: s.generation,
                    fingerprint: s.fingerprint.clone(),
                    target: receipts.find(&key, chat),
                })
            })
            .collect()
    }

    pub fn current_viewer(&self, viewer: &Viewer) -> bool {
        lock(&self.0.routes)
            .sinks
            .get(&viewer.module)
            .is_some_and(|s| {
                s.generation == viewer.generation && s.fingerprint == viewer.fingerprint
            })
    }
}

impl ModuleHost {
    /// A module may construct a path only at its approved origin. Recheck
    /// enablement and project after the callback as it can block.
    pub fn viewer_url(&self, viewer: &Viewer) -> Option<String> {
        let target = viewer.target.as_ref()?;
        if !self.telemetry.current_viewer(viewer) {
            return None;
        }
        let entry = self.entry(&viewer.module).ok()?;
        let handler = lock(&entry.running).as_ref()?.exporter.clone()?;
        let url = self
            .call("building a trace link", || {
                Ok(handler.link(&entry.ctx, target))
            })
            .ok()??;
        endpoint_host(&url)?;
        let uri = url.parse::<ureq::http::Uri>().ok()?;
        let endpoint = target
            .destination
            .endpoint
            .parse::<ureq::http::Uri>()
            .ok()?;
        if uri.scheme() != endpoint.scheme()
            || uri.authority() != endpoint.authority()
            || !self.telemetry.current_viewer(viewer)
        {
            return None;
        }
        Some(url)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ModuleHostConfig;
    use factory_module_api::{
        CancelToken, Capability, Module, ModuleContext, ModuleError, ModuleId, ModuleManifest,
        exporter::{Ack, Contribution, Destination, Exporter},
    };

    struct ViewerModule(&'static str);

    impl Module for ViewerModule {
        fn manifest(&self) -> ModuleManifest {
            ModuleManifest::new(ModuleId::from_static(self.0), self.0, "1")
                .with_capability(Capability::network(["viewer.test"]))
                .with_exporter(Contribution {
                    version: SCHEMA_VERSION,
                    traces: true,
                    metrics: false,
                    links: true,
                })
        }
        fn exporter(&self) -> Option<Arc<dyn Exporter>> {
            Some(Arc::new(Self(self.0)))
        }
    }
    impl Exporter for ViewerModule {
        fn destination(&self, _: &ModuleContext) -> Result<Option<Destination>, ModuleError> {
            Ok(Some(Destination {
                endpoint: "https://viewer.test/submit".into(),
                project: self.0.into(),
            }))
        }
        fn export(&self, _: &ModuleContext, batch: &Batch, _: &CancelToken) -> Ack {
            if batch
                .records
                .iter()
                .any(|r| matches!(r,Record::Trace(s) if s.outcome==Outcome::Failure))
            {
                Ack::Rejected {}
            } else {
                Ack::Delivered {}
            }
        }
        fn link(&self, _: &ModuleContext, target: &Link) -> Option<String> {
            let base = if self.0 == "test.redirect" {
                "https://viewer.test:8443"
            } else {
                "https://viewer.test"
            };
            Some(format!(
                "{base}/{}/{}",
                self.0,
                target.session_id.as_ref().unwrap_or(&target.trace_id)
            ))
        }
    }

    fn start(folder: &Path) -> ModuleHost {
        let ids = ["test.a", "test.b", "test.redirect"];
        let modules = ids
            .into_iter()
            .map(|id| Arc::new(ViewerModule(id)) as Arc<dyn Module>)
            .collect();
        let host = ModuleHost::start(ModuleHostConfig::new(folder), modules);
        for id in ids {
            host.set_module_enabled(id, true).unwrap();
            let offer = host.exporter_offer(id).unwrap().unwrap();
            host.approve_exporter(
                &offer,
                Grant {
                    traces: true,
                    ..Grant::default()
                },
            )
            .unwrap();
        }
        host
    }

    fn run(t: &Telemetry, id: &str) -> Span {
        let mut span = t.resume(
            SpanContext {
                trace_id: t.opaque("run", id),
                span_id: t.opaque("workflow.root", id)[..16].into(),
            },
            Operation::Run,
            t.now_ns(),
        );
        span.fields().run_id = Some(t.opaque("run", id));
        span
    }

    #[test]
    fn only_acknowledged_targets_survive_restart_and_selection_changes() {
        let home = tempfile::tempdir().unwrap();
        let host = start(home.path());
        let t = &host.telemetry;
        let one = run(t, "one");
        let two = run(t, "two");
        assert!(t.viewers("one", false).iter().all(|v| !v.available()));
        one.child(Operation::Workflow).finish(Outcome::Held);
        one.suspend();
        two.finish(Outcome::Success);
        let mut turn = t.start(Operation::Chat);
        turn.fields().session_id = Some(t.opaque("chat", "chat"));
        turn.finish(Outcome::Success);
        t.shutdown_and_wait_for_tests();
        host.shutdown();
        let host = start(home.path());
        let t = &host.telemetry;
        for (id, chat) in [("one", false), ("two", false), ("chat", true)] {
            let viewers = t.viewers(id, chat);
            let expected = t.opaque(if chat { "chat" } else { "run" }, id);
            assert_eq!(viewers.len(), 3);
            for v in &viewers[..2] {
                assert_eq!(
                    host.viewer_url(v),
                    Some(format!("https://viewer.test/{}/{expected}", v.module))
                );
            }
            assert!(host.viewer_url(&viewers[2]).is_none());
        }
        let held = t.viewers("one", false);
        run(t, "one").finish(Outcome::Success);
        host.set_module_enabled("test.a", false).unwrap();
        assert!(host.viewer_url(&held[0]).is_none());
        assert!(host.viewer_url(&held[1]).is_some());
        assert_eq!(t.viewers("one", false).len(), 2);
        assert!(t.viewers("unknown", false).iter().all(|v| !v.available()));
        host.shutdown();
        let other = tempfile::tempdir().unwrap();
        let other_host = start(other.path());
        assert!(
            other_host
                .telemetry
                .viewers("one", false)
                .iter()
                .all(|v| !v.available())
        );
        assert!(other_host.viewer_url(&held[1]).is_none());
        run(&other_host.telemetry, "refused").finish(Outcome::Failure);
        other_host.telemetry.shutdown_and_wait_for_tests();
        other_host.shutdown();
        let restarted = start(other.path());
        assert!(
            restarted
                .telemetry
                .viewers("refused", false)
                .iter()
                .all(|v| !v.available())
        );
    }
}
