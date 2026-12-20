#!/usr/bin/env python3
"""Exercise packaged Bruk Dev with a disposable loopback Collector and SQLite."""

import argparse
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import importlib.util
import json
from pathlib import Path
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
spec = importlib.util.spec_from_file_location("launcher", ROOT / "scripts/self-host.py")
launcher = importlib.util.module_from_spec(spec)
spec.loader.exec_module(launcher)

SIGNALS = ("logs", "traces", "metrics")
MODES = ("large", "small", "logs", "document", "off", "revoke", "interrupt", "partial")


def installed_collector(parser):
    binary = ROOT / "node_modules/.bin/otelcol-contrib"
    if shutil.which(str(binary)) is None:
        parser.error("Collector Contrib is missing. Run pnpm install --frozen-lockfile")
    return binary


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def config(port):
    # Separate files retain the original OTLP types and avoid re-encoding
    # metrics, whose delta windows cannot be replayed safely.
    return {
        "receivers": {"otlp": {"protocols": {"http": {"endpoint": f"127.0.0.1:{port}"}}}},
        "exporters": {f"file/{s}": {"path": f"{s}.jsonl", "format": "json",
                                   "flush_interval": "25ms"} for s in SIGNALS},
        "service": {
            "telemetry": {"metrics": {"level": "none"}, "logs": {"level": "warn"}},
            "pipelines": {s: {"receivers": ["otlp"], "exporters": [f"file/{s}"]}
                          for s in SIGNALS},
        },
    }


@contextmanager
def collector(executable, folder, interrupt):
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    (folder / "otel.yaml").write_text(json.dumps(config(port)))
    with launcher.owned_process([executable, "--config=otel.yaml"], cwd=folder,
                                env={"HOME": str(folder)}, stdin=subprocess.DEVNULL,
                                stdout=subprocess.DEVNULL) as child:
        deadline = time.monotonic() + 15
        while True:
            require(child.poll() is None, "Collector startup failed")
            try:
                with socket.create_connection(("127.0.0.1", port), timeout=0.1):
                    break
            except OSError:
                require(time.monotonic() < deadline, "Collector startup timed out")
                time.sleep(0.05)

        # Stop the actual receiver as soon as its first export is on disk.
        stop = threading.Event()
        interrupted = threading.Event()

        def monitor():
            path = folder / "logs.jsonl"
            while not stop.wait(0.01):
                if path.exists() and path.stat().st_size:
                    child.terminate()
                    interrupted.set()
                    return

        worker = threading.Thread(target=monitor, daemon=True)
        if interrupt:
            worker.start()
        try:
            yield port
        finally:
            stop.set()
            if interrupt:
                worker.join()
            else:
                child.terminate()
        require(not interrupt or interrupted.is_set(), "Collector was never interrupted")
        require(child.wait(timeout=10) == 0, "Collector did not flush")


@contextmanager
def partial(folder):
    # The real file pipeline has no partial-rejection control. For this fault
    # alone use a receiver which refuses exactly one record per nonempty POST.
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            require(self.path == "/v1/logs", "wrong partial receiver path")
            data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            with (folder / "logs.jsonl").open("a") as out:
                print(json.dumps(data), file=out)
            body = b'{"partialSuccess":{"rejectedLogRecords":"1","errorMessage":"PRIVATE-REASON"}}'
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        worker = threading.Thread(target=server.serve_forever, args=(0.03,), daemon=True)
        worker.start()
        try:
            yield server.server_port
        finally:
            server.shutdown()
            worker.join()


def execute(exe, binary, root, mode):
    folder = root / mode
    folder.mkdir()
    receiver = partial(folder) if mode == "partial" else collector(binary, folder, mode == "interrupt")
    with receiver as port:
        result = launcher.launch(exe, folder / "home", 90, workflow_events=f"{mode} {port}")
    return folder, Path(result["profile"])


def exercise(exe, binary, root):
    from checks import available_bytes, compare, verify
    received = {}
    for mode in MODES:
        print(f"Checking {mode}", file=sys.stderr, flush=True)
        before = available_bytes() if mode == "document" else None
        folder, profile = execute(exe, binary, root, mode)
        batches = verify(mode, folder, profile, before)
        if mode in ("large", "small", "logs"):
            received[mode] = batches
        shutil.rmtree(folder)
    # Even the transient receiver files and every profile are now gone.
    return compare(received)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--build", action="store_true", help="rebuild the ad-hoc Dev bundle first")
    args = parser.parse_args()
    binary = installed_collector(parser)
    for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(sig, launcher.stop)
    with tempfile.TemporaryDirectory(prefix="bruk-collector-") as td:
        root = Path(td).resolve()
        exe = launcher.snapshot(root / launcher.BUNDLE.name, args.build)
        print(json.dumps(exercise(exe, binary, root), indent=2))


if __name__ == "__main__":
    main()
