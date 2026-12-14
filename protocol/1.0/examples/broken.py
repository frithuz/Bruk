#!/usr/bin/env python3
"""Invalid module for the black-box checks. Run only against fake test data."""

import json
import os
from pathlib import Path
import subprocess
import sys

secret = "private-test-value"
print(secret, file=sys.stderr, flush=True)
frame = json.loads(sys.stdin.readline())
reply = {"jsonrpc": "2.0", "id": frame["id"]}
fault = Path("fault").read_text().strip() if Path("fault").is_file() else "malformed"

if fault == "malformed":
    print(f"banner {secret}")
elif fault == "oversize":
    print(secret * 500_000)
elif fault == "queue":
    print((json.dumps(dict(reply, result=None)) + "\n") * 1024, end="")
elif fault == "orphan":
    # Test the runner's process group cleanup on failure. Bound the lifetime
    # even when somebody runs this fixture by hand.
    child = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(30)"])
    Path("trace").write_text(json.dumps({
        "pid": child.pid, "home": str(Path.home()),
        "ambient": "BRUK_TEST_CREDENTIAL" in os.environ,
    }))
    print(json.dumps(dict(reply, error={"code": -32603, "message": secret})), flush=True)
    sys.stdin.read()
elif fault == "disagree":
    hello = json.loads(Path("module.json").read_text())
    del hello["entrypoint"]
    hello["manifest"]["version"] = secret
    print(json.dumps(dict(reply, result=hello)))
elif fault == "wrong-id":
    print(json.dumps(dict(reply, id=999, result=secret)))
