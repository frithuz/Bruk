//! Independent checks of Collector data shared by the packaged Archive
//! and workflow scenarios. Decode wire types before checking declarations.
use anyhow::{Context, Result, bail, ensure};
use factory_module_api::telemetry::{
    valid_id,
    workflow::{Attribute, Declarations, FieldType},
};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

pub const DEVELOPMENT: &str = include_str!("../../../../examples/workflow-events/development.json");

#[derive(Clone, Copy, PartialEq)]
pub enum Signal {
    Logs,
    Traces,
    Metrics,
}

pub fn records(batches: &[Value], signal: Signal) -> Result<Vec<&Value>> {
    let (resources, scopes, items) = match signal {
        Signal::Logs => ("resourceLogs", "scopeLogs", "logRecords"),
        Signal::Traces => ("resourceSpans", "scopeSpans", "spans"),
        Signal::Metrics => ("resourceMetrics", "scopeMetrics", "metrics"),
    };
    let mut records = vec![];
    for batch in batches {
        for resource in nonempty(batch, resources)? {
            let fields = attrs(&resource["resource"])?;
            ensure!(
                fields["service.name"] == "Bruk"
                    && (signal != Signal::Logs || fields.as_object().unwrap().len() == 1),
                "unexpected Collector resource"
            );
            for group in nonempty(resource, scopes)? {
                ensure!(
                    group["scope"]["name"] == "dev.bruk" && group["scope"]["version"] == "1",
                    "unexpected OTLP scope"
                );
                records.extend(nonempty(group, items)?);
            }
        }
    }
    Ok(records)
}

pub fn nonempty<'a>(row: &'a Value, key: &str) -> Result<&'a [Value]> {
    row[key]
        .as_array()
        .filter(|items| !items.is_empty())
        .map(Vec::as_slice)
        .with_context(|| format!("missing or empty {key}"))
}

pub fn decimal(value: &Value) -> Result<u64> {
    value
        .as_str()
        .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse().ok())
        .context("invalid OTLP decimal integer")
}

fn any_value(input: &Value) -> Result<Value> {
    let fields = input.as_object().context("invalid OTLP attribute")?;
    ensure!(fields.len() == 1, "ambiguous OTLP attribute");
    let (kind, value) = fields.iter().next().unwrap();
    Ok(match kind.as_str() {
        "intValue" => Value::from(decimal(value)?),
        "stringValue" if value.is_string() => value.clone(),
        "boolValue" if value.is_boolean() => value.clone(),
        "doubleValue" if value.is_number() => value.clone(),
        "arrayValue" => Value::Array(
            value["values"]
                .as_array()
                .context("invalid OTLP array")?
                .iter()
                .map(any_value)
                .collect::<Result<_>>()?,
        ),
        "kvlistValue" => attributes(&value["values"])?,
        _ => bail!("unexpected OTLP attribute type"),
    })
}

fn attributes(values: &Value) -> Result<Value> {
    let mut map = Map::new();
    for field in values.as_array().context("expected OTLP attributes")? {
        let key = field["key"].as_str().context("missing attribute name")?;
        ensure!(
            map.insert(key.into(), any_value(&field["value"])?)
                .is_none(),
            "repeated OTLP attribute"
        );
    }
    Ok(Value::Object(map))
}

pub fn attrs(record: &Value) -> Result<Value> {
    match record.get("attributes") {
        Some(values) => attributes(values),
        None => Ok(Value::Object(Map::new())),
    }
}

pub fn check_log(record: &Value, schema: &Declarations) -> Result<Value> {
    let data = attrs(record)?;
    let ns = decimal(&record["timeUnixNano"])?;
    ensure!(
        data["bruk.schema_version"] == 1
            && record["severityNumber"] == 9
            && record
                .get("body")
                .is_none_or(|v| v.as_object().is_some_and(Map::is_empty))
            && ns > 0
            && decimal(&record["observedTimeUnixNano"])? >= ns
            && ["bruk.run_id", "bruk.event_id"]
                .iter()
                .all(|key| data[*key].as_str().is_some_and(|id| valid_id(id, 32))),
        "invalid workflow Log envelope"
    );
    let name = record["eventName"].as_str().context("missing event name")?;
    if name == "run.metadata" {
        ensure!(
            data["bruk.provenance"] == "host_observation",
            "invalid metadata provenance"
        );
        return Ok(data);
    }
    let step = data["bruk.step_id"].as_str().context("missing step ID")?;
    ensure!(
        data["bruk.workflow_id"].as_str() == schema.workflow_id.as_deref()
            && schema.steps.values().any(|id| id == step)
            && data["bruk.step_execution_id"]
                .as_str()
                .is_some_and(|id| valid_id(id, 16)),
        "wrong workflow or step identity"
    );
    let provenance = if step == "planning.decide" {
        "operator_choice"
    } else if step.starts_with("review.")
        || matches!(step, "planning.write" | "implementation.solve")
    {
        "agent_claim"
    } else {
        "workflow_assertion"
    };
    ensure!(
        data["bruk.provenance"] == provenance
            && matches!(
                data["bruk.kind"].as_str(),
                Some("completion" | "transition")
            ),
        "wrong workflow provenance or kind"
    );
    let event = schema
        .events
        .get(name)
        .context("undeclared workflow event")?;
    let mut fields = BTreeMap::new();
    for (key, value) in data.as_object().unwrap() {
        let Some(field) = key.strip_prefix("bruk.workflow.") else {
            continue;
        };
        let kind = event
            .fields
            .get(field)
            .context("undeclared workflow field")?
            .kind;
        let string = || {
            value
                .as_str()
                .map(str::to_owned)
                .context("expected workflow string")
        };
        let parsed = match kind {
            FieldType::Category => Attribute::Category(string()?),
            FieldType::Reference => Attribute::Reference(string()?),
            FieldType::ArtifactVersion => Attribute::ArtifactVersion(string()?),
            FieldType::Boolean => {
                Attribute::Boolean(value.as_bool().context("expected workflow boolean")?)
            }
            FieldType::Count => Attribute::Count(
                value
                    .as_u64()
                    .and_then(|n| n.try_into().ok())
                    .context("expected workflow count")?,
            ),
        };
        fields.insert(field.into(), parsed);
    }
    event.validate_fields(&fields).map_err(anyhow::Error::msg)?;
    Ok(data)
}

pub fn privacy(text: &str, ordinary_reply: bool) -> Result<()> {
    ensure!(
        [
            "PRIVATE-",
            "NOTE_CANARY",
            "CREDENTIAL_CANARY",
            "Prefer underscores",
            "Unicode spaces",
            "No multiword rule",
            r#""Ada""#,
            r#""ada""#,
            "ada-lovelace",
            "transient",
            r#"{\"passed\":true,\"slices\":2}"#,
            "report.json",
            "plan.json",
            "/Users/",
            "/Library/",
            "bruk.audit",
            "signature",
            "bruk.checkpoint",
            "hardware_model",
            "serial_number",
            "host.name",
            "host.id",
            "machine_id",
            "device_id",
            "mac_address"
        ]
        .iter()
        .all(|s| !text.contains(s))
            && text.contains("ORDINARY_REPLY_CONTROL") == ordinary_reply,
        "sensitive telemetry data or missing reply control"
    );
    Ok(())
}

pub fn module_privacy(text: &str) -> Result<()> {
    ensure!(
        [
            r#""system":"#,
            r#""conditions":"#,
            "cpu_model",
            "installed_bytes",
            "available_bytes",
            "os_build"
        ]
        .iter()
        .all(|key| !text.contains(key)),
        "machine readings sent to module"
    );
    Ok(())
}
