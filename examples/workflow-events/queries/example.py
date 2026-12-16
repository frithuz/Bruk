"""Generate small, synthetic Collector-shaped batches. No Bruk installation needed."""

import argparse
from hashlib import sha256
import json
from pathlib import Path


SCHEMA = json.loads(Path(__file__).resolve().parents[1].joinpath("development.json").read_text())
GIB = 2**30


def attributes(fields):
    attrs = []
    for key, value in fields.items():
        if value is None:
            continue
        if isinstance(value, bool):
            typed = {"boolValue": value}
        elif isinstance(value, int):
            typed = {"intValue": str(value)}
        else:
            typed = {"stringValue": value}
        attrs.append({"key": key, "value": typed})
    return attrs


def batch(signal, items, rows):
    return {"resource" + signal: [{
        "resource": {"attributes": attributes({"service.name": "Bruk"})},
        "scope" + signal: [{"scope": {"name": "dev.bruk", "version": "1"}, items: rows}],
    }]}


class Run:
    def __init__(self, letter):
        self.id = letter * 32
        self.logs, self.spans = [], []
        self.ns = 1770000000000000000
        self.visits = {}
        self.execution = None

    def token(self, key, value):
        return sha256(f"{self.id}:{key}:{value}".encode()).hexdigest()[:32]

    def log(self, name, fields):
        a = {"bruk.run_id": self.id, "bruk.event_id": self.token("event", len(self.logs)),
             "bruk.schema_version": 1, **fields}
        self.logs.append({"eventName": name, "timeUnixNano": str(self.ns),
                          "observedTimeUnixNano": str(self.ns + 1000), "severityNumber": 9,
                          "attributes": attributes(a)})

    def launch(self, chip, cores, installed, available, build):
        self.log("run.metadata", {
            "bruk.provenance": "host_observation", "bruk.metadata.partial": True,
            "bruk.metadata.workflow.id": SCHEMA["workflow_id"],
            "bruk.metadata.workflow.source_sha256": "1" * 64,
            "bruk.metadata.frozen_execution_sha256": "2" * 64,
            "bruk.metadata.bruk_version": "0.9.0", "bruk.metadata.system.os_name": "macOS",
            "bruk.metadata.system.os_build": build, "bruk.metadata.system.cpu_model": chip,
            "bruk.metadata.system.physical_cores": cores, "bruk.metadata.system.logical_cores": cores,
            "bruk.metadata.conditions.installed_bytes": installed * GIB,
            "bruk.metadata.conditions.available_bytes": available * GIB,
            "bruk.metadata.conditions.observed_ns": self.ns,
        })

    def step(self, step, ms=100, model=None, outcome="success", finish=None):
        assert step in SCHEMA["steps"].values()
        self.visits[step] = self.visits.get(step, 0) + 1
        self.ns += 1000000000
        self.execution = self.token("execution", self.ns)[:16]
        self.step_fields = {
            "bruk.workflow_id": SCHEMA["workflow_id"], "bruk.step_id": step,
            "bruk.step_execution_id": self.execution, "bruk.step_attempt": self.visits[step],
            "bruk.duration_ns": ms * 1000000 if ms is not None else None,
            "bruk.outcome": outcome, "gen_ai.response.model": model,
            "bruk.agent_sha256": "3" * 64 if model else None,
            "bruk.environment": "local" if step.startswith("tests.") else None,
            "bruk.conditions.available_bytes": finish * GIB if finish is not None else None,
            "bruk.conditions.observed_ns": self.ns if finish is not None else None,
        }
        if ms is not None:
            self.span("workflow.step", ms, {"bruk.outcome": outcome})

    def event(self, name, **fields):
        name = "delivery." + name
        declaration = SCHEMA["events"][name]["fields"]
        assert all(k in fields or v.get("optional") for k, v in declaration.items())
        step = self.step_fields["bruk.step_id"]
        origin = "workflow_assertion" if step.startswith("tests.") else (
            "operator_choice" if step == "planning.decide" else "agent_claim")
        a = {"bruk.provenance": origin, "bruk.kind": "transition", **self.step_fields}
        for key, value in fields.items():
            spec = declaration[key]
            if spec["type"] == "reference":
                value = self.token(key, value)
            if spec["type"] == "category":
                assert value in spec["values"]
            a["bruk.workflow." + key] = value
        self.log(name, a)

    def span(self, name, ms, fields):
        span_id = self.execution if name == "workflow.step" else self.token("span", len(self.spans))[:16]
        self.spans.append({
            "name": name, "traceId": self.id, "spanId": span_id,
            "startTimeUnixNano": str(self.ns - ms * 1000000), "endTimeUnixNano": str(self.ns),
            "attributes": attributes({"bruk.run_id": self.id, "bruk.step_execution_id": self.execution,
                                      "bruk.outcome": "success", "bruk.incomplete": False, **fields}),
        })

    def charge(self, micros, estimated=False, operation="agent.turn", source="module"):
        self.span(operation, 50, {
            "bruk.source": source, "bruk.usage.scope": "turn", "bruk.usage.input_tokens": 12,
            "bruk.usage.cost_micros": micros, "bruk.usage.cost_is_estimate": estimated,
            "gen_ai.response.model": self.step_fields["gen_ai.response.model"],
        })


def examples():
    a, b, c = Run("a"), Run("b"), Run("c")
    a.launch("Apple M4", 10, 16, 9, "24F74")
    b.launch("Apple M2", 8, 8, 3, "24G90")
    for run in (a, b, c):
        run.step("planning.write", model=None if run is b else "gpt-5.5")
        run.event("plan_written", plan=1, version=1, revision=0)
        if run is a:
            run.charge(1000)
            run.step("planning.write", outcome="failure")
            run.event("plan_retry", plan=1)
        if run is not b:
            run.step("planning.write", model="gpt-5.5" if run is a else "claude-opus-4-6")
            run.event("plan_revised", plan=1, version=2, revision=1, reason="review")
            if run is a:
                run.charge(1200)
        run.step("planning.decide", ms=None if run is c else 100)
        run.event("plan_approved", plan=1, version=1 if run is b else 2)

    a.step("review.correctness")
    a.event("review_completed", reviewer="correctness", review=1, findings=1)
    a.event("finding_reported", reviewer="correctness", review=1, finding=1, work_unit=1)
    a.charge(400, estimated=True)
    a.step("review.style")
    a.event("review_completed", reviewer="style", review=2, findings=2)
    for finding in (2, 3):
        a.event("finding_reported", reviewer="style", review=2, finding=finding, work_unit=2)
    a.charge(None)
    a.step("planning.decide")
    a.event("finding_disposition", finding=1, verdict="valid", disposition="fixed")
    a.event("finding_disposition", finding=2, verdict="invalid", disposition="dismissed")
    b.step("review.correctness")
    b.event("review_completed", reviewer="correctness", review=1, findings=0)
    b.step("review.style")
    b.event("review_completed", reviewer="style", review=2, findings=1)
    b.event("finding_reported", reviewer="style", review=2, finding=1, work_unit=1)
    b.step("planning.decide")
    b.event("finding_disposition", finding=1, verdict="unknown", disposition="unresolved")

    for unit, baseline, result, price in [(1, 1, "unchanged", 200), (2, 2, "edited", 300),
                                          (2, 3, "unchanged", 500)]:
        a.step("tests.baseline", ms=90 + 10 * baseline, finish=6)
        a.event("red_baseline", work_unit=unit, baseline=baseline)
        if baseline < 3:
            a.event("slice_transition", work_unit=unit, phase="red", reason="start")
        a.step("implementation.solve", model="gpt-5.5")
        a.event("slice_transition", work_unit=unit, phase="green", reason="advance")
        a.charge(price)
        if baseline == 3:
            late = a.spans.pop()
        a.step("tests.compare")
        a.event("green_test_comparison", work_unit=unit, baseline=baseline,
                comparison=result, added_tests=3 if unit == 1 else 0)
        if baseline == 2:
            a.event("slice_transition", work_unit=2, phase="red", reason="reopen", rework=1)
            for criterion in ("coverage", "correctness"):
                a.event("criterion_rework", work_unit=2, rework=1, criterion=criterion, reason="omission")
        else:
            a.event("plan_comparison", work_unit=unit, plan=1, version=2,
                    assessment="matches" if unit == 1 else "deviates")
    a.step("implementation.solve", model="gpt-5.5")
    for unit in (1, 2):
        a.event("slice_transition", work_unit=unit, phase="done", reason="advance")
    a.charge(50, operation="model.request")
    a.charge(50, operation="model.request", source="native")
    a.span("wait.child", 40, {})
    a.step("tests.check", ms=500, outcome="failure", finish=6)
    a.event("slice_transition", work_unit=2, phase="green", reason="retry")
    a.step("tests.check", ms=400, finish=6)
    a.event("slice_transition", work_unit=2, phase="done", reason="advance")

    for unit in (1, 2, 3):
        b.step("tests.baseline", ms=150 + 20 * unit, finish=2)
        b.event("red_baseline", work_unit=unit, baseline=unit)
    b.step("tests.compare")
    b.event("green_test_comparison", work_unit=1, baseline=1, comparison="unavailable")
    b.event("plan_comparison", work_unit=1, plan=1, version=1, assessment="unassessed")
    b.step("tests.compare")
    b.event("green_test_comparison", work_unit=2, baseline=2, comparison="unchanged", added_tests=2)
    b.event("plan_comparison", work_unit=2, plan=1, version=2, assessment="deviates")
    b.step("tests.check", ms=750, finish=2)
    b.event("slice_transition", work_unit=2, phase="done", reason="advance")

    yield batch("Logs", "logRecords", a.logs + b.logs + c.logs)
    yield batch("Logs", "logRecords", [a.logs[0], a.logs[-1]])  # replay after restart
    yield batch("Spans", "spans", a.spans + b.spans + c.spans)
    yield batch("Spans", "spans", [late, late])
    yield batch("Metrics", "metrics", [{
        "name": "bruk.operation.completed",
        "sum": {"aggregationTemporality": 1, "isMonotonic": True, "dataPoints": [{
            "attributes": attributes({"bruk.operation": "agent.turn", "bruk.outcome": "success"}),
            "asDouble": 7.0,
        }]},
    }])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--logs-only", action="store_true")
    args = parser.parse_args()
    for envelope in examples():
        if not args.logs_only or "resourceLogs" in envelope:
            print(json.dumps(envelope))
