#!/usr/bin/python3 -I
"""Offline Dev fixture. All paths are inside the launcher's fresh profile."""
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import time

modules = Path.cwd().parents[1]
hello = json.loads(Path("module.json").read_text())
del hello["entrypoint"]
version = hello["manifest"]["version"]


def record(kind, pid):
    with (modules / "lifecycle.log").open("a") as trace:
        print(kind, pid, version, file=trace)


record("start", os.getpid())
if version == "4":
    hello["protocol"]["major"] = 99
if version == "6":
    # Hanging shutdown, including a descendant with inherited pipes.
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    helper = subprocess.Popen(["/bin/sleep", "60"])
    record("helper", helper.pid)

for line in sys.stdin:
    frame = json.loads(line)
    method = frame["method"]
    if method == "$/cancelRequest":
        continue
    if method == "module.hello":
        result = hello
    elif method == "module.init":
        if (modules / "outage").exists():
            sys.exit(17)
        result = {"settings_pane": True}
    elif method == "settings.settings_schema":
        field = {"item": "action", "id": "v" + version, "label": "Check"}
        result = {"sections": [{"id": "check", "title": "Check", "items": [field]}]}
    elif method == "settings.validate_settings":
        result = []
    elif method == "settings.invoke_setting_action":
        if (modules / "outage").exists():
            record("effect", os.getpid())
            sys.exit(17)
        result = "ok"
    elif method == "module.shutdown":
        if version == "6":
            time.sleep(60)
        result = None
    else:
        sys.exit(1)
    print(json.dumps({"jsonrpc": "2.0", "id": frame["id"], "result": result}), flush=True)
    if method == "module.shutdown":
        break
