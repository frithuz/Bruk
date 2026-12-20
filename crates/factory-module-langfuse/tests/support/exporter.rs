//! The shipped module sees memory-only settings, secrets and HTTP.
use std::sync::Arc;

use factory_module_api::{
    CancelToken, HostInfo, HostServices, ModuleContext, ModuleId,
    exporter::{Ack, Batch, Exporter},
    services::{HttpMethod, SettingsScope},
    settings::SettingsMap,
    testing::{FakeHttpService, HttpFixture, MemorySecretsService, MemorySettingsStore},
};
use factory_module_langfuse::{Langfuse, MODULE_ID};
use serde_json::{Value, json};

use super::batches::ORIGIN;

pub fn send(batch: &Batch, reply: Value) -> (Ack, Value) {
    let settings = Arc::new(MemorySettingsStore::new());
    settings.set(
        SettingsScope::Global,
        SettingsMap::from([
            ("region".into(), json!("custom")),
            ("origin".into(), json!(ORIGIN)),
            ("project".into(), json!("bruk554")),
            ("environment".into(), json!("test")),
            ("api_key".into(), json!("fixture")),
        ]),
    );
    let secrets = Arc::new(MemorySecretsService::new());
    secrets.insert_picked("fixture", "OFFLINE_CANARY");
    let http = Arc::new(FakeHttpService::new());
    http.respond_to(
        HttpMethod::Post,
        &batch.destination.endpoint,
        HttpFixture::json(&reply),
    );
    let context = ModuleContext::new(
        ModuleId::from_static(MODULE_ID),
        HostInfo::new("test"),
        HostServices::unavailable()
            .with_settings(settings)
            .with_secrets(secrets)
            .with_http(http.clone()),
    );
    let ack = Langfuse.export(&context, batch, &CancelToken::new());
    let requests = http.requests();
    let [request] = requests.as_slice() else {
        panic!("expected one exporter request")
    };
    assert_eq!(request.method, HttpMethod::Post);
    assert_eq!(request.url, batch.destination.endpoint);
    assert_eq!(request.headers["Authorization"], "Bearer OFFLINE_CANARY");
    assert_eq!(request.headers["Content-Type"], "application/json");
    assert_eq!(request.headers["langfuse-project-id"], "bruk554");
    assert_eq!(request.headers["x-langfuse-ingestion-version"], "4");
    let body = request.body.as_ref().unwrap();
    assert!(!String::from_utf8_lossy(body).contains("OFFLINE_CANARY"));
    (ack, serde_json::from_slice(body).unwrap())
}

pub fn payload(batch: &Batch) -> Value {
    let (ack, body) = send(batch, json!({}));
    assert_eq!(ack, Ack::Delivered {});
    body
}
