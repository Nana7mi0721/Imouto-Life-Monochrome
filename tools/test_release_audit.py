#!/usr/bin/env python3
"""Focused tests for the release payload audit."""

from __future__ import annotations

import hashlib
import plistlib
import struct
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

    @staticmethod
    def _make_pe(machine: int = 0x8664, pe_offset: int = 0x80) -> bytes:
        header = bytearray(pe_offset + 24)
        header[0:2] = b"MZ"
        struct.pack_into("<I", header, 0x3C, pe_offset)
        header[pe_offset : pe_offset + 4] = b"PE\x00\x00"
        struct.pack_into("<H", header, pe_offset + 4, machine)
        return bytes(header)

    @staticmethod
    def _make_elf(
        e_machine: int = 183, *, ei_class: int = 2, ei_data: int = 1
    ) -> bytes:
        endian = "<" if ei_data == 1 else ">"
        header = bytearray(64)
        header[0:4] = b"\x7fELF"
        header[4] = ei_class
        header[5] = ei_data
        header[6] = 1
        struct.pack_into(f"{endian}H", header, 18, e_machine)
        return bytes(header)

    def make_windows_release(self) -> Path:
        release = self.root / "windows"
        (release / "bin").mkdir(parents=True)
        (release / "Data").mkdir()
        files = {
            "Imouto Life.exe": self._make_pe(),
            "bin/wolf_gdext.dll": self._make_pe(),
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

        self.assertEqual(len(errors), 2, msg=errors)
        self.assertTrue(any("docs/reviews/leak.md" in e and "personal email" in e for e in errors))
        self.assertTrue(any("godot/addons/demo/ignored.md" in e and "personal email" in e for e in errors))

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

    @staticmethod
    def _make_macho_arm64() -> bytes:
        return struct.pack("<IIIIIIII", 0xFEEDFACF, 0x0100000C, 0, 2, 0, 0, 0, 0)

    @staticmethod
    def _make_macho_x86_64() -> bytes:
        return struct.pack("<IIIIIIII", 0xFEEDFACF, 0x01000007, 0, 2, 0, 0, 0, 0)

    @staticmethod
    def _make_fat_macho(
        slices: list[tuple[int, bytes]], *, fat64: bool = False
    ) -> bytes:
        entry_size = 32 if fat64 else 20
        offset = 8 + len(slices) * entry_size
        headers = [struct.pack(">II", 0xCAFEBABF if fat64 else 0xCAFEBABE, len(slices))]
        payloads: list[bytes] = []
        for cputype, blob in slices:
            if fat64:
                headers.append(struct.pack(">IIQQII", cputype, 0, offset, len(blob), 14, 0))
            else:
                headers.append(struct.pack(">IIIII", cputype, 0, offset, len(blob), 14))
            payloads.append(blob)
            offset += len(blob)
        return b"".join(headers) + b"".join(payloads)

    def _write_ios_ipa(
        self,
        ipa_path: Path,
        *,
        plist_overrides: dict[str, object] | None = None,
        omit_plist_keys: set[str] | None = None,
        exec_bytes: bytes | None = None,
        exec_mode: int = 0o100755,
        media_compress: int = zipfile.ZIP_STORED,
        extra_members: dict[str, bytes] | None = None,
        omit_members: set[str] | None = None,
    ) -> None:
        plist = self._ios_shell_plist(**(plist_overrides or {}))
        for key in omit_plist_keys or set():
            plist.pop(key, None)
        entries: list[tuple[str, bytes, int, int]] = [
            ("Payload/ImoutoLife.app/Info.plist", plistlib.dumps(plist), 0o100644, zipfile.ZIP_DEFLATED),
            ("Payload/ImoutoLife.app/Assets.car", b"ASSETS-CAR", 0o100644, zipfile.ZIP_STORED),
            (
                "Payload/ImoutoLife.app/ImoutoLife",
                exec_bytes if exec_bytes is not None else self._make_macho_arm64(),
                exec_mode,
                zipfile.ZIP_DEFLATED,
            ),
            ("Payload/ImoutoLife.app/Data/BasicData/Game.dat", b"dat", 0o100644, zipfile.ZIP_DEFLATED),
            ("Payload/ImoutoLife.app/Data/media.pak", b"PAK", 0o100644, media_compress),
            ("Payload/ImoutoLife.app/Data/Save/System.sav", b"sys", 0o100644, zipfile.ZIP_DEFLATED),
        ]
        for arcname, body in (extra_members or {}).items():
            entries.append((arcname, body, 0o100644, zipfile.ZIP_DEFLATED))
        omit = omit_members or set()
        with zipfile.ZipFile(ipa_path, "w") as archive:
            for arcname, body, mode, comp in entries:
                if arcname in omit:
                    continue
                info = zipfile.ZipInfo(arcname, date_time=(2026, 1, 1, 0, 0, 0))
                info.create_system = 3
                info.external_attr = (mode & 0xFFFF) << 16
                info.compress_type = comp
                archive.writestr(info, body)

    def test_ios_platform_requires_unique_app_with_basic_data(self) -> None:
        ios_dir = self.root / "ios"
        ios_dir.mkdir()
        good_ipa = ios_dir / "ImoutoLife-0.1.5-ios-arm64-unsigned.ipa"
        self._write_ios_ipa(good_ipa)
        sums = ios_dir / "SHA256SUMS.txt"
        sums.write_text(f"{sha256(good_ipa)}  {good_ipa.name}\n", encoding="utf-8")

        errors, _stats = self.audit(ios_dir, "ios")
        self.assertEqual(errors, [], msg=errors)

        # Renamed engine-only IPA must fail.
        self._write_ios_ipa(
            good_ipa, omit_members={"Payload/ImoutoLife.app/Data/BasicData/Game.dat"}
        )
        sums.write_text(f"{sha256(good_ipa)}  {good_ipa.name}\n", encoding="utf-8")
        errors, _stats = self.audit(ios_dir, "ios")
        self.assertTrue(any("BasicData" in e for e in errors), msg=errors)

        # Two .app bundles must fail.
        with zipfile.ZipFile(good_ipa, "w") as archive:
            archive.writestr("Payload/A.app/Data/BasicData/Game.dat", b"dat")
            archive.writestr("Payload/B.app/Data/BasicData/Game.dat", b"dat")
        sums.write_text(f"{sha256(good_ipa)}  {good_ipa.name}\n", encoding="utf-8")
        errors, _stats = self.audit(ios_dir, "ios")
        self.assertTrue(any("exactly one Payload/*.app" in e for e in errors), msg=errors)

    def test_large_text_archive_member_is_stream_scanned(self) -> None:
        release = self.make_windows_release()
        leak = "person" + "@" + "large.test"
        body = ("ok line\n" * 300_000) + f"contact {leak}\n"
        self.assertGreater(len(body.encode("utf-8")), 2 * 1024 * 1024)
        with zipfile.ZipFile(release / "big.zip", "w", zipfile.ZIP_DEFLATED) as archive:
            archive.writestr("big.txt", body)

        errors, _stats = self.audit(release, "windows")

        self.assertTrue(any("big.txt" in e and "personal email" in e for e in errors))

    @staticmethod
    def _make_staging_stamp(
        version: str, manifest_bytes: bytes, media_size: int
    ) -> bytes:
        digest = hashlib.sha256()
        digest.update(manifest_bytes)
        digest.update(b"\nmedia.pak\t")
        digest.update(str(media_size).encode("ascii"))
        digest.update(b"\n")
        return f"{version}-{digest.hexdigest()[:12]}\n".encode("utf-8")

    def _write_android_shell_apk(
        self,
        apk_path: Path,
        *,
        media_compress: int = zipfile.ZIP_STORED,
        media_bytes: bytes = b"WOLFPAK-media",
        manifest_bytes: bytes | None = None,
        stamp_bytes: bytes | None = None,
        extra_entries: dict[str, bytes] | None = None,
        omit: set[str] | None = None,
    ) -> None:
        omit = omit or set()
        if manifest_bytes is None:
            manifest_bytes = (
                b"# Generated by tools/package-shell-android.sh\n"
                b"Lolita.ttf\t12\n"
                b"Save/System.sav\t16\n"
            )
        if stamp_bytes is None:
            stamp_bytes = self._make_staging_stamp(
                "0.2.0-dev", manifest_bytes, len(media_bytes)
            )
        required_entries: list[tuple[str, bytes, int]] = [
            ("lib/arm64-v8a/libwolf_shell.so", self._make_elf(), zipfile.ZIP_DEFLATED),
            ("assets/Data/media.pak", media_bytes, media_compress),
            ("assets/Data/staging_manifest.txt", manifest_bytes, zipfile.ZIP_DEFLATED),
            ("assets/Data/.staging_stamp", stamp_bytes, zipfile.ZIP_DEFLATED),
            ("assets/Data/Save/System.sav", b"CLEAN-SYSTEM-SAV", zipfile.ZIP_DEFLATED),
            ("assets/Data/Lolita.ttf", b"LOLITA-FONT!", zipfile.ZIP_DEFLATED),
        ]
        with zipfile.ZipFile(apk_path, "w") as archive:
            for name, body, comp in required_entries:
                if name in omit:
                    continue
                archive.writestr(name, body, compress_type=comp)
            for name, body in (extra_entries or {}).items():
                archive.writestr(name, body, compress_type=zipfile.ZIP_DEFLATED)

    def test_android_shell_platform_passes_on_valid_apk_and_sums(self) -> None:
        shell_dir = self.root / "android-shell-ok"
        shell_dir.mkdir()
        apk = shell_dir / "ImoutoLife-0.2.0-dev-shell-android-arm64.apk"
        self._write_android_shell_apk(apk)
        sums = shell_dir / "SHA256SUMS.txt"
        sums.write_text(f"{sha256(apk)}  {apk.name}\n", encoding="utf-8")

        errors, stats = self.audit(shell_dir, "android-shell")

        self.assertEqual(errors, [])
        self.assertEqual(stats["archives"], 1)
        self.assertEqual(stats["hashed"], 1)
        self.assertEqual(
            release_audit.main(["--dist", str(shell_dir), "--platform", "android-shell"]),
            0,
        )

    def test_android_shell_platform_fails_when_apk_or_sums_missing(self) -> None:
        # Missing APK (even if SHA256SUMS.txt exists or a non-shell APK is present).
        no_apk_dir = self.root / "android-shell-no-apk"
        no_apk_dir.mkdir()
        wrong_apk = no_apk_dir / "ImoutoLife-0.2.0-android-arm64.apk"
        self._write_android_shell_apk(wrong_apk)
        (no_apk_dir / "SHA256SUMS.txt").write_text(
            f"{sha256(wrong_apk)}  {wrong_apk.name}\n", encoding="utf-8"
        )
        errors, _stats = self.audit(no_apk_dir, "android-shell")
        self.assertTrue(
            any("Android shell release has no arm64 APK" in e for e in errors),
            msg=errors,
        )

        # Missing SHA256SUMS.txt.
        no_sums_dir = self.root / "android-shell-no-sums"
        no_sums_dir.mkdir()
        apk = no_sums_dir / "ImoutoLife-0.2.0-dev-shell-android-arm64.apk"
        self._write_android_shell_apk(apk)
        errors, _stats = self.audit(no_sums_dir, "android-shell")
        self.assertTrue(
            any("Android shell release missing: SHA256SUMS.txt" in e for e in errors),
            msg=errors,
        )

    def test_android_shell_platform_rejects_apk_rule_violations(self) -> None:
        cases = (
            (
                "forbidden-savedata",
                {"extra_entries": {"assets/Data/Save/SaveData01.sav": b"DIRTY"}},
                "forbidden save artifact",
            ),
            (
                "forbidden-prev-and-bg",
                {
                    "extra_entries": {
                        "assets/Data/Save/System.sav.prev": b"PREV",
                        "assets/Data/Save/_bg_resume.sav": b"BG",
                    }
                },
                "forbidden save artifact",
            ),
            (
                "excluded-desktop-font",
                {
                    "extra_entries": {
                        "assets/Data/◆GenJyuuGothicX-P-Bold.ttf": b"BIGFONT"
                    }
                },
                "excluded desktop font",
            ),
            (
                "compressed-media-pak",
                {"media_compress": zipfile.ZIP_DEFLATED},
                "must be uncompressed (STORE)",
            ),
            (
                "missing-native-so",
                {"omit": {"lib/arm64-v8a/libwolf_shell.so"}},
                "missing non-empty lib/arm64-v8a/libwolf_shell.so",
            ),
        )
        for name, kwargs, expected_error in cases:
            with self.subTest(case=name):
                out = self.root / f"android-shell-{name}"
                out.mkdir()
                apk = out / "ImoutoLife-0.2.0-dev-shell-android-arm64.apk"
                self._write_android_shell_apk(apk, **kwargs)
                (out / "SHA256SUMS.txt").write_text(
                    f"{sha256(apk)}  {apk.name}\n", encoding="utf-8"
                )
                errors, _stats = self.audit(out, "android-shell")
                self.assertTrue(
                    any(expected_error in e for e in errors),
                    msg=f"expected {expected_error!r} in {errors}",
                )

    def test_android_shell_staging_manifest_and_stamp_validation(self) -> None:
        # Positive case with nested BasicData asset declared in manifest.
        ok_dir = self.root / "android-shell-manifest-ok"
        ok_dir.mkdir()
        game_dat = b"GAME-DAT-PAYLOAD"
        manifest_ok = (
            b"# Generated by tools/package-shell-android.sh\n"
            b"BasicData/Game.dat\t16\n"
            b"Lolita.ttf\t12\n"
            b"Save/System.sav\t16\n"
        )
        ok_apk = ok_dir / "ImoutoLife-0.2.0-dev-shell-android-arm64.apk"
        self._write_android_shell_apk(
            ok_apk,
            manifest_bytes=manifest_ok,
            extra_entries={"assets/Data/BasicData/Game.dat": game_dat},
        )
        (ok_dir / "SHA256SUMS.txt").write_text(
            f"{sha256(ok_apk)}  {ok_apk.name}\n", encoding="utf-8"
        )
        errors, _stats = self.audit(ok_dir, "android-shell")
        self.assertEqual(errors, [])

        bad_cases = (
            (
                "manifest-missing-declared-asset",
                {
                    "manifest_bytes": (
                        b"# manifest\n"
                        b"BasicData/Game.dat\t16\n"
                        b"Lolita.ttf\t12\n"
                        b"Save/System.sav\t16\n"
                    )
                },
                "declared asset missing from APK: assets/Data/BasicData/Game.dat",
            ),
            (
                "manifest-size-mismatch",
                {
                    "manifest_bytes": (
                        b"# manifest\n"
                        b"Lolita.ttf\t999\n"
                        b"Save/System.sav\t16\n"
                    )
                },
                "asset size mismatch for assets/Data/Lolita.ttf: manifest=999, apk=12",
            ),
            (
                "manifest-missing-tab",
                {
                    "manifest_bytes": (
                        b"# manifest\n"
                        b"Lolita.ttf\n"
                        b"Save/System.sav\t16\n"
                    )
                },
                "malformed entry",
            ),
            (
                "manifest-non-numeric-size",
                {
                    "manifest_bytes": (
                        b"# manifest\n"
                        b"Lolita.ttf\tabc\n"
                        b"Save/System.sav\t16\n"
                    )
                },
                "invalid byte size for Lolita.ttf",
            ),
            (
                "manifest-path-traversal",
                {
                    "manifest_bytes": (
                        b"# manifest\n"
                        b"../evil.dat\t4\n"
                        b"Lolita.ttf\t12\n"
                        b"Save/System.sav\t16\n"
                    )
                },
                "invalid segment",
            ),
            (
                "manifest-duplicate-entry",
                {
                    "manifest_bytes": (
                        b"# manifest\n"
                        b"Lolita.ttf\t12\n"
                        b"Lolita.ttf\t12\n"
                        b"Save/System.sav\t16\n"
                    )
                },
                "duplicate manifest entry: Lolita.ttf",
            ),
            (
                "manifest-forbidden-meta-entry",
                {
                    "manifest_bytes": (
                        b"# manifest\n"
                        b"media.pak\t13\n"
                        b"Lolita.ttf\t12\n"
                        b"Save/System.sav\t16\n"
                    )
                },
                "forbidden meta entry in manifest: media.pak",
            ),
            (
                "manifest-comments-only",
                {"manifest_bytes": b"# only comments\n\n"},
                "staging_manifest.txt contains no file entries",
            ),
            (
                "undeclared-data-asset",
                {
                    "extra_entries": {
                        "assets/Data/BasicData/Extra.dat": b"UNDECLARED"
                    }
                },
                "not declared in staging_manifest.txt: assets/Data/BasicData/Extra.dat",
            ),
            (
                "stamp-empty",
                {"stamp_bytes": b""},
                "missing non-empty assets/Data/.staging_stamp",
            ),
            (
                "stamp-whitespace-only",
                {"stamp_bytes": b"   \n"},
                "assets/Data/.staging_stamp contains control characters or surrounding whitespace",
            ),
            (
                "stamp-multiline",
                {"stamp_bytes": b"0.2.0-dev-0123456789ab\nsecond-line\n"},
                "assets/Data/.staging_stamp must be a single non-empty LF line",
            ),
            (
                "stamp-crlf",
                {"stamp_bytes": b"0.2.0-dev-0123456789ab\r\n"},
                "assets/Data/.staging_stamp must be a single non-empty LF line",
            ),
            (
                "stamp-control-char",
                {"stamp_bytes": b"0.2.0-dev-0123\x0056789ab\n"},
                "assets/Data/.staging_stamp contains control characters or surrounding whitespace",
            ),
            (
                "stamp-invalid-format",
                {"stamp_bytes": b"corrupted-stamp-value\n"},
                "assets/Data/.staging_stamp has invalid format",
            ),
            (
                "stamp-digest-mismatch",
                {"stamp_bytes": b"0.2.0-dev-000000000000\n"},
                "assets/Data/.staging_stamp digest mismatch",
            ),
        )
        for name, kwargs, expected_error in bad_cases:
            with self.subTest(case=name):
                out = self.root / f"android-shell-{name}"
                out.mkdir()
                apk = out / "ImoutoLife-0.2.0-dev-shell-android-arm64.apk"
                self._write_android_shell_apk(apk, **kwargs)
                (out / "SHA256SUMS.txt").write_text(
                    f"{sha256(apk)}  {apk.name}\n", encoding="utf-8"
                )
                errors, _stats = self.audit(out, "android-shell")
                self.assertTrue(
                    any(expected_error in e for e in errors),
                    msg=f"expected {expected_error!r} in {errors}",
                )

    def test_repo_scan_covers_android_jvm_and_gradle_extensions(self) -> None:
        android_root = self.root / "android-scan"
        (android_root / "platforms" / "android" / "app" / "src" / "main").mkdir(parents=True)
        (android_root / "platforms" / "android" / ".gradle").mkdir(parents=True)

        leak_email = "person" + "@" + "private.test"
        win_user_path = "C:" + "\\Users\\" + "alice\\secret\\keystore.jks"
        posix_home = "/" + "home/" + "alice/keystore.jks"

        files_with_leaks = {
            "platforms/android/app/src/main/MainActivity.kt": f"// author {leak_email}\n",
            "platforms/android/app/build.gradle.kts": f'val ks = "{win_user_path}"\n',
            "platforms/android/app/src/main/Helper.java": f"// {posix_home}\n",
            "platforms/android/app/src/main/AndroidManifest.xml": (
                f'<!-- {leak_email} --><manifest xmlns:android="http://schemas.android.com/apk/res/android"/>\n'
            ),
            "platforms/android/legacy.gradle": f'storeFile file("{win_user_path}")\n',
        }
        clean_xml = (
            '<?xml version="1.0" encoding="utf-8"?>\n'
            '<manifest xmlns:android="http://schemas.android.com/apk/res/android">\n'
            '  <application android:icon="@mipmap/ic_launcher" />\n'
            "</manifest>\n"
        )
        (android_root / "platforms" / "android" / "clean.xml").write_text(
            clean_xml, encoding="utf-8"
        )
        # Cached files inside .gradle/ must be skipped by fallback walk.
        (android_root / "platforms" / "android" / ".gradle" / "cache.kt").write_text(
            f"// {leak_email}\n", encoding="utf-8"
        )

        for rel, body in files_with_leaks.items():
            path = android_root / rel
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(body, encoding="utf-8")

        errors = release_audit._repo_scan(android_root)
        for rel in files_with_leaks:
            self.assertTrue(
                any(rel in e for e in errors),
                msg=f"expected leak in {rel} to be caught, got: {errors}",
            )
        self.assertFalse(
            any("clean.xml" in e for e in errors),
            msg=f"unexpected false positive on clean.xml: {errors}",
        )
        self.assertFalse(
            any(".gradle/cache.kt" in e for e in errors),
            msg=f"expected .gradle/ directory to be skipped: {errors}",
        )

    def test_legacy_android_platform_remains_unchanged(self) -> None:
        android_dir = self.root / "android-legacy"
        android_dir.mkdir()
        apk = android_dir / "ImoutoLife-0.1.5-android-arm64.apk"
        with zipfile.ZipFile(apk, "w") as archive:
            archive.writestr("AndroidManifest.xml", b"manifest")
        readme = android_dir / "README_ANDROID.txt"
        readme.write_text("Android readme\n", encoding="utf-8")
        sums_line = f"{sha256(apk)}  {apk.name}\n"
        (android_dir / "checksums.txt").write_text(sums_line, encoding="utf-8")
        (android_dir / "SHA256SUMS.txt").write_text(sums_line, encoding="utf-8")

        errors, _stats = self.audit(android_dir, "android")
        self.assertEqual(errors, [])

        readme.unlink()
        errors, _stats = self.audit(android_dir, "android")
        self.assertTrue(
            any("Android release missing: README_ANDROID.txt" in e for e in errors),
            msg=errors,
        )

    def _write_sums(self, directory: Path, names: list[str]) -> None:
        lines = [f"{sha256(directory / name)}  {name}" for name in names]
        (directory / "SHA256SUMS.txt").write_text(
            "".join(f"{line}\n" for line in lines), encoding="utf-8"
        )

    def _make_windows_archive_dir(self, name: str = "win-archive") -> Path:
        out = self.root / name
        out.mkdir()
        with zipfile.ZipFile(out / "ImoutoLife-0.2.0-shell-windows-amd64.zip", "w") as zf:
            zf.writestr("Imouto Life.exe", self._make_pe())
            zf.writestr("Data/Save/System.sav", b"CLEAN-SYS")
        # NSIS setup stubs are commonly x86 PE; confirm they are not rejected as non-AMD64.
        (out / "ImoutoLife-0.2.0-shell-windows-amd64-setup.exe").write_bytes(
            self._make_pe(machine=0x014C)
        )
        self._write_sums(
            out,
            [
                "ImoutoLife-0.2.0-shell-windows-amd64.zip",
                "ImoutoLife-0.2.0-shell-windows-amd64-setup.exe",
            ],
        )
        return out

    def test_windows_archive_requires_payload_and_complete_sums(self) -> None:
        empty_dir = self.root / "win-empty"
        empty_dir.mkdir()
        errors, _stats = self.audit(empty_dir, "windows-archive")
        self.assertTrue(any("top-level .zip or .exe" in e for e in errors), msg=errors)
        self.assertTrue(any("missing: SHA256SUMS.txt" in e for e in errors), msg=errors)

        (empty_dir / "SHA256SUMS.txt").write_text("", encoding="utf-8")
        errors, _stats = self.audit(empty_dir, "windows-archive")
        self.assertTrue(any("top-level .zip or .exe" in e for e in errors), msg=errors)

        non_installer_dir = self.root / "win-non-installer"
        non_installer_dir.mkdir()
        (non_installer_dir / "README.txt").write_text("docs only\n", encoding="utf-8")
        self._write_sums(non_installer_dir, ["README.txt"])
        errors, _stats = self.audit(non_installer_dir, "windows-archive")
        self.assertTrue(any("top-level .zip or .exe" in e for e in errors), msg=errors)
        self.assertFalse(any("does not cover" in e for e in errors), msg=errors)

        nested_only_dir = self.root / "win-nested-zip"
        (nested_only_dir / "sub").mkdir(parents=True)
        (nested_only_dir / "sub" / "inner.zip").write_bytes(b"PK")
        self._write_sums(nested_only_dir, ["sub/inner.zip"])
        errors, _stats = self.audit(nested_only_dir, "windows-archive")
        self.assertTrue(any("top-level .zip or .exe" in e for e in errors), msg=errors)

        no_sums_dir = self.root / "win-no-sums"
        no_sums_dir.mkdir()
        (no_sums_dir / "game.zip").write_bytes(b"PK")
        errors, _stats = self.audit(no_sums_dir, "windows-archive")
        self.assertTrue(any("missing: SHA256SUMS.txt" in e for e in errors), msg=errors)

    def test_windows_archive_valid_payload_passes_and_incomplete_sums_fail(self) -> None:
        release = self._make_windows_archive_dir()
        errors, stats = self.audit(release, "windows-archive")
        self.assertEqual(errors, [])
        self.assertEqual(stats["hashed"], 2)
        self.assertEqual(
            release_audit.main(
                ["--dist", str(release), "--platform", "windows-archive"]
            ),
            0,
        )

        # Top-level extra regular file omitted from SHA256SUMS.txt must fail coverage.
        (release / "EXTRA_NOTES.txt").write_text("uncovered\n", encoding="utf-8")
        errors, _stats = self.audit(release, "windows-archive")
        self.assertTrue(
            any("does not cover top-level file: EXTRA_NOTES.txt" in e for e in errors),
            msg=errors,
        )

        # Covering the extra file fixes coverage.
        self._write_sums(
            release,
            [
                "ImoutoLife-0.2.0-shell-windows-amd64.zip",
                "ImoutoLife-0.2.0-shell-windows-amd64-setup.exe",
                "EXTRA_NOTES.txt",
            ],
        )
        errors, _stats = self.audit(release, "windows-archive")
        self.assertEqual(errors, [])

        # Hash mismatch is still reported independently of coverage.
        sums = release / "SHA256SUMS.txt"
        lines = sums.read_text(encoding="utf-8").splitlines()
        lines[0] = "0" * 64 + "  ImoutoLife-0.2.0-shell-windows-amd64.zip"
        sums.write_text("\n".join(lines) + "\n", encoding="utf-8")
        errors, _stats = self.audit(release, "windows-archive")
        self.assertTrue(any("checksum mismatch" in e for e in errors), msg=errors)
        self.assertFalse(any("does not cover" in e for e in errors), msg=errors)

        # Hash mismatch on one entry does not hide missing coverage on another file.
        (release / "SECOND_EXE.exe").write_bytes(b"MZother")
        errors, _stats = self.audit(release, "windows-archive")
        self.assertTrue(any("checksum mismatch" in e for e in errors), msg=errors)
        self.assertTrue(
            any("does not cover top-level file: SECOND_EXE.exe" in e for e in errors),
            msg=errors,
        )

    def test_savedata_sav_rejected_in_directory_scans_across_platforms(self) -> None:
        win_dir = self._make_windows_archive_dir("win-save-scan")
        save_sub = win_dir / "Data" / "Save"
        save_sub.mkdir(parents=True)
        (save_sub / "System.sav").write_bytes(b"clean-system")
        (save_sub / "SaveData01.sav").write_bytes(b"player-slot")

        ios_dir = self.root / "ios-save-scan"
        ios_dir.mkdir()
        ipa = ios_dir / "ImoutoLife-0.1.5-ios-arm64-unsigned.ipa"
        self._write_ios_ipa(ipa)
        self._write_sums(ios_dir, [ipa.name])
        (ios_dir / "SaveData").mkdir()
        (ios_dir / "SaveData" / "notes.txt").write_text("dir name only\n", encoding="utf-8")

        # Clean directories must pass first (System.sav and SaveData/ directory allowed).
        (save_sub / "SaveData01.sav").unlink()
        errors, _stats = self.audit(win_dir, "windows-archive")
        self.assertEqual(errors, [], msg=f"clean windows-archive failed: {errors}")
        errors, _stats = self.audit(ios_dir, "ios")
        self.assertEqual(errors, [], msg=f"clean ios dir failed: {errors}")

        # Mixed-case SaveData*.sav variants are caught in both directory platforms.
        for bad_name in ("SaveData01.sav", "savedata02.SAV", "SAVEDATA10.sav"):
            with self.subTest(case=f"win-dir-{bad_name}"):
                (save_sub / bad_name).write_bytes(b"dirty")
                errors, _stats = self.audit(win_dir, "windows-archive")
                self.assertTrue(
                    any("forbidden save artifact" in e and bad_name in e for e in errors),
                    msg=f"{bad_name} not caught in windows-archive dir: {errors}",
                )
                (save_sub / bad_name).unlink()

        (ios_dir / "SaveData" / "SaVeDaTa99.SaV").write_bytes(b"dirty")
        errors, _stats = self.audit(ios_dir, "ios")
        self.assertTrue(
            any("forbidden save artifact" in e and "SaVeDaTa99.SaV" in e for e in errors),
            msg=errors,
        )
        self.assertFalse(any("notes.txt" in e for e in errors), msg=errors)

    def test_savedata_sav_rejected_inside_zip_ipa_and_apk_archives(self) -> None:
        # ZIP under windows-archive: loose SaveData01.sav inside archive caught, System.sav allowed.
        win_dir = self.root / "win-archive-entry-scan"
        win_dir.mkdir()
        zip_path = win_dir / "bundle.zip"
        with zipfile.ZipFile(zip_path, "w") as archive:
            archive.writestr("Pkg/Data/Save/System.sav", b"clean")
            archive.writestr("Pkg/Data/Save/SaveData03.sav", b"dirty")
            archive.writestr("Pkg/SaveData/readme.txt", b"not a sav")
        self._write_sums(win_dir, [zip_path.name])
        errors, _stats = self.audit(win_dir, "windows-archive")
        self.assertTrue(
            any("forbidden save artifact" in e and "SaveData03.sav" in e for e in errors),
            msg=errors,
        )
        self.assertFalse(
            any("System.sav" in e and "forbidden" in e for e in errors), msg=errors
        )

        # IPA under ios: cross-platform rule fires even outside assets/Data paths.
        ios_dir = self.root / "ios-archive-entry-scan"
        ios_dir.mkdir()
        ipa = ios_dir / "ImoutoLife-0.1.5-ios-arm64-unsigned.ipa"
        self._write_ios_ipa(
            ipa,
            extra_members={"Payload/ImoutoLife.app/Data/Save/savedata07.sav": b"dirty"},
        )
        self._write_sums(ios_dir, [ipa.name])
        errors, _stats = self.audit(ios_dir, "ios")
        self.assertEqual(len(errors), 1, msg=errors)
        self.assertIn("savedata07.sav", errors[0])
        self.assertIn("forbidden save artifact", errors[0])

        # APK under generic platform (no android-shell staging check active).
        apk = self.root / "generic-app.apk"
        with zipfile.ZipFile(apk, "w") as archive:
            archive.writestr("assets/Save/SaveData09.sav", b"dirty")
            archive.writestr("assets/Save/System.sav", b"clean")
        errors: list[str] = []
        stats = {"files": 0, "bytes": 0, "archives": 0, "hashed": 0}
        release_audit._audit_path(apk, "generic", errors, stats)
        self.assertEqual(len(errors), 1, msg=errors)
        self.assertIn("SaveData09.sav", errors[0])

    @staticmethod
    def _ios_shell_plist(**overrides: object) -> dict[str, object]:
        plist: dict[str, object] = {
            "CFBundleExecutable": "ImoutoLife",
            "CFBundleIdentifier": "com.inusuku.imoutolife",
            "CFBundleShortVersionString": "0.1.5",
            "CFBundleVersion": "1",
            "CFBundleIconName": "AppIcon",
            "MinimumOSVersion": "15.0",
            "CADisableMinimumFrameDurationOnPhone": True,
            "UISupportedInterfaceOrientations": [
                "UIInterfaceOrientationLandscapeLeft",
                "UIInterfaceOrientationLandscapeRight",
            ],
            "UISupportedInterfaceOrientations~ipad": [
                "UIInterfaceOrientationLandscapeLeft",
                "UIInterfaceOrientationLandscapeRight",
            ],
            "UIFileSharingEnabled": True,
            "LSSupportsOpeningDocumentsInPlace": True,
        }
        plist.update(overrides)
        return plist

    def _write_ios_shell_release(
        self,
        directory: Path,
        *,
        plist_overrides: dict[str, object] | None = None,
        omit_plist_keys: set[str] | None = None,
        extra_members: dict[str, bytes] | None = None,
        omit_members: set[str] | None = None,
        exec_bytes: bytes | None = None,
        exec_mode: int = 0o100755,
        name: str = "ImoutoLife-0.1.5-shell-ios-arm64-unsigned.ipa",
        write_sums: bool = True,
    ) -> Path:
        directory.mkdir(parents=True, exist_ok=True)
        plist = self._ios_shell_plist(**(plist_overrides or {}))
        for key in omit_plist_keys or set():
            plist.pop(key, None)
        ipa = directory / name
        entries: list[tuple[str, bytes, int]] = [
            ("Payload/ImoutoLife.app/Info.plist", plistlib.dumps(plist), 0o100644),
            ("Payload/ImoutoLife.app/Assets.car", b"ASSETS-CAR", 0o100644),
            (
                "Payload/ImoutoLife.app/ImoutoLife",
                exec_bytes if exec_bytes is not None else self._make_macho_arm64(),
                exec_mode,
            ),
        ]
        for arcname, body in (extra_members or {}).items():
            entries.append((arcname, body, 0o100644))
        omit = omit_members or set()
        with zipfile.ZipFile(ipa, "w") as archive:
            for arcname, body, mode in entries:
                if arcname in omit:
                    continue
                info = zipfile.ZipInfo("placeholder", date_time=(2026, 1, 1, 0, 0, 0))
                info.filename = arcname
                info.create_system = 3
                info.external_attr = (mode & 0xFFFF) << 16
                info.compress_type = zipfile.ZIP_DEFLATED
                archive.writestr(info, body)
        if write_sums:
            (directory / "SHA256SUMS.txt").write_text(
                f"{sha256(ipa)}  {ipa.name}\n", encoding="utf-8"
            )
        return ipa

    def test_ios_shell_platform_passes_valid_engine_only_ipa(self) -> None:
        out = self.root / "ios-shell-ok"
        ipa = self._write_ios_shell_release(out)

        errors, stats = self.audit(out, "ios-shell")
        self.assertEqual(errors, [])
        self.assertEqual(stats["archives"], 1)
        self.assertEqual(stats["hashed"], 1)
        self.assertEqual(
            release_audit.main(["--dist", str(out), "--platform", "ios-shell"]),
            0,
        )

        single_errors, single_stats = self.audit(ipa, "ios-shell")
        self.assertEqual(single_errors, [])
        self.assertEqual(single_stats["hashed"], 1)

    def test_ios_shell_platform_requires_matching_ipa_and_sums_coverage(self) -> None:
        empty = self.root / "ios-shell-empty"
        empty.mkdir()
        errors, _ = self.audit(empty, "ios-shell")
        self.assertTrue(any("no matching IPA" in e for e in errors), msg=errors)
        self.assertTrue(any("SHA256SUMS.txt" in e for e in errors), msg=errors)

        wrong_name = self.root / "ios-shell-wrong-name"
        self._write_ios_shell_release(
            wrong_name, name="ImoutoLife-0.1.5-ios-arm64-unsigned.ipa"
        )
        errors, _ = self.audit(wrong_name, "ios-shell")
        self.assertTrue(any("no matching IPA" in e for e in errors), msg=errors)

        no_sums = self.root / "ios-shell-no-sums"
        self._write_ios_shell_release(no_sums, write_sums=False)
        errors, _ = self.audit(no_sums, "ios-shell")
        self.assertTrue(any("missing: SHA256SUMS.txt" in e for e in errors), msg=errors)

        uncovered = self.root / "ios-shell-uncovered"
        ipa = self._write_ios_shell_release(uncovered)
        (uncovered / "SHA256SUMS.txt").write_text("", encoding="utf-8")
        errors, _ = self.audit(uncovered, "ios-shell")
        self.assertTrue(
            any("does not cover iOS shell IPA" in e and ipa.name in e for e in errors),
            msg=errors,
        )

        single_no_sums_dir = self.root / "ios-shell-single-no-sums"
        single_ipa = self._write_ios_shell_release(
            single_no_sums_dir, write_sums=False
        )
        errors, _ = self.audit(single_ipa, "ios-shell")
        self.assertTrue(any("missing: SHA256SUMS.txt" in e for e in errors), msg=errors)

    def test_ios_shell_platform_rejects_tampered_sums_and_loose_savedata(self) -> None:
        out = self.root / "ios-shell-tampered"
        ipa = self._write_ios_shell_release(out)
        (out / "SHA256SUMS.txt").write_text(
            f"{'0' * 64}  {ipa.name}\n", encoding="utf-8"
        )
        errors, _ = self.audit(out, "ios-shell")
        self.assertTrue(any("checksum mismatch" in e for e in errors), msg=errors)

        clean = self.root / "ios-shell-loose-savedata"
        self._write_ios_shell_release(clean)
        (clean / "SaveData02.sav").write_bytes(b"dirty")
        errors, _ = self.audit(clean, "ios-shell")
        self.assertTrue(
            any("forbidden save artifact" in e for e in errors), msg=errors
        )

    def test_ios_shell_platform_rejects_plist_violations(self) -> None:
        landscape = [
            "UIInterfaceOrientationLandscapeLeft",
            "UIInterfaceOrientationLandscapeRight",
        ]
        cases: list[tuple[str, dict[str, object], set[str], str]] = [
            (
                "missing-promotion-key",
                {},
                {"CADisableMinimumFrameDurationOnPhone"},
                "CADisableMinimumFrameDurationOnPhone",
            ),
            (
                "false-promotion-key",
                {"CADisableMinimumFrameDurationOnPhone": False},
                set(),
                "CADisableMinimumFrameDurationOnPhone",
            ),
            (
                "int-promotion-key",
                {"CADisableMinimumFrameDurationOnPhone": 1},
                set(),
                "CADisableMinimumFrameDurationOnPhone",
            ),
            (
                "portrait-iphone",
                {
                    "UISupportedInterfaceOrientations": [
                        "UIInterfaceOrientationPortrait",
                        *landscape,
                    ]
                },
                set(),
                "UISupportedInterfaceOrientations",
            ),
            (
                "portrait-only-ipad",
                {"UISupportedInterfaceOrientations~ipad": ["UIInterfaceOrientationPortrait"]},
                set(),
                "UISupportedInterfaceOrientations~ipad",
            ),
            (
                "missing-ipad-orientations",
                {},
                {"UISupportedInterfaceOrientations~ipad"},
                "UISupportedInterfaceOrientations~ipad",
            ),
            (
                "empty-orientations",
                {"UISupportedInterfaceOrientations": []},
                set(),
                "UISupportedInterfaceOrientations",
            ),
            (
                "file-sharing-disabled",
                {"UIFileSharingEnabled": False},
                set(),
                "UIFileSharingEnabled",
            ),
            (
                "open-in-place-disabled",
                {"LSSupportsOpeningDocumentsInPlace": False},
                set(),
                "LSSupportsOpeningDocumentsInPlace",
            ),
        ]
        for name, overrides, omit_keys, expected in cases:
            with self.subTest(case=name):
                out = self.root / f"ios-shell-plist-{name}"
                self._write_ios_shell_release(
                    out,
                    plist_overrides=overrides,
                    omit_plist_keys=omit_keys,
                )
                errors, _ = self.audit(out, "ios-shell")
                self.assertTrue(
                    any(expected in e for e in errors),
                    msg=f"expected {expected!r} in {errors}",
                )

    def test_ios_shell_platform_rejects_archive_rule_violations(self) -> None:
        cases: list[tuple[str, dict[str, object], str]] = [
            (
                "savedata-member",
                {"extra_members": {"Payload/ImoutoLife.app/Data/Save/SaveData01.sav": b"x"}},
                "forbidden save artifact",
            ),
            (
                "lowercase-savedata-member",
                {"extra_members": {"Payload/ImoutoLife.app/savedata9.sav": b"x"}},
                "forbidden save artifact",
            ),
            (
                "data-basicdata-payload",
                {"extra_members": {"Payload/ImoutoLife.app/Data/BasicData/Game.dat": b"x"}},
                "Data/ payload",
            ),
            (
                "media-pak-outside-data",
                {"extra_members": {"Payload/ImoutoLife.app/media.pak": b"x"}},
                "media.pak",
            ),
            (
                "system-sav",
                {"extra_members": {"Payload/ImoutoLife.app/System.sav": b"x"}},
                ".sav",
            ),
            (
                "multiple-apps",
                {"extra_members": {"Payload/Second.app/Info.plist": b"<plist/>"}},
                "exactly one Payload/*.app",
            ),
            (
                "backslash-member",
                {"extra_members": {"Payload\\ImoutoLife.app\\evil.txt": b"x"}},
                "unsafe IPA member path",
            ),
            (
                "traversal-member",
                {"extra_members": {"Payload/ImoutoLife.app/../../evil.txt": b"x"}},
                "unsafe IPA member path",
            ),
            (
                "stripped-exec-bit",
                {"exec_mode": 0o100644},
                "lacks Unix executable mode",
            ),
            (
                "missing-executable",
                {"omit_members": {"Payload/ImoutoLife.app/ImoutoLife"}},
                "missing non-empty executable",
            ),
        ]
        for name, kwargs, expected in cases:
            with self.subTest(case=name):
                out = self.root / f"ios-shell-arc-{name}"
                self._write_ios_shell_release(out, **kwargs)  # type: ignore[arg-type]
                errors, _ = self.audit(out, "ios-shell")
                self.assertTrue(
                    any(expected in e for e in errors),
                    msg=f"expected {expected!r} in {errors}",
                )

    def test_macho_arm64_validator_accepts_arm64_and_fat_rejects_others(self) -> None:
        fat32_ok = self._make_fat_macho(
            [
                (0x01000007, self._make_macho_x86_64()),
                (0x0100000C, self._make_macho_arm64()),
            ]
        )
        fat64_ok = self._make_fat_macho(
            [
                (0x01000007, self._make_macho_x86_64()),
                (0x0100000C, self._make_macho_arm64()),
            ],
            fat64=True,
        )
        for label, blob in (
            ("single-arm64", self._make_macho_arm64()),
            ("fat32-arm64", fat32_ok),
            ("fat64-arm64", fat64_ok),
        ):
            with self.subTest(valid=label):
                errs: list[str] = []
                release_audit._verify_macho_arm64(blob, label, errs)
                self.assertEqual(errs, [], msg=errs)

        # Bad bounds in Fat Mach-O
        bad_fat_bounds = struct.pack(">II", 0xCAFEBABE, 1) + struct.pack(
            ">IIIII", 0x0100000C, 0, 28, 128, 14
        )
        # Fat arm64 slice with wrong inner magic
        bad_fat_magic = self._make_fat_macho([(0x0100000C, b"NOTMACHO" * 4)])
        # Fat x86_64-only
        fat_x86_only = self._make_fat_macho([(0x01000007, self._make_macho_x86_64())])

        for label, blob in (
            ("x86_64", self._make_macho_x86_64()),
            ("fat-x86-only", fat_x86_only),
            ("fat-bad-bounds", bad_fat_bounds),
            ("fat-bad-slice-magic", bad_fat_magic),
            ("script", b"#!/bin/sh\necho hi\n"),
            ("truncated-macho", b"\xcf\xfa\xed\xfe" + b"\x00" * 8),
            ("truncated-fat", b"\xca\xfe\xba\xbe\x00\x00\x00\x05"),
        ):
            with self.subTest(invalid=label):
                errs = []
                release_audit._verify_macho_arm64(blob, label, errs)
                self.assertTrue(errs, msg=f"{label} should have failed")

        # Integration check via ios-shell and ios IPAs.
        fat_dir = self.root / "ios-shell-fat"
        self._write_ios_shell_release(fat_dir, exec_bytes=fat32_ok)
        errors, _ = self.audit(fat_dir, "ios-shell")
        self.assertEqual(errors, [], msg=errors)

        bad_arch_dir = self.root / "ios-shell-x86"
        self._write_ios_shell_release(bad_arch_dir, exec_bytes=self._make_macho_x86_64())
        errors, _ = self.audit(bad_arch_dir, "ios-shell")
        self.assertTrue(any("not arm64" in e for e in errors), msg=errors)

    def test_ios_shell_icon_metadata_and_casefold_data_save_checks(self) -> None:
        # CFBundleIcons dict without Assets.car passes.
        icons_ok = self.root / "ios-shell-cfbundleicons"
        self._write_ios_shell_release(
            icons_ok,
            plist_overrides={"CFBundleIcons": {"CFBundlePrimaryIcon": {"CFBundleIconFiles": ["AppIcon"]}}},
            omit_plist_keys={"CFBundleIconName"},
            omit_members={"Payload/ImoutoLife.app/Assets.car"},
        )
        errors, _ = self.audit(icons_ok, "ios-shell")
        self.assertEqual(errors, [], msg=errors)

        # Missing both CFBundleIcons and CFBundleIconName fails.
        no_icon = self.root / "ios-shell-no-icon"
        self._write_ios_shell_release(
            no_icon,
            omit_plist_keys={"CFBundleIconName"},
            omit_members={"Payload/ImoutoLife.app/Assets.car"},
        )
        errors, _ = self.audit(no_icon, "ios-shell")
        self.assertTrue(any("CFBundleIcons" in e for e in errors), msg=errors)

        # CFBundleIconName without Assets.car fails.
        no_car = self.root / "ios-shell-no-car"
        self._write_ios_shell_release(
            no_car,
            omit_members={"Payload/ImoutoLife.app/Assets.car"},
        )
        errors, _ = self.audit(no_car, "ios-shell")
        self.assertTrue(any("Assets.car" in e for e in errors), msg=errors)

        # Empty CFBundleIcons dict without Assets.car fails.
        empty_icons = self.root / "ios-shell-empty-icons"
        self._write_ios_shell_release(
            empty_icons,
            plist_overrides={"CFBundleIcons": {}},
            omit_plist_keys={"CFBundleIconName"},
            omit_members={"Payload/ImoutoLife.app/Assets.car"},
        )
        errors, _ = self.audit(empty_icons, "ios-shell")
        self.assertTrue(any("CFBundleIcons" in e for e in errors), msg=errors)

        # Casefold Data/BasicData/media.pak and .sav/.sav.prev/_bg_resume.sav checks.
        for case, rel_path, expected in (
            ("lowercase-data", "Payload/ImoutoLife.app/data/foo.txt", "Data/ payload"),
            ("upper-basicdata", "Payload/ImoutoLife.app/BASICDATA/Game.dat", "BasicData"),
            ("upper-media-pak", "Payload/ImoutoLife.app/MEDIA.PAK", "media.pak"),
            ("upper-sav", "Payload/ImoutoLife.app/System.SAV", ".sav"),
            ("sav-prev", "Payload/ImoutoLife.app/SaveData01.sav.PREV", ".sav"),
            ("bg-resume", "Payload/ImoutoLife.app/_BG_RESUME.SAV", ".sav"),
        ):
            with self.subTest(case=case):
                out = self.root / f"ios-shell-cf-{case}"
                self._write_ios_shell_release(
                    out, extra_members={rel_path: b"x"}
                )
                errors, _ = self.audit(out, "ios-shell")
                self.assertTrue(
                    any(expected in e for e in errors),
                    msg=f"expected {expected!r} in {errors}",
                )

    def test_ios_full_ipa_validation_checks(self) -> None:
        cases: list[tuple[str, dict[str, object], str]] = [
            (
                "missing-media-pak",
                {"omit_members": {"Payload/ImoutoLife.app/Data/media.pak"}},
                "Data/media.pak",
            ),
            (
                "compressed-media-pak",
                {"media_compress": zipfile.ZIP_DEFLATED},
                "must be uncompressed (STORE)",
            ),
            (
                "missing-system-sav",
                {"omit_members": {"Payload/ImoutoLife.app/Data/Save/System.sav"}},
                "Data/Save/System.sav",
            ),
            (
                "sav-prev",
                {"extra_members": {"Payload/ImoutoLife.app/Data/Save/System.sav.prev": b"x"}},
                "forbidden save artifact",
            ),
            (
                "bg-resume-sav",
                {"extra_members": {"Payload/ImoutoLife.app/Data/Save/_BG_RESUME.sav": b"x"}},
                "forbidden save artifact",
            ),
            (
                "missing-assets-car",
                {"omit_members": {"Payload/ImoutoLife.app/Assets.car"}},
                "Assets.car",
            ),
            (
                "portrait-orientation",
                {"plist_overrides": {"UISupportedInterfaceOrientations": ["UIInterfaceOrientationPortrait"]}},
                "UISupportedInterfaceOrientations",
            ),
            (
                "promotion-false",
                {"plist_overrides": {"CADisableMinimumFrameDurationOnPhone": False}},
                "CADisableMinimumFrameDurationOnPhone",
            ),
            (
                "filesharing-false",
                {"plist_overrides": {"UIFileSharingEnabled": False}},
                "UIFileSharingEnabled",
            ),
            (
                "open-in-place-false",
                {"plist_overrides": {"LSSupportsOpeningDocumentsInPlace": False}},
                "LSSupportsOpeningDocumentsInPlace",
            ),
            (
                "stripped-exec-mode",
                {"exec_mode": 0o100644},
                "lacks Unix executable mode",
            ),
            (
                "x86-64-exec",
                {"exec_bytes": self._make_macho_x86_64()},
                "not arm64",
            ),
        ]
        for name, kwargs, expected in cases:
            with self.subTest(case=name):
                out = self.root / f"ios-full-{name}"
                out.mkdir()
                ipa = out / "ImoutoLife-0.1.5-ios-arm64-unsigned.ipa"
                self._write_ios_ipa(ipa, **kwargs)  # type: ignore[arg-type]
                self._write_sums(out, [ipa.name])
                errors, _ = self.audit(out, "ios")
                self.assertTrue(
                    any(expected in e for e in errors),
                    msg=f"expected {expected!r} in {errors}",
                )

    def test_shell_ios_unsigned_ipa_name_forbidden_outside_ios_shell_platform(self) -> None:
        shell_name = "ImoutoLife-0.1.5-shell-ios-arm64-unsigned.ipa"

        # Allowed on ios-shell.
        ok_dir = self.root / "allow-shell-ios"
        self._write_ios_shell_release(ok_dir, name=shell_name)
        errors, _ = self.audit(ok_dir, "ios-shell")
        self.assertEqual(errors, [], msg=errors)

        # Forbidden on ios and generic (both direct file and inside directory/archive).
        ios_dir = self.root / "forbid-on-ios"
        ios_dir.mkdir()
        bad_ipa = ios_dir / shell_name
        self._write_ios_ipa(bad_ipa)
        self._write_sums(ios_dir, [shell_name])
        errors, _ = self.audit(ios_dir, "ios")
        self.assertTrue(
            any("forbidden engine-only iOS shell IPA" in e for e in errors),
            msg=errors,
        )

        errors, _ = self.audit(bad_ipa, "generic")
        self.assertTrue(
            any("forbidden engine-only iOS shell IPA" in e for e in errors),
            msg=errors,
        )

        # _scan_name default platform="generic" also rejects it.
        scan_errors: list[str] = []
        release_audit._scan_name(shell_name, scan_errors, "payload")
        self.assertTrue(
            any("forbidden engine-only iOS shell IPA" in e for e in scan_errors),
            msg=scan_errors,
        )

    def test_ios_platform_accepts_shell_ios_unsigned_full_ipa(self) -> None:
        for full_name in (
            "ImoutoLife-0.2.0-shell-ios-arm64-unsigned-full.ipa",
            "ImoutoLife-0.2.0-shell-ios-arm64-unsigned-full-v2.ipa",
        ):
            with self.subTest(name=full_name):
                ios_dir = self.root / f"ios-full-{full_name}"
                ios_dir.mkdir()
                ipa = ios_dir / full_name
                self._write_ios_ipa(ipa)
                self._write_sums(ios_dir, [full_name])
                errors, _stats = self.audit(ios_dir, "ios")
                self.assertEqual(errors, [], msg=errors)

                single_errors, _stats = self.audit(ipa, "ios")
                self.assertEqual(single_errors, [], msg=single_errors)

    def test_forbidden_save_and_archive_secret_patterns(self) -> None:
        for bad_save in (
            "Data/Save/System.sav.prev",
            "Data/Save/System.sav.bak",
            "Data/Save/SaveData01.sav.old",
            "Data/Save/_bg_resume.sav",
            "Data/Save/_BG_RESUME.SAV",
        ):
            with self.subTest(save=bad_save):
                errs: list[str] = []
                release_audit._scan_name(bad_save, errs, "payload")
                self.assertTrue(
                    any("forbidden save artifact" in e for e in errs),
                    msg=errs,
                )

        ok_errs: list[str] = []
        release_audit._scan_name("Data/Save/System.sav", ok_errs, "payload")
        self.assertEqual(ok_errs, [])

        for bad_name, expected in (
            ("Data.wolf", "Wolf archive"),
            ("release.KEYSTORE", "signing keystore"),
            ("upload.jks", "signing keystore"),
            ("dist.p12", "signing keystore"),
            ("app.mobileprovision", "provisioning profile"),
        ):
            with self.subTest(pattern=bad_name):
                errs = []
                release_audit._scan_name(bad_name, errs, "payload")
                self.assertTrue(
                    any(expected in e for e in errs),
                    msg=f"expected {expected!r} in {errs}",
                )

    def test_pe_amd64_and_elf_aarch64_validators_and_platform_checks(self) -> None:
        import io

        # Valid PE (including e_lfanew past initial 4096-byte read).
        for label, pe_bytes in (
            ("pe-amd64", self._make_pe(0x8664, 0x80)),
            ("pe-amd64-far-header", self._make_pe(0x8664, 0x2000)),
        ):
            with self.subTest(valid=label):
                header = release_audit._read_pe_header(io.BytesIO(pe_bytes))
                errs: list[str] = []
                release_audit._verify_pe_amd64(header, label, errs)
                self.assertEqual(errs, [], msg=errs)

        # Invalid PE binaries.
        bad_sig = bytearray(self._make_pe(0x8664, 0x80))
        bad_sig[0x80:0x84] = b"BAD!"
        bad_lfanew = bytearray(0x40)
        bad_lfanew[0:2] = b"MZ"
        struct.pack_into("<I", bad_lfanew, 0x3C, 0x10)
        for label, pe_bytes in (
            ("pe-x86", self._make_pe(0x014C)),
            ("pe-arm64", self._make_pe(0xAA64)),
            ("pe-too-short", b"MZgame"),
            ("pe-bad-sig", bytes(bad_sig)),
            ("pe-bad-lfanew", bytes(bad_lfanew)),
        ):
            with self.subTest(invalid=label):
                errs = []
                release_audit._verify_pe_amd64(pe_bytes, label, errs)
                self.assertTrue(errs, msg=f"{label} should have failed")

        # Valid ELF AArch64 (LSB and MSB).
        for label, elf_bytes in (
            ("elf-aarch64-lsb", self._make_elf(183, ei_class=2, ei_data=1)),
            ("elf-aarch64-msb", self._make_elf(183, ei_class=2, ei_data=2)),
        ):
            with self.subTest(valid=label):
                errs = []
                release_audit._verify_elf_aarch64(elf_bytes, label, errs)
                self.assertEqual(errs, [], msg=errs)

        # Invalid ELF binaries.
        for label, elf_bytes in (
            ("elf-x86-64", self._make_elf(0x3E)),
            ("elf-32bit", self._make_elf(183, ei_class=1)),
            ("elf-bad-endian", self._make_elf(183, ei_data=9)),
            ("elf-dummy", b"\x7fELF-shell"),
        ):
            with self.subTest(invalid=label):
                errs = []
                release_audit._verify_elf_aarch64(elf_bytes, label, errs)
                self.assertTrue(errs, msg=f"{label} should have failed")

        # Integration: windows rejects x86 Imouto Life.exe; android-shell rejects x86_64 .so.
        win_dir = self.make_windows_release()
        (win_dir / "Imouto Life.exe").write_bytes(self._make_pe(0x014C))
        (win_dir / "checksums.txt").write_text(
            "\n".join(
                f"{sha256(win_dir / rel)}  {rel}"
                for rel in (
                    "Imouto Life.exe",
                    "bin/wolf_gdext.dll",
                    "Data/media.pak",
                    "README.txt",
                    "按键功能指引.txt",
                )
            )
            + "\n",
            encoding="utf-8",
        )
        errors, _ = self.audit(win_dir, "windows")
        self.assertTrue(any("not AMD64" in e for e in errors), msg=errors)

        win_arc = self.root / "win-arc-bad-pe"
        win_arc.mkdir()
        zpath = win_arc / "bad.zip"
        with zipfile.ZipFile(zpath, "w") as zf:
            zf.writestr("Pkg/Imouto Life.exe", self._make_pe(0x014C))
        self._write_sums(win_arc, [zpath.name])
        errors, _ = self.audit(win_arc, "windows-archive")
        self.assertTrue(any("not AMD64" in e for e in errors), msg=errors)

        apk_dir = self.root / "android-bad-elf"
        apk_dir.mkdir()
        apk = apk_dir / "ImoutoLife-0.2.0-dev-shell-android-arm64.apk"
        self._write_android_shell_apk(
            apk,
            extra_entries={},
            omit={"lib/arm64-v8a/libwolf_shell.so"},
        )
        with zipfile.ZipFile(apk, "a") as zf:
            zf.writestr("lib/arm64-v8a/libwolf_shell.so", self._make_elf(0x3E))
        self._write_sums(apk_dir, [apk.name])
        errors, _ = self.audit(apk_dir, "android-shell")
        self.assertTrue(any("not AArch64" in e for e in errors), msg=errors)

    def test_scan_text_stream_keeps_exact_lineno_after_truncated_long_lines(self) -> None:
        import io

        leak = "person" + "@" + "stream.test"
        # Small chunk size forces multiple truncations of line 1, plus split CRLF and CR.
        payload = (
            (b"A" * 300)
            + b"\n"
            + (b"B" * 20)
            + b"\r\n"
            + (b"C" * 5)
            + b"\r"
            + f"contact {leak}\n".encode("utf-8")
        )
        errors: list[str] = []
        release_audit._scan_text_stream(
            io.BytesIO(payload),
            "long.txt",
            errors,
            repo=False,
            chunk_size=64,
            overlap_bytes=16,
        )
        self.assertEqual(len(errors), 1, msg=errors)
        self.assertTrue(errors[0].startswith("long.txt:4: personal email:"), msg=errors)

        # Split CRLF directly across the chunk boundary.
        split_crlf = (b"X" * 63) + b"\r\n" + f"contact {leak}\n".encode("utf-8")
        errors_crlf: list[str] = []
        release_audit._scan_text_stream(
            io.BytesIO(split_crlf),
            "crlf.txt",
            errors_crlf,
            repo=False,
            chunk_size=64,
            overlap_bytes=16,
        )
        self.assertEqual(len(errors_crlf), 1, msg=errors_crlf)
        self.assertTrue(errors_crlf[0].startswith("crlf.txt:2: personal email:"), msg=errors_crlf)

        # Real 1 MiB+ line followed by a leak on line 2.
        real_long = (b"Z" * (1024 * 1024 + 500_000)) + b"\n" + f"contact {leak}\n".encode("utf-8")
        errors_real: list[str] = []
        release_audit._scan_text_stream(
            io.BytesIO(real_long),
            "megabyte.txt",
            errors_real,
            repo=False,
        )
        self.assertEqual(len(errors_real), 1, msg=errors_real)
        self.assertTrue(errors_real[0].startswith("megabyte.txt:2: personal email:"), msg=errors_real)

    def _make_retail_system_sav_bytes(self) -> bytes:
        retail = REPO_ROOT / "work/Data/Save/System.sav"
        if retail.is_file() and sha256(retail) == release_audit.RETAIL_SYSTEM_SAV_SHA256:
            return retail.read_bytes()
        retail_backup = REPO_ROOT / "work/out/retail_saves/System.sav"
        if retail_backup.is_file() and sha256(retail_backup) == release_audit.RETAIL_SYSTEM_SAV_SHA256:
            return retail_backup.read_bytes()
        self.skipTest("retail System.sav fixture unavailable for exact SHA-256 test")

    def _write_ohos_shell_hap(
        self,
        hap_path: Path,
        *,
        orientation: str | None = "auto_rotation_landscape",
        system_sav_bytes: bytes | None = None,
        so_bytes: bytes | None = None,
        manifest_override: bytes | None = None,
        stamp_override: bytes | None = None,
        extra_entries: dict[str, bytes] | None = None,
        omit: set[str] | None = None,
    ) -> None:
        import json

        omit = omit or set()
        if system_sav_bytes is None:
            system_sav_bytes = self._make_retail_system_sav_bytes()
        if so_bytes is None:
            so_bytes = self._make_elf(183, ei_class=2, ei_data=1)
        ability: dict[str, object] = {"name": "EntryAbility"}
        if orientation is not None:
            ability["orientation"] = orientation
        module_json = json.dumps(
            {"module": {"name": "entry", "mainElement": "EntryAbility", "abilities": [ability]}}
        ).encode("utf-8")

        data_files: dict[str, bytes] = {
            "BasicData/CommonEvent.dat": b"common-event-data",
            "Save/System.sav": system_sav_bytes,
            "media.pak": b"PAK",
        }
        sorted_rels = sorted(data_files)
        manifest_bytes = manifest_override
        if manifest_bytes is None:
            manifest_bytes = ("\n".join(sorted_rels) + "\n").encode("utf-8")
        stamp_bytes = stamp_override
        if stamp_bytes is None:
            digest = hashlib.sha256()
            for rel in sorted_rels:
                digest.update(rel.encode("utf-8"))
                digest.update(b"\0")
                digest.update(data_files[rel])
                digest.update(b"\0")
            stamp_bytes = (digest.hexdigest() + "\n").encode("utf-8")

        entries: dict[str, bytes] = {
            "libs/arm64-v8a/libwolf_shell.so": so_bytes,
            "module.json": module_json,
            "resources/rawfile/wolf_data/_wolf_manifest.txt": manifest_bytes,
            "resources/rawfile/wolf_data/_wolf_stamp.txt": stamp_bytes,
        }
        for rel, body in data_files.items():
            entries[f"resources/rawfile/wolf_data/{rel}"] = body
        if extra_entries:
            entries.update(extra_entries)
        with zipfile.ZipFile(hap_path, "w") as archive:
            for arcname, body in entries.items():
                if arcname in omit:
                    continue
                archive.writestr(arcname, body)

    def test_ohos_shell_valid_hap_passes_dir_and_cli_flag(self) -> None:
        ohos_dir = self.root / "ohos-ok"
        ohos_dir.mkdir()
        hap = ohos_dir / "ImoutoLife-0.2.0-shell-ohos-arm64-full-unsigned.hap"
        self._write_ohos_shell_hap(hap)
        self._write_sums(ohos_dir, [hap.name])

        errors, stats = self.audit(ohos_dir, "ohos-shell")
        self.assertEqual(errors, [], msg=errors)
        self.assertEqual(stats["archives"], 1)
        self.assertEqual(stats["hashed"], 1)
        self.assertEqual(release_audit.main(["--ohos-hap", str(hap)]), 0)
        self.assertEqual(
            release_audit.main(["--dist", str(ohos_dir), "--platform", "ohos-shell"]), 0
        )

    def test_ohos_shell_rejects_redline_and_save_violations(self) -> None:
        retail_bytes = self._make_retail_system_sav_bytes()
        cases = (
            ("missing-orientation", {"orientation": None}, "auto_rotation_landscape"),
            ("portrait-orientation", {"orientation": "portrait"}, "portrait"),
            (
                "contains-savedata",
                {"extra_entries": {"resources/rawfile/wolf_data/Save/SaveData01.sav": b"player"}},
                "forbidden save artifact",
            ),
            (
                "contains-prev-and-bg",
                {
                    "extra_entries": {
                        "resources/rawfile/wolf_data/Save/System.sav.prev": b"prev",
                        "resources/rawfile/wolf_data/Save/_bg_resume.sav": b"bg",
                    }
                },
                "forbidden save artifact",
            ),
            (
                "system-sav-hash-mismatch",
                {"system_sav_bytes": b"tampered-system-sav"},
                "SHA-256 mismatch",
            ),
            (
                "non-aarch64-so",
                {"so_bytes": self._make_elf(0x3E)},
                "not AArch64",
            ),
            (
                "stamp-mismatch",
                {"stamp_override": (b"0" * 64) + b"\n"},
                "digest mismatch",
            ),
            (
                "undeclared-rawfile",
                {"extra_entries": {"resources/rawfile/wolf_data/extra.bin": b"x"}},
                "not declared in _wolf_manifest.txt",
            ),
            (
                "keystore-in-hap",
                {"extra_entries": {"signing/debug.keystore": b"secret"}},
                "signing keystore",
            ),
        )
        for name, kwargs, expected in cases:
            with self.subTest(case=name):
                out = self.root / f"ohos-{name}"
                out.mkdir()
                hap = out / "ImoutoLife-0.2.0-shell-ohos-arm64-full-unsigned.hap"
                if "system_sav_bytes" not in kwargs:
                    kwargs = dict(kwargs, system_sav_bytes=retail_bytes)
                self._write_ohos_shell_hap(hap, **kwargs)
                self._write_sums(out, [hap.name])
                errors, _ = self.audit(out, "ohos-shell")
                self.assertTrue(
                    any(expected in e for e in errors),
                    msg=f"expected {expected!r} in {errors}",
                )

    def test_repo_scan_rejects_tracked_dist_outputs(self) -> None:
        from unittest import mock

        repo = self.root / "tracked-dist-repo"
        (repo / "dist" / "0.2.0" / "windows").mkdir(parents=True)
        (repo / "dist" / "0.2.0" / "windows" / "SHA256SUMS.txt").write_text(
            "0" * 64 + "  fake.zip\n", encoding="utf-8"
        )
        (repo / "README.md").write_text("Clean repository.\n", encoding="utf-8")

        # Fallback walk skips untracked dist/ directory.
        self.assertEqual(release_audit._repo_scan(repo), [])

        # Tracked dist/ files reported by git ls-files must fail repo scan.
        with mock.patch.object(
            release_audit,
            "_repo_files",
            return_value=["README.md", "dist/0.2.0/windows/SHA256SUMS.txt"],
        ):
            errors = release_audit._repo_scan(repo)
        self.assertTrue(
            any("forbidden tracked dist/ output" in e for e in errors),
            msg=f"expected tracked dist/ rejection, got: {errors}",
        )

    def test_package_shell_android_has_no_personal_path_fallbacks(self) -> None:
        script = (REPO_ROOT / "tools" / "package-shell-android.sh").read_text(
            encoding="utf-8"
        )
        self.assertNotIn("/d/Program", script)
        self.assertNotIn("D:\\Program", script)
        self.assertNotIn("D:/Program", script)


if __name__ == "__main__":
    unittest.main()
