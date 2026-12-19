#!/usr/bin/env python3
"""Check a bundle without executing its code."""

from __future__ import annotations

import argparse
import json
import mmap
import os
import plistlib
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CHANNELS = json.loads((ROOT / "channels.json").read_text())
CONFIG = ROOT / "nsh.json"


def check(condition: bool, what: str) -> None:
    if not condition:
        raise ValueError(f"unexpected or missing {what}")


def validate(channel: str) -> dict:
    subprocess.run(["bash", ROOT / "scripts/channel.sh", "validate", channel], check=True)
    return json.loads(CONFIG.read_text())


def executable(bundle: Path) -> Path:
    contents = bundle / "Contents"
    name = plistlib.loads((contents / "Info.plist").read_bytes())["CFBundleExecutable"]
    check(isinstance(name, str) and name and name.isprintable() and name not in (".", "..")
          and "/" not in name,
          "CFBundleExecutable")
    return contents / "MacOS" / name


def verify_image(channel: str, image: Path) -> None:
    with image.open("rb") as file, mmap.mmap(file.fileno(), 0, access=mmap.ACCESS_READ) as data:
        for key in CHANNELS:
            marker = f"BRUK-CHANNEL:{key}!".encode()
            check((data.find(marker) >= 0) == (key == channel), f"embedded {channel} identity")


def verify(channel: str, bundle: Path) -> Path:
    config = validate(channel)
    bundle = bundle.absolute()
    check(not bundle.is_symlink(), "app directory")
    exe = executable(bundle)
    check(exe.is_file() and os.access(exe, os.X_OK)
          and exe.resolve() == bundle.resolve() / exe.relative_to(bundle),
          "bundle executable")
    contents = bundle / "Contents"
    resources = contents / "Resources"
    info = plistlib.loads((contents / "Info.plist").read_bytes())
    for key, expected in {
        "CFBundleIdentifier": config["id"],
        "CFBundleName": config["name"],
        "CFBundleDisplayName": config["name"],
        "CFBundleShortVersionString": config["version"],
        "CFBundleIconFile": "AppIcon",
    }.items():
        check(info.get(key) == expected, key)
    check((resources / "AppIcon.icns").is_file(), "fallback icon")
    if "CFBundleIconName" in info:
        check(info["CFBundleIconName"] == config["name"].replace(" ", "")
              and (resources / "Assets.car").is_file(), "native icon")
    app = json.loads((resources / "nsh/app.json").read_text())
    for key in ("name", "id", "version"):
        check(app.get(key) == config[key], f"packaged nsh {key}")
    check("dataDir" not in app and "logDir" not in app, "packaged storage override")
    check(app["window"].get("restoreBounds") is config["window"]["restoreBounds"],
          "packaged window restoration policy")
    updater = resources / "nsh/assets/nsh-updater.json"
    if "updater" in config:
        shipped = json.loads(updater.read_text())
        expected = {key: config[key] for key in ("id", "name", "version")}
        expected.update(config["updater"])
        for key, value in expected.items():
            check(shipped.get(key) == value, f"packaged updater {key}")
    else:
        check(not updater.exists() and not updater.is_symlink(), "Dev updater policy")
    verify_image(channel, exe)
    check(subprocess.run(["codesign", "--verify", "--deep", "--strict", str(bundle)],
                         capture_output=True).returncode == 0, "code signature")
    signature = subprocess.run(["codesign", "--display", "--verbose=2", str(bundle)],
                               capture_output=True, text=True)
    check(signature.returncode == 0 and f"Identifier={config['id']}" in signature.stderr.splitlines(),
          "signing identifier")
    return exe


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="action", required=True)
    sub.add_parser("executable").add_argument("path", type=Path)
    for name in ("verify", "verify-image"):
        command = sub.add_parser(name)
        command.add_argument("channel", choices=CHANNELS)
        command.add_argument("path", type=Path)
    args = parser.parse_args()
    if args.action == "executable":
        print(executable(args.path))
    elif args.action == "verify-image":
        verify_image(args.channel, args.path)
    else:
        print(verify(args.channel, args.path))


if __name__ == "__main__":
    try:
        main()
    except (subprocess.CalledProcessError, KeyError, AttributeError, TypeError, OSError, ValueError, plistlib.InvalidFileException) as error:
        sys.exit(f"error: {error}")
