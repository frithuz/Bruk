#!/usr/bin/env python3
"""Run the Dev image from this checkout on synthetic data, with a private stdin handshake."""

from __future__ import annotations

import argparse
from contextlib import contextmanager
import json
import math
import os
from pathlib import Path
import secrets
import selectors
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import uuid

ROOT = Path(__file__).resolve().parents[1]
DEV_NAME = json.loads((ROOT / "channels.json").read_text())["dev"]["name"]
OUTPUT = ROOT / ".nsh/out"
BUNDLE = OUTPUT / (DEV_NAME + ".app")


@contextmanager
def owned_process(command, **kwargs):
    # Keep the child unreaped until the group has been signalled. Only a process
    # launched here may be stopped, never an app found by name or a reported PID.
    child = subprocess.Popen(command, start_new_session=True, **kwargs)
    try:
        yield child
    finally:
        if child.returncode is None:
            # The desktop has a separate supervisor for Git and shell groups.
            # EOF asks it to stop those workers even when the launcher dies.
            if child.stdin and child.stdout:
                try:
                    child.stdin.close()
                except BrokenPipeError:
                    pass
                with selectors.DefaultSelector() as channel:
                    channel.register(child.stdout, selectors.EVENT_READ)
                    channel.select(0.5)
            try:
                # The leader may already have exited without its helpers. Never
                # reap it and then try to signal a potentially reused group id.
                os.killpg(child.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            except PermissionError:
                # Darwin can report EPERM when the group is already a zombie.
                if child.poll() is None:
                    child.kill()
            child.wait(timeout=5)
        for pipe in (child.stdout, child.stdin):
            if pipe:
                pipe.close()


def bundle_tool(*args):
    with owned_process(["bash", ROOT / "scripts/bundle.sh", *args], cwd=ROOT,
                       stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, text=True) as child:
        try:
            output, _ = child.communicate(timeout=1900)
        except BaseException:
            # Allow the packager to stop its own tool groups before escalation.
            child.terminate()
            child.wait(timeout=5)
            raise
        if child.returncode:
            raise ValueError("Dev bundle preparation failed")
        return output.rstrip("\n")


class Snapshot:
    def __init__(self, bundle, digest):
        self.bundle = bundle
        self.digest = digest


def snapshot(dest, build):
    digest = bundle_tool("snapshot", dest, *(["--build"] if build else []))
    return Snapshot(dest, digest)


def event(child, deadline, token, name, home, links=False, receiver=False):
    data = bytearray()
    with selectors.DefaultSelector() as selector:
        selector.register(child.stdout, selectors.EVENT_READ)
        while b"\n" not in data:
            if not selector.select(max(0, deadline - time.monotonic())):
                raise TimeoutError(name)
            block = os.read(child.stdout.fileno(), 4096)
            if not block or len(data) + len(block) > 8192:
                raise ValueError(f"missing or invalid {name} event")
            data.extend(block)
    message = json.loads(data)
    if (message["event"], message["channel"], message["token"], message["pid"]) != (
            name, "dev", token, child.pid):
        raise ValueError(f"wrong {name} event identity")
    expected = ["fixture.offline"]
    if receiver:
        expected.append("fixture.receiver")
    if links:
        expected.append("bruk.langfuse")
    expected.append("bruk.keychain")
    profile = Path(message["profile"])
    sessions = home / "Library/Application Support" / DEV_NAME / "Sessions"
    if (profile.parent != sessions or profile.resolve() != profile
            or str(uuid.UUID(profile.name)) != profile.name or not profile.is_dir()
            or message["db"] != str(profile / "bruk.db")
            or message["secrets"] != "memory" or message["modules"] != expected):
        raise ValueError(f"unexpected {name} profile or services")
    return profile


def check_module_exit(profile):
    # The fixtures report their own PIDs. Never send them a signal based on
    # the log. A disappeared parent alone is insufficient evidence of cleanup.
    folder = profile / "modules"
    parity = (folder / "parity.log").read_text().splitlines()
    lifecycle = (folder / "lifecycle.log").read_text().splitlines()
    if (sum(row.startswith("start ") for row in parity) != 1
            or sum(row.startswith("helper ") for row in lifecycle) != 1):
        raise ValueError("missing module checks or duplicate registration")
    children = {int(row.split()[1]) for row in parity + lifecycle}
    if not all(0 < pid < 2**31 for pid in children):
        raise ValueError("invalid module process ID")
    deadline = time.monotonic() + 3
    while children:
        # ps may still see a helper exiting from a different process group.
        live = subprocess.check_output(["/bin/ps", "-axo", "pid="], timeout=5)
        children.intersection_update(int(pid) for pid in live.split())
        if not children:
            return
        if time.monotonic() >= deadline:
            raise ValueError("module or descendant still running after quit")
        time.sleep(0.05)


def launch(exe, home, timeout, modules=False, links=False, probe=None, artifacts=False,
           workflow_events=None, archive=None, feature=False):
    token = secrets.token_hex(16)
    work = home / "tmp"
    work.mkdir(parents=True)
    # Never inherit user accounts, Git worktree state, shell startup files or
    # Native Shell's development overrides. The fixture has no remote.
    env = dict(HOME=str(home), CFFIXED_USER_HOME=str(home), TMPDIR=str(work), PATH="/usr/bin:/bin:/usr/sbin:/sbin",
               GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_NOSYSTEM="1",
               GIT_TERMINAL_PROMPT="0", LC_ALL="C")
    if isinstance(exe, Snapshot):
        exe = bundle_tool("check-copy", exe.bundle, exe.digest)
    deadline = time.monotonic() + timeout
    args = [str(exe), "--self-host", token] + (["--trace-links"] if links else [])
    if artifacts or feature:
        # Keep local IPC for the desktop. Even the fake agents and commands
        # cannot open IPv4/IPv6 connections, including loopback.
        policy = "(version 1) (allow default) (deny network* (local ip) (remote ip))"
        args = ["/usr/bin/sandbox-exec", "-p", policy, *args, "--feature" if feature else "--artifacts"]
    viewer = probe and probe.startswith("viewer ")
    if archive:
        args.append("--archive")
    elif workflow_events:
        args.append("--document-events" if workflow_events.startswith("document ") else "--workflow-events")
    elif probe:
        args.append("--telemetry-viewer" if viewer else "--telemetry")
    services = (bool(links or viewer or archive), bool(workflow_events or archive))
    with owned_process(args, cwd=home, env=env,
                       stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                       stderr=subprocess.DEVNULL) as child:
        profile = event(child, deadline, token, "ready", home, *services)
        options = archive or workflow_events or probe or ("modules" if modules else "")
        ack = token + (" " + options if options else "")
        child.stdin.write((ack + "\n").encode())
        child.stdin.flush()
        if event(child, deadline, token, "complete", home, *services) != profile:
            raise ValueError("profile changed during run")
        if child.wait(timeout=max(0, deadline - time.monotonic())):
            raise ValueError("Dev shutdown failed")
        result = {"channel": "dev", "profile": str(profile), "pid": child.pid, "result": "succeeded"}
        if artifacts:
            result["artifacts"] = "passed"
        if feature:
            result["feature"] = "passed"
        if links:
            result["trace_links"] = "passed"
        if modules:
            check_module_exit(profile)
            result["module_checks"] = "passed"
        return result


def stop(signum, frame):
    raise InterruptedError("stopped")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--build", action="store_true", help="rebuild the Dev bundle first")
    parser.add_argument("--artifacts", action="store_true", help="run the offline two-slice artifact cycle")
    parser.add_argument("--feature", action="store_true", help="exercise local feature development offline")
    parser.add_argument("--modules", action="store_true", help="exercise local module installation and contributions")
    parser.add_argument("--trace-links", action="store_true", help="verify run and chat trace actions without a network request")
    parser.add_argument("--telemetry", action="store_true", help="exercise isolated loopback OTLP and SDK exporters")
    parser.add_argument("--timeout", type=float, default=90, help="seconds from launch through exit")
    args = parser.parse_args()
    if args.feature and (args.modules or args.trace_links or args.telemetry or args.artifacts):
        parser.error("--feature requires its own offline profile")
    if args.artifacts and (args.modules or args.trace_links or args.telemetry):
        parser.error("--artifacts requires its own offline profile")
    if args.telemetry and (args.modules or args.trace_links):
        parser.error("--telemetry requires its own profile")
    if not math.isfinite(args.timeout) or args.timeout <= 0:
        parser.error("timeout must be a positive number of seconds")
    for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP):
        signal.signal(sig, stop)
    # Bound even a stalled build lock or signature check.
    signal.signal(signal.SIGALRM, stop)
    signal.alarm(1900 + math.ceil(args.timeout))
    with tempfile.TemporaryDirectory(prefix="bruk-self-host-") as folder:
        root = Path(folder).resolve()
        exe = snapshot(root / BUNDLE.name, args.build)
        if args.telemetry:
            import check_telemetry
            result = check_telemetry.exercise(root, exe, launch, args.timeout)
        else:
            result = launch(exe, root / "home", args.timeout, modules=args.modules, links=args.trace_links,
                            artifacts=args.artifacts, feature=args.feature)
    print(json.dumps(result))


if __name__ == "__main__":
    try:
        main()
    except (TimeoutError, subprocess.TimeoutExpired):
        sys.exit("Bruk Dev self-host timed out")
    except (OSError, KeyError, TypeError, ValueError, shutil.Error, subprocess.CalledProcessError) as error:
        # Do not echo child output, user paths or the environment in CI diagnostics.
        reason = str(error) if type(error) is ValueError else type(error).__name__
        sys.exit(f"Bruk Dev self-host failed ({reason})")
