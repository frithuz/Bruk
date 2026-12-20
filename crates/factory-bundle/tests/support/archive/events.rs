//! Check independently approved telemetry against the archive permissions.
use std::{collections::HashSet, fs, path::Path};

use anyhow::{Context, Result, ensure};
use factory_module_api::telemetry::valid_id;
use factory_test_support::CollectorCapture;
use serde_json::Value;

use crate::workflow::{self, Signal, nonempty, records};

pub(super) fn verify(
    mode: &str,
    key: &str,
    profile: &Path,
    capture: CollectorCapture,
) -> Result<usize> {
    let module: Value = serde_json::from_slice(&fs::read(profile.join("receiver.json"))?)?;
    let batches = module.as_array().context("invalid module recording")?;
    for payload in capture
        .logs
        .iter()
        .chain(&capture.traces)
        .chain(&capture.metrics)
        .chain(batches)
    {
        let text = payload.to_string();
        ensure!(
            super::clean(key, &text),
            "private archive data in telemetry"
        );
        workflow::privacy(&text, false)?;
    }
    workflow::module_privacy(&module.to_string())?;

    let logs = records(&capture.logs, Signal::Logs)?;
    ensure!(logs.len() == 27, "expected 27 workflow Logs");
    let schema = serde_json::from_str(workflow::DEVELOPMENT)?;
    let mut metadata = None;
    let mut events = HashSet::new();
    let mut runs = HashSet::new();
    for log in &logs {
        let data = workflow::check_log(log, &schema)?;
        ensure!(
            events.insert(data["bruk.event_id"].as_str().unwrap().to_owned()),
            "duplicate workflow Log"
        );
        runs.insert(data["bruk.run_id"].as_str().unwrap().to_owned());
        if mode == "logs" {
            ensure!(
                log.get("traceId").is_none()
                    && log.get("spanId").is_none()
                    && !data
                        .as_object()
                        .unwrap()
                        .keys()
                        .any(|key| key.starts_with("bruk.metadata.system.")
                            || key.starts_with("bruk.metadata.conditions.")
                            || key.starts_with("bruk.conditions.")),
                "unexpected trace or machine data in Logs"
            );
        }
        if log["eventName"] == "run.metadata" {
            ensure!(metadata.replace(data).is_none(), "replayed launch metadata");
        }
    }
    ensure!(runs.len() == 1, "wrong workflow run count");
    let metadata = metadata.context("missing launch metadata")?;
    if mode == "logs" {
        ensure!(
            batches.is_empty() && capture.traces.is_empty() && capture.metrics.is_empty(),
            "expected direct Logs only"
        );
    } else {
        ensure!(
            mode == "capture" && metadata["bruk.metadata.system.cpu_model"] == "Synthetic large",
            "missing synthetic machine control"
        );
        let spans = records(&capture.traces, Signal::Traces)?;
        ensure!(
            !spans.is_empty() && !records(&capture.metrics, Signal::Metrics)?.is_empty(),
            "missing capture signals"
        );
        let mut direct = HashSet::new();
        for span in spans {
            let trace = span["traceId"].as_str().context("missing trace ID")?;
            let id = span["spanId"].as_str().context("missing span ID")?;
            ensure!(
                valid_id(trace, 32)
                    && valid_id(id, 16)
                    && direct.insert((trace, id))
                    && workflow::attrs(span)?.get("bruk.content.reply").is_none(),
                "invalid, repeated or unredacted archive span"
            );
        }
        for batch in batches {
            ensure!(
                matches!(batch["version"].as_u64(), Some(1 | 2)),
                "unknown module batch"
            );
            for record in nonempty(batch, "records")? {
                if batch["version"] == 2 {
                    ensure!(
                        events.remove(
                            record["event_id"]
                                .as_str()
                                .context("missing module event ID")?
                        ),
                        "unexpected or repeated module event"
                    );
                } else if record["signal"] == "trace" {
                    let record = &record["record"];
                    let context = &record["context"];
                    ensure!(
                        direct.remove(&(
                            context["trace_id"]
                                .as_str()
                                .context("missing module trace ID")?,
                            context["span_id"]
                                .as_str()
                                .context("missing module span ID")?
                        )) && record["fields"]["content"]["reply"].is_null(),
                        "unexpected, repeated or unredacted module span"
                    );
                } else {
                    ensure!(record["signal"] == "metric", "unknown module signal");
                }
            }
        }
        ensure!(
            direct.is_empty() && events.is_empty(),
            "missing module events or spans"
        );
    }
    Ok(logs.len())
}
