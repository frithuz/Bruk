//! Run one provider through both registration paths, including actual
//! disconnect and reapproval on the native side.
use super::*;
use factory_module_api::secret_provider::*;
use std::{io::Write, sync::OnceLock, time::Instant};

const ID: &str = "acme.secret-test";
const QUERY: &str = "private-query";
const REFERENCE: &str = "opaque-field";
pub(super) const FEATURES: &[&str] = &[factory_module_protocol::provider::FEATURE];

#[derive(Default, Clone)]
pub(super) struct Probe(Arc<OnceLock<(PathBuf, ModuleContext)>>);

struct Started(mpsc::Sender<()>);
impl NotificationSink for Started {
    fn show(&self, _: &ModuleId, _: &Notification) {
        self.0.send(()).unwrap();
    }
}

impl Module for Probe {
    fn manifest(&self) -> ModuleManifest {
        use Operation::*;
        ModuleManifest::new(ModuleId::from_static(ID), "Probe", "1")
            .with_capability(Capability::Storage)
            .with_capability(Capability::Notifications)
            .with_secret_provider(ProviderDescriptor::new(
                [Stores, Read, Find, Create, Replace, Delete, Status],
                true,
            ))
    }
    fn init(&self, ctx: &ModuleContext) -> Result<(), ModuleError> {
        let _ = self
            .0
            .set((ctx.storage().data_dir()?.join("calls"), ctx.clone()));
        Ok(())
    }
    fn secret_provider(&self) -> Option<Arc<dyn SecretProvider>> {
        Some(Arc::new(self.clone()))
    }
}
impl Probe {
    fn record(&self, method: &str) {
        let mut out = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.0.get().unwrap().0)
            .unwrap();
        writeln!(out, "{method}").unwrap();
    }
    fn candidate() -> Candidate {
        Candidate {
            reference: REFERENCE.into(),
            item_id: Some("parent".into()),
            label: "Service".into(),
            field: Some("Token".into()),
        }
    }
}
impl SecretProvider for Probe {
    fn stores(&self, ctx: &ProviderContext) -> Result<Vec<Store>, ProviderError> {
        assert_eq!(ctx.interaction, Interaction::NonInteractive);
        Ok(vec![
            Store {
                id: "personal".into(),
                label: "Vault".into(),
                operations: self
                    .manifest()
                    .contributions
                    .secret_provider
                    .unwrap()
                    .operations,
                search: false,
                error: None,
            },
            Store {
                id: "work".into(),
                label: "Vault".into(),
                operations: [Operation::Read, Operation::Find].into(),
                search: false,
                error: None,
            },
        ])
    }
    fn find(
        &self,
        _: &ProviderContext,
        _: &str,
        req: &FindRequest,
    ) -> Result<FindPage, ProviderError> {
        self.record("find");
        assert_eq!(req.query, QUERY);
        Ok(FindPage {
            candidates: vec![Self::candidate()],
            next_cursor: None,
        })
    }
    fn read(
        &self,
        ctx: &ProviderContext,
        _: &str,
        req: &[ReadRequest],
    ) -> Result<Vec<ReadResult>, ProviderError> {
        let mut out = Vec::new();
        for r in req {
            if r.reference == "wait" {
                self.record("waiting");
                self.0
                    .get()
                    .unwrap()
                    .1
                    .notifications()
                    .notify(Notification::new("read", "Waiting", "Ready to withdraw"))
                    .unwrap();
                ctx.cancel.wait_timeout(WAIT);
            }
            let id = if r.reference == "malformed" {
                PICKED.into()
            } else {
                r.id.clone()
            };
            out.push(ReadResult {
                id,
                result: match r.reference.as_str() {
                    "missing" => Err(ProviderError::Missing),
                    _ => Ok("dev".into()),
                },
            });
        }
        Ok(out)
    }
    fn create(
        &self,
        _: &ProviderContext,
        _: &str,
        req: &CreateRequest,
    ) -> Result<Candidate, ProviderError> {
        self.record("create");
        assert_eq!(req.value.expose(), OWNED);
        Ok(Self::candidate())
    }
    fn replace(
        &self,
        _: &ProviderContext,
        _: &str,
        _: &ReplaceRequest,
    ) -> Result<(), ProviderError> {
        self.record("replace");
        Ok(())
    }
    fn delete(
        &self,
        _: &ProviderContext,
        _: &str,
        req: &DeleteRequest,
    ) -> Result<(), ProviderError> {
        assert_eq!(req.item_id, "parent");
        self.record("delete");
        Ok(())
    }
    fn status(
        &self,
        _: &ProviderContext,
        _: &str,
        req: &StatusRequest,
    ) -> Result<MutationStatus, ProviderError> {
        self.record("status");
        assert_eq!(req.operation_id, "new");
        Ok(MutationStatus::Created(Self::candidate()))
    }
}
fn context() -> ProviderContext {
    ProviderContext::new(CancelToken::new(), Instant::now() + WAIT)
}
fn read(id: &str, reference: &str) -> ReadRequest {
    ReadRequest {
        id: id.into(),
        reference: reference.into(),
    }
}

pub(super) fn parity() {
    let _ = log::set_logger(&LOGS);
    log::set_max_level(log::LevelFilter::Trace);
    for remote in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let db = Arc::new(SqliteSettings::open_in_memory().unwrap());
        let host = Arc::new(ModuleHost::start_with_keychain(
            ModuleHostConfig::new(root).with_settings(db.clone()),
            if remote {
                vec![]
            } else {
                vec![Arc::new(Probe::default())]
            },
        ));
        let registry = host.secret_providers();
        let id = ModuleId::from_static(ID);
        if remote {
            assert!(registry.provider(ID).is_none());
            install(&host, root, "vault-peer", &Probe::default());
            start_peer(&host);
        }
        let provider = registry.provider(ID).unwrap();
        let path = root.join(ID).join("data/calls");
        let calls = || fs::read_to_string(&path).unwrap_or_default();
        assert_eq!(provider.stores(&context()).unwrap().len(), 2);
        let write = CreateRequest {
            operation_id: "new".into(),
            item_key: "one".into(),
            label: "Service".into(),
            value: OWNED.into(),
        };
        assert!(provider.create(&context(), "other", &write).is_err());
        assert!(provider.create(&context(), "work", &write).is_err());
        if remote {
            let state = db.external_state(&id).unwrap();
            db.save_external_state(&id, None).unwrap();
            assert!(provider.create(&context(), "personal", &write).is_err());
            db.save_external_state(&id, state.as_ref()).unwrap();
        }
        assert!(calls().is_empty());
        let hit = provider
            .find(
                &context(),
                "work",
                &FindRequest {
                    query: QUERY.into(),
                    exact: true,
                    cursor: None,
                },
            )
            .unwrap();
        assert_eq!(hit.candidates, [Probe::candidate()]);
        let batch = provider
            .read(
                &context(),
                "work",
                &[read("1", REFERENCE), read("2", "missing")],
            )
            .unwrap();
        assert_eq!(batch[0].result.as_ref().unwrap().expose(), "dev");
        assert_eq!(batch[1].result, Err(ProviderError::Missing));
        let err = provider
            .read(&context(), "work", &[read("1", "malformed")])
            .unwrap_err();
        assert_redacted(&format!("{err:?} {err}"));
        let dest = "personal";
        assert_eq!(
            provider.create(&context(), dest, &write).unwrap(),
            Probe::candidate()
        );
        let status = StatusRequest {
            operation_id: "new".into(),
            kind: MutationKind::Create,
        };
        assert_eq!(
            provider.status(&context(), dest, &status).unwrap(),
            MutationStatus::Created(Probe::candidate())
        );
        provider
            .replace(
                &context(),
                dest,
                &ReplaceRequest {
                    operation_id: "update".into(),
                    reference: REFERENCE.into(),
                    value: "dev".into(),
                },
            )
            .unwrap();
        provider
            .delete(
                &context(),
                dest,
                &DeleteRequest {
                    operation_id: "remove".into(),
                    item_id: "parent".into(),
                },
            )
            .unwrap();
        assert_eq!(calls(), "find\ncreate\nstatus\nreplace\ndelete\n");
        let (started, reading) = mpsc::channel();
        host.set_notification_sink(Some(Arc::new(Started(started))));
        let worker = provider.clone();
        let pending =
            std::thread::spawn(move || worker.read(&context(), dest, &[read("3", "wait")]));
        reading.recv_timeout(WAIT).unwrap();
        if remote {
            host.set_package_enabled(&id, false).unwrap();
        } else {
            host.set_module_enabled(ID, false).unwrap();
        }
        assert!(pending.join().unwrap().is_err());
        assert!(registry.provider(ID).is_none());
        if remote {
            host.set_package_enabled(&id, true).unwrap();
            start_peer(&host);
        } else {
            host.set_module_enabled(ID, true).unwrap();
        }
        assert!(provider.stores(&context()).is_err());
        assert_eq!(
            registry
                .provider(ID)
                .unwrap()
                .stores(&context())
                .unwrap()
                .len(),
            2
        );
        assert_eq!(calls(), "find\ncreate\nstatus\nreplace\ndelete\nwaiting\n");
        host.shutdown();
        assert!(registry.providers().is_empty());
    }
    let logs = std::mem::take(&mut *LOGS.0.lock().unwrap()).join("\n");
    assert_redacted(&logs);
    assert!(!logs.contains(QUERY) && !logs.contains(REFERENCE));
}
