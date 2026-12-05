"""Tests for scripts/ci-affected-crates.py, which picks the crates CI lints and tests."""

from __future__ import annotations

import shutil
import subprocess
import sys
import unittest
from pathlib import Path
from unittest import mock

from support import REPO_ROOT, SCRIPTS_DIR, GitRepo, TempDirTestCase, load_script, read_github_output

affected = load_script("ci-affected-crates.py")

# A small workspace that uses real crate names, so the script's domain, macOS-sensitive and
# test-excluded lists apply to it:
#   factory-types   domain, macOS-sensitive; nothing
#   factory-config  domain; depends on factory-types
#   factory-chat    domain, macOS-sensitive; depends on factory-config
#   factory-flags   domain, no lib tests; dev-depends on factory-types
#   factory-app     UI; depends on factory-chat, and on factory-flags on macOS only
#   factory-desktop binary only, never tested; depends on factory-app
WORKSPACE_MANIFEST = """\
[workspace]
resolver = "3"
members = [
    "crates/factory-types",
    "crates/factory-config",
    "crates/factory-chat",  # a comment
    "crates/factory-flags",
    "crates/factory-app",
    "crates/factory-desktop",
]
default-members = ["crates/factory-desktop"]

[workspace.package]
version = "0.0.0"
edition = "2024"
"""

CRATE_MANIFESTS = {
    "factory-types": """\
[package]
name = "factory-types"
version.workspace = true

[dependencies]
serde = { version = "1", features = ["derive"] }
""",
    "factory-config": """\
[package]
name = "factory-config"

[lib]
doctest = false

[dependencies]
factory-types.workspace = true
""",
    "factory-chat": """\
[package]
name = "factory-chat"

[dependencies]
factory-config = { path = "../factory-config" }
""",
    "factory-flags": """\
[package]
name = "factory-flags"

[lib]
test = false

[dev-dependencies]
factory-types.workspace = true
""",
    "factory-app": """\
[package]
name = "factory-app"

[dependencies]
factory-chat.workspace = true

[target.'cfg(target_os = "macos")'.dependencies]
factory-flags.workspace = true
""",
    "factory-desktop": """\
[package]
name = "factory-desktop"

[[bin]]
name = "factory-desktop"
path = "src/main.rs"
test = false

[dependencies]
factory-app.workspace = true
""",
}


def write_workspace(root: Path) -> None:
    (root / "Cargo.toml").write_text(WORKSPACE_MANIFEST, encoding="utf-8")
    (root / "Cargo.lock").write_text("version = 4\n", encoding="utf-8")
    (root / "README.md").write_text("# test\n", encoding="utf-8")
    for name, manifest in CRATE_MANIFESTS.items():
        crate = root / "crates" / name
        (crate / "src").mkdir(parents=True)
        (crate / "Cargo.toml").write_text(manifest, encoding="utf-8")
        if name == "factory-desktop":
            (crate / "src" / "main.rs").write_text("fn main() {}\n", encoding="utf-8")
        elif name == "factory-app":
            # Integration tests only: factory-app stays testable without a lib target of note.
            (crate / "tests").mkdir()
            (crate / "tests" / "flows.rs").write_text("\n", encoding="utf-8")
        else:
            (crate / "src" / "lib.rs").write_text("\n", encoding="utf-8")


class ParseTomlFallbackTests(TempDirTestCase):
    """The parser the script falls back to on Python older than 3.11 (no tomllib)."""

    def parse_without_tomllib(self, text: str) -> dict:
        path = self.tmp / "Cargo.toml"
        path.write_text(text, encoding="utf-8")
        with mock.patch.object(affected, "tomllib", None):
            return affected.parse_toml_minimal(path)

    def test_reads_multi_line_members_and_skips_comments(self) -> None:
        data = self.parse_without_tomllib(WORKSPACE_MANIFEST)
        self.assertEqual(
            data["workspace"]["members"],
            [f"crates/{name}" for name in CRATE_MANIFESTS],
        )
        self.assertEqual(data["workspace"]["default-members"], ["crates/factory-desktop"])

    def test_reads_dotted_keys_inline_tables_and_target_tables(self) -> None:
        app = self.parse_without_tomllib(CRATE_MANIFESTS["factory-app"])
        self.assertEqual(app["package"]["name"], "factory-app")
        self.assertIn("factory-chat", app["dependencies"])
        target_deps = [cfg["dependencies"] for cfg in app["target"].values()]
        self.assertEqual(len(target_deps), 1)
        self.assertIn("factory-flags", target_deps[0])

        types = self.parse_without_tomllib(CRATE_MANIFESTS["factory-types"])
        self.assertIn("serde", types["dependencies"])
        self.assertIn("version", types["package"])

    def test_reads_booleans(self) -> None:
        flags = self.parse_without_tomllib(CRATE_MANIFESTS["factory-flags"])
        self.assertIs(flags["lib"]["test"], False)

    @unittest.skipIf(affected.tomllib is None, "needs Python 3.11+ for tomllib to compare against")
    def test_fallback_agrees_with_tomllib_on_this_workspace(self) -> None:
        with_tomllib = affected.load_workspace(REPO_ROOT)
        with mock.patch.object(affected, "tomllib", None):
            with_fallback = affected.load_workspace(REPO_ROOT)
        self.assertEqual(with_fallback, with_tomllib)


class LoadWorkspaceTests(TempDirTestCase):
    def setUp(self) -> None:
        super().setUp()
        write_workspace(self.tmp)
        self.crate_dirs, self.reverse_deps, self.testable = affected.load_workspace(self.tmp)

    def test_maps_every_member_to_its_directory(self) -> None:
        self.assertEqual(
            self.crate_dirs,
            {name: Path("crates") / name for name in CRATE_MANIFESTS},
        )

    def test_reverse_deps_count_normal_dev_and_target_dependencies(self) -> None:
        self.assertEqual(self.reverse_deps["factory-types"], {"factory-config", "factory-flags"})
        self.assertEqual(self.reverse_deps["factory-flags"], {"factory-app"})
        self.assertEqual(self.reverse_deps["factory-app"], {"factory-desktop"})
        self.assertEqual(self.reverse_deps["factory-desktop"], set())

    def test_testable_crates_leave_out_lib_test_false_and_excluded_crates(self) -> None:
        self.assertEqual(
            self.testable,
            {"factory-types", "factory-config", "factory-chat", "factory-app"},
        )

    def test_expand_reverse_deps_is_transitive(self) -> None:
        self.assertEqual(
            affected.expand_reverse_deps({"factory-config"}, self.reverse_deps),
            {"factory-config", "factory-chat", "factory-app", "factory-desktop"},
        )

    def test_rejects_a_crate_name_it_cannot_pass_to_cargo(self) -> None:
        manifest = self.tmp / "crates" / "factory-types" / "Cargo.toml"
        manifest.write_text('[package]\nname = "factory types; rm"\n', encoding="utf-8")
        with self.assertRaises(ValueError):
            affected.load_workspace(self.tmp)


class PlanTests(TempDirTestCase):
    """Runs the script end to end on a copy of it inside a throwaway workspace."""

    def setUp(self) -> None:
        super().setUp()
        self.repo = GitRepo(self.tmp / "repo")
        write_workspace(self.repo.path)
        script_copy = self.repo.path / "scripts" / "ci-affected-crates.py"
        script_copy.parent.mkdir()
        shutil.copy2(SCRIPTS_DIR / "ci-affected-crates.py", script_copy)
        self.base = self.repo.commit("init")

    def plan(self, *args: str) -> tuple[dict[str, str], str]:
        output = self.tmp / "github_output"
        output.write_text("", encoding="utf-8")
        proc = subprocess.run(
            [
                sys.executable,
                str(self.repo.path / "scripts" / "ci-affected-crates.py"),
                *args,
                "--github-output",
                str(output),
            ],
            cwd=self.tmp,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        return read_github_output(output), proc.stdout

    def plan_change(self, files: dict[str, str]) -> tuple[dict[str, str], str]:
        head = self.repo.commit("change", files)
        return self.plan("--base", self.base, "--head", head)

    def test_a_leaf_change_reaches_every_crate_that_depends_on_it(self) -> None:
        outputs, _ = self.plan_change({"crates/factory-types/src/lib.rs": "// changed\n"})
        self.assertEqual(outputs["full_workspace"], "false")
        self.assertEqual(
            outputs["domain_clippy_args"],
            "-p factory-chat -p factory-config -p factory-flags -p factory-types",
        )
        # factory-flags has no lib tests, so it is linted but not tested.
        self.assertEqual(
            outputs["domain_test_args"], "-p factory-chat -p factory-config -p factory-types"
        )
        # macOS lints the UI crates and the macOS-sensitive domain crates, and never tests
        # factory-desktop.
        self.assertEqual(
            outputs["macos_clippy_args"],
            "-p factory-app -p factory-chat -p factory-desktop -p factory-types",
        )
        self.assertEqual(outputs["macos_test_args"], "-p factory-app -p factory-chat -p factory-types")
        for key in ("run_domain_clippy", "run_domain_test", "run_macos_clippy", "run_macos_test"):
            self.assertEqual(outputs[key], "true", key)

    def test_a_ui_change_runs_only_on_macos(self) -> None:
        outputs, _ = self.plan_change({"crates/factory-app/src/ui.rs": "// new\n"})
        self.assertEqual(outputs["run_domain_clippy"], "false")
        self.assertEqual(outputs["run_domain_test"], "false")
        self.assertEqual(outputs["domain_test_args"], "")
        self.assertEqual(outputs["macos_clippy_args"], "-p factory-app -p factory-desktop")
        self.assertEqual(outputs["macos_test_args"], "-p factory-app")

    def test_assets_count_as_a_change_to_the_app(self) -> None:
        outputs, _ = self.plan_change({"assets/icon.png": "png"})
        self.assertEqual(outputs["macos_clippy_args"], "-p factory-app -p factory-desktop")

    def test_a_change_outside_the_crates_runs_nothing(self) -> None:
        outputs, stdout = self.plan_change({"README.md": "# changed\n", "docs/notes.md": "x\n"})
        self.assertIn("no Rust crates affected", stdout)
        self.assertEqual(outputs["full_workspace"], "false")
        for key in ("run_domain_clippy", "run_domain_test", "run_macos_clippy", "run_macos_test"):
            self.assertEqual(outputs[key], "false", key)

    def assert_full_workspace(self, outputs: dict[str, str]) -> None:
        self.assertEqual(outputs["full_workspace"], "true")
        self.assertEqual(outputs["macos_clippy_args"], "--workspace")
        self.assertEqual(outputs["macos_test_args"], "--workspace --exclude factory-desktop")
        self.assertEqual(
            outputs["domain_clippy_args"],
            "-p factory-chat -p factory-config -p factory-flags -p factory-types",
        )
        self.assertEqual(
            outputs["domain_test_args"], "-p factory-chat -p factory-config -p factory-types"
        )

    def test_global_trigger_files_run_the_whole_workspace(self) -> None:
        for path in (
            "Cargo.lock",
            ".cargo/config.toml",
            ".config/nextest.toml",
            "rust-toolchain.toml",
            "scripts/ci-affected-crates.py",
            ".github/actions/setup-rust/action.yml",
        ):
            with self.subTest(path=path):
                # Append, so the script still runs after a change to itself.
                existing = self.repo.path / path
                before = existing.read_text(encoding="utf-8") if existing.exists() else ""
                base = self.repo.head()
                head = self.repo.commit(f"touch {path}", {path: before + "# changed\n"})
                outputs, stdout = self.plan("--base", base, "--head", head)
                self.assertIn(f"global trigger changed: {path}", stdout)
                self.assert_full_workspace(outputs)

    def test_pnpm_setup_files_run_the_whole_workspace(self) -> None:
        # pnpm installs the Rust toolchain, the crates and the tools, so a change to what it
        # reads is a setup change, like one to Cargo.lock or rust-toolchain.toml.
        for path in ("package.json", "pnpm-workspace.yaml", "pnpm-lock.yaml"):
            with self.subTest(path=path):
                base = self.repo.head()
                head = self.repo.commit(f"touch {path}", {path: f"# {path} changed\n"})
                outputs, stdout = self.plan("--base", base, "--head", head)
                self.assertIn(f"global trigger changed: {path}", stdout)
                self.assert_full_workspace(outputs)

    def test_full_flag_and_missing_base_run_the_whole_workspace(self) -> None:
        self.assert_full_workspace(self.plan("--full")[0])
        self.assert_full_workspace(self.plan()[0])

    def test_an_unknown_base_falls_back_to_the_whole_workspace(self) -> None:
        outputs, stdout = self.plan("--base", "0" * 40, "--head", "HEAD")
        self.assertIn("git diff failed", stdout)
        self.assert_full_workspace(outputs)


class ThisWorkspaceTests(unittest.TestCase):
    """Keeps the script's hard-coded lists in step with the real workspace."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.crate_dirs, _, cls.testable = affected.load_workspace(REPO_ROOT)

    def test_every_crate_directory_is_a_workspace_member(self) -> None:
        on_disk = {p.parent.name for p in (REPO_ROOT / "crates").glob("*/Cargo.toml")}
        self.assertEqual(set(self.crate_dirs), on_disk)

    def test_crate_lists_name_only_workspace_crates(self) -> None:
        crates = set(self.crate_dirs)
        self.assertLessEqual(set(affected.DOMAIN_CRATES), crates)
        self.assertLessEqual(set(affected.TEST_EXCLUDED_CRATES), crates)
        self.assertLessEqual(set(affected.MACOS_SENSITIVE_DOMAIN_CRATES), set(affected.DOMAIN_CRATES))
        for _, mapped in affected.EXTRA_PATH_TO_CRATES:
            self.assertLessEqual(set(mapped), crates)

    def test_global_trigger_files_exist(self) -> None:
        for path in affected.GLOBAL_TRIGGER_FILES:
            self.assertTrue((REPO_ROOT / path).is_file(), path)
        for prefix in affected.GLOBAL_TRIGGER_PREFIXES:
            self.assertTrue((REPO_ROOT / prefix).is_dir(), prefix)
        for prefix, _ in affected.EXTRA_PATH_TO_CRATES:
            self.assertTrue((REPO_ROOT / prefix).is_dir(), prefix)


if __name__ == "__main__":
    unittest.main()
