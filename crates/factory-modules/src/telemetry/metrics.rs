//! Derive delta measurements from the same closed operations as the traces.
//! Categorize by a bounded set of model aliases per subscriber. No ID labels.
use super::*;
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct Labels(Mutex<BTreeSet<String>>);
impl Labels {
    fn bounded(&self, name: &Option<String>) -> Option<String> {
        let value = name.as_ref()?;
        let mut labels = lock(&self.0);
        if labels.len() >= 64 && !labels.contains(value) {
            return Some("other".into());
        }
        labels.insert(value.clone());
        Some(value.clone())
    }
}

impl Subscription {
    pub(super) fn measure(&self, span: &SpanData, concurrency: Option<u64>) {
        use Aggregation::*;
        use Operation::*;
        let f = &span.fields;
        // Supplemental transcript events are neither additional turns
        // nor missing usage reports.
        if matches!(f.source, Some(Source::Transcript | Source::CodexRollout)) {
            return;
        }
        let op = span.operation;
        // The provider emits a second view of ACP tools and interactions.
        // Only its model requests have no corresponding host operation.
        if f.source == Some(Source::Native) && !matches!(op, ModelRequest | Title) {
            return;
        }
        let status = span.outcome;
        let provider = self.labels.bounded(&f.provider);
        let model = self.labels.bounded(&f.reported_model);
        let point =
            |name: &str, unit: &str, aggregation: Aggregation, value: f64, kind: Option<&str>| {
                self.send(
                    Record::Metric(Metric {
                        name: name.into(),
                        unit: unit.into(),
                        aggregation,
                        value,
                        start_ns: span.start_ns,
                        end_ns: span.end_ns,
                        operation: op,
                        outcome: status,
                        provider: provider.clone(),
                        model: model.clone(),
                        role: f.role,
                        kind: kind.map(str::to_owned),
                    }),
                    None,
                );
            };
        // Each operation has its own denominator. Do not count a paused
        // segment, skipped step or background usage as a completed execution.
        if op != Usage {
            point(
                "bruk.operation.duration",
                "s",
                Histogram,
                span.end_ns.saturating_sub(span.start_ns) as f64 / 1e9,
                None,
            );
            if matches!(status, Outcome::Skipped | Outcome::Held) {
                point("bruk.operation.pauses", "{operation}", Counter, 1., None);
                return;
            }
            point("bruk.operation.completed", "{operation}", Counter, 1., None);
            if let Some(active) = f.active_ns {
                point(
                    "bruk.operation.active",
                    "s",
                    Histogram,
                    active as f64 / 1e9,
                    None,
                )
            }
            if matches!(op, Step | Prompt | HttpAttempt)
                && f.attempt.is_some_and(|attempt| attempt > 1)
            {
                point("bruk.operation.retries", "{attempt}", Counter, 1., None);
                if status == Outcome::Success {
                    point("bruk.operation.recovered", "{operation}", Counter, 1., None)
                }
            }
            if op == Tool && f.exit_code.is_some_and(|code| code != 0) {
                point("bruk.command.nonzero", "{command}", Counter, 1., None);
            }
            if let Some(n) = concurrency {
                point(
                    "bruk.child.concurrent",
                    "{agent}",
                    Histogram,
                    n as f64,
                    None,
                )
            }
            if op == Turn {
                point(
                    "bruk.provider.outcome",
                    "{turn}",
                    Counter,
                    1.,
                    Some(f.provider_outcome.unwrap_or(Outcome::Unknown).as_str()),
                );
            }
        }
        // Breakdown events, native requests, inclusive steps and usage
        // snapshots do not own charges.
        if !matches!(op, Turn | Usage) && !(op == ModelRequest && f.source == Some(Source::Module))
        {
            return;
        }
        let Some(usage) = &f.usage else {
            point(
                "bruk.usage.coverage",
                "{report}",
                Counter,
                1.,
                Some("unknown"),
            );
            return;
        };
        if usage.scope == factory_module_api::agent::UsageScope::SessionTotal {
            return;
        }
        point(
            "bruk.usage.coverage",
            "{report}",
            Counter,
            1.,
            Some(if f.incomplete { "partial" } else { "complete" }),
        );
        for (name, n) in [
            ("input", usage.input_tokens),
            ("cache_read", usage.cache_read_tokens),
            ("cache_write", usage.cache_write_tokens),
            ("output", usage.output_tokens),
            ("reasoning", usage.reasoning_tokens),
        ] {
            if n > 0
                || f.tokens_reported != Some(false) && usage.total_tokens() == 0 && name == "input"
            {
                point(
                    "bruk.usage.tokens",
                    "{token}",
                    Counter,
                    n as f64,
                    Some(name),
                );
            }
        }
        if let Some(cost) = usage.cost_micros {
            point(
                "bruk.usage.cost",
                "USD",
                Counter,
                cost as f64 / 1e6,
                Some(if usage.cost_is_estimate {
                    "estimated"
                } else {
                    "reported"
                }),
            );
        } else {
            point("bruk.cost.unknown", "{report}", Counter, 1., None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::FakeClock;
    use factory_module_api::agent::{UsageReport, UsageScope};
    use std::time::Duration;
    #[test]
    fn metrics_only_agree_with_trace_usage_and_do_not_charge_native_or_inclusive_rows() {
        let clock = FakeClock::new();
        let t = Telemetry::new("1", Path::new("one"), clock.clone().into());
        let traces = t.record_with(
            "traces",
            Grant {
                traces: true,
                ..Grant::default()
            },
        );
        let metrics = t.record_with(
            "metrics",
            Grant {
                metrics: true,
                ..Grant::default()
            },
        );
        let run = t.start(Operation::Run);
        let mut failed = run.child(Operation::Step);
        failed.fields().attempt = Some(1);
        failed.finish(Outcome::Failure);
        let mut step = run.child(Operation::Step);
        step.fields().attempt = Some(2);
        let usage = UsageReport::new(UsageScope::Turn)
            .with_input_tokens(70)
            .with_cache_read_tokens(30)
            .with_output_tokens(13)
            .with_reasoning_tokens(7);
        let mut lead = step.child(Operation::Turn);
        let mut tool = lead.child(Operation::Tool);
        tool.fields().exit_code = Some(7);
        tool.finish(Outcome::Failure);
        let mut native = lead.child(Operation::ModelRequest);
        native.fields().source = Some(Source::Native);
        native.fields().usage = Some(usage.clone());
        native.finish(Outcome::Success);
        let mut child = lead.child(Operation::Delegation);
        child.fields().role = Some(Role::Child);
        let mut helper = child.child(Operation::Turn);
        helper.fields().usage = Some(usage.clone());
        let mut sibling = child.child(Operation::Turn);
        sibling.fields().incomplete = true;
        sibling.finish(Outcome::Cancelled);
        helper.finish(Outcome::Success);
        child.finish(Outcome::Success);
        clock.advance(Duration::from_secs(3));
        lead.fields().usage = Some(
            usage
                .clone()
                .with_input_tokens(310)
                .with_cost_micros(1392)
                .with_cost_is_estimate(true),
        );
        lead.finish(Outcome::Success);
        step.fields().usage = Some(usage);
        step.finish(Outcome::Success);
        run.finish(Outcome::Success);
        let records = metrics.records();
        assert!(metrics.spans().is_empty());
        let sum = |name: &str, op: Operation| {
            records
                .iter()
                .filter_map(|r| match r {
                    Record::Metric(m) if m.name == name && m.operation == op => Some(m.value),
                    _ => None,
                })
                .sum::<f64>()
        };
        assert_eq!(sum("bruk.operation.completed", Operation::Step), 2.);
        assert_eq!(sum("bruk.operation.recovered", Operation::Step), 1.);
        assert_eq!(sum("bruk.operation.duration", Operation::Run), 3.);
        assert_eq!(sum("bruk.command.nonzero", Operation::Tool), 1.);
        assert_eq!(sum("bruk.usage.tokens", Operation::Turn), 480.);
        assert_eq!(sum("bruk.usage.cost", Operation::Turn), 0.001392);
        assert_eq!(sum("bruk.cost.unknown", Operation::Turn), 1.);
        assert_eq!(sum("bruk.child.concurrent", Operation::Turn), 3.);
        assert_eq!(sum("bruk.operation.completed", Operation::ModelRequest), 0.);
        let root = traces.spans().pop().unwrap();
        assert!(
            !serde_json::to_string(&records)
                .unwrap()
                .contains(&root.context.trace_id)
        );
    }
}

#[test]
fn delta_otlp_rolls_up_parallel_samples_in_a_single_series() {
    use factory_module_api::exporter::{Batch, Destination};
    let t = Telemetry::default();
    let sink = t.record_with(
        "delta",
        Grant {
            metrics: true,
            ..Grant::default()
        },
    );
    for _ in 0..2 {
        let mut s = t.start(Operation::Turn);
        s.fields().reported_model = Some("gpt-6.2-sol".into());
        s.finish(Outcome::Success);
    }
    let batch = Batch {
        version: SCHEMA_VERSION,
        resource: t.resource().clone(),
        scope: SCOPE.into(),
        destination: Destination {
            endpoint: String::new(),
            project: String::new(),
        },
        records: sink.records(),
    };
    let data = otlp::encode(&batch, false);
    let metrics = data["resourceMetrics"][0]["scopeMetrics"][0]["metrics"]
        .as_array()
        .unwrap();
    let metric = |name: &str| metrics.iter().find(|m| m["name"] == name).unwrap();
    let durations = &metric("bruk.operation.duration")["histogram"];
    assert_eq!(durations["aggregationTemporality"], 1);
    assert_eq!(durations["dataPoints"][0]["count"], "2");
    assert_eq!(
        metric("bruk.operation.completed")["sum"]["dataPoints"][0]["asDouble"],
        2.0
    );
    assert_eq!(
        metric("bruk.usage.coverage")["sum"]["dataPoints"][0]["asDouble"],
        2.0
    );
}
