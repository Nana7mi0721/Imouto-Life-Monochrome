#!/usr/bin/env python3
"""Regression tests for GitHub Actions iOS engine-only IPA acquisition."""

from __future__ import annotations

import hashlib
import json
import os
import sys
import tempfile
import unittest
import urllib.request
import zipfile
from pathlib import Path
from unittest import mock

PACKAGE_DIR = Path(__file__).resolve().parent
REPO_ROOT = PACKAGE_DIR.parents[1]
sys.path.insert(0, str(PACKAGE_DIR))

import ios_actions  # noqa: E402


TEMPLATE_FILES = (
    "godot_apple_embedded.xcodeproj/project.pbxproj",
    "godot_apple_embedded/export_options.plist",
    "libgodot.ios.release.xcframework/Info.plist",
    "libgodot.ios.release.xcframework/ios-arm64/libgodot.a",
)


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def make_zip(path: Path, entries: dict[str, bytes]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(path, "w") as archive:
        for name, content in entries.items():
            archive.writestr(name, content)


class FakeGitHubClient:
    def __init__(
        self,
        responses: list[object] | None = None,
        downloads: dict[str, bytes] | None = None,
    ) -> None:
        self.responses = list(responses or [])
        self.downloads = dict(downloads or {})
        self.calls: list[tuple[str, str, object]] = []
        self.download_urls: list[str] = []
        self.auth = ios_actions.Auth("test", "Bearer test")
        self.repo = "org/repo"

    def request_json(
        self,
        method: str,
        path: str,
        payload: object | None = None,
        *,
        timeout: float = 30.0,
    ) -> object:
        self.calls.append((method, path, payload))
        if not self.responses:
            raise AssertionError(f"unexpected request: {method} {path}")
        if len(self.responses) == 1:
            return self.responses[0]
        return self.responses.pop(0)

    def download(self, url: str, destination: Path, **_: object) -> None:
        self.download_urls.append(url)
        if url not in self.downloads:
            raise AssertionError(f"unexpected download: {url}")
        destination = Path(destination)
        destination.parent.mkdir(parents=True, exist_ok=True)
        destination.write_bytes(self.downloads[url])


class IosActionsTests(unittest.TestCase):
    def setUp(self) -> None:
        scratch_root = REPO_ROOT / "work" / "out"
        scratch_root.mkdir(parents=True, exist_ok=True)
        self._temporary = tempfile.TemporaryDirectory(
            prefix="test-ios-actions-", dir=scratch_root
        )
        self.root = Path(self._temporary.name)

    def tearDown(self) -> None:
        self._temporary.cleanup()

    def make_engine_ipa(self, name: str = "engine.ipa") -> Path:
        path = self.root / name
        make_zip(
            path,
            {
                "Payload/Test.app/Info.plist": b"<plist/>",
                "Payload/Test.app/Test": b"\x7fELF",
            },
        )
        return path

    def make_full_ipa(self, name: str = "full.ipa") -> Path:
        path = self.root / name
        make_zip(
            path,
            {
                "Payload/Test.app/Info.plist": b"<plist/>",
                "Payload/Test.app/Data/BasicData/DataBase.dat": b"data",
            },
        )
        return path

    def make_template_zip(self, name: str = "ios.zip") -> Path:
        path = self.root / name
        make_zip(path, {entry: b"x" for entry in TEMPLATE_FILES})
        return path

    def test_parse_repo_slug(self) -> None:
        self.assertEqual(
            ios_actions.parse_repo_slug("https://github.com/Owner/Repo.git"),
            "Owner/Repo",
        )
        self.assertEqual(
            ios_actions.parse_repo_slug("git@github.com:Owner/Repo.git"),
            "Owner/Repo",
        )
        self.assertEqual(
            ios_actions.parse_repo_slug("ssh://git@github.com/Owner/Repo.git"),
            "Owner/Repo",
        )
        self.assertEqual(
            ios_actions.parse_repo_slug("https://token@github.com/Owner/Repo"),
            "Owner/Repo",
        )
        with self.assertRaises(ios_actions.IosActionsError):
            ios_actions.parse_repo_slug("https://gitlab.com/owner/repo")
        with mock.patch.dict(os.environ, {"GITHUB_REPOSITORY": "EnvOwner/EnvRepo"}):
            self.assertEqual(ios_actions.parse_repo_slug(), "EnvOwner/EnvRepo")

    def test_validate_version(self) -> None:
        for value in ("0.1.4", "1.2.3-rc.1", "1.2.3+build.5", "7"):
            self.assertEqual(ios_actions.validate_version(value), value)
        for value in ("", "..", "0.1..4", "../0.1.4", "-1.0", "1 0", "1.0/2"):
            with self.assertRaises(ios_actions.IosActionsError):
                ios_actions.validate_version(value)

    def test_safe_zip_parts_rejects_escapes(self) -> None:
        self.assertEqual(
            ios_actions._safe_zip_parts("Payload/Test.app/Info.plist"),
            ("Payload", "Test.app", "Info.plist"),
        )
        self.assertEqual(ios_actions._safe_zip_parts("dir/"), ("dir",))
        for name in (
            "",
            "../escape.txt",
            "a/../../escape.txt",
            "/abs/path",
            "C:/drive/path",
            "dir\\file",
            ".",
        ):
            with self.assertRaises(ios_actions.IosActionsError):
                ios_actions._safe_zip_parts(name)

    def test_extract_zip_safely_roundtrip_and_rejections(self) -> None:
        good = self.root / "good.zip"
        make_zip(
            good,
            {
                "dir/one.txt": b"one",
                "dir/nested/two.txt": b"two",
            },
        )
        destination = self.root / "extract-good"
        ios_actions.extract_zip_safely(good, destination)
        self.assertEqual((destination / "dir/one.txt").read_bytes(), b"one")
        self.assertEqual((destination / "dir/nested/two.txt").read_bytes(), b"two")

        traversal = self.root / "traversal.zip"
        make_zip(traversal, {"../escape.txt": b"bad"})
        with self.assertRaises(ios_actions.IosActionsError):
            ios_actions.extract_zip_safely(traversal, self.root / "extract-bad")
        self.assertFalse((self.root / "escape.txt").exists())
        self.assertFalse((self.root / "extract-bad").exists())

        symlink = self.root / "symlink.zip"
        with zipfile.ZipFile(symlink, "w") as archive:
            info = zipfile.ZipInfo("link")
            info.external_attr = (0o120777 << 16)
            archive.writestr(info, b"target")
        with self.assertRaises(ios_actions.IosActionsError):
            ios_actions.extract_zip_safely(symlink, self.root / "extract-link")

    def test_verify_file_digest(self) -> None:
        target = self.root / "artifact.bin"
        target.write_bytes(b"payload")
        expected = f"sha256:{sha256_bytes(b'payload')}"
        ios_actions.verify_file_digest(target, expected)
        with self.assertRaises(ios_actions.IosActionsError):
            ios_actions.verify_file_digest(target, "sha256:" + "0" * 64)
        with self.assertRaises(ios_actions.IosActionsError):
            ios_actions.verify_file_digest(target, "md5:deadbeef")

    def test_validate_engine_ipa_and_is_full_ipa(self) -> None:
        engine = self.make_engine_ipa()
        full = self.make_full_ipa()
        broken = self.root / "broken.ipa"
        broken.write_bytes(b"not-a-zip")

        ios_actions.validate_engine_ipa(engine, "0.1.4")
        self.assertFalse(ios_actions.is_full_ipa(engine))
        with self.assertRaises(ios_actions.IosActionsError):
            ios_actions.validate_engine_ipa(full, "0.1.4")
        self.assertTrue(ios_actions.is_full_ipa(full))
        with self.assertRaises(ios_actions.IosActionsError):
            ios_actions.validate_engine_ipa(broken, "0.1.4")
        self.assertFalse(ios_actions.is_full_ipa(broken))

    def test_validate_template_zip(self) -> None:
        good = self.make_template_zip()
        ios_actions.validate_template_zip(good)
        missing = self.root / "missing.zip"
        make_zip(missing, {entry: b"x" for entry in TEMPLATE_FILES[:-1]})
        with self.assertRaises(ios_actions.IosActionsError):
            ios_actions.validate_template_zip(missing)

    def build_artifact_fixtures(
        self, version: str = "0.1.4"
    ) -> tuple[dict[str, object], dict[str, bytes]]:
        engine_ipa = self.make_engine_ipa("source/ImoutoLife-0.1.4-ios-arm64-unsigned.ipa")
        engine_ipa_bytes = engine_ipa.read_bytes()
        engine_name = f"ImoutoLife-{version}-ios-arm64-unsigned"
        engine_sums = f"{sha256_bytes(engine_ipa_bytes)}  {engine_ipa.name}\n".encode()
        engine_zip = self.root / "downloads" / f"{engine_name}.zip"
        make_zip(
            engine_zip,
            {
                f"dist/ios/{version}/{engine_ipa.name}": engine_ipa_bytes,
                f"dist/ios/{version}/SHA256SUMS.txt": engine_sums,
            },
        )

        template_zip = self.make_template_zip("source/ios.zip")
        template_bytes = template_zip.read_bytes()
        template_name = f"ImoutoLife-{version}-ios-template-abcdef1234567890"
        template_artifact = self.root / "downloads" / f"{template_name}.zip"
        make_zip(
            template_artifact,
            {
                "ios.zip": template_bytes,
                "ios.zip.sha256": f"{sha256_bytes(template_bytes)}  ios.zip\n".encode(),
            },
        )

        engine_url = "https://example.invalid/engine-artifact.zip"
        template_url = "https://example.invalid/template-artifact.zip"
        artifacts: dict[str, object] = {
            "artifacts": [
                {
                    "id": 1,
                    "name": engine_name,
                    "expired": False,
                    "archive_download_url": engine_url,
                    "digest": f"sha256:{sha256_file(engine_zip)}",
                    "created_at": "2026-12-18T00:00:00Z",
                },
                {
                    "id": 2,
                    "name": template_name,
                    "expired": False,
                    "archive_download_url": template_url,
                    "digest": f"sha256:{sha256_file(template_artifact)}",
                    "created_at": "2026-12-18T00:00:01Z",
                },
            ]
        }
        downloads = {
            engine_url: engine_zip.read_bytes(),
            template_url: template_artifact.read_bytes(),
        }
        return artifacts, downloads

    def test_fetch_artifacts_saves_engine_and_template_and_cleans_temp(self) -> None:
        version = "0.1.4"
        artifacts, downloads = self.build_artifact_fixtures(version)
        client = FakeGitHubClient([artifacts], downloads)
        engine_out = (
            self.root
            / "ios-actions"
            / f"ImoutoLife-{version}-ios-arm64-unsigned-engine.ipa"
        )
        template_dir = self.root / "templates" / "ios"

        result = ios_actions.fetch_artifacts(
            client, "org/repo", 777, version, engine_out, template_dir
        )

        self.assertTrue(engine_out.is_file())
        self.assertFalse(ios_actions.is_full_ipa(engine_out))
        self.assertEqual(result["engine_ipa"], str(engine_out))
        template = result["template"]
        assert isinstance(template, dict)
        template_path = template_dir / "ios.zip"
        self.assertTrue(template_path.is_file())
        self.assertEqual(template_path.read_bytes(), (self.root / "source/ios.zip").read_bytes())
        sums_text = (template_dir / "ios.zip.sha256").read_text(encoding="utf-8")
        self.assertIn(sha256_file(template_path), sums_text)
        meta = json.loads(
            (template_dir / "ios.template.json").read_text(encoding="utf-8")
        )
        self.assertEqual(meta["template_hash"], "abcdef1234567890")
        self.assertEqual(meta["sha256"], sha256_file(template_path))
        leftovers = sorted(p.name for p in engine_out.parent.iterdir())
        self.assertEqual(leftovers, [engine_out.name])

    def test_fetch_artifacts_reuses_matching_local_template_cache(self) -> None:
        version = "0.1.4"
        artifacts, downloads = self.build_artifact_fixtures(version)
        engine_out = self.root / "ios-actions" / "engine.ipa"
        template_dir = self.root / "templates" / "ios"
        template_url = "https://example.invalid/template-artifact.zip"

        first = FakeGitHubClient([artifacts], downloads)
        first_result = ios_actions.fetch_artifacts(
            first, "org/repo", 777, version, engine_out, template_dir
        )
        first_template = first_result["template"]
        assert isinstance(first_template, dict)
        self.assertFalse(first_template["reused_local"])
        self.assertIn(template_url, first.download_urls)
        cached_bytes = (template_dir / "ios.zip").read_bytes()

        second = FakeGitHubClient([artifacts], downloads)
        second_result = ios_actions.fetch_artifacts(
            second, "org/repo", 778, version, engine_out, template_dir
        )
        second_template = second_result["template"]
        assert isinstance(second_template, dict)
        self.assertTrue(second_template["reused_local"])
        self.assertNotIn(template_url, second.download_urls)
        self.assertEqual((template_dir / "ios.zip").read_bytes(), cached_bytes)

        (template_dir / "ios.zip").write_bytes(b"corrupt")
        third = FakeGitHubClient([artifacts], downloads)
        third_result = ios_actions.fetch_artifacts(
            third, "org/repo", 779, version, engine_out, template_dir
        )
        third_template = third_result["template"]
        assert isinstance(third_template, dict)
        self.assertFalse(third_template["reused_local"])
        self.assertIn(template_url, third.download_urls)
        self.assertEqual((template_dir / "ios.zip").read_bytes(), cached_bytes)

        changed_artifacts, changed_downloads = self.build_artifact_fixtures(version)
        items = changed_artifacts["artifacts"]
        assert isinstance(items, list)
        items[1]["name"] = f"ImoutoLife-{version}-ios-template-fedcba9876543210"
        fourth = FakeGitHubClient([changed_artifacts], changed_downloads)
        fourth_result = ios_actions.fetch_artifacts(
            fourth, "org/repo", 780, version, engine_out, template_dir
        )
        fourth_template = fourth_result["template"]
        assert isinstance(fourth_template, dict)
        self.assertFalse(fourth_template["reused_local"])
        self.assertIn(template_url, fourth.download_urls)
        meta = json.loads(
            (template_dir / "ios.template.json").read_text(encoding="utf-8")
        )
        self.assertEqual(meta["template_hash"], "fedcba9876543210")

    def test_fetch_artifacts_rejects_missing_template_and_digest_mismatch(self) -> None:
        version = "0.1.4"
        artifacts, downloads = self.build_artifact_fixtures(version)
        assert isinstance(artifacts, dict)
        engine_only = {"artifacts": [artifacts["artifacts"][0]]}  # type: ignore[index]
        client = FakeGitHubClient([engine_only], downloads)
        with self.assertRaises(ios_actions.IosActionsError):
            ios_actions.fetch_artifacts(
                client,
                "org/repo",
                777,
                version,
                self.root / "ios-actions" / "engine.ipa",
                self.root / "templates" / "ios",
            )

        bad_artifacts, bad_downloads = self.build_artifact_fixtures(version)
        assert isinstance(bad_artifacts, dict)
        items = bad_artifacts["artifacts"]
        assert isinstance(items, list)
        items[0]["digest"] = "sha256:" + "0" * 64
        client = FakeGitHubClient([bad_artifacts], bad_downloads)
        with self.assertRaises(ios_actions.IosActionsError):
            ios_actions.fetch_artifacts(
                client,
                "org/repo",
                777,
                version,
                self.root / "ios-actions" / "engine-mismatch.ipa",
                self.root / "templates" / "ios",
            )

    def test_dispatch_and_find_run_matches_request_id(self) -> None:
        responses = [
            {"workflow_runs": [{"id": 1}]},
            {
                "workflow_runs": [
                    {"id": 1},
                    {
                        "id": 42,
                        "display_title": "iOS Unsigned IPA req-123",
                        "head_branch": "master",
                        "event": "workflow_dispatch",
                    },
                ]
            },
        ]
        client = FakeGitHubClient(responses)
        run = ios_actions.dispatch_and_find_run(
            client,
            "org/repo",
            "master",
            "0.1.4",
            "req-123",
            wait_seconds=5,
            poll_seconds=0.01,
        )
        self.assertEqual(run["id"], 42)
        post_calls = [call for call in client.calls if call[0] == "POST"]
        self.assertEqual(len(post_calls), 1)
        self.assertEqual(
            post_calls[0][1],
            "/repos/org/repo/actions/workflows/ios-unsigned.yml/dispatches",
        )
        self.assertEqual(
            post_calls[0][2],
            {
                "ref": "master",
                "inputs": {"version": "0.1.4", "request_id": "req-123"},
            },
        )

    def test_wait_for_run_success_failure_and_timeout(self) -> None:
        ok_run = {
            "status": "completed",
            "conclusion": "success",
            "path": ".github/workflows/ios-unsigned.yml",
            "run_number": 12,
            "html_url": "https://example.invalid/run/42",
        }
        client = FakeGitHubClient(
            [{"status": "queued", "path": ".github/workflows/ios-unsigned.yml"}, ok_run]
        )
        with mock.patch.object(ios_actions.time, "sleep"):
            run = ios_actions.wait_for_run(
                client, "org/repo", 42, timeout=60, poll_seconds=0.01
            )
        self.assertEqual(run["conclusion"], "success")

        failed_run = dict(ok_run, conclusion="failure")
        jobs = {
            "jobs": [
                {
                    "name": "Build unsigned arm64 IPA",
                    "steps": [
                        {"name": "Package unsigned IPA", "conclusion": "failure"}
                    ],
                }
            ]
        }
        failed_client = FakeGitHubClient([failed_run, jobs])
        with mock.patch.object(ios_actions.time, "sleep"):
            with self.assertRaises(ios_actions.IosActionsError) as ctx:
                ios_actions.wait_for_run(
                    failed_client, "org/repo", 42, timeout=60, poll_seconds=0.01
                )
        self.assertIn("Package unsigned IPA", str(ctx.exception))

        stuck = {"status": "in_progress", "path": ".github/workflows/ios-unsigned.yml"}
        timeout_client = FakeGitHubClient([stuck])
        with (
            mock.patch.object(ios_actions.time, "sleep"),
            mock.patch.object(
                ios_actions.time, "monotonic", side_effect=[0.0, 0.0, 999.0]
            ),
        ):
            with self.assertRaises(ios_actions.IosActionsError):
                ios_actions.wait_for_run(
                    timeout_client, "org/repo", 42, timeout=10, poll_seconds=0.01
                )

    def test_get_run_rejects_other_workflow(self) -> None:
        client = FakeGitHubClient(
            [{"status": "completed", "path": ".github/workflows/ci.yml"}]
        )
        with self.assertRaises(ios_actions.IosActionsError):
            ios_actions.get_run(client, "org/repo", 42)

    def test_fetch_end_to_end_with_run_id(self) -> None:
        version = "0.1.4"
        artifacts, downloads = self.build_artifact_fixtures(version)
        run = {
            "status": "completed",
            "conclusion": "success",
            "path": ".github/workflows/ios-unsigned.yml",
            "run_number": 12,
            "html_url": "https://example.invalid/run/777",
        }
        client = FakeGitHubClient([run, artifacts], downloads)
        engine_out = self.root / "ios-actions" / "engine.ipa"
        template_dir = self.root / "templates" / "ios"
        result = ios_actions.fetch(
            version=version,
            ref="master",
            repo="org/repo",
            engine_out=engine_out,
            template_dir=template_dir,
            run_id=777,
            timeout=60,
            poll_seconds=0.01,
            request_id="",
            dry_run=False,
            client=client,
        )
        self.assertEqual(result["run_id"], 777)
        self.assertEqual(result["run_url"], "https://example.invalid/run/777")
        self.assertTrue(engine_out.is_file())
        self.assertTrue((template_dir / "ios.zip").is_file())

    def test_fetch_rejects_non_positive_run_id(self) -> None:
        with self.assertRaises(ios_actions.IosActionsError):
            ios_actions.fetch(
                version="0.1.4",
                ref="master",
                repo="org/repo",
                engine_out=self.root / "ios-actions" / "engine.ipa",
                template_dir=self.root / "templates" / "ios",
                run_id=0,
                timeout=60,
                poll_seconds=0.01,
                request_id="",
                dry_run=False,
                client=FakeGitHubClient(),
            )

    def test_redirect_handler_only_strips_auth_cross_host(self) -> None:
        handler = ios_actions._AuthStrippingRedirectHandler()
        request = urllib.request.Request(
            "https://api.github.com/repos/org/repo/actions/artifacts/1/zip",
            headers={"Authorization": "Bearer secret"},
        )
        cross = handler.redirect_request(
            request,
            None,
            302,
            "Found",
            {},
            "https://pipelines.actions.githubusercontent.com/artifact",
        )
        assert cross is not None
        self.assertNotIn("Authorization", cross.headers)
        same = handler.redirect_request(
            request,
            None,
            302,
            "Found",
            {},
            "https://api.github.com/repos/org/repo/actions/runs/1",
        )
        assert same is not None
        self.assertEqual(same.get_header("Authorization"), "Bearer secret")

    def test_dry_run_does_not_resolve_client(self) -> None:
        with mock.patch.object(
            ios_actions, "resolve_client", side_effect=AssertionError("network used")
        ):
            rc = ios_actions.main(
                [
                    "--version",
                    "0.1.4",
                    "--repo",
                    "org/repo",
                    "--ref",
                    "master",
                    "--dry-run",
                ]
            )
        self.assertEqual(rc, 0)

    def test_workflow_matches_helper_contract(self) -> None:
        workflow = (REPO_ROOT / ".github/workflows/ios-unsigned.yml").read_text(
            encoding="utf-8"
        )
        self.assertIn("run-name:", workflow)
        self.assertIn("inputs.request_id", workflow)
        self.assertIn("request_id:", workflow)
        self.assertIn("version:", workflow)
        self.assertIn("actions/setup-python@v5", workflow)
        self.assertIn(
            "name: ImoutoLife-${{ steps.version.outputs.version }}-ios-arm64-unsigned",
            workflow,
        )
        self.assertIn(
            "ImoutoLife-${{ steps.version.outputs.version }}-ios-template-${{ steps.ios_template.outputs.hash }}",
            workflow,
        )
        self.assertIn('--version "${{ steps.version.outputs.version }}"', workflow)
        self.assertIn("bash tools/package-ios.sh", workflow)


if __name__ == "__main__":
    unittest.main()
