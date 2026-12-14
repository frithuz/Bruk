"""Committed into a disposable Git repository for self_host_flows.rs.

The outer workflow stages one output in its worktree. Both lanes launch that output.
The test holds them at readiness over private local sockets and chooses which to stop.
"""
import importlib.util
import json
import os
from pathlib import Path
import secrets
import selectors
import shutil
import socket
import subprocess
import sys
import time

cfg = json.loads(Path("fixture.json").read_text())
control = Path(cfg["control"])
limit = 45
source = Path(cfg["source"])
build = cfg["bundle"] == "build"


def launcher():
    # Use the same build receipt, process lifetime and event validation as pnpm test:self-host.
    scripts = (Path.cwd() if build else source) / "scripts"
    sys.path.insert(0, str(scripts))
    spec = importlib.util.spec_from_file_location("launcher", scripts / "self-host.py")
    tool = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(tool)
    return tool


def workspace():
    # Only for the full build variant. Copy the current checkout's inputs into this
    # workflow's worktree. Reuse its installed dependencies but no previous package.
    for entry in ("crates", "assets", "man", "scripts", ".cargo"):
        shutil.copytree(source / entry, entry)
    for entry in ("build-channel", "channels.json", "nsh.json", "Cargo.toml", "Cargo.lock",
                  "rust-toolchain.toml", "pnpm-lock.yaml", "package.json", "pnpm-workspace.yaml"):
        shutil.copy2(source / entry, entry)
    for entry in ("node_modules", ".pnpm"):
        Path(entry).symlink_to(source / entry, target_is_directory=True)


def stage():
    output = Path.cwd() / "target"
    output.mkdir()
    if cfg["bundle"]:
        if build:
            workspace()
        tool = launcher()
        if not build:
            assert tool.BUNDLE.is_dir() and Path(cfg["bundle"]).samefile(tool.BUNDLE)
        exe = tool.snapshot(output / "Renamed Dev.app", build)
    else:
        # Fast PR variant uses this build's integration binary with the same Rust launch path.
        exe = output / "Bruk Dev"
        shutil.copy2(cfg["test"], exe)
    (control / "executable").write_text(str(exe))


def event(tool, proc, kind, token):
    deadline = time.monotonic() + limit
    if cfg["bundle"]:
        return tool.event(proc, deadline, token, kind, Path(cfg["home"]), details=True)
    # libtest prints its own banner before the ready event in the fast variant.
    with selectors.DefaultSelector() as selector:
        selector.register(proc.stdout, selectors.EVENT_READ)
        pending = b""
        while time.monotonic() < deadline and selector.select(max(0, deadline - time.monotonic())):
            block = os.read(proc.stdout.fileno(), 4096)
            if not block or len(pending) + len(block) > 8192:
                break
            pending += block
            while b"\n" in pending:
                line, pending = pending.split(b"\n", 1)
                if not line.startswith(b"{"):
                    continue  # libtest's own output
                data = json.loads(line)
                assert data["token"] == token and data["pid"] == proc.pid
                assert data["event"] == kind
                return data
    raise RuntimeError(f"no {kind} event")


def launch(route):
    exe = (control / "executable").read_text()
    home = cfg["home"]
    assert os.environ["HOME"] == home
    env = {"HOME": home, "CFFIXED_USER_HOME": home, "PATH": "/usr/bin:/bin",
           "XDG_CONFIG_HOME": home + "/Library/Application Support",
           "GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_NOSYSTEM": "1"}
    if route == "shell":
        assert os.environ["BRUK_HOME"] == cfg["parent"]
        env["BRUK_HOME"] = os.environ["BRUK_HOME"]
    else:
        assert "BRUK_HOME" not in os.environ
    token = secrets.token_hex(16)
    if cfg["bundle"]:
        args = [exe, "--self-host", token]
    else:
        args = [exe, "--exact", "fresh_dev_child", "--nocapture"]
        env["BRUK_FIXTURE_TOKEN"] = token
    with socket.socket(socket.AF_UNIX) as channel:
        channel.settimeout(limit)
        channel.connect(str(control / route))
        tool = launcher()
        with tool.owned_process(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                bufsize=0, env=env) as proc:
            ready = event(tool, proc, "ready", token)
            channel.sendall(json.dumps(ready).encode() + b"\n")
            instruction = channel.recv(1)
            if instruction == b"x":
                proc.kill()
                assert proc.wait(timeout=limit) != 0
                channel.sendall(b"stopped\n")
            else:
                assert instruction == b"c"
                proc.stdin.write((token + "\n").encode())
                complete = event(tool, proc, "complete", token)
                assert complete["profile"] == ready["profile"]
                assert proc.wait(timeout=limit) == 0
                channel.sendall(b"complete\n")


if sys.argv[1] == "stage":
    stage()
else:
    launch(sys.argv[1])
