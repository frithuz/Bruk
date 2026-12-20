#!/usr/bin/env python3
"""Exercise the packaged Dev desktop with an SDK archive, RustFS and Collector."""

import argparse
from contextlib import contextmanager, ExitStack
import json
import os
from pathlib import Path
import secrets
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading

import bucket
import receive

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "examples/workflow-events/collector"))
import verify as collector
from verify import launcher, require
import check_telemetry
import results

MODES = ("off", "files", "inventory", "logs", "both", "capture", "traces", "disable",
         "failure", "cancel", "change", "revoke", "restart")


@contextmanager
def serving(accept):
    with receive.server(accept) as server:
        thread = threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True)
        thread.start()
        try:
            yield server.server_port
        finally:
            server.shutdown()
            thread.join()


def exercise(exe, binary, folder, module, mode):
    folder.mkdir()
    key = secrets.token_hex(16)
    archive = receive.Archive()
    calls = []
    frames = []
    leaks = []
    other = []
    release = threading.Event()
    with ExitStack() as stack:
        barrier = stack.enter_context(socket.socket())
        barrier.bind(("127.0.0.1", 0))
        barrier.listen(1)
        barrier.settimeout(15)

        def pause():
            with barrier.accept()[0] as client:
                client.sendall(b"\x01")
            release.wait(30)

        def accept(method, path, headers, data):
            if headers.get("Authorization") or key in str(headers):
                leaks.append("credential at HTTP archive")
            calls.append((method, path, data))
            if mode == "failure" and len(calls) in (3, 5):
                return (503 if len(calls) == 3 else 403), b""
            if ((mode in ("change", "revoke") and len(calls) == 1)
                    or (mode in ("cancel", "restart") and len(calls) == 3)):
                pause()
            return archive.accept(method, path, data)

        def observe(method, path, headers, data):
            other.append((method, path, headers.get("Authorization"), data))
            return 200, b"{}"

        peer = stack.enter_context(check_telemetry.example(module, folder, 80, connections=3, frames=frames))
        http = stack.enter_context(serving(accept))
        service = stack.enter_context(serving(observe))
        logs = service
        if mode in ("capture", "logs"):
            logs = stack.enter_context(collector.collector(binary, folder, False))
        s3 = None
        objects = {}
        if mode in ("both", "capture", "disable", "traces"):
            s3 = stack.enter_context(bucket.rustfs(folder, key, launcher))
            service = stack.enter_context(serving(s3.delayed(pause))) if mode == "disable" else s3.port
        options = f"{mode} {peer} {http} {service} {barrier.getsockname()[1]} {logs} {key}"
        try:
            result = launcher.launch(exe, folder / "home", 75, archive=options)
            if s3:
                objects = s3.download()
        finally:
            release.set()
    private = (key, "NOTE_CANARY", "TRACE_CANARY", "PRIVATE-draft", "PRIVATE-EDIT")
    payloads = str((calls, frames, objects, [body for *_, body in other]))
    require(not leaks and not any(marker in payloads for marker in private), "unexpected private data")
    require(sum(frame.get("method") == "module.init" for frame in frames) == 3,
            "expected a new SDK registration at each restart")
    profile = Path(result["profile"])
    verifier = launcher.bundle_tool("check-copy", exe.bundle, exe.digest)
    receipts = results.archives(mode, profile, calls, archive, objects, frames, verifier)
    logs = results.telemetry(mode, folder, profile, other, private)
    return dict(result="passed", offline=2, receipts=receipts, logs=logs)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--collector", default="otelcol-contrib")
    parser.add_argument("--build", action="store_true")
    args = parser.parse_args()
    path = shutil.which(args.collector)
    if path is None:
        parser.error("Install otelcol-contrib or supply --collector")
    for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(sig, launcher.stop)
    binary = Path(path).resolve()
    with tempfile.TemporaryDirectory(prefix="bruk-archive-") as td:
        root = Path(td).resolve()
        subprocess.run([sys.executable, ROOT / "examples/native-module/package.py",
                        "--example", "archive", root], check=True, stdout=subprocess.DEVNULL)
        package = root / "acme.archive"
        subprocess.run(["pnpm", "module:archive"], cwd=ROOT,
                       env={**os.environ, "BRUK_TEST_ARCHIVE": str(package)},
                       check=True, timeout=300)
        exe = launcher.snapshot(root / launcher.BUNDLE.name, args.build)
        summary = {}
        for mode in MODES:
            print(f"Checking {mode}", file=sys.stderr, flush=True)
            summary[mode] = exercise(exe, binary, root / mode, package / "bin/archive", mode)
            shutil.rmtree(root / mode)
        print(json.dumps(summary, indent=2))


if __name__ == "__main__":
    main()
