use factory_module_api::{exporter::Batch, telemetry::Record};
use serde_json::{Value, json};

pub(super) fn encode(batch: &Batch, environment: &str) -> Value {
    let spans: Vec<_> = batch
        .records
        .iter()
        .filter_map(|r| {
            let Record::Trace(s) = r else {
                return None;
            };
            let mut span = json!({
                "traceId":s.context.trace_id,"spanId":s.context.span_id,"flags":1,
                "name":s.operation,"kind":1,
                "startTimeUnixNano":s.start_ns.to_string(),"endTimeUnixNano":s.end_ns.to_string(),
                "attributes":[{"key":"langfuse.environment","value":{"stringValue":environment}}]
            });
            if let Some(parent) = &s.parent_id {
                span["parentSpanId"] = json!(parent);
            }
            Some(span)
        })
        .collect();
    json!({"resourceSpans":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":batch.resource.service_name}}]},
        "scopeSpans":[{"scope":{"name":batch.scope,"version":batch.resource.service_version},"spans":spans}]}]})
}
