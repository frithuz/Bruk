# Query workflow events in SQLite

Use these examples at the receiver. Copy [run.sh](run.sh), [load.sql](load.sql)
and [queries.sql](queries.sql) into one directory. The runner needs only Bash and
the SQLite CLI (`sqlite3` with JSON functions, JSON output and `readfile()`).
Each invocation loads Collector OTLP JSON Lines into a **new in-memory database**
and prints a JSON object containing duplicate counts and the requested reports.
It has no connection to a running Bruk, its database, transcripts or audit records.

## Reproduce the answers

Copy [example.sh](example.sh) and the [fixtures directory](fixtures/) next to
the runner. Bash alone can assemble either sample. Each line of the checked-in
files holds one synthetic Collector request. The full sample concatenates
[Logs](fixtures/logs.jsonl), [traces](fixtures/traces.jsonl) and
[metrics](fixtures/metrics.jsonl) in that order. The Logs-only sample reads
just the first file. These commands write two samples in the current directory.
Choose unused output paths for both files.

```sh
bash example.sh > all.jsonl
bash example.sh --logs-only > logs.jsonl
bash run.sh all.jsonl
bash run.sh --view costs logs.jsonl
```

The fixture uses the [development declarations](../development.json) and the
[artifact cycle's step names](../../artifacts/artifact-cycle.yaml). These are
synthetic selections of records with additional cases for comparison. A and B run
the same frozen revision on two machines. C supplies a mixed-model plan without a
launch record. Run IDs repeat the corresponding lowercase letter 32 times.
The first Logs request has 50 records. The second replays A's launch and last
event after a restart. The first trace request has 41 spans. The second delivers
two copies of an earlier 500 micro-USD charge, after later spans have arrived.
Expect `duplicates = {"logs": 2, "spans": 1}` for the full sample. Logs alone
yield two duplicate Logs, no duplicate spans and `no_traces` cost coverage.

### Check the queries offline

Keep [test_queries.sh](test_queries.sh) with both SQL files and the full
`fixtures/` directory, including [the additional cases](fixtures/cases/).
Run `bash test_queries.sh` from this directory. The tests use only Bash 3.2+
and the same SQLite CLI as the runner. Every case starts with an empty in-memory
database. A failed assertion names the case and exits with a nonzero status.

In a development checkout, the Rust test `query_fixture_logs` also checks the
sample against the event declarations. Run it from the repository root with
`pnpm exec cargo nextest run -p factory-workflows --test workflow_events query_fixture_logs`.

## Use a Collector capture

The [packaged Dev check](../collector/README.md) runs the shared workflow,
a file-free example and these queries against a disposable local Collector.

1. Configure [workflow Logs](../../../man/workflows/events.md#choose-a-recipient-and-review-its-fields)
   for the Collector. For the six questions, include the development declaration
   and the execution fields `workflow_id, step_execution_id, reported_model`.
   The event names and the meaning of each comparison belong to this example
   workflow. Substitute your vocabulary in SQL for a different chart.
2. For timing, also grant `step_id, step_attempt, outcome, duration_ns, environment,
   agent_sha256, conditions.available_bytes`. For launch conditions grant
   `workflow.id, workflow.source_sha256, frozen_execution_sha256, bruk_version,
   system.os_name, system.os_build, system.cpu_model, system.physical_cores,
   system.logical_cores, conditions.installed_bytes, conditions.available_bytes`.
   Review both the capture and recipient lists. Trace context in Logs is optional.
3. For costs and span timings, also send [workflow traces](../../../man/costs/opentelemetry.md#connect-a-collector).
   For trends, add metrics. Use a Collector file exporter with JSON format and a
   separate path per pipeline. Read the completed files after flushing the Collector.
   Each line holds a whole OTLP request. Use one recipient and grant per analysis.
   Receiver storage, access and deletion policy apply to these files.

```sh
bash run.sh logs.jsonl traces.jsonl metrics.jsonl
bash run.sh --view operations logs.jsonl traces.jsonl
bash run.sh --view plan_samples logs.jsonl
```

Pass one or more readable files. Use `--` before a path
beginning with a dash. Files and lines are read in argument order, so the first
copy of a replayed record wins. Run `bash run.sh --help` for the report names.
The default includes all ten summary reports. Select `operations` or
`plan_samples` separately to inspect their underlying samples. Keep the inputs
small enough to fit in memory together. Malformed JSON or an unsupported request
shape stops the command without printing a partial report.

### Field map for another backend

Filter on resource `service.name = Bruk`, scope `dev.bruk` version `1` and, on Logs,
integer `bruk.schema_version = 1`. Read scalar `stringValue`, `boolValue` and decimal
`intValue` from attributes. Keep the entire ID and use integers for ns and micro-USD.
The loader selects only the example columns. It ignores bodies, nested lists and
span content. A missing field stays SQL NULL. Missing grouping keys can hide an
entire sample, so the populations below describe received evidence only.

| SQL input | OTLP source and rule |
| --- | --- |
| `logs` | `resourceLogs[].scopeLogs[].logRecords[]`. Use `eventName` and occurrence `timeUnixNano`. Keep one copy per `bruk.run_id, bruk.event_id` before any joins. |
| `delivery` | Logs with `bruk.workflow_id = delivery.two_slices` and a `delivery.` event name. The authored fields below have prefix `bruk.workflow.`. Interpret every reference inside one run and field. |
| `execution`, `visit` | `bruk.step_execution_id` and `bruk.step_attempt` on Logs and spans. A revisit has its own execution. A completion and transition can share one. |
| `spans` | `resourceSpans[].scopeSpans[].spans[]`. Use `name`, `startTimeUnixNano`, `endTimeUnixNano`. Keep one copy per `traceId, spanId`. Match attempts on `bruk.run_id, bruk.step_execution_id` regardless of batch order. |
| `model`, `agent_sha256` | `gen_ai.response.model` and `bruk.agent_sha256` from execution Logs. Configured and requested models cannot fill in a missing report. Private aliases can be opaque and specific to a profile. |
| Launch | One `run.metadata` with `bruk.provenance = host_observation` per run. Read `bruk.metadata.` plus each launch path above and `partial`. A missing or conflicting snapshot stays unknown. |
| `trends` | `resourceMetrics[].scopeMetrics[].metrics[].sum.dataPoints[]`. Sum delta `asDouble` for `bruk.operation.completed` and `bruk.usage.cost` (USD) by `bruk.operation`, `bruk.kind`, `bruk.outcome`. The sample has 7 successful agent turns. Metrics have no run or slice key. Use one copy of each delta window, since replay can inflate sums. |

## Six development questions

### Which reviewers find valid defects?

In `reviewers`, count distinct `review_completed.review` by reviewer role, including
B's zero-finding correctness review. Compare each review's declared `findings`
count to its distinct reports. A missing count or mismatch increments
`reviews_with_gaps`, zero for both roles here. Count each `finding_reported.finding`
once per role and run even across repeated reviews. Use the latest
`finding_disposition` by occurrence time, breaking ties by event ID. Only explicit
verdicts outside `agent_claim` count as validation. This expresses the workflow's
judgment. A fix alone supplies no verdict.

| Role | Reviews | Findings | Valid | Invalid | Unknown verdict | Fixed | Dismissed | Unresolved | No disposition |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| correctness | 2 | 1 | 1 | 0 | 0 | 1 | 0 | 0 | 0 |
| style | 2 | 3 | 0 | 1 | 2 | 0 | 1 | 1 | 1 |

### How often do RED tests change?

In `red_tests`, start with distinct `red_baseline.work_unit` per run. Match each
baseline to a later `green_test_comparison` for that same unit and baseline.
Use a fresh baseline key per pass. Compare the original tests during GREEN.
An agent's claim alone leaves a gap. An explicit edit on any pass counts once.
To call a slice unchanged, require coverage of every baseline. Ignore additions.
A's second slice has an edit and later a new unchanged baseline. B has one
unavailable comparison and one absent comparison.
Of **5 eligible slices, 3 are classified, 1 edited and 2 unchanged**. Two have gaps.
A gap can overlap an observed edit on another pass.

### Which models require fewer plan revisions?

`plan_samples` follows each plan through its first `plan_approved`. Count distinct
`plan_revised.revision` values from the initial `plan_written` at zero through
the approved version. Emit `plan_retry` separately on a failed planning attempt.
Plans with gaps or no approval stay out of the mean. `plans` groups by reported
draft model. Two distinct reports mean mixed. A missing report otherwise means
unknown. Each group here has one eligible plan, too few to rank models.

| Run | Model | Revisions | Retries |
| --- | --- | ---: | ---: |
| A | gpt-5.5 | 1 | 1 |
| B | unknown | 0 | 0 |
| C | mixed | 1 | 0 |

### What does a slice cost?

`costs` assigns each execution by its distinct `work_unit` references across events.
For instance, attach a `slice_transition` to each GREEN attempt. One unit receives
the observations directly. Multiple units share a single bucket. Unlinked planning
work remains separate. Count `agent.turn` including helpers and `model.request`
with `bruk.source = module`. Include separate `agent.usage` deltas only with
`bruk.usage.scope = after_turn` and a matching workflow run. Ordinary chat deltas
lack that key. Ignore native, transcript, session totals and inclusive step totals.

Sum `bruk.usage.cost_micros` by `bruk.usage.cost_is_estimate`. A missing price or
estimate flag leaves the observation unreported. A reported zero remains zero.
Check `bruk.incomplete` and `attempts_without_usage`. The latter includes local
shell work as well as missing reports, so it cannot identify unpaid calls.
Coverage distinguishes `no_traces` for a run, `no_accounting` in a bucket,
`partial` for incomplete or unpriced reports, and `observed` for priced reports.
Even priced observations cannot guarantee that all calls arrived.

| A bucket | Observations | Reported micro-USD | Estimated micro-USD | Unreported |
| --- | ---: | ---: | ---: | ---: |
| Slice 1 | 2 | 200 | 400 | 0 |
| Slice 2 | 3 | 800 | — | 1 |
| Shared | 1 | 50 | — | 0 |
| Unlinked | 2 | 2,200 | — | 0 |

Rerun over the full window when another report arrives. Slice 2 changes from
300 to 800 with the delayed 500 span, even after its duplicate. B has no
accounting spans. With **Logs alone** all five slice rows and one shared bucket
remain visible with zero observations and null amounts. The other five
development answers stay the same.

### Which criteria generate rework?

Give each return to RED a `slice_transition` with `reason = reopen` and a fresh
`rework` reference. Match `criterion_rework` on run, unit and rework. In `criteria`,
give each distinct criterion and reason one full count per matched reopen. A
credits **coverage** and **correctness** with one omission each. Never sum those
rows for the total. `rework` counts **one reopen, one retry and two starts**.
An omitted reopen key leaves a missing reference and cannot earn a criterion.
A keyed reopen without any complete link increments `reopens_without_criteria`,
zero here. A missing second link on the same reopen is undetectable.

### How often does implementation diverge from an approved plan?

Emit one `plan_comparison` per change. In `divergence`, require an earlier
`plan_approved` in the same run with the same plan and version. **One of two
assessed changes deviates**, the other matches. B adds one explicit unassessed
change, one comparison to an unapproved version and one unit with no comparison.
Neither the reopen nor a new digest supplies an assessment.

## Compare operation times across machines

`operations` joins one `workflow.step` or `workflow.composite` span per attempt
to the shared workflow and step IDs in Logs, then to the launch by opaque run ID.
Use `durations` to compare the same shared IDs, source and frozen execution SHA-256.
Local trace labels and `bruk.workflow_version` are opaque. Reject rows with
`unmatched_run` for cross-run comparisons. If a step ID is missing, keep its
`unidentified_attempt` separate even within that run. Keep null machine fields
visible.

For the local `tests.baseline` step on synthetic Bruk 0.9.0, both machines have
one run. The two readings use four-GiB bands. For example, `launch_gib_floor = 8`
means at least 8 and less than 12 GiB available at freeze. `finish_gib_floor`
uses the later `bruk.conditions.available_bytes`.

| CPU | Physical / logical | Installed GiB | Launch / finish floor | OS build | First visit | Repeat visits |
| --- | --- | ---: | --- | --- | --- | --- |
| Apple M4 | 10 / 10 | 16 | 8 / 4 | 24F74 | 100 ms | 2 samples, 110–120 ms, mean 115 ms |
| Apple M2 | 8 / 8 | 8 | 0 / 0 | 24G90 | 170 ms | 2 samples, 190–210 ms, mean 200 ms |

Keep outcome, model, agent revision, execution environment and visits separate.
A revisit can mean another slice. `retry_requested` records an explicit retry
route on the preceding attempt. Inspect `waits` and available `bruk.active_ns`
alongside elapsed time. The active mean covers only `active_samples` with an
explicit reading. A includes a 40 ms child wait. Parallel waits can overlap.
Provider work can run elsewhere, and the machines also differ in software and
memory. The table cannot isolate a hardware effect.

With Logs alone, compare observed `bruk.duration_ns` in their own timing group.
The synthetic baseline timings agree, but the Log and span boundaries can differ.
Wait spans disappear. C has no launch metadata, and its approval has neither
duration. That group has one attempt, zero timed samples and a null mean.
