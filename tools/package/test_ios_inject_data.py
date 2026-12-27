#!/usr/bin/env python3
"""Regression tests for iOS IPA data injection and save-slot rejection."""

from __future__ import annotations

import plistlib
import struct
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest import mock

PACKAGE_DIR = Path(__file__).resolve().parent
REPO_ROOT = PACKAGE_DIR.parents[1]
sys.path.insert(0, str(PACKAGE_DIR))

import ios_inject_data  # noqa: E402


def _make_macho_arm64() -> bytes:
    return struct.pack("<IIIIIIII", 0xFEEDFACF, 0x0100000C, 0, 2, 0, 0, 0, 0)


class IosInjectDataTests(unittest.TestCase):
    def setUp(self) -> None:
        scratch_root = REPO_ROOT / "work" / "out"
        scratch_root.mkdir(parents=True, exist_ok=True)
        self._temporary = tempfile.TemporaryDirectory(
            prefix="test-ios-inject-", dir=scratch_root
        )
        self.root = Path(self._temporary.name)

    def tearDown(self) -> None:
        self._temporary.cleanup()

    def make_engine_ipa(self, name: str = "engine.ipa") -> Path:
        ipa = self.root / name
        landscape = [
            "UIInterfaceOrientationLandscapeLeft",
            "UIInterfaceOrientationLandscapeRight",
        ]
        plist = {
            "CFBundleExecutable": "ImoutoLife",
            "CFBundleIdentifier": "com.inusuku.imoutolife",
            "CFBundleShortVersionString": "0.1.5",
            "CFBundleVersion": "1",
            "CFBundleIconName": "AppIcon",
            "CADisableMinimumFrameDurationOnPhone": True,
            "UISupportedInterfaceOrientations": landscape,
            "UISupportedInterfaceOrientations~ipad": landscape,
            "UIFileSharingEnabled": True,
            "LSSupportsOpeningDocumentsInPlace": True,
        }
        with zipfile.ZipFile(ipa, "w") as archive:
            archive.writestr("Payload/Test.app/Info.plist", plistlib.dumps(plist))
            archive.writestr("Payload/Test.app/Assets.car", b"ASSETS")
            exe_info = zipfile.ZipInfo("Payload/Test.app/ImoutoLife", (2026, 1, 1, 0, 0, 0))
            exe_info.create_system = 3
            exe_info.external_attr = (0o100755 & 0xFFFF) << 16
            exe_info.compress_type = zipfile.ZIP_DEFLATED
            archive.writestr(exe_info, _make_macho_arm64())
        return ipa

    def make_data_dir(self) -> Path:
        data = self.root / "Data"
        (data / "BasicData").mkdir(parents=True)
        (data / "BasicData" / "DataBase.dat").write_bytes(b"BasicData")
        (data / "media.pak").write_bytes(b"media")
        (data / "Save").mkdir()
        (data / "Save" / "System.sav").write_bytes(b"System")
        return data

    def run_cli(self, *args: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, str(PACKAGE_DIR / "ios_inject_data.py"), *args],
            capture_output=True,
            text=True,
            check=False,
        )

    def test_directory_with_savedata01_is_rejected_by_cli(self) -> None:
        ipa = self.make_engine_ipa()
        data = self.root / "polluted-data"
        (data / "BasicData").mkdir(parents=True)
        (data / "Save").mkdir()
        (data / "Save" / "SaveData01.sav").write_bytes(b"local save")
        output = self.root / "out.ipa"

        result = self.run_cli(str(ipa), str(data), "--out", str(output))

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("local numbered save", result.stderr)
        self.assertIn("Save/SaveData01.sav", result.stderr)
        self.assertFalse(output.exists())

    def test_whitelist_drops_unlisted_files_and_keeps_allowed_extras(self) -> None:
        data = self.make_data_dir()
        (data / "unlisted.txt").write_text("do not ship\n", encoding="utf-8")

        files, directories = ios_inject_data.collect_data_entries(
            data, "Payload/Test.app", None
        )

        self.assertEqual(
            set(files),
            {
                "Payload/Test.app/Data/BasicData/DataBase.dat",
                "Payload/Test.app/Data/media.pak",
                "Payload/Test.app/Data/Save/System.sav",
            },
        )
        self.assertIn("Payload/Test.app/Data", directories)
        self.assertIn("Payload/Test.app/Data/BasicData", directories)

    def test_cli_injects_only_whitelisted_data_and_runs_release_audit(self) -> None:
        ipa = self.make_engine_ipa()
        data = self.make_data_dir()
        (data / "unlisted.txt").write_text("do not ship\n", encoding="utf-8")
        output = self.root / "full.ipa"

        result = self.run_cli(str(ipa), str(data), "--out", str(output))

        self.assertEqual(result.returncode, 0, msg=result.stderr)
        self.assertIn("RELEASE_AUDIT_OK", result.stdout)
        with zipfile.ZipFile(output) as archive:
            names = set(archive.namelist())
        self.assertIn("Payload/Test.app/Data/BasicData/DataBase.dat", names)
        self.assertIn("Payload/Test.app/Data/Save/System.sav", names)
        self.assertNotIn("Payload/Test.app/Data/unlisted.txt", names)
        self.assertNotIn("Payload/Test.app/Data/Save/SaveData01.sav", names)

    def test_desktop_fonts_excluded_while_lolita_kept(self) -> None:
        ipa = self.make_engine_ipa()
        data = self.make_data_dir()
        (data / "Lolita.ttf").write_bytes(b"lolita-font")
        (data / "◆GenJyuuGothicX-P-Bold.ttf").write_bytes(b"large-jp-font")
        (data / "07やさしさゴシックボールド.ttf").write_bytes(b"large-jp-font-2")

        files, _directories = ios_inject_data.collect_data_entries(
            data, "Payload/Test.app", None
        )
        self.assertIn("Payload/Test.app/Data/Lolita.ttf", files)
        self.assertNotIn("Payload/Test.app/Data/◆GenJyuuGothicX-P-Bold.ttf", files)
        self.assertNotIn("Payload/Test.app/Data/07やさしさゴシックボールド.ttf", files)

        output = self.root / "full-fonts.ipa"
        result = self.run_cli(str(ipa), str(data), "--out", str(output))
        self.assertEqual(result.returncode, 0, msg=result.stderr)
        self.assertIn("RELEASE_AUDIT_OK", result.stdout)
        with zipfile.ZipFile(output) as archive:
            names = set(archive.namelist())
        self.assertIn("Payload/Test.app/Data/Lolita.ttf", names)
        self.assertNotIn("Payload/Test.app/Data/◆GenJyuuGothicX-P-Bold.ttf", names)
        self.assertNotIn("Payload/Test.app/Data/07やさしさゴシックボールド.ttf", names)

    def test_shell_ios_unsigned_full_ipa_passes_audit_and_streams_without_temp_leaks(self) -> None:
        ipa = self.make_engine_ipa("ImoutoLife-0.2.0-shell-ios-arm64-unsigned-full-src.ipa")
        data = self.make_data_dir()
        output = self.root / "ImoutoLife-0.2.0-shell-ios-arm64-unsigned-full.ipa"

        result = self.run_cli(str(ipa), str(data), "--out", str(output))

        self.assertEqual(result.returncode, 0, msg=result.stderr)
        self.assertIn("RELEASE_AUDIT_OK", result.stdout)
        leftovers = [
            p.name
            for p in self.root.iterdir()
            if p.name.endswith(".new") or p.name.endswith(".tmp")
        ]
        self.assertEqual(leftovers, [])
        with zipfile.ZipFile(output) as archive:
            self.assertEqual(
                archive.getinfo("Payload/Test.app/Data/media.pak").compress_type,
                zipfile.ZIP_STORED,
            )

    def test_write_data_streams_without_read_bytes(self) -> None:
        data = self.make_data_dir()
        files, directories = ios_inject_data.collect_data_entries(
            data, "Payload/Test.app", None
        )
        out_zip = self.root / "streamed.ipa"
        with mock.patch.object(
            Path, "read_bytes", side_effect=AssertionError("read_bytes must not be used")
        ):
            with zipfile.ZipFile(out_zip, "w", compression=zipfile.ZIP_DEFLATED) as archive:
                ios_inject_data.write_data(archive, files, directories)
        with zipfile.ZipFile(out_zip) as archive:
            self.assertIsNone(archive.testzip())
            self.assertEqual(
                archive.read("Payload/Test.app/Data/media.pak"), b"media"
            )
            self.assertEqual(
                archive.getinfo("Payload/Test.app/Data/media.pak").compress_type,
                zipfile.ZIP_STORED,
            )


if __name__ == "__main__":
    unittest.main()
