//! The SDK peer and direct sender post the same observations to different
//! loopback receivers with independently narrowed grants.
use super::*;
use factory_module_api::{
    exporter::{self, Ack, Destination, Exporter, LogBatch},
    telemetry::workflow,
};
use factory_modules::MemorySettings;
use serde_json::Value;

use factory_test_support::Receiver;

pub(super) const FEATURES: &[&str] = &[exporter::LOGS_FEATURE];
const ID: &str = "acme.logs";
const INTERRUPTED: &str = "99999999999999999999999999999999";
const SCHEMA: &str = include_str!("../../../../examples/workflow-events/document.json");

pub(super) struct Probe;
impl Module for Probe {
    fn manifest(&self) -> ModuleManifest {
        ModuleManifest::new(ModuleId::from_static(ID), "Logs relay", "1")
            .with_capability(Capability::Settings)
            .with_capability(Capability::network(["127.0.0.1"]))
            .with_exporter(exporter::Contribution::logs())
    }

    fn exporter(&self) -> Option<Arc<dyn Exporter>> {
        Some(Arc::new(Self))
    }
}

impl Exporter for Probe {
    fn destination(&self, ctx: &ModuleContext) -> Result<Option<Destination>, ModuleError> {
        let settings = ctx.settings().load(SettingsScope::Global)?;
        Ok(Some(Destination {
            endpoint: settings["endpoint"].as_str().unwrap().to_owned(),
            project: "synthetic".into(),
        }))
    }
    fn export_logs(
        &self,
        _: &ModuleContext,
        batch: &LogBatch,
        _: &CancelToken,
    ) -> Result<Ack, ModuleError> {
        if batch.records[0].event_id == INTERRUPTED {
            return Err(ModuleError::Interrupted);
        }
        let logical = json!(batch).to_string();
        for private in [
            "credential",
            "private",
            "cpu_model",
            "criterion",
            "source_sha256",
            "signature",
        ] {
            assert!(!logical.contains(private));
        }
        Ok(Ack::Post {
            json: batch.otlp_json(),
        })
    }
}

fn received(receiver: &Receiver, count: usize) -> Vec<Value> {
    let mut records = Vec::new();
    while records.len() < count {
        let request = receiver
            .request(std::time::Duration::from_secs(20))
            .unwrap();
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, "/v1/logs");
        assert_eq!(request.http_minor, 1);
        assert_eq!(request.header("user-agent"), Some("Bruk"));
        for (name, value) in &request.headers {
            let header = format!("{name}: {value}").to_ascii_lowercase();
            assert!(!header.contains("bruk/"));
            assert!(!header.contains("authorization"));
        }
        assert!(request.header("authorization").is_none());
        let text = std::str::from_utf8(&request.body).unwrap();
        for marker in [
            "private",
            "credential",
            "signature",
            "hardware_model",
            "file_contents",
            "service.version",
        ] {
            assert!(!text.contains(marker));
        }
        let wire: Value = serde_json::from_slice(&request.body).unwrap();
        let logs = &wire["resourceLogs"][0]["scopeLogs"][0];
        assert_eq!(logs["scope"], json!({"name":"dev.bruk","version":"1"}));
        records.extend_from_slice(logs["logRecords"].as_array().unwrap());
    }
    assert_eq!(records.len(), count);
    records
}

fn attr<'a>(record: &'a Value, name: &str) -> &'a Value {
    &record["attributes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|kv| kv["key"] == name)
        .unwrap()["value"]
}

fn exercise(remote: bool) {
    let root = tempfile::tempdir().unwrap();
    let direct = Receiver::start();
    let module = Receiver::start();
    let settings = Arc::new(MemorySettings::new());
    settings
        .save(
            &ModuleId::from_static(ID),
            SettingsScope::Global,
            &SettingsMap::from([(
                "endpoint".into(),
                json!(format!("http://{}/v1/logs", module.address)),
            )]),
        )
        .unwrap();
    let host = Arc::new(ModuleHost::start(
        ModuleHostConfig::new(root.path()).with_settings(settings),
        if remote {
            vec![]
        } else {
            vec![Arc::new(Probe)]
        },
    ));
    if remote {
        install(&host, root.path(), "logs-peer", &Probe);
        start_peer(&host);
    } else {
        host.set_module_enabled(ID, true).unwrap();
    }
    let t = &host.telemetry;
    assert!(t.workflow_routes().is_empty());
    let mut page = host.telemetry_page().unwrap();
    page.schema.validate().unwrap();
    assert!(page.schema.field("module.acme.logs.traces").is_none());
    let mut narrow: Value = serde_json::from_str(SCHEMA).unwrap();
    narrow["events"]["publishing.quality_checked"]["fields"]
        .as_object_mut()
        .unwrap()
        .remove("criterion");
    for (key, val) in [
        ("enabled", json!(true)),
        ("host.logs", json!(true)),
        ("host.events", json!(SCHEMA)),
        ("host.context", json!(true)),
        (
            "host.execution",
            json!("step_id,step_execution_id,duration_ns,reported_model,failure"),
        ),
        (
            "host.metadata",
            json!(
                "system.cpu_model,system.logical_cores,agents.sha256,workflow.source_sha256,conditions.available_bytes,settings.step_timeout_seconds"
            ),
        ),
        (
            "logs.endpoint",
            json!(format!("http://{}/v1/logs", direct.address)),
        ),
        ("logs.events", json!(SCHEMA)),
        (
            "logs.execution",
            json!("step_execution_id,duration_ns,reported_model,failure"),
        ),
        (
            "logs.metadata",
            json!(
                "system.cpu_model,system.logical_cores,workflow.source_sha256,conditions.available_bytes"
            ),
        ),
        ("module.acme.logs.events", json!(narrow.to_string())),
        ("module.acme.logs.execution", json!("step_id,duration_ns")),
        (
            "module.acme.logs.metadata",
            json!("agents.sha256,conditions.available_bytes,settings.step_timeout_seconds"),
        ),
        ("module.acme.logs.context", json!(true)),
    ] {
        page.values.insert(key.into(), val);
    }
    page.refresh_workflow_permissions("logs.endpoint");
    for switch in ["logs.logs", "module.acme.logs.logs"] {
        page.values.insert(switch.into(), json!(true));
        page.refresh_workflow_permissions(switch);
    }
    host.save_telemetry(&page, Default::default()).unwrap();
    assert!(t.route_ids().is_empty());
    let routes = t.workflow_routes();
    assert_eq!(routes.len(), 2);
    let schema = serde_json::from_str(SCHEMA).unwrap();
    let mut launch: workflow::Record = serde_json::from_str(include_str!(
        "../../../../examples/workflow-events/metadata.json"
    ))
    .unwrap();
    let workflow::Data::Metadata(m) = &mut launch.data else {
        panic!()
    };
    m.modules[0].version = Some("credential".into());
    m.system.as_mut().unwrap().hardware_model = Some("private".into());
    m.partial = false;
    let mut event: workflow::Record = serde_json::from_str(include_str!(
        "../../../../examples/workflow-events/occurrence.json"
    ))
    .unwrap();
    let workflow::Data::Event(e) = &mut event.data else {
        panic!()
    };
    e.execution.reported_model = Some("editor-v1".into());
    e.execution.provider = Some("private".into());
    e.fields
        .insert("issues".into(), workflow::Attribute::Count(7));
    t.submit_workflow(&routes, &launch, None);
    t.submit_workflow(&routes, &event, Some(&schema));
    let left = received(&direct, 2);
    let right = received(&module, 2);
    for logs in [&left, &right] {
        assert_eq!(logs[0]["eventName"], "run.metadata");
        assert_eq!(
            attr(&logs[0], "bruk.event_id")["stringValue"],
            launch.event_id
        );
        assert_eq!(
            attr(&logs[0], "bruk.metadata.partial"),
            &json!({"boolValue":true})
        );
        assert_eq!(
            attr(&logs[0], "bruk.metadata.conditions.available_bytes"),
            &json!({"intValue":"8589934592"})
        );
        assert_eq!(
            attr(&logs[0], "bruk.metadata.conditions.observed_ns")["intValue"],
            "1770000000000000000"
        );
        for log in logs {
            assert_eq!(attr(log, "bruk.run_id")["stringValue"], event.run_id);
            assert_eq!(log["severityNumber"], 9);
            assert!(log.get("body").is_none());
        }
        let log = &logs[1];
        assert_eq!(log["eventName"], "publishing.quality_checked");
        assert_eq!(log["timeUnixNano"], "1770000001000000000");
        assert_eq!(log["observedTimeUnixNano"], "1770000001001000000");
        assert_eq!(attr(log, "bruk.event_id")["stringValue"], event.event_id);
        assert_eq!(attr(log, "bruk.workflow.issues"), &json!({"intValue":"7"}));
        assert_eq!(
            attr(log, "bruk.workflow.passed"),
            &json!({"boolValue":true})
        );
        assert_eq!(
            attr(log, "bruk.provenance")["stringValue"],
            "workflow_assertion"
        );
        assert_eq!(attr(log, "bruk.duration_ns")["intValue"], "900000000");
    }
    assert_eq!(
        attr(&left[0], "bruk.metadata.workflow.source_sha256")["stringValue"],
        "a".repeat(64)
    );
    assert_eq!(
        attr(&left[0], "bruk.metadata.system.logical_cores")["intValue"],
        "10"
    );
    assert_eq!(
        attr(&left[1], "gen_ai.response.model")["stringValue"],
        "editor-v1"
    );
    assert!(left[1].get("traceId").is_none());
    assert!(!json!(left).to_string().contains("agents"));
    assert_eq!(
        attr(&right[0], "bruk.metadata.agents")["arrayValue"]["values"][0]["kvlistValue"]["values"]
            [0],
        json!({"key":"sha256","value":{"stringValue":"f".repeat(64)}})
    );
    assert_eq!(
        attr(&right[0], "bruk.metadata.settings.step_timeout_seconds")["intValue"],
        "900"
    );
    assert_eq!(right[1]["traceId"], event.run_id);
    assert_eq!(right[1]["spanId"], "2222222222222222");
    assert!(!json!(right).to_string().contains("editor-v1"));
    let mut interrupted = event.clone();
    interrupted.event_id = INTERRUPTED.into();
    t.submit_workflow(&routes, &interrupted, Some(&schema));
    assert_eq!(
        attr(&received(&direct, 1)[0], "bruk.event_id")["stringValue"],
        INTERRUPTED
    );
    let start = std::time::Instant::now();
    loop {
        let health = t.workflow_health(ID).unwrap();
        assert_eq!((health.rejected, health.retries), (0, 0));
        if health.uncertain == 1 {
            break;
        }
        assert!(start.elapsed() < WAIT, "{health:?}");
        CancelToken::new().wait_timeout(Duration::from_millis(10));
    }
    let mut revoke = host.telemetry_page().unwrap();
    if remote {
        // Re-approving a package with the same ID and destination cannot
        // give an old form authority to restore its Logs subscription.
        let id = ModuleId::from_static(ID);
        host.revoke_package(&id).unwrap();
        host.approve_package(&host.review_package(&id).unwrap())
            .unwrap();
        start_peer(&host);
        assert!(host.save_telemetry(&revoke, Default::default()).is_err());
    } else {
        revoke
            .values
            .insert("module.acme.logs.logs".into(), json!(false));
        revoke.refresh_workflow_permissions("module.acme.logs.logs");
        host.save_telemetry(&revoke, Default::default()).unwrap();
    }
    assert_eq!(t.workflow_routes().len(), 1);
    t.submit_workflow(&routes, &event, Some(&schema));
    assert_eq!(received(&direct, 1), left[1..]);
    host.shutdown();
    direct.finish();
    module.finish();
}

pub(super) fn parity() {
    exercise(false);
    exercise(true);
}
