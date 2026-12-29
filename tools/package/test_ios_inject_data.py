#!/usr/bin/env python3
"""Regression tests for iOS IPA data injection and save-slot rejection."""

from __future__ import annotations

import contextlib
import hashlib
import io
import os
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


def make_macho_arm64(
    platform: int = 2, cpu: int = 0x0100000C, *, version: str = "0.1.5",
    source_id: str | None = None,
) -> bytes:
    source_id = source_id or f"imouto/{ios_inject_data.build_manifest.git_sha(REPO_ROOT, clean=False)}/{version}/"
    commands_size = 72 + 24 + 24
    entry = 32 + commands_size
    payload = b"\x1f\x20\x03\xd5" + source_id.encode("ascii") + b"\0"
    header = struct.pack("<8I", 0xFEEDFACF, cpu, 0, 2, 3, commands_size, 0, 0)
    segment = struct.pack("<II16sQQQQiiII", 0x19, 72, b"__TEXT", 0x100000000,
                          4096, 0, entry + len(payload), 5, 5, 0, 0)
    build = struct.pack("<6I", 0x32, 24, platform, 15 << 16, 18 << 16, 0)
    main = struct.pack("<IIQQ", 0x80000028, 24, entry, 0)
    return header + segment + build + main + payload


def make_staged_data(data: Path) -> Path:
    for entry in ios_inject_data.release_data.read_manifest(ios_inject_data.MANIFEST_PATH):
        if ios_inject_data.release_data.top_level(entry) in ios_inject_data.release_data.MEDIA_PREFIXES:
            continue
        path = data / entry
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"fixture")
    (data / "media.pak").write_bytes(b"media")
    (data / "Save").mkdir()
    (data / "Save" / "System.sav").write_bytes(b"System")
    return data


def synthetic_system():
    return mock.patch.object(ios_inject_data.build_manifest, "RETAIL_SYSTEM",
                             hashlib.sha256(b"System").hexdigest())


def run_fixture_cli(*args: str) -> subprocess.CompletedProcess[str]:
    stdout, stderr = io.StringIO(), io.StringIO()
    with synthetic_system(), mock.patch.object(sys, "argv", ["ios_inject_data.py", *args]), \
            contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
        try:
            ios_inject_data.main()
            code = 0
        except SystemExit as exc:
            code = exc.code
    return subprocess.CompletedProcess(args, code, stdout.getvalue(), stderr.getvalue())


class IosInjectDataTests(unittest.TestCase):
    def setUp(self) -> None:
        env = mock.patch.object(os, "environ", {
            **os.environ, "IMOUTO_BUILD_ID": "", "IMOUTO_IOS_BUILD_NUMBER": "",
        })
        env.start()
        self.addCleanup(env.stop)
        scratch_root = REPO_ROOT / "work" / "out"
        scratch_root.mkdir(parents=True, exist_ok=True)
        self._temporary = tempfile.TemporaryDirectory(
            prefix="test-ios-inject-", dir=scratch_root
        )
        self.root = Path(self._temporary.name)

    def tearDown(self) -> None:
        self._temporary.cleanup()

    def make_engine_ipa(
        self, name: str = "ImoutoLife-0.1.5-shell-ios-arm64-unsigned.ipa", *, version: str = "0.1.5",
        overrides: dict | None = None, executable: bytes | None = None,
        mode: int = 0o100755, assets: bytes = b"ASSETS",
    ) -> Path:
        ipa = self.root / name
        landscape = [
            "UIInterfaceOrientationLandscapeLeft",
            "UIInterfaceOrientationLandscapeRight",
        ]
        plist = {
            "CFBundleExecutable": "ImoutoLife",
            "CFBundleIdentifier": "com.inusuku.imoutolife",
            "CFBundleShortVersionString": version.split("-", 1)[0],
            "CFBundleVersion": "1",
            "CFBundleIconName": "AppIcon",
            "CFBundlePackageType": "APPL",
            "LSRequiresIPhoneOS": True,
            "MinimumOSVersion": "15.0",
            "CADisableMinimumFrameDurationOnPhone": True,
            "UISupportedInterfaceOrientations": landscape,
            "UISupportedInterfaceOrientations~ipad": landscape,
            "UIFileSharingEnabled": True,
            "LSSupportsOpeningDocumentsInPlace": True,
        }
        plist.update(overrides or {})
        with zipfile.ZipFile(ipa, "w") as archive:
            for name, content in (("Info.plist", plistlib.dumps(plist)), ("Assets.car", assets)):
                info = zipfile.ZipInfo(f"Payload/ImoutoLife.app/{name}")
                info.create_system = 3
                info.external_attr = 0o100644 << 16
                archive.writestr(info, content)
            exe_info = zipfile.ZipInfo("Payload/ImoutoLife.app/ImoutoLife", (2026, 1, 1, 0, 0, 0))
            exe_info.create_system = 3
            exe_info.external_attr = mode << 16
            exe_info.compress_type = zipfile.ZIP_DEFLATED
            archive.writestr(exe_info, executable or make_macho_arm64(version=version))
        return ipa

    def make_data_dir(self) -> Path:
        return make_staged_data(self.root / "Data")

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

    def test_input_shell_must_match_device_version_and_metadata(self) -> None:
        left = ["UIInterfaceOrientationLandscapeLeft"]
        cases = [
            ("CFBundleShortVersionString", {"version": "0.1.6"}),
            ("CFBundleVersion", {"overrides": {"CFBundleVersion": "old"}}),
            ("identifier", {"overrides": {"CFBundleIdentifier": "example.other"}}),
            ("Unix executable", {"mode": 0o100644}),
            ("arm64", {"executable": make_macho_arm64(cpu=0x01000007)}),
            ("iOS device", {"executable": make_macho_arm64(platform=7)}),
            ("truncated", {"executable": make_macho_arm64()[:40]}),
            ("segment bounds", {"executable": make_macho_arm64()[:-1]}),
            ("Assets.car", {"assets": b"", "overrides": {"CFBundleIcons": {"x": True}}}),
            ("UIFileSharingEnabled", {"overrides": {"UIFileSharingEnabled": False}}),
            ("LSSupportsOpeningDocumentsInPlace", {"overrides": {"LSSupportsOpeningDocumentsInPlace": False}}),
            ("UISupportedInterfaceOrientations", {"overrides": {"UISupportedInterfaceOrientations": left}}),
            ("~ipad", {"overrides": {"UISupportedInterfaceOrientations~ipad": left}}),
        ]
        data = self.make_data_dir()
        output = self.root / "ImoutoLife-0.1.5-shell-ios-arm64-full.ipa"
        for message, params in cases:
            with self.subTest(message=message):
                ipa = self.make_engine_ipa(**params)
                result = run_fixture_cli(str(ipa), str(data), "--out", str(output))
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(message, result.stderr)
                self.assertFalse(output.exists())

    def test_candidate_filename_keeps_prerelease_identity(self) -> None:
        source = self.root / "ImoutoLife-0.2.0-rc1-shell-ios-arm64-unsigned.ipa"
        destination = self.root / "ImoutoLife-0.2.0-rc1-shell-ios-arm64-full.ipa"
        self.assertEqual(ios_inject_data.expected_package_version(source, destination), "0.2.0-rc1")
        with self.assertRaises(SystemExit), contextlib.redirect_stderr(io.StringIO()):
            ios_inject_data.expected_package_version(
                source, self.root / "ImoutoLife-0.2.0-rc2-shell-ios-arm64-full.ipa"
            )

    def test_text_segment_and_arm64_entry_bounds(self) -> None:
        original = make_macho_arm64()
        segment = 32
        main = segment + 72 + 24
        entry = struct.unpack_from("<Q", original, main + 8)[0]
        for label, field, value, message in (
            ("empty virtual segment", segment + 32, 0, "segment bounds"),
            ("undersized virtual segment", segment + 32, len(original) - 1, "segment bounds"),
            ("overflowing virtual segment", segment + 24, (1 << 64) - 4, "segment bounds"),
            ("non-executable maximum", segment + 56, 1, "__TEXT"),
            ("one byte left", segment + 48, entry + 1, "LC_MAIN"),
            ("three bytes left", segment + 48, entry + 3, "LC_MAIN"),
            ("misaligned entry", main + 8, entry + 1, "LC_MAIN"),
        ):
            with self.subTest(case=label):
                binary = bytearray(original)
                struct.pack_into("<I" if field == segment + 56 else "<Q", binary, field, value)
                errors = io.StringIO()
                with self.assertRaises(SystemExit), contextlib.redirect_stderr(errors):
                    ios_inject_data.check_device_binary(bytes(binary))
                self.assertIn(message, errors.getvalue())
        binary = bytearray(original)
        struct.pack_into("<Q", binary, segment + 48, entry + 4)
        binary[entry:entry + 4] = b"abcd"
        ios_inject_data.check_device_binary(bytes(binary))

    def test_nonstandard_names_require_an_external_candidate_version(self) -> None:
        version = "0.2.0-rc1"
        ipa = self.make_engine_ipa("engine.ipa", version=version)
        output = self.root / "out.ipa"
        data = self.make_data_dir()
        args = [str(ipa), str(data), "--out", str(output)]
        with mock.patch.object(ios_inject_data, "audit_engine") as audit:
            missing = run_fixture_cli(*args)
            audit.assert_not_called()
        self.assertNotEqual(missing.returncode, 0)
        self.assertIn("--expected-version", missing.stderr)
        self.assertFalse(output.exists())

        explicit = run_fixture_cli(*args, "--expected-version", version)
        self.assertEqual(explicit.returncode, 0, msg=explicit.stderr)
        self.assertIn(f"IOS_SHELL_OK version={version}", explicit.stdout)
        self.assertIn("IOS_FULL_OK", explicit.stdout)
        head = ios_inject_data.build_manifest.git_sha(REPO_ROOT, clean=False)
        os.environ["IMOUTO_BUILD_ID"] = f"imouto/{head}/{version}/"
        verified = run_fixture_cli(*args, "--force")
        self.assertEqual(verified.returncode, 0, msg=verified.stderr)
        self.assertIn(f"IOS_SHELL_OK version={version}", verified.stdout)
        self.assertIn("IOS_FULL_OK", verified.stdout)

    def test_candidate_conflicts_never_replace_existing_ipa(self) -> None:
        head = ios_inject_data.build_manifest.git_sha(REPO_ROOT, clean=False)
        other = ("0" if head[0] != "0" else "1") + head[1:]
        rc1, rc2 = "0.2.0-rc1", "0.2.0-rc2"
        data = self.make_data_dir()
        output = self.root / "out.ipa"
        output.write_bytes(b"previous")
        standard = f"ImoutoLife-{rc2}-shell-ios-arm64-unsigned.ipa"
        for case, name, sha, version, env_id, number, message in (
            ("binary version", "engine.ipa", head, rc2, "", "", "IMOUTO_BUILD_ID"),
            ("binary commit", "engine.ipa", other, rc1, "", "", "IMOUTO_BUILD_ID"),
            ("filename", standard, head, rc1, "", "", "conflicting"),
            ("environment version", "engine.ipa", head, rc1, f"imouto/{head}/{rc2}/", "", "conflicting"),
            ("environment commit", "engine.ipa", head, rc1, f"imouto/{other}/{rc1}/", "", "current commit"),
            ("build number", "engine.ipa", head, rc1, "", "2", "CFBundleVersion"),
        ):
            with self.subTest(case=case):
                os.environ["IMOUTO_BUILD_ID"] = env_id
                os.environ["IMOUTO_IOS_BUILD_NUMBER"] = number
                binary = make_macho_arm64(source_id=f"imouto/{sha}/{version}/")
                ipa = self.make_engine_ipa(name, version=rc1, executable=binary)
                result = run_fixture_cli(str(ipa), str(data), "--out", str(output),
                                         "--expected-version", rc1, "--force")
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(message, result.stderr)
                self.assertEqual(output.read_bytes(), b"previous")

    def test_rejects_preinjected_or_ambiguous_shell(self) -> None:
        data = self.make_data_dir()
        output = self.root / "full.ipa"
        for path in ("Data/", "data/Save/System.sav", "INFO.plist", "./duplicate", "extra.mobileprovision"):
            with self.subTest(member=path):
                ipa = self.make_engine_ipa()
                with zipfile.ZipFile(ipa, "a") as archive:
                    archive.writestr(f"Payload/ImoutoLife.app/{path}", b"")
                result = run_fixture_cli(str(ipa), str(data), "--out", str(output))
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse(output.exists())

    def test_rejects_incomplete_data_changed_system_or_invalid_font(self) -> None:
        data = self.make_data_dir()
        output = self.root / "full.ipa"
        ipa = self.make_engine_ipa()
        for entry, value, message in (
            ("BasicData/Game.dat", None, "missing staged files"),
            ("MapData/TitleMap.mps", None, "missing staged files"),
            ("Lolita.ttf", b"", "empty staged file"),
            ("media.pak", b"", "empty staged file"),
            ("Save/System.sav", b"local settings", "retail template"),
        ):
            with self.subTest(entry=entry):
                path = data / entry
                previous = path.read_bytes()
                if value is None:
                    path.unlink()
                else:
                    path.write_bytes(value)
                result = run_fixture_cli(str(ipa), str(data), "--out", str(output))
                path.write_bytes(previous)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(message, result.stderr)
                self.assertFalse(output.exists())
        result = run_fixture_cli(str(ipa), str(data), "--out", str(output),
                                 "--font", str(data / "Save/System.sav"))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("font", result.stderr)
        self.assertFalse(output.exists())

    def test_failed_final_audit_or_changed_executable_preserves_previous_full_ipa(self) -> None:
        data = self.make_data_dir()
        ipa = self.make_engine_ipa()
        output = self.root / "full.ipa"
        output.write_bytes(b"previous")
        args = [str(ipa), str(data), "--out", str(output), "--force"]
        with mock.patch.object(ios_inject_data.release_audit, "main", return_value=1):
            result = run_fixture_cli(*args)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("release audit rejected", result.stderr)
        self.assertEqual(output.read_bytes(), b"previous")

        copy = ios_inject_data.shutil.copyfileobj

        def change_binary(src, dst, length):
            copy(src, dst, length)
            if str(src.name).endswith("/ImoutoLife"):
                dst.write(b"altered")

        with mock.patch.object(ios_inject_data.shutil, "copyfileobj", side_effect=change_binary):
            result = run_fixture_cli(*args)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("injection changed", result.stderr)
        self.assertEqual(output.read_bytes(), b"previous")
        self.assertEqual(list(self.root.glob(".ios-inject-*")), [])

    def test_whitelist_drops_unlisted_files_and_keeps_allowed_extras(self) -> None:
        data = self.make_data_dir()
        (data / "unlisted.txt").write_text("do not ship\n", encoding="utf-8")

        with synthetic_system():
            files, directories = ios_inject_data.collect_data_entries(
                data, "Payload/ImoutoLife.app", None
            )

        self.assertNotIn("Payload/ImoutoLife.app/Data/unlisted.txt", files)
        self.assertTrue(
            {
                "Payload/ImoutoLife.app/Data/BasicData/DataBase.dat",
                "Payload/ImoutoLife.app/Data/media.pak",
                "Payload/ImoutoLife.app/Data/Save/System.sav",
            } <= set(files)
        )
        self.assertIn("Payload/ImoutoLife.app/Data", directories)
        self.assertIn("Payload/ImoutoLife.app/Data/BasicData", directories)

    def test_cli_injects_only_whitelisted_data_and_runs_release_audit(self) -> None:
        ipa = self.make_engine_ipa()
        data = self.make_data_dir()
        (data / "unlisted.txt").write_text("do not ship\n", encoding="utf-8")
        output = self.root / "full.ipa"

        result = run_fixture_cli(str(ipa), str(data), "--out", str(output))

        self.assertEqual(result.returncode, 0, msg=result.stderr)
        self.assertIn("RELEASE_AUDIT_OK", result.stdout)
        with zipfile.ZipFile(output) as archive:
            names = set(archive.namelist())
        self.assertIn("Payload/ImoutoLife.app/Data/BasicData/DataBase.dat", names)
        self.assertIn("Payload/ImoutoLife.app/Data/Save/System.sav", names)
        self.assertNotIn("Payload/ImoutoLife.app/Data/unlisted.txt", names)
        self.assertNotIn("Payload/ImoutoLife.app/Data/Save/SaveData01.sav", names)

    def test_desktop_fonts_excluded_while_lolita_kept(self) -> None:
        ipa = self.make_engine_ipa()
        data = self.make_data_dir()
        (data / "Lolita.ttf").write_bytes(b"lolita-font")
        (data / "◆GenJyuuGothicX-P-Bold.ttf").write_bytes(b"large-jp-font")
        (data / "07やさしさゴシックボールド.ttf").write_bytes(b"large-jp-font-2")

        with synthetic_system():
            files, _directories = ios_inject_data.collect_data_entries(
                data, "Payload/ImoutoLife.app", None
            )
        self.assertIn("Payload/ImoutoLife.app/Data/Lolita.ttf", files)
        self.assertNotIn("Payload/ImoutoLife.app/Data/◆GenJyuuGothicX-P-Bold.ttf", files)
        self.assertNotIn("Payload/ImoutoLife.app/Data/07やさしさゴシックボールド.ttf", files)

        output = self.root / "full-fonts.ipa"
        result = run_fixture_cli(str(ipa), str(data), "--out", str(output))
        self.assertEqual(result.returncode, 0, msg=result.stderr)
        self.assertIn("RELEASE_AUDIT_OK", result.stdout)
        with zipfile.ZipFile(output) as archive:
            names = set(archive.namelist())
        self.assertIn("Payload/ImoutoLife.app/Data/Lolita.ttf", names)
        self.assertNotIn("Payload/ImoutoLife.app/Data/◆GenJyuuGothicX-P-Bold.ttf", names)
        self.assertNotIn("Payload/ImoutoLife.app/Data/07やさしさゴシックボールド.ttf", names)

    def test_shell_ios_unsigned_full_ipa_passes_audit_and_streams_without_temp_leaks(self) -> None:
        ipa = self.make_engine_ipa("ImoutoLife-0.2.0-shell-ios-arm64-unsigned.ipa", version="0.2.0")
        data = self.make_data_dir()
        output = self.root / "ImoutoLife-0.2.0-shell-ios-arm64-unsigned-full.ipa"

        result = run_fixture_cli(str(ipa), str(data), "--out", str(output))

        self.assertEqual(result.returncode, 0, msg=result.stderr)
        self.assertIn("RELEASE_AUDIT_OK", result.stdout)
        leftovers = [
            p.name
            for p in self.root.iterdir()
            if p.name.endswith(".new") or p.name.endswith(".tmp") or p.name.startswith(".ios-inject-")
        ]
        self.assertEqual(leftovers, [])
        with zipfile.ZipFile(output) as archive:
            self.assertEqual(
                archive.getinfo("Payload/ImoutoLife.app/Data/media.pak").compress_type,
                zipfile.ZIP_STORED,
            )

    def test_write_data_streams_without_read_bytes(self) -> None:
        data = self.make_data_dir()
        with synthetic_system():
            files, directories = ios_inject_data.collect_data_entries(
                data, "Payload/ImoutoLife.app", None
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
                archive.read("Payload/ImoutoLife.app/Data/media.pak"), b"media"
            )
            self.assertEqual(
                archive.getinfo("Payload/ImoutoLife.app/Data/media.pak").compress_type,
                zipfile.ZIP_STORED,
            )


if __name__ == "__main__":
    unittest.main()
