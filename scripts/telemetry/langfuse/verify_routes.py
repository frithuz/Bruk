#!/usr/bin/env python3
"""Verify simultaneous direct OTLP, independent relay and Langfuse delivery."""
import argparse
from contextlib import contextmanager
from datetime import datetime
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import threading
import time
from urllib.parse import urlencode

from replay import client

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "scripts"))
from check_telemetry import attribute, example, require

RUNNER = runpy.run_path(str(ROOT / "scripts/self-host.py"))
INGEST = "/api/public/otel/v1/traces"


def spans(body):
    return [s for r in body["resourceSpans"] for scope in r["scopeSpans"] for s in scope["spans"]]


@contextmanager
def receiver(api, records):
    # No external hostname or credential is taken from the app. Only the
    # approved trace dialect can pass through to the disposable project.
    failures = []

    class Server(ThreadingHTTPServer):
        def handle_error(self, request, client_address):
            failures.append(sys.exc_info()[1])

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def reply(self, status, body):
            data = json.dumps(body).encode()
            self.send_response(status)
            if status == 429:
                self.send_header("Retry-After", "5")
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def vendor(self):
            require(self.headers.get("Authorization") == "Bearer VIEWER_CANARY", "viewer secret")
            require(self.headers.get("x-langfuse-ingestion-version") == "4", "viewer version")
            project = self.headers.get("langfuse-project-id")
            require(project in ("bruk554", "second"), "unknown project")
            return project

        def do_GET(self):
            require(self.path == "/api/public/projects" and self.vendor() == "bruk554", "access test")
            records.append(("connection", None))
            self.reply(200, api("projects") if api else {"data": [{"id": "bruk554"}]})

        def do_POST(self):
            size = int(self.headers["Content-Length"])
            require(0 < size < 2_000_000, "batch size")
            raw = self.rfile.read(size)
            require(b"CANARY" not in raw, "credential or content leaked")
            body = json.loads(raw)
            if self.path != INGEST:
                require(self.path in ("/v1/traces", "/v1/metrics", "/records"), "unknown path")
                expected = "Bearer KEY_CANARY" if self.path == "/v1/traces" else None
                require(self.headers.get("Authorization") == expected, "credential crossed routes")
                require(b"langfuse" not in raw.lower() and
                        not any("langfuse" in k.lower() for k in self.headers), "vendor fields")
                records.append((self.path, body))
                return self.reply(200, {})
            project = self.vendor()
            require(set(body) == {"resourceSpans"}, "vendor received another signal")
            rows = spans(body)
            require(all(attribute(s, "langfuse.observation.type") for s in rows), "vendor dialect")
            if any(s["name"] == "wait.machine" and
                   attribute(s, "langfuse.observation.metadata.outcome") == "held" for s in rows):
                records.append(("denied", rows))
                return self.reply(429, {})
            records.append((project, rows))
            reply = api("otel/v1/traces", body) if api and project == "bruk554" else {}
            require(not reply.get("partialSuccess", {}).get("rejectedSpans"), "rejected observations")
            self.reply(200, reply)

    with Server(("127.0.0.1", 0), Handler) as server:
        thread = threading.Thread(target=server.serve_forever, args=(0.03,), daemon=True)
        thread.start()
        try:
            yield server.server_port
        finally:
            server.shutdown()
            thread.join()
            if failures:
                raise failures[0]


def verify(records):
    def batches(key):
        return [payload for name, payload in records if name == key]

    require(len(batches("connection")) == 1, "connection test missing")
    direct = [s for b in batches("/v1/traces") for s in spans(b)]
    metrics = [m for b in batches("/v1/metrics") for r in b["resourceMetrics"]
               for scope in r["scopeMetrics"] for m in scope["metrics"]]
    relay = [r for b in batches("/records") for r in b["rows"]]
    vendor = [s for b in batches("bruk554") for s in b]
    ids = {s["spanId"]: s for s in vendor}
    require(len(ids) == len(vendor), "duplicate delivery")
    token_name = "bruk.usage.tokens"
    direct_total = sum(p["asDouble"] for m in metrics if m["name"] == token_name
                       for p in m["sum"]["dataPoints"])
    relay_total = sum(s["amount"] for s in relay if s.get("measure") == token_name)
    viewer_total = sum(json.loads(attribute(s, "langfuse.observation.usage_details") or "{}")
                       .get("total", 0) for s in vendor)
    require(direct_total == relay_total == viewer_total == 832, "inconsistent token totals")

    def identity(s):
        return (s["traceId"], s["spanId"], s.get("parentSpanId"), s["name"])

    require(sorted(identity(s) for s in direct) ==
            sorted((s["trace"], s["span"], s["parent"], s["operation"])
                   for s in relay if "span" in s), "direct and relay differ")
    require(len(batches("denied")) == 1 and len(batches("denied")[0]) == 1, "overload retry")
    stopped = batches("denied")[0][0]["traceId"]
    require([s["name"] for s in direct if s["traceId"] == stopped] ==
            ["workflow.preflight", "wait.machine", "workflow.resume", "workflow.run"],
            "revoked workflow incomplete")
    require([s["name"] for b in batches("second") for s in b] == ["workflow.recovery"],
            "new grant inherited old work")
    require(any(s["name"] == "workflow.cleanup" and "parentSpanId" not in s
                for s in direct), "no direct delivery after disabling viewer")
    compare = [s for s in direct if (s["traceId"] != stopped or s["name"] == "workflow.preflight") and
               (s.get("parentSpanId") or s["name"] not in ("workflow.recovery", "workflow.cleanup"))]
    require(sorted(map(identity, compare)) == sorted(map(identity, vendor)), "viewer ancestry")
    require(len({s["traceId"] for s in vendor}) == 5, "trace count")
    print("direct", len(direct), "relay", len([r for r in relay if "span" in r]),
          "viewer", len(vendor), "tokens", viewer_total)
    return ids


def run(exe, root, api=None):
    subprocess.run([sys.executable, ROOT / "examples/native-module/package.py",
                    "--example", "relay", root], check=True, stdout=subprocess.DEVNULL)
    records = []
    with receiver(api, records) as port, example(root / "acme.relay/bin/relay", root, 95) as peer:
        RUNNER["launch"](exe, root / "home", 95, probe=f"viewer {port} {peer}")
    return verify(records)


def observations(api, expected):
    """Allow asynchronous indexing. Compare viewer precision (milliseconds)."""
    query = "v2/observations?limit=100&fields=core,usage,model,metadata,basic,time"
    deadline = time.monotonic() + 60
    while True:
        matches = [r for r in api(query)["data"] if r["id"] in expected]
        rows = {r["id"]: r for r in matches}
        require(len(rows) == len(matches), "repeated observation, use a fresh disposable project")
        if rows.keys() == expected.keys():
            break
        require(time.monotonic() < deadline, "missing observations in disposable project")
        time.sleep(1)
    for sid, row in rows.items():
        sent = expected[sid]
        require(row["name"] == sent["name"] and row["traceId"] == sent["traceId"]
                and row["parentObservationId"] == sent.get("parentSpanId"), "changed ancestry")
        for prop in ("startTime", "endTime"):
            stamp = datetime.fromisoformat(row[prop].replace("Z", "+00:00"))
            require(round(stamp.timestamp() * 1000) == int(sent[prop + "UnixNano"]) // 1_000_000,
                    "viewer timestamp mismatch")
        usage = json.loads(attribute(sent, "langfuse.observation.usage_details") or "{}")
        require(row["usageDetails"].get("total") == usage.get("total"), "viewer token mismatch")
        cost = json.loads(attribute(sent, "langfuse.observation.cost_details") or "{}")
        require(row["totalCost"] == cost.get("total"), "viewer price mismatch")
    return rows


def check_viewer(api, port, expected):
    rows = observations(api, expected)
    query = "v2/observations?limit=100&fields=core,basic"
    for column, value, names in [
            ("level", "ERROR", ["workflow.step", "workflow.step", "workflow.shell"]),
            ("name", "wait.approval", ["wait.approval"]),
            ("type", "TOOL", ["agent.tool", "workflow.shell", "workflow.shell", "workflow.shell"]),
            ("model", "gpt-5.5", ["model.request"]),
            ("metadata.outcome", "retry", ["http.attempt"]),
            ("metadata.usage_kind", "turn_summary", ["agent.turn"] * 4)]:
        field, _, key = column.partition(".")
        rule = dict(type="string", column=field, operator="=", value=value)
        if key:
            rule.update(type="stringObject", key=key)
        matches = api(query + "&" + urlencode({"filter": json.dumps([rule])}))["data"]
        require(sorted(r["name"] for r in matches if r["id"] in rows) == sorted(names),
                f"unexpected {column} filter results")
    base = f"http://127.0.0.1:{port}/project/bruk554"
    sessions = [r["sessionId"] for r in rows.values() if r["name"] == "chat.turn"]
    require(len(sessions) == 2 and sessions[0] and sessions[0] == sessions[1], "session grouping")
    print("conversation", f"{base}/sessions/{sessions[0]}")
    for name, label in [("wait.approval", "workflow"), ("workflow.resume", "resumed")]:
        trace = next(r["traceId"] for r in rows.values() if r["name"] == name)
        print(label, f"{base}/traces/{trace}")


def check_managed(api, port):
    # A replay of recorded IDs from managed launches. No real provider runs.
    output = subprocess.check_output([
        "cargo", "test", "--locked", "--quiet", "-p", "factory-module-langfuse",
        "--lib", "managed_ancestry_replay", "--", "--nocapture",
    ], cwd=ROOT, text=True)
    body = json.loads(next(line[5:] for line in output.splitlines() if line.startswith("OTLP ")))
    expected = {s["spanId"]: s for s in spans(body)}
    scope = body["resourceSpans"][0]["scopeSpans"][0]
    # Delay titles until after the roots. The ACP summary must still count once.
    for titles in (False, True):
        scope["spans"] = [s for s in expected.values() if (s["name"] == "model.title") == titles]
        reply = api("otel/v1/traces", body)
        require(not reply.get("partialSuccess", {}).get("rejectedSpans"), "native replay rejection")
        if not titles:
            time.sleep(2)
    rows = observations(api, expected)
    for provider in ("claude", "codex"):
        group = [r for r in rows.values() if r["metadata"]["provider"] == provider]
        turn, = [r for r in group if r["name"] == "agent.turn"]
        require(sum(r["usageDetails"].get("total", 0) for r in group) == 240, "managed usage")
        for model in (r for r in group if r["name"] in ("model.request", "model.title")):
            while model["id"] != turn["id"]:
                model = rows[model["parentObservationId"]]
        print(provider, f"http://127.0.0.1:{port}/project/bruk554/traces/{turn['traceId']}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--build", action="store_true", help="rebuild the Dev bundle first")
    parser.add_argument("--port", type=int, help="local disposable Langfuse port for viewer checks")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="bruk-viewer-") as temp:
        root = Path(temp).resolve()
        exe = RUNNER["snapshot"](root / RUNNER["BUNDLE"].name, args.build)
        api = client(args.port) if args.port else None
        expected = run(exe, root, api)
        if api:
            check_viewer(api, args.port, expected)
            check_managed(api, args.port)


if __name__ == "__main__":
    main()
