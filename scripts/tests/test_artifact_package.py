"""An externally verified reference must match an included original, even if the manifest is replaced."""

import hashlib
import json
import subprocess
import sys

from support import REPO_ROOT, TempDirTestCase

VERIFY = REPO_ROOT / "examples" / "artifacts" / "verify-package.py"
VERSION = "44cd73af-caa6-46e0-940e-233f15401c17"


class ArtifactReferenceTests(TempDirTestCase):
    def package(self, data, representation="original"):
        name = VERSION + ".bin"
        entry = {
            "manifest_version": 1,
            "version_id": VERSION,
            "availability": "exported" if representation else "unavailable",
            "file": name if representation else None,
            "representation": representation,
            "byte_count": len(data),
            "sha256": hashlib.sha256(data).hexdigest(),
        }
        if representation:
            (self.tmp / name).write_bytes(data)
        else:
            (self.tmp / name).unlink()
        manifest = (json.dumps(entry) + "\n").encode()
        (self.tmp / "manifest.jsonl").write_bytes(manifest)
        (self.tmp / "COMPLETE").write_bytes((hashlib.sha256(manifest).hexdigest() + "\n").encode())

    def check(self, *args):
        return subprocess.run(
            [sys.executable, "-I", str(VERIFY), str(self.tmp), *args], capture_output=True, text=True
        ).returncode

    def test_only_the_referenced_original_matches(self):
        approved = b"revised plan"
        reference = f"original:{VERSION}:sha256:{hashlib.sha256(approved).hexdigest()}"
        self.package(approved)
        self.assertEqual(self.check("--reference", reference), 0)
        self.assertNotEqual(self.check("--reference", reference.replace("44cd", "00cd", 1)), 0)
        self.package(b"earlier plan")
        self.assertEqual(self.check(), 0)
        self.assertNotEqual(self.check("--reference", reference), 0)
        self.package(approved, "transformed")
        self.assertNotEqual(self.check("--reference", reference), 0)
        self.package(approved, None)
        self.assertEqual(self.check(), 0)
        self.assertNotEqual(self.check("--reference", reference), 0)
