"""Tests for scripts/sync-github-release.py, which keeps Bruk's GitHub Releases in step."""

from __future__ import annotations

import http.server
import io
import json
import os
import threading
import unittest
import urllib.error
import urllib.parse
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from typing import Any
from unittest import mock

from support import GitRepo, TempDirTestCase, load_script, read_github_output

sync = load_script("sync-github-release.py")

REPO = "frithuz/Bruk"


# --- A stand-in GitHub API over real HTTP ---------------------------------------------------


class StubGitHub:
    """A local HTTP server that answers queued responses and records every request."""

    def __init__(self) -> None:
        self.requests: list[dict[str, Any]] = []
        self._responses: dict[tuple[str, str], list[tuple[int, dict[str, str], Any]]] = {}
        stub = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *args: Any) -> None:  # keep test output quiet
                pass

            def _handle(self) -> None:
                length = int(self.headers.get("Content-Length") or 0)
                body = self.rfile.read(length) if length else b""
                stub.requests.append(
                    {
                        "method": self.command,
                        "path": self.path,
                        "headers": {k.lower(): v for k, v in self.headers.items()},
                        "body": body,
                    }
                )
                route = urllib.parse.urlsplit(self.path).path
                queue = stub._responses.get((self.command, route)) or []
                if not queue:
                    status, headers, payload = 599, {}, {"message": f"no stub for {self.command} {route}"}
                else:
                    status, headers, payload = queue.pop(0) if len(queue) > 1 else queue[0]
                raw = b"" if payload is None else json.dumps(payload).encode("utf-8")
                self.send_response(status)
                for key, value in headers.items():
                    self.send_header(key, value)
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

            do_GET = do_POST = do_PATCH = do_DELETE = _handle

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        self._thread = threading.Thread(
            target=self.server.serve_forever, kwargs={"poll_interval": 0.005}, daemon=True
        )
        self._thread.start()

    def respond(
        self,
        method: str,
        path: str,
        *responses: tuple[int, Any] | tuple[int, Any, dict[str, str]],
    ) -> None:
        """Queues responses for `method path`, in order; the last one repeats."""
        self._responses[(method, path)] = [
            (r[0], r[2] if len(r) > 2 else {}, r[1]) for r in responses  # type: ignore[misc]
        ]

    def calls(self, method: str | None = None) -> list[str]:
        return [
            f"{r['method']} {urllib.parse.urlsplit(r['path']).path}"
            for r in self.requests
            if method is None or r["method"] == method
        ]

    def close(self) -> None:
        self.server.shutdown()
        self.server.server_close()
        self._thread.join(timeout=1.0)


class StubGitHubTestCase(TempDirTestCase):
    def setUp(self) -> None:
        super().setUp()
        self.github = StubGitHub()
        self.addCleanup(self.github.close)
        sleeper = mock.patch.object(sync.time, "sleep")
        self.sleep = sleeper.start()
        self.addCleanup(sleeper.stop)
        self.client = sync.GitHubClient(token="tok", api_base=self.github.url)


class GitHubClientTests(StubGitHubTestCase):
    def test_sends_the_token_and_api_headers(self) -> None:
        self.github.respond("GET", f"/repos/{REPO}/releases", (200, []))
        self.client.list_releases(REPO)
        headers = self.github.requests[0]["headers"]
        self.assertEqual(headers["authorization"], "Bearer tok")
        self.assertEqual(headers["accept"], "application/vnd.github+json")
        self.assertEqual(headers["x-github-api-version"], "2022-11-28")

    def test_sends_no_authorization_without_a_token(self) -> None:
        self.github.respond("GET", f"/repos/{REPO}/releases", (200, []))
        sync.GitHubClient(token=None, api_base=self.github.url).list_releases(REPO)
        self.assertNotIn("authorization", self.github.requests[0]["headers"])

    def test_list_releases_follows_next_links(self) -> None:
        next_page = f"{self.github.url}/repos/{REPO}/releases/page2"
        self.github.respond(
            "GET",
            f"/repos/{REPO}/releases",
            (200, [{"id": 1}], {"Link": f'<{next_page}>; rel="next", <{next_page}>; rel="last"'}),
        )
        self.github.respond("GET", f"/repos/{REPO}/releases/page2", (200, [{"id": 2}]))
        self.assertEqual([r["id"] for r in self.client.list_releases(REPO)], [1, 2])
        self.assertEqual(self.github.requests[0]["path"], f"/repos/{REPO}/releases?per_page=100")

    def test_retries_transient_errors_honouring_retry_after(self) -> None:
        self.github.respond(
            "GET",
            f"/repos/{REPO}/releases",
            (503, {"message": "busy"}, {"Retry-After": "7"}),
            (200, [{"id": 3}]),
        )
        with redirect_stderr(io.StringIO()):
            releases = self.client.list_releases(REPO)
        self.assertEqual(releases, [{"id": 3}])
        self.sleep.assert_called_once_with(7.0)

    def test_gives_up_after_the_last_retry(self) -> None:
        self.github.respond("GET", f"/repos/{REPO}/releases", (502, {"message": "bad gateway"}))
        with redirect_stderr(io.StringIO()), self.assertRaises(sync.GitHubApiError) as raised:
            self.client.list_releases(REPO)
        self.assertEqual(raised.exception.status, 502)
        self.assertEqual(len(self.github.requests), sync.MAX_RETRIES)
        self.assertEqual(self.sleep.call_count, sync.MAX_RETRIES - 1)

    def test_does_not_retry_other_errors(self) -> None:
        self.github.respond("GET", f"/repos/{REPO}/releases", (401, {"message": "Bad credentials"}))
        with self.assertRaises(sync.GitHubApiError) as raised:
            self.client.list_releases(REPO)
        self.assertEqual(raised.exception.status, 401)
        self.assertIn("Bad credentials", str(raised.exception))
        self.assertEqual(len(self.github.requests), 1)

    def test_a_missing_release_is_none_and_the_tag_is_url_encoded(self) -> None:
        self.github.respond("GET", f"/repos/{REPO}/releases/tags/v1.0.0%2Bbuild.1", (404, {}))
        self.assertIsNone(self.client.get_published_release_by_tag(REPO, "v1.0.0+build.1"))

    def test_network_errors_are_retried_then_reported(self) -> None:
        refused = mock.patch.object(
            sync.urllib.request, "urlopen", side_effect=urllib.error.URLError("Connection refused")
        )
        with refused as urlopen, redirect_stderr(io.StringIO()), self.assertRaises(RuntimeError) as raised:
            self.client.list_releases(REPO)
        self.assertIn("Network error", str(raised.exception))
        self.assertIn("Connection refused", str(raised.exception))
        self.assertEqual(urlopen.call_count, sync.MAX_RETRIES)
        self.assertEqual(self.sleep.call_count, sync.MAX_RETRIES - 1)

    def test_upload_replaces_a_stale_asset_left_by_an_earlier_upload(self) -> None:
        asset = self.tmp / "latest.json"
        asset.write_text("{}", encoding="utf-8")
        release = {"id": 7, "upload_url": f"{self.github.url}/uploads/7/assets{{?name,label}}"}
        self.github.respond(
            "POST",
            "/uploads/7/assets",
            (422, {"errors": [{"code": "already_exists"}]}),
            (201, {"id": 50, "name": "latest.json"}),
        )
        self.github.respond(
            "GET",
            f"/repos/{REPO}/releases/7/assets",
            (200, [{"id": 41, "name": "latest.json"}, {"id": 42, "name": "other.dmg"}]),
        )
        self.github.respond("DELETE", f"/repos/{REPO}/releases/assets/41", (204, None))

        with redirect_stderr(io.StringIO()):
            uploaded = self.client.upload_asset(REPO, release, asset)

        self.assertEqual(uploaded["id"], 50)
        self.assertEqual(self.github.calls("DELETE"), [f"DELETE /repos/{REPO}/releases/assets/41"])
        upload = self.github.requests[-1]
        self.assertEqual(upload["path"], "/uploads/7/assets?name=latest.json")
        self.assertEqual(upload["headers"]["content-type"], "application/json")
        self.assertEqual(upload["body"], b"{}")

    def test_upload_needs_an_upload_url(self) -> None:
        asset = self.tmp / "a.dmg"
        asset.write_bytes(b"x")
        with self.assertRaises(RuntimeError):
            self.client.upload_asset(REPO, {"id": 1}, asset)


class HelperTests(TempDirTestCase):
    def test_prerelease_tags(self) -> None:
        self.assertTrue(sync.is_prerelease_tag("v1.2.3-rc.1"))
        self.assertFalse(sync.is_prerelease_tag("v1.2.3"))
        self.assertFalse(sync.is_prerelease_tag("1.2.3-rc.1"))

    def test_required_assets_name_the_tag_and_the_version(self) -> None:
        self.assertEqual(
            sync.expected_required_assets("v1.2.3", "1.2.3"),
            {
                "Bruk-v1.2.3-macos-arm64.dmg",
                "Bruk-v1.2.3-macos-arm64.dmg.sha256",
                "Bruk-1.2.3-macos-aarch64.tar.gz",
                "Bruk-1.2.3-macos-aarch64.tar.gz.sha256",
                "latest.json",
                "latest.json.sig",
            },
        )

    def test_only_a_stable_release_newer_than_every_published_one_becomes_latest(self) -> None:
        releases = [
            {"id": 1, "draft": False, "prerelease": False, "tag_name": "v1.2.0"},
            {"id": 2, "draft": False, "prerelease": True, "tag_name": "v3.0.0-rc.1"},
            {"id": 3, "draft": True, "prerelease": False, "tag_name": "v2.5.0"},
            {"id": 4, "draft": False, "prerelease": False, "tag_name": "nightly"},
        ]
        self.assertEqual(sync.make_latest(releases, "v1.10.0"), "true")
        self.assertEqual(sync.make_latest(releases, "v1.2.0"), "true")
        self.assertEqual(sync.make_latest(releases, "v1.1.9"), "false")
        self.assertEqual(sync.make_latest(releases, "v3.0.0-rc.2"), "false")
        self.assertEqual(sync.make_latest([], "v0.1.0"), "true")
        self.assertEqual(sync.make_latest([], "v0.1.0-rc.1"), "false")

    def test_rolling_draft_is_the_newest_draft_of_the_same_kind(self) -> None:
        releases = [
            {"id": 5, "draft": True, "prerelease": False, "tag_name": "v1.0.0"},
            {"id": 9, "draft": True, "prerelease": False, "tag_name": "v1.1.0"},
            {"id": 12, "draft": True, "prerelease": True, "tag_name": "v2.0.0-rc.1"},
            {"id": 13, "draft": False, "prerelease": False, "tag_name": "v1.2.0"},
            {"id": 14, "draft": True, "prerelease": False, "tag_name": "nightly"},
        ]
        with redirect_stderr(io.StringIO()) as stderr:
            self.assertEqual(sync.find_rolling_draft(releases, prerelease=False)["id"], 9)
        self.assertIn("::warning::Found 2 matching draft releases", stderr.getvalue())
        self.assertEqual(sync.find_rolling_draft(releases, prerelease=True)["id"], 12)
        self.assertIsNone(sync.find_rolling_draft(releases[3:], prerelease=False))

    def test_retry_delay_is_retry_after_clamped_or_exponential(self) -> None:
        self.assertEqual(sync._retry_delay({"Retry-After": "0"}, 1), 1.0)
        self.assertEqual(sync._retry_delay({"Retry-After": "600"}, 1), 60.0)
        self.assertEqual(sync._retry_delay({"Retry-After": "soon"}, 2), 4.0)
        self.assertEqual(sync._retry_delay(None, 3), 8.0)

    def test_asset_content_types(self) -> None:
        self.assertEqual(sync._asset_content_type("latest.json"), "application/json")
        self.assertEqual(sync._asset_content_type("a.dmg.sha256"), "text/plain; charset=utf-8")
        self.assertEqual(sync._asset_content_type("a.tar.gz"), "application/octet-stream")

    def test_notes_are_read_only_when_they_say_something(self) -> None:
        notes = self.tmp / "notes.md"
        self.assertEqual(sync._read_notes(None), "")
        self.assertEqual(sync._read_notes(str(notes)), "")
        notes.write_text("  \n", encoding="utf-8")
        self.assertEqual(sync._read_notes(str(notes)), "")
        notes.write_text("## Fixes\n", encoding="utf-8")
        self.assertEqual(sync._read_notes(str(notes)), "## Fixes\n")

    def test_github_output_is_appended(self) -> None:
        output = self.tmp / "out"
        output.write_text("earlier=1\n", encoding="utf-8")
        sync.write_github_output(str(output), {"a": "b", "c": "d"})
        sync.write_github_output(None, {"ignored": "yes"})
        self.assertEqual(read_github_output(output), {"earlier": "1", "a": "b", "c": "d"})


# --- Deciding whether the rolling draft is stale --------------------------------------------


class DraftStalenessTests(TempDirTestCase):
    """Runs against a real repository:

    c0 -- c1 (tag v0.1.0) -- c2 (Version-Bump: Minor) -- c3 (HEAD)
    """

    TAG = "v0.2.0"
    VERSION = "0.2.0"

    def setUp(self) -> None:
        super().setUp()
        self.repo = GitRepo(self.tmp / "repo")
        self.c0 = self.repo.commit("c0")
        self.c1 = self.repo.commit("c1")
        self.repo.tag("v0.1.0")
        self.c2 = self.repo.commit("c2\n\nVersion-Bump: Minor\nChangelog: Something new.")
        self.c3 = self.repo.commit("c3")

    def draft(self, **overrides: Any) -> dict[str, Any]:
        draft = {
            "id": 10,
            "draft": True,
            "prerelease": False,
            "tag_name": self.TAG,
            "target_commitish": self.c2,
            "assets": [
                {"name": name, "state": "uploaded"}
                for name in sync.expected_required_assets(self.TAG, self.VERSION)
            ],
        }
        draft.update(overrides)
        return draft

    def evaluate(self, releases: list[dict[str, Any]]) -> tuple[bool, str]:
        return sync.evaluate_draft_staleness(
            releases,
            expected_tag=self.TAG,
            expected_version=self.VERSION,
            head="HEAD",
            cwd=str(self.repo.path),
        )

    def assert_stale(self, releases: list[dict[str, Any]], reason: str) -> None:
        needs_update, why = self.evaluate(releases)
        self.assertTrue(needs_update, why)
        self.assertIn(reason, why)

    def test_a_draft_with_every_bump_and_asset_is_left_alone(self) -> None:
        needs_update, why = self.evaluate([self.draft()])
        self.assertFalse(needs_update, why)
        self.assertIn("skipping", why)

    def test_extra_assets_that_are_not_versioned_do_not_matter(self) -> None:
        draft = self.draft()
        draft["assets"].append({"name": "notes.txt", "state": "uploaded"})
        self.assertFalse(self.evaluate([draft])[0])

    def test_no_draft_means_one_is_created(self) -> None:
        self.assert_stale([], "No draft release exists yet")

    def test_a_draft_for_another_tag_moves(self) -> None:
        self.assert_stale([self.draft(tag_name="v0.1.1")], "will move from v0.1.1 to v0.2.0")

    def test_a_missing_or_half_uploaded_asset_rebuilds(self) -> None:
        draft = self.draft()
        draft["assets"] = [a for a in draft["assets"] if a["name"] != "latest.json"]
        self.assert_stale([draft], "missing required asset(s) (latest.json)")

        draft = self.draft()
        for asset in draft["assets"]:
            if asset["name"] == "latest.json":
                asset["state"] = "starter"
        self.assert_stale([draft], "missing required asset(s) (latest.json)")

    def test_a_draft_whose_manifest_is_unsigned_rebuilds(self) -> None:
        draft = self.draft()
        draft["assets"] = [a for a in draft["assets"] if a["name"] != "latest.json.sig"]
        self.assert_stale([draft], "missing required asset(s) (latest.json.sig)")

    def test_an_asset_from_an_older_version_rebuilds(self) -> None:
        draft = self.draft()
        draft["assets"].append({"name": "Bruk-v0.1.9-macos-arm64.dmg", "state": "uploaded"})
        self.assert_stale([draft], "stale versioned asset(s) (Bruk-v0.1.9-macos-arm64.dmg)")

    def test_a_target_that_is_not_a_commit_sha_rebuilds(self) -> None:
        self.assert_stale([self.draft(target_commitish="main")], "is not a pinned commit SHA")

    def test_a_target_that_is_not_in_head_rebuilds(self) -> None:
        self.assert_stale([self.draft(target_commitish="a" * 40)], "is not an ancestor of HEAD")
        self.repo.git("checkout", "-q", "-b", "side", self.c1)
        self.repo.commit("side")
        self.assert_stale([self.draft(target_commitish=self.c2)], "is not an ancestor of HEAD")

    def test_a_target_before_the_latest_tag_rebuilds(self) -> None:
        self.assert_stale([self.draft(target_commitish=self.c0)], "predates latest tag v0.1.0")

    def test_a_prerelease_after_the_latest_stable_tag_is_not_the_latest_tag(self) -> None:
        self.repo.tag("v0.2.0-rc.1", self.c3)
        self.assertEqual(sync.git_prev_tag("HEAD", cwd=str(self.repo.path)), "v0.1.0")
        needs_update, why = self.evaluate([self.draft()])
        self.assertFalse(needs_update, why)

    def test_a_version_bump_after_the_target_updates_the_draft(self) -> None:
        self.assert_stale([self.draft(target_commitish=self.c1)], "New Version-Bump commit(s)")


# --- Creating, updating and publishing releases ---------------------------------------------


class FakeClient:
    """Stands in for GitHubClient with releases kept in memory; records every call."""

    def __init__(self, releases: list[dict[str, Any]] | None = None) -> None:
        self.releases = {r["id"]: r for r in (releases or [])}
        self.calls: list[tuple[Any, ...]] = []
        self._next_id = 100

    def get_published_release_by_tag(self, repo: str, tag: str) -> dict[str, Any] | None:
        self.calls.append(("get_by_tag", tag))
        for release in self.releases.values():
            if release.get("tag_name") == tag and not release.get("draft"):
                return release
        return None

    def list_releases(self, repo: str) -> list[dict[str, Any]]:
        self.calls.append(("list_releases",))
        return list(self.releases.values())

    def list_release_assets(self, repo: str, release_id: int) -> list[dict[str, Any]]:
        return list(self.releases[release_id].get("assets", []))

    def delete_asset(self, repo: str, asset_id: int) -> None:
        self.calls.append(("delete_asset", asset_id))

    def create_release(self, repo: str, payload: dict[str, Any]) -> dict[str, Any]:
        self.calls.append(("create", payload))
        self._next_id += 1
        release = {"id": self._next_id, "assets": [], **payload}
        self.releases[release["id"]] = release
        return release

    def update_release(self, repo: str, release_id: int, payload: dict[str, Any]) -> dict[str, Any]:
        self.calls.append(("update", release_id, payload))
        self.releases[release_id].update(payload)
        return self.releases[release_id]

    def upload_asset(self, repo: str, release: dict[str, Any], asset_path: Path) -> dict[str, Any]:
        self.calls.append(("upload", int(release["id"]), asset_path.name))
        return {"name": asset_path.name}

    def kinds(self) -> list[str]:
        return [call[0] for call in self.calls]


SHA = "0123456789abcdef0123456789abcdef01234567"


class SyncReleaseTests(TempDirTestCase):
    def setUp(self) -> None:
        super().setUp()
        self.assets = []
        for name in ("Bruk-v1.2.0-macos-arm64.dmg", "latest.json"):
            path = self.tmp / name
            path.write_bytes(b"data")
            self.assets.append(path)

    def sync_release(self, client: FakeClient, mode: str, tag: str = "v1.2.0", notes: str = "") -> dict:
        with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
            return sync.sync_release(
                client,
                repo=REPO,
                tag=tag,
                target_sha=SHA,
                mode=mode,
                notes=notes,
                asset_paths=self.assets,
            )

    def test_a_missing_asset_stops_before_any_api_call(self) -> None:
        client = FakeClient()
        self.assets.append(self.tmp / "missing.tar.gz")
        with self.assertRaises(FileNotFoundError):
            self.sync_release(client, "draft")
        self.assertEqual(client.calls, [])

    def test_an_unknown_mode_is_refused(self) -> None:
        client = FakeClient()
        with self.assertRaises(ValueError):
            self.sync_release(client, "publish")
        self.assertEqual(client.calls, [])

    def test_draft_creates_a_draft_with_generated_notes(self) -> None:
        client = FakeClient()
        release = self.sync_release(client, "draft")
        self.assertEqual(
            client.calls[1],
            (
                "create",
                {
                    "tag_name": "v1.2.0",
                    "target_commitish": SHA,
                    "name": "v1.2.0",
                    "draft": True,
                    "prerelease": False,
                    "generate_release_notes": True,
                },
            ),
        )
        self.assertEqual(client.kinds(), ["list_releases", "create", "upload", "upload"])
        self.assertTrue(release["draft"])

    def test_draft_uses_curated_notes_when_there_are_some(self) -> None:
        client = FakeClient()
        self.sync_release(client, "draft", notes="## Fixes\n")
        payload = client.calls[1][1]
        self.assertEqual(payload["body"], "## Fixes\n")
        self.assertNotIn("generate_release_notes", payload)

    def test_draft_moves_the_existing_draft_and_replaces_its_assets(self) -> None:
        client = FakeClient(
            [
                {
                    "id": 1,
                    "draft": True,
                    "prerelease": False,
                    "tag_name": "v1.1.0",
                    "target_commitish": "f" * 40,
                    "assets": [{"id": 11, "name": "Bruk-v1.1.0-macos-arm64.dmg"}, {"id": 12, "name": "latest.json"}],
                },
                {"id": 2, "draft": True, "prerelease": True, "tag_name": "v2.0.0-rc.1", "assets": [{"id": 21}]},
                {"id": 3, "draft": False, "prerelease": False, "tag_name": "v1.0.0", "assets": [{"id": 31}]},
            ]
        )
        self.sync_release(client, "draft")
        self.assertEqual(
            client.calls[1],
            (
                "update",
                1,
                {"tag_name": "v1.2.0", "target_commitish": SHA, "name": "v1.2.0", "draft": True, "prerelease": False},
            ),
        )
        self.assertEqual(
            client.calls[2:],
            [
                ("delete_asset", 11),
                ("delete_asset", 12),
                ("upload", 1, "Bruk-v1.2.0-macos-arm64.dmg"),
                ("upload", 1, "latest.json"),
            ],
        )
        self.assertNotIn("create", client.kinds())

    def test_a_prerelease_tag_uses_the_prerelease_draft(self) -> None:
        client = FakeClient(
            [
                {"id": 1, "draft": True, "prerelease": False, "tag_name": "v1.1.0", "assets": []},
                {"id": 2, "draft": True, "prerelease": True, "tag_name": "v2.0.0-rc.1", "assets": []},
            ]
        )
        self.sync_release(client, "draft", tag="v2.0.0-rc.2")
        self.assertEqual(client.calls[1][:2], ("update", 2))
        self.assertIs(client.calls[1][2]["prerelease"], True)

    def test_publish_rolling_publishes_after_the_assets_are_up(self) -> None:
        client = FakeClient()
        release = self.sync_release(client, "publish-rolling")
        self.assertEqual(client.kinds(), ["list_releases", "create", "upload", "upload", "update"])
        self.assertEqual(client.calls[-1][2], {"draft": False, "make_latest": "true"})
        self.assertFalse(release["draft"])

    def test_publish_rolling_never_makes_a_prerelease_latest(self) -> None:
        client = FakeClient()
        self.sync_release(client, "publish-rolling", tag="v1.3.0-rc.1")
        self.assertEqual(client.calls[-1][2], {"draft": False, "make_latest": "false"})

    def test_draft_makes_nothing_latest(self) -> None:
        client = FakeClient()
        self.sync_release(client, "draft")
        self.assertFalse(any("make_latest" in call[-1] for call in client.calls if call[0] in ("create", "update")))

    def test_publish_tag_adds_assets_to_a_published_release(self) -> None:
        client = FakeClient(
            [
                {
                    "id": 4,
                    "draft": False,
                    "tag_name": "v1.2.0",
                    "assets": [{"id": 41, "name": "latest.json"}, {"id": 42, "name": "keep.txt"}],
                }
            ]
        )
        self.sync_release(client, "publish-tag")
        self.assertEqual(
            client.calls[1:],
            [
                ("delete_asset", 41),
                ("upload", 4, "Bruk-v1.2.0-macos-arm64.dmg"),
                ("upload", 4, "latest.json"),
            ],
        )

    def test_publish_tag_publishes_the_matching_draft_keeping_its_notes(self) -> None:
        client = FakeClient(
            [
                {"id": 5, "draft": True, "tag_name": "v1.2.0", "body": "Curated", "assets": [{"id": 51}]},
                {"id": 6, "draft": True, "tag_name": "v1.2.0", "body": "", "assets": [{"id": 61}]},
            ]
        )
        self.sync_release(client, "publish-tag", notes="Generated")
        self.assertEqual(
            client.calls[2:],
            [
                ("delete_asset", 61),
                ("upload", 6, "Bruk-v1.2.0-macos-arm64.dmg"),
                ("upload", 6, "latest.json"),
                ("update", 6, {"draft": False, "prerelease": False, "make_latest": "true", "body": "Generated"}),
            ],
        )

        client = FakeClient([{"id": 5, "draft": True, "tag_name": "v1.2.0", "body": "Curated", "assets": []}])
        self.sync_release(client, "publish-tag", notes="Generated")
        self.assertEqual(
            client.calls[-1], ("update", 5, {"draft": False, "prerelease": False, "make_latest": "true"})
        )

    def test_publish_tag_does_not_make_an_older_release_latest(self) -> None:
        newer = {"id": 3, "draft": False, "prerelease": False, "tag_name": "v1.3.0", "assets": []}
        client = FakeClient([newer, {"id": 5, "draft": True, "tag_name": "v1.2.0", "body": "", "assets": []}])
        self.sync_release(client, "publish-tag")
        self.assertEqual(
            client.calls[-1], ("update", 5, {"draft": False, "prerelease": False, "make_latest": "false"})
        )

        client = FakeClient([newer])
        self.sync_release(client, "publish-tag")
        self.assertEqual(client.calls[-1][2], {"draft": False, "make_latest": "false"})

    def test_publish_tag_attaches_assets_to_a_new_draft_before_publishing(self) -> None:
        client = FakeClient()
        self.sync_release(client, "publish-tag")
        self.assertEqual(client.kinds(), ["get_by_tag", "list_releases", "create", "upload", "upload", "update"])
        self.assertEqual(client.calls[2][1]["target_commitish"], SHA)
        self.assertIs(client.calls[2][1]["draft"], True)
        self.assertEqual(client.calls[-1][2], {"draft": False, "make_latest": "true"})


# --- The command line -----------------------------------------------------------------------


class CommandLineTests(StubGitHubTestCase):
    def run_main(self, *argv: str, token: str | None = "tok") -> tuple[int, str, str]:
        env = {"GITHUB_API_URL": self.github.url}
        if token is not None:
            env["GH_TOKEN"] = token
        stdout, stderr = io.StringIO(), io.StringIO()
        with mock.patch.dict(os.environ, env), redirect_stdout(stdout), redirect_stderr(stderr):
            if token is None:
                os.environ.pop("GH_TOKEN", None)
            code = sync.main(list(argv))
        return code, stdout.getvalue(), stderr.getvalue()

    def output_file(self) -> Path:
        path = self.tmp / "github_output"
        path.write_text("", encoding="utf-8")
        return path

    def test_check_tag_skips_a_tag_whose_release_has_assets(self) -> None:
        self.github.respond(
            "GET",
            f"/repos/{REPO}/releases/tags/v1.2.0",
            (200, {"id": 1, "draft": False, "assets": [{"id": 2}]}),
        )
        output = self.output_file()
        code, stdout, _ = self.run_main("check-tag", "--repo", REPO, "--tag", "v1.2.0", "--github-output", str(output))
        self.assertEqual(code, 0)
        self.assertIn("skipping duplicate release", stdout)
        self.assertEqual(read_github_output(output), {"should_release": "false"})

    def test_check_tag_releases_a_new_tag_or_one_with_only_a_draft(self) -> None:
        for response in ((404, {}), (200, {"id": 1, "draft": True, "assets": [{"id": 2}]})):
            with self.subTest(response=response):
                self.github.respond("GET", f"/repos/{REPO}/releases/tags/v1.2.0", response)
                output = self.output_file()
                code, _, _ = self.run_main(
                    "check-tag", "--repo", REPO, "--tag", "v1.2.0", "--github-output", str(output)
                )
                self.assertEqual(code, 0)
                self.assertEqual(
                    read_github_output(output),
                    {"should_release": "true", "release_mode": "publish-tag"},
                )

    def test_check_draft_without_a_token_builds_the_draft(self) -> None:
        output = self.output_file()
        code, stdout, _ = self.run_main(
            "check-draft",
            "--repo",
            REPO,
            "--expected-tag",
            "v1.2.0",
            "--expected-version",
            "1.2.0",
            "--github-output",
            str(output),
            token=None,
        )
        self.assertEqual(code, 0)
        self.assertIn("GH_TOKEN is not set", stdout)
        self.assertEqual(read_github_output(output), {"needs_update": "true"})
        self.assertEqual(self.github.requests, [])

    def test_check_draft_reads_the_releases_and_the_repository(self) -> None:
        repo = GitRepo(self.tmp / "repo")
        target = repo.commit("only")
        assets = [{"name": n} for n in sync.expected_required_assets("v0.0.1", "0.0.1")]
        self.github.respond(
            "GET",
            f"/repos/{REPO}/releases",
            (200, [{"id": 1, "draft": True, "prerelease": False, "tag_name": "v0.0.1", "target_commitish": target, "assets": assets}]),
        )
        output = self.output_file()
        code, stdout, _ = self.run_main(
            "check-draft",
            "--repo",
            REPO,
            "--expected-tag",
            "v0.0.1",
            "--expected-version",
            "0.0.1",
            "--repo-dir",
            str(repo.path),
            "--github-output",
            str(output),
        )
        self.assertEqual(code, 0, stdout)
        self.assertEqual(read_github_output(output), {"needs_update": "false"})

    def test_sync_needs_a_token(self) -> None:
        code, _, stderr = self.run_main(
            "sync", "--repo", REPO, "--tag", "v1.2.0", "--target", SHA, "--mode", "draft", token=None
        )
        self.assertEqual(code, 1)
        self.assertIn("GH_TOKEN (RELEASE_TOKEN) is required", stderr)
        self.assertEqual(self.github.requests, [])

    def test_sync_refuses_an_unknown_mode(self) -> None:
        with self.assertRaises(SystemExit) as raised:
            self.run_main("sync", "--repo", REPO, "--tag", "v1.2.0", "--target", SHA, "--mode", "publish")
        self.assertEqual(raised.exception.code, 2)


if __name__ == "__main__":
    unittest.main()
