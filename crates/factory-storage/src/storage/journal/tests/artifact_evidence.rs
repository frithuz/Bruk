use super::*;
use crate::storage::{ArtifactRecipient, delivery::fixture::enroll};
use factory_workflow_runtime::{artifact::Capture, audit::sha256};
use factory_workflows::{RunExecutionState, machine::Work};
use std::fs;

const WORKFLOW: &str = r#"
id: review
initial: draft
states:
  draft:
    invoke:
      id: design
      src: bruk.agent
      input:
        prompt: SECRET
        artifacts:
          outputs:
            secret_draft: {from: reply, media_type: text/plain}
            secret_sensitive: {path: SECRET.txt, media_type: text/plain}
      onDone: {target: inspect}
  inspect:
    invoke:
      id: read
      src: bruk.shell
      input:
        command: check
        artifacts:
          inputs:
            file: {path: SECRET.md, from: steps.design.artifacts.secret_draft, media_type: text/plain}
          outputs:
            report: {path: SECRET.log, media_type: text/plain, required: false}
      onDone: {target: confirm}
  confirm:
    invoke:
      id: confirm
      src: bruk.gate
      input:
        artifacts:
          inputs:
            file: {from: steps.design.artifacts.secret_draft, media_type: text/plain}
      onDone: {target: done}
  done: {type: final}
"#;

fn dispatch(
    session: &mut Session,
    journal: &mut Journal,
    store: &JournalStore,
    host: &mut HostState,
) -> Work {
    let work = session.execution.pending()[0].clone();
    let files = if work.invoke_id == "design" {
        vec![]
    } else {
        assert_eq!(
            session
                .execution
                .read_input(&work.id, "file")
                .unwrap()
                .unwrap(),
            b"SECRET plan"
        );
        vec!["file".to_owned()]
    };
    session
        .execution
        .supplied_artifacts(&work.id, &files)
        .unwrap();
    host.row(&work.id);
    journal
        .dispatch(
            session,
            host,
            &work.id,
            Destination::local(&work).unwrap(),
            store,
            &[],
        )
        .unwrap();
    work
}

fn approved(db: ProjectDatabase, project: ProjectId) -> (String, Vec<String>) {
    let definitions = DefinitionBundle::new().with_workflow("review", WORKFLOW);
    let catalog = Catalog::load(None, &definitions, &[], Registry::default());
    let mut session = Session::start(
        catalog.freeze("review").unwrap(),
        &catalog.registry,
        "run",
        json!({}),
        0,
    )
    .unwrap();
    let store =
        JournalStore::new(Arc::new(Mutex::new(db)), project).with_initial(initial_run(project));
    session
        .execution
        .bind_artifact_store(Arc::new(store.clone()));
    let mut host = HostState::default();
    let forged = json!({"kind":"workflow_event","action":"gate.answer","choice":"approve",
            "fields":{"artifact_review_1":"SECRET forged"}})
    .to_string();
    let mut journal = Journal::start(&session, &host, &store, &[forged]).unwrap();
    let design = dispatch(&mut session, &mut journal, &store, &mut host);
    let capture = |name, bytes: &[u8], sensitive| {
        store
            .capture_artifact(Capture {
                work: &design.id,
                name,
                media_type: "text/plain",
                schema_version: None,
                sensitive,
                bytes,
                revision: None,
                snapshot_sha256: None,
            })
            .unwrap()
    };
    let draft = capture("secret_draft", b"SECRET plan", false);
    let sensitive = capture("secret_sensitive", b"SECRET credential", true);
    let reference = format!("original:{draft}:sha256:{}", sha256(b"SECRET plan"));
    store
        .observe(
            "run",
            &Observation::new("agent.tool", "tool", "reported_success")
                .field("artifact_output_1", &reference)
                .field("artifact_review_1", &reference),
        )
        .unwrap();
    session
        .apply(Event::Completed(
            design.id.clone(),
            json!({"artifacts":{"secret_draft":draft,"secret_sensitive":sensitive}}),
        ))
        .unwrap();
    journal
        .commit(&session, &host, Phase::Running, &store, &[])
        .unwrap();
    let read = dispatch(&mut session, &mut journal, &store, &mut host);
    // A worker cannot claim another attempt's file as its own output.
    session
        .apply(Event::Completed(
            read.id,
            json!({"artifacts":{"report":draft}}),
        ))
        .unwrap();
    journal
        .commit(&session, &host, Phase::Running, &store, &[])
        .unwrap();
    let gate = dispatch(&mut session, &mut journal, &store, &mut host);
    journal.undispatched(&gate.id);
    journal
        .commit(&session, &host, Phase::Paused, &store, &[])
        .unwrap();
    let key = gate.gate_id().unwrap();
    let answer = GateAnswer::Approve {
        note: Some("SECRET feedback".into()),
    };
    let mut resumed = journal.answering(&key, &answer).unwrap();
    store.commit(&resumed, &[]).unwrap();
    session
        .apply(gate.answer_gate(&key, &answer, &[]).unwrap())
        .unwrap();
    resumed
        .commit(&session, &host, Phase::Completed, &store, &[])
        .unwrap();
    let (_, signed, events) = unpack(&store.db.lock().unwrap().audit_export("run").unwrap());
    for excluded in [
        "SECRET",
        "secret_",
        "synthetic-only",
        &sensitive,
        &sha256(b"SECRET credential"),
    ] {
        assert!(!signed.concat().contains(excluded));
    }
    let fields = |action: &str, invocation: &str| {
        &events
            .iter()
            .find(|e| e["action"] == action && e["fields"]["invocation"] == invocation)
            .unwrap()["fields"]
    };
    let produced = fields("operation.result", "design");
    assert_eq!(produced["attempt"], design.id.attempt);
    assert_eq!(produced["service"], "bruk.agent");
    assert_eq!(produced["artifact_output_1"], reference);
    assert_eq!(produced["artifact_output_2"], "withheld");
    assert_eq!(
        fields("operation.dispatch", "read")["artifact_input_1"],
        reference
    );
    assert_eq!(
        fields("operation.result", "read")["artifact_output_1"],
        "missing"
    );
    let review = fields("gate.answer", "confirm");
    assert_eq!(review["gate_id"], key);
    assert_eq!(review["attempt"], gate.id.attempt);
    assert_eq!(review["artifact_review_1"], reference);
    assert_eq!(
        events
            .iter()
            .filter(|e| e["action"] == "gate.answer")
            .count(),
        1
    );
    assert!(
        events
            .iter()
            .any(|e| e["action"] == "agent.tool" && e["fields"] == json!({}))
    );
    (draft, signed)
}

#[test]
fn audit_only_and_archive_only_keep_signed_references_separate_after_expiry() {
    for send_audit in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("bruk.db");
        let checkout = root.path().join("repo");
        fs::create_dir(&checkout).unwrap();
        let mut db = ProjectDatabase::open(&path).unwrap();
        let project = db
            .register_project("repo", &checkout, "main", "")
            .unwrap()
            .id;
        let receiver = send_audit.then(|| enroll(&db, &checkout));
        if !send_audit {
            db.on_artifact_ready(
                |_, _| {
                    vec![ArtifactRecipient {
                        module: "test.archive".into(),
                        grant: "archive-only".into(),
                        binding: "archive-destination".into(),
                        destination: None,
                        contents: true,
                    }]
                },
                |_| {},
                std::sync::mpsc::sync_channel(1).0,
            );
        }
        let (draft, signed) = approved(db, project);
        let db = ProjectDatabase::open(path).unwrap();
        let transfers = db.pending_artifact_transfers().unwrap();
        assert_eq!(transfers.len(), usize::from(!send_audit));
        if let Some(transfer) = transfers.first() {
            assert_eq!(transfer.version, draft);
            assert!(
                db.audit_delivery_status("run")
                    .unwrap()
                    .contains("Local only")
            );
        }
        let mut finished = initial_run(project);
        finished.status = RunExecutionState::Succeeded;
        finished.finished_at = Some(600);
        db.save_workflow_run(&finished).unwrap();
        assert_eq!(db.sweep_artifacts(100 * 86_400).unwrap(), 2);
        assert!(db.read_artifact(project, "run", &draft).is_err());
        let file = root.path().join("evidence.json");
        db.save_audit_export("run", &db.audit_export("run").unwrap(), &file)
            .unwrap();
        assert_eq!(unpack(&fs::read(file).unwrap()).1, signed);
        if let Some(receiver) = receiver {
            assert_eq!(receiver.collect(&db), signed);
        }
    }
}

#[test]
fn workflow_logs_rejection_cannot_consume_or_mix_with_the_signed_artifact_queue() {
    use crate::storage::delivery::fixture::Receiver;
    use factory_modules::{ModuleHost, ModuleHostConfig};
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("bruk.db");
    let checkout = root.path().join("repo");
    let db = ProjectDatabase::open(&path).unwrap();
    let project = db
        .register_project("repo", &checkout, "main", "")
        .unwrap()
        .id;
    let audit = enroll(&db, &checkout);
    let operational = Receiver::new();
    let host = ModuleHost::start(ModuleHostConfig::new(root.path().join("modules")), vec![]);
    let mut page = host.telemetry_page().unwrap();
    let schema = include_str!("../../../../../../examples/workflow-events/document.json");
    for (key, val) in [
        ("enabled", json!(true)),
        ("host.logs", json!(true)),
        ("host.events", json!(schema)),
        ("logs.endpoint", json!(operational.url)),
        ("logs.events", json!(schema)),
    ] {
        page.values.insert(key.into(), val);
    }
    host.save_telemetry_with_logs(&page, ["".into(), "".into(), "Bearer workflow-only".into()])
        .unwrap();
    let mut page = host.telemetry_page().unwrap();
    page.values.insert("logs.logs".into(), json!(true));
    page.refresh_workflow_permissions("logs.logs");
    host.save_telemetry(&page, Default::default()).unwrap();
    let (draft, signed) = approved(db, project);
    let db = ProjectDatabase::open(path).unwrap();
    let event = serde_json::from_str(include_str!(
        "../../../../../../examples/workflow-events/occurrence.json"
    ))
    .unwrap();
    let declaration = serde_json::from_str(schema).unwrap();
    let server = operational.listen("Bearer workflow-only", 401, "SECRET");
    host.telemetry.submit_workflow(
        &host.telemetry.workflow_routes(),
        &event,
        Some(&declaration),
    );
    let delivered = audit.collect(&db);
    let log = server.join().unwrap();
    host.stop_telemetry(true).unwrap();
    assert_eq!(delivered, signed);
    assert!(delivered.concat().contains(&draft));
    for marker in ["publishing.", "citations", "workflow-only", "SECRET"] {
        assert!(!delivered.concat().contains(marker));
    }
    let payload = log.to_string();
    for marker in [
        &draft,
        "bruk.audit",
        "signature",
        "SECRET",
        "synthetic-only",
        "workflow-only",
        "artifact_review",
        "gate.answer",
    ] {
        assert!(!payload.contains(marker));
    }
    let logs = &log["resourceLogs"][0]["scopeLogs"][0]["logRecords"];
    assert_eq!(logs.as_array().unwrap().len(), 1);
    assert_eq!(logs[0]["eventName"], "publishing.quality_checked");
    assert!(logs[0].get("body").is_none());
    assert!(audit.collect(&db).is_empty());
    assert!(
        db.audit_delivery_status("run")
            .unwrap()
            .contains("Receiver accepted")
    );
}
