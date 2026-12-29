#!/usr/bin/env python3
"""Regression tests for GitHub Actions pure Rust shell iOS IPA acquisition."""

from __future__ import annotations

import contextlib
import hashlib
import http.server
import io
import json
import os
import plistlib
import socket
import struct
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
                    self._send_json(200, {"product": "rayburst", "protocolVersion": "1.0"})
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
                        {"tasks": [{"gid": "g1", "name": state.task_name, "status": "complete"}]},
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
                    if state.action == "added":
                        state.task_name = str(payload.get("filename") or "")
                        self._send_json(200, {"action": "added", "gid": "g1"})
                    else:
                        self._send_json(200, {"action": state.action, "gid": ""})
                    return
                if self.path == "/jsonrpc":
                    method = str(payload.get("method") or "")
                    params = list(payload.get("params") or [])
                    state.rpc_methods.append(method)
                    if params and isinstance(params[0], str) and params[0].startswith("token:"):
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
                        result = {"status": "complete", "files": []}
                    else:
                        result = None
                    self._send_json(
                        200, {"jsonrpc": "2.0", "id": payload.get("id"), "result": result}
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
        work_out = mock.patch.multiple(ios_actions, WORK_OUT=self.root, DEFAULT_ENGINE_DIR=self.root / "ios-actions")
        work_out.start()
        self.addCleanup(work_out.stop)
        self.identity = ios_actions.build_manifest.Identity("0.1.6", "a" * 40, {"ios": 106})
        self.request = ios_actions.BuildRequest("master", "req-123", self.identity)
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

    def run_metadata(self, run_id=42, **overrides):
        return {
            "id": run_id, "path": ".github/workflows/ios-shell-unsigned.yml",
            "head_sha": self.identity.git_sha, "event": "workflow_dispatch",
            "head_branch": "master", "display_title": self.request.title,
            "status": "completed", "conclusion": "success",
            "html_url": f"https://example.invalid/run/{run_id}", **overrides,
        }

    def make_engine_ipa(
        self, version: str = "0.1.6", name: str | None = None
    ) -> Path:
        name = name or f"ImoutoLife-{version}-shell-ios-arm64-unsigned.ipa"
        path = self.root / "shell-source" / name
        make_zip(
            path,
            {
                "Payload/ImoutoLife.app/Info.plist": plistlib.dumps({
                    "CFBundleExecutable": "ImoutoLife", "CFBundleIdentifier": "com.inusuku.imoutolife",
                    "CFBundleShortVersionString": version, "CFBundleVersion": "106",
                }),
                "Payload/ImoutoLife.app/ImoutoLife": (
                    struct.pack("<II24x", 0xFEEDFACF, 0x0100000C) + self.identity.source_id.encode("ascii")
                ),
            },
        )
        return path

    def make_full_ipa(self, name: str = "full.ipa") -> Path:
        path = self.root / name
        make_zip(
            path,
            {
                "Payload/ImoutoLife.app/Info.plist": b"<plist/>",
                "Payload/ImoutoLife.app/Data/BasicData/DataBase.dat": b"data",
            },
        )
        return path

    def build_shell_artifact_fixtures(
        self, version: str = "0.1.6"
    ) -> tuple[dict[str, object], dict[str, bytes], bytes]:
        inner_ipa = self.make_engine_ipa(version)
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

    def write_rayburst_config(
        self, repo_root: Path, payload: dict[str, object]
    ) -> Path:
        path = repo_root / "work/out/rayburst.json"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(payload), encoding="utf-8")
        return path

    def test_no_godot_template_legacy(self) -> None:
        self.assertEqual(ios_actions.WORKFLOW_FILE, "ios-shell-unsigned.yml")
        self.assertFalse(hasattr(ios_actions, "DEFAULT_TEMPLATE_DIR"))
        self.assertFalse(hasattr(ios_actions, "validate_template_zip"))
        self.assertFalse(hasattr(ios_actions, "FLAVOR_GODOT"))
        self.assertEqual(
            ios_actions.engine_artifact_name("0.1.6"),
            "ImoutoLife-0.1.6-shell-ios-arm64-unsigned",
        )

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
        with mock.patch.object(os, "environ", {**os.environ, "GITHUB_REPOSITORY": "EnvOwner/EnvRepo"}):
            self.assertEqual(ios_actions.parse_repo_slug(), "EnvOwner/EnvRepo")

    def test_validate_version(self) -> None:
        for value in ("0.1.6", "1.2.3-rc.1", "1.2.3+build.5", "7"):
            self.assertEqual(ios_actions.validate_version(value), value)
        for value in ("", "..", "0.1..6", "../0.1.6", "-1.0", "1 0", "1.0/2"):
            with self.assertRaises(ios_actions.IosActionsError):
                ios_actions.validate_version(value)

    def test_safe_zip_parts_rejects_escapes(self) -> None:
        self.assertEqual(
            ios_actions._safe_zip_parts("Payload/ImoutoLife.app/Info.plist"),
            ("Payload", "ImoutoLife.app", "Info.plist"),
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
        make_zip(good, {"dir/one.txt": b"one", "dir/nested/two.txt": b"two"})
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
            info.external_attr = 0o120777 << 16
            archive.writestr(info, b"target")
        with self.assertRaises(ios_actions.IosActionsError):
            ios_actions.extract_zip_safely(symlink, self.root / "extract-link")

    def test_verify_file_digest(self) -> None:
        target = self.root / "artifact.bin"
        target.write_bytes(b"payload")
        expected = f"sha256:{sha256_bytes(b'payload')}"
        ios_actions.verify_file_digest(target, expected)
        for bad in ("sha256:" + "0" * 64, "md5:deadbeef", None, "", "   "):
            with self.assertRaises(ios_actions.IosActionsError):
                ios_actions.verify_file_digest(target, bad)
        ios_actions.verify_file_digest(target, None, allow_missing=True)
        ios_actions.verify_file_digest(target, "", allow_missing=True)

    def test_validate_engine_ipa_and_is_full_ipa(self) -> None:
        engine = self.make_engine_ipa()
        full = self.make_full_ipa()
        broken = self.root / "broken.ipa"
        broken.write_bytes(b"not-a-zip")

        ios_actions.validate_engine_ipa(engine, "0.1.6")
        self.assertFalse(ios_actions.is_full_ipa(engine))
        with self.assertRaises(ios_actions.IosActionsError):
            ios_actions.validate_engine_ipa(full, "0.1.6")
        self.assertTrue(ios_actions.is_full_ipa(full))
        with self.assertRaises(ios_actions.IosActionsError):
            ios_actions.validate_engine_ipa(broken, "0.1.6")
        self.assertFalse(ios_actions.is_full_ipa(broken))

    def test_fetch_artifacts_extracts_shell_ipa_and_cleans_temp(self) -> None:
        version = "0.1.6"
        artifacts, downloads, inner_bytes = self.build_shell_artifact_fixtures(version)
        client = FakeGitHubClient([artifacts], downloads)
        engine_out = self.root / "ios-actions" / "shell-engine.ipa"

        result = ios_actions.fetch_artifacts(client, "org/repo", 777, self.identity, engine_out)

        self.assertTrue(engine_out.is_file())
        self.assertEqual(engine_out.read_bytes(), inner_bytes)
        self.assertEqual(result["engine_ipa"], str(engine_out))
        self.assertEqual(result["engine_sha256"], sha256_bytes(inner_bytes))
        self.assertEqual(len(client.download_urls), 1)
        leftovers = sorted(p.name for p in engine_out.parent.iterdir())
        self.assertEqual(leftovers, [engine_out.name])

    def test_download_checks_embedded_candidate_before_replacing_engine(self) -> None:
        artifacts, downloads, _ = self.build_shell_artifact_fixtures()
        out = self.root / "engine.ipa"
        out.write_bytes(b"previous")
        for sha, build in [("b" * 40, 106), ("a" * 40, 107)]:
            client = FakeGitHubClient([artifacts], downloads)
            candidate = ios_actions.build_manifest.Identity("0.1.6", sha, {"ios": build})
            with self.subTest(sha=sha, build=build), self.assertRaisesRegex(ios_actions.IosActionsError, "候选清单"):
                ios_actions.fetch_artifacts(client, "org/repo", 777, candidate, out)
            self.assertEqual(out.read_bytes(), b"previous")

    def test_fetch_artifacts_rejects_bad_sums_full_ipa_and_traversal(self) -> None:
        version = "0.1.6"
        _, _, inner_bytes = self.build_shell_artifact_fixtures(version)
        engine_name = f"ImoutoLife-{version}-shell-ios-arm64-unsigned"
        ipa_name = f"{engine_name}.ipa"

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
                ios_actions.fetch_artifacts(client, "org/repo", 778, self.identity, out)
            self.assertFalse(out.exists())
            return str(ctx.exception)

        self.assertIn(
            "SHA-256",
            run_case(
                {
                    ipa_name: inner_bytes,
                    "SHA256SUMS.txt": f"{'0' * 64}  {ipa_name}\n".encode(),
                }
            ),
        )
        self.assertIn("SHA256SUMS", run_case({ipa_name: inner_bytes}))
        self.assertIn("engine-only", run_case({ipa_name.replace(version, "0.1.5"): inner_bytes}))
        self.assertIn("engine-only", run_case({ipa_name: inner_bytes, "duplicate.ipa": inner_bytes}))
        sums = f"{sha256_bytes(inner_bytes)}  {ipa_name}\n".encode()
        self.assertIn("SHA256SUMS", run_case({ipa_name: inner_bytes, "SHA256SUMS.txt": sums * 2}))
        traversal_msg = run_case({"../evil.ipa": inner_bytes})
        self.assertTrue("ZIP" in traversal_msg or "路径" in traversal_msg)
        self.assertIn("SHA-256", run_case({ipa_name: inner_bytes}, bad_digest=True))

        full_ipa = self.root / "full-inner.ipa"
        make_zip(
            full_ipa,
            {
                "Payload/ImoutoLife.app/Info.plist": b"<plist/>",
                "Payload/ImoutoLife.app/Data/BasicData/x": b"data",
            },
        )
        full_bytes = full_ipa.read_bytes()
        self.assertIn(
            "engine-only",
            run_case(
                {
                    ipa_name: full_bytes,
                    "SHA256SUMS.txt": f"{sha256_bytes(full_bytes)}  {ipa_name}\n".encode(),
                }
            ),
        )

    def test_dispatch_and_find_run_matches_request_id(self) -> None:
        other = self.run_metadata(99, display_title=self.request.title.replace("123", "1234"))
        responses = [
            {"workflow_runs": [{"id": 1}]},
            None,
            {"workflow_runs": [other]},
            {"workflow_runs": [other, self.run_metadata()]},
        ]
        client = FakeGitHubClient(responses)
        with (mock.patch.object(ios_actions.time, "sleep") as sleep,
              mock.patch.object(ios_actions.time, "monotonic", side_effect=[0, 45])):
            run = ios_actions.dispatch_and_find_run(client, "org/repo", self.request)
            sleep.assert_called_once()
        self.assertEqual(run["id"], 42)
        post_calls = [call for call in client.calls if call[0] == "POST"]
        self.assertEqual(len(post_calls), 1)
        self.assertEqual(
            post_calls[0][1],
            "/repos/org/repo/actions/workflows/ios-shell-unsigned.yml/dispatches",
        )
        self.assertEqual(
            post_calls[0][2],
            {"ref": "master", "inputs": {"version": "0.1.6", "request_id": "req-123",
                                           "expected_sha": "a" * 40, "build_number": "106"}},
        )

    def test_dispatch_rejects_ambiguous_delayed_stale_or_wrong_runs(self):
        for runs in (
            [self.run_metadata(), self.run_metadata(43)],
            [self.run_metadata(head_sha="b" * 40)],
            [self.run_metadata(path=".github/workflows/wrong.yml")],
            [self.run_metadata(event="push")],
            [self.run_metadata(head_branch="other")],
            [self.run_metadata(display_title=self.request.title.replace("0.1.6", "0.1.5"))],
            [self.run_metadata(display_title="ios-shell-unsigned req-123")],
            [],
        ):
            client = FakeGitHubClient([{"workflow_runs": []}, None, {"workflow_runs": runs}])
            with self.subTest(runs=runs), self.assertRaises(ios_actions.IosActionsError):
                ios_actions.dispatch_and_find_run(client, "org/repo", self.request, wait_seconds=0)

    def test_fetch_artifacts_rejects_old_ambiguous_expired_or_mismatched_run(self):
        artifacts, downloads, _ = self.build_shell_artifact_fixtures()
        item = artifacts["artifacts"][0]
        for entries in ([dict(item, name=ios_actions.engine_artifact_name("0.1.5"))], [item, item],
                        [dict(item, expired=True)], [dict(item, digest=None)],
                        [dict(item, workflow_run={"id": 99, "head_sha": "a" * 40})]):
            client = FakeGitHubClient([{"artifacts": entries}], downloads)
            with self.subTest(entries=entries), self.assertRaises(ios_actions.IosActionsError):
                ios_actions.fetch_artifacts(client, "org/repo", 777, self.identity, self.root / "engine.ipa")
            self.assertFalse(client.download_urls)

    def test_wait_for_run_success_failure_and_timeout(self) -> None:
        ok_run = self.run_metadata()
        client = FakeGitHubClient(
            [
                self.run_metadata(status="queued"),
                ok_run,
            ]
        )
        with mock.patch.object(ios_actions.time, "sleep"):
            run = ios_actions.wait_for_run(
                client, "org/repo", 42, request=self.request, timeout=60, poll_seconds=0.01
            )
        self.assertEqual(run["conclusion"], "success")

        failed_run = dict(ok_run, conclusion="failure")
        jobs = {
            "jobs": [
                {
                    "name": "Build unsigned Rust shell arm64 IPA",
                    "steps": [{"name": "Package engine-only unsigned IPA", "conclusion": "failure"}],
                }
            ]
        }
        failed_client = FakeGitHubClient([failed_run, jobs])
        with mock.patch.object(ios_actions.time, "sleep"):
            with self.assertRaises(ios_actions.IosActionsError) as ctx:
                ios_actions.wait_for_run(
                    failed_client, "org/repo", 42, request=self.request, timeout=60, poll_seconds=0.01
                )
        self.assertIn("Package engine-only unsigned IPA", str(ctx.exception))

        stuck = self.run_metadata(status="in_progress")
        timeout_client = FakeGitHubClient([stuck])
        with (
            mock.patch.object(ios_actions.time, "sleep"),
            mock.patch.object(ios_actions.time, "monotonic", side_effect=[0.0, 0.0, 999.0]),
        ):
            with self.assertRaises(ios_actions.IosActionsError):
                ios_actions.wait_for_run(
                    timeout_client, "org/repo", 42, request=self.request, timeout=10, poll_seconds=0.01
                )

    def test_get_run_rejects_other_workflow(self) -> None:
        client = FakeGitHubClient(
            [{"status": "completed", "path": ".github/workflows/ios-unsigned.yml"}]
        )
        with self.assertRaises(ios_actions.IosActionsError):
            ios_actions.get_run(client, "org/repo", 42)

    def test_fetch_end_to_end_with_run_id_and_reject_non_positive(self) -> None:
        version = "0.1.6"
        artifacts, downloads, _ = self.build_shell_artifact_fixtures(version)
        run = self.run_metadata(777)
        client = FakeGitHubClient([{"workflow_runs": []}, None, {"workflow_runs": [run]}, run, artifacts], downloads)
        engine_out = self.root / "ios-actions" / "engine.ipa"
        args = dict(version=version, ref="master", repo="org/repo", engine_out=engine_out,
                    build_number=106, expected_sha=self.identity.git_sha, client=client)
        pending = ios_actions.fetch(**args, dispatch_only=True, request_id="req-123")
        self.assertEqual(pending["run_id"], 777)
        result = ios_actions.fetch(
            **args,
            run_id=777,
            timeout=60,
            poll_seconds=0.01,
        )
        self.assertEqual(result["run_id"], 777)
        self.assertEqual(result["run_url"], "https://example.invalid/run/777")
        self.assertTrue(engine_out.is_file())
        self.assertEqual(len([c for c in client.calls if c[0] == "POST"]), 1)
        receipt = ios_actions.verify_receipt(engine_out, self.identity, run_id="777", ref="master", repo="org/repo")
        self.assertEqual(receipt["request_id"], "req-123")
        for mismatch in ({"request_id": "req-other"}, {"ref": "other"}, {"build_number": 107},
                         {"expected_sha": "b" * 40}, {"version": "0.1.5"}):
            with self.subTest(mismatch=mismatch), self.assertRaises(ios_actions.IosActionsError):
                ios_actions.fetch(**{**args, **mismatch}, run_id=777)
        for wrong in (self.run_metadata(778), self.run_metadata(777, head_sha="b" * 40)):
            with self.assertRaises(ios_actions.IosActionsError):
                ios_actions.fetch(**{**args, "client": FakeGitHubClient([wrong])}, run_id=777)
        artifacts["artifacts"][0]["digest"] = "sha256:" + "f" * 64
        with self.assertRaisesRegex(ios_actions.IosActionsError, "摘要"):
            ios_actions.fetch(**{**args, "client": FakeGitHubClient([run, artifacts])}, run_id=777)
        engine_out.write_bytes(b"old")
        with self.assertRaises(ios_actions.IosActionsError):
            ios_actions.verify_receipt(engine_out, self.identity, ref="master", repo="org/repo")

        with self.assertRaises(ios_actions.IosActionsError):
            ios_actions.fetch(
                version=version,
                ref="master",
                repo="org/repo",
                engine_out=self.root / "ios-actions" / "bad.ipa",
                run_id=0,
                client=FakeGitHubClient(),
            )

    def test_interrupted_download_pins_digest_before_retry(self) -> None:
        artifacts, downloads, inner = self.build_shell_artifact_fixtures()
        run = self.run_metadata(778)
        engine = self.root / "ios-actions" / "engine.ipa"
        args = dict(version="0.1.6", ref="master", repo="org/repo", engine_out=engine,
                    build_number=106, expected_sha=self.identity.git_sha)
        first = FakeGitHubClient([{"workflow_runs": []}, None, {"workflow_runs": [run]}, run, artifacts])
        with mock.patch.object(first, "download", side_effect=OSError("interrupted")), self.assertRaises(OSError):
            ios_actions.fetch(**args, request_id="req-123", client=first)
        self.assertFalse(engine.exists())
        changed = dict(artifacts["artifacts"][0], digest="sha256:" + "f" * 64)
        wrong = FakeGitHubClient([run, {"artifacts": [changed]}])
        with self.assertRaisesRegex(ios_actions.IosActionsError, "摘要"):
            ios_actions.fetch(**args, run_id=778, client=wrong)
        self.assertFalse(wrong.download_urls)
        retry = FakeGitHubClient([run, artifacts], downloads)
        ios_actions.fetch(**args, run_id=778, client=retry)
        self.assertTrue(all(method == "GET" for method, _, _ in retry.calls))
        self.assertEqual(engine.read_bytes(), inner)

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
        out = io.StringIO()
        with (
            mock.patch.object(
                ios_actions, "resolve_client", side_effect=AssertionError("network used")
            ),
            contextlib.redirect_stdout(out),
        ):
            rc = ios_actions.main(
                ["--version", "0.1.6", "--repo", "org/repo", "--ref", "master", "--dry-run"]
            )
        self.assertEqual(rc, 0)
        rendered = out.getvalue()
        self.assertIn("ios-shell-unsigned.yml", rendered)
        self.assertIn("ImoutoLife-0.1.6-shell-ios-arm64-unsigned", rendered)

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
        with mock.patch.object(os, "environ", {**os.environ, **clean_rayburst_env()}):
            cfg = ios_actions.resolve_rayburst_config(repo)
            self.assertTrue(cfg.enabled)
            self.assertTrue(cfg.has_credentials)
            self.assertEqual(cfg.port, 31001)
            self.assertEqual(cfg.secret, "file-secret")
            disabled = ios_actions.resolve_rayburst_config(repo, disable=True)
            self.assertFalse(disabled.enabled)

        env = clean_rayburst_env(
            RAYBURST_SECRET="env-secret",
            RAYBURST_PORT="31011",
            RAYBURST_RPC_SECRET="env-rpc",
            RAYBURST_RPC_PORT="31012",
            RAYBURST_DOWNLOAD_DIR=str(dl_env),
        )
        with mock.patch.object(os, "environ", {**os.environ, **env}):
            from_env = ios_actions.resolve_rayburst_config(repo)
            self.assertEqual(from_env.secret, "env-secret")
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

    def test_rayburst_extension_api_and_rpc_download(self) -> None:
        dl_dir = self.root / "rb-ext-dl"
        dl_dir.mkdir()
        payload = b"PK\x03\x04rayburst-ext-payload"
        server = FakeRayBurstServer("ext-secret", "rpc-secret", dl_dir, payload).start()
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
        with mock.patch.object(os, "environ", {**os.environ, **clean_rayburst_env()}):
            info = ios_actions.inspect_rayburst(repo)
            self.assertTrue(info["reachable"], info)
            downloader = ios_actions.RayBurstDownloader(
                ios_actions.resolve_rayburst_config(repo)
            )
            dest = self.root / "out/ext-artifact.zip"
            self.assertTrue(
                downloader.download_to("https://example.invalid/artifact.zip", dest, dest.name)
            )
        self.assertEqual(dest.read_bytes(), payload)

        rpc_cfg = ios_actions.RayBurstConfig(
            rpc_secret="rpc-secret", rpc_port=server.port, download_dir=str(dl_dir)
        )
        rpc_dl = ios_actions.RayBurstDownloader(rpc_cfg)
        self.assertEqual(rpc_dl.probe_available(), (True, f"rpc:{server.port}"))
        dest_rpc = self.root / "out/rpc-artifact.zip"
        self.assertTrue(
            rpc_dl.download_to("https://example.invalid/a.zip", dest_rpc, dest_rpc.name)
        )
        self.assertEqual(dest_rpc.read_bytes(), payload)

    def test_github_client_prefers_rayburst_and_falls_back_to_http(self) -> None:
        rb_content = b"PK\x03\x04from-rayburst"
        http_content = b"PK\x03\x04from-builtin-http"
        dl_dir = self.root / "rb-pref"
        dl_dir.mkdir()
        rb_server = FakeRayBurstServer("ext-secret", "rpc-secret", dl_dir, rb_content).start()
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
        cdn_url = f"http://127.0.0.1:{static.port}/artifact.zip"
        with mock.patch.object(client, "resolve_redirect_url", return_value=cdn_url):
            dest1 = self.root / "out/rayburst-first.zip"
            client.download("https://api.github.com/a", dest1)
        self.assertEqual(dest1.read_bytes(), rb_content)

        rb_server.action = "cancelled"
        dest2 = self.root / "out/http-fallback.zip"
        err = io.StringIO()
        with (
            mock.patch("sys.stderr", err),
            mock.patch.object(client, "resolve_redirect_url", return_value=cdn_url),
        ):
            client.download(cdn_url, dest2)
        self.assertEqual(dest2.read_bytes(), http_content)
        self.assertIn("回退内置 HTTP", err.getvalue())

    def test_resolve_redirect_rejects_http_and_download_follows_location(self) -> None:
        payload = b"PK\x03\x04cdn-redirect-payload"
        server = StaticFileServer(payload, redirect=True).start()
        self.addCleanup(server.stop)
        base = f"http://127.0.0.1:{server.port}"
        client = ios_actions.GitHubClient("org/repo", ios_actions.Auth("test", "Bearer tok"))
        with self.assertRaises(ios_actions.IosActionsError):
            client.resolve_redirect_url(f"{base}/redirect")
        dest = self.root / "out/redirected.zip"
        client.download(f"{base}/redirect", dest)
        self.assertEqual(dest.read_bytes(), payload)

    def test_dispatch_only_writes_run_id_without_waiting(self) -> None:
        run_id_out = self.root / "work/out/ios-actions/pending.json"
        engine_out = self.root / "work/out/ios-actions/engine.ipa"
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
                ios_actions, "wait_for_run", side_effect=AssertionError("must not wait")
            ),
            mock.patch.object(
                ios_actions, "fetch_artifacts", side_effect=AssertionError("must not download")
            ),
        ):
            result = ios_actions.fetch(
                version="0.1.6",
                ref="master",
                repo="org/repo",
                engine_out=engine_out,
                run_id=None,
                timeout=60.0,
                poll_seconds=1.0,
                request_id="req-test",
                expected_sha=self.identity.git_sha,
                build_number=106,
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
        self.assertEqual(saved["version"], "0.1.6")
        leftovers = sorted(p.name for p in run_id_out.parent.iterdir())
        self.assertEqual(leftovers, [run_id_out.name])

    def test_workflow_matches_helper_contract(self) -> None:
        workflow = (REPO_ROOT / ".github/workflows/ios-shell-unsigned.yml").read_text(
            encoding="utf-8"
        )
        self.assertIn("run-name:", workflow)
        self.assertIn("inputs.request_id", workflow)
        self.assertIn("request_id:", workflow)
        self.assertIn("version:", workflow)
        self.assertIn(
            "name: ImoutoLife-${{ steps.version.outputs.version }}-shell-ios-arm64-unsigned",
            workflow,
        )
        self.assertIn("bash tools/package-shell-ios.sh", workflow)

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
