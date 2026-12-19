//! OTLP/HTTP JSON. OTLP spells 64-bit integers as decimal strings, IDs as
//! hex, enums as numbers and uses lower camel case protobuf field names.
use super::*;
use factory_module_api::exporter::Batch;
use serde_json::{Value, json};

fn attributes(value: Value) -> Vec<Value> {
    let mut result = vec![];
    let Some(fields) = value.as_object() else {
        return result;
    };
    for (name, v) in fields {
        let key = match name.as_str() {
            "session_id" => "session.id".into(),
            "provider" => "gen_ai.provider.name".into(),
            "requested_model" => "gen_ai.request.model".into(),
            "reported_model" => "gen_ai.response.model".into(),
            _ => format!("bruk.{name}"),
        };
        let value = match v {
            Value::String(text) => json!({"stringValue":text}),
            Value::Number(number) => json!({"intValue":number.to_string()}),
            Value::Bool(b) => json!({"boolValue":b}),
            Value::Object(_) if name == "content" || name == "usage" => {
                let mut nested = attributes(v.clone());
                for a in &mut nested {
                    let k = a["key"].as_str().unwrap().trim_start_matches("bruk.");
                    a["key"] = json!(format!("{key}.{k}"));
                }
                result.extend(nested);
                continue;
            }
            _ => continue,
        };
        result.push(json!({"key":key,"value":value}));
    }
    result
}
fn span(s: &SpanData) -> Value {
    let mut fields = json!(s.fields);
    if s.fields.tokens_reported == Some(false)
        && let Some(usage) = fields["usage"].as_object_mut()
    {
        usage.retain(|name, _| !name.ends_with("_tokens"));
    }
    fields["outcome"] = json!(s.outcome);
    fields["area"] = json!(s.area);
    let mut attrs = attributes(fields);
    if let Some(cost) = s.fields.usage.as_ref().and_then(|u| u.cost_micros) {
        attrs.push(json!({"key":"bruk.cost.usd","value":{"doubleValue":cost as f64/1e6}}));
    }
    let events=s.events.iter().map(|event|json!({"name":event.operation,
        "timeUnixNano":event.time_ns.to_string(),
        "attributes":attributes(json!({"source":event.source,"outcome":event.outcome,"tokens":event.tokens,
            "input_tokens":event.input_tokens,"output_tokens":event.output_tokens,
            "cache_read_tokens":event.cache_read_tokens,"cache_write_tokens":event.cache_write_tokens,
            "reasoning_tokens":event.reasoning_tokens}))})).collect::<Vec<_>>();
    let code = match s.outcome {
        Outcome::Success => 1,
        Outcome::Failure | Outcome::Timeout | Outcome::Denied | Outcome::Refused => 2,
        _ => 0,
    };
    let mut span = json!({"traceId":s.context.trace_id,"spanId":s.context.span_id,"flags":1,
        "name":s.operation,"kind":if matches!(s.operation,Operation::HttpAttempt|Operation::ModelRequest){3}else{1},
        "startTimeUnixNano":s.start_ns.to_string(),"endTimeUnixNano":s.end_ns.to_string(),
        "attributes":attrs,"events":events,"status":{"code":code}});
    if let Some(parent) = &s.parent_id {
        span["parentSpanId"] = json!(parent)
    }
    span
}

fn metrics(records: &[Record]) -> Vec<Value> {
    // One delta per series in a batch. Aggregate parallel measurements
    // instead of emitting overlapping points for a single instrument.
    let mut series: BTreeMap<String, Vec<&Metric>> = BTreeMap::new();
    for r in records {
        if let Record::Metric(m) = r {
            let key = json!([
                m.name,
                m.operation,
                m.outcome,
                m.provider,
                m.model,
                m.role,
                m.kind
            ])
            .to_string();
            series.entry(key).or_default().push(m);
        }
    }
    let mut instruments: BTreeMap<&str, Value> = BTreeMap::new();
    for points in series.values() {
        let m = points[0];
        let sum = points.iter().map(|p| p.value).sum::<f64>();
        let mut point = json!({
            "attributes":attributes(json!({"operation":m.operation,"outcome":m.outcome,
              "provider":m.provider,"model":m.model,"role":m.role,"kind":m.kind})),
            "startTimeUnixNano":points.iter().map(|p|p.start_ns).min().unwrap().to_string(),
            "timeUnixNano":points.iter().map(|p|p.end_ns).max().unwrap().to_string()});
        let (key, shape) = match m.aggregation {
            Aggregation::Counter => {
                point["asDouble"] = json!(sum);
                (
                    "sum",
                    json!({"aggregationTemporality":1,"isMonotonic":true,"dataPoints":[]}),
                )
            }
            Aggregation::Gauge => {
                point["asDouble"] = json!(points.last().unwrap().value);
                ("gauge", json!({"dataPoints":[]}))
            }
            Aggregation::Histogram => {
                let bounds = [
                    0.001, 0.01, 0.1, 0.5, 1., 2., 5., 10., 30., 60., 300., 3600.,
                ];
                let mut counts = vec![0u64; bounds.len() + 1];
                for p in points {
                    counts[bounds.partition_point(|b| *b < p.value)] += 1;
                }
                point["count"] = json!(points.len().to_string());
                point["sum"] = json!(sum);
                point["explicitBounds"] = json!(bounds);
                point["bucketCounts"] =
                    json!(counts.iter().map(u64::to_string).collect::<Vec<_>>());
                (
                    "histogram",
                    json!({"aggregationTemporality":1,"dataPoints":[]}),
                )
            }
        };
        let metric = instruments
            .entry(&m.name)
            .or_insert_with(|| json!({"name":m.name,"unit":m.unit,(key):shape}));
        if let Some(rows) = metric[key]["dataPoints"].as_array_mut() {
            rows.push(point)
        }
    }
    instruments.into_values().collect()
}
pub(super) fn encode(batch: &Batch, traces: bool) -> Value {
    let mut attrs = vec![
        json!({"key":"service.name","value":{"stringValue":batch.resource.service_name}}),
        json!({"key":"service.version","value":{"stringValue":batch.resource.service_version}}),
    ];
    if let Some(env) = &batch.resource.environment {
        attrs.push(json!({"key":"deployment.environment.name","value":{"stringValue":env}}));
    }
    let resource = json!({"attributes":attrs});
    let scope = json!({"name":batch.scope,"version":batch.version.to_string()});
    if traces {
        let spans = batch
            .records
            .iter()
            .filter_map(|r| match r {
                Record::Trace(s) => Some(span(s)),
                _ => None,
            })
            .collect::<Vec<_>>();
        json!({"resourceSpans":[{"resource":resource,"scopeSpans":[{"scope":scope,"spans":spans}]}]})
    } else {
        json!({"resourceMetrics":[{"resource":resource,"scopeMetrics":[{"scope":scope,"metrics":metrics(&batch.records)}]}]})
    }
}
