#!/usr/bin/env python3
"""Targeted unit tests for packaging/audit size bounds, streaming, and script guards."""

from __future__ import annotations

import hashlib
import io
import os
import plistlib
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest import mock

PACKAGE_DIR = Path(__file__).resolve().parent
TOOLS_DIR = PACKAGE_DIR.parent
REPO_ROOT = TOOLS_DIR.parent
if str(PACKAGE_DIR) not in sys.path:
    sys.path.insert(0, str(PACKAGE_DIR))
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import android_data  # noqa: E402
import build_manifest  # noqa: E402
import linux_bundle  # noqa: E402
import release_audit  # noqa: E402
import release_data  # noqa: E402


def _scratch():
    root = REPO_ROOT / "work" / "out"
    root.mkdir(parents=True, exist_ok=True)
    return tempfile.TemporaryDirectory(prefix="test-hardening-", dir=root)


def _make_pck(entries: list[tuple[str, bytes]], *, version: int = 3) -> bytes:
    """Build a minimal valid Godot 4 (v3) standalone PCK blob."""
    header = bytearray(96)
    header[0:4] = b"GDPC"
    struct.pack_into("<I", header, 4, version)
    struct.pack_into("<I", header, 20, 0)  # flags
    file_base = 96
    body = bytearray()
    dir_entries = bytearray()
    dir_entries.extend(struct.pack("<I", len(entries)))
    for name, payload in entries:
        raw_name = name.encode("utf-8") + b"\x00"
        pad = (-len(raw_name)) % 4
        raw_name += b"\x00" * pad
        offset = len(body)
        body.extend(payload)
        dir_entries.extend(struct.pack("<I", len(raw_name)))
        dir_entries.extend(raw_name)
        dir_entries.extend(struct.pack("<QQ", offset, len(payload)))
        dir_entries.extend(hashlib.md5(payload).digest())
        dir_entries.extend(struct.pack("<I", 0))  # entry_flags
    directory_offset = file_base + len(body)
    struct.pack_into("<Q", header, 24, file_base)
    struct.pack_into("<Q", header, 32, directory_offset)
    return bytes(header) + bytes(body) + bytes(dir_entries)


def _make_embedded_pck(prefix: bytes, entries: list[tuple[str, bytes]]) -> bytes:
    pck = _make_pck(entries)
    # Embedded PCK footer: uint64 packed_size + b"GDPC"
    return prefix + pck + struct.pack("<Q4s", len(pck), b"GDPC")


def _make_macho_arm64(extra: bytes = b"") -> bytes:
    return struct.pack("<II24x", 0xFEEDFACF, 0x0100000C) + extra


def _make_fat_macho(slices: list[tuple[int, bytes]], *, fat64: bool = False) -> bytes:
    entry_size = 32 if fat64 else 20
    offset = 8 + len(slices) * entry_size
    headers = [struct.pack(">II", 0xCAFEBABF if fat64 else 0xCAFEBABE, len(slices))]
    body = bytearray()
    for cputype, data in slices:
        if fat64:
            headers.append(struct.pack(">IIQQII", cputype, 0, offset, len(data), 0, 0))
        else:
            headers.append(struct.pack(">IIIII", cputype, 0, offset, len(data), 0))
        body.extend(data)
        offset += len(data)
    return b"".join(headers) + bytes(body)


def _find_bash() -> str | None:
    candidate = shutil.which("bash")
    if candidate:
        return candidate
    git_bash = Path(r"D:\Program\Git\bin\bash.exe")
    if git_bash.is_file():
        return str(git_bash)
    return None


class BuildManifestBoundsTests(unittest.TestCase):
    def test_zip_bounded_read_rejects_oversized_member(self) -> None:
        with _scratch() as tmp:
            zpath = Path(tmp) / "test.zip"
            with zipfile.ZipFile(zpath, "w") as zf:
                zf.writestr("big.bin", b"A" * 64)
            with zipfile.ZipFile(zpath, "r") as zf:
                self.assertEqual(
                    build_manifest._read_zip_bounded(zf, "big.bin", 64, "test"),
                    b"A" * 64,
                )
                with self.assertRaisesRegex(build_manifest.ManifestError, "超出大小上限"):
                    build_manifest._read_zip_bounded(zf, "big.bin", 63, "test")

    def test_zip_bounded_read_detects_actual_stream_exceeding_limit(self) -> None:
        with _scratch() as tmp:
            zpath = Path(tmp) / "lie.zip"
            with zipfile.ZipFile(zpath, "w") as zf:
                zf.writestr("data.bin", b"small")
            with zipfile.ZipFile(zpath, "r") as zf:
                with mock.patch.object(zf, "open", return_value=io.BytesIO(b"B" * 32)):
                    with self.assertRaisesRegex(build_manifest.ManifestError, "实际解压大小超出上限"):
                        build_manifest._read_zip_bounded(zf, "data.bin", 16, "test")

    def test_file_bounded_read_rejects_oversized_file(self) -> None:
        with _scratch() as tmp:
            fpath = Path(tmp) / "setup.exe"
            fpath.write_bytes(b"X" * 100)
            self.assertEqual(
                len(build_manifest._read_file_bounded(fpath, 100, "NSIS 安装包")),
                100,
            )
            with self.assertRaisesRegex(build_manifest.ManifestError, "超出大小上限"):
                build_manifest._read_file_bounded(fpath, 99, "NSIS 安装包")

    def test_ios_executable_rejects_oversized_plist_and_binary(self) -> None:
        identity = build_manifest.Identity("0.2.0", "a" * 40, {"ios": 201})
        plist = plistlib.dumps(
            {
                "CFBundleIdentifier": "com.inusuku.imoutolife",
                "CFBundleExecutable": "ImoutoLife",
                "CFBundleShortVersionString": "0.2.0",
                "CFBundleVersion": "201",
            }
        )
        macho = _make_macho_arm64(identity.source_id.encode("ascii"))
        with _scratch() as tmp:
            ipa = Path(tmp) / "app.ipa"
            with zipfile.ZipFile(ipa, "w") as zf:
                zf.writestr("Payload/ImoutoLife.app/Info.plist", plist)
                zf.writestr("Payload/ImoutoLife.app/ImoutoLife", macho)
            with (
                zipfile.ZipFile(ipa, "r") as zf,
                mock.patch.object(build_manifest, "MAX_PLIST_BYTES", 16),
            ):
                with self.assertRaisesRegex(build_manifest.ManifestError, "Info.plist 超出大小上限"):
                    build_manifest.ios_executable(zf, identity)
            with (
                zipfile.ZipFile(ipa, "r") as zf,
                mock.patch.object(build_manifest, "MAX_EXECUTABLE_BYTES", 16),
            ):
                with self.assertRaisesRegex(build_manifest.ManifestError, "iOS 主程序 超出大小上限"):
                    build_manifest.ios_executable(zf, identity)

    def test_stream_zip_elf_hash_and_search_across_chunk_boundary(self) -> None:
        needle = b"imouto/" + b"a" * 40 + b"/0.2.0/"
        elf = b"\x7fELF\x02\x01\x01" + bytes(11) + struct.pack("<H", 183) + b"\x00" * 10 + needle + b"\x00" * 12
        with _scratch() as tmp:
            apk = Path(tmp) / "test.apk"
            with zipfile.ZipFile(apk, "w") as zf:
                zf.writestr("lib/arm64-v8a/libwolf_shell.so", elf)
            with (
                zipfile.ZipFile(apk, "r") as zf,
                mock.patch.object(build_manifest, "CHUNK_SIZE", 16),
            ):
                header, digest, found = build_manifest._stream_zip_elf_hash_and_search(
                    zf, "lib/arm64-v8a/libwolf_shell.so", 1024, "so", needle
                )
        self.assertEqual(header, elf[:64])
        self.assertEqual(digest, hashlib.sha256(elf).hexdigest())
        self.assertTrue(found)


class AndroidDataBoundsTests(unittest.TestCase):
    def test_parse_pck_entries_rejects_oversized_blob_and_entry_count(self) -> None:
        pck = _make_pck([("res://android_data/ok.txt", b"ok")])
        self.assertEqual(android_data.parse_pck_entries(pck, "ok.pck"), {"android_data/ok.txt"})
        with mock.patch.object(android_data, "MAX_PCK_BYTES", len(pck) - 1):
            with self.assertRaises(SystemExit):
                android_data.parse_pck_entries(pck, "big.pck")

        bad_count = bytearray(100)
        bad_count[0:4] = b"GDPC"
        struct.pack_into("<I", bad_count, 4, 3)
        struct.pack_into("<Q", bad_count, 32, 40)
        struct.pack_into("<I", bad_count, 40, android_data.MAX_PCK_ENTRIES + 1)
        with self.assertRaises(SystemExit):
            android_data.parse_pck_entries(bytes(bad_count), "many.pck")

    def test_verify_apk_rejects_oversized_pck_and_manifest(self) -> None:
        pck = _make_pck([("res://android_data/media.pak.blob.cfb", b"m")])
        manifest = b'{"files":["a.dat"],"file_count":1,"blob_suffix":".blob"}'
        with _scratch() as tmp:
            apk = Path(tmp) / "test.apk"
            with zipfile.ZipFile(apk, "w") as zf:
                zf.writestr("assets/game.pck", pck)
                zf.writestr("assets/android_data/android_data_manifest.json", manifest)
                zf.writestr("assets/android_data/Save/System.sav.blob", b"sys")
                zf.writestr("assets/android_data/a.dat.blob", b"a")
                zf.writestr("assets/bin/wolf_gdext.gdextension", b"ext")
            stderr = io.StringIO()
            with (
                mock.patch.object(android_data, "MAX_PCK_BYTES", len(pck) - 1),
                mock.patch.object(sys, "stderr", stderr),
            ):
                with self.assertRaises(SystemExit):
                    android_data.verify_apk(apk, require_so=False)
            self.assertIn("assets/game.pck exceeds size limit", stderr.getvalue())
            stderr = io.StringIO()
            with (
                mock.patch.object(android_data, "MAX_MANIFEST_BYTES", len(manifest) - 1),
                mock.patch.object(sys, "stderr", stderr),
            ):
                with self.assertRaises(SystemExit):
                    android_data.verify_apk(apk, require_so=False)
            self.assertIn("android_data_manifest.json exceeds size limit", stderr.getvalue())


class ReleaseAuditIosBoundsTests(unittest.TestCase):
    @staticmethod
    def _valid_plist(exec_name: str = "ImoutoLife") -> dict:
        return {
            "CFBundleExecutable": exec_name,
            "UISupportedInterfaceOrientations": ["UIInterfaceOrientationLandscapeLeft"],
            "UISupportedInterfaceOrientations~ipad": ["UIInterfaceOrientationLandscapeRight"],
            "CADisableMinimumFrameDurationOnPhone": True,
            "UIFileSharingEnabled": True,
            "LSSupportsOpeningDocumentsInPlace": True,
            "CFBundleIcons": {"CFBundlePrimaryIcon": {}},
        }

    def test_verify_ios_plist_and_executable_enforces_size_limits(self) -> None:
        plist_bytes = plistlib.dumps(self._valid_plist())
        macho = _make_macho_arm64(b"\x00" * 64)
        with _scratch() as tmp:
            ipa = Path(tmp) / "app.ipa"
            with zipfile.ZipFile(ipa, "w") as zf:
                zf.writestr("Payload/ImoutoLife.app/Info.plist", plist_bytes)
                info = zipfile.ZipInfo("Payload/ImoutoLife.app/ImoutoLife")
                info.external_attr = 0o100755 << 16
                zf.writestr(info, macho)
            with zipfile.ZipFile(ipa, "r") as zf:
                infos = {i.filename: i for i in zf.infolist()}
                errs: list[str] = []
                release_audit._verify_ios_plist_and_executable(
                    zf, infos, "Payload/ImoutoLife.app", "app.ipa", errs, kind_label="iOS IPA"
                )
                self.assertEqual(errs, [])

                errs = []
                with mock.patch.object(release_audit, "MAX_IOS_PLIST_BYTES", 16):
                    release_audit._verify_ios_plist_and_executable(
                        zf, infos, "Payload/ImoutoLife.app", "app.ipa", errs, kind_label="iOS IPA"
                    )
                self.assertTrue(any("Info.plist exceeds size limit" in e for e in errs), errs)

                errs = []
                with mock.patch.object(release_audit, "MAX_IOS_EXECUTABLE_BYTES", 16):
                    release_audit._verify_ios_plist_and_executable(
                        zf, infos, "Payload/ImoutoLife.app", "app.ipa", errs, kind_label="iOS IPA"
                    )
                self.assertTrue(any("exceeds size limit" in e for e in errs), errs)

    def test_verify_macho_arm64_stream_handles_thin_and_fat(self) -> None:
        x86 = struct.pack("<II24x", 0xFEEDFACF, 0x01000007)
        arm64 = _make_macho_arm64()
        cases = [
            ("thin-arm64", arm64, True),
            ("thin-x86", x86, False),
            ("fat32-arm64", _make_fat_macho([(0x01000007, x86), (0x0100000C, arm64)]), True),
            ("fat64-arm64", _make_fat_macho([(0x01000007, x86), (0x0100000C, arm64)], fat64=True), True),
            ("fat-x86-only", _make_fat_macho([(0x01000007, x86)]), False),
        ]
        for label, blob, expect_ok in cases:
            errs: list[str] = []
            release_audit._verify_macho_arm64_stream(io.BytesIO(blob), len(blob), label, errs)
            if expect_ok:
                self.assertEqual(errs, [], label)
            else:
                self.assertTrue(errs, label)


class ReleaseDataStreamingPckTests(unittest.TestCase):
    def test_verify_pck_streams_without_read_bytes(self) -> None:
        payload = b"hello-" + b"SECRET_MARKER" + b"-world"
        with _scratch() as tmp:
            pck = Path(tmp) / "game.pck"
            pck.write_bytes(_make_pck([("res://ok.txt", payload)]))
            exe = Path(tmp) / "game.exe"
            exe.write_bytes(_make_embedded_pck(b"MZ" + b"\x00" * 30, [("res://ok.txt", payload)]))

            with mock.patch.object(Path, "read_bytes", side_effect=AssertionError("read_bytes forbidden")):
                release_data.verify_pck(
                    None, ["res://forbidden/"], [], ["res://ok.txt"], pck=pck
                )
                release_data.verify_pck(
                    exe, ["res://forbidden/"], [], ["res://ok.txt"]
                )
                with mock.patch.object(release_data, "SCAN_CHUNK_SIZE", 8):
                    with self.assertRaises(SystemExit):
                        release_data.verify_pck(
                            None, [], [], ["res://ok.txt"], forbidden_bytes=["SECRET_MARKER"], pck=pck
                        )

    def test_verify_pck_enforces_entry_and_directory_caps(self) -> None:
        with _scratch() as tmp:
            pck = Path(tmp) / "game.pck"
            pck.write_bytes(
                _make_pck([("res://a.txt", b"1"), ("res://b.txt", b"2")])
            )
            with mock.patch.object(release_data, "MAX_PCK_ENTRIES", 1):
                with self.assertRaises(SystemExit):
                    release_data.verify_pck(None, [], [], [], pck=pck)
            with mock.patch.object(release_data, "MAX_PCK_DIRECTORY_BYTES", 32):
                with self.assertRaises(SystemExit):
                    release_data.verify_pck(None, [], [], [], pck=pck)


class LinuxBundleStreamingTests(unittest.TestCase):
    def test_read_enforces_max_bytes(self) -> None:
        with _scratch() as tmp:
            f = Path(tmp) / "blob.bin"
            f.write_bytes(b"Z" * 128)
            self.assertEqual(len(linux_bundle.read(f, max_bytes=128)), 128)
            with self.assertRaisesRegex(linux_bundle.Invalid, "size limit"):
                linux_bundle.read(f, max_bytes=127)

    def test_asset_copy_tar_and_pseudo_stream_in_chunks(self) -> None:
        content = b"0123456789abcdef" * 5
        with _scratch() as tmp:
            root = Path(tmp)
            src = root / "asset.dat"
            src.write_bytes(content)
            app = root / "AppDir"
            tar_path = root / "out.tar.gz"

            with mock.patch.object(linux_bundle, "CHUNK_SIZE", 16):
                entry = linux_bundle.asset(src)
                payload: dict[str, bytes | linux_bundle.Asset] = {
                    "AppRun": b"#!/bin/sh\n",
                    "usr/share/ImoutoLifeMonochrome/Data/asset.dat": entry,
                }
                linux_bundle.stage(app, payload)
                linux_bundle.verify_stage(app, payload)
                linux_bundle.make_tar(tar_path, "stem", payload)
                linux_bundle.verify_tar(tar_path, "stem", payload)

                # Pseudo listing check using Asset descriptor.
                pseudo_lines = [
                    "/ D 1 755 0 0",
                    "AppRun R 1 755 0 0 10 0 0",
                    "usr D 1 755 0 0",
                    "usr/share D 1 755 0 0",
                    "usr/share/ImoutoLifeMonochrome D 1 755 0 0",
                    "usr/share/ImoutoLifeMonochrome/Data D 1 755 0 0",
                    f"usr/share/ImoutoLifeMonochrome/Data/asset.dat R 1 644 0 0 {len(content)} 10 0",
                    "#",
                    "# START OF DATA - DO NOT MODIFY",
                    "#",
                    "",
                ]
                pseudo = "\n".join(pseudo_lines).encode("utf-8") + b"#!/bin/sh\n" + content
                linux_bundle.verify_pseudo(pseudo, payload)

                # Tampering source fails streaming copy verification.
                src.write_bytes(b"X" * len(content))
                with self.assertRaises(linux_bundle.Invalid):
                    linux_bundle.copy_asset(entry, root / "tampered.dat")


class GitignoreAndShellGuardTests(unittest.TestCase):
    def test_gitignore_contains_expected_patterns_without_duplicates(self) -> None:
        required = [
            "*.p12", "*.pfx", "*.pem", "*.key", "*.p8", "*.pk8",
            "*.cer", "*.csr", "*.p7b", "*.mobileprovision",
            ".env*", "key.properties", "local.properties",
            "*.dmg", "*.AppImage", "*.tar.gz", "*.zip", "*.dSYM", "*.app",
        ]
        lines = [
            line.strip()
            for line in (REPO_ROOT / ".gitignore").read_text(encoding="utf-8").splitlines()
            if line.strip() and not line.strip().startswith("#")
        ]
        for pattern in required:
            self.assertEqual(lines.count(pattern), 1, f"pattern {pattern!r} count mismatch")

    def test_package_shell_bash_syntax_valid(self) -> None:
        bash = _find_bash()
        if bash is None:
            self.skipTest("bash not available")
        res = subprocess.run(
            [bash, "-n", str(REPO_ROOT / "tools" / "package-shell.sh")],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(res.returncode, 0, msg=res.stderr)

    def test_package_shell_rejects_stage_dir_outside_work_out_and_symlinks(self) -> None:
        bash = _find_bash()
        if bash is None:
            self.skipTest("bash not available")
        with _scratch() as tmp:
            fake_repo = Path(tmp) / "repo"
            work_out = fake_repo / "work" / "out"
            work_out.mkdir(parents=True)
            outside = Path(tmp) / "outside"
            outside.mkdir()
            # Extract and exercise require_under_work_out directly from package-shell.sh.
            script = (REPO_ROOT / "tools" / "package-shell.sh").read_text(encoding="utf-8")
            start = script.index("is_windows_host()")
            end = script.index("cleanup()")
            snippet = script[start:end]
            probe = (
                f'set -euo pipefail\n'
                f'REPO="{fake_repo.as_posix()}"\n'
                f'WORK_OUT_ROOT="$(realpath -m -- "$REPO/work/out")"\n'
                f'die() {{ echo "error: $*" >&2; exit 1; }}\n'
                f'{snippet}\n'
                f'require_under_work_out "staging" "$1"\n'
            )
            # Inside work/out/<sub/pkg> succeeds.
            ok_target = work_out / "dist" / "pkg"
            res_ok = subprocess.run(
                [bash, "-c", probe, "_", ok_target.as_posix()],
                capture_output=True, text=True, check=False,
            )
            self.assertEqual(res_ok.returncode, 0, msg=res_ok.stderr)
            # work/out root itself is rejected.
            res_root = subprocess.run(
                [bash, "-c", probe, "_", work_out.as_posix()],
                capture_output=True, text=True, check=False,
            )
            self.assertNotEqual(res_root.returncode, 0)
            self.assertIn("work/out root", res_root.stderr)
            # Outside work/out is rejected.
            res_out = subprocess.run(
                [bash, "-c", probe, "_", outside.as_posix()],
                capture_output=True, text=True, check=False,
            )
            self.assertNotEqual(res_out.returncode, 0)
            self.assertIn("outside work/out", res_out.stderr)
            # Symlink target inside work/out is rejected.
            link = work_out / "link-pkg"
            try:
                link.symlink_to(ok_target, target_is_directory=True)
            except (OSError, NotImplementedError):
                return
            res_link = subprocess.run(
                [bash, "-c", probe, "_", link.as_posix()],
                capture_output=True, text=True, check=False,
            )
            self.assertNotEqual(res_link.returncode, 0)
            self.assertIn("symbolic link", res_link.stderr)


if __name__ == "__main__":
    unittest.main()
