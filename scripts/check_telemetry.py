"""Packaged self-host checks. All receivers, accounts and content are synthetic."""

from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import socket
import subprocess
import sys
import threading
import time

ROOT = Path(__file__).resolve().parents[1]
MODES = ("off", "direct", "relay", "both", "split", "stop-relay", "stop-direct",
         "denied", "busy", "slow", "offline", "cancel", "reset", "rotate")


def require(condition, message):
    if not condition:
        raise ValueError(message)


@contextmanager
def receiver(mode, records):
    if mode == "offline":
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            yield sock.getsockname()[1]
        return

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            size = int(self.headers["Content-Length"])
            body = self.rfile.read(size)
            auth = self.headers.get("Authorization")
            records.append((self.path, auth, body))
            if mode == "slow":
                time.sleep(5)
                return
            code = {"denied": 401, "busy": 429}.get(mode, 200)
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", "2")
            self.end_headers()
            self.wfile.write(b"{}")

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        worker = threading.Thread(target=server.serve_forever, args=(0.03,), daemon=True)
        worker.start()
        try:
            yield server.server_port
        finally:
            server.shutdown()
            worker.join()


@contextmanager
def example(binary, cwd, timeout, connections=1, frames=None):
    # Run the standalone SDK executable outside the app's private HOME.
    # Its stdin and stdout connect to the package's fixed loopback bridge.
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen(connections)
        listener.settimeout(timeout)
        def serve():
            try:
                connection, _ = listener.accept()
            except OSError:
                return
            with connection:
                connection.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                params = dict(stdout=connection, stderr=subprocess.DEVNULL, env={"HOME": str(cwd)}, cwd=cwd)
                if frames is None:
                    subprocess.run([binary], stdin=connection, timeout=timeout, **params)
                    return
                # Observe requests and callback results, including every
                # reader chunk delivered to the SDK before HTTP publication.
                connection.settimeout(timeout)
                with subprocess.Popen([binary], stdin=subprocess.PIPE, **params) as child:
                    try:
                        with connection.makefile("rb") as stream:
                            for line in stream:
                                frames.append(json.loads(line))
                                child.stdin.write(line)
                                child.stdin.flush()
                        child.stdin.close()
                        child.wait(timeout=3)
                    finally:
                        if child.poll() is None:
                            child.kill()
        workers = [threading.Thread(target=serve, daemon=True) for _ in range(connections)]
        for thread in workers:
            thread.start()
        yield listener.getsockname()[1]
        for thread in workers:
            thread.join(3)
            require(not thread.is_alive(), "SDK example failed to stop")


def exercise(root, exe, launch, timeout):
    subprocess.run([sys.executable, ROOT / "examples/native-module/package.py",
                    "--example", "relay", root], check=True, stdout=subprocess.DEVNULL)
    result = {}
    for mode in MODES:
        records = []
        with receiver(mode, records) as port:
            def run(peer):
                launch(exe, root / mode, timeout, probe=f"{mode} {port} {peer}")
            if mode in ("both", "split", "relay", "stop-relay", "stop-direct"):
                with example(root / "acme.relay/bin/relay", root, timeout) as peer:
                    run(peer)
            else:
                run(port)
        result[mode] = verify(mode, records)
    return result


def attribute(span, name):
    for attr in span["attributes"]:
        if attr["key"] == name:
            return next(iter(attr["value"].values()))
    return None


def hierarchy(rows):
    spans = {s["spanId"]: s for s in rows}
    require(len(spans) == len(rows), "duplicate span")
    for span in rows:
        seen = set()
        while True:
            require(int(span["startTimeUnixNano"]) <= int(span["endTimeUnixNano"]), "negative duration")
            require(span["spanId"] not in seen, "cycle")
            seen.add(span["spanId"])
            if "parentSpanId" not in span:
                require(span["name"] in ("workflow.run", "chat.turn"), "orphan root")
                break
            parent = spans[span["parentSpanId"]]
            require(span["traceId"] == parent["traceId"], "foreign parent")
            span = parent


def verify(mode, records):
    direct, relay, metrics, headers = [], [], [], []
    for path, auth, raw in records:
        require(b"CANARY" not in raw and b"langfuse" not in raw.lower(), "content leak")
        item = json.loads(raw)
        if path == "/v1/traces":
            require(auth == "Bearer KEY_CANARY" or
                    (mode == "rotate" and auth == "Bearer ROTATED_CANARY"), "wrong trace key")
            headers.append(auth)
            for resource in item["resourceSpans"]:
                for scope in resource["scopeSpans"]:
                    direct.extend(scope["spans"])
        elif path == "/v1/metrics":
            require(auth is None and b'session.id' not in raw, "private metric label or key")
            for resource in item["resourceMetrics"]:
                for scope in resource["scopeMetrics"]:
                    metrics.extend(scope["metrics"])
        else:
            require(path == "/records" and auth is None, "unexpected destination")
            relay.extend(item["rows"])
    if mode in ("off", "offline"):
        require(not records, "unexpected delivery")
        return {"requests": 0}
    if mode in ("denied", "busy", "slow", "offline", "cancel", "reset", "rotate"):
        require(direct and metrics and not relay, "outage was not exercised")
        if mode == "denied":
            require(len({s["spanId"] for s in direct}) == len(direct), "retried authorization error")
        if mode == "busy":
            require(len({s["spanId"] for s in direct}) < len(direct), "no overload retry")
        return {"requests": len(records)}
    if mode == "rotate":
        require(headers[0] == "Bearer KEY_CANARY" and headers[-1] == "Bearer ROTATED_CANARY",
                "key rotation did not reach receiver")
    if mode == "reset":
        require(direct and all(s["name"] not in ("chat.turn", "workflow.run") for s in direct),
                "delivery after reset")
        return {"requests": len(records)}
    scope = [(s["traceId"], s["spanId"], s.get("parentSpanId"), s["name"],
              attribute(s, "bruk.outcome")) for s in direct]
    forwarded = [(s["trace"], s["span"], s["parent"], s["operation"], s["outcome"])
                 for s in relay if "span" in s]
    require(len(forwarded) == len(set(forwarded)), "duplicate forwarded spans")
    if mode == "both":
        require(sorted(scope) == sorted(forwarded), "inconsistent fan-out")
    if mode == "split":
        workflow = next(s[0] for s in scope if s[3] == "workflow.run")
        require(sorted(s for s in scope if s[0] == workflow) == sorted(forwarded),
                "chat grant not enforced")
    if mode in ("stop-direct", "stop-relay"):
        partial, complete = (scope, forwarded) if mode == "stop-direct" else (forwarded, scope)
        require(partial and set(partial) < set(complete) and
                not any(s[3] in ("chat.turn", "workflow.run") for s in partial), "revocation failed")
    if mode == "relay":
        require(not direct and not metrics, "direct enabled in relay-only profile")
    if mode in ("direct", "cancel", "rotate"):
        require(not relay, "unexpected relay")
    if mode not in ("stop-direct", "relay"):
        if mode != "rotate":  # A new credential must not inherit in-flight work.
            hierarchy(direct)
            require(sum(s["name"] == "workflow.lane" for s in direct) == 2, "parallel lanes")
            require(any(s["name"] == "wait.approval" for s in direct), "approval missing")
            require(any(s["name"] == "workflow.shell" and s["status"]["code"] == 2
                        and attribute(s, "bruk.exit_code") == "7" for s in direct), "failure missing")
            require(any(s["name"] == "workflow.step" and s["status"]["code"] == 1
                        and attribute(s, "bruk.attempt") == "2" for s in direct), "retry missing")
        sessions = [attribute(s, "session.id") for s in direct if s["name"] == "chat.turn"]
        require(len(sessions) == 2 and sessions[0] and sessions[0] == sessions[1], "chat grouping")
        turns = [s for s in direct if s["name"] == "agent.turn"]
        require(len(turns) == 2 and all(attribute(s, "gen_ai.request.model") and
                attribute(s, "gen_ai.response.model") for s in turns), "model coverage")
        require(sum(attribute(s, "bruk.cost.usd") is None for s in turns) == 1 and
                any(attribute(s, "bruk.usage.cost_is_estimate") and
                    attribute(s, "bruk.cost.usd") == 0.012345 for s in turns), "cost semantics")
        require(sum(point["asDouble"] for m in metrics if m["name"] == "bruk.usage.tokens"
                    for point in m["sum"]["dataPoints"]) == 240, "direct token total")
    if mode in ("relay", "both", "split", "stop-direct"):
        total = sum(s["amount"] for s in relay if s.get("measure") == "bruk.usage.tokens")
        require(total == (0 if mode == "split" else 240), "relay token total")
    complete = forwarded if mode in ("relay", "stop-direct") else scope
    require(len({s[0] for s in complete}) == 3,
            "unexpected trace count")
    if mode != "rotate":
        roots = [s for s in complete if not s[2]]
        require(len(roots) == 3 and sum(s[3] == "chat.turn" for s in roots) == 2,
                "unexpected trace roots")
        expected = "cancelled" if mode == "cancel" else "success"
        require(any(s[3:] == ("workflow.run", expected) for s in roots), "workflow outcome")
    return {"direct": len(scope), "relay": len(forwarded), "tokens": 240}
