//! A standalone exporter using only the SDK and its public module API.
//! Bruk performs the POST, interprets retry responses and owns cancellation.
use api::{
    ModuleContext, ModuleError,
    exporter::{Ack, Batch, Contribution, Destination, Exporter, FEATURE},
    services::SettingsScope,
    settings::{Field, FieldKind, SettingsSchema, SettingsSection},
    telemetry::{Record, SCHEMA_VERSION},
};
use factory_module_sdk::{api, run_with_features};
use serde_json::{Value, json};
use std::sync::Arc;

const SIGNALS: Contribution = Contribution {
    version: SCHEMA_VERSION,
    traces: true,
    metrics: true,
    links: false,
};
const PORT: &str = "4319";
struct Relay;

fn main() -> Result<(), factory_module_sdk::RpcError> {
    run_with_features(Relay, &[FEATURE], &[FEATURE])
}

impl api::Module for Relay {
    fn manifest(&self) -> api::ModuleManifest {
        api::ModuleManifest::new(
            api::ModuleId::from_static("acme.relay"),
            "Local telemetry relay",
            env!("CARGO_PKG_VERSION"),
        )
        .with_settings_pane()
        .with_exporter(SIGNALS)
        .with_capability(api::Capability::Settings)
        .with_capability(api::Capability::network(["127.0.0.1"]))
    }
    fn settings_handler(&self) -> Option<Arc<dyn api::ModuleSettingsHandler>> {
        Some(Arc::new(Relay))
    }
    fn exporter(&self) -> Option<Arc<dyn Exporter>> {
        Some(Arc::new(Relay))
    }
}
impl api::ModuleSettingsHandler for Relay {
    fn settings_schema(&self, _: &ModuleContext) -> Result<SettingsSchema, ModuleError> {
        Ok(SettingsSchema::new().with_section(
            SettingsSection::new("receiver", "Loopback receiver")
                .with_item(Field::new("port", "HTTP port", FieldKind::text()).with_default(PORT)),
        ))
    }
}
impl Exporter for Relay {
    fn destination(&self, ctx: &ModuleContext) -> Result<Option<Destination>, ModuleError> {
        let settings = ctx.settings().load(SettingsScope::Global)?;
        let port = settings.get("port").and_then(Value::as_str).unwrap_or(PORT);
        let port =
            port.parse::<u16>().ok().filter(|p| *p > 0).ok_or_else(|| {
                ModuleError::invalid_input("Choose a local port from 1 to 65535.")
            })?;
        Ok(Some(Destination {
            endpoint: format!("http://127.0.0.1:{port}/records"),
            project: "local".into(),
        }))
    }

    fn export(&self, _: &ModuleContext, batch: &Batch, cancel: &api::CancelToken) -> Ack {
        if cancel.is_cancelled() || !batch.valid(SIGNALS) {
            return Ack::Rejected {};
        }
        // This payload intentionally ignores all content, labels and headers.
        // Only the host's usage metric owns a token count.
        let rows:Vec<_>=batch.records.iter().map(|record|match record{
            Record::Trace(s)=>json!({"trace":s.context.trace_id,"span":s.context.span_id,"parent":s.parent_id,"operation":s.operation,"outcome":s.outcome}),
            Record::Metric(m)=>json!({"measure":m.name,"unit":m.unit,"amount":m.value,"kind":m.kind,"operation":m.operation})
        }).collect();
        Ack::Post {
            json: json!({"rows":rows}).to_string(),
        }
    }
}
