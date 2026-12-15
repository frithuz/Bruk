//! Exercise Bruk's real settings, host grant, HTTP transport, single-use
//! reader and durable receipt store. No run, usage or workflow log tables.
#[path = "../tests/support/rustfs.rs"]
mod rustfs;

use crate::{
    ModuleHost, ModuleHostConfig, PickedSecrets, SqliteSettings,
    artifacts::{Approval, Scope},
    http::{HttpTransport, TransportResponse, UreqTransport},
    lock,
};
use factory_module_api::{
    CancelRegistration, CancelToken, ModuleId,
    artifact::{MAX_BYTES, Manifest, Outcome},
    services::{HttpError, HttpMethod, SettingsScope},
    settings::SettingsMap,
};
use factory_module_langfuse::{Langfuse, MODULE_ID as ID};
use rustfs::RustFs;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::Cursor,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::Duration,
};
use uuid::Uuid;

struct Picked(String);
impl PickedSecrets for Picked {
    fn resolve(&self, id: &str) -> Result<Option<secrecy::SecretString>, String> {
        assert_eq!(id, "archive-key");
        Ok(Some(self.0.clone().into()))
    }
}

enum Fault {
    Reject,
    RejectCompletion,
    LoseReply,
    PauseManifest(mpsc::Sender<()>, mpsc::Receiver<()>),
}

struct Wire {
    service: UreqTransport,
    prefix: String,
    fault: Mutex<Option<Fault>>,
    file_writes: AtomicUsize,
}

impl Wire {
    fn new(s3: &RustFs) -> Arc<Self> {
        Arc::new(Self {
            service: UreqTransport::new("test"),
            prefix: format!("{}/test-archive/approved/reports/", s3.endpoint),
            fault: Mutex::new(None),
            file_writes: AtomicUsize::new(0),
        })
    }
}

impl HttpTransport for Wire {
    fn send(
        &self,
        method: HttpMethod,
        url: &str,
        headers: &BTreeMap<String, String>,
        body: Option<&[u8]>,
        timeout: Option<Duration>,
    ) -> Result<TransportResponse, HttpError> {
        let key = url
            .strip_prefix(&self.prefix)
            .expect("request left approved prefix");
        assert!(!key.contains(['?', '#']));
        assert!(
            key == "connection.txt" || key.starts_with("objects/") || key.starts_with("manifests/")
        );
        assert!(headers["authorization"].starts_with("AWS4-HMAC-SHA256 "));
        let mut fault = None;
        if method == HttpMethod::Put && key.starts_with("objects/") {
            assert_eq!(headers["if-none-match"], "*");
            self.file_writes.fetch_add(1, Ordering::SeqCst);
            fault = lock(&self.fault).take_if(|f| matches!(f, Fault::Reject | Fault::LoseReply));
        } else if method == HttpMethod::Put && key.starts_with("manifests/") {
            let manifest: Value = serde_json::from_slice(body.unwrap()).unwrap();
            if manifest["coverage"] == "verified" {
                assert!(headers.contains_key("if-match"));
                fault = lock(&self.fault).take_if(|f| matches!(f, Fault::RejectCompletion));
            } else {
                assert_eq!(headers["if-none-match"], "*");
            }
        }
        if matches!(fault, Some(Fault::Reject | Fault::RejectCompletion)) {
            return Ok(TransportResponse {
                status: if matches!(fault, Some(Fault::Reject)) {
                    503
                } else {
                    403
                },
                headers: BTreeMap::new(),
                body: Box::new(Cursor::new("private-error")),
            });
        }
        let response = self.service.send(method, url, headers, body, timeout)?;
        if method == HttpMethod::Put
            && key.starts_with("manifests/")
            && let Some(Fault::PauseManifest(started, release)) = lock(&self.fault).as_ref()
        {
            started.send(()).unwrap();
            release.recv_timeout(Duration::from_secs(10)).unwrap();
        }
        if matches!(fault, Some(Fault::LoseReply)) {
            assert_eq!(response.status, 200);
            return Err(HttpError::TimedOut { url: url.into() });
        }
        Ok(response)
    }
}

fn open(profile: &Path, service: &RustFs, wire: Arc<Wire>) -> ModuleHost {
    let db = profile.join("settings.db");
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS projects (id INTEGER PRIMARY KEY);
             INSERT OR IGNORE INTO projects VALUES (7);",
        )
        .unwrap();
    let config = ModuleHostConfig::new(profile.join("modules"))
        .with_settings(Arc::new(SqliteSettings::open(&db).unwrap()))
        .with_picked_secrets(Arc::new(Picked(service.credential.clone())))
        .with_transport(wire);
    let host = ModuleHost::start(config, vec![Arc::new(Langfuse)]);
    host.set_module_enabled(ID, true).unwrap();
    host
}

fn configure(host: &ModuleHost, service: &RustFs) -> SettingsMap {
    assert!(host.artifact_offer(ID).unwrap().is_none());
    let mut settings: SettingsMap = serde_json::from_value(json!({
        "s3_endpoint":service.endpoint, "s3_region":"us-east-1", "s3_bucket":"test-archive",
        "s3_prefix":"approved/reports", "s3_credential":"archive-key",
    }))
    .unwrap();
    host.save_module_settings(ID, &settings).unwrap();
    assert!(
        host.invoke_module_setting_action(ID, "test_s3", &settings)
            .is_err()
    );
    host.set_picked_secret(
        &ModuleId::from_static(ID),
        SettingsScope::Global,
        "settings/s3_credential",
        Some("archive-key"),
    )
    .unwrap();
    host.invoke_module_setting_action(ID, "test_s3", &settings)
        .unwrap();
    assert!(
        host.invoke_module_setting_action(ID, "test", &settings)
            .is_err()
    );
    assert!(host.artifact_offer(ID).unwrap().is_none());
    settings.insert("s3_enabled".into(), json!(true));
    host.save_module_settings(ID, &settings).unwrap();
    assert!(host.exporter_offer(ID).unwrap().is_none());
    let review = host.review_artifacts(7, ID).unwrap();
    assert!(!review.has_grant() && !review.can_correlate);
    assert_eq!(
        review.offer.unwrap().destination.label,
        "s3://test-archive/approved/reports/ (us-east-1)"
    );
    settings
}

fn item(data: &[u8]) -> Manifest {
    Manifest {
        version_id: Uuid::new_v4().to_string(),
        sha256: format!("{:x}", Sha256::digest(data)),
        byte_count: data.len() as u64,
        media_type: Some("text/markdown".into()),
        schema_version: Some(2),
        executions: vec![],
    }
}

fn approve(
    host: &ModuleHost,
    artifact: &Manifest,
    contents: bool,
) -> (Approval, CancelRegistration) {
    let scope = Scope {
        text: true,
        contents,
        format: contents,
        ..Scope::default()
    };
    host.set_artifact_access(&host.review_artifacts(7, ID).unwrap(), Some(scope))
        .unwrap();
    let grant = host.artifact_grant(7, ID).unwrap();
    let offer = host.granted_artifact_offer(&grant).unwrap();
    let approval = host
        .approve_artifact(
            &offer,
            scope.access(),
            Uuid::new_v4().to_string(),
            artifact.clone(),
        )
        .unwrap();
    let active = host.bind_artifact_approval(&grant, &approval).unwrap();
    (approval, active)
}

fn remote_manifest(s3: &RustFs, approval: &Approval) -> Value {
    let id = &approval.delivery().delivery_id;
    let found = s3.get(&format!("/approved/reports/manifests/{id}.json"));
    serde_json::from_slice(&found).unwrap()
}

#[test]
fn reads_inventory_then_two_immutable_versions_from_an_independent_profile() {
    let service = RustFs::start();
    let wire = Wire::new(&service);
    let profile = tempfile::tempdir().unwrap();
    let host = open(profile.path(), &service, wire.clone());
    let settings = configure(&host, &service);
    let cancel = CancelToken::new();
    let v1 = item(b"draft");
    let (inventory, _active) = approve(&host, &v1, false);
    assert_eq!(
        host.deliver_artifact(&inventory, None, &cancel),
        Outcome::Confirmed { receipt: None }
    );
    assert!(
        host.confirmed_artifact_delivery(&inventory.receipt_key())
            .unwrap()
            .is_none()
    );
    assert_eq!(wire.file_writes.load(Ordering::SeqCst), 0);
    assert_eq!(
        remote_manifest(&service, &inventory),
        json!({
            "version":1,"coverage":"inventory_only","object_key":null,"delivery_id":inventory.delivery().delivery_id,
            "artifact":{"version_id":v1.version_id,"sha256":v1.sha256,"byte_count":5}
        })
    );
    let (first, _active) = approve(&host, &v1, true);
    assert_eq!(
        host.deliver_artifact(&first, Some(b"draft".to_vec()), &cancel),
        Outcome::Confirmed { receipt: None }
    );
    let bytes = vec![b'x'; MAX_BYTES as usize];
    let v2 = item(&bytes);
    let (second, _active) = approve(&host, &v2, true);
    assert_eq!(
        host.deliver_artifact(&second, Some(bytes), &cancel),
        Outcome::Confirmed { receipt: None }
    );
    assert_eq!(wire.file_writes.load(Ordering::SeqCst), 2);
    let recipient = tempfile::tempdir().unwrap();
    for approval in [&first, &second] {
        let source = &approval.delivery().manifest;
        let manifest = remote_manifest(&service, approval);
        let key = format!("approved/reports/objects/{}.md", source.version_id);
        assert_eq!(
            manifest,
            json!({
                "version":1,"coverage":"verified","object_key":key,"delivery_id":approval.delivery().delivery_id,
                "artifact":source
            })
        );
        let local = recipient.path().join(&source.version_id);
        std::fs::write(&local, service.get(&format!("/{key}"))).unwrap();
        let received = std::fs::read(&local).unwrap();
        assert_eq!(
            manifest["artifact"]["sha256"],
            format!("{:x}", Sha256::digest(&received))
        );
        assert_eq!(manifest["artifact"]["byte_count"], received.len());
    }
    let receipt_key = second.receipt_key();
    drop(host);
    let host = open(profile.path(), &service, wire.clone());
    assert_eq!(
        host.confirmed_artifact_delivery(&receipt_key).unwrap(),
        Some(second.delivery().delivery_id.clone())
    );
    let (reopened, _active) = approve(&host, &v2, true);
    assert!(host.restore_artifact_receipt(&reopened).unwrap());
    assert_eq!(wire.file_writes.load(Ordering::SeqCst), 2);

    let mut changed = settings.clone();
    changed.insert("s3_prefix".into(), json!("other"));
    host.save_module_settings(ID, &changed).unwrap();
    assert!(host.review_artifacts(7, ID).unwrap().approved.is_none());
    assert!(host.restore_artifact_receipt(&reopened).is_err());
    host.set_module_enabled(ID, false).unwrap();
    assert!(host.artifact_offer(ID).unwrap().is_none());
}

#[test]
fn keeps_partial_visible_recovers_lost_ack_and_rejects_conflicting_bytes() {
    let service = RustFs::start();
    let wire = Wire::new(&service);
    let profile = tempfile::tempdir().unwrap();
    let host = open(profile.path(), &service, wire.clone());
    configure(&host, &service);
    let source = item(b"original");
    let (approval, _active) = approve(&host, &source, true);
    let send = || host.deliver_artifact(&approval, Some(b"original".to_vec()), &CancelToken::new());
    *lock(&wire.fault) = Some(Fault::Reject);
    assert_eq!(send(), Outcome::Retryable {});
    let pending = remote_manifest(&service, &approval);
    assert_eq!(pending["coverage"], "incomplete");
    assert!(pending["object_key"].is_null());
    assert!(!host.restore_artifact_receipt(&approval).unwrap());

    *lock(&wire.fault) = Some(Fault::LoseReply);
    assert_eq!(send(), Outcome::Confirmed { receipt: None });
    assert!(host.restore_artifact_receipt(&approval).unwrap());
    assert_eq!(remote_manifest(&service, &approval)["coverage"], "verified");
    assert_eq!(send(), Outcome::Confirmed { receipt: None });
    assert_eq!(wire.file_writes.load(Ordering::SeqCst), 2);

    let conflict = Manifest {
        version_id: source.version_id.clone(),
        ..item(b"impostor")
    };
    let (different, _active) = approve(&host, &conflict, true);
    assert_eq!(
        host.deliver_artifact(&different, Some(b"impostor".to_vec()), &CancelToken::new()),
        Outcome::Rejected {}
    );
    assert_eq!(
        remote_manifest(&service, &different)["coverage"],
        "incomplete"
    );
    assert!(!host.restore_artifact_receipt(&different).unwrap());
    assert_eq!(
        service.get(&format!(
            "/approved/reports/objects/{}.md",
            source.version_id
        )),
        b"original"
    );
    assert_eq!(wire.file_writes.load(Ordering::SeqCst), 2);
}

#[test]
fn missing_manifest_confirmation_keeps_the_copy_partial_until_a_verified_retry() {
    let service = RustFs::start();
    let wire = Wire::new(&service);
    let profile = tempfile::tempdir().unwrap();
    let host = open(profile.path(), &service, wire.clone());
    configure(&host, &service);
    let source = item(b"original");
    let (approval, _active) = approve(&host, &source, true);
    let send = || host.deliver_artifact(&approval, Some(b"original".to_vec()), &CancelToken::new());
    *lock(&wire.fault) = Some(Fault::RejectCompletion);
    assert_eq!(send(), Outcome::Partial {});
    let pending = remote_manifest(&service, &approval);
    assert_eq!(pending["coverage"], "incomplete");
    assert!(pending["object_key"].is_null());
    assert!(!host.restore_artifact_receipt(&approval).unwrap());
    assert_eq!(send(), Outcome::Confirmed { receipt: None });
    assert!(host.restore_artifact_receipt(&approval).unwrap());
    assert_eq!(remote_manifest(&service, &approval)["coverage"], "verified");
    assert_eq!(wire.file_writes.load(Ordering::SeqCst), 1);
}

#[test]
fn disabling_module_while_writing_manifest_closes_the_reader_before_upload() {
    interrupt_before_upload(Outcome::Cancelled {}, |host, approval| {
        host.set_module_enabled(ID, false).unwrap();
        assert!(!approval.active(host));
    });
}

#[test]
fn removing_the_picked_credential_stops_the_next_request() {
    // The first PUT has left the host. Without the credential the client
    // cannot check the acknowledgement or start the file upload.
    interrupt_before_upload(Outcome::Unknown {}, |host, _| {
        host.set_picked_secret(
            &ModuleId::from_static(ID),
            SettingsScope::Global,
            "settings/s3_credential",
            None,
        )
        .unwrap();
    });
}

fn interrupt_before_upload(expected: Outcome, interrupt: impl FnOnce(&ModuleHost, &Approval)) {
    let service = RustFs::start();
    let wire = Wire::new(&service);
    let profile = tempfile::tempdir().unwrap();
    let host = open(profile.path(), &service, wire.clone());
    configure(&host, &service);
    let (approval, _active) = approve(&host, &item(b"private"), true);
    let (started, ready) = mpsc::channel();
    let (resume, release) = mpsc::channel();
    *lock(&wire.fault) = Some(Fault::PauseManifest(started, release));
    std::thread::scope(|threads| {
        let result = threads.spawn(|| {
            host.deliver_artifact(&approval, Some(b"private".to_vec()), &CancelToken::new())
        });
        ready.recv_timeout(Duration::from_secs(10)).unwrap();
        interrupt(&host, &approval);
        resume.send(()).unwrap();
        assert_eq!(result.join().unwrap(), expected);
    });
    assert_eq!(
        remote_manifest(&service, &approval)["coverage"],
        "incomplete"
    );
    assert!(
        host.confirmed_artifact_delivery(&approval.receipt_key())
            .unwrap()
            .is_none()
    );
    assert_eq!(wire.file_writes.load(Ordering::SeqCst), 0);
}
