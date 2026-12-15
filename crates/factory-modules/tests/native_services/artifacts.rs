//! A real SDK executable and an in-process exporter see the same item,
//! cancellation, independent grants and restart behavior.
use super::*;
use factory_module_api::{
    artifact::{
        self, Delivery, Destination, Execution, Exporter, Manifest, Outcome, Reader, Receipt, Role,
    },
    exporter,
};
use factory_modules::{
    artifacts::{Access, Scope},
    telemetry::{Grant, Operation, Outcome as End},
};
use sha2::{Digest, Sha256};
use std::thread;
use uuid::Uuid;

pub(super) const FEATURES: &[&str] = &[artifact::FEATURE, exporter::FEATURE];
const ID: &str = "acme.artifacts";
const SCOPE: SettingsScope = SettingsScope::Global;
const RECEIPT: &str = "confirmed-object-2";
const LATE_SECRET: &str = "resolved-at-dispatch";

pub(super) struct Probe;

struct Events(mpsc::Sender<String>);
impl NotificationSink for Events {
    fn show(&self, _: &ModuleId, notification: &Notification) {
        let _ = self.0.send(notification.dedupe_key.clone());
    }
}
fn signal(ctx: &ModuleContext, key: &str) {
    let _ = ctx.notifications().clear(key);
    let _ = ctx
        .notifications()
        .notify(Notification::new(key, "Artifact probe", key));
}

impl Module for Probe {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static(ID), "Archive probe", "1")
            .with_capability(Capability::ArtifactExport)
            .with_capability(Capability::Secrets)
            .with_capability(Capability::Settings)
            .with_capability(Capability::Notifications)
            .with_capability(Capability::network(["example.test"]))
            .with_artifact_exporter(artifact::Contribution {
                version: 1,
                contents: true,
            })
            .with_exporter(exporter::Contribution {
                version: 1,
                traces: true,
                metrics: false,
                links: false,
            })
    }

    fn artifact_exporter(&self) -> Option<Arc<dyn Exporter>> {
        Some(Arc::new(Archive::default()))
    }

    fn exporter(&self) -> Option<Arc<dyn exporter::Exporter>> {
        Some(Arc::new(Self))
    }
}

impl exporter::Exporter for Probe {
    fn destination(&self, _: &ModuleContext) -> Result<Option<exporter::Destination>, ModuleError> {
        Ok(Some(exporter::Destination {
            endpoint: "https://example.test/traces".into(),
            project: "traces".into(),
        }))
    }

    fn export(
        &self,
        ctx: &ModuleContext,
        batch: &exporter::Batch,
        _: &CancelToken,
    ) -> exporter::Ack {
        let json = serde_json::to_string(batch).unwrap();
        assert!(
            !json.contains(RECEIPT)
                && !json.contains("version_id")
                && !json.contains("artifact_read")
        );
        let factory_module_api::telemetry::Record::Trace(span) = &batch.records[0] else {
            panic!()
        };
        let mut values = ctx.settings().load(SCOPE).unwrap();
        values.insert("span".into(), json!(span.fields.step_execution_id));
        ctx.settings().save(SCOPE, &values).unwrap();
        signal(ctx, "span");
        exporter::Ack::Delivered {}
    }
}

#[derive(Default)]
struct Archive(Mutex<Option<Arc<dyn Reader>>>);

impl Exporter for Archive {
    fn destination(&self, ctx: &ModuleContext) -> Result<Option<Destination>, ModuleError> {
        let values = ctx.settings().load(SCOPE)?;
        let mode = values.get("mode").and_then(|v| v.as_str());
        if mode == Some("discover") {
            ctx.secrets()
                .set("token", "Test", &SecretString::new(LATE_SECRET))?;
        }
        Ok(Some(Destination {
            id: values
                .get("destination")
                .and_then(|v| v.as_str())
                .unwrap_or("first")
                .into(),
            label: if mode == Some("label") {
                "Renamed"
            } else {
                "Test archive"
            }
            .into(),
            endpoint: Some(
                if mode == Some("endpoint") {
                    "https://example.test/elsewhere"
                } else {
                    "https://example.test/archive"
                }
                .into(),
            ),
        }))
    }

    fn restore(
        &self,
        ctx: &ModuleContext,
        delivery: &Delivery,
        receipt: &Receipt,
    ) -> Result<(), ModuleError> {
        assert_eq!(receipt.0, RECEIPT);
        let mut values = ctx.settings().load(SCOPE)?;
        values.insert("restored".into(), json!(delivery.delivery_id));
        ctx.settings().save(SCOPE, &values)?;
        Ok(())
    }

    fn export(
        &self,
        ctx: &ModuleContext,
        delivery: &Delivery,
        reader: Option<Arc<dyn Reader>>,
        cancel: &CancelToken,
    ) -> Outcome {
        if let Some(old) = self.0.lock().unwrap().take() {
            assert!(matches!(old.next_chunk(), Err(ModuleError::Cancelled)));
        }
        let mut values = ctx.settings().load(SCOPE).unwrap();
        let mode = values["mode"].as_str().unwrap().to_owned();
        assert!(ctx.storage().data_dir().is_err());
        assert!(ctx.workspace().active_run().is_err());
        assert!(delivery.manifest.media_type.is_none());
        assert_eq!(reader.is_none(), mode == "inventory");
        if let Some(reader) = reader {
            *self.0.lock().unwrap() = Some(reader.clone());
            let mut hash = Sha256::new();
            let mut count = 0;
            loop {
                let chunk = reader.next_chunk().unwrap();
                if chunk.is_empty() {
                    break;
                }
                assert!(chunk.len() <= artifact::CHUNK_BYTES);
                count += chunk.len();
                if mode == "block" {
                    signal(ctx, "blocked");
                    assert!(cancel.wait_timeout(WAIT));
                    assert!(reader.next_chunk().is_err());
                    signal(ctx, "closed");
                    return Outcome::Confirmed {
                        receipt: Some(Receipt("late".into())),
                    };
                }
                hash.update(chunk);
            }
            assert_eq!(count as u64, delivery.manifest.byte_count);
            assert_eq!(format!("{:x}", hash.finalize()), delivery.manifest.sha256);
        }
        values.insert("delivery".into(), json!(delivery));
        ctx.settings().save(SCOPE, &values).unwrap();
        match mode.as_str() {
            "inventory" => Outcome::Confirmed { receipt: None },
            "confirm" => Outcome::Confirmed {
                receipt: Some(Receipt(RECEIPT.into())),
            },
            "credential" => Outcome::Confirmed {
                receipt: Some(Receipt(OWNED.into())),
            },
            "retryable" => Outcome::Retryable {},
            "partial" => Outcome::Partial {},
            "rejected" => Outcome::Rejected {},
            "cancelled" => Outcome::Cancelled {},
            "unknown" => Outcome::Unknown {},
            _ => unreachable!(),
        }
    }
}

fn start(root: &Path, remote: bool, settings: Arc<SqliteSettings>) -> Arc<ModuleHost> {
    let config = ModuleHostConfig::new(root)
        .with_settings(settings)
        .with_app_redactor(Arc::new(factory_secrets::SecretRedactor::from_raw_pairs([
            ("test".into(), OWNED.into()),
        ])));
    let host = Arc::new(ModuleHost::start(
        config,
        if remote {
            vec![]
        } else {
            vec![Arc::new(Probe)]
        },
    ));
    if remote {
        if host.review_package(&ModuleId::from_static(ID)).is_err() {
            install(&host, root, "artifacts-peer", &Probe);
        }
        start_peer(&host);
    } else {
        host.set_module_enabled(ID, true).unwrap();
    }
    host
}

fn exercise(remote: bool) {
    let root = tempfile::tempdir().unwrap();
    rusqlite::Connection::open(root.path().join("profile.db"))
        .unwrap()
        .execute_batch(
            "CREATE TABLE projects(id INTEGER PRIMARY KEY); INSERT INTO projects VALUES(1);",
        )
        .unwrap();
    let open = || Arc::new(SqliteSettings::open(root.path().join("profile.db")).unwrap());
    let settings = open();
    let host = start(root.path(), remote, settings.clone());
    let offer = host.artifact_offer(ID).unwrap().unwrap();
    let id = ModuleId::from_static(ID);
    let read = || settings.load(&id, SCOPE).unwrap();
    let mode = |value: &str| {
        settings
            .save(
                &id,
                SCOPE,
                &SettingsMap::from([("mode".into(), json!(value))]),
            )
            .unwrap()
    };
    let (send, events) = mpsc::channel();
    host.set_notification_sink(Some(Arc::new(Events(send))));
    let wait = |key: &str| assert_eq!(events.recv_timeout(WAIT).unwrap(), key);
    let cancel = CancelToken::new();
    let bytes = vec![0x85; artifact::MAX_BYTES as usize];
    let mut manifest = Manifest {
        version_id: Uuid::new_v4().to_string(),
        byte_count: bytes.len() as u64,
        sha256: format!("{:x}", Sha256::digest(&bytes)),
        media_type: Some("text/plain".into()),
        schema_version: Some(1),
        executions: vec![],
    };
    let inventory = Access {
        inventory: true,
        ..Access::default()
    };
    let access = Access {
        contents: true,
        ..inventory
    };
    let approve = |access, item: &Manifest| {
        host.approve_artifact(&offer, access, Uuid::new_v4().to_string(), item.clone())
    };
    assert!(!host.telemetry.enabled());
    assert!(approve(Access::default(), &manifest).is_err());
    let mut too_large = manifest.clone();
    too_large.byte_count += 1;
    assert!(approve(access, &too_large).is_err());
    let metadata = approve(inventory, &manifest).unwrap();
    mode("inventory");
    assert_eq!(
        host.deliver_artifact(&metadata, Some(bytes.clone()), &cancel),
        Outcome::Rejected {}
    );
    assert!(!read().contains_key("delivery"));
    assert_eq!(
        host.deliver_artifact(&metadata, None, &cancel),
        Outcome::Confirmed { receipt: None }
    );
    assert!(host.restore_artifact_receipt(&metadata).is_err());

    let approved = approve(access, &manifest).unwrap();
    mode("confirm");
    assert_eq!(
        host.deliver_artifact(&approved, Some(vec![0x86; bytes.len()]), &cancel),
        Outcome::Rejected {}
    );
    assert_eq!(
        host.deliver_artifact(&approved, Some(bytes.clone()), &cancel),
        Outcome::Confirmed { receipt: None }
    );
    assert_eq!(read()["delivery"], json!(approved.delivery()));
    assert!(!host.telemetry.enabled());
    assert!(!serde_json::to_string(&read()).unwrap().contains(RECEIPT));

    // A human-readable label is not an identity. Require fresh approval
    // for either edit, but never forward the receipt to another endpoint.
    for (edit, expected) in [("label", true), ("endpoint", false)] {
        mode(edit);
        assert!(host.restore_artifact_receipt(&approved).is_err());
        let updated = host.artifact_offer(ID).unwrap().unwrap();
        let renewed = host
            .approve_artifact(
                &updated,
                access,
                Uuid::new_v4().to_string(),
                manifest.clone(),
            )
            .unwrap();
        assert_eq!(host.restore_artifact_receipt(&renewed).unwrap(), expected);
    }
    mode("confirm");
    // The final destination lookup can load a previously unknown credential.
    // Do not even start delivery if it straddles two binary chunks.
    let mut binary = vec![0xff; artifact::CHUNK_BYTES - 5];
    binary.extend_from_slice(LATE_SECRET.as_bytes());
    let confidential = approve(
        access,
        &Manifest {
            version_id: Uuid::new_v4().to_string(),
            byte_count: binary.len() as u64,
            sha256: format!("{:x}", Sha256::digest(&binary)),
            ..manifest.clone()
        },
    )
    .unwrap();
    mode("discover");
    assert_eq!(
        host.deliver_artifact(&confidential, Some(binary), &cancel),
        Outcome::Rejected {}
    );
    assert!(!read().contains_key("delivery"));

    // A trace grant cannot create file access. File access alone cannot
    // request the correlation fields, even for a dual-purpose recipient.
    let mut linked = manifest.clone();
    linked.executions.push(Execution {
        role: Role::Producer,
        run_id: host.telemetry.opaque("run", "private"),
        step_execution_id: host.telemetry.step_execution_id("attempt"),
    });
    let both = Access {
        executions: true,
        ..access
    };
    assert!(approve(both, &linked).is_err());
    let traces = host.exporter_offer(ID).unwrap().unwrap();
    host.approve_exporter(
        &traces,
        Grant {
            traces: true,
            ..Grant::default()
        },
    )
    .unwrap();
    mode("confirm");
    let root_span = host.telemetry.start(Operation::Run);
    let mut step = root_span.child(Operation::Step);
    step.bind_step_attempt("attempt");
    step.finish(End::Success);
    wait("span");
    assert!(!read().contains_key("delivery"));
    assert!(approve(Access::default(), &manifest).is_err());
    let joint = approve(both, &linked).unwrap();
    assert_eq!(
        read()["span"],
        json!(joint.delivery().manifest.executions[0].step_execution_id)
    );
    assert!(host.restore_artifact_receipt(&joint).unwrap());
    host.telemetry.remove(ID);
    assert!(host.restore_artifact_receipt(&joint).is_err());
    root_span.suspend();

    // A stale reader must fail on the next invocation. Test every status
    // with a small, different version and reject synthetic credentials.
    manifest.version_id = Uuid::new_v4().to_string();
    manifest.byte_count = 1;
    manifest.sha256 = format!("{:x}", Sha256::digest([3]));
    for (name, expected) in [
        ("partial", Outcome::Partial {}),
        ("retryable", Outcome::Retryable {}),
        ("unknown", Outcome::Unknown {}),
        ("cancelled", Outcome::Cancelled {}),
        ("rejected", Outcome::Rejected {}),
        ("credential", Outcome::Unknown {}),
    ] {
        mode(name);
        let item = approve(access, &manifest).unwrap();
        assert_eq!(
            host.deliver_artifact(&item, Some(vec![3]), &cancel),
            expected
        );
        assert!(read().contains_key("delivery"));
        assert!(!host.restore_artifact_receipt(&item).unwrap());
    }
    settings
        .save(
            &id,
            SCOPE,
            &SettingsMap::from([("destination".into(), json!("second"))]),
        )
        .unwrap();
    assert_eq!(
        host.deliver_artifact(&approved, Some(bytes.clone()), &cancel),
        Outcome::Rejected {}
    );
    let other = host.artifact_offer(ID).unwrap().unwrap();
    let other = host
        .approve_artifact(
            &other,
            access,
            Uuid::new_v4().to_string(),
            approved.delivery().manifest.clone(),
        )
        .unwrap();
    assert!(!host.restore_artifact_receipt(&other).unwrap());
    for action in ["trace", "revoke", "cancel", "disable"] {
        mode("block");
        let linked = action == "trace";
        if linked {
            host.approve_exporter(
                &traces,
                Grant {
                    traces: true,
                    ..Grant::default()
                },
            )
            .unwrap();
        }
        let review = host.review_artifacts(1, ID).unwrap();
        let policy = Scope {
            text: true,
            contents: true,
            automatic: true,
            executions: linked,
            ..Scope::default()
        };
        host.set_artifact_access(&review, Some(policy)).unwrap();
        let approved = host.review_artifacts(1, ID).unwrap();
        let mut current = manifest.clone();
        if linked {
            current
                .executions
                .clone_from(&joint.delivery().manifest.executions);
        }
        let item = approve(policy.access(), &current).unwrap();
        let _revocation = host
            .bind_artifact_approval(approved.approved.as_ref().unwrap(), &item)
            .unwrap();
        let stop = CancelToken::new();
        thread::scope(|scope| {
            let worker = scope.spawn(|| host.deliver_artifact(&item, Some(vec![3]), &stop));
            wait("blocked");
            match action {
                "trace" => host.telemetry.remove(ID),
                "revoke" => host.set_artifact_access(&approved, None).unwrap(),
                "cancel" => stop.cancel(),
                _ if remote => host.set_package_enabled(&id, false).unwrap(),
                _ => host.set_module_enabled(ID, false).unwrap(),
            }
            assert_eq!(worker.join().unwrap(), Outcome::Cancelled {});
            assert_eq!(
                host.automatic_artifact_grants(1, "text/plain").len(),
                usize::from(action == "cancel")
            );
            if action != "disable" {
                wait("closed");
            }
        });
    }
    assert!(host.restore_artifact_receipt(&approved).is_err());
    if remote {
        host.set_package_enabled(&id, true).unwrap();
    }
    host.shutdown();
    let settings = open();
    let host = start(root.path(), remote, settings.clone());
    assert!(host.restore_artifact_receipt(&approved).is_err());
    let fresh = host
        .approve_artifact(
            &offer,
            access,
            Uuid::new_v4().to_string(),
            approved.delivery().manifest.clone(),
        )
        .unwrap();
    assert!(host.restore_artifact_receipt(&fresh).unwrap());
    assert_eq!(
        settings.load(&id, SCOPE).unwrap()["restored"],
        json!(approved.delivery().delivery_id)
    );
    fresh.revoke();
    assert!(host.restore_artifact_receipt(&fresh).is_err());
    let grant = host.review_artifacts(1, ID).unwrap().approved.unwrap();
    assert_eq!(host.granted_artifact_offer(&grant).unwrap(), offer);
    if remote {
        host.uninstall_package(&id).unwrap();
        assert!(host.granted_artifact_offer(&grant).is_err());
        assert!(!host.review_artifacts(1, ID).unwrap().has_grant());
        install(&host, root.path(), "artifacts-peer", &Probe);
        start_peer(&host);
        assert_eq!(host.artifact_offer(ID).unwrap(), Some(offer));
        assert!(host.automatic_artifact_grants(1, "text/plain").is_empty());
    }
    host.shutdown();
}

pub(super) fn parity() {
    exercise(false);
    exercise(true);
}
