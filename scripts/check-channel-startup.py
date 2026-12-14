#!/usr/bin/env python3
"""Exercise the actual entry point without opening a window or using any installed app."""

import fcntl
import json
from pathlib import Path
import subprocess
import sys
import tempfile


def check(binary, channel, version):
    def run(*args, data=b"", status=0):
        result = subprocess.run(
            [binary, *args], input=data, cwd=home, env=env, capture_output=True, timeout=20,
        )
        if result.returncode != status:
            sys.exit(f"{channel} {args[0] if args else 'desktop'} returned {result.returncode}")
        return result

    with tempfile.TemporaryDirectory() as folder:
        home = Path(folder).resolve()
        data = home / "Data"
        env = dict(HOME=str(home), CFFIXED_USER_HOME=str(home), BRUK_HOME=str(data),
                   BRUK_MCP_TOKEN="fixture", PATH="/usr/bin:/bin:/usr/sbin:/sbin")
        missing = str(home / "missing.sock")
        init = b'{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}\n'
        ready = b'{"jsonrpc":"2.0","method":"notifications/initialized"}\n'

        def helpers():
            assert b"Atkinson Hyperlegible" in run("license").stdout
            assert b"couldn't reach Bruk" in run("--bruk-mcp-relay", missing, status=1).stderr
            # MCP waits on stdin. Inspect the process by PID before letting it exit.
            with subprocess.Popen([binary, "mcp"], cwd=home, env=env, stdin=subprocess.PIPE,
                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
                try:
                    process = subprocess.check_output(
                        ["/bin/ps", "-ww", "-p", str(child.pid), "-o", "comm="], text=True, timeout=5)
                    assert Path(process.strip()).samefile(binary), "launched the wrong executable"
                    response, _ = child.communicate(init + ready, timeout=20)
                finally:
                    if child.poll() is None:
                        child.kill()
                assert child.returncode == 0
            assert json.loads(response)["result"]["serverInfo"]["version"] == version
            assert not (home / "Library/Application Support/Bruk Dev").exists()

        helpers()
        assert not data.exists(), f"{channel} helper opened a missing profile"
        data.mkdir()
        with (data / ".bruk-lock").open("wb") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            helpers()
            if channel == "release":
                assert b"Only Bruk Dev" in run("--dev-profile", "Smoke", status=1).stderr
                assert b"could not start" in run("--self-host", "a" * 32, status=1).stderr
                assert b"owns this folder" in run(status=1).stderr
            assert list(data.iterdir()) == [Path(lock.name)], f"{channel} touched an occupied home"
            assert not (home / "Library/Application Support/Bruk Dev").exists()
        if channel == "dev":
            named = home / "Library/Application Support/Bruk Dev/Profiles/Smoke Tests"
            named.mkdir(parents=True)
            with (named / ".bruk-lock").open("wb") as lock:
                fcntl.flock(lock, fcntl.LOCK_EX)
                assert b"owns this folder" in run("--dev-profile", "Smoke Tests", status=1).stderr
                assert list(named.iterdir()) == [Path(lock.name)], "Dev opened an occupied profile"
        print(f"{channel} helpers passed with absent and occupied profiles")


if __name__ == "__main__":
    check(Path(sys.argv[1]).resolve(), sys.argv[2], sys.argv[3])
