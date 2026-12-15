//! OTLP/HTTP JSON encoding shared by Bruk and forwarding modules.
use super::LogBatch;
use crate::telemetry::workflow::{self, Attribute, Data, Record};
use serde_json::{Value, json};

impl LogBatch {
    /// Encode a validated batch as ExportLogsServiceRequest. Only the
    /// constant service name goes on the Resource. Build, environment and
    /// machine details belong exclusively to approved record attributes.
    pub fn otlp_json(&self) -> String {
        let records = self.records.iter().map(log_record).collect::<Vec<_>>();
        json!({"resourceLogs":[{
            "resource":{"attributes":[{"key":"service.name","value":{"stringValue":"Bruk"}}]},
            "scopeLogs":[{
                "scope":{"name":self.scope,"version":workflow::SCHEMA_VERSION.to_string()},
                "logRecords":records
            }]
        }]})
        .to_string()
    }
}

// OTLP AnyValue. Lists of maps preserve the correspondence of repeated
// IDs and digests even when some fields or readings have been withheld.
fn any_value(value: &Value) -> Value {
    match value {
        Value::String(s) => json!({"stringValue":s}),
        Value::Bool(b) => json!({"boolValue":b}),
        Value::Number(n) => json!({"intValue":n.to_string()}),
        Value::Array(items) => {
            json!({"arrayValue":{"values":items.iter().map(any_value).collect::<Vec<_>>()}})
        }
        Value::Object(fields) => {
            json!({"kvlistValue":{"values":fields.iter().map(|(k,v)| attr(k,v)).collect::<Vec<_>>()}})
        }
        Value::Null => unreachable!("absent workflow fields are omitted"),
    }
}

fn attr(key: &str, value: &Value) -> Value {
    json!({"key":key,"value":any_value(value)})
}

fn flatten(attrs: &mut Vec<Value>, prefix: &str, value: &Value) {
    if let Value::Object(map) = value {
        for (key, field) in map {
            let name = match (prefix, key.as_str()) {
                ("bruk", "failure") => "error.type".to_owned(),
                ("bruk", "provider") => "gen_ai.provider.name".to_owned(),
                ("bruk", "reported_model") => "gen_ai.response.model".to_owned(),
                _ => format!("{prefix}.{key}"),
            };
            flatten(attrs, &name, field);
        }
    } else if !value.is_null() {
        attrs.push(attr(prefix, value));
    }
}

fn log_record(record: &Record) -> Value {
    let mut attrs = vec![
        attr("bruk.schema_version", &json!(record.schema_version)),
        attr("bruk.run_id", &json!(record.run_id)),
        attr("bruk.event_id", &json!(record.event_id)),
    ];
    match &record.data {
        Data::Metadata(snapshot) => {
            attrs.push(attr("bruk.provenance", &json!("host_observation")));
            flatten(&mut attrs, "bruk.metadata", &json!(snapshot));
        }
        Data::Event(event) => {
            attrs.push(attr("bruk.kind", &json!(event.kind)));
            attrs.push(attr("bruk.provenance", &json!(event.provenance)));
            flatten(&mut attrs, "bruk", &json!(event.execution));
            for (name, field) in &event.fields {
                let value = match field {
                    Attribute::Count(n) => json!(n),
                    Attribute::Boolean(b) => json!(b),
                    Attribute::Category(s)
                    | Attribute::Reference(s)
                    | Attribute::ArtifactVersion(s) => json!(s),
                };
                attrs.push(attr(&format!("bruk.workflow.{name}"), &value));
            }
        }
    }
    let mut result = json!({
        "eventName":record.event_name(),
        "timeUnixNano":record.occurred_ns.to_string(),
        "observedTimeUnixNano":record.observed_ns.to_string(),
        "severityNumber":workflow::SEVERITY_NUMBER,
        "attributes":attrs
    });
    if let Some(ctx) = &record.trace {
        result["traceId"] = json!(ctx.trace_id);
        result["spanId"] = json!(ctx.span_id);
    }
    result
}
