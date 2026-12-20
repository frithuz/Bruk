#!/usr/bin/env python3
"""Build the standalone Notes executable offline and act as its host over stdio."""

import json
import os
import subprocess
import tempfile
import unittest
from contextlib import contextmanager
from pathlib import Path
from threading import Timer

ROOT = Path(__file__).resolve().parents[1]
EXAMPLE = ROOT / "examples/native-module"
FRAMES = ROOT / "protocol/1.0/examples"


def fixture(name):
    return json.loads((FRAMES / name).read_text())


class NativeSdk(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.metadata = json.loads(subprocess.check_output(
            ["cargo", "metadata", "--frozen", "--format-version=1"], cwd=EXAMPLE, timeout=60,
        ))
        subprocess.run(["cargo", "build", "--frozen"], cwd=EXAMPLE, check=True, timeout=300)
        cls.binary = Path(cls.metadata["target_directory"]) / "debug/notes"

    def test_exporter_protocol(self):
        with tempfile.TemporaryDirectory() as out:
            subprocess.run([
                "python3", str(EXAMPLE / "package.py"), "--example", "relay", out,
            ], cwd=EXAMPLE, check=True, timeout=300)
            subprocess.run([
                "node", "scripts/module-conformance.mjs", str(Path(out) / "acme.relay"),
                "--scenario", str(EXAMPLE / "relay/scenario.json"),
            ], cwd=ROOT, check=True, timeout=60)

    def test_vault_protocol(self):
        with tempfile.TemporaryDirectory() as out:
            subprocess.run([
                "python3", str(EXAMPLE / "package.py"), "--example", "vault", out,
            ], cwd=EXAMPLE, check=True, timeout=300)
            subprocess.run([
                "node", "scripts/module-conformance.mjs", str(Path(out) / "acme.vault"),
                "--scenario", str(EXAMPLE / "vault/scenario.json"),
            ], cwd=ROOT, check=True, timeout=60)

    def test_archive_protocol(self):
        with tempfile.TemporaryDirectory() as out:
            package = Path(out).resolve() / "acme.archive"
            subprocess.run(["pnpm", "module:package", "--example", "archive", out],
                           cwd=ROOT, check=True, timeout=300)
            subprocess.run(["pnpm", "module:check", str(package)],
                           cwd=ROOT, check=True, timeout=60)
            subprocess.run(["pnpm", "module:archive"], cwd=ROOT,
                           env={**os.environ, "BRUK_TEST_ARCHIVE": str(package)},
                           check=True, timeout=300)

    def test_standalone(self):
        self.assertEqual(Path(self.metadata["workspace_root"]), EXAMPLE)
        bruk = [p["name"] for p in self.metadata["packages"] if p["name"].startswith("factory-")]
        self.assertCountEqual(
            bruk, ["factory-module-api", "factory-module-protocol", "factory-module-sdk"]
        )
        package = json.loads((EXAMPLE / "module.json").read_text())
        self.assertEqual(package, fixture("acme.notes/module.json"))
        self.assertEqual(package.pop("entrypoint"), "bin/" + self.binary.name)
        self.assertEqual(package, fixture("hello-result.json")["result"])

    @contextmanager
    def peer(self, *, status=0, initialized=True):
        with tempfile.TemporaryDirectory() as home, subprocess.Popen(
            [self.binary], cwd=home, env={"HOME": home}, stdin=subprocess.PIPE,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        ) as module:
            # Bound the whole exchange, including a missing flush or a stalled teardown.
            timer = Timer(10, module.kill)
            timer.start()
            try:
                yield module
                module.wait(timeout=5)
                logs = module.stderr.read().splitlines()
                self.assertEqual(module.returncode, status, logs)
                self.assertEqual(module.stdout.read(), b"", "unexpected extra output")
                events = [line for line in logs if line.startswith(b"Notes ")]
                expected = [b"Notes initialized", b"Notes stopped"] if initialized else []
                self.assertEqual(events, expected)
            finally:
                timer.cancel()
                if module.poll() is None:
                    module.kill()

    def call(self, module, request):
        module.stdin.write(json.dumps(request).encode() + b"\n")
        module.stdin.flush()
        line = module.stdout.readline(8 * 1024 * 1024 + 1)
        self.assertTrue(line.endswith(b"\n"), f"missing or incomplete reply to {request['method']}")
        reply = json.loads(line)
        self.assertEqual(reply["jsonrpc"], "2.0")
        self.assertEqual(reply["id"], request["id"])
        return reply

    def refused(self, module, request):
        reply = self.call(module, request)
        self.assertNotIn("result", reply)
        self.assertEqual(reply["error"]["code"], -32602)

    def hello(self, module):
        reply = self.call(module, fixture("hello.json"))
        expected = fixture("hello-result.json")
        # The API serializer spells out these defaults, omitted in the published declaration.
        manifest = reply["result"]["manifest"]
        self.assertEqual(manifest.pop("description", ""), "")
        for field in ("author", "homepage_url", "license"):
            self.assertIsNone(manifest.pop(field, None))
        self.assertEqual(manifest["contributions"].pop("agent_providers", []), [])
        self.assertEqual(reply, expected)

    def initialize(self, module):
        self.hello(module)
        self.assertEqual(self.call(module, fixture("init.json")), fixture("init-result.json"))

    def test_lifecycle(self):
        frames = [json.loads(line) for line in (FRAMES / "requests.ndjson").read_text().splitlines()]
        shutdown = next(f for f in frames if f.get("method") == "module.shutdown")
        stopped = next(f for f in frames if f.get("id") == shutdown["id"] and "result" in f)
        with self.peer() as module:
            self.initialize(module)
            self.refused(module, dict(fixture("init.json"), id=3))
            self.refused(module, {
                "jsonrpc": "2.0", "id": 4, "method": "callback.exit",
                "params": {"handle": 1, "value": {}},
            })
            self.assertEqual(self.call(module, shutdown), stopped)

    def test_host_disconnect(self):
        with self.peer(status=1) as module:
            self.initialize(module)
            module.stdin.close()

    def test_init_without_hello(self):
        with self.peer(status=1, initialized=False) as module:
            self.refused(module, fixture("init.json"))

    def test_incompatible_host(self):
        for field, version in [("protocol", {"major": 2, "minor": 0}),
                               ("api_version", {"major": 0, "minor": 5})]:
            with self.subTest(field), self.peer(status=1, initialized=False) as module:
                offer = fixture("hello.json")
                offer["params"][field] = version
                self.refused(module, offer)

    def test_init_disagrees_with_negotiation(self):
        for field, value in [("protocol", {"major": 1, "minor": 1}),
                             ("features", ["operation.verify"])]:
            with self.subTest(field), self.peer(status=1, initialized=False) as module:
                self.hello(module)
                init = fixture("init.json")
                init["params"][field] = value
                self.refused(module, init)


if __name__ == "__main__":
    unittest.main()
