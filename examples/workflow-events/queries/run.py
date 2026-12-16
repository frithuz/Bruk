"""Query OTLP JSON Lines from a Collector file exporter in a fresh SQLite database."""

import argparse
import json
from pathlib import Path
import sqlite3


REPORTS = ("reviewers", "red_tests", "plans", "costs", "rework", "criteria",
           "divergence", "durations", "waits", "trends")

# Project only the scalar attributes used by these examples. Do not import
# bodies, content attributes, nested lists, span events or provider payloads.
COMMON = {
    "run_id": "bruk.run_id",
    "execution": "bruk.step_execution_id",
    "visit": "bruk.step_attempt",
    "outcome": "bruk.outcome",
    "model": "gen_ai.response.model",
}
LOG = {
    **COMMON,
    **{key: "bruk." + key for key in (
        "event_id", "provenance", "workflow_id", "step_id", "agent_sha256",
        "duration_ns", "environment",
    )},
    **{key: "bruk.workflow." + key for key in (
        "plan", "version", "revision", "review", "reviewer", "findings", "finding",
        "verdict", "disposition", "baseline", "comparison", "work_unit",
        "phase", "reason", "rework", "criterion", "assessment",
    )},
    "launch_workflow": "bruk.metadata.workflow.id",
    "source_sha256": "bruk.metadata.workflow.source_sha256",
    "frozen_sha256": "bruk.metadata.frozen_execution_sha256",
    "partial": "bruk.metadata.partial",
    "bruk_version": "bruk.metadata.bruk_version",
    **{key: "bruk.metadata.system." + key for key in (
        "cpu_model", "physical_cores", "logical_cores", "os_name", "os_build",
    )},
    "installed_bytes": "bruk.metadata.conditions.installed_bytes",
    "launch_bytes": "bruk.metadata.conditions.available_bytes",
    "finish_bytes": "bruk.conditions.available_bytes",
}
SPAN = {
    **COMMON,
    **{key: "bruk." + key for key in ("source", "incomplete", "active_ns")},
    "usage_scope": "bruk.usage.scope",
    "micros": "bruk.usage.cost_micros",
    "estimated": "bruk.usage.cost_is_estimate",
}


def attributes(item):
    result = {}
    for field in item.get("attributes", []):
        value = field["value"]
        if "intValue" in value:
            result[field["key"]] = int(value["intValue"])
        elif "boolValue" in value:
            result[field["key"]] = value["boolValue"]
        elif "stringValue" in value:
            result[field["key"]] = value["stringValue"]
    return result


def records(batch, signal, items):
    for resource in batch.get("resource" + signal, []):
        if attributes(resource.get("resource", {})).get("service.name") != "Bruk":
            continue
        for group in resource.get("scope" + signal, []):
            scope = group.get("scope", {})
            if scope.get("name") == "dev.bruk" and scope.get("version") == "1":
                yield from group.get(items, [])


def load(db, batches):
    # A replay has the original ID. Keep the first copy within one grant.
    db.execute(f"""CREATE TABLE logs(name, ns, {','.join(LOG)},
               PRIMARY KEY (run_id, event_id))""")
    db.execute(f"""CREATE TABLE spans(trace_id, span_id, operation, start_ns, end_ns,
               {','.join(SPAN)}, PRIMARY KEY (trace_id, span_id))""")
    db.execute("CREATE TABLE deltas(metric, operation, kind, outcome, value)")
    duplicates = {"logs": 0, "spans": 0}

    def insert(table, row):
        placeholders = ",".join("?" for _ in row)
        saved = db.execute(f"INSERT OR IGNORE INTO {table} VALUES ({placeholders})", row)
        duplicates[table] += 1 - saved.rowcount

    for batch in batches:
        for log in records(batch, "Logs", "logRecords"):
            a = attributes(log)
            if (a.get("bruk.schema_version") != 1 or not a.get("bruk.run_id")
                    or not a.get("bruk.event_id") or not log.get("eventName")
                    or not log.get("timeUnixNano")):
                continue
            insert("logs", [log["eventName"], int(log["timeUnixNano"]),
                            *(a.get(key) for key in LOG.values())])
        for span in records(batch, "Spans", "spans"):
            a = attributes(span)
            if not (span.get("traceId") and span.get("spanId") and a.get("bruk.run_id")):
                continue
            insert("spans", [span["traceId"], span["spanId"], span["name"],
                             int(span.get("startTimeUnixNano", 0)), int(span.get("endTimeUnixNano", 0)),
                             *(a.get(key) for key in SPAN.values())])
        for metric in records(batch, "Metrics", "metrics"):
            series = metric.get("sum", {})
            if metric["name"] not in ("bruk.usage.cost", "bruk.operation.completed"):
                continue
            if series.get("aggregationTemporality") != 1:
                continue
            for point in series.get("dataPoints", []):
                a = attributes(point)
                if not a.get("bruk.operation") or not a.get("bruk.outcome") or "asDouble" not in point:
                    continue
                db.execute("INSERT INTO deltas VALUES (?,?,?,?,?)",
                           (metric["name"], a["bruk.operation"], a.get("bruk.kind"),
                            a["bruk.outcome"], point["asDouble"]))
    return duplicates


def query(batches, reports=REPORTS):
    db = sqlite3.connect(":memory:")
    try:
        db.row_factory = sqlite3.Row
        result = {"duplicates": load(db, batches)}
        db.executescript(Path(__file__).with_name("queries.sql").read_text())
        for name in reports:
            result[name] = [dict(row) for row in db.execute(f"SELECT * FROM {name}")]
        return result
    finally:
        db.close()


def read(paths):
    for path in paths:
        with path.open() as stream:
            for line in stream:
                if line.strip():
                    yield json.loads(line)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("files", type=Path, nargs="+")
    parser.add_argument("--view", choices=REPORTS + ("plan_samples", "operations"))
    args = parser.parse_args()
    print(json.dumps(query(read(args.files), [args.view] if args.view else REPORTS), indent=2))
