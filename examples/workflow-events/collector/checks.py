"""Independent checks for the packaged examples, using only standard Python."""

from collections import Counter
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys

EXAMPLES = Path(__file__).resolve().parents[1]
ROOT = EXAMPLES.parents[1]
sys.path.insert(0, str(EXAMPLES / "queries"))
import run as queries

GIB = 1 << 30
DEVELOPMENT = json.loads((EXAMPLES / "development.json").read_text())
DOCUMENT = json.loads((EXAMPLES / "document.json").read_text())
EXPECTED = json.loads((EXAMPLES.parent / "artifacts/expected.json").read_text())
ALL_SIGNALS = ("large", "small", "document")


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def digest(data):
    if not isinstance(data, bytes):
        data = json.dumps(data, separators=(",", ":"), ensure_ascii=False).encode()
    return hashlib.sha256(data).hexdigest()


def definition(kind, name):
    # Recreate just the three shipped agent and two skill documents used by
    # the example. No YAML library or workflow parser needed.
    source = ROOT / "crates/factory-workflows/builtins" / kind / (name + ".md")
    _, header, body = source.read_text().split("---", 2)
    fields = dict(re.findall(r"^(\w+): (.+)$", header, re.M))
    result = {key: fields[key] for key in ("id", "name", "description")}
    if kind == "agents":
        tools, skills = header.split("skills:")
        result.update(extends=None, provider=None, model=None, reasoning_effort=None,
                      sandbox=fields["sandbox"], tools={"allow": re.findall(r"  - (\w+)", tools)},
                      skills=re.findall(r"  - ([\w-]+)", skills), subagents=[],
                      include_repo_instructions=True, mcp=[])
    result["instructions"] = body.strip()
    return digest([result] if kind == "agents" else result)


def fixture(profile, document):
    repo = profile / "projects/fixture"
    name = "documents" if document else "artifact-cycle"
    path = f".agents/bruk/workflows/{name}.yaml"

    def git(*args):
        return subprocess.check_output(["/usr/bin/git", *args], cwd=repo,
                                       env={"PATH": "/usr/bin:/bin", "GIT_CONFIG_NOSYSTEM": "1",
                                            "GIT_CONFIG_GLOBAL": "/dev/null"}, timeout=5)
    original = git("show", "HEAD:" + path)
    if not document:
        require(b"PRIVATE-EDIT" in (repo / path).read_bytes() and b"PRIVATE-EDIT" not in original,
                "missing post-freeze definition edit")
    # This generated source is JSON-compatible YAML, with no description
    # annotations. Preserve document order for the execution digest.
    chart = json.loads(original)
    bindings = {}

    def visit(states):
        for state in states.values():
            if "invoke" in state:
                src = state["invoke"]["src"]
                bindings[src] = src.split(".")[1].capitalize()
            visit(state.get("states", {}))
    visit(chart["states"])
    execution = digest(chart)
    frozen = digest([1, "project/" + name, execution, [], dict(sorted(bindings.items()))])
    return {"workflow.source_sha256": digest(original), "workflow.execution_sha256": execution,
            "frozen_execution_sha256": frozen,
            "repository.base_commit": git("rev-parse", "HEAD").decode().strip()}


def read_system(command, *args):
    return subprocess.check_output([command, *args], timeout=5).decode().strip()


def available_bytes():
    stats = read_system("/usr/bin/vm_stat")
    page = int(re.search(r"page size of (\d+)", stats).group(1))
    return sum(int(re.search(fr"Pages {key}:\s+(\d+)", stats).group(1))
               for key in ("free", "speculative", "inactive")) * page


def machine(mode, data, before):
    def sysctl(key):
        return read_system("/usr/sbin/sysctl", "-n", key)
    expected = {"system.os_name": "macos",
                "system.os_build": read_system("/usr/bin/sw_vers", "-buildVersion"),
                "system.os_version": read_system("/usr/bin/sw_vers", "-productVersion")}
    if mode == "document":
        cpu = sysctl("machdep.cpu.brand_string")
        physical, logical = int(sysctl("hw.physicalcpu")), int(sysctl("hw.logicalcpu"))
        installed = int(sysctl("hw.memsize"))
        # Other applications can allocate memory between Mach samples.
        after = available_bytes()
        value = data["conditions.available_bytes"]
        require(min(before, after) - GIB <= value <= max(before, after) + GIB,
                "available memory outside vm_stat range")
    else:
        large = mode == "large"
        cpu = "Synthetic " + mode
        physical = logical = 10 if large else 8
        installed = (16 if large else 8) * GIB
        expected["conditions.available_bytes"] = (9 if large else 3) * GIB
    expected.update({"system.cpu_model": cpu, "system.physical_cores": physical,
                     "system.logical_cores": logical, "conditions.installed_bytes": installed})
    readings = {k for k in data if k.startswith(("system.", "conditions."))}
    require(readings == set(expected) | {"conditions.available_bytes", "conditions.observed_ns"},
            "unapproved or absent machine field")
    for key, value in expected.items():
        require(data[key] == value, f"machine mismatch in {key}")


def any_value(value):
    require(len(value) == 1, "ambiguous OTLP value")
    kind, item = next(iter(value.items()))
    if kind == "arrayValue":
        return [any_value(row) for row in item["values"]]
    if kind == "kvlistValue":
        return fields(item["values"])
    if kind == "intValue":
        require(isinstance(item, str) and item.isdecimal(), "bad integer encoding")
        return int(item)
    require(type(item) in {"stringValue": (str,), "boolValue": (bool,),
                           "doubleValue": (int, float)}.get(kind, ()), "unexpected OTLP type")
    return item


def fields(attributes):
    result = {attr["key"]: any_value(attr["value"]) for attr in attributes}
    require(len(result) == len(attributes), "repeated attribute")
    return result


def attrs(record):
    return fields(record.get("attributes", []))


def metadata(mode, record, original, before):
    data = {key.removeprefix("bruk.metadata."): value for key, value in attrs(record).items()
            if key.startswith("bruk.metadata.")}
    document = mode == "document"
    schema = DOCUMENT if document else DEVELOPMENT
    expected = {**original, "workflow.id": schema["workflow_id"],
                "partial": True, "settings.isolated_worktree": True,
                "modules": [{"id": mid, "version": "1.0.0"} for mid in ("fixture.offline", "fixture.receiver")]}
    expected["settings.max_parallel_steps"] = 4 if document else 2
    if not document:
        models = sorted((item["step_id"], item.get("model")) for item in data["models"])
        require(models == [("implementation.solve", "gpt-5.5"), ("planning.write", "gpt-5.5"),
                           ("review.correctness", None), ("review.style", None)], "configured models")
    # The isolated worktree is created later. Its dirtiness is not known yet.
    require("repository.dirty" not in data, "unexpected parent checkout state")
    for key, file, constant in (("bruk_version", "factory-types/src/util.rs", "BRUK_APP_VERSION"),
                                ("runtime_version", "factory-workflow-runtime/src/checkpoint.rs", "RUNTIME")):
        source = (ROOT / "crates" / file).read_text()
        expected[key] = re.search(fr'const {constant}: &str = "([^"]+)"', source).group(1)
    require(data["bruk_build"] in ("debug", "release"), "build profile")
    for key, value in expected.items():
        require(data[key] == value, f"snapshot mismatch in {key}")
    names = ["planner"] if document else ["planner", "reviewer", "implementer"]
    skills = ["minimal-diffs"] if document else ["minimal-diffs", "test-verification"]
    for kind, ids in (("agents", names), ("skills", skills)):
        require(sorted(item["sha256"] for item in data[kind]) ==
                sorted(definition(kind, name) for name in ids), f"{kind} digests")
    if mode in ALL_SIGNALS:
        machine(mode, data, before)
    else:
        require(not any(k.startswith(("conditions.", "system.")) for k in data),
                "unexpected machine fields")


def privacy(mode, batches, module):
    logs = [batch for batch in batches if "resourceLogs" in batch]
    for value in (batches, module):
        text = json.dumps(value)
        for marker in ("PRIVATE-", "NOTE_CANARY", "CREDENTIAL_CANARY", "Prefer underscores", "Unicode spaces",
                       "No multiword rule", '"Ada"', '"ada"', "ada-lovelace", "transient",
                       json.dumps('{"passed":true,"slices":2}'), "report.json", "plan.json",
                       "/Users/", "/Library/", "bruk.audit", "signature",
                       "bruk.checkpoint", "hardware_model", "serial_number", "host.name",
                       "host.id", "machine_id", "device_id", "mac_address"):
            require(marker not in text, "sensitive data in telemetry")
        require(("ORDINARY_REPLY_CONTROL" in text) == (mode == "document"),
                "ordinary-reply capture control")
    require("ORDINARY_REPLY_CONTROL" not in json.dumps(logs), "reply in Logs")
    module_text = json.dumps(module)
    require(all(s not in module_text for s in
                ('"system":', '"conditions":', "cpu_model", "installed_bytes", "available_bytes", "os_build")),
            "machine readings sent to module")


def records(batches, signal, key):
    for batch in batches:
        for resource in batch.get("resource" + signal, []):
            service = attrs(resource["resource"])
            require(service["service.name"] == "Bruk", "service name")
            if signal == "Logs":
                require(len(service) == 1, "unexpected Logs resource")
            for group in resource["scope" + signal]:
                require(group["scope"]["name"] == "dev.bruk" and group["scope"]["version"] == "1",
                        "unexpected scope or schema")
                yield from group[key]


def check_log(record, schema):
    name = record["eventName"]
    data = attrs(record)
    require(type(data["bruk.schema_version"]) is int and data["bruk.schema_version"] == 1 and
            record["severityNumber"] == 9 and
            not record.get("body") and int(record["observedTimeUnixNano"]) >=
            int(record["timeUnixNano"]) > 0, "Logs envelope")
    for key in ("bruk.event_id", "bruk.run_id"):
        require(re.fullmatch("[0-9a-f]{32}", data[key]), "event or run identity")
    if name == "run.metadata":
        require(data["bruk.provenance"] == "host_observation", "metadata provenance")
        return
    require(data["bruk.workflow_id"] == schema["workflow_id"] and
            data["bruk.step_id"] in schema["steps"].values() and
            re.fullmatch("[0-9a-f]{16}", data["bruk.step_execution_id"]), "step identity")
    step = data["bruk.step_id"]
    if step == "planning.decide":
        provenance = "operator_choice"
    elif step.startswith("review.") or step in ("planning.write", "implementation.solve"):
        provenance = "agent_claim"
    else:
        provenance = "workflow_assertion"
    require(data["bruk.provenance"] == provenance, "event provenance")
    require(data["bruk.kind"] in ("transition", "completion"), "occurrence type")
    declared = schema["events"][name]["fields"]
    require(all(key.removeprefix("bruk.workflow.") in declared
                for key in data if key.startswith("bruk.workflow.")), "undeclared workflow attribute")
    for field, spec in declared.items():
        key = "bruk.workflow." + field
        if spec.get("optional") and key not in data:
            continue
        value = data[key]
        if spec["type"] == "category":
            require(value in spec["values"], "category")
        elif spec["type"] == "reference":
            require(re.fullmatch("[0-9a-f]{32}", value), "opaque reference")
        else:
            require(type(value) is {"count": int, "boolean": bool}[spec["type"]], "typed field")


def verify(mode, folder, profile, before):
    batches = list(queries.read(folder.glob("*.jsonl")))
    module = json.loads((profile / "receiver.json").read_text())
    privacy(mode, batches, module)
    if mode == "off":
        require(not batches and not module, "delivery after stop")
        return []
    logs = list(records(batches, "Logs", "logRecords"))
    document = mode == "document"
    schema = DOCUMENT if document else DEVELOPMENT
    require(logs and len({attrs(log)["bruk.run_id"] for log in logs}) == 1, "single profile run")
    for log in logs:
        check_log(log, schema)
    launches = [log for log in logs if log["eventName"] == "run.metadata"]
    require(launches and all(log == launches[0] for log in launches), "conflicting launch records")
    metadata(mode, launches[0], fixture(profile, document), before)
    events = [log for log in logs if log["eventName"] != "run.metadata"]
    if mode not in ALL_SIGNALS:
        require(not module and not any(log.get("traceId") or log.get("spanId") for log in logs)
                and all(list(batch) == ["resourceLogs"] for batch in batches)
                and not any(k.startswith(("bruk.conditions.", "bruk.system."))
                            for event in events for k in attrs(event)),
                "unexpected delivery with only Logs enabled")
    if mode in ("revoke", "interrupt"):
        if mode == "revoke":
            require(any(r["eventName"] == "delivery.plan_written" for r in events),
                    "no delivery before revocation")
        require(all(attrs(log)["bruk.step_id"].startswith(("planning.", "review."))
                    and log["eventName"] != "delivery.plan_approved" for log in events),
                "unexpected delivery after interruption")
        return []
    require(len(launches) == 1, "unexpected launch replay count")
    require(len({attrs(log)["bruk.event_id"] for log in logs}) == 1 + len(events),
            "event IDs reused for different occurrences")
    if mode in ALL_SIGNALS:
        spans = list(records(batches, "Spans", "spans"))
        by_id = {(s["traceId"], s["spanId"]): s for s in spans}
        require(len(by_id) == len(spans), "duplicate span")
        for log in logs:
            span = by_id[log["traceId"], log["spanId"]]
            data = attrs(log)
            require(attrs(span)["bruk.run_id"] == data["bruk.run_id"], "wrong trace")
            if log["eventName"] == "run.metadata":
                require(span["name"] == "workflow.run", "wrong launch span")
            else:
                require(log["spanId"] == data["bruk.step_execution_id"] and
                        span["name"] == "workflow.step" and
                        attrs(span)["bruk.outcome"] == data["bruk.outcome"], "wrong step span")
                occurred = int(log["timeUnixNano"])
                require(occurred - int(span["startTimeUnixNano"]) == data["bruk.duration_ns"] > 0
                        and occurred <= int(span["endTimeUnixNano"]), "step duration outside span")
                launch = attrs(launches[0])
                require(data["bruk.conditions.observed_ns"] == occurred >
                        launch["bruk.metadata.conditions.observed_ns"] and
                        {k for k in data if k.startswith("bruk.conditions.")} ==
                        {"bruk.conditions.observed_ns", "bruk.conditions.available_bytes"} and
                        0 <= data["bruk.conditions.available_bytes"] <=
                        launch["bruk.metadata.conditions.installed_bytes"],
                        "missing later observation")
        traces = [r["record"] for b in module if b["version"] == 1
                  for r in b["records"] if r["signal"] == "trace"]
        require(Counter((t["context"]["trace_id"], t["context"]["span_id"]) for t in traces)
                == Counter(by_id.keys()), "module span coverage")
        for item in traces:
            context = item["context"]
            direct = by_id[context["trace_id"], context["span_id"]]
            facts = attrs(direct)
            require(item["operation"] == direct["name"] and item["outcome"] == facts["bruk.outcome"] and
                    item["start_ns"] == int(direct["startTimeUnixNano"]) and
                    item["end_ns"] == int(direct["endTimeUnixNano"]), "module span timing")
            if item["operation"] == "agent.turn" and not document:
                usage = item["fields"]["usage"]
                require(usage["input_tokens"] == facts["bruk.usage.input_tokens"] == 10 and
                        usage["output_tokens"] == facts["bruk.usage.output_tokens"] == 2 and
                        usage["cost_micros"] == facts.get("bruk.usage.cost_micros"),
                        "module and Collector usage")
            reply = "ORDINARY_REPLY_CONTROL" if document and item["operation"] == "agent.prompt" else None
            require(item["fields"]["content"]["reply"] == facts.get("bruk.content.reply") == reply,
                    "unexpected reply capture")
        received = [r for b in module if b["version"] == 2 for r in b["records"]]
        require(Counter(r["event_id"] for r in received) ==
                Counter(attrs(log)["bruk.event_id"] for log in logs), "module occurrence IDs")
    if document:
        require(len(events) == 1 and attrs(events[0])["bruk.workflow.passed"] is False and
                attrs(events[0])["bruk.workflow.criterion"] == "citations", "document decision")
        return []
    require(len(events) == 26, "unexpected authored event count")
    executions = {}
    for log in events:
        data = attrs(log)
        key = (data["bruk.step_id"], data["bruk.step_attempt"])
        execution = data["bruk.step_execution_id"]
        require(executions.setdefault(key, execution) == execution, "event/attempt mismatch")
    require(len({attrs(r)["bruk.lane_id"] for r in events
                 if r["eventName"] == "delivery.review_completed"}) == 2, "parallel lanes")
    expected = Counter(schema["steps"][visit["invoke"]] for visit in EXPECTED["attempts"])
    require(len(set(executions.values())) == len(EXPECTED["attempts"]) and
            Counter(step for step, _ in executions) == expected, "missing or duplicate attempts")
    return batches


def answers(result, full):
    require(result["reviewers"] == [
        dict(reviewer="correctness", reviews=1, reviews_with_gaps=0, findings=1, valid=1,
             invalid=0, unknown_verdict=0, fixed=1, dismissed=0, unresolved=0, missing_disposition=0),
        dict(reviewer="style", reviews=1, reviews_with_gaps=0, findings=2, valid=0,
             invalid=1, unknown_verdict=1, fixed=0, dismissed=1, unresolved=0, missing_disposition=1)
    ], "reviewers and disposition gaps")
    require(result["red_tests"] == [
        dict(eligible=2, edited=0, unchanged=2, missing_comparisons=0, classified=2)
    ], "RED coverage")
    require(result["plans"] == [
        dict(planning_model="gpt-5.5", plans=1, samples=1, revisions=1, mean_revisions=1,
             retries=0, missing_history=0, not_approved=0)
    ], "revision history")
    require(result["rework"] == [
        dict(reopens=1, reopens_without_criteria=0, missing_references=0, retries=1, starts=0)
    ] and result["criteria"] == [dict(criterion="coverage", reason="omission", reopens=1)],
            "reopen and failed check")
    require(result["divergence"] == [
        dict(assessed=3, deviates=1, matches=2, unassessed=0, unmatched_approval=0,
             units_without_comparison=0)
    ], "comparisons to approved version")
    costs = result["costs"]
    if full:
        # The style review touches both units. Correctness reports on the second.
        expected = [("slice", 1, 200, None, 0, "observed"),
                    ("slice", 3, 300 + 500, 400, 0, "observed"),
                    ("shared", 1, None, None, 1, "partial"),
                    ("unlinked", 2, 1000 + 1200, None, 0, "observed")]
        keys = ("bucket", "observations", "reported_micros", "estimated_micros",
                "unreported", "coverage")
        require(sorted(tuple(r[k] for k in keys) for r in costs) == sorted(expected),
                "cost attribution or unreported cost")
        totals = {(r["metric"], r["operation"], r["kind"]): r["total"] for r in result["trends"]}
        require(totals["bruk.operation.completed", "agent.turn", None] == 7 and
                round(totals["bruk.usage.cost", "agent.turn", "reported"] * 1e6) == 3200 and
                round(totals["bruk.usage.cost", "agent.turn", "estimated"] * 1e6) == 400,
                "delta metrics")
    else:
        require(len(costs) == 3 and all(r["coverage"] == "no_traces" and
                r["reported_micros"] is None and r["estimated_micros"] is None
                and r["observations"] == 0 for r in costs) and not result["trends"],
                "Logs-only cost coverage")


def gaps(batches):
    # Replay complete OTLP requests, but never a delta metric. Changed grants
    # or dropped observations are separate experiments with fresh databases.
    from copy import deepcopy
    replay = batches + [batch for batch in batches if "resourceMetrics" not in batch]
    result = queries.query(replay)
    require(result["duplicates"] == {
        "logs": len(list(records(batches, "Logs", "logRecords"))),
        "spans": len(list(records(batches, "Spans", "spans")))
    }, "replay counts")
    answers(result, True)
    missing = deepcopy(batches)
    for batch in missing:
        for resource in batch.get("resourceLogs", []):
            for scope in resource["scopeLogs"]:
                kept = []
                for log in scope["logRecords"]:
                    name = log["eventName"]
                    if name in ("run.metadata", "delivery.criterion_rework", "delivery.plan_comparison",
                                "delivery.green_test_comparison", "delivery.finding_reported"):
                        continue
                    if name == "delivery.plan_written":
                        log["attributes"] = [a for a in log["attributes"]
                                             if a["key"] != "gen_ai.response.model"]
                    kept.append(log)
                scope["logRecords"] = kept
    result = queries.query(missing)
    require(result["plans"][0]["planning_model"] == "unknown" and
            result["red_tests"][0]["missing_comparisons"] == 2 and
            result["rework"][0]["reopens_without_criteria"] == 1 and
            result["divergence"][0]["units_without_comparison"] == 2 and
            result["divergence"][0]["assessed"] == 0 and
            all(r["reviews_with_gaps"] == 1 for r in result["reviewers"]) and
            all(r["missing_metadata"] for r in result["durations"]), "unlabelled gaps")


def compare(received):
    # Use only the Collector payloads. Compute independent timing expectations
    # before joining profiles. Durations are measurements, never constants.
    ids = set()
    attempts = set()
    samples = {}
    for mode, batches in received.items():
        full = mode != "logs"
        result = queries.query(batches, (*queries.REPORTS, "operations"))
        answers(result, full)
        require(result["duplicates"] == {"logs": 0, "spans": 0}, "unplanned replay")
        logs = list(records(batches, "Logs", "logRecords"))
        launch = attrs(next(log for log in logs if log["eventName"] == "run.metadata"))
        run = launch["bruk.run_id"]
        events = {attrs(r)["bruk.step_execution_id"]: attrs(r)
                  for r in logs if r["eventName"] != "run.metadata"}
        require(run not in ids and attempts.isdisjoint(events), "cross-profile ID reuse")
        if full:
            first = next(r["bruk.workflow.work_unit"] for r in events.values()
                         if r["bruk.step_id"] == "tests.baseline" and r["bruk.step_attempt"] == 1)
            require(any(r["work_unit"] == first and r["reported_micros"] == 200
                        for r in result["costs"]), "cost attributed to wrong unit")
        ids.add(run)
        attempts.update(events)
        cohort = {k: launch.get("bruk.metadata.system." + k)
                  for k in ("cpu_model", "physical_cores", "logical_cores", "os_name", "os_build")}
        # The synthetic readings stay constant during each run. The SQL
        # example uses 4 GiB ranges and keeps withheld values NULL.
        floor = {"large": 8, "small": 0, "logs": None}[mode]
        cohort.update(installed_bytes=launch.get("bruk.metadata.conditions.installed_bytes"),
                      launch_gib_floor=floor, finish_gib_floor=floor,
                      bruk_version=launch["bruk.metadata.bruk_version"],
                      source_sha256=launch["bruk.metadata.workflow.source_sha256"],
                      frozen_sha256=launch["bruk.metadata.frozen_execution_sha256"],
                      timing="span" if full else "log")
        spans = {s["spanId"]: s for s in records(batches, "Spans", "spans")}
        require(Counter(r["execution"] for r in result["operations"]) == Counter(events.keys()),
                "wrong timing population")
        for row in result["operations"]:
            execution = row["execution"]
            event = events[execution]
            elapsed = event["bruk.duration_ns"]
            if full:
                span = spans[execution]
                elapsed = int(span["endTimeUnixNano"]) - int(span["startTimeUnixNano"])
            require(row["elapsed_ns"] == elapsed and elapsed > 0 and row["comparable"] and
                    row["visit"] == event["bruk.step_attempt"] and row["step_id"] == event["bruk.step_id"]
                    and row["run_id"] == run and cohort.items() <= row.items(), "attempt timing")
            if event["bruk.step_id"] == "implementation.solve":
                expected_model = "claude-opus-4-6" if row["visit"] == 3 else "gpt-5.5"
                require(row["model"] == expected_model and
                        row["agent_sha256"] == definition("agents", "implementer"),
                        "reported model and executing agent")
            if event["bruk.step_id"] == "review.style":
                require(row["model"] is None, "missing model")
            if event["bruk.step_id"] == "tests.baseline":
                key = (cohort["cpu_model"], event["bruk.step_attempt"] > 1)
                _, values = samples.setdefault(key, (cohort, []))
                values.append(elapsed)
    gaps(received["large"])
    combined = queries.query([batch for stream in received.values() for batch in stream])
    require(len(combined["criteria"]) == 1 and combined["criteria"][0]["reopens"] == 3 and
            {r["reviewer"]: r["reviews"] for r in combined["reviewers"]} ==
            {"correctness": 3, "style": 3}, "shared reviewer or criterion IDs")
    rows = [r for r in combined["durations"] if r["step_id"] == "tests.baseline"]
    require(len(rows) == len(samples) == 6 and
            len({(r["source_sha256"], r["frozen_sha256"]) for r in rows}) == 1,
            "shared frozen definitions or machine cohorts")
    for row in rows:
        cohort, values = samples.pop((row["cpu_model"], row["repeat_visit"]))
        require(cohort.items() <= row.items() and
                row["runs"] == 1 and row["timed"] == len(values) and
                row["mean_ms"] == sum(values) / len(values) / 1e6 and
                row["min_ms"] == min(values) / 1e6 and row["max_ms"] == max(values) / 1e6,
                "hardware timing aggregate")
    return {"profiles": len(ids), "attempts": len(attempts),
            "tests.baseline": [{k: row[k] for k in ("cpu_model", "timing", "repeat_visit",
                                                    "timed", "mean_ms")} for row in rows]}
