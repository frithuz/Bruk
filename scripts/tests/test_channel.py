"""Exercise both packaging identities in a checkout and Applications folder of our own."""

from __future__ import annotations

import json
import os
import plistlib
import shutil
import subprocess
import unittest
from pathlib import Path

from support import REPO_ROOT, TempDirTestCase, copy_channel, has_command


class ChannelTests(TempDirTestCase):
    @classmethod
    def setUpClass(cls):
        # The test checkout stubs cargo for the desktop build. Use the real bundle tool.
        build = subprocess.check_output(
            ["cargo", "build", "--offline", "--locked", "-p", "factory-bundle", "--message-format=json"],
            cwd=REPO_ROOT, text=True,
        )
        cls.verifier = next(msg["executable"] for msg in map(json.loads, build.splitlines())
                            if msg.get("executable"))

    def setUp(self) -> None:
        super().setUp()
        self.root = self.tmp / "a checkout"
        self.scripts = self.root / "scripts"
        self.scripts.mkdir(parents=True)
        for name in ("package-app.sh", "strip-macos-app.sh", "apply-macos-icon.sh",
                     "add-internet-access-policy.sh", "run-signed-dev.sh", "sign-dev.sh"):
            shutil.copy2(REPO_ROOT / "scripts" / name, self.scripts / name)
        copy_channel(self.root)
        (self.scripts / "bundle.sh").write_text('exec "$VERIFIER" "$@"\n')
        (self.root / "assets/BrukDev.icon").mkdir(parents=True)
        shutil.copy2(REPO_ROOT / "assets/InternetAccessPolicy.plist", self.root / "assets")
        self.bin = self.tmp / "test tools"
        self.bin.mkdir()
        self.log = self.tmp / "calls"
        self.env = dict(os.environ, PATH=f"{self.bin}{os.pathsep}{os.environ['PATH']}",
                        CALLS=str(self.log), SIGNED_ID="dev.frithuz.bruk.dev", VERIFIER=self.verifier,
                        BRUK_DEV_SIGN_IDENTITY="-", CARGO_TARGET_DIR="target")
        self.fake("codesign", '''
echo "codesign $*" >> "$CALLS"
if [ "$1" = "--display" ]; then echo "Identifier=$SIGNED_ID" >&2; fi
''')

    def fake(self, name: str, body: str) -> None:
        cmd = self.bin / name
        cmd.write_text("#!/bin/bash\nset -eu\n" + body)
        cmd.chmod(0o755)

    def run_cli(self, *command: str, success=True):
        proc = subprocess.run(command, cwd=self.root, env=self.env, text=True, capture_output=True)
        if success:
            self.assertEqual(proc.returncode, 0, proc.stderr)
        else:
            self.assertNotEqual(proc.returncode, 0)
        return proc.stdout.strip()

    def channel(self, *args, success=True):
        if args[0] in ("validate", "stamp-release"):
            return self.run_cli("bash", "scripts/channel.sh", *args, success=success)
        return self.run_cli(self.verifier, *args, success=success)

    def make_bundle(self, channel: str) -> Path:
        config = json.loads((self.root / "nsh.json").read_text())
        app = self.tmp / "Applications" / (config["name"] + ".app")
        contents = app / "Contents"
        nsh = contents / "Resources/nsh"
        (nsh / "assets").mkdir(parents=True)
        (contents / "MacOS").mkdir()
        info = dict(CFBundleExecutable="App With Spaces", CFBundleIconFile="AppIcon",
                    CFBundleDisplayName=config["name"], CFBundleIdentifier=config["id"],
                    CFBundleName=config["name"], CFBundleShortVersionString=config["version"],
                    CFBundleVersion=str(config["build"]))
        (contents / "Info.plist").write_bytes(plistlib.dumps(info))
        (contents / "Resources/AppIcon.icns").write_text(config["icon"])
        (nsh / "app.json").write_text(json.dumps(
            {key: config[key] for key in ("name", "id", "version", "window")}))
        if "updater" in config:
            updater = {key: config[key] for key in ("name", "id", "version", "build")}
            updater.update(config["updater"])
            (nsh / "assets/nsh-updater.json").write_text(json.dumps(updater))
        exe = contents / "MacOS/App With Spaces"
        exe.write_bytes(f"BRUK-CHANNEL:{channel}!".encode())
        exe.chmod(0o755)
        return app

    def test_release_stamp_is_separate_from_version_and_environment(self) -> None:
        self.env.update(BRUK_CHANNEL="release", UPDATER_PUBLIC_KEY="test", GITHUB_ACTIONS="true",
                        GITHUB_WORKSPACE=str(self.root), RELEASE_VERSION="0.2.1-rc.2")
        path = self.root / "nsh.json"
        config = json.loads(path.read_text())
        self.assertNotIn("updater", config)
        self.assertFalse(config["window"]["restoreBounds"])
        self.assertEqual(config["icon"], "assets/icon-dev.png")
        self.assertNotEqual((REPO_ROOT / config["icon"]).read_bytes(),
                            (REPO_ROOT / "assets/icon.png").read_bytes())
        config["version"] = "0.2.1-rc.2"
        path.write_text(json.dumps(config))
        self.channel("validate", "dev")
        dev = self.make_bundle("dev")
        self.channel("verify", "dev", dev)
        self.channel("stamp-release")
        self.channel("validate", "dev", success=False)
        self.channel("validate", "release")
        release = self.make_bundle("release")
        self.assertEqual(release.name, "Bruk.app")
        self.assertEqual(dev.name, "Bruk Dev.app")
        self.env["SIGNED_ID"] = "dev.frithuz.bruk"
        self.channel("verify", "release", release)
        self.channel("verify", "release", dev, success=False)
        self.assertEqual(json.loads(path.read_text())["updater"],
                         {"github": "frithuz/Bruk", "publicKey": "test"})
        updater = release / "Contents/Resources/nsh/assets/nsh-updater.json"
        updater.unlink()
        self.channel("verify", "release", release, success=False)

    def test_stale_or_contradictory_metadata_and_linked_image_are_rejected(self) -> None:
        app = self.make_bundle("dev").rename(self.tmp / "Renamed.app")
        exe = Path(self.channel("verify", "dev", app))
        self.assertEqual(exe.name, "App With Spaces")
        self.env["SIGNED_ID"] = "dev.frithuz.bruk"
        self.channel("verify", "dev", app, success=False)
        self.env["SIGNED_ID"] = "dev.frithuz.bruk.dev"
        nsh = app / "Contents/Resources/nsh"
        for path, bad in [
            (exe, b"BRUK-CHANNEL:release!"),
            (exe, b"BRUK-CHANNEL:dev!BRUK-CHANNEL:release!"),
            (exe, b"unknown"),
            (nsh / "app.json", b'{"id":"dev.frithuz.bruk"}'),
            (app / "Contents/Info.plist", plistlib.dumps({"CFBundleExecutable": "../../wrong"})),
        ]:
            original = path.read_bytes()
            path.write_bytes(bad)
            self.channel("verify", "dev", app, success=False)
            path.write_bytes(original)
        updater = nsh / "assets/nsh-updater.json"
        updater.write_text("{}")
        self.channel("verify", "dev", app, success=False)
        updater.unlink()
        other = exe.rename(self.tmp / "other")
        exe.symlink_to(other)
        self.channel("verify", "dev", app, success=False)

    @unittest.skipUnless(has_command("jq"), "pnpm installs jq")
    def test_package_and_rebuild_touch_only_dev_even_without_actool(self) -> None:
        bundle = self.make_bundle("dev")
        self.env.update(BUNDLE=str(bundle))
        (self.scripts / "nsh-cli.sh").write_text('''
while [ "$1" != "--out" ]; do shift; done
cp -R "$BUNDLE" "$2/"
''')
        (self.scripts / "self-host.py").write_text(
            'import sys\nif sys.argv[1:] == ["inputs"]: print("hash")\n'
            'else: assert sys.argv[1:] == ["receipt", "hash"]\n'
        )
        self.fake("xcrun", 'if [ "$1" = "--find" ]; then exit 1; fi\n')
        self.fake("plutil", 'if [ "$1" = "-extract" ]; then echo "$SIGNED_ID"; fi\n')
        self.fake("open", 'echo "open $*" >> "$CALLS"')
        release = self.root / ".nsh/out/Bruk.app"
        release.mkdir(parents=True)
        (release / "keep").write_text("release")
        self.run_cli("bash", "scripts/package-app.sh")
        self.env["BRUK_DEV_SIGN_IDENTITY"] = "Bruk Local Dev"
        self.run_cli("bash", "scripts/package-app.sh", "--open")
        self.run_cli("bash", "scripts/package-app.sh", "--name", "Bruk", success=False)
        self.assertEqual((release / "keep").read_text(), "release")
        calls = self.log.read_text()
        for identity in ("-", "Bruk Local Dev"):
            self.assertIn(f"--sign {identity} --identifier dev.frithuz.bruk.dev ", calls)
        self.assertIn("open -n .nsh/out/Bruk Dev.app", calls)
        self.assertNotIn("--identifier dev.frithuz.bruk ", calls)

    @unittest.skipUnless(has_command("jq"), "pnpm installs jq")
    def test_dev_profile_is_quoted_and_features_do_not_select_release(self) -> None:
        self.fake("cargo", 'echo "cargo $*" >> "$CALLS"')
        binary = self.root / "target/debug/factory-desktop"
        binary.parent.mkdir(parents=True)
        binary.write_text('#!/bin/bash\n# BRUK-CHANNEL:dev!\nprintf "<%s>" "$@"\n')
        binary.chmod(0o755)
        for flags in ("", "unreleased"):
            self.env["BRUK_FEATURES"] = flags
            self.assertEqual(self.run_cli("bash", "scripts/run-signed-dev.sh", "--dev-profile",
                                          "UI Tests"), "<--dev-profile><UI Tests>")
        calls = self.log.read_text()
        self.assertIn("cargo build -p factory-desktop\n", calls)
        self.assertIn("cargo build -p factory-desktop --features unreleased", calls)
        self.assertEqual(calls.count("--identifier dev.frithuz.bruk.dev "), 2)
        self.run_cli("bash", "scripts/run-signed-dev.sh", "--dev-profile", success=False)
