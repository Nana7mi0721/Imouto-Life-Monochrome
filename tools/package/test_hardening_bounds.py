#!/usr/bin/env python3
"""Targeted unit tests for packaging/audit size bounds, streaming, and script guards."""

from __future__ import annotations

import contextlib
import email.message
import hashlib
import io
import os
import plistlib
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest
import urllib.request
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
import ios_actions  # noqa: E402
import linux_bundle  # noqa: E402
import package_tui  # noqa: E402
import release_audit  # noqa: E402
import release_data  # noqa: E402
import windows_version_language as windows_pe  # noqa: E402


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
            dist_dir = fake_repo / "dist"
            dist_dir.mkdir(parents=True)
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
                f'DIST_ROOT="$(realpath -m -- "$REPO/dist")"\n'
                f'die() {{ echo "error: $*" >&2; exit 1; }}\n'
                f'{snippet}\n'
                f'require_under_work_out "staging" "$1"\n'
            )
            # Inside work/out/<sub/pkg> and dist/<ver>/<platform> succeed.
            ok_target = work_out / "stage" / "pkg"
            res_ok = subprocess.run(
                [bash, "-c", probe, "_", ok_target.as_posix()],
                capture_output=True, text=True, check=False,
            )
            self.assertEqual(res_ok.returncode, 0, msg=res_ok.stderr)
            ok_dist = dist_dir / "0.2.0" / "windows"
            res_dist_ok = subprocess.run(
                [bash, "-c", probe, "_", ok_dist.as_posix()],
                capture_output=True, text=True, check=False,
            )
            self.assertEqual(res_dist_ok.returncode, 0, msg=res_dist_ok.stderr)
            # work/out root and dist root themselves are rejected.
            res_root = subprocess.run(
                [bash, "-c", probe, "_", work_out.as_posix()],
                capture_output=True, text=True, check=False,
            )
            self.assertNotEqual(res_root.returncode, 0)
            self.assertIn("work/out root", res_root.stderr)
            res_dist_root = subprocess.run(
                [bash, "-c", probe, "_", dist_dir.as_posix()],
                capture_output=True, text=True, check=False,
            )
            self.assertNotEqual(res_dist_root.returncode, 0)
            self.assertIn("dist root", res_dist_root.stderr)
            # Outside dist and work/out is rejected.
            res_out = subprocess.run(
                [bash, "-c", probe, "_", outside.as_posix()],
                capture_output=True, text=True, check=False,
            )
            self.assertNotEqual(res_out.returncode, 0)
            self.assertIn("outside dist or work/out", res_out.stderr)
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


class PackageShellStreamingHashTests(unittest.TestCase):
    def test_zip_hash_uses_streaming_chunks_and_matches_sha256(self) -> None:
        raw = (REPO_ROOT / "tools" / "package-shell.sh").read_bytes()
        self.assertNotIn(b"\r\n", raw)
        script = raw.decode("utf-8")
        self.assertNotRegex(script, r"sha256\(\s*open\(")
        self.assertIsNone(re.search(r"open\([^\n]*\)\.read\(\)", script))

        marker = 'ZIP_HASH="$("$PYTHON_BIN" - "$(py_path "$ZIP_PATH")" <<\'PY\'\n'
        self.assertIn(marker, script)
        start = script.index(marker) + len(marker)
        end = script.index("\nPY\n", start)
        snippet = script[start:end]
        self.assertIn('with open(sys.argv[1], "rb") as', snippet)
        self.assertIn("1024 * 1024", snippet)

        payload = (b"imouto-stream-hash-" * 70000) + bytes(range(256))
        self.assertGreater(len(payload), 1024 * 1024)
        with tempfile.TemporaryDirectory() as tmp:
            zip_path = Path(tmp) / "sample.zip"
            with zipfile.ZipFile(zip_path, "w", compression=zipfile.ZIP_STORED) as zf:
                zf.writestr("payload.bin", payload)
            expected = hashlib.sha256(zip_path.read_bytes()).hexdigest()
            proc = subprocess.run(
                [sys.executable, "-", str(zip_path)],
                input=snippet.encode("utf-8"),
                capture_output=True,
                check=False,
                timeout=30,
            )
            self.assertEqual(proc.returncode, 0, msg=proc.stderr.decode("utf-8", "replace"))
            self.assertEqual(proc.stdout.decode("utf-8").strip(), expected)


class PackageTuiSecretRedactionTests(unittest.TestCase):
    def test_run_command_redacts_rayburst_secrets_sourced_from_env(self) -> None:
        secrets = {
            "LWSMF_RAYBURST_SECRET": "lwsmf-http-secret-7f3a9c",
            "LWSMF_RAYBURST_RPC_SECRET": "lwsmf-rpc-secret-4b2e81",
            "RAYBURST_RPC_SECRET": "rpc-secret-9d1c66",
            "RAYBURST_SECRET": "legacy-rayburst-secret-5e8b02",
        }
        captured_env: dict[str, str] = {}

        class FakeProc:
            def __init__(self, argv: list[str], **kwargs: object) -> None:
                captured_env.update(kwargs.get("env", {}))  # type: ignore[arg-type]
                self.stdout = io.StringIO(
                    f"lwsmf={secrets['LWSMF_RAYBURST_SECRET']}\n"
                    f"lwsmf_rpc={secrets['LWSMF_RAYBURST_RPC_SECRET']}\n"
                    f"rpc={secrets['RAYBURST_RPC_SECRET']}\n"
                    f"legacy={secrets['RAYBURST_SECRET']}\n"
                    "ordinary output line\n"
                )

            def wait(self, timeout: float | None = None) -> int:
                return 0

            def poll(self) -> int:
                return 0

        package_tui.platform.uname()
        with tempfile.TemporaryDirectory() as tmp:
            log_dir = Path(tmp) / "logs"
            cmd = package_tui.Command("custom", "test", ["python", "fake_tool.py"], False)
            out = io.StringIO()
            with (
                mock.patch.object(package_tui, "LOG_DIR", log_dir),
                mock.patch.dict(os.environ, secrets, clear=True),
                mock.patch.object(package_tui.subprocess, "Popen", side_effect=FakeProc) as popen_mock,
                contextlib.redirect_stdout(out),
            ):
                rc = package_tui.run_command(cmd, "redact-test")

            self.assertEqual(rc, 0)
            self.assertTrue(popen_mock.called)
            for key, value in secrets.items():
                self.assertEqual(captured_env.get(key), value)

            stdout_text = out.getvalue()
            logs = list(log_dir.glob("*.log"))
            self.assertEqual(len(logs), 1)
            log_text = logs[0].read_text(encoding="utf-8")
            for value in secrets.values():
                self.assertNotIn(value, stdout_text)
                self.assertNotIn(value, log_text)
            self.assertIn("<已隐藏>", stdout_text)
            self.assertIn("<已隐藏>", log_text)
            self.assertIn("ordinary output line", stdout_text)
            self.assertIn("ordinary output line", log_text)


class _FakeHttpResponse:
    def __init__(self, body: bytes, code: int, headers: dict[str, str], url: str) -> None:
        msg = email.message.Message()
        for key, value in headers.items():
            msg[key] = value
        self._body = body
        self.code = code
        self.msg = "Found" if code == 302 else "OK"
        self._headers = msg
        self._url = url
        self.closed = False

    def read(self) -> bytes:
        return self._body

    def info(self) -> email.message.Message:
        return self._headers

    def geturl(self) -> str:
        return self._url

    def close(self) -> None:
        self.closed = True

    def __enter__(self) -> "_FakeHttpResponse":
        return self

    def __exit__(self, *exc: object) -> bool:
        self.close()
        return False


class IosActionsApiUrlGuardTests(unittest.TestCase):
    def setUp(self) -> None:
        self.client = ios_actions.GitHubClient(
            "org/repo", ios_actions.Auth("test", "tok_hardening_test")
        )

    def test_request_json_rejects_non_github_api_urls_before_network(self) -> None:
        bad_urls = [
            "http://api.github.com/repos/x",
            "https://evil.example.com/repos/x",
            "https://api.github.com.evil.example/repos/x",
            "https://api.github.com\u0040evil.example/x",
            "http://evil.example/x",
            "https://api.github.com//evil.example/x",
            "https://api.github.com:8443/repos/x",
            "https://user\u0040127.0.0.1/repos/x",
            "https://api.github.com/repos/x\n",
            "https://api.github.com\\@evil.example/x",
            "//evil.example/x",
            "",
        ]
        with (
            mock.patch.object(ios_actions.urllib.request, "urlopen") as urlopen_mock,
            mock.patch.object(ios_actions.urllib.request, "build_opener") as opener_mock,
            mock.patch.object(ios_actions.urllib.request.OpenerDirector, "open") as director_open_mock,
        ):
            for url in bad_urls:
                with self.subTest(url=url):
                    with self.assertRaises(ios_actions.IosActionsError):
                        self.client.request_json("GET", url)
        urlopen_mock.assert_not_called()
        opener_mock.assert_not_called()
        director_open_mock.assert_not_called()

    def test_request_json_allows_official_urls_and_sends_auth_header(self) -> None:
        seen: list[tuple[str, dict[str, str], float | None]] = []

        def fake_open(opener: object, request: urllib.request.Request, timeout: float | None = None):
            seen.append((request.full_url, dict(request.header_items()), timeout))
            return _FakeHttpResponse(b'{"ok": true}', 200, {}, request.full_url)

        with mock.patch.object(ios_actions.urllib.request.OpenerDirector, "open", fake_open):
            for path in (
                "https://api.github.com/repos/org/repo/actions/runs/1",
                "/repos/org/repo/actions/runs/1",
            ):
                with self.subTest(path=path):
                    result = self.client.request_json("GET", path, timeout=12.0)
                    self.assertEqual(result, {"ok": True})

        self.assertEqual(len(seen), 2)
        for full_url, headers, timeout in seen:
            self.assertEqual(full_url, "https://api.github.com/repos/org/repo/actions/runs/1")
            self.assertEqual(timeout, 12.0)
            auth_values = [v for k, v in headers.items() if k.lower() == "authorization"]
            self.assertEqual(len(auth_values), 1)
            self.assertIn("tok_hardening_test", auth_values[0])

    def test_api_redirect_handler_blocks_external_location(self) -> None:
        handler = ios_actions._ApiOnlyRedirectHandler()
        auth_value = "Token " + "tok_header_test"
        req = urllib.request.Request(
            "https://api.github.com/repos/org/repo/actions/runs/1",
            headers={"Authorization": auth_value},
        )
        for location in (
            "https://evil.example.com/steal",
            "http://api.github.com/repos/x",
            "//evil.example.com/steal",
            "https://api.github.com//evil.example/x",
            "https://api.github.com.evil.example/x",
        ):
            with self.subTest(location=location):
                with self.assertRaises(ios_actions.IosActionsError):
                    handler.redirect_request(req, None, 302, "Found", {}, location)

        same = handler.redirect_request(
            req, None, 302, "Found", {}, "https://api.github.com/repos/org/repo/actions/runs/2"
        )
        self.assertIsNotNone(same)
        assert same is not None
        self.assertEqual(same.full_url, "https://api.github.com/repos/org/repo/actions/runs/2")
        self.assertEqual(same.get_header("Authorization"), auth_value)

    def test_request_json_redirect_state_machine_never_leaks_token_offsite(self) -> None:
        for location, expect_ok in (
            ("https://evil.example.com/steal", False),
            ("http://api.github.com/repos/org/repo/actions/runs/2", False),
            ("/repos/org/repo/actions/runs/2", True),
        ):
            with self.subTest(location=location):
                requested_urls: list[tuple[str, str | None]] = []

                def fake_https_open(handler_self: object, req: urllib.request.Request):
                    auth = req.get_header("Authorization")
                    requested_urls.append((req.full_url, auth))
                    if len(requested_urls) == 1:
                        return _FakeHttpResponse(
                            b"", 302, {"Location": location}, req.full_url
                        )
                    self.assertTrue(req.full_url.startswith("https://api.github.com/"))
                    return _FakeHttpResponse(b'{"ok": true}', 200, {}, req.full_url)

                with mock.patch.object(
                    urllib.request.HTTPSHandler, "https_open", fake_https_open
                ):
                    if expect_ok:
                        result = self.client.request_json(
                            "GET", "/repos/org/repo/actions/runs/1"
                        )
                        self.assertEqual(result, {"ok": True})
                    else:
                        with self.assertRaises(ios_actions.IosActionsError):
                            self.client.request_json(
                                "GET", "/repos/org/repo/actions/runs/1"
                            )

                self.assertGreaterEqual(len(requested_urls), 1)
                for full_url, auth in requested_urls:
                    self.assertTrue(full_url.startswith("https://api.github.com/"), full_url)
                    self.assertIsNotNone(auth)
                self.assertEqual(len(requested_urls), 2 if expect_ok else 1)


def _make_version_pe() -> bytearray:
    binary = bytearray(1024)
    binary[:2] = b"MZ"
    struct.pack_into("<I", binary, 0x3C, 0x40)
    struct.pack_into("<4sHH12xH2xH", binary, 0x40, b"PE\0\0", 0x8664, 1, 240, 0x20B)
    struct.pack_into("<II", binary, 0x58 + 112 + 16, 0x1000, 512)
    struct.pack_into("<IIII", binary, 0x58 + 240 + 8, 512, 0x1000, 512, 512)
    for offset, name, target in [(0, 16, 0x80000018), (24, 1, 0x80000030), (48, 0x0409, 72)]:
        struct.pack_into("<HII", binary, 512 + offset + 14, 1, name, target)
    struct.pack_into("<II", binary, 512 + 72, 0x1080, 160)
    binary[646:678] = "VS_VERSION_INFO\0".encode("utf-16le")
    struct.pack_into("<6I", binary, 680, 0xFEEF04BD, 0, 2, 0, 2, 0)
    binary[704:720] = f"{windows_pe.EN_US:04x}04b0".encode("utf-16le")
    struct.pack_into("<HH", binary, 728, windows_pe.EN_US, 0x04B0)
    return binary


class WindowsVersionLanguageBoundsTests(unittest.TestCase):
    def _assert_rejected(self, fn, *args) -> None:
        with contextlib.redirect_stderr(io.StringIO()):
            with self.assertRaises((SystemExit, struct.error)) as ctx:
                fn(*args)
        if isinstance(ctx.exception, SystemExit):
            self.assertNotEqual(ctx.exception.code, 0)

    def test_patch_rejects_oversized_sparse_file_without_opening(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            huge = Path(tmp) / "huge.exe"
            with huge.open("wb") as handle:
                handle.seek(windows_pe.MAX_PE_BYTES)
                handle.write(b"\0")
            self.assertGreater(huge.stat().st_size, windows_pe.MAX_PE_BYTES)

            with mock.patch.object(
                Path, "open", side_effect=AssertionError("must not open oversized PE")
            ):
                self._assert_rejected(windows_pe.patch, huge)
                with contextlib.redirect_stderr(io.StringIO()):
                    with mock.patch.object(
                        sys, "argv", ["windows_version_language.py", "--exe", str(huge)]
                    ):
                        with self.assertRaises(SystemExit) as ctx:
                            windows_pe.main()
                    self.assertNotEqual(ctx.exception.code, 0)

        with tempfile.TemporaryDirectory() as tmp:
            small = Path(tmp) / "small.exe"
            small.write_bytes(b"MZ" + b"\0" * 4096)
            with mock.patch.object(windows_pe, "MAX_PE_BYTES", 64):
                self._assert_rejected(windows_pe.patch, small)

    def test_u16_u32_reject_negative_and_out_of_range_offsets(self) -> None:
        buf = b"\x01\x02\x03\x04"
        self.assertEqual(windows_pe.u16(buf, 0), 0x0201)
        self.assertEqual(windows_pe.u32(buf, 0), 0x04030201)
        for offset in (-1, -100, 3, 4, 10**9):
            with self.subTest(u16=offset):
                with self.assertRaises(struct.error):
                    windows_pe.u16(buf, offset)
        for offset in (-1, -100, 1, 4, 5, 10**9):
            with self.subTest(u32=offset):
                with self.assertRaises(struct.error):
                    windows_pe.u32(buf, offset)

    def test_pe_file_rejects_malformed_headers_and_sections(self) -> None:
        valid = bytes(_make_version_pe())
        section_table = 0x58 + 240

        cases: list[tuple[str, bytes]] = [("truncated-dos", valid[:0x3F]), ("empty", b"")]
        bad_magic = bytearray(valid)
        bad_magic[:2] = b"ZM"
        cases.append(("bad-mz", bytes(bad_magic)))

        for label, pe_offset in (
            ("pe-at-eof", len(valid)),
            ("pe-beyond-eof", len(valid) + 64),
            ("pe-partial-header", len(valid) - 20),
            ("pe-huge", 0xFFFFFFF0),
        ):
            blob = bytearray(valid)
            struct.pack_into("<I", blob, 0x3C, pe_offset)
            cases.append((label, bytes(blob)))

        for label, opt_size in (
            ("opt-too-small-magic", 1),
            ("opt-too-small-datadir", 16),
            ("opt-size-beyond-eof", 0xFFFF),
        ):
            blob = bytearray(valid)
            struct.pack_into("<H", blob, 0x44 + 16, opt_size)
            cases.append((label, bytes(blob)))

        blob = bytearray(valid)
        struct.pack_into("<H", blob, 0x44 + 2, 2)
        cases.append(("section-table-past-eof", bytes(blob[: section_table + 40])))
        blob = bytearray(valid)
        struct.pack_into("<H", blob, 0x44 + 2, windows_pe.MAX_SECTIONS + 1)
        cases.append(("section-count-cap", bytes(blob)))

        blob = bytearray(valid)
        struct.pack_into("<I", blob, section_table + 20, len(valid) + 4096)
        cases.append(("raw-offset-maps-outside-file", bytes(blob)))

        blob = bytearray(valid)
        struct.pack_into("<I", blob, section_table + 8, 4096)
        struct.pack_into("<I", blob, section_table + 16, 4)
        struct.pack_into("<I", blob, 0x58 + 112 + 16, 0x1080)
        cases.append(("rva-delta-exceeds-raw-size", bytes(blob)))

        for label, data in cases:
            with self.subTest(case=label):
                self._assert_rejected(windows_pe.PeFile, data)
                with contextlib.redirect_stderr(io.StringIO()):
                    with self.assertRaises(build_manifest.ManifestError):
                        build_manifest._pe_version(data, "0.2.0")

    def test_rva_to_offset_and_resource_entries_bounds(self) -> None:
        valid = bytes(_make_version_pe())
        pe = windows_pe.PeFile(valid)
        self.assertEqual(pe.resource_offset, 512)
        self.assertEqual(len(list(pe.resource_entries(0))), 1)
        self._assert_rejected(pe.rva_to_offset, -1)
        self._assert_rejected(pe.rva_to_offset, 0x7FFFFFFF)

        self._assert_rejected(lambda: list(pe.resource_entries(-1)))
        self._assert_rejected(lambda: list(pe.resource_entries(pe.resource_size)))
        self._assert_rejected(lambda: list(pe.resource_entries(pe.resource_size + 64)))

        near_eof = bytearray(valid)
        struct.pack_into("<I", near_eof, 0x58 + 240 + 20, len(valid) - 4)
        pe_eof = windows_pe.PeFile(bytes(near_eof))
        self._assert_rejected(lambda: list(pe_eof.resource_entries(0)))

        overflow_count = bytearray(valid)
        struct.pack_into("<H", overflow_count, 512 + 12, 65535)
        struct.pack_into("<H", overflow_count, 512 + 14, 65535)
        pe_count = windows_pe.PeFile(bytes(overflow_count))
        self._assert_rejected(lambda: list(pe_count.resource_entries(0)))

        past_bytes = bytearray(valid)
        struct.pack_into("<H", past_bytes, 512 + 14, 200)
        pe_bytes = windows_pe.PeFile(bytes(past_bytes))
        self._assert_rejected(lambda: list(pe_bytes.resource_entries(0)))

        with contextlib.redirect_stderr(io.StringIO()):
            with self.assertRaises(build_manifest.ManifestError):
                build_manifest._pe_version(bytes(past_bytes), "0.2.0")

    def test_patch_version_data_and_checksum_bounds(self) -> None:
        data = bytearray(128)
        for start, size in ((-1, 16), (0, -4), (120, 16), (0, 129), (10**9, 16)):
            with self.subTest(start=start, size=size):
                self._assert_rejected(windows_pe.patch_version_data, data, start, size)

        valid = bytes(_make_version_pe())
        pe = windows_pe.PeFile(valid)
        pe.optional_offset = len(valid) - 66
        self._assert_rejected(windows_pe.update_checksum, bytearray(valid), pe)
        pe.optional_offset = -100
        self._assert_rejected(windows_pe.update_checksum, bytearray(valid), pe)

    def test_patch_valid_synthetic_pe_roundtrip_and_idempotent(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            exe = Path(tmp) / "sample.exe"
            original = bytes(_make_version_pe())
            exe.write_bytes(original)

            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                windows_pe.patch(exe)
            patched = exe.read_bytes()
            self.assertNotEqual(patched, original)
            self.assertEqual(len(patched), len(original))
            self.assertFalse((Path(tmp) / "sample.exe.new").exists())

            entry_offset = 512 + 48 + 16
            self.assertEqual(windows_pe.u32(patched, entry_offset), windows_pe.ZH_CN)
            version_offset = windows_pe.PeFile(patched).rva_to_offset(0x1080)
            self.assertEqual(version_offset, 640)
            block = patched[version_offset : version_offset + 160]
            self.assertEqual(
                block.count(f"{windows_pe.ZH_CN:04x}04b0".encode("utf-16le")), 1
            )
            self.assertEqual(
                block.count(struct.pack("<HH", windows_pe.ZH_CN, 0x04B0)), 1
            )
            self.assertNotIn(f"{windows_pe.EN_US:04x}04b0".encode("utf-16le"), block)
            checksum = windows_pe.u32(patched, 0x58 + 64)
            self.assertNotEqual(checksum, 0)
            arch, _ = build_manifest._pe_version(patched, "0.2.0")
            self.assertEqual(arch, "x86_64")

            with contextlib.redirect_stdout(io.StringIO()):
                windows_pe.patch(exe)
            self.assertEqual(exe.read_bytes(), patched)


if __name__ == "__main__":
    unittest.main()
