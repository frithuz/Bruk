#!/usr/bin/env python3
"""Build a standalone example as an installable folder and ZIP."""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
from zipfile import ZIP_DEFLATED, ZipFile

ROOT = Path(__file__).resolve().parent


def build(name):
    # Cargo reports the actual executable even with a custom target directory.
    messages = subprocess.check_output([
        "cargo", "build", "--locked", "--example", name,
        "--message-format=json-render-diagnostics",
    ], cwd=ROOT)
    for line in messages.splitlines():
        event = json.loads(line)
        if (event["reason"] == "compiler-artifact"
                and event["target"]["name"] == name and event["executable"]):
            return Path(event["executable"])
    raise SystemExit("Cargo did not report an example executable")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output_parent", type=Path)
    parser.add_argument("--example", choices=["greeting", "relay", "archive", "themes", "vault"], default="greeting")
    args = parser.parse_args()
    name = args.example
    source_dir = ROOT / name
    parent = args.output_parent
    package = parent / f"acme.{name}"
    archive = parent / f"acme.{name}.zip"
    for path in (package, archive):
        if os.path.lexists(path):
            raise SystemExit(f"Refusing to overwrite {path}")

    files = {
        "module.json": source_dir / "module.json",
        f"bin/{name}": build(name),
    }
    if name == "greeting":
        files["resources/greeting.txt"] = source_dir / "resources/greeting.txt"
    package.mkdir(parents=True)
    with ZipFile(archive, "x", compression=ZIP_DEFLATED) as output:
        for relative, source in files.items():
            destination = package / relative
            destination.parent.mkdir(exist_ok=True)
            shutil.copy(source, destination)
            output.write(destination, relative)
    print(package)
    print(archive)


if __name__ == "__main__":
    main()
