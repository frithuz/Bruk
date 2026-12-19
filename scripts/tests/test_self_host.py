"""Run launcher supervision against synthetic executables only."""

import json
import os
from pathlib import Path
import subprocess
import sys
from unittest import skipUnless
from unittest.mock import patch

from support import SCRIPTS_DIR, TempDirTestCase, copy_channel, load_script

with patch.object(sys, "path", [str(SCRIPTS_DIR), *sys.path]):
    launcher = load_script("self-host.py")


class SelfHostTests(TempDirTestCase):
    def setUp(self):
        super().setUp()
        self.home = self.tmp / "fresh home"
        self.exe = self.tmp / "Bruk Dev"

    def fixture(self, body):
        self.exe.write_text("#!" + sys.executable + """
import json, os, sys, uuid
from pathlib import Path
assert os.environ["CFFIXED_USER_HOME"] == os.environ["HOME"]
assert not any(key in os.environ for key in ("BRUK_HOME", "CODEX_HOME", "NSH_APP_DIR"))
assert sys.argv[1] == "--self-host"
profile = Path.home() / "Library/Application Support/Bruk Dev/Sessions" / str(uuid.uuid4())
profile.mkdir(parents=True)
def send(kind, token=sys.argv[2], modules=None):
    print(json.dumps(dict(event=kind, channel="dev", token=token, pid=os.getpid(),
        db=str(profile / "bruk.db"), modules=modules or ["fixture.offline", "bruk.keychain"], profile=str(profile),
        secrets="memory")), flush=True)
""" + body)
        self.exe.chmod(0o755)

    def test_ready_ack_saved_and_exit_are_required(self):
        self.fixture("""
send("ready")
assert input() == sys.argv[2]
send("complete")
""")
        with patch.dict(os.environ, BRUK_HOME="other", CODEX_HOME="private", NSH_APP_DIR="other"):
            result = launcher.launch(self.exe, self.home, 10)
        self.assertEqual(result["result"], "succeeded")
        self.assertTrue(Path(result["profile"]).is_relative_to(self.home))
        self.assertEqual(set(result), {"channel", "profile", "pid", "result"})

    def test_missing_memory_backed_provider_fails_the_handshake(self):
        self.fixture('send("ready", modules=["fixture.offline"])')
        with self.assertRaisesRegex(ValueError, "unexpected ready"):
            launcher.launch(self.exe, self.home, 10)

    @skipUnless(sys.platform == "darwin", "macOS application sandbox")
    def test_offline_examples_are_run_without_ip_networking(self):
        for mode in ("artifacts", "feature"):
            with self.subTest(mode=mode):
                self.fixture(f"""
import errno, socket
assert sys.argv[3:] == ["--{mode}"]
with socket.socket() as sock:
    try:
        sock.bind(("127.0.0.1", 0))
    except OSError as error:
        assert error.errno in (errno.EACCES, errno.EPERM)
    else:
        raise AssertionError("loopback was allowed")
send("ready")
assert input() == sys.argv[2]
send("complete")
""")
                result = launcher.launch(self.exe, self.home / mode, 10, **{mode: True})
                self.assertEqual(result[mode], "passed")

    def test_archive_key_only_crosses_private_handshake_for_expected_services(self):
        options = "both 1 2 3 4 5 " + "a" * 32
        self.fixture("""
assert sys.argv[3:] == ["--archive"]
assert "a" * 32 not in str(os.environ)
services = ["fixture.offline", "fixture.receiver", "bruk.langfuse", "bruk.keychain"]
send("ready", modules=services)
assert input() == sys.argv[2] + " both 1 2 3 4 5 " + "a" * 32
send("complete", modules=services)
""")
        result = launcher.launch(self.exe, self.home, 10, archive=options)
        self.assertEqual(result["result"], "succeeded")
        self.fixture('send("ready")')
        with self.assertRaisesRegex(ValueError, "unexpected ready"):
            launcher.launch(self.exe, self.home.parent / "other", 10, archive=options)

    def test_module_checks_require_traces_and_no_remaining_children(self):
        self.fixture("""
send("ready")
assert input() == sys.argv[2] + " modules"
folder = profile / "modules"
folder.mkdir()
(folder / "parity.log").write_text("start 1234")
(folder / "lifecycle.log").write_text("start 2345\\nhelper 3456")
send("complete")
""")
        with patch.object(launcher.subprocess, "check_output", return_value=b"1 2345 3456") as ps:
            ps.side_effect = [b"1 2345 3456", b"1 3456", b"1"]
            result = launcher.launch(self.exe, self.home, 10, modules=True)
            self.assertEqual(result["module_checks"], "passed")
            self.assertEqual(ps.call_count, 3)
        folder = Path(result["profile"]) / "modules"
        (folder / "parity.log").write_text("start 1234\nstart 4321")
        with self.assertRaisesRegex(ValueError, "duplicate registration"):
            launcher.check_module_exit(folder.parent)

    def test_wrong_token_early_exit_and_failed_shutdown(self):
        for index, body in enumerate([
            'send("ready", "foreign")', 'send("ready"); input(); sys.exit(9)',
            'send("ready"); input(); send("complete"); sys.exit(1)',
        ]):
            self.fixture(body)
            with self.subTest(body=body), self.assertRaises(ValueError):
                launcher.launch(self.exe, self.home / str(index), 10)

    def test_stalled_child_times_out_and_only_its_own_process_group_is_stopped(self):
        with launcher.owned_process([sys.executable, "-c", "input()"],
                                    stdin=subprocess.PIPE, stdout=subprocess.PIPE) as sibling:
            self.fixture("import signal; signal.pause()")
            with self.assertRaises(TimeoutError):
                launcher.launch(self.exe, self.home, 0.1)
            self.assertIsNone(sibling.poll())
            sibling.stdin.write(b"done\n")
            sibling.stdin.flush()
            self.assertEqual(sibling.wait(timeout=5), 0)

    def test_stop_reaps_the_child(self):
        with self.assertRaises(InterruptedError):
            with launcher.owned_process([sys.executable, "-c", "input()"],
                                        stdin=subprocess.PIPE) as child:
                launcher.stop(None, None)
        self.assertIsNotNone(child.returncode)

    def test_receipt_binds_checkout_inputs_and_entire_bundle_before_execution(self):
        (self.tmp / "scripts").mkdir()
        copy_channel(self.tmp)
        out = self.tmp / ".nsh/out"
        bundle = out / "Bruk Dev.app"
        bundle.mkdir(parents=True)
        image = bundle / "fixture"
        image.write_text("one")
        receipt = out / "self-host.json"
        with patch.multiple(launcher, ROOT=self.tmp, OUTPUT=out, BUNDLE=bundle, RECEIPT=receipt), \
             patch.object(launcher, "verify", side_effect=lambda app: app / "fixture"), \
             patch.object(launcher, "source_digest", return_value="a") as source:
            dest = self.tmp / "launch"
            with self.assertRaisesRegex(ValueError, "missing build receipt"):
                launcher.snapshot(dest, False)
            launcher.write_receipt("a")
            for key in ("checkout", "sources", "bundle"):
                saved = json.loads(receipt.read_text())
                receipt.write_text(json.dumps(dict(saved, **{key: "foreign"})))
                with self.assertRaisesRegex(ValueError, "stale or foreign"):
                    launcher.snapshot(dest, False)
                receipt.write_text(json.dumps(saved))
            source.return_value = "b"
            with self.assertRaisesRegex(ValueError, "stale or foreign"):
                launcher.snapshot(dest, False)
            source.return_value = "a"
            image.write_text("two")
            with self.assertRaisesRegex(ValueError, "stale or foreign"):
                launcher.snapshot(dest, False)
            self.assertFalse(dest.exists())
            image.write_text("one")
            snapshot = launcher.snapshot(dest, False)
            image.write_text("replaced")
            self.assertEqual(snapshot.read_text(), "one")
