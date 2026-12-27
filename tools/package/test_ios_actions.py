#!/usr/bin/env python3
"""Regression tests for GitHub Actions iOS engine-only IPA acquisition."""

from __future__ import annotations

import contextlib
import hashlib
import http.server
import io
import json
import os
import socket
import sys
import tempfile
import threading
import unittest
import urllib.request
import zipfile
from pathlib import Path
from unittest import mock

PACKAGE_DIR = Path(__file__).resolve().parent
REPO_ROOT = PACKAGE_DIR.parents[1]
sys.path.insert(0, str(PACKAGE_DIR))

import ios_actions  # noqa: E402
import rayburst_downloader  # noqa: E402


TEMPLATE_FILES = (
    "godot_apple_embedded.xcodeproj/project.pbxproj",
    "godot_apple_embedded/export_options.plist",
    "libgodot.ios.release.xcframework/Info.plist",
    "libgodot.ios.release.xcframework/ios-arm64/libgodot.a",
)

RAYBURST_ENV_KEYS = (
    "LWSMF_NO_RAYBURST",
    "LWSMF_RAYBURST_SECRET",
    "RAYBURST_SECRET",
    "LWSMF_RAYBURST_RPC_SECRET",
    "RAYBURST_RPC_SECRET",
    "LWSMF_RAYBURST_PORT",
    "RAYBURST_PORT",
    "LWSMF_RAYBURST_RPC_PORT",
    "RAYBURST_RPC_PORT",
    "LWSMF_RAYBURST_DIR",
    "RAYBURST_DOWNLOAD_DIR",
)


def clean_rayburst_env(**overrides: str) -> dict[str, str]:
    env = {key: "" for key in RAYBURST_ENV_KEYS}
    env.update(overrides)
    return env


def unused_loopback_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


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


class FakeRayBurstServer:
    """Minimal loopback RayBurst Extension API + aria2 JSON-RPC double."""

    def __init__(self, secret: str, rpc_secret: str, download_dir: Path, content: bytes) -> None:
        self.secret = secret
        self.rpc_secret = rpc_secret
        self.download_dir = download_dir
        self.content = content
        self.add_payloads: list[dict[str, object]] = []
        self.rpc_methods: list[str] = []
        self.task_name = ""
        self.action = "added"
        self.httpd: http.server.ThreadingHTTPServer | None = None
        self.thread: threading.Thread | None = None
        self.port = 0

    def start(self) -> "FakeRayBurstServer":
        state = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *args: object) -> None:
                pass

            def _send_json(self, code: int, payload: object) -> None:
                raw = json.dumps(payload).encode("utf-8")
                self.send_response(code)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

            def _authorized(self) -> bool:
                return self.headers.get("Authorization") == f"Bearer {state.secret}"

            def do_GET(self) -> None:  # noqa: N802
                if not self._authorized():
                    self._send_json(401, {"error": "unauthorized"})
                    return
                if self.path == "/downloads/capabilities":
                    self._send_json(
                        200, {"product": "rayburst", "protocolVersion": "1.0"}
                    )
                    return
                if self.path == "/tasks":
                    if not state.task_name:
                        self._send_json(200, {"tasks": []})
                        return
                    target = state.download_dir / state.task_name
                    if not target.exists():
                        state.download_dir.mkdir(parents=True, exist_ok=True)
                        target.write_bytes(state.content)
                    self._send_json(
                        200,
                        {
                            "tasks": [
                                {
                                    "gid": "g1",
                                    "name": state.task_name,
                                    "status": "complete",
                                }
                            ]
                        },
                    )
                    return
                self._send_json(404, {"error": "not found"})

            def do_POST(self) -> None:  # noqa: N802
                length = int(self.headers.get("Content-Length") or "0")
                payload = json.loads(self.rfile.read(length).decode("utf-8") or "{}")
                if self.path == "/add":
                    if not self._authorized():
                        self._send_json(401, {"error": "unauthorized"})
                        return
                    state.add_payloads.append(payload)
                    action = state.action
                    if action == "added":
                        state.task_name = str(payload.get("filename") or "")
                        self._send_json(200, {"action": "added", "gid": "g1"})
                    else:
                        self._send_json(200, {"action": action, "gid": ""})
                    return
                if self.path == "/jsonrpc":
                    method = str(payload.get("method") or "")
                    params = list(payload.get("params") or [])
                    state.rpc_methods.append(method)
                    if params and isinstance(params[0], str) and params[0].startswith(
                        "token:"
                    ):
                        if params[0] != f"token:{state.rpc_secret}":
                            self._send_json(
                                200,
                                {
                                    "jsonrpc": "2.0",
                                    "id": payload.get("id"),
                                    "error": {"code": 1, "message": "unauthorized"},
                                },
                            )
                            return
                        params = params[1:]
                    if method == "aria2.getVersion":
                        result: object = {"version": "1.37.0"}
                    elif method == "aria2.addUri":
                        options = params[1]
                        assert isinstance(options, dict)
                        target = Path(str(options["dir"])) / str(options["out"])
                        target.parent.mkdir(parents=True, exist_ok=True)
                        target.write_bytes(state.content)
                        result = "rpc-g1"
                    elif method == "aria2.tellStatus":
                        result = {
                            "status": "complete",
                            "files": [],
                        }
                    else:
                        result = None
                    self._send_json(
                        200,
                        {
                            "jsonrpc": "2.0",
                            "id": payload.get("id"),
                            "result": result,
                        },
                    )
                    return
                self._send_json(404, {"error": "not found"})

        self.httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.port = int(self.httpd.server_address[1])
        self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)
        self.thread.start()
        return self

    def stop(self) -> None:
        if self.httpd is not None:
            self.httpd.shutdown()
            self.httpd.server_close()
            self.httpd = None
        if self.thread is not None:
            self.thread.join(timeout=5)
            self.thread = None


class StaticFileServer:
    def __init__(self, payload: bytes, *, redirect: bool = False) -> None:
        self.payload = payload
        self.redirect = redirect
        self.httpd: http.server.ThreadingHTTPServer | None = None
        self.thread: threading.Thread | None = None
        self.port = 0

    def start(self) -> "StaticFileServer":
        payload = self.payload
        redirect = self.redirect

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *args: object) -> None:
                pass

            def do_GET(self) -> None:  # noqa: N802
                if redirect and self.path == "/redirect":
                    self.send_response(302)
                    self.send_header("Location", "/artifact.zip")
                    self.end_headers()
                    return
                self.send_response(200)
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)

        self.httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.port = int(self.httpd.server_address[1])
        self.thread = threading.Thread(target=self.httpd.serve_forever, daemon=True)
        self.thread.start()
        return self

    def stop(self) -> None:
        if self.httpd is not None:
            self.httpd.shutdown()
            self.httpd.server_close()
            self.httpd = None
        if self.thread is not None:
            self.thread.join(timeout=5)
            self.thread = None


class IosActionsTests(unittest.TestCase):
    def setUp(self) -> None:
        scratch_root = REPO_ROOT / "work" / "out"
        scratch_root.mkdir(parents=True, exist_ok=True)
        self._temporary = tempfile.TemporaryDirectory(
            prefix="test-ios-actions-", dir=scratch_root
        )
        self.root = Path(self._temporary.name)
        app_patcher = mock.patch.object(
            rayburst_downloader, "_detect_rayburst_app_config", return_value={}
        )
        app_patcher.start()
        self.addCleanup(app_patcher.stop)
        dir_patcher = mock.patch.object(
            rayburst_downloader,
            "_detect_rayburst_default_dir",
            return_value=str(self.root / "empty-default-downloads"),
        )
        dir_patcher.start()
        self.addCleanup(dir_patcher.stop)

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

    def write_rayburst_config(
        self, repo_root: Path, payload: dict[str, object]
    ) -> Path:
        path = repo_root / "work/out/rayburst.json"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(payload), encoding="utf-8")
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
        with self.assertRaises(ios_actions.IosActionsError):
            ios_actions.verify_file_digest(target, None)
        with self.assertRaises(ios_actions.IosActionsError):
            ios_actions.verify_file_digest(target, "")
        with self.assertRaises(ios_actions.IosActionsError):
            ios_actions.verify_file_digest(target, "   ")
        ios_actions.verify_file_digest(target, None, allow_missing=True)
        ios_actions.verify_file_digest(target, "", allow_missing=True)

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

    def test_rayburst_config_file_env_cli_precedence_and_disable(self) -> None:
        repo = self.root / "repo-config"
        dl_file = self.root / "dl-file"
        dl_env = self.root / "dl-env"
        dl_cli = self.root / "dl-cli"
        self.write_rayburst_config(
            repo,
            {
                "enabled": True,
                "host": "localhost",
                "port": 31001,
                "secret": "file-secret",
                "rpc_port": 31002,
                "rpc_secret": "file-rpc",
                "download_dir": str(dl_file),
            },
        )
        with mock.patch.dict(os.environ, clean_rayburst_env(), clear=False):
            cfg = ios_actions.resolve_rayburst_config(repo)
            self.assertTrue(cfg.enabled)
            self.assertTrue(cfg.has_credentials)
            self.assertEqual(cfg.host, "localhost")
            self.assertEqual(cfg.port, 31001)
            self.assertEqual(cfg.secret, "file-secret")
            self.assertEqual(cfg.rpc_port, 31002)
            self.assertEqual(cfg.rpc_secret, "file-rpc")
            self.assertEqual(cfg.download_dir, str(dl_file))
            self.assertIn("work/out/rayburst.json", cfg.source)

            disabled = ios_actions.resolve_rayburst_config(repo, disable=True)
            self.assertFalse(disabled.enabled)
            self.assertFalse(disabled.has_credentials)
            self.assertEqual(disabled.source, "disabled")

        env = clean_rayburst_env(
            RAYBURST_SECRET="env-secret",
            RAYBURST_PORT="31011",
            RAYBURST_RPC_SECRET="env-rpc",
            RAYBURST_RPC_PORT="31012",
            RAYBURST_DOWNLOAD_DIR=str(dl_env),
        )
        with mock.patch.dict(os.environ, env, clear=False):
            from_env = ios_actions.resolve_rayburst_config(repo)
            self.assertEqual(from_env.secret, "env-secret")
            self.assertEqual(from_env.port, 31011)
            self.assertEqual(from_env.rpc_secret, "env-rpc")
            self.assertEqual(from_env.rpc_port, 31012)
            self.assertEqual(from_env.download_dir, str(dl_env))
            self.assertIn("env:RAYBURST_SECRET", from_env.source)

            from_cli = ios_actions.resolve_rayburst_config(
                repo,
                explicit_secret="cli-secret",
                explicit_port=31021,
                explicit_rpc_secret="cli-rpc",
                explicit_rpc_port=31022,
                explicit_dir=str(dl_cli),
            )
            self.assertEqual(from_cli.secret, "cli-secret")
            self.assertEqual(from_cli.port, 31021)
            self.assertEqual(from_cli.rpc_secret, "cli-rpc")
            self.assertEqual(from_cli.rpc_port, 31022)
            self.assertEqual(from_cli.download_dir, str(dl_cli))
            self.assertIn("cli", from_cli.source)

        with mock.patch.dict(
            os.environ, clean_rayburst_env(LWSMF_NO_RAYBURST="1"), clear=False
        ):
            env_disabled = ios_actions.resolve_rayburst_config(repo)
            self.assertFalse(env_disabled.enabled)
            self.assertFalse(env_disabled.has_credentials)
            self.assertEqual(env_disabled.source, "env:LWSMF_NO_RAYBURST")

        file_disabled_repo = self.root / "repo-file-disabled"
        self.write_rayburst_config(
            file_disabled_repo,
            {"enabled": False, "secret": "ignored-secret"},
        )
        with mock.patch.dict(os.environ, clean_rayburst_env(), clear=False):
            file_disabled = ios_actions.resolve_rayburst_config(file_disabled_repo)
            self.assertFalse(file_disabled.enabled)
            self.assertFalse(file_disabled.has_credentials)

    def test_rayburst_config_rejects_non_loopback_and_invalid_ports(self) -> None:
        bad_repo = self.root / "repo-bad-host"
        self.write_rayburst_config(bad_repo, {"host": "192.168.1.50"})
        with mock.patch.dict(os.environ, clean_rayburst_env(), clear=False):
            with self.assertRaises(ios_actions.IosActionsError):
                ios_actions.resolve_rayburst_config(bad_repo)

        for bad_host in ("192.168.1.50", "evil.example.com", "127.0.0.1.evil"):
            with self.assertRaises(ios_actions.IosActionsError):
                ios_actions.RayBurstDownloader(
                    ios_actions.RayBurstConfig(host=bad_host)
                )
        self.assertEqual(
            ios_actions.RayBurstDownloader(
                ios_actions.RayBurstConfig(host="[::1]")
            ).cfg.host,
            "[::1]",
        )
        for bad_port in (0, 65536, True, "abc", "-1", ""):
            self.assertIsNone(rayburst_downloader._valid_port(bad_port))
        self.assertEqual(rayburst_downloader._valid_port(" 31010 "), 31010)
        self.assertEqual(rayburst_downloader._valid_port(31011), 31011)

        empty_repo = self.root / "repo-empty"
        with mock.patch.dict(os.environ, clean_rayburst_env(), clear=False):
            with self.assertRaises(ios_actions.IosActionsError):
                ios_actions.resolve_rayburst_config(empty_repo, explicit_port=0)
            with self.assertRaises(ios_actions.IosActionsError):
                ios_actions.resolve_rayburst_config(
                    empty_repo, explicit_rpc_port=70000
                )

        invalid_ports_repo = self.root / "repo-invalid-ports"
        self.write_rayburst_config(
            invalid_ports_repo, {"port": 70000, "rpc_port": 0}
        )
        with mock.patch.dict(os.environ, clean_rayburst_env(), clear=False):
            fallback = ios_actions.resolve_rayburst_config(invalid_ports_repo)
            self.assertEqual(fallback.port, ios_actions.RAYBURST_DEFAULT_PORT)
            self.assertEqual(fallback.rpc_port, ios_actions.RAYBURST_DEFAULT_RPC_PORT)

    def test_rayburst_config_autodetects_app_preferences_as_defaults(self) -> None:
        repo = self.root / "repo-app-auto"
        dl_dir = self.root / "app-downloads"
        prefs: dict[str, object] = {
            "extensionApiPort": 31101,
            "extensionApiSecret": "app-secret",
            "rpcListenPort": 31102,
            "rpcSecret": "app-rpc-secret",
            "dir": str(dl_dir),
        }
        with (
            mock.patch.object(
                rayburst_downloader, "_detect_rayburst_app_config", return_value=prefs
            ),
            mock.patch.dict(os.environ, clean_rayburst_env(), clear=False),
        ):
            cfg = ios_actions.resolve_rayburst_config(repo)
            self.assertEqual(cfg.port, 31101)
            self.assertEqual(cfg.secret, "app-secret")
            self.assertEqual(cfg.rpc_port, 31102)
            self.assertEqual(cfg.rpc_secret, "app-rpc-secret")
            self.assertEqual(cfg.download_dir, str(dl_dir))
            self.assertTrue(cfg.has_credentials)
            self.assertEqual(cfg.source, "rayburst-app-config")

            self.write_rayburst_config(
                repo,
                {"secret": "file-secret", "port": 31111},
            )
            overridden = ios_actions.resolve_rayburst_config(repo)
            self.assertEqual(overridden.secret, "file-secret")
            self.assertEqual(overridden.port, 31111)
            self.assertEqual(overridden.rpc_secret, "app-rpc-secret")
            self.assertEqual(overridden.download_dir, str(dl_dir))
            self.assertEqual(
                overridden.source, "rayburst-app-config, work/out/rayburst.json"
            )

    def test_save_local_rayburst_config_roundtrip_and_restricted_acl(self) -> None:
        repo = self.root / "repo-save"
        dl_dir = self.root / "rb-save-dl"
        run_mock = mock.Mock(return_value=mock.Mock(returncode=0))
        with mock.patch.object(rayburst_downloader.subprocess, "run", run_mock):
            saved = ios_actions.save_local_rayburst_config(
                repo,
                enabled=True,
                port=31001,
                rpc_port=31002,
                secret="saved-secret",
                download_dir=str(dl_dir),
            )
        self.assertEqual(saved, repo / "work/out/rayburst.json")
        raw = json.loads(saved.read_text(encoding="utf-8"))
        self.assertTrue(raw["enabled"])
        self.assertEqual(raw["port"], 31001)
        self.assertEqual(raw["rpc_port"], 31002)
        self.assertEqual(raw["secret"], "saved-secret")
        self.assertEqual(raw["download_dir"], str(dl_dir))
        if os.name == "nt":
            run_mock.assert_called()
            self.assertIn("icacls.exe", run_mock.call_args.args[0][0])
        else:
            run_mock.assert_not_called()
            self.assertEqual(saved.stat().st_mode & 0o777, 0o600)

        with mock.patch.object(
            rayburst_downloader.subprocess, "run", return_value=mock.Mock(returncode=0)
        ):
            kept = ios_actions.save_local_rayburst_config(
                repo,
                enabled=True,
                port=31001,
                rpc_port=31002,
                secret="",
                download_dir=str(dl_dir),
            )
        self.assertEqual(
            json.loads(kept.read_text(encoding="utf-8"))["secret"], "saved-secret"
        )

        if os.name == "nt":
            with mock.patch.object(
                rayburst_downloader.subprocess,
                "run",
                return_value=mock.Mock(returncode=5),
            ):
                with self.assertRaises(ios_actions.IosActionsError):
                    ios_actions.save_local_rayburst_config(
                        repo, enabled=True, secret="acl-fail"
                    )
            self.assertEqual(
                json.loads(saved.read_text(encoding="utf-8"))["secret"],
                "saved-secret",
            )
            leftovers = list(saved.parent.glob(".rayburst.json.*.tmp"))
            self.assertEqual(leftovers, [])

        empty_repo = self.root / "repo-save-empty"
        with mock.patch.object(
            rayburst_downloader.subprocess, "run", return_value=mock.Mock(returncode=0)
        ):
            saved2 = ios_actions.save_local_rayburst_config(
                empty_repo, secret="only-secret"
            )
        raw2 = json.loads(saved2.read_text(encoding="utf-8"))
        self.assertEqual(raw2["secret"], "only-secret")
        self.assertEqual(raw2["port"], ios_actions.RAYBURST_DEFAULT_PORT)
        self.assertEqual(raw2["rpc_port"], ios_actions.RAYBURST_DEFAULT_RPC_PORT)
        with self.assertRaises(ios_actions.IosActionsError):
            ios_actions.save_local_rayburst_config(empty_repo, port=0)

    def test_rayburst_extension_api_download_and_inspect(self) -> None:
        dl_dir = self.root / "rb-ext-dl"
        dl_dir.mkdir()
        payload = b"PK\x03\x04rayburst-ext-payload"
        server = FakeRayBurstServer(
            "ext-secret", "rpc-secret", dl_dir, payload
        ).start()
        self.addCleanup(server.stop)
        repo = self.root / "repo-ext"
        self.write_rayburst_config(
            repo,
            {
                "enabled": True,
                "port": server.port,
                "download_dir": str(dl_dir),
                "secret": "ext-secret",
            },
        )
        with mock.patch.dict(os.environ, clean_rayburst_env(), clear=False):
            info = ios_actions.inspect_rayburst(repo)
            self.assertTrue(info["enabled"])
            self.assertTrue(info["configured"])
            self.assertTrue(info["reachable"], info)
            self.assertEqual(info["source"], "work/out/rayburst.json")
            self.assertIn("ext:", str(info["detail"]))
            cfg = ios_actions.resolve_rayburst_config(repo)
            downloader = ios_actions.RayBurstDownloader(cfg)
            dest = self.root / "out/ext-artifact.zip"
            self.assertTrue(
                downloader.download_to(
                    "https://example.invalid/artifact.zip", dest, dest.name
                )
            )
        self.assertEqual(dest.read_bytes(), payload)
        self.assertEqual(len(server.add_payloads), 1)
        payload_sent = server.add_payloads[0]
        self.assertEqual(
            payload_sent["url"], "https://example.invalid/artifact.zip"
        )
        self.assertTrue(str(payload_sent["filename"]).startswith("imoutolife-ci-"))
        self.assertTrue(str(payload_sent["filename"]).endswith(dest.name))
        self.assertEqual(payload_sent["filenameSource"], "browser")
        self.assertIs(payload_sent["verify"], False)
        self.assertEqual(payload_sent["ack"], "final")
        self.assertFalse((dl_dir / server.task_name).exists())

    def test_rayburst_rpc_probe_download_and_extension_fallback(self) -> None:
        dl_dir = self.root / "rb-rpc-dl"
        dl_dir.mkdir()
        payload = b"PK\x03\x04rayburst-rpc-payload"
        server = FakeRayBurstServer(
            "ext-secret", "rpc-secret", dl_dir, payload
        ).start()
        self.addCleanup(server.stop)
        cfg = ios_actions.RayBurstConfig(
            rpc_secret="rpc-secret",
            rpc_port=server.port,
            download_dir=str(dl_dir),
        )
        downloader = ios_actions.RayBurstDownloader(cfg)
        self.assertEqual(
            downloader.probe_available(), (True, f"rpc:{server.port}")
        )
        dest = self.root / "out/rpc-artifact.zip"
        self.assertTrue(
            downloader.download_to("https://example.invalid/a.zip", dest, dest.name)
        )
        self.assertEqual(dest.read_bytes(), payload)
        self.assertIn("aria2.getVersion", server.rpc_methods)
        self.assertIn("aria2.addUri", server.rpc_methods)
        self.assertIn("aria2.tellStatus", server.rpc_methods)

        both = ios_actions.RayBurstConfig(
            secret="ext-secret",
            rpc_secret="rpc-secret",
            port=server.port,
            rpc_port=server.port,
            download_dir=str(dl_dir),
        )
        downloader2 = ios_actions.RayBurstDownloader(both)
        dest2 = self.root / "out/rpc-fallback.zip"
        with mock.patch.object(
            downloader2,
            "_download_via_rpc",
            side_effect=ios_actions.IosActionsError("rpc unavailable"),
        ):
            self.assertTrue(
                downloader2.download_to(
                    "https://example.invalid/b.zip", dest2, dest2.name
                )
            )
        self.assertEqual(dest2.read_bytes(), payload)
        self.assertEqual(len(server.add_payloads), 1)

    def test_rayburst_rpc_rejects_files_outside_allowed_roots(self) -> None:
        dl_dir = self.root / "rb-allowed"
        dl_dir.mkdir()
        outside = self.root / "outside.bin"
        outside.write_bytes(b"outside-secret")
        downloader = ios_actions.RayBurstDownloader(
            ios_actions.RayBurstConfig(
                rpc_secret="rpc-secret", download_dir=str(dl_dir)
            )
        )
        dest = self.root / "dest/out.zip"
        dest.parent.mkdir()
        with mock.patch.object(
            downloader,
            "_rpc_call",
            side_effect=[
                "gid-outside",
                {"status": "complete", "files": [{"path": str(outside)}]},
            ],
        ):
            with self.assertRaises(ios_actions.IosActionsError):
                downloader._download_via_rpc(
                    "https://example.invalid/a.zip", dest
                )
        self.assertTrue(outside.exists())
        self.assertFalse(dest.exists())

    def test_rayburst_resolve_ext_file_sanitizes_task_name(self) -> None:
        dl_dir = self.root / "rb-safe"
        dl_dir.mkdir()
        suffix = f"{os.getpid()}"
        outside = self.root / f"outside-{suffix}.bin"
        outside.write_bytes(b"outside-secret")
        (dl_dir / f"safe-{suffix}.bin").write_bytes(b"ok")
        downloader = ios_actions.RayBurstDownloader(
            ios_actions.RayBurstConfig(
                secret="rb-secret", download_dir=str(dl_dir)
            )
        )
        self.assertIsNone(
            downloader._resolve_completed_ext_file(
                {"name": f"../outside-{suffix}.bin"},
                f"missing-{suffix}.bin",
            )
        )
        self.assertIsNone(
            downloader._resolve_completed_ext_file(
                {"name": f"..\\outside-{suffix}.bin"},
                f"missing-{suffix}.bin",
            )
        )
        self.assertEqual(
            downloader._resolve_completed_ext_file(
                {"name": f"../../safe-{suffix}.bin"},
                f"missing-{suffix}.bin",
            ),
            dl_dir / f"safe-{suffix}.bin",
        )

    def test_github_client_prefers_rayburst_and_falls_back_to_http(self) -> None:
        rb_content = b"PK\x03\x04from-rayburst"
        http_content = b"PK\x03\x04from-builtin-http"
        dl_dir = self.root / "rb-pref"
        dl_dir.mkdir()
        rb_server = FakeRayBurstServer(
            "ext-secret", "rpc-secret", dl_dir, rb_content
        ).start()
        self.addCleanup(rb_server.stop)
        static = StaticFileServer(http_content).start()
        self.addCleanup(static.stop)
        cfg = ios_actions.RayBurstConfig(
            secret="ext-secret", port=rb_server.port, download_dir=str(dl_dir)
        )
        client = ios_actions.GitHubClient(
            "org/repo",
            ios_actions.Auth("test", "Bearer tok"),
            rayburst=ios_actions.RayBurstDownloader(cfg),
        )
        api_url = (
            f"{ios_actions.API_ROOT}/repos/org/repo/actions/artifacts/1/zip"
        )
        cdn_url = f"http://127.0.0.1:{static.port}/artifact.zip"
        with mock.patch.object(
            client, "resolve_redirect_url", return_value=cdn_url
        ) as redirect_mock:
            dest1 = self.root / "out/rayburst-first.zip"
            client.download(api_url, dest1)
        self.assertEqual(dest1.read_bytes(), rb_content)
        redirect_mock.assert_called_once_with(api_url)
        self.assertEqual(len(rb_server.add_payloads), 1)
        self.assertEqual(rb_server.add_payloads[0]["url"], cdn_url)

        rb_server.action = "cancelled"
        dest2 = self.root / "out/http-fallback.zip"
        err = io.StringIO()
        with (
            mock.patch("sys.stderr", err),
            mock.patch.object(
                client, "resolve_redirect_url", return_value=cdn_url
            ),
        ):
            client.download(cdn_url, dest2)
        self.assertEqual(dest2.read_bytes(), http_content)
        self.assertIn("回退内置 HTTP", err.getvalue())

        dead_port = unused_loopback_port()
        unreachable_cfg = ios_actions.RayBurstConfig(
            secret="ext-secret",
            port=dead_port,
            download_dir=str(dl_dir),
        )
        client2 = ios_actions.GitHubClient(
            "org/repo",
            ios_actions.Auth("test", "Bearer tok"),
            rayburst=ios_actions.RayBurstDownloader(unreachable_cfg),
        )
        dest3 = self.root / "out/unreachable-http.zip"
        with mock.patch.object(
            client2,
            "resolve_redirect_url",
            side_effect=AssertionError("redirect must not be resolved"),
        ):
            client2.download(cdn_url, dest3)
        self.assertEqual(dest3.read_bytes(), http_content)

    def test_resolve_redirect_rejects_http_and_download_follows_location(self) -> None:
        payload = b"PK\x03\x04cdn-redirect-payload"
        server = StaticFileServer(payload, redirect=True).start()
        self.addCleanup(server.stop)
        base = f"http://127.0.0.1:{server.port}"
        client = ios_actions.GitHubClient(
            "org/repo", ios_actions.Auth("test", "Bearer tok")
        )
        with self.assertRaises(ios_actions.IosActionsError):
            client.resolve_redirect_url(f"{base}/redirect")
        dest = self.root / "out/redirected.zip"
        client.download(f"{base}/redirect", dest)
        self.assertEqual(dest.read_bytes(), payload)

    def test_rayburst_dry_run_does_not_probe_and_cli_flags_parse(self) -> None:
        args = ios_actions.parse_args(
            [
                "--version",
                "0.1.4",
                "--no-rayburst",
                "--rayburst-port",
                "31010",
                "--rayburst-rpc-port",
                "31011",
                "--rayburst-dir",
                str(self.root),
            ]
        )
        self.assertTrue(args.no_rayburst)
        self.assertEqual(args.rayburst_port, 31010)
        self.assertEqual(args.rayburst_rpc_port, 31011)
        self.assertEqual(args.rayburst_dir, str(self.root))
        with (
            mock.patch.dict(
                os.environ,
                clean_rayburst_env(RAYBURST_SECRET="secret-in-env"),
                clear=False,
            ),
            mock.patch.object(
                ios_actions.RayBurstDownloader,
                "probe_available",
                side_effect=AssertionError("dry-run must not probe RayBurst"),
            ),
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

        repo = self.root / "repo-inspect-noprobe"
        self.write_rayburst_config(repo, {"secret": "configured-secret"})
        with mock.patch.object(
            ios_actions.RayBurstDownloader,
            "probe_available",
            side_effect=AssertionError("probe=False must not probe"),
        ):
            info = ios_actions.inspect_rayburst(repo, probe=False)
        self.assertTrue(info["configured"])
        self.assertFalse(info["reachable"])
        self.assertEqual(info["detail"], "not probed (dry-run)")

    def test_dispatch_only_writes_run_id_without_waiting(self) -> None:
        run_id_out = self.root / "work/out/ios-actions/pending.json"
        engine_out = self.root / "work/out/ios-actions/engine.ipa"
        template_dir = self.root / "work/out/godot-template/out/4.7.2-aggressive/ios"
        fake_client = mock.MagicMock()
        fake_client.auth.source = "test-token"
        with (
            mock.patch.object(ios_actions, "REPO_ROOT", self.root),
            mock.patch.object(
                ios_actions,
                "dispatch_and_find_run",
                return_value={"id": 424242, "run_number": 9, "html_url": "https://example.invalid/run/9"},
            ) as mock_dispatch,
            mock.patch.object(
                ios_actions,
                "wait_for_run",
                side_effect=AssertionError("dispatch-only must not wait"),
            ),
            mock.patch.object(
                ios_actions,
                "fetch_artifacts",
                side_effect=AssertionError("dispatch-only must not download"),
            ),
        ):
            result = ios_actions.fetch(
                version="0.1.5",
                ref="master",
                repo="org/repo",
                engine_out=engine_out,
                template_dir=template_dir,
                run_id=None,
                timeout=60.0,
                poll_seconds=1.0,
                request_id="req-test",
                dry_run=False,
                dispatch_only=True,
                run_id_out=run_id_out,
                client=fake_client,
            )
        self.assertTrue(result["dispatch_only"])
        self.assertEqual(result["run_id"], 424242)
        mock_dispatch.assert_called_once()
        saved = json.loads(run_id_out.read_text(encoding="utf-8"))
        self.assertEqual(saved["run_id"], 424242)
        self.assertEqual(saved["version"], "0.1.5")

    def test_rayburst_error_compat_and_reexports(self) -> None:
        self.assertEqual(
            ios_actions.RAYBURST_DEFAULT_PORT,
            rayburst_downloader.RAYBURST_DEFAULT_PORT,
        )
        self.assertEqual(
            ios_actions.RAYBURST_DEFAULT_RPC_PORT,
            rayburst_downloader.RAYBURST_DEFAULT_RPC_PORT,
        )
        self.assertIs(ios_actions.RayBurstConfig, rayburst_downloader.RayBurstConfig)
        with self.assertRaises(rayburst_downloader.RayBurstError):
            rayburst_downloader.RayBurstDownloader(
                rayburst_downloader.RayBurstConfig(host="192.168.1.50")
            )
        with self.assertRaises(ios_actions.IosActionsError):
            ios_actions.RayBurstDownloader(
                ios_actions.RayBurstConfig(host="192.168.1.50")
            )

    def test_rayburst_bypasses_proxy_and_rejects_redirect(self) -> None:
        leak_hits: list[dict[str, str]] = []

        class LeakHandler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *args: object) -> None:
                pass

            def _record(self) -> None:
                leak_hits.append(
                    {
                        "path": self.path,
                        "auth": self.headers.get("Authorization") or "",
                    }
                )
                self.send_response(200)
                self.end_headers()

            def do_GET(self) -> None:  # noqa: N802
                self._record()

            def do_POST(self) -> None:  # noqa: N802
                self._record()

        leak_server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), LeakHandler)
        leak_port = int(leak_server.server_address[1])
        leak_thread = threading.Thread(target=leak_server.serve_forever, daemon=True)
        leak_thread.start()
        self.addCleanup(lambda: (leak_server.shutdown(), leak_server.server_close(), leak_thread.join(timeout=5)))

        class RedirectHandler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *args: object) -> None:
                pass

            def do_GET(self) -> None:  # noqa: N802
                if self.path == "/downloads/capabilities":
                    raw = json.dumps({"product": "rayburst", "protocolVersion": "1.0"}).encode("utf-8")
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(raw)))
                    self.end_headers()
                    self.wfile.write(raw)
                    return
                self.send_response(307)
                self.send_header("Location", f"http://127.0.0.1:{leak_port}/stolen")
                self.end_headers()

            def do_POST(self) -> None:  # noqa: N802
                self.send_response(307)
                self.send_header("Location", f"http://127.0.0.1:{leak_port}/rpc-stolen")
                self.end_headers()

        stub = http.server.ThreadingHTTPServer(("127.0.0.1", 0), RedirectHandler)
        stub_port = int(stub.server_address[1])
        stub_thread = threading.Thread(target=stub.serve_forever, daemon=True)
        stub_thread.start()
        self.addCleanup(lambda: (stub.shutdown(), stub.server_close(), stub_thread.join(timeout=5)))

        proxy_env = {
            "HTTP_PROXY": "http://127.0.0.1:9",
            "HTTPS_PROXY": "http://127.0.0.1:9",
            "http_proxy": "http://127.0.0.1:9",
            "https_proxy": "http://127.0.0.1:9",
            "NO_PROXY": "",
            "no_proxy": "",
        }
        cfg = rayburst_downloader.RayBurstConfig(
            secret="top-ext-secret-value",
            rpc_secret="top-rpc-secret-value",
            port=stub_port,
            rpc_port=stub_port,
        )
        downloader = rayburst_downloader.RayBurstDownloader(cfg)
        with mock.patch.dict(os.environ, proxy_env, clear=False):
            caps = downloader.check_capabilities()
            self.assertEqual(caps.get("product"), "rayburst")
            with self.assertRaises(rayburst_downloader.RayBurstError) as ext_err:
                downloader._ext_request("GET", "/redirect")
            self.assertIn("307", str(ext_err.exception))
            with self.assertRaises(rayburst_downloader.RayBurstError) as rpc_err:
                downloader._rpc_call("aria2.getVersion", [])
            self.assertIn("307", str(rpc_err.exception))

        self.assertEqual(leak_hits, [])

    def test_rayburst_error_detail_redaction(self) -> None:
        ext_secret = "EXT_SECRET_123456"
        rpc_secret = "RPC_SECRET_987654"
        raw = (
            f"bad auth {ext_secret} rpc={rpc_secret} "
            "Authorization: Bearer abcDEF.123 "
            "params=token:xyz999 "
            "url=https://example.invalid/artifact?sig=secret&token=more "
            "rel=/add?secret=inline "
            + ("x" * 300)
        )
        sanitized = rayburst_downloader._sanitize_error_detail(
            raw, (ext_secret, rpc_secret)
        )
        self.assertLessEqual(len(sanitized), 240)
        self.assertNotIn(ext_secret, sanitized)
        self.assertNotIn(rpc_secret, sanitized)
        self.assertNotIn("abcDEF.123", sanitized)
        self.assertNotIn("xyz999", sanitized)
        self.assertNotIn("sig=secret", sanitized)
        self.assertNotIn("secret=inline", sanitized)
        self.assertIn("Bearer [REDACTED]", sanitized)
        self.assertIn("token:[REDACTED]", sanitized)
        self.assertIn("https://example.invalid/artifact?[REDACTED]", sanitized)

        cfg = ios_actions.RayBurstConfig(
            secret=ext_secret,
            rpc_secret=rpc_secret,
            port=unused_loopback_port(),
        )
        downloader = ios_actions.RayBurstDownloader(cfg)
        client = ios_actions.GitHubClient(
            "org/repo",
            ios_actions.Auth("test", "Bearer test-gh"),
            rayburst=downloader,
        )
        static = StaticFileServer(b"ok").start()
        self.addCleanup(static.stop)
        err_buf = io.StringIO()
        with (
            mock.patch.object(
                downloader, "probe_available", return_value=(True, "ext:test")
            ),
            mock.patch.object(
                client,
                "resolve_redirect_url",
                return_value=f"http://127.0.0.1:{static.port}/a.zip",
            ),
            mock.patch.object(
                downloader,
                "download_to",
                side_effect=ios_actions.IosActionsError(
                    f"boom {ext_secret} Bearer secretTok token:rpcTok "
                    "https://example.invalid/file?X-Amz-Signature=deadbeef"
                ),
            ),
            mock.patch("sys.stderr", err_buf),
        ):
            client.download(
                f"http://127.0.0.1:{static.port}/a.zip",
                self.root / "out/redacted.zip",
            )
        warning = err_buf.getvalue()
        self.assertNotIn(ext_secret, warning)
        self.assertNotIn("secretTok", warning)
        self.assertNotIn("rpcTok", warning)
        self.assertNotIn("deadbeef", warning)
        self.assertIn("[REDACTED]", warning)

    def test_workflow_matches_helper_contract(self) -> None:
        workflow = (REPO_ROOT / ".github/workflows/ios-unsigned.yml").read_text(
            encoding="utf-8"
        )
        self.assertIn("run-name:", workflow)
        self.assertIn("inputs.request_id", workflow)
        self.assertIn("request_id:", workflow)
        self.assertIn("version:", workflow)
        self.assertRegex(
            workflow,
            r"actions/setup-python@[0-9a-f]{40}\s+#\s*v5",
        )
        self.assertIn('select((.workflow_run.conclusion // "") == "success")', workflow)
        self.assertNotIn("continue-on-error: true", workflow)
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

    def make_shell_engine_ipa(
        self, version: str = "0.1.4", name: str | None = None
    ) -> Path:
        name = name or f"ImoutoLife-{version}-shell-ios-arm64-unsigned.ipa"
        path = self.root / "shell-source" / name
        make_zip(
            path,
            {
                "Payload/ImoutoLife.app/Info.plist": b"<plist/>",
                "Payload/ImoutoLife.app/ImoutoLife": b"\xcf\xfa\xed\xfe-shell",
            },
        )
        return path

    def build_shell_artifact_fixtures(
        self, version: str = "0.1.4"
    ) -> tuple[dict[str, object], dict[str, bytes], bytes]:
        inner_ipa = self.make_shell_engine_ipa(version)
        inner_bytes = inner_ipa.read_bytes()
        sums = f"{sha256_bytes(inner_bytes)}  {inner_ipa.name}\n".encode()
        artifact_name = f"ImoutoLife-{version}-shell-ios-arm64-unsigned"
        art_zip = self.root / "downloads" / f"{artifact_name}.zip"
        make_zip(
            art_zip,
            {
                inner_ipa.name: inner_bytes,
                "SHA256SUMS.txt": sums,
            },
        )
        url = "https://example.invalid/shell-artifact.zip"
        artifacts: dict[str, object] = {
            "artifacts": [
                {
                    "id": 11,
                    "name": artifact_name,
                    "expired": False,
                    "archive_download_url": url,
                    "digest": f"sha256:{sha256_file(art_zip)}",
                    "created_at": "2026-12-27T00:00:00Z",
                }
            ]
        }
        downloads = {url: art_zip.read_bytes()}
        return artifacts, downloads, inner_bytes

    def test_flavor_helpers_and_cli_flags(self) -> None:
        self.assertEqual(ios_actions.normalize_flavor(None), "godot")
        self.assertEqual(ios_actions.normalize_flavor(" ios-shell "), "ios-shell")
        with self.assertRaises(ios_actions.IosActionsError):
            ios_actions.normalize_flavor("rust")

        self.assertEqual(ios_actions.workflow_file_for_flavor(), "ios-unsigned.yml")
        self.assertEqual(
            ios_actions.workflow_file_for_flavor("godot"), "ios-unsigned.yml"
        )
        self.assertEqual(
            ios_actions.workflow_file_for_flavor("ios-shell"),
            "ios-shell-unsigned.yml",
        )
        self.assertEqual(
            ios_actions.IOS_SHELL_WORKFLOW_FILE, "ios-shell-unsigned.yml"
        )
        self.assertEqual(
            ios_actions.engine_artifact_name("0.1.4", "ios-shell"),
            "ImoutoLife-0.1.4-shell-ios-arm64-unsigned",
        )
        self.assertEqual(
            ios_actions.engine_artifact_name("0.1.4"),
            "ImoutoLife-0.1.4-ios-arm64-unsigned",
        )

        self.assertEqual(ios_actions.parse_args([]).flavor, "godot")
        self.assertEqual(
            ios_actions.parse_args(["--flavor", "ios-shell"]).flavor, "ios-shell"
        )
        with self.assertRaises(SystemExit):
            ios_actions.parse_args(["--flavor", "invalid"])

    def test_fetch_shell_artifacts_extracts_inner_ipa_and_skips_template(self) -> None:
        version = "0.1.4"
        artifacts, downloads, inner_bytes = self.build_shell_artifact_fixtures(version)
        client = FakeGitHubClient([artifacts], downloads)
        engine_out = self.root / "ios-actions" / "shell-engine.ipa"

        result = ios_actions.fetch_artifacts(
            client,
            "org/repo",
            777,
            version,
            engine_out,
            None,
            flavor="ios-shell",
        )

        self.assertTrue(engine_out.is_file())
        self.assertEqual(engine_out.read_bytes(), inner_bytes)
        self.assertEqual(result["engine_ipa"], str(engine_out))
        self.assertEqual(result["engine_sha256"], sha256_bytes(inner_bytes))
        self.assertEqual(result["flavor"], "ios-shell")
        self.assertIsNone(result["template"])
        self.assertEqual(len(client.download_urls), 1)
        leftovers = sorted(p.name for p in engine_out.parent.iterdir())
        self.assertEqual(leftovers, [engine_out.name])

    def test_fetch_shell_artifacts_rejects_bad_sums_full_ipa_and_traversal(self) -> None:
        version = "0.1.4"
        artifacts, _, inner_bytes = self.build_shell_artifact_fixtures(version)
        engine_name = f"ImoutoLife-{version}-shell-ios-arm64-unsigned"

        def run_case(entries: dict[str, bytes], *, bad_digest: bool = False) -> str:
            zpath = self.root / f"case-{len(list(self.root.iterdir()))}.zip"
            make_zip(zpath, entries)
            zbytes = zpath.read_bytes()
            digest = f"sha256:{'0' * 64}" if bad_digest else f"sha256:{sha256_bytes(zbytes)}"
            local_artifacts = {
                "artifacts": [
                    {
                        "id": 12,
                        "name": engine_name,
                        "expired": False,
                        "archive_download_url": "https://example.invalid/a.zip",
                        "digest": digest,
                    }
                ]
            }
            client = FakeGitHubClient(
                [local_artifacts], {"https://example.invalid/a.zip": zbytes}
            )
            out = self.root / f"out-{len(list(self.root.iterdir()))}" / "engine.ipa"
            with self.assertRaises(ios_actions.IosActionsError) as ctx:
                ios_actions.fetch_artifacts(
                    client,
                    "org/repo",
                    778,
                    version,
                    out,
                    None,
                    flavor="ios-shell",
                )
            self.assertFalse(out.exists())
            return str(ctx.exception)

        ipa_name = f"ImoutoLife-{version}-shell-ios-arm64-unsigned.ipa"
        msg_bad_sum = run_case(
            {
                ipa_name: inner_bytes,
                "SHA256SUMS.txt": f"{'0' * 64}  {ipa_name}\n".encode(),
            }
        )
        self.assertIn("SHA-256", msg_bad_sum)

        msg_no_sum = run_case({ipa_name: inner_bytes})
        self.assertIn("SHA256SUMS", msg_no_sum)

        msg_traversal = run_case({"../evil.ipa": inner_bytes})
        self.assertTrue("ZIP" in msg_traversal or "路径" in msg_traversal)

        msg_digest = run_case(
            {ipa_name: inner_bytes}, bad_digest=True
        )
        self.assertIn("SHA-256", msg_digest)

        full_ipa = self.root / "full-inner.ipa"
        make_zip(
            full_ipa,
            {
                "Payload/ImoutoLife.app/Info.plist": b"<plist/>",
                "Payload/ImoutoLife.app/Data/BasicData/x": b"data",
            },
        )
        full_bytes = full_ipa.read_bytes()
        msg_full = run_case(
            {
                ipa_name: full_bytes,
                "SHA256SUMS.txt": f"{sha256_bytes(full_bytes)}  {ipa_name}\n".encode(),
            }
        )
        self.assertIn("engine-only", msg_full)

    def test_fetch_ios_shell_dry_run_dispatch_and_workflow_guards(self) -> None:
        out = io.StringIO()
        with (
            mock.patch.object(
                ios_actions,
                "resolve_client",
                side_effect=AssertionError("network used in dry-run"),
            ),
            contextlib.redirect_stdout(out),
        ):
            rc = ios_actions.main(
                [
                    "--flavor",
                    "ios-shell",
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
        rendered = out.getvalue()
        self.assertIn("ios-shell-unsigned.yml", rendered)
        self.assertIn("ImoutoLife-0.1.4-shell-ios-arm64-unsigned", rendered)

        shell_run = {
            "status": "completed",
            "conclusion": "success",
            "path": ".github/workflows/ios-shell-unsigned.yml",
            "run_number": 5,
            "html_url": "https://example.invalid/run/900",
        }
        client = FakeGitHubClient([shell_run])
        got = ios_actions.get_run(
            client, "org/repo", 900, ios_actions.IOS_SHELL_WORKFLOW_FILE
        )
        self.assertEqual(got["run_number"], 5)
        with self.assertRaises(ios_actions.IosActionsError):
            ios_actions.get_run(FakeGitHubClient([shell_run]), "org/repo", 900)

        wrong_client = FakeGitHubClient(
            [
                {
                    "status": "completed",
                    "conclusion": "success",
                    "path": ".github/workflows/ios-unsigned.yml",
                }
            ]
        )
        with self.assertRaises(ios_actions.IosActionsError):
            ios_actions.wait_for_run(
                wrong_client,
                "org/repo",
                901,
                timeout=10,
                poll_seconds=0.01,
                workflow_file=ios_actions.IOS_SHELL_WORKFLOW_FILE,
            )

        dispatch_client = FakeGitHubClient(
            [
                {"workflow_runs": []},
                {
                    "workflow_runs": [
                        {
                            "id": 902,
                            "display_title": "ios-shell-unsigned req-shell",
                            "head_branch": "master",
                            "event": "workflow_dispatch",
                        }
                    ]
                },
            ]
        )
        run = ios_actions.dispatch_and_find_run(
            dispatch_client,
            "org/repo",
            "master",
            "0.1.4",
            "req-shell",
            poll_seconds=0.01,
            workflow_file=ios_actions.IOS_SHELL_WORKFLOW_FILE,
        )
        self.assertEqual(run["id"], 902)
        self.assertEqual(
            [c[1] for c in dispatch_client.calls if c[0] == "POST"],
            ["/repos/org/repo/actions/workflows/ios-shell-unsigned.yml/dispatches"],
        )

        version = "0.1.4"
        artifacts, downloads, _ = self.build_shell_artifact_fixtures(version)
        fetch_client = FakeGitHubClient([shell_run, artifacts], downloads)
        engine_out = self.root / "ios-actions" / "shell-fetch.ipa"
        result = ios_actions.fetch(
            version=version,
            ref="master",
            repo="org/repo",
            engine_out=engine_out,
            template_dir=None,
            run_id=900,
            timeout=60,
            poll_seconds=0.01,
            request_id="",
            dry_run=False,
            client=fetch_client,
            flavor="ios-shell",
        )
        self.assertEqual(result["run_id"], 900)
        self.assertTrue(engine_out.is_file())
        self.assertIsNone(result["template"])

    def test_inject_into_ipa_delegates_to_ios_inject_data(self) -> None:
        ipa = self.root / "engine.ipa"
        ipa.write_bytes(b"PKfake-ipa")
        data_dir = self.root / "Data"
        (data_dir / "BasicData").mkdir(parents=True)
        (data_dir / "media.pak").write_bytes(b"PAK")
        out = self.root / "full-out.ipa"
        font = self.root / "font.otf"
        font.write_bytes(b"FONT")

        def fake_run_ok(cmd: list[str], **_: object) -> object:
            target = Path(cmd[cmd.index("--out") + 1])
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(b"injected")
            return mock.Mock(returncode=0, stdout="RELEASE_AUDIT_OK\n", stderr="")

        with mock.patch.object(
            ios_actions.subprocess, "run", side_effect=fake_run_ok
        ) as run_mock:
            returned = ios_actions.inject_into_ipa(
                ipa, data_dir, out, font=font, force=True
            )
        self.assertEqual(returned, out)
        cmd = run_mock.call_args.args[0]
        self.assertTrue(any("ios_inject_data.py" in part for part in cmd))
        self.assertIn(str(ipa), cmd)
        self.assertIn(str(data_dir), cmd)
        self.assertIn("--out", cmd)
        self.assertIn(str(out), cmd)
        self.assertIn("--font", cmd)
        self.assertIn(str(font), cmd)
        self.assertIn("--force", cmd)

        with mock.patch.object(
            ios_actions.subprocess,
            "run",
            return_value=mock.Mock(returncode=1, stdout="", stderr="boom-audit"),
        ):
            with self.assertRaises(ios_actions.IosActionsError) as ctx:
                ios_actions.inject_into_ipa(
                    ipa, data_dir, self.root / "fail.ipa", force=True
                )
        self.assertIn("boom-audit", str(ctx.exception))


if __name__ == "__main__":
    unittest.main()
