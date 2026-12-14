#!/usr/bin/env python3
"""BRUK-554. Emit synthetic OTLP/HTTP JSON batches or replay into a disposable local v4 project."""
import argparse
import getpass
import http.client
import json
import secrets
import sys
import time
from urllib.parse import urlencode


def attributes(fields):
    return [{"key": k, "value": {"stringValue": str(v)}} for k, v in fields.items()]


def fixture():
    # All times are illustrative. Only the sanitized tree shapes and usage come from
    # the managed-build replays. Replaying generates fresh W3C IDs for every operation.
    epoch = time.time_ns() - 60_000_000_000
    conversation = secrets.token_hex(16)
    traces = {}

    def trace(case, provider, chat=False):
        tid = secrets.token_hex(16)
        traces[case] = []
        fields = {
            "langfuse.trace.name": case,
            "langfuse.trace.metadata.provider": provider,
            "langfuse.trace.metadata.workflow": "review" if not chat else "chat",
        }
        if chat:
            fields["langfuse.session.id"] = conversation

        def span(name, kind, start, end, parent=None, *, error=False, **extra):
            entry = dict(
                traceId=tid, spanId=secrets.token_hex(8), name=name, kind=1,
                startTimeUnixNano=str(epoch + start * 1_000_000),
                endTimeUnixNano=str(epoch + end * 1_000_000),
                status={"code": 2 if error else 1},
                attributes=attributes({
                    **fields,
                    "langfuse.observation.type": kind,
                    "langfuse.observation.level": "ERROR" if error else "DEFAULT",
                    **{"langfuse.observation." + k: v for k, v in extra.items()},
                }),
            )
            if parent:
                entry["parentSpanId"] = parent["spanId"]
            traces[case].append(entry)
            return entry

        return span

    # BRUK-550 tool. Split out the title and keep the ACP aggregate informational.
    span = trace("workflow", "claude")
    root = span("run", "chain", 0, 1600)
    branch = span("parallel.review", "chain", 10, 1100, root)
    span("parallel.checks", "chain", 10, 800, root)
    span("step.attempt.1", "chain", 15, 140, branch, error=True)
    retry = span("step.attempt.2", "chain", 145, 1090, branch)
    agent = span("turn", "agent", 150, 1040, retry, **{
        "metadata.acp_tokens": 240, "metadata.estimated_usd": 0.002088,
    })
    native = span("claude_code.interaction", "span", 160, 1030, agent)
    span("title", "generation", 161, 201, native, **{"metadata.background_tokens": 120})
    for start in (200, 750):
        span("claude_code.llm_request", "generation", start, start + 250, native, **{
            "metadata.model": "claude-opus-5-5",
            "usage_details": json.dumps(dict(input=60, cache_read=30, cache_write=10, output=20, total=120)),
        })
    tool = span("claude_code.tool", "tool", 460, 740, native)
    span("approval", "span", 465, 500, tool)
    span("execution", "span", 505, 735, tool)
    span("hold", "span", 1100, 1500, root)
    span("resume", "chain", 1500, 1590, root)

    # BRUK-551 lead/helper. Keep only the operation, sampling and stream levels.
    # Reasoning tokens are included in output. Do not sum them a second time.
    span = trace("delegation", "codex", True)
    lead = span("lead", "agent", 2000, 3900, **{"metadata.acp_tokens": 360})
    child = span("helper", "agent", 2600, 3000, lead, **{"metadata.acp_tokens": 120})
    for turn, start in [(lead, 2050), (lead, 2300), (child, 2650), (lead, 3300)]:
        request = span("run_sampling_request", "generation", start, start + 220, turn, **{
            "metadata.model": "gpt-6.2-sol", "metadata.reasoning_tokens": 7,
            "usage_details": json.dumps(dict(input=70, cache_read=30, output=20, total=120)),
        })
        span("responses.stream_request", "span", start + 5, start + 215, request)
    span("wait", "span", 2610, 3010, lead)

    # BRUK-552 passive tool and failed follow-up. No measured model request.
    span = trace("transcript", "antigravity", True)
    turn = span("turn", "agent", 4100, 5000, **{"metadata.acp_tokens": 352})
    for at, tokens in ((4300, 120), (4950, 232)):
        span("response", "event", at, at, turn, **{"metadata.tokens": tokens})
    span("tool", "tool", 4400, 4600, turn)
    span = trace("partial", "antigravity", True)
    turn = span("incomplete", "agent", 5100, 5600, **{"metadata.known_tokens": 120})
    span("response", "event", 5300, 5300, turn, **{"metadata.tokens": 120})

    span = trace("stream-failure", "codex", True)
    failure = span("failed", "agent", 6000, 6500, error=True)
    span("responses.stream_request", "span", 6200, 6400, failure, error=True)
    # A separate root can refer to a verified related trace without a broken parent.
    span = trace("separate-root", "codex")
    span("background", "span", 6120, 6220, **{"metadata.related_trace": failure["traceId"]})

    span = trace("pricing-control", "synthetic")
    control = span("pricing", "chain", 7100, 7700)
    for i, label in enumerate(("inferred", "reported", "unknown")):
        attrs = {"usage_details": json.dumps(dict(input=100, output=20, total=120))}
        attrs["metadata.model" if label == "unknown" else "model.name"] = "bruk-synthetic"
        if label == "reported":
            attrs["cost_details"] = json.dumps(dict(total=0.012345))
        span(label, "generation", 7110 + i * 100, 7200 + i * 100, control, **attrs)

    return traces, conversation


def batches(traces):
    workflow = traces["workflow"]
    # First send a subtree without its ancestors. Then repeat the *same* ID
    # before continuing after the hold. Deliver the title after the root closes.
    by_name = {s["name"]: s for s in workflow}
    early = [s for s in workflow if s["name"] in {
        "claude_code.llm_request", "claude_code.tool", "approval", "execution",
    }]
    late = [by_name[k] for k in ("hold", "resume", "run", "title")]
    yield early
    yield early[:1]
    yield [s for s in workflow if s not in early + late]
    yield late[:1]
    yield late[1:3]
    yield late[3:]
    for case, spans in traces.items():
        if case != "workflow":
            yield spans


def otlp(spans):
    resource = {"attributes": attributes({"service.name": "bruk-synthetic"})}
    scope = {"scope": {"name": "bruk.replay"}, "spans": spans}
    return {"resourceSpans": [{"resource": resource, "scopeSpans": [scope]}]}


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


def replay(port, traces, conversation):
    api = client(port)
    for index, spans in enumerate(batches(traces)):
        if index in (1, 4, 5):
            time.sleep(3)
        if api("otel/v1/traces", otlp(spans)).get("partialSuccess", {}).get("rejectedSpans"):
            sys.exit("The receiver rejected spans")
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


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", type=int, help="send to a disposable Langfuse on 127.0.0.1")
    args = parser.parse_args()
    traces, conversation = fixture()
    if args.port:
        replay(args.port, traces, conversation)
    else:
        for spans in batches(traces):
            print(json.dumps(otlp(spans)))
