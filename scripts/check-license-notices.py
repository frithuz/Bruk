#!/usr/bin/env python3
"""Check that a packaged Bruk prints its licenses and a CycloneDX SBOM for the same runner.

Started as `<binary> license`, the app prints the fonts' license, the Rust standard library's
notices, the licenses of the Rust crates it's built with and those of what the crates embed, as
Bruk › Licenses… shows them, and exits. Those crates are listed at build time from the crate the app
is built through, which for a packaged app is nsh's macOS runner (scripts/nsh.sh names it to the
build): a list without nsh-macos-app is that of another crate. A build made without cargo-about, or
without the toolchain's notices, says so. While two-face is on the list, it has to print the licenses
of the syntax definitions and themes it embeds. It looks only for Bruk's own headings, never for
crates' versions or the words of their licenses, so updating them alone doesn't fail it: the build
checks the rest. The `sbom` command must return CycloneDX JSON that includes the runner and
identifies the release when RELEASE_VERSION is set. If BRUK_RELEASE_SBOM is set, save the
checked output there for the release. If either command starts the app, the check stops it
after the timeout and fails.

Usage: check-license-notices.py [<binary>] [<seconds to wait, fractions allowed>]
"""

from __future__ import annotations

import json
import os
import re
import signal
import subprocess
import sys
import tempfile
from pathlib import Path

FONTS_HEADING = "Atkinson Hyperlegible Next and Atkinson Hyperlegible Mono\nSIL Open Font License 1.1\n"
NO_CRATES = "was made without the list of its Rust crates"
APP_CRATE = re.compile(r"\bnsh-macos-app \d")
STD_HEADING = "\nThe Rust Standard Library\nBuilt into Bruk by rustc "
NO_STD = "was made without the Rust standard library's notices"
# What has to be printed while a crate on the list needs it: (the crate; what it needs; the
# heading Bruk prints it under).
NEEDED_WHILE_LISTED = [
    (
        "two-face",
        "the licenses of the syntax definitions and themes two-face embeds",
        "\nSyntax definitions and themes\nEmbedded in two-face ",
    ),
]


def fail(message: str, stderr: str = "") -> int:
    print(f"error: {message}", file=sys.stderr)
    if stderr:
        print("--- its stderr:", file=sys.stderr)
        print(stderr, file=sys.stderr, end="" if stderr.endswith("\n") else "\n")
    return 1


def run(binary: str, command: str, timeout: float) -> tuple[int | None, bytes, str]:
    """Runs a command in a session of its own, with a Bruk folder of its own should it
    start the app after all, and gives its exit status (None once stopped), stdout and stderr."""
    with tempfile.TemporaryDirectory(prefix="bruk-license-check-") as tmp:
        proc = subprocess.Popen(
            [binary, command],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            start_new_session=True,
            env={**os.environ, "HOME": tmp, "CFFIXED_USER_HOME": tmp, "BRUK_HOME": os.path.join(tmp, "home")},
        )
        try:
            out, err = proc.communicate(timeout=timeout)
            return proc.returncode, out, err.decode("utf-8", errors="replace")
        except subprocess.TimeoutExpired:
            return None, b"", ""
        finally:
            # Stopping the check, or the wait running out, stops what the binary started too.
            if proc.returncode is None:
                os.killpg(proc.pid, signal.SIGKILL)
                proc.communicate()


def main(argv: list[str]) -> int:
    binary = argv[1] if len(argv) > 1 else subprocess.check_output(
        ["bash", Path(__file__).with_name("bundle.sh"), "verify", "dev", ".nsh/out/Bruk Dev.app"],
        text=True,
    ).rstrip("\n")
    wait = argv[2] if len(argv) > 2 else "30"
    try:
        timeout = float(wait)
    except ValueError:
        return fail(f"{wait!r} isn't a number of seconds to wait")
    if not (os.path.isfile(binary) and os.access(binary, os.X_OK)):
        return fail(f"no executable at {binary}")
    # As a cancelled job does, stopping the check runs the cleanup that stops the binary.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(128 + signal.SIGTERM))

    status, notices, err = run(binary, "license", timeout)
    if status is None:
        return fail(
            f"{binary} license was still running after {wait}s: it started the app instead of printing the licenses"
        )
    if status != 0:
        return fail(f"{binary} license exited with {status}", err)
    out = notices.decode("utf-8")
    if FONTS_HEADING not in out:
        return fail(f"{binary} license doesn't print the Atkinson Hyperlegible fonts' license", err)
    if NO_CRATES in out:
        return fail(
            f"{binary} was built without the list of its crates and their licenses, which cargo-about makes",
            err,
        )
    if not APP_CRATE.search(out):
        return fail(
            f"{binary} license doesn't list nsh-macos-app, which the packaged app is built through: "
            "its list is another crate's (does scripts/nsh.sh name nsh's macOS runner?)",
            err,
        )
    if NO_STD in out or STD_HEADING not in out:
        return fail(f"{binary} license doesn't print the Rust standard library's notices", err)
    for crate, what, words in NEEDED_WHILE_LISTED:
        listed = re.search(rf"(?<![\w-]){re.escape(crate)} \d", out)
        if listed and words not in out:
            return fail(f"{binary} license lists {crate} but doesn't print {what}", err)
    status, sbom, err = run(binary, "sbom", timeout)
    if status is None:
        return fail(f"{binary} sbom was still running after {wait}s")
    if status != 0:
        return fail(f"{binary} sbom exited with {status}", err)
    try:
        bom = json.loads(sbom)
        if bom["bomFormat"] != "CycloneDX" or not bom["specVersion"]:
            return fail(f"{binary} sbom didn't print a CycloneDX document", err)
        if not any(c["name"] == "nsh-macos-app" for c in bom["components"]):
            return fail(f"{binary} sbom doesn't list nsh-macos-app", err)
        version = os.environ.get("RELEASE_VERSION")
        if version and bom["metadata"]["component"]["version"] != version:
            return fail(f"{binary} sbom doesn't identify release {version}", err)
    except (ValueError, KeyError, TypeError) as error:
        return fail(f"{binary} sbom printed invalid CycloneDX JSON ({error})", err)
    if destination := os.environ.get("BRUK_RELEASE_SBOM"):
        Path(destination).write_bytes(sbom)
    print(f"{binary} prints the licenses of what it ships and its CycloneDX SBOM")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
