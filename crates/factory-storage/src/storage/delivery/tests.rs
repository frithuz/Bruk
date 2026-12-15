use super::fixture::{Receiver, credential, enroll, git, install, policy as signed_policy};
use super::*;
use factory_workflow_runtime::audit::Observation;
use serde_json::{Value, json};
use std::{fs, path::Path};
use tempfile::{TempDir, tempdir};

fn database() -> (TempDir, ProjectDatabase) {
    let dir = tempdir().unwrap();
    let db = ProjectDatabase::open(dir.path().join("bruk.db")).unwrap();
    let project = db
        .register_project("test", dir.path().join("checkout"), "main", "")
        .unwrap();
    assert_eq!(project.id, 1);
    db.conn
        .execute(
            "INSERT INTO audit_runs(run_id,project_id,head) VALUES ('run',1,?1)",
            ["0".repeat(64)],
        )
        .unwrap();
    (dir, db)
}

fn record(db: &ProjectDatabase) -> Result<(), StorageError> {
    db.record_audit(
        "run",
        &Observation::new("check", "shell", "confirmed")
            .field("exit_code", "0")
            .field("author_name", "Synthetic Author")
            .field("command", "secret-command")
            .field("note", "secret-note")
            .field("trace_id", "f".repeat(32))
            .field("span_id", "a".repeat(16)),
    )
}

fn queued() -> (TempDir, ProjectDatabase, Receiver) {
    let (root, db) = database();
    let receiver = enroll(&db, &root.path().join("checkout"));
    record(&db).unwrap();
    (root, db, receiver)
}

fn next(db: &ProjectDatabase) -> Batch {
    db.claim_audit_batch().unwrap().expect("queued batch")
}

fn release(db: &ProjectDatabase) {
    db.conn
        .execute("UPDATE audit_delivery SET due=0", [])
        .unwrap();
}

fn status(db: &ProjectDatabase) -> String {
    db.audit_delivery_status("run").unwrap()
}

fn exported(db: &ProjectDatabase) -> Vec<String> {
    let file = serde_json::from_slice::<Value>(&db.audit_export("run").unwrap()).unwrap();
    serde_json::from_value(file["records"].clone()).unwrap()
}

#[test]
fn no_policy_is_local_only_and_does_not_collect_git_names() {
    let (_root, db) = database();
    record(&db).unwrap();
    assert!(status(&db).contains("Local only"));
    assert!(db.claim_audit_batch().unwrap().is_none());
    assert!(db.audit_delivery_warning(None).unwrap().is_none());
    let records = exported(&db);
    assert_eq!(records.len(), 2);
    assert!(!records.concat().contains("Synthetic Author"));
    assert!(!records.concat().contains("secret-"));
}

#[test]
fn trust_revision_aliases_and_rotation_are_independent_of_checkout_paths() {
    let (root, db) = database();
    let checkout = root.path().join("checkout");
    let receiver = enroll(&db, &checkout);
    let other = root.path().join("linked");
    fs::create_dir(&other).unwrap();
    git(&other, &["init", "-q"]);
    git(
        &other,
        &[
            "config",
            "remote.origin.url",
            "git@github.com:Acme/Renamed.git",
        ],
    );
    let id = db
        .register_project("second", &other, "main", "")
        .unwrap()
        .id;
    assert_eq!(settings(&db, id).repository_id.as_deref(), Some("42"));
    assert_eq!(db.audit_configuration(id), db.audit_configuration(1));
    git(
        &other,
        &[
            "config",
            "--add",
            "remote.origin.url",
            "https://github.com/another/repo",
        ],
    );
    assert!(db.audit_configuration(id).contains("Ambiguous"));
    git(
        &other,
        &[
            "config",
            "--replace-all",
            "remote.origin.url",
            "https://github.com/another/repo",
        ],
    );
    assert_eq!(db.audit_configuration(id), "Local only");
    let policy_path = root.path().join("Evidence/settings.json");
    let first = fs::read(&policy_path).unwrap();
    fs::write(
        &policy_path,
        String::from_utf8(first.clone())
            .unwrap()
            .replace("acme/test", "acme/fake"),
    )
    .unwrap();
    assert!(
        db.audit_configuration(1)
            .contains("Invalid evidence signature")
    );
    record(&db).unwrap();
    assert!(db.claim_audit_batch().unwrap().is_none());
    let mut update = signed_policy(&receiver.url, 2);
    update["issuer"] = json!("other");
    install(&db, &update, 7);
    assert!(
        db.audit_configuration(1)
            .contains("Unknown evidence issuer")
    );
    update["issuer"] = json!("org");
    update["expires_at"] = json!(0);
    install(&db, &update, 7);
    assert!(db.audit_configuration(1).contains("Expired"));
    update = signed_policy(&receiver.url, 2);
    update["repositories"][0]["aliases"] = json!(["acme/test", "ACME/test"]);
    install(&db, &update, 7);
    assert!(db.audit_configuration(1).contains("Ambiguous"));
    update = signed_policy(&receiver.url, 2);
    install(&db, &update, 8);
    assert!(db.audit_configuration(1).contains("org@2"));
    record(&db).unwrap();
    let accepted = receiver.collect(&db);
    assert_eq!(accepted.len(), 2);
    assert!(accepted[0].contains("org@2"));
    assert!(!accepted.concat().contains("secret-"));
    drop(db);
    let db = ProjectDatabase::open(root.path().join("bruk.db")).unwrap();
    update["repositories"][0]["git_identity"] = json!(false);
    install(&db, &update, 8);
    assert!(db.audit_configuration(1).contains("Reused"));
    install(&db, &signed_policy(&receiver.url, 1), 7);
    assert!(db.audit_configuration(1).contains("outdated"));
}

#[test]
fn offline_restart_backoff_lost_ack_and_file_export_have_the_same_bytes() {
    let (root, db, receiver) = queued();
    let expected = exported(&db);
    let batch = next(&db);
    let (body, ack) = receiver.respond(&db, &batch, "Bearer synthetic-only", 503, "secret-error");
    assert!(matches!(ack, Response::Retry(_, _)));
    db.finish_audit_batch(&batch, &ack).unwrap();
    assert!(db.claim_audit_batch().unwrap().is_none());
    assert!(status(&db).contains("pending after 1"));
    assert!(db.audit_delivery_warning(Some(1)).unwrap().is_some());
    assert!(db.audit_delivery_warning(Some(2)).unwrap().is_none());
    assert!(!status(&db).contains("secret-"));
    let logs = &body["resourceLogs"][0]["scopeLogs"][0]["logRecords"];
    assert_eq!(logs[1]["traceId"], "f".repeat(32));
    assert_eq!(logs[1]["spanId"], "a".repeat(16));
    assert_eq!(logs[1]["attributes"][2]["value"]["intValue"], "2");
    assert_eq!(logs[1]["body"]["stringValue"], expected[1]);
    assert!(!body.to_string().contains("secret-"));
    drop(db);
    let db = ProjectDatabase::open(root.path().join("bruk.db")).unwrap();
    release(&db);
    let batch = next(&db);
    let (_, ack) = receiver.respond(&db, &batch, "Bearer synthetic-only", 200, "{}");
    assert!(matches!(ack, Response::Accepted));
    // Crash before SQLite received that acknowledgement.
    drop(db);
    let db = ProjectDatabase::open(root.path().join("bruk.db")).unwrap();
    assert!(db.claim_audit_batch().unwrap().is_none());
    release(&db);
    assert_eq!(receiver.collect(&db), expected);
    assert!(status(&db).contains("Receiver accepted 2"));
    assert!(status(&db).contains("does not confirm archival"));
    assert!(db.audit_delivery_warning(None).unwrap().is_none());
}

#[test]
fn partial_rejection_identifies_only_the_batch_and_never_retries() {
    let (_root, db, receiver) = queued();
    let batch = next(&db);
    let (_, ack) = receiver.respond(
        &db,
        &batch,
        "Bearer synthetic-only",
        200,
        r#"{"partialSuccess":{"rejectedLogRecords":"1","errorMessage":"private-secret"}}"#,
    );
    assert!(matches!(ack, Response::Partial(1)));
    db.finish_audit_batch(&batch, &ack).unwrap();
    release(&db);
    assert!(db.claim_audit_batch().unwrap().is_none());
    let status = status(&db);
    assert!(status.contains(&batch.id) && status.contains("Sequences 1–2"));
    assert!(status.contains("1 rejected out of 2") && status.contains("unknown"));
    assert!(!status.contains("private-secret"));
    assert!(db.audit_delivery_warning(None).unwrap().is_some());
    db.delete_project(1).unwrap();
    assert!(db.audit_delivery_warning(None).unwrap().is_none());
}

#[test]
fn rejected_credentials_require_rotation_and_other_rejections_are_final() {
    let (_root, db, receiver) = queued();
    let batch = next(&db);
    let (_, ack) = receiver.respond(&db, &batch, "Bearer old", 401, "");
    db.finish_audit_batch(&batch, &ack).unwrap();
    assert!(status(&db).contains("Access denied"));
    release(&db);
    let denied = next(&db);
    let ack = denied.send(&credential(&denied, "Bearer old"), || denied.allowed(&db));
    assert!(matches!(ack, Response::Unauthorized(_)));
    let (_, ack) = receiver.respond(&db, &denied, "Bearer new", 200, "{}");
    db.finish_audit_batch(&denied, &ack).unwrap();
    assert!(status(&db).contains("Receiver accepted"));
    for (code, body) in [
        (302, ""),
        (400, "secret-error"),
        (200, "not-json"),
        (200, r#"{"partialSuccess":{"rejectedLogRecords":"?"}}"#),
        (200, r#"{"partialSuccess":{"rejectedLogRecords":"2"}}"#),
    ] {
        record(&db).unwrap();
        let batch = next(&db);
        let (_, ack) = receiver.respond(&db, &batch, "Bearer new", code, body);
        if code == 200 {
            assert!(matches!(ack, Response::Unconfirmed(_)));
        } else {
            assert!(matches!(ack, Response::Rejected(_)));
        }
        db.finish_audit_batch(&batch, &ack).unwrap();
        release(&db);
        assert!(db.claim_audit_batch().unwrap().is_none());
    }
    assert!(!status(&db).contains("secret-"));
}

#[test]
fn older_entries_never_follow_destination_repository_or_profile_changes() {
    let (_root, db, receiver) = queued();
    let batch = next(&db);
    install(&db, &signed_policy("https://another.example/v1/logs", 2), 7);
    assert!(!batch.allowed(&db));
    record(&db).unwrap();
    let new = next(&db);
    assert!(new.allowed(&db));
    assert_ne!(new.credential(), batch.credential());
    assert_eq!(new.first, 3);
    let mut changed = signed_policy(&receiver.url, 3);
    changed["repositories"][0]["id"] = json!("73");
    install(&db, &changed, 7);
    assert!(!batch.allowed(&db));
    record(&db).unwrap();
    assert!(
        db.audit_status("run")
            .unwrap()
            .summary
            .contains("identity changed")
    );
    assert!(db.claim_audit_batch().unwrap().is_none());
    install(&db, &signed_policy(&receiver.url, 4), 8);
    assert!(batch.allowed(&db));
    db.confirm_database_cloned().unwrap();
    assert!(!batch.allowed(&db));
    // Authorization must be checked before even looking up credentials.
    assert!(matches!(
        batch.send(&factory_secrets::MemoryStore::new(), || batch.allowed(&db)),
        Response::Retry("authorization", _)
    ));
}

#[test]
fn outbox_full_rolls_back_record_and_damaged_records_never_leave() {
    let (_root, db, _receiver) = queued();
    db.conn
        .execute_batch(
            "CREATE TRIGGER disk_full BEFORE INSERT ON audit_delivery
         BEGIN SELECT RAISE(ABORT,'database or disk is full'); END;",
        )
        .unwrap();
    assert!(record(&db).is_err());
    let local = db.audit_status("run").unwrap();
    assert_eq!(local.count, 2);
    assert!(local.problem);
    db.conn
        .execute(
            "UPDATE audit_events SET signed='credential-content' WHERE seq=1",
            [],
        )
        .unwrap();
    let damaged = next(&db);
    assert!(otlp::encode(&damaged).is_none());
    assert!(db.audit_delivery_warning(None).unwrap().is_some());
}

#[test]
fn destinations_exclude_credentials_queries_redirect_paths_and_plaintext_remote() {
    for endpoint in [
        "http://collector.local/v1/logs",
        "https://user:pass@evil/v1/logs",
        "https://host/path/v1/logs",
        "https://host/v1/logs?key=priv",
        "https://host/v1/logs#priv",
        "https://host:/v1/logs",
        "http://localhost/v1/logs",
    ] {
        assert!(!policy::valid_endpoint(endpoint), "{endpoint}");
    }
    for endpoint in [
        "https://host.example:4318/v1/logs",
        "http://127.0.0.1:4318/v1/logs",
        "http://[::1]:4318/v1/logs",
    ] {
        assert!(policy::valid_endpoint(endpoint), "{endpoint}");
    }
}

/// Repeatable integration test for the upstream Collector. Supply an
/// installed otelcol binary. Synthetic credentials and ephemeral ports only.
#[test]
#[ignore = "set BRUK_AUDIT_OTELCOL to the path of the OpenTelemetry Collector"]
#[allow(
    clippy::disallowed_methods,
    reason = "the upstream Collector exposes neither a startup nor a file flush notification"
)]
fn upstream_collector_preserves_every_signed_record() {
    use std::{
        net::{TcpListener, TcpStream},
        process::{Child, Command},
        time::Instant,
    };
    struct Collector(Child);
    impl Drop for Collector {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let binary = std::env::var_os("BRUK_AUDIT_OTELCOL").unwrap();
    assert!(Path::new(&binary).is_absolute());
    let (root, db) = database();
    let _fixture = enroll(&db, &root.path().join("checkout"));
    let address = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let output = root.path().join("logs.jsonl");
    let config = root.path().join("collector.yaml");
    fs::write(
        &config,
        format!(
            r#"
receivers:
  otlp:
    protocols:
      http:
        endpoint: {address}
exporters:
  file:
    path: "{}"
service:
  telemetry:
    metrics:
      level: none
  pipelines:
    logs:
      receivers: [otlp]
      exporters: [file]
"#,
            output.display()
        ),
    )
    .unwrap();
    let mut collector = Collector(
        Command::new(binary)
            .arg("--config")
            .arg(config)
            .spawn()
            .unwrap(),
    );
    let start = Instant::now();
    while TcpStream::connect(address).is_err() {
        assert!(start.elapsed() < Duration::from_secs(10));
        assert!(collector.0.try_wait().unwrap().is_none());
        std::thread::sleep(Duration::from_millis(20));
    }
    install(
        &db,
        &signed_policy(&format!("http://{address}/v1/logs"), 2),
        7,
    );
    record(&db).unwrap();
    let batch = next(&db);
    let ack = batch.send(&credential(&batch, "Bearer synthetic"), || {
        batch.allowed(&db)
    });
    assert!(matches!(ack, Response::Accepted));
    db.finish_audit_batch(&batch, &ack).unwrap();
    let payload = loop {
        if let Some(data) = fs::read(&output)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        {
            break data;
        }
        assert!(start.elapsed() < Duration::from_secs(15));
        std::thread::sleep(Duration::from_millis(20));
    };
    let logs = payload["resourceLogs"][0]["scopeLogs"][0]["logRecords"]
        .as_array()
        .unwrap();
    let body: Vec<_> = logs
        .iter()
        .map(|v| v["body"]["stringValue"].as_str().unwrap())
        .collect();
    assert_eq!(body, exported(&db));
}

#[test]
fn a_disconnected_receiver_does_not_block_new_records_or_other_destinations() {
    let (_root, db, receiver) = queued();
    drop(receiver);
    let batch = next(&db);
    let ack = batch.send(&credential(&batch, "Bearer synthetic"), || {
        batch.allowed(&db)
    });
    assert!(matches!(ack, Response::Retry("offline", _)));
    db.finish_audit_batch(&batch, &ack).unwrap();
    record(&db).unwrap();
    assert_eq!(db.audit_status("run").unwrap().count, 3);
    assert!(db.claim_audit_batch().unwrap().is_none());
    install(&db, &signed_policy("https://another.example/v1/logs", 2), 7);
    record(&db).unwrap();
    let next_batch = next(&db);
    assert_eq!(next_batch.first, 4);
    assert_ne!(next_batch.destination, batch.destination);
    let status = status(&db);
    assert!(status.contains("Receiver unavailable") && status.contains("queued"));
}

mod personal;
