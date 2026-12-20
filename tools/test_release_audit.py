#!/usr/bin/env python3
"""Focused tests for the release payload audit."""

from __future__ import annotations

import hashlib
import sys
import tempfile
import time
import unittest
import zipfile
from pathlib import Path
from unittest import mock

TOOLS_DIR = Path(__file__).resolve().parent
REPO_ROOT = TOOLS_DIR.parent
sys.path.insert(0, str(TOOLS_DIR))

import release_audit  # noqa: E402


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    digest.update(path.read_bytes())
    return digest.hexdigest()


class ReleaseAuditTests(unittest.TestCase):
    def setUp(self) -> None:
        scratch_root = REPO_ROOT / "work" / "out"
        scratch_root.mkdir(parents=True, exist_ok=True)
        self._temporary = tempfile.TemporaryDirectory(
            prefix="test-release-audit-", dir=scratch_root
        )
        self.root = Path(self._temporary.name)

    def tearDown(self) -> None:
        self._temporary.cleanup()

    def make_windows_release(self) -> Path:
        release = self.root / "windows"
        (release / "bin").mkdir(parents=True)
        (release / "Data").mkdir()
        files = {
            "Imouto Life.exe": b"MZgame",
            "bin/wolf_gdext.dll": b"MZextension",
            "Data/media.pak": b"PAK",
            "README.txt": b"release readme\n",
            "按键功能指引.txt": b"hotkeys\n",
        }
        for relative, body in files.items():
            path = release / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(body)
        checksums = release / "checksums.txt"
        checksums.write_text(
            "\n".join(
                f"{sha256(release / relative)}  {relative}" for relative in files
            )
            + "\n",
            encoding="utf-8",
        )
        return release

    def audit(self, path: Path, platform: str) -> tuple[list[str], dict[str, int]]:
        errors: list[str] = []
        stats = {"files": 0, "bytes": 0, "archives": 0, "hashed": 0}
        release_audit._audit_path(path, platform, errors, stats)
        return errors, stats

    def test_clean_windows_release_and_checksums_pass(self) -> None:
        release = self.make_windows_release()

        errors, stats = self.audit(release, "windows")

        self.assertEqual(errors, [])
        self.assertGreaterEqual(stats["hashed"], 5)

    def test_slim_and_test_payloads_are_rejected(self) -> None:
        release = self.make_windows_release()
        (release / "old-slim.zip").write_bytes(b"PK")
        with zipfile.ZipFile(release / "bad.zip", "w") as archive:
            archive.writestr("tests/test_game.py", "print('test')\n")

        errors, _stats = self.audit(release, "windows")

        self.assertTrue(any("-slim" in error or "slim package" in error for error in errors))
        self.assertTrue(any("tests/test_game.py" in error for error in errors))

    def test_absolute_paths_and_bad_checksums_are_rejected(self) -> None:
        release = self.make_windows_release()
        (release / "README.txt").write_text(
            "leaked path E:\\Study\\private\\build\n", encoding="utf-8"
        )
        checksums = release / "checksums.txt"
        checksums.write_text(
            "0" * 64 + "  README.txt\n", encoding="utf-8"
        )

        errors, _stats = self.audit(release, "windows")

        self.assertTrue(any("absolute Windows path" in error for error in errors))
        self.assertTrue(any("checksum mismatch" in error for error in errors))

    def test_archive_text_entries_are_scanned(self) -> None:
        release = self.make_windows_release()
        contact = "person" + "@" + "private.test"
        with zipfile.ZipFile(release / "payload.zip", "w") as archive:
            archive.writestr("README.txt", f"contact {contact}\n")
            archive.writestr("Data/media.pak", b"PAK")

        errors, _stats = self.audit(release, "windows")

        self.assertTrue(any("personal email" in error for error in errors))

    def test_repo_scan_catches_docs_reviews_email_and_skips_mps_assets(self) -> None:
        reviews_dir = self.root / "docs" / "reviews"
        reviews_dir.mkdir(parents=True)
        addons_dir = self.root / "godot" / "addons" / "demo"
        addons_dir.mkdir(parents=True)

        leak = "person" + "@" + "private.test"
        (reviews_dir / "leak.md").write_text(f"author: {leak}\n", encoding="utf-8")
        (reviews_dir / "clean.md").write_text("map@SampleMapA.mps\n", encoding="utf-8")
        (addons_dir / "ignored.md").write_text(f"addon: {leak}\n", encoding="utf-8")

        tracked = [
            "docs/reviews/leak.md",
            "docs/reviews/clean.md",
            "godot/addons/demo/ignored.md",
        ]
        with mock.patch.object(release_audit, "_repo_files", return_value=tracked):
            errors = release_audit._repo_scan(self.root)

        self.assertEqual(len(errors), 1)
        self.assertIn("docs/reviews/leak.md", errors[0])
        self.assertIn("personal email", errors[0])

    def test_repo_scan_falls_back_to_safe_walk_without_git(self) -> None:
        repo = self.root / "nogit"
        (repo / "docs").mkdir(parents=True)
        (repo / "docs" / "clean.md").write_text("safe text\n", encoding="utf-8")
        leak = "person" + "@" + "private.test"
        (repo / "docs" / "leak.md").write_text(
            f"author: {leak}\n", encoding="utf-8"
        )
        for skipped in (".git", "target", "work", "__pycache__"):
            directory = repo / skipped
            directory.mkdir()
            (directory / "leak.md").write_text(
                f"author: {leak}\n", encoding="utf-8"
            )

        files = release_audit._repo_files(repo)
        self.assertEqual(files, ["docs/clean.md", "docs/leak.md"])

        errors = release_audit._repo_scan(repo)
        self.assertEqual(len(errors), 1)
        self.assertIn("docs/leak.md", errors[0])

        (repo / "docs" / "leak.md").unlink()
        self.assertEqual(release_audit._repo_scan(repo), [])

    def test_repo_scan_falls_back_when_git_ls_files_fails(self) -> None:
        repo = self.root / "broken-git"
        git_dir = repo / ".git"
        git_dir.mkdir(parents=True)
        (git_dir / "HEAD").write_text("ref: refs/heads/main\n", encoding="utf-8")
        (repo / "docs").mkdir()
        (repo / "docs" / "clean.md").write_text("safe text\n", encoding="utf-8")
        failed = mock.Mock(returncode=128, stdout="", stderr="fatal: not a git repository")
        with mock.patch.object(release_audit.subprocess, "run", return_value=failed):
            files = release_audit._repo_files(repo)
        self.assertEqual(files, ["docs/clean.md"])

    def test_verify_checksums_rejects_traversal_and_absolute_paths(self) -> None:
        outside = self.root / "escape.txt"
        outside.write_bytes(b"secret")
        outside_hash = sha256(outside)

        sub = self.root / "sub"
        sub.mkdir()
        manifest = sub / "checksums.txt"
        manifest.write_text(
            "\n".join(
                [
                    f"{outside_hash}  ../escape.txt",
                    f"{outside_hash}  /etc/passwd",
                    f"{outside_hash}  C:\\Windows\\win.ini",
                ]
            )
            + "\n",
            encoding="utf-8",
        )

        errors: list[str] = []
        stats = {"files": 0, "bytes": 0, "archives": 0, "hashed": 0}
        release_audit._verify_checksums(manifest, errors, stats)

        self.assertEqual(stats["hashed"], 0)
        self.assertEqual(len(errors), 3)
        self.assertTrue(all("invalid checksum path" in error for error in errors))

    def test_tscn_and_bat_windows_paths_are_rejected(self) -> None:
        release = self.make_windows_release()
        (release / "scene.tscn").write_text(
            '[ext_resource path="E:\\Study\\secret\\asset.png"]\n',
            encoding="utf-8",
        )
        (release / "launch.bat").write_text(
            "@echo off\nset SRC=C:\\Users\\alice\\Desktop\\data\n",
            encoding="utf-8",
        )

        errors, _stats = self.audit(release, "windows")

        self.assertTrue(any("scene.tscn:1: absolute Windows path" in e for e in errors))
        self.assertTrue(any("launch.bat:2: absolute Windows path" in e for e in errors))

    def test_adversarial_email_pattern_scans_in_linear_time(self) -> None:
        adversarial = "a@" + ("a." * 25000) + "1"
        errors: list[str] = []

        start = time.perf_counter()
        release_audit._scan_text(adversarial, "adversarial.txt", errors, repo=True)
        elapsed = time.perf_counter() - start

        self.assertLess(elapsed, 0.1)

    def test_export_pck_and_text_reject_dev_addon_markers(self) -> None:
        release = self.make_windows_release()
        padding = b"A" * (1024 * 1024 - 6)
        (release / "Imouto Life.pck").write_bytes(
            padding + b"addons/godot_ai" + b"B" * 16 + b"_mcp_game_helper"
        )
        (release / "project.godot").write_text(
            'name="_mcp_game_helper"\n', encoding="utf-8"
        )
        with zipfile.ZipFile(release / "extra.zip", "w") as archive:
            archive.writestr("nested.pck", b"GDPC\x00res://addons/godot_ai/plugin.cfg")

        errors, _stats = self.audit(release, "windows")

        self.assertTrue(any("Imouto Life.pck" in e and "addons/godot_ai" in e for e in errors))
        self.assertTrue(any("Imouto Life.pck" in e and "_mcp_game_helper" in e for e in errors))
        self.assertTrue(any("project.godot" in e and "_mcp_game_helper" in e for e in errors))
        self.assertTrue(any("nested.pck" in e and "addons/godot_ai" in e for e in errors))

    def test_ios_platform_requires_unique_app_with_basic_data(self) -> None:
        ios_dir = self.root / "ios"
        ios_dir.mkdir()
        good_ipa = ios_dir / "ImoutoLife-0.1.5-ios-arm64-unsigned.ipa"
        with zipfile.ZipFile(good_ipa, "w") as archive:
            archive.writestr("Payload/ImoutoLife.app/Info.plist", b"<plist/>")
            archive.writestr("Payload/ImoutoLife.app/Data/BasicData/Game.dat", b"dat")
        sums = ios_dir / "SHA256SUMS.txt"
        sums.write_text(f"{sha256(good_ipa)}  {good_ipa.name}\n", encoding="utf-8")

        errors, _stats = self.audit(ios_dir, "ios")
        self.assertEqual(errors, [])

        # Renamed engine-only IPA must fail.
        with zipfile.ZipFile(good_ipa, "w") as archive:
            archive.writestr("Payload/ImoutoLife.app/Info.plist", b"<plist/>")
        sums.write_text(f"{sha256(good_ipa)}  {good_ipa.name}\n", encoding="utf-8")
        errors, _stats = self.audit(ios_dir, "ios")
        self.assertTrue(any("BasicData" in e for e in errors))

        # Two .app bundles must fail.
        with zipfile.ZipFile(good_ipa, "w") as archive:
            archive.writestr("Payload/A.app/Data/BasicData/Game.dat", b"dat")
            archive.writestr("Payload/B.app/Data/BasicData/Game.dat", b"dat")
        sums.write_text(f"{sha256(good_ipa)}  {good_ipa.name}\n", encoding="utf-8")
        errors, _stats = self.audit(ios_dir, "ios")
        self.assertTrue(any("exactly one Payload/*.app" in e for e in errors))

    def test_large_text_archive_member_is_stream_scanned(self) -> None:
        release = self.make_windows_release()
        leak = "person" + "@" + "large.test"
        body = ("ok line\n" * 300_000) + f"contact {leak}\n"
        self.assertGreater(len(body.encode("utf-8")), 2 * 1024 * 1024)
        with zipfile.ZipFile(release / "big.zip", "w", zipfile.ZIP_DEFLATED) as archive:
            archive.writestr("big.txt", body)

        errors, _stats = self.audit(release, "windows")

        self.assertTrue(any("big.txt" in e and "personal email" in e for e in errors))


if __name__ == "__main__":
    unittest.main()
