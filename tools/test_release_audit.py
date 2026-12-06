#!/usr/bin/env python3
"""Focused tests for the release payload audit."""

from __future__ import annotations

import hashlib
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path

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


if __name__ == "__main__":
    unittest.main()
