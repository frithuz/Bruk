#!/usr/bin/env python3
"""Check the production encoder against the local disposable Langfuse project."""
import argparse
from datetime import datetime
import json
from pathlib import Path
import subprocess
import time
from urllib.parse import urlencode

from replay import client


def fixture(chat):
    result = subprocess.run([
        "cargo", "test", "--locked", "--quiet", "-p", "factory-module-langfuse",
        "--lib", "print_module_replay", "--", "--ignored", "--nocapture",
    ], cwd=Path(__file__).resolve().parents[3], check=True, text=True, stdout=subprocess.PIPE)
    prefix = "CHAT " if chat else "OTLP "
    return json.loads(next(line[len(prefix):] for line in result.stdout.splitlines()
                           if line.startswith(prefix)))


def verify(port, payload, chat):
    api = client(port)
    scope = payload["resourceSpans"][0]["scopeSpans"][0]
    spans = scope["spans"]
    expected = {s["spanId"]: s for s in spans}
    assert len(expected) == len(spans)
    # Simulate missing parents during ingestion and delayed root delivery.
    for roots in (False, True):
        scope["spans"] = [s for s in spans if ("parentSpanId" not in s) == roots]
        reply = api("otel/v1/traces", payload)
        assert not reply.get("partialSuccess", {}).get("rejectedSpans")
        time.sleep(2)
    check(api, port, expected, chat)


def check(api, port, expected, chat):
    query = "v2/observations?limit=100&fields=core,usage,model,metadata,basic,time,io"
    deadline = time.monotonic() + 45
    while True:
        matches = [r for r in api(query)["data"] if r["id"] in expected]
        rows = {r["id"]: r for r in matches}
        assert len(rows) == len(matches), "repeated observation"
        if rows.keys() == expected.keys():
            break
        if time.monotonic() > deadline:
            raise RuntimeError(f"Found {len(rows)} of {len(expected)} observations")
        time.sleep(1)
    totals, costs, sessions = {}, {}, set()
    for sid, s in expected.items():
        attrs = {a["key"]: a["value"]["stringValue"] for a in s["attributes"]}
        row = rows[sid]
        provider = attrs["langfuse.observation.metadata.provider"]
        assert row["name"] == s["name"]
        for key in ("input", "output"):
            assert row[key] == attrs.get("langfuse.observation." + key), (s["name"], key)
        assert row["traceId"] == s["traceId"] and row["parentObservationId"] == s.get("parentSpanId")
        assert row["type"] == attrs["langfuse.observation.type"].upper()
        assert row["level"] == attrs["langfuse.observation.level"]
        assert row["metadata"]["provider"] == provider
        assert row["metadata"]["outcome"] == attrs["langfuse.observation.metadata.outcome"]
        assert row["sessionId"] == attrs.get("langfuse.session.id", "")
        if row["sessionId"]:
            sessions.add(row["sessionId"])
        if "parentSpanId" not in s:
            print(provider, f"http://127.0.0.1:{port}/project/bruk554/traces/{s['traceId']}")
            start, end = (datetime.fromisoformat(row[key].replace("Z", "+00:00"))
                          for key in ("startTime", "endTime"))
            assert (end - start).total_seconds() == 1 and row["level"] == "DEFAULT"
        totals[provider] = totals.get(provider, 0) + row["usageDetails"].get("total", 0)
        if row["totalCost"] is not None:
            costs[provider] = costs.get(provider, 0) + row["totalCost"]
    assert len(sessions) == 1
    print("chat", f"http://127.0.0.1:{port}/project/bruk554/sessions/{sessions.pop()}")
    print(len(rows), "observations", totals, costs)
    if chat:
        assert totals == {"claude": 89_868} and not costs
        check_chat(rows.values())
        return
    assert totals == {"claude": 240, "codex": 480, "antigravity": 352, "bruk.openrouter": 120}
    assert costs == {"bruk.openrouter": 0.012345}
    def filtered(**condition):
        matches = api(query + "&" + urlencode({"filter": json.dumps([condition])}))["data"]
        return [r["name"] for r in matches if r["id"] in expected]

    assert filtered(type="string", column="model", operator="=", value="bruk-synthetic") == ["model.request"]
    assert filtered(type="string", column="level", operator="=", value="ERROR") == ["workflow.step"]
    assert filtered(type="stringObject", column="metadata", key="outcome", operator="=",
                    value="retry") == ["http.attempt"]


def check_chat(rows):
    roots = [r for r in rows if r["isRootObservation"]]
    assert len(roots) == 2 and len({r["traceId"] for r in roots}) == 2
    assert all(r["sessionId"] and not r["model"] for r in rows)
    for root in roots:
        assert root["name"] == "chat.turn" and root["input"] and root["output"]
        group = [r for r in rows if r["traceId"] == root["traceId"]]
        (turn,) = [r for r in group if r["name"] == "agent.turn"]
        assert turn["metadata"]["reported_model"] == "claude-opus-5-5"
        assert turn["metadata"]["cost_source"] == "estimate"
        assert turn["metadata"]["estimated_cost_usd"] == 0.002088
        tokens = turn["usageDetails"]["total"]
        assert tokens == {"What color is the sky?": 57_168, "And the grass?": 32_700}[root["input"]]
        assert sum(r["usageDetails"].get("total", 0) for r in group) == tokens
        print(root["input"], root["output"], tokens, "tokens")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, help="loopback port of a disposable Langfuse project")
    parser.add_argument("--chat", action="store_true", help="replay two turns with synthetic text")
    args = parser.parse_args()
    payload = fixture(args.chat)
    if args.port:
        verify(args.port, payload, args.chat)
    else:
        print(json.dumps(payload))
