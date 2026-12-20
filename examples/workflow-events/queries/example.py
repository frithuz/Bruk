"""Builders for the remaining query regression tests."""

from hashlib import sha256
import json
from pathlib import Path

from run import read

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
    fixtures = Path(__file__).with_name("fixtures")
    return read(fixtures / f"{signal}.jsonl" for signal in ("logs", "traces", "metrics"))
