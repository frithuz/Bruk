//! Deterministic in-flight read tests. Hold one provider call open while
//! independent authorized callers join, cancel or invalidate the binding.
use super::*;
use crate::MemoryStore;
use secrecy::ExposeSecret;
use std::{sync::mpsc, thread};

const WAIT: Duration = Duration::from_secs(10);

struct Vault {
    calls: AtomicU64,
    epoch: AtomicU64,
    started: mpsc::Sender<()>,
    release: Mutex<mpsc::Receiver<()>>,
}

struct Registry(Arc<Vault>);

impl ProviderRegistry for Registry {
    fn providers(&self) -> Vec<(String, String)> {
        vec![("example.vault".into(), "Vault".into())]
    }

    fn provider(&self, module: &str) -> Option<Arc<dyn SecretProvider>> {
        assert_eq!(module, "example.vault");
        Some(self.0.clone())
    }

    fn generation(&self) -> u64 {
        self.0.epoch.load(Ordering::SeqCst)
    }
}

impl SecretProvider for Vault {
    fn stores(&self, _: &ProviderContext) -> Result<Vec<Store>, ProviderError> {
        Ok(vec![Store {
            id: "work".into(),
            label: "Work".into(),
            operations: [Operation::Read, Operation::Stores].into(),
            search: false,
            error: None,
        }])
    }

    fn read(
        &self,
        _: &ProviderContext,
        store: &str,
        refs: &[ReadRequest],
    ) -> Result<Vec<ReadResult>, ProviderError> {
        assert_eq!(store, "work");
        assert_eq!(refs.len(), 1);
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        if call == 0 {
            self.started.send(()).unwrap();
            self.release.lock().unwrap().recv_timeout(WAIT).unwrap();
        }
        Ok(vec![ReadResult {
            id: refs[0].id.clone(),
            result: match call {
                0 => Ok("dev".into()),
                1 => Err(ProviderError::Locked),
                _ => Ok("new".into()),
            },
        }])
    }
}

struct Read {
    resolver: Arc<SecretResolver>,
    vault: Arc<Vault>,
    release: mpsc::Sender<()>,
    leader: thread::JoinHandle<Result<String, SecretFailure>>,
}

fn pick(
    resolver: &SecretResolver,
    id: &str,
    cancel: &CancellationToken,
) -> Result<String, SecretFailure> {
    resolver
        .resolve_picked(&id.to_owned(), cancel)
        .map(|v| v.unwrap().expose_secret().to_owned())
}

fn blocked() -> Read {
    let (started, called) = mpsc::channel();
    let (release, receiver) = mpsc::channel();
    let vault = Arc::new(Vault {
        calls: AtomicU64::new(0),
        epoch: AtomicU64::new(0),
        started,
        release: Mutex::new(receiver),
    });
    let records = ["one", "two"]
        .into_iter()
        .map(|id| {
            let mut record = tests::make_env_record(
                id,
                id,
                EnvScope::Project(1),
                Exposure::AgentAndSteps,
                SecretState::Ready,
            );
            record.binding = SecretBinding {
                module: "example.vault".into(),
                store: "work".into(),
                reference: "item/password".into(),
                item_id: Some("item".into()),
                store_label: "Work".into(),
                item_label: "Deploy".into(),
                origin: SecretOrigin::Linked,
            };
            record
        })
        .collect();
    let resolver = Arc::new(SecretResolver::new(
        Arc::new(MemoryStore::new()),
        SecretsMetadataSnapshot {
            db_instance_id: "profile".into(),
            records,
            ..Default::default()
        },
    ));
    resolver.set_registry(Arc::new(Registry(vault.clone())));
    let r = resolver.clone();
    let leader = thread::spawn(move || pick(&r, "one", &CancellationToken::new()));
    called.recv_timeout(WAIT).unwrap();
    Read {
        resolver,
        vault,
        release,
        leader,
    }
}

#[test]
fn concurrent_aliases_share_one_read_and_cancellation_is_local() {
    let Read {
        resolver,
        vault,
        release,
        leader,
    } = blocked();
    let join = |cancel: CancellationToken| {
        let r = resolver.clone();
        thread::spawn(move || pick(&r, "two", &cancel))
    };
    let token = CancellationToken::new();
    let stopped = join(token.clone());
    let other = join(CancellationToken::new());
    // Three references belong to the registry and leader. Each additional
    // caller holds a reference and installs its cancellation hook.
    let deadline = Instant::now() + WAIT;
    while resolver
        .single_flight
        .lock()
        .unwrap()
        .values()
        .all(|f| Arc::strong_count(f) < 7)
    {
        assert!(
            Instant::now() < deadline,
            "both callers should join the first read"
        );
        thread::yield_now();
    }
    let mut refreshed = (*resolver.snapshot()).clone();
    refreshed.records[0].last_used_at = Some(123);
    refreshed.settings.preferred_store = Some(("example.vault".into(), "work".into()));
    resolver.update_snapshot(refreshed);
    token.cancel();
    assert!(matches!(
        stopped.join().unwrap(),
        Err(SecretFailure::Cancelled)
    ));
    release.send(()).unwrap();
    assert_eq!(leader.join().unwrap().unwrap(), "dev");
    assert_eq!(other.join().unwrap().unwrap(), "dev");
    assert_eq!(vault.calls.load(Ordering::SeqCst), 1);
    let cancel = CancellationToken::new();
    assert!(pick(&resolver, "two", &cancel).is_err());
    assert_eq!(pick(&resolver, "one", &cancel).unwrap(), "new");
    assert_eq!(vault.calls.load(Ordering::SeqCst), 3);
    let text = resolver.handled_secrets().redact("dev new developer");
    assert!(!text.starts_with("dev "));
    assert!(!text.contains(" new "));
    assert!(text.ends_with("developer"));
}

#[test]
fn stale_results_are_protected_but_never_returned_or_marked_used() {
    for change in [
        "replace", "relink", "delete", "withdraw", "account", "profile",
    ] {
        let Read {
            resolver,
            vault,
            release,
            leader,
        } = blocked();
        let mut snapshot = (*resolver.snapshot()).clone();
        match change {
            "withdraw" => {
                vault.epoch.fetch_add(1, Ordering::SeqCst);
            }
            "account" => resolver.set_registry(Arc::new(Registry(vault))),
            _ => {
                match change {
                    "replace" => snapshot.records[0].revision += 1,
                    "relink" => snapshot.records[0].binding.reference = "another".into(),
                    "delete" => snapshot.records.clear(),
                    "profile" => snapshot.db_instance_id = "other".into(),
                    _ => unreachable!(),
                }
                resolver.update_snapshot(snapshot);
            }
        }
        release.send(()).unwrap();
        assert!(leader.join().unwrap().is_err(), "{change}");
        assert!(resolver.drain_last_used_updates().is_empty(), "{change}");
        assert_ne!(resolver.handled_secrets().redact("dev"), "dev");
    }
}
