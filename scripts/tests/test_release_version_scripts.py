"""Tests for the scripts that work out a release's version from git:
scripts/compute-previous-tag.sh, scripts/compute-release-bump.sh and
scripts/compute-next-tag.sh.
"""

from __future__ import annotations

import unittest

from support import GitRepo, TempDirTestCase, run_script


def bump_message(subject: str, bump: str) -> str:
    return f"{subject}\n\nVersion-Bump: {bump}\nChangelog: {subject}."


class ComputePreviousTagTests(TempDirTestCase):
    def setUp(self) -> None:
        super().setUp()
        self.repo = GitRepo(self.tmp / "repo")
        self.repo.commit("init")

    def previous_tag(self, *args: str) -> str:
        proc = run_script("compute-previous-tag.sh", *args, cwd=self.repo.path)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        return proc.stdout.strip()

    def test_without_tags_there_is_none(self) -> None:
        self.assertEqual(self.previous_tag(), "")
        self.repo.tag("release-1.0.0")
        self.assertEqual(self.previous_tag(), "")

    def test_it_is_the_highest_stable_tag_by_number_not_the_nearest(self) -> None:
        self.repo.tag("v0.10.0")
        self.repo.commit("later")
        for tag in ("v0.9.0", "v0.2.5", "v1", "v9.9.9.9"):
            self.repo.tag(tag)
        self.assertEqual(self.previous_tag(), "v0.10.0")

    def test_a_newer_prerelease_does_not_count_after_a_stable_tag(self) -> None:
        self.repo.tag("v1.0.0")
        self.repo.commit("candidate")
        self.repo.tag("v1.1.0-rc.1")
        self.assertEqual(self.previous_tag(), "v1.0.0")

    def test_the_highest_prerelease_counts_while_there_is_no_stable_tag(self) -> None:
        for tag in ("v1.0.0-rc.2", "v1.0.0-rc.10", "v0.9.0-beta.1"):
            self.repo.tag(tag)
        self.assertEqual(self.previous_tag(), "v1.0.0-rc.10")

    def test_only_tags_reachable_from_the_target_count(self) -> None:
        self.repo.tag("v0.1.0")
        base = self.repo.head()
        self.repo.git("checkout", "-q", "-b", "side")
        self.repo.commit("side")
        self.repo.tag("v5.0.0")
        self.repo.git("checkout", "-q", "main")
        self.assertEqual(self.previous_tag(), "v0.1.0")
        self.assertEqual(self.previous_tag("side"), "v5.0.0")
        self.assertEqual(self.previous_tag(base), "v0.1.0")

    def test_an_unknown_target_fails(self) -> None:
        proc = run_script("compute-previous-tag.sh", "no-such-ref", cwd=self.repo.path)
        self.assertNotEqual(proc.returncode, 0)
        self.assertEqual(proc.stdout, "")


class ComputeNextTagTests(TempDirTestCase):
    def setUp(self) -> None:
        super().setUp()
        self.repo = GitRepo(self.tmp / "repo")
        self.repo.commit("init")

    def next_tag(self, *args: str) -> str:
        proc = run_script("compute-next-tag.sh", *args, cwd=self.repo.path)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        return proc.stdout.strip()

    def test_without_tags_it_bumps_from_zero(self) -> None:
        self.assertEqual(self.next_tag("patch"), "v0.0.1")
        self.assertEqual(self.next_tag("minor"), "v0.1.0")
        self.assertEqual(self.next_tag("major"), "v1.0.0")

    def test_it_bumps_the_highest_version_by_number_not_by_text(self) -> None:
        for tag in ("v0.2.5", "v0.10.0", "v0.9.0"):
            self.repo.tag(tag)
        self.assertEqual(self.next_tag("patch"), "v0.10.1")
        self.assertEqual(self.next_tag("minor"), "v0.11.0")
        self.assertEqual(self.next_tag("major"), "v1.0.0")

    def test_it_ignores_tags_that_are_not_versions(self) -> None:
        self.repo.tag("v0.3.0")
        for tag in ("v1", "v1.2", "v9.9.9.9", "release-5.0.0", "v2.0.0-"):
            self.repo.tag(tag)
        self.assertEqual(self.next_tag("patch"), "v0.3.1")

    def test_stable_tags_win_over_newer_prereleases(self) -> None:
        self.repo.tag("v1.0.0")
        self.repo.tag("v2.0.0-rc.1")
        self.assertEqual(self.next_tag("patch"), "v1.0.1")

    def test_a_prerelease_counts_when_there_is_no_stable_tag(self) -> None:
        self.repo.tag("v1.0.0-rc.1")
        self.assertEqual(self.next_tag("patch"), "v1.0.1")
        self.assertEqual(self.next_tag("minor"), "v1.1.0")

    def test_only_tags_reachable_from_the_target_count(self) -> None:
        self.repo.tag("v0.1.0")
        base = self.repo.head()
        self.repo.git("checkout", "-q", "-b", "side")
        self.repo.commit("side")
        self.repo.tag("v5.0.0")
        self.repo.git("checkout", "-q", "main")
        self.assertEqual(self.next_tag("patch"), "v0.1.1")
        self.assertEqual(self.next_tag("patch", "side"), "v5.0.1")
        self.assertEqual(self.next_tag("patch", base), "v0.1.1")

    def test_it_refuses_a_bad_bump_or_argument_count(self) -> None:
        for args in (("Patch",), ("huge",), (), ("patch", "HEAD", "extra")):
            with self.subTest(args=args):
                proc = run_script("compute-next-tag.sh", *args, cwd=self.repo.path)
                self.assertEqual(proc.returncode, 1)
                self.assertEqual(proc.stdout, "")
                self.assertTrue(proc.stderr.startswith(("usage:", "error:")), proc.stderr)


class ComputeReleaseBumpTests(TempDirTestCase):
    def setUp(self) -> None:
        super().setUp()
        self.repo = GitRepo(self.tmp / "repo")
        self.root = self.repo.commit("init")

    def bump(self, *args: str) -> str:
        proc = run_script("compute-release-bump.sh", *args, cwd=self.repo.path)
        self.assertEqual(proc.returncode, 0, proc.stderr)
        return proc.stdout.strip()

    def test_no_trailers_means_no_release(self) -> None:
        self.repo.commit("chore: tidy")
        self.assertEqual(self.bump(), "none")

    def test_the_highest_bump_since_the_last_tag_wins(self) -> None:
        self.repo.commit(bump_message("fix one", "Patch"))
        self.assertEqual(self.bump(), "patch")
        self.repo.commit(bump_message("add one", "Minor"))
        self.repo.commit(bump_message("fix two", "Patch"))
        self.assertEqual(self.bump(), "minor")
        self.repo.commit(bump_message("break one", "Major"))
        self.assertEqual(self.bump("HEAD"), "major")

    def test_bumps_before_the_last_tag_are_already_released(self) -> None:
        self.repo.commit(bump_message("break one", "Major"))
        self.repo.tag("v1.0.0")
        self.assertEqual(self.bump(), "none")
        self.repo.commit(bump_message("fix one", "Patch"))
        self.assertEqual(self.bump(), "patch")

    def test_a_prerelease_after_the_last_stable_tag_leaves_its_bumps_unreleased(self) -> None:
        self.repo.tag("v1.0.0")
        self.repo.commit(bump_message("add one", "Minor"))
        self.repo.tag("v1.1.0-rc.1")
        self.repo.commit(bump_message("fix one", "Patch"))
        self.assertEqual(self.bump(), "minor")
        # compute-next-tag.sh bumps from the same release.
        proc = run_script("compute-next-tag.sh", "minor", cwd=self.repo.path)
        self.assertEqual(proc.stdout.strip(), "v1.1.0", proc.stderr)

    def test_bumps_before_a_prerelease_are_released_while_there_is_no_stable_tag(self) -> None:
        self.repo.commit(bump_message("break one", "Major"))
        self.repo.tag("v1.0.0-rc.1")
        self.assertEqual(self.bump(), "none")
        self.repo.commit(bump_message("fix one", "Patch"))
        self.assertEqual(self.bump(), "patch")

    def test_an_explicit_range_is_read_as_given(self) -> None:
        first = self.repo.commit(bump_message("add one", "Minor"))
        self.repo.tag("v0.1.0")
        self.repo.commit(bump_message("fix one", "Patch"))
        self.assertEqual(self.bump(f"{self.root}..HEAD"), "minor")
        self.assertEqual(self.bump(f"{first}..HEAD"), "patch")

    def test_trailer_values_are_trimmed(self) -> None:
        self.repo.commit("fix\n\nVersion-Bump:   Minor  \nChangelog: Fixed.")
        self.assertEqual(self.bump(), "minor")

    def test_an_invalid_value_fails_naming_it(self) -> None:
        self.repo.commit(bump_message("fix one", "patch"))
        proc = run_script("compute-release-bump.sh", cwd=self.repo.path)
        self.assertEqual(proc.returncode, 1)
        self.assertIn("invalid Version-Bump trailer value 'patch'", proc.stderr)


if __name__ == "__main__":
    unittest.main()
