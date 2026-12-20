#!/usr/bin/env python3
"""Compare Rust example payloads with a disposable loopback Langfuse project."""
import argparse
from datetime import datetime
import getpass
import http.client
import json
from pathlib import Path
import subprocess
import sys
import time
from urllib.parse import urlencode


def fixture(mode):
    output = subprocess.check_output([
        "cargo", "run", "--quiet", "--offline", "--locked", "-p", "factory-module-langfuse",
        "--example", "langfuse", "--", mode,
    ], cwd=Path(__file__).resolve().parents[3], text=True)
    return [json.loads(line) for line in output.splitlines()]


def client(port):
    # Never inherit a developer's Langfuse settings, follow redirects or use an HTTP proxy.
    secret = getpass.getpass("Disposable bruk554 project secret: ")
    headers = {
        "Authorization": "Bearer " + secret, "Content-Type": "application/json",
        "langfuse-project-id": "bruk554", "x-langfuse-ingestion-version": "4",
    }

    def api(path, payload=None):
        conn = http.client.HTTPConnection("127.0.0.1", port, timeout=15)
        try:
            conn.request("GET" if payload is None else "POST", "/api/public/" + path,
                         None if payload is None else json.dumps(payload), headers)
            response = conn.getresponse()
            if response.status != 200:
                sys.exit(f"{path} returned HTTP {response.status}")
            return json.loads(response.read())
        finally:
            conn.close()

    if [p["id"] for p in api("projects")["data"]] != ["bruk554"]:
        sys.exit("Expected a key scoped to the disposable bruk554 project")
    return api


def replay(port, payloads):
    traces = {}
    conversation = None
    api = client(port)
    for index, body in enumerate(payloads):
        if index in (1, 4, 5):
            time.sleep(3)
        if api("otel/v1/traces", body).get("partialSuccess", {}).get("rejectedSpans"):
            sys.exit("The receiver rejected spans")
        for span in body["resourceSpans"][0]["scopeSpans"][0]["spans"]:
            attrs = {a["key"]: a["value"]["stringValue"] for a in span["attributes"]}
            conversation = attrs.get("langfuse.session.id", conversation)
            traces.setdefault(attrs["langfuse.trace.name"], {})[span["spanId"]] = span
    traces = {name: list(items.values()) for name, items in traces.items()}
    base = f"http://127.0.0.1:{port}/project/bruk554"
    for name, spans in traces.items():
        print(name, base + "/traces/" + spans[0]["traceId"])
    print("chat", base + "/sessions/" + conversation)
    check_observations(api, traces)


def check_observations(api, traces):
    # events_only deployments expose the observation API, not the old trace API.
    expected = {span["spanId"]: span for group in traces.values() for span in group}
    query = "v2/observations?limit=100&fields=core,usage,model,metadata,basic,time"
    deadline = time.monotonic() + 45
    while True:
        rows = [r for r in api(query)["data"] if r["id"] in expected]
        unique = {r["id"]: r for r in rows}
        if unique.keys() == expected.keys():
            break
        if time.monotonic() >= deadline:
            sys.exit("Missing observations. Replay into an empty test project.")
        time.sleep(1)
    print(f"{len(rows)} rows, {len(unique)} distinct observations")
    for sid, row in unique.items():
        span = expected[sid]
        attrs = {item["key"]: item["value"]["stringValue"] for item in span["attributes"]}
        assert row["traceId"] == span["traceId"]
        assert row["parentObservationId"] == span.get("parentSpanId")
        assert row["type"] == attrs["langfuse.observation.type"].upper()
        assert row["level"] == attrs["langfuse.observation.level"]
        assert row["sessionId"] == attrs.get("langfuse.session.id", "")
        for key in ("workflow", "provider"):
            assert row["metadata"][key] == attrs["langfuse.trace.metadata." + key]
    for name, tokens in (("workflow", 240), ("delegation", 480), ("transcript", 352)):
        group = [unique[span["spanId"]] for span in traces[name]]
        if name == "transcript":
            assert all(r["type"] != "GENERATION" for r in group)
            measured = sum(int(r["metadata"]["tokens"]) for r in group if r["type"] == "EVENT")
        else:
            measured = sum(r["usageDetails"].get("total", 0) for r in group)
        assert measured == tokens, (name, measured)
    condition = dict(type="string", column="model", operator="=", value="bruk-synthetic")
    matches = api(query + "&" + urlencode({"filter": json.dumps([condition])}))["data"]
    assert {r["name"] for r in matches if r["id"] in expected} == {"reported", "inferred"}
    costs = {r["name"]: r["totalCost"] for r in unique.values()}
    assert costs["unknown"] is None and costs["reported"] == 0.012345
    print("Inferred USD for pricing control", costs["inferred"])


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
    parser.add_argument("--port", type=int, required=True,
                        help="loopback port of a disposable Langfuse project")
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument("--chat", action="store_true", help="two turns with synthetic text")
    modes.add_argument("--replay", action="store_true", help="independent pricing controls")
    args = parser.parse_args()
    if args.replay:
        replay(args.port, fixture("replay"))
    else:
        payload, = fixture("chat" if args.chat else "module")
        verify(args.port, payload, args.chat)
