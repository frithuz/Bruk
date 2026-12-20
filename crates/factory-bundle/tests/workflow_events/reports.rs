//! Use the public loader and views unchanged for every comparison. Build
//! expected timings and costs from raw observations and scripted decisions.
use super::{
    EXAMPLES, metadata, output, private_dir,
    workflow::{Signal, attrs, decimal, nonempty, records},
};
use anyhow::{Context, Result, ensure};
use factory_test_support::CollectorCapture;
use factory_types::ChildCommand;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    env,
    fs::File,
    io::{BufWriter, Write},
};

fn stream(capture: &CollectorCapture) -> impl Iterator<Item = &Value> {
    capture
        .logs
        .iter()
        .chain(&capture.traces)
        .chain(&capture.metrics)
}

fn query<'a>(batches: impl Iterator<Item = &'a Value>, operations: bool) -> Result<Value> {
    let dir = private_dir()?;
    let path = dir.path().join("Collector requests.jsonl");
    {
        let mut file = BufWriter::new(File::create(&path)?);
        for batch in batches {
            serde_json::to_writer(&mut file, batch)?;
            writeln!(file)?;
        }
        file.flush()?;
    }
    let mut command = ChildCommand::new("/bin/bash")
        .arg(format!("{EXAMPLES}/queries/run.sh"))
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap_or_default())
        .env("HOME", dir.path())
        .current_dir(dir.path());
    if operations {
        command = command.args(["--view", "operations"]);
    }
    let raw = output(command.arg("--").arg(path))
        .context("run.sh failed, check the SQLite CLI and JSON support")?;
    serde_json::from_slice(&raw).context("invalid JSON from run.sh")
}

fn costs(result: &Value, full: bool) -> Result<()> {
    let costs = nonempty(result, "costs")?;
    if !full {
        ensure!(
            costs.len() == 3
                && costs.iter().all(|row| row["coverage"] == "no_traces"
                    && row.get("reported_micros") == Some(&Value::Null)
                    && row.get("estimated_micros") == Some(&Value::Null)
                    && row["observations"] == 0)
                && result["trends"] == json!([]),
            "Logs-only cost coverage"
        );
        return Ok(());
    }
    let expected = [
        json!(["slice", 1, 200, null, 0, "observed"]),
        json!(["slice", 3, 800, 400, 0, "observed"]),
        json!(["shared", 1, null, null, 1, "partial"]),
        json!(["unlinked", 2, 2200, null, 0, "observed"]),
    ];
    let fields = [
        "bucket",
        "observations",
        "reported_micros",
        "estimated_micros",
        "unreported",
        "coverage",
    ];
    ensure!(
        costs.len() == expected.len()
            && expected.iter().all(|want| costs.iter().any(|row| {
                fields
                    .iter()
                    .enumerate()
                    .all(|(i, key)| row.get(key) == Some(&want[i]))
            })),
        "cost attribution or unreported cost"
    );
    let trends = nonempty(result, "trends")?;
    for (metric, kind, total) in [
        ("bruk.operation.completed", None, 7.0),
        ("bruk.usage.cost", Some("reported"), 0.0032),
        ("bruk.usage.cost", Some("estimated"), 0.0004),
    ] {
        let mut matching = trends.iter().filter(|row| {
            row["operation"] == "agent.turn"
                && row["metric"] == metric
                && row.get("kind") == Some(&json!(kind))
        });
        let value = matching
            .next()
            .and_then(|r| r["total"].as_f64())
            .with_context(|| format!("missing {metric} total"))?;
        ensure!(
            matching.next().is_none() && (value - total).abs() < 1e-12,
            "wrong delta metric {metric}"
        );
    }
    Ok(())
}

fn answers(result: &Value, full: bool) -> Result<()> {
    metadata::matches_fields(
        result,
        &json!({
            "reviewers":[
                {"reviewer":"correctness","reviews":1,"reviews_with_gaps":0,"findings":1,"valid":1,
                 "invalid":0,"unknown_verdict":0,"fixed":1,"dismissed":0,"unresolved":0,"missing_disposition":0},
                {"reviewer":"style","reviews":1,"reviews_with_gaps":0,"findings":2,"valid":0,
                 "invalid":1,"unknown_verdict":1,"fixed":0,"dismissed":1,"unresolved":0,"missing_disposition":1}
            ],
            "red_tests":[{"eligible":2,"edited":0,"unchanged":2,"missing_comparisons":0,"classified":2}],
            "plans":[{"planning_model":"gpt-5.5","plans":1,"samples":1,"revisions":1,"mean_revisions":1.0,
                      "retries":0,"missing_history":0,"not_approved":0}],
            "rework":[{"reopens":1,"reopens_without_criteria":0,"missing_references":0,"retries":1,"starts":0}],
            "criteria":[{"criterion":"coverage","reason":"omission","reopens":1}],
            "divergence":[{"assessed":3,"deviates":1,"matches":2,"unassessed":0,"unmatched_approval":0,
                "units_without_comparison":0}]
        }),
    )?;
    costs(result, full)
}

fn gaps(capture: &CollectorCapture) -> Result<()> {
    // Replay whole requests, never delta windows.
    let replay = query(
        stream(capture)
            .chain(capture.logs.iter())
            .chain(&capture.traces),
        false,
    )?;
    ensure!(
        replay["duplicates"]
            == json!({
                "logs":records(&capture.logs,Signal::Logs)?.len(),
                "spans":records(&capture.traces,Signal::Traces)?.len()
            }),
        "wrong replay counts"
    );
    answers(&replay, true).context("answers changed after replay")?;
    let mut missing = capture.logs.clone();
    for batch in &mut missing {
        for resource in batch["resourceLogs"].as_array_mut().unwrap() {
            for scope in resource["scopeLogs"].as_array_mut().unwrap() {
                scope["logRecords"]
                    .as_array_mut()
                    .unwrap()
                    .retain_mut(|log| {
                        match log["eventName"].as_str() {
                            Some(
                                "run.metadata"
                                | "delivery.criterion_rework"
                                | "delivery.plan_comparison"
                                | "delivery.green_test_comparison"
                                | "delivery.finding_reported",
                            ) => return false,
                            Some("delivery.plan_written") => log["attributes"]
                                .as_array_mut()
                                .unwrap()
                                .retain(|attr| attr["key"] != "gen_ai.response.model"),
                            _ => {}
                        }
                        true
                    });
            }
        }
    }
    let gap = query(
        missing
            .iter()
            .chain(&capture.traces)
            .chain(&capture.metrics),
        false,
    )?;
    ensure!(
        gap["plans"][0]["planning_model"] == "unknown",
        "missing model not labelled"
    );
    ensure!(
        gap["red_tests"][0]["missing_comparisons"] == 2,
        "missing RED comparisons"
    );
    ensure!(
        gap["rework"][0]["reopens_without_criteria"] == 1,
        "missing rework criterion"
    );
    ensure!(
        gap["divergence"][0]["units_without_comparison"] == 2
            && gap["divergence"][0]["assessed"] == 0,
        "missing plan comparisons"
    );
    ensure!(
        nonempty(&gap, "reviewers")?
            .iter()
            .all(|r| r["reviews_with_gaps"] == 1),
        "unlabelled reviewer gaps"
    );
    ensure!(
        nonempty(&gap, "durations")?
            .iter()
            .all(|r| r["missing_metadata"] == 1),
        "unlabelled missing metadata"
    );
    Ok(())
}

#[derive(Default)]
struct Population {
    runs: HashSet<String>,
    attempts: HashSet<String>,
    baseline: HashMap<(Option<String>, bool), (Value, Vec<u64>)>,
}

fn group(mode: &str, launch: &Value) -> Value {
    let floor = match mode {
        "large" => Some(8),
        "small" => Some(0),
        _ => None,
    };
    let mut expected = json!({
        "installed_bytes":launch["bruk.metadata.conditions.installed_bytes"],
        "launch_gib_floor":floor, "finish_gib_floor":floor,
        "bruk_version":launch["bruk.metadata.bruk_version"],
        "source_sha256":launch["bruk.metadata.workflow.source_sha256"],
        "frozen_sha256":launch["bruk.metadata.frozen_execution_sha256"],
        "timing":if mode=="logs" {"log"}else{"span"}
    });
    for key in [
        "cpu_model",
        "physical_cores",
        "logical_cores",
        "os_name",
        "os_build",
    ] {
        expected[key] = launch[format!("bruk.metadata.system.{key}")].clone();
    }
    expected
}

impl Population {
    fn add(&mut self, mode: &str, capture: &CollectorCapture) -> Result<()> {
        let full = mode != "logs";
        let result = query(stream(capture), false)?;
        answers(&result, full)?;
        ensure!(
            result["duplicates"] == json!({"logs":0,"spans":0}),
            "unplanned replay"
        );
        let mut launch = None;
        let mut events = HashMap::new();
        for log in records(&capture.logs, Signal::Logs)? {
            let data = attrs(log)?;
            if log["eventName"] == "run.metadata" {
                launch = Some(data);
                continue;
            }
            let execution = data["bruk.step_execution_id"]
                .as_str()
                .context("missing execution")?
                .to_owned();
            events.insert(execution, data);
        }
        let launch = launch.context("missing launch")?;
        let run = launch["bruk.run_id"].as_str().context("missing run ID")?;
        ensure!(self.runs.insert(run.into()), "cross-profile run ID reuse");
        if full {
            let first = events
                .values()
                .find(|event| {
                    event["bruk.step_id"] == "tests.baseline" && event["bruk.step_attempt"] == 1
                })
                .and_then(|event| event["bruk.workflow.work_unit"].as_str())
                .context("missing first work unit")?;
            ensure!(
                nonempty(&result, "costs")?
                    .iter()
                    .any(|row| row["work_unit"] == first && row["reported_micros"] == 200),
                "cost attributed to wrong unit"
            );
        }
        let cohort = group(mode, &launch);
        let mut spans = HashMap::new();
        for span in records(&capture.traces, Signal::Traces)? {
            let elapsed = decimal(&span["endTimeUnixNano"])?
                .checked_sub(decimal(&span["startTimeUnixNano"])?)
                .context("negative elapsed time")?;
            let id = span["spanId"].as_str().context("missing span ID")?;
            ensure!(spans.insert(id, elapsed).is_none(), "duplicate timing span");
        }
        let implementer = metadata::definition("agents", "implementer")?;
        let operations = query(stream(capture), true)?;
        for row in nonempty(&operations, "operations")? {
            let execution = row["execution"].as_str().context("missing operation ID")?;
            ensure!(
                self.attempts.insert(execution.into()),
                "duplicate execution within or across profiles"
            );
            let event = events.remove(execution).context("unexpected execution")?;
            let elapsed = if full {
                *spans.get(execution).context("missing timing span")?
            } else {
                event["bruk.duration_ns"]
                    .as_u64()
                    .context("missing Log duration")?
            };
            metadata::matches_fields(row, &cohort).context("attempt timing group")?;
            ensure!(
                elapsed > 0
                    && row["elapsed_ns"] == elapsed
                    && row["comparable"] == 1
                    && row["visit"] == event["bruk.step_attempt"]
                    && row["step_id"] == event["bruk.step_id"]
                    && row["run_id"] == run,
                "wrong attempt timing or identity"
            );
            match event["bruk.step_id"].as_str() {
                Some("implementation.solve") => {
                    let model = if row["visit"] == 3 {
                        "claude-opus-4-6"
                    } else {
                        "gpt-5.5"
                    };
                    ensure!(
                        row["model"] == model && row["agent_sha256"] == implementer,
                        "reported model or executing agent"
                    );
                }
                Some("review.style") => ensure!(
                    row.get("model") == Some(&Value::Null),
                    "missing model treated as known"
                ),
                Some("tests.baseline") => {
                    let key = (
                        cohort["cpu_model"].as_str().map(str::to_owned),
                        event["bruk.step_attempt"]
                            .as_u64()
                            .context("missing visit")?
                            > 1,
                    );
                    self.baseline
                        .entry(key)
                        .or_insert_with(|| (cohort.clone(), vec![]))
                        .1
                        .push(elapsed);
                }
                _ => {}
            }
        }
        ensure!(events.is_empty(), "missing timing samples");
        if mode == "large" {
            gaps(capture)?;
        }
        Ok(())
    }

    fn summary(mut self, combined: &Value) -> Result<Value> {
        ensure!(
            combined["criteria"]
                == json!([{"criterion":"coverage","reason":"omission","reopens":3}])
                && nonempty(combined, "reviewers")?.len() == 2
                && ["correctness", "style"]
                    .iter()
                    .all(|name| combined["reviewers"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|r| r["reviewer"] == *name && r["reviews"] == 3)),
            "shared reviewer or criterion identities"
        );
        let mut output = Vec::new();
        let mut definitions = HashSet::new();
        for row in nonempty(combined, "durations")?
            .iter()
            .filter(|r| r["step_id"] == "tests.baseline")
        {
            let key = (
                row["cpu_model"].as_str().map(str::to_owned),
                row["repeat_visit"] == 1,
            );
            let (cohort, times) = self
                .baseline
                .remove(&key)
                .context("missing or repeated timing group")?;
            metadata::matches_fields(row, &cohort).context("grouping machine and timing")?;
            definitions.insert((row["source_sha256"].as_str(), row["frozen_sha256"].as_str()));
            aggregate(row, &times)?;
            output.push(json!({
                "cpu_model":row["cpu_model"], "timing":row["timing"],"repeat_visit":row["repeat_visit"],
                "timed":row["timed"], "mean_ms":row["mean_ms"]
            }));
        }
        ensure!(
            self.runs.len() == 3
                && self.attempts.len() == 51
                && self.baseline.is_empty()
                && output.len() == 6
                && definitions.len() == 1,
            "wrong population or different frozen definitions"
        );
        Ok(
            json!({"profiles":self.runs.len(),"attempts":self.attempts.len(),"tests.baseline":output}),
        )
    }
}

fn aggregate(row: &Value, times: &[u64]) -> Result<()> {
    ensure!(
        !times.is_empty() && row["runs"] == 1 && row["timed"] == times.len(),
        "wrong aggregate sample count"
    );
    let mean = times.iter().sum::<u64>() as f64 / times.len() as f64;
    for (field, ns) in [
        ("mean_ms", mean),
        ("min_ms", *times.iter().min().unwrap() as f64),
        ("max_ms", *times.iter().max().unwrap() as f64),
    ] {
        // SQLite's CLI renders floating-point milliseconds as decimal JSON.
        let seen = row[field]
            .as_f64()
            .with_context(|| format!("missing {field}"))?;
        ensure!(
            (seen * 1e6 - ns).abs() < 0.01,
            "wrong hardware timing aggregate {field}"
        );
    }
    Ok(())
}

pub fn compare(received: &[(&str, CollectorCapture)]) -> Result<Value> {
    let mut population = Population::default();
    for (mode, capture) in received {
        population
            .add(mode, capture)
            .with_context(|| format!("SQLite reports for {mode}"))?;
    }
    let combined = query(
        received.iter().flat_map(|(_, capture)| stream(capture)),
        false,
    )?;
    population.summary(&combined)
}

#[test]
fn missing_delta_windows_and_changed_costs_are_not_valid_totals() {
    let mut result = json!({
        "costs":[
            {"bucket":"slice","observations":1,"reported_micros":200,"estimated_micros":null,"unreported":0,"coverage":"observed"},
            {"bucket":"slice","observations":3,"reported_micros":800,"estimated_micros":400,"unreported":0,"coverage":"observed"},
            {"bucket":"shared","observations":1,"reported_micros":null,"estimated_micros":null,"unreported":1,"coverage":"partial"},
            {"bucket":"unlinked","observations":2,"reported_micros":2200,"estimated_micros":null,"unreported":0,"coverage":"observed"}
        ],
        "trends":[
            {"metric":"bruk.operation.completed","operation":"agent.turn","kind":null,"total":7},
            {"metric":"bruk.usage.cost","operation":"agent.turn","kind":"reported","total":0.0032},
            {"metric":"bruk.usage.cost","operation":"agent.turn","kind":"estimated","total":0.0004}
        ]
    });
    costs(&result, true).unwrap();
    for (i, field, replacement) in [
        (1_usize, "reported_micros", 799),
        (1, "estimated_micros", 0),
        (2, "reported_micros", 0),
    ] {
        let mut bad = result.clone();
        bad["costs"][i][field] = json!(replacement);
        assert!(costs(&bad, true).is_err(), "{field}");
    }
    result["trends"].as_array_mut().unwrap().pop();
    assert!(costs(&result, true).is_err());
}

#[test]
fn the_public_loader_deduplicates_each_replayed_request() {
    let logs: Value = serde_json::from_str(
        include_str!("../../../../examples/workflow-events/queries/fixtures/logs.jsonl")
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    let single = query([&logs].into_iter(), false).unwrap();
    let double = query([&logs, &logs].into_iter(), false).unwrap();
    assert_eq!(single["duplicates"], json!({"logs":0,"spans":0}));
    assert_eq!(double["duplicates"], json!({"logs":50,"spans":0}));
    assert_eq!(single["costs"], double["costs"]);
    assert_eq!(single["durations"], double["durations"]);
    let mut group = json!({"runs":1,"timed":2,"min_ms":1.0,"max_ms":2.0,"mean_ms":1.5});
    let times = [1_000_000, 2_000_000];
    aggregate(&group, &times).unwrap();
    group["mean_ms"] = json!(1.500001);
    assert!(aggregate(&group, &times).is_err());
}
