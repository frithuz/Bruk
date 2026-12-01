"""Tests for scripts/lint-commit-trailers.sh, which checks Version-Bump and Changelog trailers."""

from __future__ import annotations

import unittest

from support import GitRepo, TempDirTestCase, run_script


class LintCommitTrailersTests(TempDirTestCase):
    def setUp(self) -> None:
        super().setUp()
        self.repo = GitRepo(self.tmp / "repo")
        self.root = self.repo.commit("init")

    def lint(self, *args: str):
        return run_script("lint-commit-trailers.sh", *args, cwd=self.repo.path)

    def assert_passes(self, message: str) -> None:
        self.repo.commit(message)
        proc = self.lint()
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("Commit trailer lint passed (1 commit(s) checked).", proc.stdout)

    def assert_fails(self, message: str, error: str) -> None:
        sha = self.repo.commit(message)
        proc = self.lint()
        self.assertEqual(proc.returncode, 1, proc.stdout)
        self.assertIn(f"error: commit {sha[:7]}", proc.stderr)
        self.assertIn(error, proc.stderr)

    def test_a_commit_without_trailers_passes(self) -> None:
        self.assert_passes("chore: tidy\n\nJust a body.")

    def test_a_bump_with_a_changelog_passes(self) -> None:
        self.assert_passes(
            "fix: something\n\nBody.\n\nVersion-Bump: Patch\nChangelog: Fixed something.\n"
            "Changelog: And another thing.\nCo-Authored-By: Someone <someone@example.com>"
        )

    def test_a_bump_needs_a_changelog(self) -> None:
        self.assert_fails(
            "fix: something\n\nVersion-Bump: Patch",
            "Version-Bump trailer requires at least one 'Changelog: <sentence>' trailer",
        )

    def test_a_changelog_needs_a_bump(self) -> None:
        self.assert_fails(
            "fix: something\n\nChangelog: Fixed something.",
            "Changelog trailer requires a 'Version-Bump: Major|Minor|Patch' trailer",
        )

    def test_the_bump_must_be_major_minor_or_patch(self) -> None:
        self.assert_fails(
            "fix: something\n\nVersion-Bump: Huge\nChangelog: Fixed.",
            "invalid Version-Bump value 'Huge'",
        )

    def test_trailer_keys_need_their_exact_casing(self) -> None:
        self.assert_fails(
            "fix: something\n\nversion-bump: Patch\nChangelog: Fixed.",
            "trailer key must use exact casing 'Version-Bump:' (found 'version-bump:')",
        )
        self.assert_fails(
            "fix: something\n\nVersion-Bump: Patch\nCHANGELOG: Fixed.",
            "trailer key must use exact casing 'Changelog:' (found 'CHANGELOG:')",
        )

    def test_one_bump_per_commit(self) -> None:
        self.assert_fails(
            "fix: something\n\nVersion-Bump: Patch\nVersion-Bump: Minor\nChangelog: Fixed.",
            "at most one Version-Bump trailer is allowed per commit (found 2)",
        )

    def test_a_changelog_must_say_something(self) -> None:
        self.assert_fails(
            "fix: something\n\nVersion-Bump: Patch\nChangelog:   ",
            "Changelog trailer must not be empty",
        )

    def test_trailers_outside_the_last_paragraph_are_not_trailers(self) -> None:
        self.assert_fails(
            "fix: something\n\nVersion-Bump: Patch\nChangelog: Fixed.\n\nA closing paragraph.",
            "Version-Bump line was not parsed as a git trailer",
        )

    def test_a_range_checks_every_commit_but_merges(self) -> None:
        good = "fix: good\n\nVersion-Bump: Patch\nChangelog: Fixed."
        self.repo.commit(good)
        bad = self.repo.commit("fix: bad\n\nVersion-Bump: Patch")
        self.repo.git("checkout", "-q", "-b", "side", self.root)
        self.repo.commit("side work")
        self.repo.git("checkout", "-q", "main")
        self.repo.git("merge", "-q", "--no-ff", "-m", "Merge side\n\nChangelog: not linted", "side")

        proc = self.lint(f"{self.root}..HEAD")
        self.assertEqual(proc.returncode, 1)
        self.assertIn(f"error: commit {bad[:7]} (fix: bad)", proc.stderr)
        self.assertEqual(proc.stderr.count("error: commit"), 1, proc.stderr)

        proc = self.lint(f"{bad}..HEAD")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("(1 commit(s) checked)", proc.stdout)

    def test_an_empty_range_passes(self) -> None:
        proc = self.lint("HEAD..HEAD")
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("No non-merge commits to lint in range: HEAD..HEAD", proc.stdout)


if __name__ == "__main__":
    unittest.main()
