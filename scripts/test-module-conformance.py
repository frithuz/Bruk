#!/usr/bin/env python3
"""Run the same offline checks against independent peers and the Rust SDK."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]
SUITE = ROOT / "scripts/module-conformance.mjs"
RUST = ROOT / "examples/native-module"
EXAMPLES = ROOT / "protocol/1.0/examples"
NOTES = EXAMPLES / "acme.notes"
PROBE = EXAMPLES / "acme.probe"
SECRET = "private-test-value"


class Conformance(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        meta = json.loads(subprocess.check_output(
            ["cargo", "metadata", "--frozen", "--format-version=1"], cwd=RUST, timeout=60,
        ))
        cls.debug = Path(meta["target_directory"]) / "debug"
        subprocess.run(["cargo", "build", "--frozen", "--bins", "--examples"],
                       cwd=RUST, check=True, timeout=300)

    def check_peer(self, *args, success=True):
        proc = subprocess.run(
            ["node", SUITE, *args], capture_output=True, text=True, timeout=60,
            env=dict(os.environ, BRUK_TEST_CREDENTIAL=SECRET),
        )
        output = proc.stdout + proc.stderr
        self.assertNotIn(SECRET, output)
        self.assertEqual(proc.returncode, 0 if success else 1, output)
        self.assertIn("PASS framing" if success else "FAIL ", output)
        return output

    def test_transport(self):
        subprocess.run(["node", "--test", SUITE.parent / "module-conformance/peer.test.mjs"],
                       check=True, timeout=60)

    def test_notes(self):
        report = self.check_peer(NOTES)
        self.assertEqual(self.check_peer(RUST, "--executable", self.debug / "notes"), report)

    def test_author_walkthrough(self):
        with tempfile.TemporaryDirectory() as temp:
            subprocess.run(
                ["python3", RUST / "package.py", temp], check=True, timeout=60,
                env=dict(os.environ, CARGO_NET_OFFLINE="true"),
            )
            self.check_peer(Path(temp) / "acme.greeting", "--scenario", RUST / "greeting/scenario.json")

    def test_callback_and_cancellation(self):
        args = [PROBE, "--scenario", PROBE / "scenario.json"]
        report = self.check_peer(*args)
        self.assertIn("PASS contribution scenario", report)
        self.assertEqual(self.check_peer(*args, "--executable", self.debug / "examples/probe"), report)

    def test_required_feature(self):
        with tempfile.TemporaryDirectory() as temp:
            package = Path(temp) / "acme.probe"
            shutil.copytree(PROBE, package)
            manifest = json.loads((package / "module.json").read_text())
            manifest["required_features"] = ["operation.verify"]
            (package / "module.json").write_text(json.dumps(manifest))
            self.check_peer(package, "--scenario", package / "scenario.json")

    def test_scenario_diagnostics(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "scenario.json"
            scenario = json.loads((PROBE / "scenario.json").read_text())
            # A failed expectation identifies the step without echoing data.
            scenario["steps"][-1]["result"] = {"message": SECRET}
            path.write_text(json.dumps(scenario))
            report = self.check_peer(PROBE, "--scenario", path, success=False)
            self.assertIn("command.run_command", report)
            scenario["steps"][0]["method"] = SECRET
            path.write_text(json.dumps(scenario))
            self.check_peer(PROBE, "--scenario", path, success=False)

    def test_faults(self):
        with tempfile.TemporaryDirectory() as temp:
            package = Path(temp) / "acme.notes"
            shutil.copytree(NOTES, package)
            shutil.copy(EXAMPLES / "broken.mjs", package / "bin/notes")
            for fault in ["malformed", "wrong-id", "oversize", "disagree", "orphan"]:
                with self.subTest(fault):
                    (package / "fault").write_text(fault)
                    report = self.check_peer(package, success=False)
                    if fault == "orphan":
                        trace = json.loads((package / "trace").read_text())
                        self.assertFalse(trace["ambient"])
                        self.assertFalse(Path(trace["home"]).exists())
                        self.assert_process_gone(trace["pid"])
                    else:
                        self.assertEqual(self.check_peer(package, success=False), report)
                    if fault in {"disagree", "wrong-id"}:
                        self.assertIn("module.hello", report)

    def test_static_rejection(self):
        with tempfile.TemporaryDirectory() as temp:
            package = Path(temp) / "acme.notes"
            shutil.copytree(NOTES, package)
            shutil.copy(EXAMPLES / "broken.mjs", package / "bin/notes")
            (package / "fault").write_text("orphan")
            manifest = json.loads((package / "module.json").read_text())
            for delta in [
                {"entrypoint": "../" + SECRET},
                {"features": [SECRET], "required_features": [SECRET]},
                {"protocol": {"major": 2, "minor": 0}},
            ]:
                (package / "module.json").write_text(json.dumps(dict(manifest, **delta)))
                self.check_peer(package, success=False)
                self.assertFalse((package / "trace").exists())

    def assert_process_gone(self, pid):
        deadline = time.monotonic() + 3
        while time.monotonic() < deadline:
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                return
            time.sleep(0.05)
        self.fail("the failed check left a child process behind")


if __name__ == "__main__":
    unittest.main()
