use super::*;
use factory_config::BrukHome;
use factory_module_api::{
    Capability, Module, ModuleContext, ModuleError, ModuleId, ModuleManifest,
    artifact::{Contribution, Delivery, Destination, Exporter, Reader, Receipt},
    secret::SecretString,
    services::{HttpError, HttpRequest, SettingsScope},
};
use factory_modules::{ModuleHostConfig, SettingsBackend, SqliteSettings};
use factory_storage::{JournalStore, ProjectDatabase};
use factory_workflow_runtime::{artifact::Capture, journal::Store};
use factory_workflows::machine::WorkId;
use rusqlite::{Connection, params};
use serde_json::json;
use std::{sync::Mutex, time::Duration};

const FILE: &str = "test.files";
const INVENTORY: &str = "test.inventory";
const TOKEN: &str = "private-credential-238456";
const RUN: &str = "private-run";
const BODY: &[u8] = b"private command --label private-file.txt";
const WAIT: Duration = Duration::from_secs(5);

struct Received {
    module: &'static str,
    payload: Delivery,
    bytes: Option<Vec<u8>>,
}

#[derive(Clone)]
struct Archive {
    id: &'static str,
    sent: mpsc::Sender<Received>,
    endpoint: Arc<Mutex<String>>,
    token: &'static str,
    replies: Arc<Mutex<std::collections::VecDeque<Outcome>>>,
    block: Arc<Mutex<Option<mpsc::Sender<bool>>>>,
}

impl Module for Archive {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static(self.id), "Archive", "1")
            .with_capability(Capability::network(["example.test"]))
            .with_capability(Capability::Settings)
            .with_capability(Capability::Secrets)
            .with_capability(Capability::ArtifactExport)
            .with_artifact_exporter(Contribution {
                version: 1,
                contents: true,
            })
    }

    fn artifact_exporter(&self) -> Option<Arc<dyn Exporter>> {
        Some(Arc::new(self.clone()))
    }
}

impl Exporter for Archive {
    fn destination(&self, ctx: &ModuleContext) -> Result<Option<Destination>, ModuleError> {
        ctx.secrets()
            .set("key", "Test key", &SecretString::from(self.token))?;
        Ok(Some(Destination {
            id: "sample".into(),
            label: "Test".into(),
            endpoint: Some(self.endpoint.lock().unwrap().clone()),
        }))
    }

    fn export(
        &self,
        ctx: &ModuleContext,
        item: &Delivery,
        reader: Option<Arc<dyn Reader>>,
        cancel: &CancelToken,
    ) -> Outcome {
        assert_eq!(
            ctx.secrets().get("key").unwrap().unwrap().expose(),
            self.token
        );
        ctx.log().warn("private", "private-file.txt");
        let endpoint = item.destination.endpoint.as_ref().unwrap();
        for url in [
            format!("{endpoint}-other/object"),
            format!("{endpoint}/../elsewhere"),
            format!("{endpoint}/%2e%2e/elsewhere"),
            "https://example.test:444/elsewhere".into(),
        ] {
            assert!(matches!(
                ctx.http().send(HttpRequest::post(url), cancel),
                Err(HttpError::Denied { .. })
            ));
        }
        let receipt = reader.is_some().then(|| Receipt("object-123".into()));
        let bytes = reader.as_ref().map(|reader| reader.next_chunk().unwrap());
        self.sent
            .send(Received {
                module: self.id,
                payload: item.clone(),
                bytes,
            })
            .unwrap();
        if self.id == FILE {
            if let Some(stopped) = self.block.lock().unwrap().take() {
                let closed = cancel.wait_timeout(WAIT)
                    && reader.is_some_and(|reader| reader.next_chunk().is_err());
                let _ = stopped.send(closed);
                return Outcome::Cancelled {};
            }
            if let Some(reply) = self.replies.lock().unwrap().pop_front() {
                return reply;
            }
        }
        Outcome::Confirmed { receipt }
    }
}

struct Fixture {
    _home: tempfile::TempDir,
    db: Database,
    sql: Connection,
    host: Arc<ModuleHost>,
    endpoint: Arc<Mutex<String>>,
    events: mpsc::Receiver<Received>,
    slot: ModuleHostSlot,
    archive: Archive,
}

impl Fixture {
    fn new() -> Self {
        Self::open(tempfile::tempdir().unwrap(), TOKEN)
    }

    fn open(home: tempfile::TempDir, token: &'static str) -> Self {
        let path = home.path().join("bruk.db");
        let db = ProjectDatabase::open(&path).unwrap();
        for name in ["private-project", "other"] {
            let repo = home.path().join(name);
            if !repo.exists() {
                std::fs::create_dir(&repo).unwrap();
                db.register_project(name, repo, "main", "").unwrap();
            }
        }
        let sql = Connection::open(&path).unwrap();
        let db = Arc::new(Mutex::new(db));
        let settings = Arc::new(SqliteSettings::open(&path).unwrap());
        // A workflow or a module can set its own settings. These forged
        // fields cannot stand in for a host approval.
        settings
            .save(
                &ModuleId::from_static(FILE),
                SettingsScope::Project(1),
                &[
                    ("automatic".to_owned(), json!(true)),
                    ("contents".to_owned(), json!(true)),
                ]
                .into(),
            )
            .unwrap();
        let config = ModuleHostConfig::for_home(&BrukHome::at(home.path()))
            .unwrap()
            .with_settings(settings);
        let (sent, events) = mpsc::channel();
        let endpoint = Arc::new(Mutex::new("https://example.test/files".to_owned()));
        let archive = Archive {
            id: FILE,
            sent,
            endpoint: endpoint.clone(),
            token,
            replies: Arc::default(),
            block: Arc::default(),
        };
        let inventory = Archive {
            id: INVENTORY,
            endpoint: Arc::new(Mutex::new("https://example.test/index".into())),
            ..archive.clone()
        };
        let host = Arc::new(ModuleHost::start(
            config,
            vec![Arc::new(archive.clone()), Arc::new(inventory)],
        ));
        for id in [FILE, INVENTORY] {
            host.set_module_enabled(id, true).unwrap();
        }
        let slot = ModuleHostSlot::new();
        let start = slot.begin_start();
        watch(&db, slot.clone(), start, &host);
        slot.started(start, host.clone());
        Self {
            _home: home,
            db,
            sql,
            host,
            endpoint,
            events,
            archive,
            slot,
        }
    }

    fn capture(&self, project: u64, attempt: &str, media: &str, bytes: &[u8]) -> String {
        let work = WorkId {
            run_id: RUN.into(),
            path: "private/step".parse().unwrap(),
            runtime_id: "private-runtime".into(),
            attempt: attempt.into(),
        };
        self.sql.execute(
            "INSERT OR IGNORE INTO workflow_artifact_attempts(project_id,run_id,invocation,attempt,issued,details)
             VALUES(?1,?2,?3,?4,1,'{}')",
            params![project as i64, RUN,work.path.to_string(),attempt],
        ).unwrap();
        JournalStore::new(self.db.clone(), project)
            .capture_artifact(Capture {
                work: &work,
                name: "private-file.txt",
                media_type: media,
                schema_version: Some(13),
                sensitive: false,
                bytes,
                revision: Some("private-revision"),
                snapshot_sha256: None,
            })
            .unwrap()
    }

    fn approve(&self, module: &str, scope: Scope) -> Grant {
        let review = self.host.review_artifacts(1, module).unwrap();
        self.host.set_artifact_access(&review, Some(scope)).unwrap();
        self.host
            .review_artifacts(1, module)
            .unwrap()
            .approved
            .unwrap()
    }

    fn next(&self, module: &str, version: &str) -> Received {
        let event = self.events.recv_timeout(WAIT).unwrap();
        assert_eq!(event.module, module);
        assert_eq!(event.payload.manifest.version_id, version);
        let sent = serde_json::to_string(&event.payload).unwrap();
        for excluded in [
            "private",
            "--label",
            "workflows",
            "machine",
            "credentials",
            "run_id",
            "command",
        ] {
            assert!(!sent.contains(excluded));
        }
        event
    }
}

#[test]
fn fresh_captures_apply_independent_file_and_inventory_grants() {
    let f = Fixture::new();
    let old = f.capture(1, "before", "text/plain", BODY);
    assert!(!f.host.review_artifacts(1, FILE).unwrap().has_grant());
    let files = f.approve(
        FILE,
        Scope {
            automatic: true,
            text: true,
            contents: true,
            format: true,
            ..Scope::default()
        },
    );
    f.approve(
        INVENTORY,
        Scope {
            automatic: true,
            text: true,
            json: true,
            ..Scope::default()
        },
    );
    assert!(!f.host.telemetry.enabled());
    assert!(f.host.automatic_artifact_grants(2, "text/plain").is_empty());
    f.capture(2, "parallel", "text/plain", BODY);
    assert_eq!(f.capture(1, "before", "text/plain", BODY), old);
    let new = f.capture(1, "after", "text/plain", BODY);
    let file = f.next(FILE, &new);
    assert_eq!(file.bytes.as_deref(), Some(BODY));
    assert_eq!(
        file.payload.manifest.media_type.as_deref(),
        Some("text/plain")
    );
    assert_eq!(file.payload.manifest.schema_version, Some(13));
    let inventory = f.next(INVENTORY, &new);
    assert!(inventory.bytes.is_none());
    let payload = serde_json::to_value(inventory.payload.manifest).unwrap();
    assert_eq!(payload.as_object().unwrap().len(), 3);
    assert!(payload["byte_count"].is_number() && payload["sha256"].is_string());
    let secret = f.capture(1, "credential", "text/private-file.txt", TOKEN.as_bytes());
    assert!(f.next(INVENTORY, &secret).bytes.is_none());
    let custom = f.capture(1, "custom", "text/private-file.txt", BODY);
    assert!(f.next(FILE, &custom).payload.manifest.media_type.is_none());
    assert!(f.next(INVENTORY, &custom).bytes.is_none());
    let json = f.capture(1, "json", "application/json", b"{}");
    assert!(f.next(INVENTORY, &json).bytes.is_none());
    let selected = Candidate {
        grant: files,
        run: RUN.into(),
        version: old.clone(),
    };
    let job = selected.admit(f.db.clone(), &f.host, false).unwrap();
    assert_eq!(job.enqueue(), Ok("Delivery queued."));
    f.next(FILE, &old);
    let saved: String = f
        .sql
        .query_row(
            "SELECT group_concat(scope || delivery || receipt) FROM module_artifact_receipts",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(saved.contains("object-123") && !saved.contains("private"));
    assert!(!f.host.telemetry.enabled());
}

#[test]
fn captures_while_disabled_stay_local_and_a_stale_review_cannot_expand_access() {
    let f = Fixture::new();
    let policy = Scope {
        text: true,
        automatic: true,
        ..Scope::default()
    };
    f.approve(FILE, policy);
    let stale = f.host.review_artifacts(1, FILE).unwrap();
    f.host.set_module_enabled(FILE, false).unwrap();
    assert!(f.host.automatic_artifact_grants(1, "text/plain").is_empty());
    f.capture(1, "disabled", "text/plain", BODY);
    f.host.set_module_enabled(FILE, true).unwrap();
    let expanded = Scope {
        contents: true,
        ..policy
    };
    assert!(f.host.set_artifact_access(&stale, Some(expanded)).is_err());
    let version = f.capture(1, "enabled", "text/plain", BODY);
    assert!(f.next(FILE, &version).bytes.is_none());
    f.host.set_module_enabled(FILE, false).unwrap();
    let off = f.host.review_artifacts(1, FILE).unwrap();
    assert!(off.has_grant() && off.approved.is_none());
    f.host.set_artifact_access(&off, None).unwrap();
    f.host.set_module_enabled(FILE, true).unwrap();
    assert!(f.host.automatic_artifact_grants(1, "text/plain").is_empty());
}

#[test]
fn copied_or_edited_grants_never_authorize_an_archive() {
    let original = Fixture::new();
    let other = Fixture::new();
    let grant = original.approve(
        FILE,
        Scope {
            text: true,
            ..Scope::default()
        },
    );
    let raw: String = original
        .sql
        .query_row(
            "SELECT approval FROM module_artifact_grants WHERE module_id=?1",
            [FILE],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!raw.contains("private") && !raw.contains("example.test"));
    other
        .sql
        .execute(
            "INSERT INTO module_artifact_grants VALUES(1,?1,?2)",
            params![FILE, raw],
        )
        .unwrap();
    assert!(other.host.granted_artifact_offer(&grant).is_err());
    original
        .sql
        .execute(
            "UPDATE module_artifact_grants SET approval=?1",
            [raw.replace("\"contents\":false", "\"contents\":true")],
        )
        .unwrap();
    for host in [original.host, other.host] {
        let review = host.review_artifacts(1, FILE).unwrap();
        assert!(review.has_grant());
        assert!(review.approved.is_none());
        assert!(host.granted_artifact_offer(&grant).is_err());
    }
}

#[test]
fn changed_destination_scope_and_revocation_cannot_redirect_an_existing_job() {
    let f = Fixture::new();
    let version = f.capture(1, "private-attempt", "text/plain", BODY);
    let manual = Scope {
        text: true,
        contents: true,
        ..Scope::default()
    };
    let saved = f.approve(FILE, manual);
    let candidate = |grant: &Grant| Candidate {
        grant: grant.clone(),
        run: RUN.into(),
        version: version.clone(),
    };
    assert!(
        candidate(&saved)
            .admit(f.db.clone(), &f.host, true)
            .is_err()
    );
    let job = candidate(&saved)
        .admit(f.db.clone(), &f.host, false)
        .unwrap();
    let review = f.host.review_artifacts(1, FILE).unwrap();
    *f.endpoint.lock().unwrap() = "https://example.test/new".into();
    assert!(f.host.set_artifact_access(&review, Some(manual)).is_err());
    assert!(
        candidate(&saved)
            .admit(f.db.clone(), &f.host, false)
            .is_err()
    );
    let cancelled = |job: &Job| {
        assert!(matches!(
            job.authorize(&f.host, &CancelToken::new(), Uuid::new_v4()),
            Err(Progress::Cancelled)
        ))
    };
    cancelled(&job);
    let renewed = f.approve(FILE, manual);
    assert_ne!(saved.revision(), renewed.revision());
    cancelled(&job);
    let job = candidate(&renewed)
        .admit(f.db.clone(), &f.host, false)
        .unwrap();
    let inventory = f.approve(
        FILE,
        Scope {
            contents: false,
            ..manual
        },
    );
    cancelled(&job);
    let job = candidate(&inventory)
        .admit(f.db.clone(), &f.host, false)
        .unwrap();
    let review = f.host.review_artifacts(1, FILE).unwrap();
    f.host.set_artifact_access(&review, None).unwrap();
    assert!(f.host.set_artifact_access(&review, Some(manual)).is_err());
    cancelled(&job);
    assert!(
        candidate(&inventory)
            .admit(f.db.clone(), &f.host, false)
            .is_err()
    );
    let grant = f.approve(FILE, manual);
    let job = candidate(&grant)
        .admit(f.db.clone(), &f.host, false)
        .unwrap();
    f.db.lock().unwrap().delete_project(1).unwrap();
    cancelled(&job);
    assert!(f.events.try_recv().is_err());
}

mod links;
mod transfers;
