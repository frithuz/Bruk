//! Compare what actually reached the direct and SDK destinations. Requests
//! from different workers may be batched and received in different orders.
use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use super::delivery::{Delivery, attribute};

fn string(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|s| !s.is_empty())
        .context("missing telemetry field")
}

#[derive(Clone, Copy, Eq, PartialEq)]
struct Span<'a> {
    trace: &'a str,
    parent: Option<&'a str>,
    operation: &'a str,
    outcome: &'a str,
}

#[derive(Default)]
struct Route<'a> {
    spans: HashMap<&'a str, Span<'a>>,
    // Instrument, unit, operation and kind are preserved by the relay.
    metrics: HashMap<(&'a str, &'a str, &'a str, Option<&'a str>), f64>,
}

fn after_approval(operation: &str) -> bool {
    matches!(
        operation,
        "wait.approval"
            | "workflow.gate"
            | "workflow.join"
            | "workflow.cleanup"
            | "workflow.execute"
            | "workflow.run"
    ) || operation.starts_with("chat.")
        || operation.starts_with("agent.")
}

impl<'a> Route<'a> {
    fn same_metrics(&self, other: &Self) -> Result<()> {
        ensure!(
            self.metrics.len() == other.metrics.len()
                && self.metrics.iter().all(|(key, value)| other
                    .metrics
                    .get(key)
                    .is_some_and(|n| (n - value).abs() < 1e-9)),
            "inconsistent metrics"
        );
        Ok(())
    }

    fn add_span(&mut self, id: &'a str, span: Span<'a>) -> Result<()> {
        ensure!(self.spans.insert(id, span).is_none(), "duplicate span");
        Ok(())
    }

    fn direct(&mut self, delivery: &'a Delivery) -> Result<()> {
        for row in &delivery.spans {
            let start = string(&row["startTimeUnixNano"])?.parse::<u64>()?;
            let end = string(&row["endTimeUnixNano"])?.parse::<u64>()?;
            ensure!(start <= end, "negative duration");
            self.add_span(
                string(&row["spanId"])?,
                Span {
                    trace: string(&row["traceId"])?,
                    parent: row.get("parentSpanId").map(string).transpose()?,
                    operation: string(&row["name"])?,
                    outcome: string(attribute(row, "bruk.outcome").context("missing outcome")?)?,
                },
            )?;
        }
        for metric in &delivery.metrics {
            let name = string(&metric["name"])?;
            let unit = string(&metric["unit"])?;
            let (series, field) = if let Some(sum) = metric.get("sum") {
                (sum, "asDouble")
            } else {
                (&metric["histogram"], "sum")
            };
            for point in series["dataPoints"]
                .as_array()
                .context("missing metric points")?
            {
                for label in point["attributes"].as_array().context("missing labels")? {
                    ensure!(
                        matches!(
                            string(&label["key"])?,
                            "bruk.operation"
                                | "bruk.outcome"
                                | "gen_ai.provider.name"
                                | "bruk.model"
                                | "bruk.role"
                                | "bruk.kind"
                        ),
                        "private metric label"
                    );
                }
                let op = string(attribute(point, "bruk.operation").context("missing operation")?)?;
                let kind = attribute(point, "bruk.kind").map(string).transpose()?;
                let amount = point[field].as_f64().context("missing metric amount")?;
                *self.metrics.entry((name, unit, op, kind)).or_default() += amount;
            }
        }
        Ok(())
    }

    fn forwarded(&mut self, delivery: &'a Delivery) -> Result<()> {
        for row in &delivery.rows {
            ensure!(
                row.as_object().is_some_and(|o| o.len() == 5),
                "unexpected relay fields"
            );
            if let Some(id) = row.get("span") {
                let parent = row.get("parent").context("missing parent field")?;
                self.add_span(
                    string(id)?,
                    Span {
                        trace: string(&row["trace"])?,
                        parent: if parent.is_null() {
                            None
                        } else {
                            Some(string(parent)?)
                        },
                        operation: string(&row["operation"])?,
                        outcome: string(&row["outcome"])?,
                    },
                )?;
            } else {
                let kind = row.get("kind").context("missing kind")?;
                let key = (
                    string(&row["measure"])?,
                    string(&row["unit"])?,
                    string(&row["operation"])?,
                    if kind.is_null() {
                        None
                    } else {
                        Some(string(kind)?)
                    },
                );
                *self.metrics.entry(key).or_default() +=
                    row["amount"].as_f64().context("missing relay amount")?;
            }
        }
        Ok(())
    }

    fn check_tree(&self) -> Result<()> {
        let mut roots = HashSet::new();
        for (id, span) in &self.spans {
            let mut current = span;
            let mut seen = HashSet::from([*id]);
            while let Some(parent) = current.parent {
                ensure!(seen.insert(parent), "cycle in trace");
                current = self.spans.get(parent).context("missing parent")?;
                ensure!(span.trace == current.trace, "foreign parent");
            }
            if span.parent.is_none() {
                ensure!(roots.insert(span.trace), "duplicate trace root");
            }
        }
        Ok(())
    }

    fn complete(&self, workflow_outcome: &str) -> Result<()> {
        self.check_tree()?;
        let mut workflow = 0;
        let mut chats = 0;
        for span in self.spans.values().filter(|s| s.parent.is_none()) {
            match (span.operation, span.outcome) {
                ("workflow.run", outcome) if outcome == workflow_outcome => workflow += 1,
                ("chat.turn", "success") => chats += 1,
                _ => bail!("unexpected root or outcome"),
            }
        }
        ensure!(
            (workflow, chats) == (1, 2),
            "missing workflow or chat roots"
        );
        ensure!(
            self.spans
                .values()
                .filter(|s| s.operation == "workflow.lane")
                .count()
                == 2,
            "parallel lanes"
        );
        ensure!(
            self.spans.values().any(|s| s.operation == "wait.approval"),
            "approval missing"
        );
        self.check_metrics(true)
    }

    fn check_metrics(&self, chats: bool) -> Result<()> {
        let mut tokens = [0., 0.];
        let mut completed = 0.;
        let mut cost = 0.;
        let mut unknown = 0.;
        for (&(name, unit, op, kind), &n) in &self.metrics {
            ensure!(n >= 0., "negative metric");
            if !chats {
                ensure!(
                    !op.starts_with("chat.") && !op.starts_with("agent."),
                    "unexpected chat metric"
                );
            }
            match name {
                "bruk.usage.tokens" => {
                    ensure!(chats && unit == "{token}", "unexpected token metric");
                    match kind {
                        Some("input") => tokens[0] += n,
                        Some("output") => tokens[1] += n,
                        _ => bail!("unexpected token kind"),
                    }
                }
                "bruk.usage.cost" => {
                    ensure!(
                        unit == "USD" && kind == Some("estimated"),
                        "unexpected cost metric"
                    );
                    cost += n;
                }
                "bruk.cost.unknown" => unknown += n,
                "bruk.operation.completed" => completed += n,
                _ => {}
            }
        }
        ensure!(completed > 0., "missing completed-operation metrics");
        if chats {
            ensure!(tokens == [200., 40.], "wrong token total");
            ensure!(
                cost == 0.012345 && unknown == 1.,
                "wrong reported or missing cost"
            );
        }
        Ok(())
    }

    fn stopped(&self, active: &Self) -> Result<()> {
        // Revocation happens during the approval wait, before either chat.
        // Even a child span from a later chat would cross the revoked grant.
        let workflow = active
            .spans
            .values()
            .find(|s| s.operation == "workflow.run")
            .context("missing workflow")?
            .trace;
        // The wait, its containing step and that step's lane all close only
        // after approval. The other lane may already have finished.
        let mut pending = active
            .spans
            .iter()
            .find(|(_, s)| s.operation == "wait.approval");
        while let Some((id, span)) = pending {
            ensure!(
                !self.spans.contains_key(id),
                "revoked route received approval"
            );
            pending = span.parent.and_then(|p| active.spans.get_key_value(p));
        }
        ensure!(
            !self.spans.is_empty()
                && self.spans.len() < active.spans.len()
                && self.spans.iter().all(|(id, span)| span.parent.is_some()
                    && span.trace == workflow
                    && !after_approval(span.operation)
                    && active.spans.get(id) == Some(span))
                && self.metrics.iter().all(|(key, n)| !after_approval(key.2)
                    && active
                        .metrics
                        .get(key)
                        .is_some_and(|total| *n <= total + 1e-9)),
            "revoked route did not stop"
        );
        self.check_metrics(false)
    }
}

fn details(spans: &[Value]) -> Result<()> {
    ensure!(
        spans.iter().any(|s| s["name"] == "workflow.shell"
            && s["status"]["code"] == 2
            && attribute(s, "bruk.exit_code").and_then(Value::as_str) == Some("7")),
        "failure missing"
    );
    ensure!(
        spans.iter().any(|s| s["name"] == "workflow.step"
            && s["status"]["code"] == 1
            && attribute(s, "bruk.attempt").and_then(Value::as_str) == Some("2")),
        "retry missing"
    );
    chat_details(spans)
}

fn chat_details(spans: &[Value]) -> Result<()> {
    let sessions: Vec<_> = spans
        .iter()
        .filter(|s| s["name"] == "chat.turn")
        .map(|s| attribute(s, "session.id").and_then(Value::as_str))
        .collect();
    ensure!(
        sessions.len() == 2
            && sessions[0].is_some_and(|s| !s.is_empty())
            && sessions[0] == sessions[1],
        "chat grouping"
    );
    let turns: Vec<_> = spans.iter().filter(|s| s["name"] == "agent.turn").collect();
    ensure!(
        turns.len() == 2
            && turns
                .iter()
                .all(|s| ["gen_ai.request.model", "gen_ai.response.model"]
                    .iter()
                    .all(|key| attribute(s, key)
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.is_empty()))),
        "model coverage"
    );
    ensure!(
        turns
            .iter()
            .filter(|s| attribute(s, "bruk.cost.usd").is_none())
            .count()
            == 1
            && turns
                .iter()
                .any(
                    |s| attribute(s, "bruk.usage.cost_is_estimate").and_then(Value::as_bool)
                        == Some(true)
                        && attribute(s, "bruk.cost.usd").and_then(Value::as_f64) == Some(0.012345)
                ),
        "cost semantics"
    );
    Ok(())
}

/// The viewer can be revoked mid-trace. The other two destinations should
/// still observe all roots, including work completed after revocation.
pub(super) fn independent_routes(delivery: &Delivery, tokens: u64) -> Result<()> {
    let mut direct = Route::default();
    let mut forwarded = Route::default();
    direct.direct(delivery)?;
    forwarded.forwarded(delivery)?;
    ensure!(direct.spans == forwarded.spans, "direct and relay differ");
    direct.same_metrics(&forwarded)?;
    for route in [&direct, &forwarded] {
        let total: f64 = route
            .metrics
            .iter()
            .filter(|(key, _)| key.0 == "bruk.usage.tokens")
            .map(|(_, amount)| *amount)
            .sum();
        ensure!(total == tokens as f64, "inconsistent token total");
    }
    direct.check_tree()
}

pub(super) fn compare(case: &str, delivery: &Delivery, requests: usize) -> Result<Value> {
    let mut direct = Route::default();
    let mut forwarded = Route::default();
    direct.direct(delivery)?;
    forwarded.forwarded(delivery)?;
    if matches!(
        case,
        "denied" | "busy" | "slow" | "cancel" | "reset" | "rotate"
    ) {
        ensure!(
            !direct.spans.is_empty() && !direct.metrics.is_empty(),
            "outage was not exercised"
        );
        match case {
            "reset" => {
                ensure!(
                    direct
                        .spans
                        .values()
                        .all(|s| s.parent.is_some() && !after_approval(s.operation))
                        && direct.metrics.keys().all(|key| !after_approval(key.2)),
                    "delivery after reset"
                );
                direct.check_metrics(false)?;
            }
            "rotate" => {
                // In-flight parents do not transfer to a replacement grant.
                // Only the two subsequent chats have complete trace trees.
                let traces = direct
                    .spans
                    .values()
                    .map(|s| s.trace)
                    .collect::<HashSet<_>>();
                ensure!(traces.len() == 3, "missing traces across rotation");
                chat_details(&delivery.spans)?;
                direct.check_metrics(true)?;
            }
            "cancel" => {
                direct.complete("cancelled")?;
                details(&delivery.spans)?;
            }
            _ => {}
        }
        return Ok(json!({"requests":requests}));
    }
    if !matches!(case, "relay" | "stop-direct") {
        direct.complete("success")?;
        details(&delivery.spans)?;
    }
    match case {
        "both" | "split" => {
            let mut expected = direct.spans.clone();
            if case == "split" {
                let workflow = direct
                    .spans
                    .values()
                    .find(|s| s.operation == "workflow.run")
                    .context("missing workflow")?
                    .trace;
                expected.retain(|_, s| s.trace == workflow);
            }
            ensure!(expected == forwarded.spans, "inconsistent fan-out");
            forwarded.check_metrics(case == "both")?;
            if case == "split" {
                direct
                    .metrics
                    .retain(|(_, _, op, _), _| expected.values().any(|s| s.operation == *op));
            }
            direct.same_metrics(&forwarded)?;
        }
        "stop-relay" => forwarded.stopped(&direct)?,
        "stop-direct" => {
            forwarded.complete("success")?;
            direct.stopped(&forwarded)?;
        }
        "relay" => forwarded.complete("success")?,
        "direct" => (),
        _ => bail!("unsupported routing case"),
    }
    Ok(json!({"direct":direct.spans.len(),"relay":forwarded.spans.len(),"tokens":240}))
}
