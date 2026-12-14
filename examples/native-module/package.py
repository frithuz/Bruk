#!/usr/bin/env python3
"""Build the Greeting example as an installable folder and ZIP."""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
from zipfile import ZIP_DEFLATED, ZipFile

ROOT = Path(__file__).resolve().parent
SOURCE = ROOT / "greeting"


def build():
    # Cargo reports the actual executable even with a custom target directory.
    messages = subprocess.check_output([
        "cargo", "build", "--locked", "--example", "greeting",
        "--message-format=json-render-diagnostics",
    ], cwd=ROOT)
    for line in messages.splitlines():
        event = json.loads(line)
        if (event["reason"] == "compiler-artifact"
                and event["target"]["name"] == "greeting" and event["executable"]):
            return Path(event["executable"])
    raise SystemExit("Cargo did not report a greeting executable")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output_parent", type=Path)
    parent = parser.parse_args().output_parent
    package = parent / "acme.greeting"
    archive = parent / "acme.greeting.zip"
    for path in (package, archive):
        if os.path.lexists(path):
            raise SystemExit(f"Refusing to overwrite {path}")

    files = {
        "module.json": SOURCE / "module.json",
        "bin/greeting": build(),
        "resources/greeting.txt": SOURCE / "resources/greeting.txt",
    }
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
