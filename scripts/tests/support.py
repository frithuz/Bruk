"""Shared helpers for the tests of Bruk's CI and release scripts.

Run every script test with `pnpm test:scripts` (or
`pnpm exec python3 -m unittest discover -s scripts/tests -t scripts/tests`).
They need only the Python standard library, git and bash, like the scripts
themselves, and the jq pnpm installs for stamp-version.sh and sync-nsh-runners.sh.
"""

from __future__ import annotations

import importlib.util
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path
from types import ModuleType

SCRIPTS_DIR = Path(__file__).resolve().parent.parent
REPO_ROOT = SCRIPTS_DIR.parent


def copy_channel(root: Path) -> None:
    for name in ("build-channel", "channels.json", "nsh.json", "scripts/channel.sh"):
        shutil.copy2(REPO_ROOT / name, root / name)
    tools = root / "node_modules/.bin"
    tools.mkdir(parents=True)
    (tools / "jq").symlink_to(REPO_ROOT / "node_modules/.bin/jq")


def isolate_git() -> None:
    """Keep git, in this process and every child it starts, off the machine's config.

    Without this the developer's identity, commit signing, hooks or
    `init.defaultBranch` would decide whether the tests pass.
    """
    for key in list(os.environ):
        if key.startswith("GIT_"):
            del os.environ[key]
    os.environ.update(
        {
            "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_AUTHOR_NAME": "Test",
            "GIT_AUTHOR_EMAIL": "test@example.com",
            "GIT_COMMITTER_NAME": "Test",
            "GIT_COMMITTER_EMAIL": "test@example.com",
            "GIT_TERMINAL_PROMPT": "0",
        }
    )


isolate_git()


def load_script(filename: str) -> ModuleType:
    """Import a script from scripts/ by file name (they have dashes, so no plain import)."""
    path = SCRIPTS_DIR / filename
    name = "script_" + path.stem.replace("-", "_")
    spec = importlib.util.spec_from_file_location(name, path)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class TempDirTestCase(unittest.TestCase):
    """A test case with a fresh temporary directory in `self.tmp`."""

    def setUp(self) -> None:
        super().setUp()
        self._tmp = tempfile.TemporaryDirectory(prefix="bruk-script-test-")
        self.addCleanup(self._tmp.cleanup)
        self.tmp = Path(self._tmp.name).resolve()


class GitRepo:
    """A throwaway git repository on `main`."""

    def __init__(self, path: Path) -> None:
        self.path = path
        path.mkdir(parents=True, exist_ok=True)
        self.git("init", "-q", "-b", "main")

    def git(self, *args: str) -> str:
        proc = subprocess.run(
            ["git", *args],
            cwd=self.path,
            capture_output=True,
            text=True,
            check=False,
        )
        if proc.returncode != 0:
            raise AssertionError(f"git {' '.join(args)} failed: {proc.stderr.strip()}")
        return proc.stdout.strip()

    def write(self, relative: str, content: str) -> Path:
        path = self.path / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")
        return path

    def commit(self, message: str, files: dict[str, str] | None = None) -> str:
        """Commits `files` (path -> content), or an empty commit, and returns its SHA."""
        for relative, content in (files or {}).items():
            self.write(relative, content)
        self.git("add", "-A")
        self.git("commit", "-q", "--allow-empty", "-m", message)
        return self.head()

    def head(self) -> str:
        return self.git("rev-parse", "HEAD")

    def tag(self, name: str, ref: str = "HEAD") -> None:
        self.git("tag", name, ref)


def run_script(
    script: str, *args: str, cwd: Path, env: dict[str, str] | None = None
) -> subprocess.CompletedProcess[str]:
    """Runs a shell script from scripts/ with bash, the way CI does."""
    command = ["bash", str(SCRIPTS_DIR / script), *args]
    return subprocess.run(
        command,
        cwd=cwd,
        capture_output=True,
        text=True,
        check=False,
        env={**os.environ, **(env or {})},
    )


def read_github_output(path: Path) -> dict[str, str]:
    """Reads a $GITHUB_OUTPUT file of `key=value` lines."""
    outputs: dict[str, str] = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        key, _, value = line.partition("=")
        outputs[key] = value
    return outputs


def has_command(name: str) -> bool:
    return shutil.which(name) is not None
