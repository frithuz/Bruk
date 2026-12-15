use super::*;
use crate::{
    MemorySettings, ModuleHostConfig,
    telemetry::{workflow as log, workflow_logs::Pending},
};
use factory_secrets::{MemoryStore, SecretRedactor};
use std::sync::mpsc::{Receiver, sync_channel};

const DOCUMENT: &str = include_str!("../../../../../../examples/workflow-events/document.json");
const EVENT: &str = include_str!("../../../../../../examples/workflow-events/occurrence.json");
const METADATA: &str = include_str!("../../../../../../examples/workflow-events/metadata.json");
const COLLECTOR: &str = "https://alpha.invalid/v1/logs";

fn save(host: &ModuleHost, page: &SettingsPage) -> Result<(), HostError> {
    host.save_telemetry(page, [SecretString::new(""), SecretString::new("")])
}

fn page(host: &ModuleHost) -> SettingsPage {
    let mut page = host.telemetry_page().unwrap();
    page.schema.validate().unwrap();
    let mut allowed: Value = serde_json::from_str(DOCUMENT).unwrap();
    allowed["events"]["publishing.quality_checked"]["fields"]
        .as_object_mut()
        .unwrap()
        .remove("issues");
    let mut recipient = allowed.clone();
    recipient["events"]["publishing.quality_checked"]["fields"]["criterion"]["values"] =
        json!(["citations"]);
    recipient["steps"] = json!({"secret/workspace":"unapproved.label"});
    for (field, value) in [
        ("enabled", json!(true)),
        ("host.logs", json!(true)),
        ("host.events", json!(allowed.to_string())),
        (
            "host.execution",
            json!(
                "workflow_id, step_id, outcome, step_execution_id, duration_ns, conditions.available_bytes"
            ),
        ),
        (
            "host.metadata",
            json!(
                "workflow.id, workflow.source_sha256, agents.sha256, models.step_id, settings.step_timeout_seconds, system.cpu_model, conditions.available_bytes"
            ),
        ),
        ("host.context", json!(true)),
        ("logs.endpoint", json!(COLLECTOR)),
        ("logs.events", json!(recipient.to_string())),
        (
            "logs.execution",
            json!("workflow_id, step_id, outcome, provider"),
        ),
        (
            "logs.metadata",
            json!(
                "workflow.id, workflow.source_sha256, system.logical_cores, system.cpu_model, models.step_id"
            ),
        ),
    ] {
        page.values.insert(field.into(), value);
    }
    page.refresh_workflow_permissions("logs.events");
    page
}

fn grant(page: &mut SettingsPage) {
    page.values.insert("logs.logs".into(), json!(true));
    page.refresh_workflow_permissions("logs.logs");
    assert!(on(&page.values, "logs.logs"));
}

fn collector(t: &Telemetry, name: &str) -> Receiver<Pending> {
    let (tx, rx) = sync_channel(8);
    lock(&t.0.routes).workflows.get_mut(name).unwrap().sender = Some(tx);
    rx
}

fn receive(rx: &Receiver<Pending>) -> Value {
    let pending = rx.try_recv().unwrap();
    let bytes = serde_json::to_vec(pending.approved().unwrap()).unwrap();
    let text = std::str::from_utf8(&bytes).unwrap();
    for marker in [
        "private",
        "secret",
        "evidence",
        "prompt",
        "credential",
        "bruk.checkpoint.v1",
        "bruk.event.v1",
    ] {
        assert!(!text.contains(marker));
    }
    serde_json::from_slice(&bytes).unwrap()
}

#[test]
fn previews_and_independent_receivers_obey_the_host_and_their_exact_fields() {
    let dir = tempfile::tempdir().unwrap();
    let host = ModuleHost::start(ModuleHostConfig::new(dir.path()), vec![]);
    let t = &host.telemetry;
    assert!(t.workflow_routes().is_empty());
    let mut page = page(&host);
    let row = page
        .schema
        .items()
        .find(|r| r.id() == "logs.preview")
        .unwrap();
    let SettingsItem::InfoRow(row) = row else {
        panic!()
    };
    for shown in [
        COLLECTOR,
        "run.metadata",
        "workflow.source_sha256",
        "system.cpu_model",
        "publishing.documents",
        "publishing.quality_checked",
        "citations",
        "passed",
    ] {
        assert!(row.value.contains(shown), "{shown}");
    }
    for hidden in [
        "secret/workspace",
        "unapproved.label",
        "publishing.check",
        "issues",
        "logical_cores",
        "provider",
        "readability",
        "agents.sha256",
    ] {
        assert!(!row.value.contains(hidden), "{hidden}");
    }
    assert!(!on(&page.values, "logs.logs"));
    grant(&mut page);
    save(&host, &page).unwrap();
    assert!(t.route_ids().is_empty());
    let a = collector(t, LOGS);

    // A second receiver uses the same host policy, independently narrowed.
    let mut other: Value = serde_json::from_str(DOCUMENT).unwrap();
    other["events"]["publishing.quality_checked"]["fields"]
        .as_object_mut()
        .unwrap()
        .remove("criterion");
    let second = Scope::parse(
        &other.to_string(),
        "step_id, step_execution_id, duration_ns",
        "agents.sha256, models.step_id, settings.step_timeout_seconds, conditions.available_bytes",
        true,
    )
    .unwrap()
    .intersect(&scope(&page.values, "host").unwrap());
    lock(&t.0.routes).workflows.insert(
        "second".into(),
        Route::new(t, t.opaque("logs", "second"), second),
    );
    let b = collector(t, "second");
    let frozen = t.workflow_routes();
    assert_eq!(frozen.len(), 2);
    let schema: log::Declarations = serde_json::from_str(DOCUMENT).unwrap();
    let mut event: log::Record = serde_json::from_str(EVENT).unwrap();
    let log::Data::Event(e) = &mut event.data else {
        panic!()
    };
    e.fields.insert("issues".into(), log::Attribute::Count(5));
    e.execution.provider = Some("private_alias".into());
    let mut launch: log::Record = serde_json::from_str(METADATA).unwrap();
    let log::Data::Metadata(m) = &mut launch.data else {
        panic!()
    };
    m.partial = false;
    m.modules[0].version = Some("credential".into());
    t.capture_workflow_metadata(&frozen, &mut launch).unwrap();
    let serialized = serde_json::to_string(&launch).unwrap();
    assert!(!serialized.contains("credential"));
    assert!(!serialized.contains("hardware_model"));
    assert!(!serialized.contains("installed_bytes"));
    t.submit_workflow(&frozen, &launch, None);
    t.submit_workflow(&frozen, &event, Some(&schema));
    let left = &receive(&a)["data"]["run.metadata"];
    let right = &receive(&b)["data"]["run.metadata"];
    assert_eq!(
        left,
        &json!({"partial":true, "workflow":{"id":"publishing.documents","source_sha256":"a".repeat(64)}, "system":{"cpu_model":"Apple M4"}})
    );
    assert_eq!(
        right,
        &json!({"partial":true,"agents":[{"sha256":"f".repeat(64)}],"models":[{"step_id":"publishing.check"}],"settings":{"step_timeout_seconds":900},"conditions":{"observed_ns":1770000000000000000_u64,"available_bytes":8589934592_u64}})
    );
    let left = receive(&a);
    let right = receive(&b);
    assert_eq!(left["event_id"], right["event_id"]);
    assert_eq!(left["run_id"], right["run_id"]);
    assert!(left.get("trace").is_none());
    assert!(right["trace"]["span_id"].is_string());
    assert_eq!(
        left["data"]["event"]["fields"],
        json!({"criterion":{"category":"citations"},"passed":{"boolean":true}})
    );
    assert_eq!(
        right["data"]["event"]["fields"],
        json!({"passed":{"boolean":true}})
    );
    assert_eq!(
        left["data"]["event"]["execution"],
        json!({"workflow_id":"publishing.documents","outcome":"success"})
    );
    assert_eq!(
        right["data"]["event"]["execution"],
        json!({"step_id":"publishing.check","step_execution_id":"2222222222222222","duration_ns":900000000})
    );
    t.remove("second");
    t.submit_workflow(&frozen, &event, Some(&schema));
    receive(&a);
    assert!(a.try_recv().is_err() && b.try_recv().is_err());
}

#[test]
fn stale_pending_and_held_runs_cannot_cross_approval_recipient_or_profile_changes() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(MemorySettings::new());
    let secrets = Arc::new(MemoryStore::new());
    let open = |profile: &str| {
        ModuleHost::start(
            ModuleHostConfig::new(dir.path())
                .with_settings(store.clone())
                .with_secret_store(secrets.clone(), profile),
            vec![],
        )
    };
    let host = open("one");
    let mut initial = page(&host);
    initial.values.insert("logs.logs".into(), json!(true));
    assert!(
        save(&host, &initial).is_err(),
        "a toggle without review cannot grant access"
    );
    grant(&mut initial);
    save(&host, &initial).unwrap();
    let frozen = host.telemetry.workflow_routes();
    assert_eq!(frozen.len(), 1);
    host.shutdown();
    let host = open("one");
    assert_eq!(host.telemetry.workflow_routes(), frozen);
    let stale = host.telemetry_page().unwrap();
    let mut broadened = stale.clone();
    let host_fields = format!(
        "{}, system.logical_cores",
        text(&stale.values, "host.metadata")
    );
    broadened
        .values
        .insert("host.metadata".into(), json!(host_fields));
    broadened.refresh_workflow_permissions("host.metadata");
    assert!(!on(&broadened.values, "logs.logs"));
    let other = open("two");
    assert!(other.telemetry.workflow_routes().is_empty());
    assert!(save(&other, &stale).is_err());
    let event: log::Record = serde_json::from_str(EVENT).unwrap();
    let schema: log::Declarations = serde_json::from_str(DOCUMENT).unwrap();
    let t = &host.telemetry;
    let pending = || {
        let rx = collector(t, LOGS);
        t.submit_workflow(&t.workflow_routes(), &event, Some(&schema));
        rx.try_recv().unwrap()
    };
    for (field, value) in [
        ("logs.metadata", "agents.sha256,system.cpu_model"),
        ("logs.endpoint", "https://replacement.invalid/v1/logs"),
    ] {
        let item = pending();
        assert!(item.approved().is_some());
        let mut page = host.telemetry_page().unwrap();
        page.values.insert(field.into(), json!(value));
        assert!(
            save(&host, &page).is_err(),
            "an old approval cannot be reused"
        );
        page.refresh_workflow_permissions(field);
        assert!(!on(&page.values, "logs.logs"));
        grant(&mut page);
        save(&host, &page).unwrap();
        assert!(item.approved().is_none());
        assert!(!t.workflow_allows(&frozen, event.event_name()));
        assert!(save(&host, &stale).is_err());
    }
    let item = pending();
    let prior = t.workflow_routes();
    let mut page = host.telemetry_page().unwrap();
    page.values.insert("logs.logs".into(), json!(false));
    page.refresh_workflow_permissions("logs.logs");
    save(&host, &page).unwrap();
    assert!(t.workflow_routes().is_empty());
    assert!(item.approved().is_none());
    let mut page = host.telemetry_page().unwrap();
    grant(&mut page);
    save(&host, &page).unwrap();
    assert_ne!(prior, t.workflow_routes());
    let item = pending();
    let host = Arc::new(host);
    let slot = crate::ModuleHostSlot::running(host.clone());
    slot.begin_start();
    assert!(item.approved().is_none());
    assert!(host.telemetry.workflow_routes().is_empty());
    let host = open("one");
    let rx = collector(&host.telemetry, LOGS);
    host.telemetry
        .submit_workflow(&host.telemetry.workflow_routes(), &event, Some(&schema));
    let item = rx.try_recv().unwrap();
    host.stop_telemetry(true).unwrap();
    assert!(item.approved().is_none());
    assert!(save(&host, &page).is_err());
    assert!(open("one").telemetry.workflow_routes().is_empty());
}

#[test]
fn authorization_tokens_cannot_be_shared_as_categories_or_saved_as_declarations() {
    use crate::testing::OtlpReceiver;

    let dir = tempfile::tempdir().unwrap();
    let receiver = OtlpReceiver::default();
    let host = ModuleHost::start(receiver.attach(ModuleHostConfig::new(dir.path())), vec![]);
    let mut draft = page(&host);
    grant(&mut draft);
    draft
        .values
        .insert("traces.endpoint".into(), json!(OtlpReceiver::TRACES));
    save(&host, &draft).unwrap();
    let t = &host.telemetry;
    let rx = collector(t, LOGS);
    let schema = serde_json::from_str(DOCUMENT).unwrap();
    let event = serde_json::from_str(EVENT).unwrap();
    t.submit_workflow(&t.workflow_routes(), &event, Some(&schema));
    let queued = rx.try_recv().unwrap();
    assert!(queued.approved().is_some());

    // A separate signal can introduce a credential after the grant was made.
    host.test_otlp(&draft, "traces", SecretString::new("Bearer citations"))
        .unwrap();
    assert!(queued.approved().is_none());
    t.submit_workflow(&t.workflow_routes(), &event, Some(&schema));
    assert!(rx.try_recv().is_err());
    let reopened = host.telemetry_page().unwrap();
    assert!(!on(&reopened.values, "logs.logs"));
    let row = reopened.schema.items().find(|r| r.id() == "logs.preview");
    assert!(matches!(row, Some(SettingsItem::InfoRow(r)) if !r.value.contains("citations")));
    assert!(!json!(reopened.values).to_string().contains("citations"));
    save(&host, &reopened).unwrap();
    assert!(t.workflow_routes().is_empty());

    // New keys are checked before saving any pasted declarations, even with
    // no destination selected.
    let other = ModuleHost::start(ModuleHostConfig::new(dir.path().join("other")), vec![]);
    let mut draft = page(&other);
    draft
        .values
        .insert("traces.endpoint".into(), json!(OtlpReceiver::TRACES));
    let error = other
        .save_telemetry(
            &draft,
            [SecretString::new("Bearer citations"), SecretString::new("")],
        )
        .unwrap_err();
    assert!(!error.to_string().contains("citations"));
    assert!(
        !other
            .telemetry_values()
            .unwrap()
            .contains_key("host.events")
    );
}

#[test]
fn malformed_secret_and_undeclared_values_are_rejected_before_enqueue_and_rechecked_on_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let host = ModuleHost::start(ModuleHostConfig::new(dir.path()), vec![]);
    let mut page = page(&host);
    for (field, value) in [
        ("logs.metadata", "system.hardware_uuid"),
        ("logs.metadata", "system.hostname"),
        ("logs.metadata", "system.serial_number"),
        ("logs.execution", "*"),
        (
            "host.events",
            r#"{"schema_version":1,"events":{"publishing.issue":{"fields":{"payload":{"type":"category","values":["secret"]}}}}}"#,
        ),
        (
            "logs.events",
            r#"{"schema_version":1,"events":{"publishing.issue":{"fields":{"label":{"type":"category","values":[{"nested":"secret"}]}}}}}"#,
        ),
    ] {
        let mut invalid = page.clone();
        invalid.values.insert(field.into(), json!(value));
        let error = save(&host, &invalid).unwrap_err().to_string();
        assert!(!error.contains("secret"));
    }
    grant(&mut page);
    save(&host, &page).unwrap();
    let t = &host.telemetry;
    let rx = collector(t, LOGS);
    let frozen = t.workflow_routes();
    let schema: log::Declarations = serde_json::from_str(DOCUMENT).unwrap();
    let event: log::Record = serde_json::from_str(EVENT).unwrap();
    for (path, value) in [
        ("/data/event/name", json!("private.secret")),
        (
            "/data/event/fields/passed",
            json!({"boolean":{"nested":"secret"}}),
        ),
        (
            "/data/event/fields/criterion/category",
            json!("private.secret"),
        ),
        (
            "/data/event/fields/criterion/category",
            json!("secret".repeat(1000)),
        ),
        (
            "/data/event/execution",
            json!({"failure":"command: /Users/secret"}),
        ),
        (
            "/data/event/fields",
            json!({"secret":{"boolean":true},"criterion":{"category":"citations"},"passed":{"boolean":true}}),
        ),
    ] {
        let mut record = json!(event);
        *record.pointer_mut(path).unwrap() = value;
        if let Ok(value) = serde_json::from_value(record) {
            t.submit_workflow(&frozen, &value, Some(&schema));
        }
    }
    t.submit_workflow(&frozen, &event, None);
    assert!(rx.try_recv().is_err());
    t.submit_workflow(&frozen, &event, Some(&schema));
    let queued = rx.try_recv().unwrap();
    assert!(queued.approved().is_some());
    let _secret =
        t.0.redactors
            .register(Arc::new(SecretRedactor::from_raw_pairs([(
                "token".into(),
                "citations".into(),
            )])));
    assert!(queued.approved().is_none());
    t.submit_workflow(&frozen, &event, Some(&schema));
    assert!(rx.try_recv().is_err());
}

#[test]
fn a_disabled_logs_key_cannot_block_other_signals_or_follow_a_changed_address() {
    use crate::testing::OtlpReceiver;
    use factory_secrets::StoreStatus;

    let root = tempfile::tempdir().unwrap();
    let secrets = Arc::new(MemoryStore::new());
    let receiver = OtlpReceiver::default();
    let host = ModuleHost::start(
        receiver
            .attach(ModuleHostConfig::new(root.path()).with_secret_store(secrets.clone(), "test")),
        vec![],
    );
    let draft = page(&host);
    host.save_telemetry_with_logs(&draft, ["".into(), "".into(), "Bearer first_key".into()])
        .unwrap();
    let mut draft = host.telemetry_page().unwrap();
    secrets.set_status(StoreStatus::Locked);
    draft
        .values
        .insert("traces.endpoint".into(), json!(OtlpReceiver::TRACES));
    draft.values.insert("traces.traces".into(), json!(true));
    save(&host, &draft).unwrap();
    assert!(host.telemetry.health(DIRECT_TRACES).is_some());
    assert!(host.telemetry.workflow_routes().is_empty());
    secrets.set_status(StoreStatus::Available);
    let mut draft = host.telemetry_page().unwrap();
    grant(&mut draft);
    save(&host, &draft).unwrap();
    let mut draft = host.telemetry_page().unwrap();
    let changed = "https://replacement.invalid/v1/logs";
    draft.values.insert("logs.endpoint".into(), json!(changed));
    draft.refresh_workflow_permissions("logs.endpoint");
    assert!(!on(&draft.values, "logs.logs"));
    grant(&mut draft);
    save(&host, &draft).unwrap();
    assert!(secrets.is_empty());
    faults::emit(&host.telemetry);
    host.telemetry.shutdown_and_wait_for_tests();
    let request = receiver.requests.try_recv().unwrap();
    assert_eq!(request.url, changed);
    assert!(!request.headers.contains_key("authorization"));
}

#[test]
fn log_headers_follow_only_the_saved_recipient_and_never_enter_observations() {
    use crate::testing::OtlpReceiver;
    let root = tempfile::tempdir().unwrap();
    let settings = Arc::new(MemorySettings::new());
    let secrets = Arc::new(MemoryStore::new());
    let receiver = OtlpReceiver::default();
    let request = || {
        receiver
            .requests
            .recv_timeout(std::time::Duration::from_secs(4))
            .unwrap()
    };
    let open = || {
        ModuleHost::start(
            receiver.attach(
                ModuleHostConfig::new(root.path())
                    .with_settings(settings.clone())
                    .with_secret_store(secrets.clone(), "test"),
            ),
            vec![],
        )
    };
    let host = open();
    let draft = page(&host);
    let headers = |token: &str| {
        [
            "".into(),
            "".into(),
            SecretString::new(format!("Bearer {token}")),
        ]
    };
    host.save_telemetry_with_logs(&draft, headers("first_key"))
        .unwrap();
    let mut page = host.telemetry_page().unwrap();
    assert!(!on(&page.values, "logs.logs"));
    assert!(!json!(page.values).to_string().contains("first_key"));
    grant(&mut page);
    save(&host, &page).unwrap();
    let frozen = host.telemetry.workflow_routes();
    let schema = serde_json::from_str(DOCUMENT).unwrap();
    let event = serde_json::from_str(EVENT).unwrap();
    host.telemetry
        .submit_workflow(&frozen, &event, Some(&schema));
    host.telemetry.shutdown_and_wait_for_tests();
    let first = request();
    assert_eq!(first.headers["authorization"], "Bearer first_key");
    assert!(
        !String::from_utf8(first.bytes)
            .unwrap()
            .contains("first_key")
    );
    host.shutdown();
    let host = open();
    let t = &host.telemetry;
    assert_eq!(t.workflow_routes(), frozen);
    assert!(host.shared.redactors.matches_bytes(b"first_key"));
    let mut page = host.telemetry_page().unwrap();
    host.test_otlp(&page, "logs", "".into()).unwrap();
    let probe = request();
    assert_eq!(probe.body, json!({}));
    assert_eq!(probe.headers["user-agent"], "Bruk");
    assert_eq!(probe.headers["authorization"], "Bearer first_key");
    assert!(
        host.save_telemetry_with_logs(&page, headers("second_key"))
            .is_err()
    );
    page.refresh_workflow_permissions("logs.key");
    assert!(!on(&page.values, "logs.logs"));
    host.save_telemetry_with_logs(&page, headers("second_key"))
        .unwrap();
    assert!(t.workflow_routes().is_empty());
    let mut page = host.telemetry_page().unwrap();
    grant(&mut page);
    save(&host, &page).unwrap();
    let rotated = t.workflow_routes();
    assert_ne!(frozen, rotated);
    t.submit_workflow(&frozen, &event, Some(&schema));
    t.submit_workflow(&rotated, &event, Some(&schema));
    assert_eq!(request().headers["authorization"], "Bearer second_key");
    let mut page = host.telemetry_page().unwrap();
    page.values.insert("logs.forget".into(), json!(true));
    page.refresh_workflow_permissions("logs.forget");
    save(&host, &page).unwrap();
    assert!(t.workflow_routes().is_empty());
    let page = host.telemetry_page().unwrap();
    host.test_otlp(&page, "logs", "".into()).unwrap();
    assert!(!request().headers.contains_key("authorization"));
    host.test_otlp(&page, "logs", "Bearer citations".into())
        .unwrap();
    assert_eq!(request().body, json!({}));
    assert!(host.shared.redactors.matches_bytes(b"citations"));
    assert!(save(&host, &page).is_err());
    host.telemetry.shutdown_and_wait_for_tests();
    assert!(receiver.requests.try_recv().is_err());
}

mod faults;
