"""Verify one Bruk offline artifact package using only Python's standard library."""

import argparse
import hashlib
import json
from pathlib import Path
import re
import stat
import sys

VERSION = r"[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}"


def read(path):
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
        raise ValueError(f"unsafe file {path.name}")
    return path.read_bytes()


def verify(folder, reference=None):
    if reference is not None and not re.fullmatch(rf"original:{VERSION}:sha256:[0-9a-f]{{64}}", reference):
        raise ValueError("expected an original version and SHA-256 reference")
    names = {p.name for p in folder.iterdir()}
    if "INCOMPLETE" in names or "COMPLETE" not in names:
        raise ValueError("incomplete package")
    manifest = read(folder / "manifest.jsonl")
    if not manifest.endswith(b"\n"):
        raise ValueError("empty or truncated manifest")
    expected = hashlib.sha256(manifest).hexdigest() + "\n"
    if read(folder / "COMPLETE") != expected.encode():
        raise ValueError("manifest digest mismatch")
    seen = set()
    files = set()
    matched = None
    for line in manifest.splitlines():
        entry = json.loads(line)
        if entry["manifest_version"] != 1:
            raise ValueError("unsupported manifest version")
        version = entry["version_id"]
        if not re.fullmatch(VERSION, version) or version in seen:
            raise ValueError("invalid or duplicate version")
        seen.add(version)
        status = entry["availability"]
        if status in ("omitted", "expired", "unavailable"):
            if entry["file"] is not None or entry["representation"] is not None:
                raise ValueError(f"unexpected copy for {version}")
            print(version, status)
            continue
        name = version + ".bin"
        if status != "exported" or entry["file"] != name or entry["representation"] != "original":
            raise ValueError(f"invalid file reference for {version}")
        data = read(folder / name)
        if len(data) != entry["byte_count"] or hashlib.sha256(data).hexdigest() != entry["sha256"]:
            raise ValueError(f"modified file {name}")
        if reference == f"original:{version}:sha256:{entry['sha256']}":
            matched = version
        files.add(name)
    if names - files - {"manifest.jsonl", "COMPLETE", "verify.py", ".DS_Store"}:
        raise ValueError("unexpected file in package")
    if reference is not None and matched is None:
        raise ValueError("no original file matches both the referenced version and digest")
    if matched:
        print(f"Matched original version {matched} and SHA-256 digest")
    print(f"Verified {len(files)} files · {len(seen) - len(files)} omitted")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    parser.add_argument("--reference", help="require this reference from independently verified evidence")
    args = parser.parse_args()
    try:
        verify(args.folder, args.reference)
    except (OSError, ValueError, KeyError, TypeError) as error:
        sys.exit(f"Verification failed. {error}")
