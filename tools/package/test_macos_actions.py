#!/usr/bin/env python3
"""Unit tests for the macOS Actions -> local unsigned .app.zip orchestrator."""

from __future__ import annotations

import hashlib
import json
from pathlib import Path
import stat
import struct
import sys
import tempfile
import unittest
from unittest import mock
import zipfile

PACKAGE_DIR = Path(__file__).resolve().parent
if str(PACKAGE_DIR) not in sys.path:
    sys.path.insert(0, str(PACKAGE_DIR))

import macos_actions  # noqa: E402
import macos_bundle  # noqa: E402


SHA = "a" * 40
VER = "0.2.0"
IDENTITY = f"imouto/{SHA}/{VER}/"


def _sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _fake_macho(source: str = IDENTITY, target: int = 1, minimum: int = 11 << 16) -> bytes:
    payload = b"\x1f\x20\x03\xd5" + source.encode("ascii") + b"\0"
    start = 32 + 72 + 24 + 24
    header = struct.pack("<8I", 0xFEEDFACF, 0x0100000C, 0, 2, 3, start - 32, 0, 0)
    segment = struct.pack("<II16s4Q4I", 0x19, 72, b"__TEXT", 1 << 32,
                          4096, 0, start + len(payload), 5, 5, 0, 0)
    build = struct.pack("<6I", 0x32, 24, target, minimum, 15 << 16, 0)
    entry = struct.pack("<IIQQ", 0x80000028, 24, start, 0)
    return header + segment + build + entry + payload


class MacosActionsTests(unittest.TestCase):
    def test_build_request_validates_matching_run(self) -> None:
        req = macos_actions.MacosBuildRequest(
            ref="master", request_id="macos-test-1", version=VER, git_sha=SHA
        )
        run = {
            "id": 42,
            "path": ".github/workflows/macos-shell-build.yml",
            "event": "workflow_dispatch",
            "display_title": f"macos-shell-build macos-test-1 {VER}",
            "head_branch": "master",
            "head_sha": SHA,
        }
        req.validate_run(run, 42)
        for field, bad_value in (
            ("head_sha", "b" * 40),
            ("head_branch", "other"),
            ("display_title", "macos-shell-build wrong 0.2.0"),
            ("path", ".github/workflows/other.yml"),
            ("event", "push"),
        ):
            bad = dict(run, **{field: bad_value})
            with self.assertRaises(macos_actions.MacosActionsError, msg=field):
                req.validate_run(bad, 42)

    def test_verify_extracted_binary_validates_checksums_meta_and_macho(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            exe = _fake_macho()
            record = {
                "schema": "imouto-macos-build-v1",
                "target": macos_bundle.TARGET,
                "architecture": "arm64",
                "minimum_macos": macos_bundle.MINIMUM,
                "git_sha": SHA,
                "version": VER,
                "build_id": IDENTITY,
                "executable_sha256": _sha256(exe),
                "build_host_macos": "15.5",
                "sdk_version": "15.5",
                "linker_signed": True,
            }
            meta = (json.dumps(record) + "\n").encode("utf-8")
            (root / "wolf-shell").write_bytes(exe)
            (root / "wolf-shell").chmod(0o755)
            (root / "build.json").write_bytes(meta)
            (root / "SHA256SUMS.txt").write_text(
                f"{_sha256(exe)}  wolf-shell\n{_sha256(meta)}  build.json\n",
                encoding="utf-8",
            )
            verified = macos_actions.verify_extracted_binary(root, SHA, VER)
            self.assertTrue(verified["linker_signed"])

            # Wrong version rejected.
            with self.assertRaises(macos_actions.MacosActionsError):
                macos_actions.verify_extracted_binary(root, SHA, "0.2.1")

            # Tampered binary rejected via SHA256SUMS.txt.
            (root / "wolf-shell").write_bytes(b"tampered")
            with self.assertRaises(macos_actions.MacosActionsError):
                macos_actions.verify_extracted_binary(root, SHA, VER)

            # Wrong Mach-O platform (iOS target=2) rejected even with matching checksum.
            ios_exe = _fake_macho(target=2)
            bad_record = dict(record, executable_sha256=_sha256(ios_exe))
            bad_meta = (json.dumps(bad_record) + "\n").encode("utf-8")
            (root / "wolf-shell").write_bytes(ios_exe)
            (root / "wolf-shell").chmod(0o755)
            (root / "build.json").write_bytes(bad_meta)
            (root / "SHA256SUMS.txt").write_text(
                f"{_sha256(ios_exe)}  wolf-shell\n{_sha256(bad_meta)}  build.json\n",
                encoding="utf-8",
            )
            with self.assertRaises(macos_actions.MacosActionsError):
                macos_actions.verify_extracted_binary(root, SHA, VER)

    def test_pack_app_to_zip_preserves_unix_modes_and_compression(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            app = root / macos_bundle.APP
            (app / "Contents/MacOS").mkdir(parents=True)
            (app / "Contents/Resources/Data/BasicData").mkdir(parents=True)
            (app / macos_bundle.EXE).write_bytes(_fake_macho())
            (app / macos_bundle.PLIST).write_bytes(b"<plist/>")
            (app / macos_bundle.ICON).write_bytes(b"icns-data")
            (app / "Contents/Resources/Data/BasicData/CommonEvent.dat").write_bytes(b"data" * 100)
            (app / "Contents/Resources/Data/pic.png").write_bytes(b"png-bytes")

            out_zip = root / macos_actions.app_zip_name(VER)
            macos_actions.pack_app_to_zip(app, out_zip)
            macos_actions.verify_app_zip(out_zip)

            with zipfile.ZipFile(out_zip, "r") as zf:
                infos = {i.filename: i for i in zf.infolist()}
                exe = infos[f"{macos_bundle.APP}/{macos_bundle.EXE}"]
                self.assertEqual(exe.create_system, 3)
                self.assertEqual(stat.S_IMODE(exe.external_attr >> 16), 0o755)
                plist = infos[f"{macos_bundle.APP}/{macos_bundle.PLIST}"]
                self.assertEqual(stat.S_IMODE(plist.external_attr >> 16), 0o644)
                self.assertEqual(plist.compress_type, zipfile.ZIP_DEFLATED)
                png = infos[f"{macos_bundle.APP}/Contents/Resources/Data/pic.png"]
                self.assertEqual(png.compress_type, zipfile.ZIP_STORED)
                self.assertEqual(infos[f"{macos_bundle.APP}/Contents/MacOS/"].external_attr >> 16, stat.S_IFDIR | 0o755)

    def test_verify_final_dist_checks_checksums_and_zip(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            app = root / "stage" / macos_bundle.APP
            (app / "Contents/MacOS").mkdir(parents=True)
            (app / macos_bundle.EXE).write_bytes(_fake_macho())
            (app / macos_bundle.PLIST).write_bytes(b"<plist/>")
            out = root / "dist"
            out.mkdir()
            zname = macos_actions.app_zip_name(VER)
            macos_actions.pack_app_to_zip(app, out / zname)
            info_bytes = b'{"format":"unsigned-app-zip"}\n'
            (out / "build-info.json").write_bytes(info_bytes)
            zip_hash = _sha256((out / zname).read_bytes())
            info_hash = _sha256(info_bytes)
            (out / "SHA256SUMS.txt").write_text(
                f"{zip_hash}  {zname}\n{info_hash}  build-info.json\n",
                encoding="utf-8",
            )
            macos_actions.verify_final_dist(out, VER)

            (out / "build-info.json").write_bytes(b"tampered")
            with self.assertRaises(macos_actions.MacosActionsError):
                macos_actions.verify_final_dist(out, VER)

    def test_find_reusable_run_matches_sha_and_unexpired_artifact(self) -> None:
        client = mock.Mock()
        good_run = {
            "id": 202,
            "head_sha": SHA,
            "status": "completed",
            "conclusion": "success",
        }
        old_run = {
            "id": 101,
            "head_sha": "c" * 40,
            "status": "completed",
            "conclusion": "success",
        }
        artifact = {
            "id": 999,
            "name": macos_actions.binary_artifact_name(VER),
            "expired": False,
        }
        with (
            mock.patch.object(macos_actions.ios_actions, "_workflow_runs", return_value=[old_run, good_run]),
            mock.patch.object(macos_actions, "find_artifact", return_value=artifact),
        ):
            found = macos_actions.find_reusable_run(client, "o/r", SHA, VER)
        self.assertIs(found, good_run)

    def test_dry_run_does_not_dispatch_or_require_clean_git(self) -> None:
        with (
            mock.patch.object(macos_actions, "head_sha", return_value=SHA),
            mock.patch.object(macos_actions.ios_actions, "resolve_ref", return_value="master"),
            mock.patch.object(macos_actions.ios_actions, "parse_repo_slug", return_value="o/r"),
            mock.patch.object(macos_actions.macos_bundle, "source_files", return_value=(Path("System.sav"), set())),
            mock.patch.object(macos_actions, "fetch_binary_from_actions") as fetch_mock,
            mock.patch.object(macos_actions, "assemble_and_package") as pack_mock,
        ):
            rc = macos_actions.main(["--version", VER, "--dry-run"])
        self.assertEqual(rc, 0)
        fetch_mock.assert_not_called()
        pack_mock.assert_not_called()


if __name__ == "__main__":
    unittest.main()
