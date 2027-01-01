#!/usr/bin/env python3
"""Offline unit tests for tools/package-shell-android.sh."""

from __future__ import annotations

from contextlib import contextmanager
import hashlib
import io
import inspect
import json
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path

PACKAGE_DIR = Path(__file__).resolve().parent
REPO_ROOT = PACKAGE_DIR.parents[1]
SCRIPT_PATH = REPO_ROOT / "tools" / "package-shell-android.sh"
MANIFEST_PATH = PACKAGE_DIR / "release-data.manifest"
SYNTHETIC_SYSTEM = b"CLEAN-RETAIL-SYSTEM-SAVE-BYTES"
ANDROID_APP_DIR = REPO_ROOT / "platforms" / "android" / "app"
ANDROID_MAIN_DIR = ANDROID_APP_DIR / "src" / "main"
ANDROID_RES_DIR = ANDROID_MAIN_DIR / "res"
ANDROID_MANIFEST_PATH = ANDROID_MAIN_DIR / "AndroidManifest.xml"
ANDROID_BUILD_GRADLE_PATH = ANDROID_APP_DIR / "build.gradle.kts"

try:
    from PIL import Image
except ImportError:
    Image = None

EXCLUDED_DESKTOP_FONTS = (
    "◆GenJyuuGothicX-P-Bold.ttf",
    "07やさしさゴシックボールド.ttf",
)

_TINY_PNG_BYTES: bytes | None = None
_TINY_JPEG_BYTES: bytes | None = None


def _tiny_image_bytes(suffix: str) -> bytes | None:
    global _TINY_PNG_BYTES, _TINY_JPEG_BYTES
    ext = suffix.lower()
    if ext not in (".png", ".jpg", ".jpeg") or Image is None:
        return None
    if ext == ".png":
        if _TINY_PNG_BYTES is None:
            buf = io.BytesIO()
            Image.new("RGBA", (1, 1), (12, 34, 56, 255)).save(buf, format="PNG")
            _TINY_PNG_BYTES = buf.getvalue()
        return _TINY_PNG_BYTES
    if _TINY_JPEG_BYTES is None:
        buf = io.BytesIO()
        Image.new("RGB", (1, 1), (12, 34, 56)).save(buf, format="JPEG")
        _TINY_JPEG_BYTES = buf.getvalue()
    return _TINY_JPEG_BYTES

sys.path.insert(0, str(PACKAGE_DIR))
import android_apk  # noqa: E402
import release_data  # noqa: E402


def _elf(*alignments: int) -> bytes:
    header = struct.pack(
        "<16sHHIQQQIHHHHHH", b"\x7fELF\x02\x01\x01", 3, 183, 1, 0, 64, 0, 0,
        64, 56, len(alignments), 0, 0, 0,
    )
    return header + b"".join(
        struct.pack("<IIQQQQQQ", 1, 5, 0, i * 65536, 0, 64, 64, align)
        for i, align in enumerate(alignments)
    )


def _write_apk_entry(archive, name, payload, compression=zipfile.ZIP_STORED):
    info = zipfile.ZipInfo(name)
    info.compress_type = compression
    alignment = 16384 if name.endswith(".so") else 4
    offset = archive.fp.tell() + 30 + len(name.encode("utf-8"))
    padding = -offset % alignment
    if 0 < padding < 4:
        padding += alignment
    if padding:
        info.extra = struct.pack("<HH", 0xCAFE, padding - 4) + bytes(padding - 4)
    archive.writestr(info, payload)


def _require_bash() -> str:
    bash = shutil.which("bash")
    if bash is None:
        raise unittest.SkipTest(
            "bash is required to test tools/package-shell-android.sh"
        )
    return bash


class AndroidPackageFixture(unittest.TestCase):
    def setUp(self) -> None:
        scratch_root = REPO_ROOT / "work" / "out"
        scratch_root.mkdir(parents=True, exist_ok=True)
        # Avoid "test_" / "tests" path segments so release_audit.py never flags temp dirs.
        self._temporary = tempfile.TemporaryDirectory(
            prefix="pkg-shell-android-", dir=scratch_root
        )
        self.addCleanup(self._temporary.cleanup)
        self.root = Path(self._temporary.name)
        self.repo = self.root / "repo"
        self.script = self.repo / "tools" / SCRIPT_PATH.name
        self.package = self.script.parent / "package"
        self.package.mkdir(parents=True)
        self.app = self.repo / "platforms" / "android" / "app"
        self.assets = self.app / "src" / "main" / "assets"
        self.assets_data = self.assets / "Data"
        for rel in (
            "build.gradle.kts",
            "src/main/res/mipmap-anydpi-v26/ic_launcher.xml",
            "src/main/res/mipmap-xxxhdpi/ic_launcher_foreground.png",
        ):
            stub = self.app / rel
            stub.parent.mkdir(parents=True, exist_ok=True)
            stub.touch()
        shutil.copy2(SCRIPT_PATH, self.script)
        shutil.copy2(REPO_ROOT / "Cargo.toml", self.repo)
        shutil.copy2(SCRIPT_PATH.parent / "release_audit.py", self.script.parent)
        shutil.copy2(MANIFEST_PATH, self.package)
        for module in PACKAGE_DIR.glob("*.py"):
            if not module.name.startswith("test_"):
                shutil.copy2(module, self.package)
        # Only the private copy can accept this synthetic System.sav.
        with (self.package / "build_manifest.py").open("a", encoding="utf-8", newline="") as f:
            f.write(f"\nRETAIL_SYSTEM = {hashlib.sha256(SYNTHETIC_SYSTEM).hexdigest()!r}\n")

    def _clean_env(self) -> dict[str, str]:
        env = os.environ.copy()
        for key in (
            "IMOUTO_KEYSTORE_FILE",
            "IMOUTO_KEY_ALIAS",
            "IMOUTO_KEYSTORE_PASSWORD",
            "IMOUTO_KEY_PASSWORD",
            "IMOUTO_EXPECTED_CERT_SHA256",
            "IMOUTO_JDK_SEARCH_ROOT",
            "IMOUTO_VERSION_NAME",
            "IMOUTO_VERSION_CODE",
            "IMOUTO_COMPILE_SDK",
            "APKSIGNER",
            "GRADLE_BIN",
            "MEDIA_PACK_BIN",
            "MEDIA_RAW_BIN",
            "DELTA_MEDIA_TOOL",
            "JAVA21_HOME",
            "JAVA17_HOME",
        ):
            env.pop(key, None)
        env["PYTHON_BIN"] = Path(sys.executable).as_posix()
        env["PYTHONDONTWRITEBYTECODE"] = "1"
        return env

    def _add_fake_signing_env(self, env: dict[str, str], *, name: str = "fake-release.jks") -> Path:
        ks_file = self.root / name
        if not ks_file.exists():
            ks_file.write_bytes(b"fake-release-keystore-bytes")
        env["IMOUTO_KEYSTORE_FILE"] = str(ks_file)
        env["IMOUTO_KEY_ALIAS"] = "imoutolife"
        env["IMOUTO_KEYSTORE_PASSWORD"] = "fake-release-pass"
        return ks_file

    def _create_synthetic_inputs(
        self,
        *,
        media_payload: bytes = b"WOLFPAK-synthetic-media-archive-v1",
        include_media: bool = False,
    ) -> tuple[Path, Path, Path, Path]:
        mock_data = self.root / "synthetic_data"
        entries = release_data.read_manifest(MANIFEST_PATH)
        selected_entries = (
            entries
            if include_media
            else release_data.filter_entries(
                entries, list(release_data.MEDIA_PREFIXES)
            )
        )
        for rel in selected_entries:
            target = mock_data.joinpath(*Path(rel).parts)
            target.parent.mkdir(parents=True, exist_ok=True)
            img_bytes = _tiny_image_bytes(target.suffix) if include_media else None
            target.write_bytes(
                img_bytes if img_bytes is not None else f"synthetic:{rel}\n".encode("utf-8")
            )

        # Ensure both desktop-only fonts exist in source tree so exclusion is exercised.
        for font_name in EXCLUDED_DESKTOP_FONTS:
            (mock_data / font_name).write_bytes(
                f"oversized-desktop-font:{font_name}".encode("utf-8")
            )

        # Populate dirty Save/ directory with player saves that MUST be excluded.
        save_dir = mock_data / "Save"
        save_dir.mkdir(parents=True, exist_ok=True)
        (save_dir / "System.sav").write_bytes(b"DIRTY-LOCAL-SYSTEM-SAVE")
        (save_dir / "SaveData01.sav").write_bytes(b"DIRTY-PLAYER-SAVE-SLOT-01")
        (save_dir / "System.sav.prev").write_bytes(b"DIRTY-PREV-BACKUP")
        (save_dir / "_bg_resume.sav").write_bytes(b"DIRTY-BG-RESUME")

        clean_sys = self.root / "retail_saves" / "System.sav"
        clean_sys.parent.mkdir(parents=True, exist_ok=True)
        clean_sys.write_bytes(SYNTHETIC_SYSTEM)

        media_pak = self.root / "media.pak"
        media_pak.write_bytes(media_payload)

        dummy_so = self.root / "libwolf_shell.so"
        dummy_so.write_bytes(_elf(16384, 65536))

        return mock_data, clean_sys, media_pak, dummy_so

    def _run_script(
        self, args: list[str], *, env: dict[str, str] | None = None
    ) -> subprocess.CompletedProcess[str]:
        bash = _require_bash()
        return subprocess.run(
            [bash, str(self.script), *args],
            cwd=self.repo,
            env=env if env is not None else self._clean_env(),
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            check=False,
        )


class PackageShellAndroidTests(AndroidPackageFixture):
    def test_help_exits_zero_and_documents_options(self) -> None:
        for flag in ("--help", "-h"):
            result = self._run_script([flag])
            self.assertEqual(result.returncode, 0, msg=result.stderr)
            for opt in (
                "--version",
                "--version-code",
                "--data-root",
                "--out-dir",
                "--system-save",
                "--media-pak",
                "--delta-src",
                "--media-raw",
                "--no-delta",
                "--so",
                "--skip-build",
                "--skip-gradle",
                "--stage-out",
                "--debug",
                "--release",
                "--keystore",
                "--ks-user",
                "--ks-pass-file",
                "--expected-cert-sha256",
                "--gradle",
                "--dry-run",
                "--help",
            ):
                self.assertIn(opt, result.stdout)
            self.assertIn("no longer supported (release-only)", result.stdout)
            self.assertIn("Compatibility alias", result.stdout)
            self.assertNotIn(":app:assembleDebug", result.stdout)
            self.assertIsNone(
                re.search(r"--ks-pass(?:\s|=|<)", result.stdout),
                msg=f"--help still advertises plaintext --ks-pass usage:\n{result.stdout}",
            )
            self.assertNotIn("--ks-pass <pass>", result.stdout)

    def test_debug_flag_rejected_with_release_only_error(self) -> None:
        mock_data, clean_sys, media_pak, dummy_so = self._create_synthetic_inputs()
        env = self._clean_env()
        self._add_fake_signing_env(env)
        result = self._run_script(
            [
                "--version",
                "0.2.0-dbg",
                "--debug",
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
                "--media-pak",
                str(media_pak),
                "--so",
                str(dummy_so),
                "--skip-build",
                "--dry-run",
            ],
            env=env,
        )
        self.assertNotEqual(result.returncode, 0)
        stderr_lower = result.stderr.lower()
        self.assertIn("--debug", stderr_lower)
        self.assertIn("release-only", stderr_lower)
        self.assertIn(":app:assemblerelease", stderr_lower)
        self.assertFalse(self.assets_data.exists())

    def test_no_predictable_temp_filenames_in_script(self) -> None:
        script_text = SCRIPT_PATH.read_text(encoding="utf-8")
        self.assertIn("mktemp -d", script_text)
        self.assertIn("tempfile.mkstemp", script_text)
        for forbidden in (
            "shell-android-stage.$$",
            "staging_manifest.txt.new",
            ".staging_stamp.new",
            'with_suffix(".txt.tmp")',
        ):
            self.assertNotIn(
                forbidden,
                script_text,
                msg=f"predictable temp filename found in script: {forbidden}",
            )

    def test_dry_run_exits_zero_without_modifying_files(self) -> None:
        mock_data, clean_sys, media_pak, dummy_so = self._create_synthetic_inputs()
        out_dir = self.root / "dry_out"
        stage_out = self.root / "dry_stage"
        assets_existed_before = self.assets.exists()
        self.assertFalse(self.assets_data.exists())
        env = self._clean_env()
        self._add_fake_signing_env(env)

        result = self._run_script(
            [
                "--version",
                "0.2.0-dry",
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
                "--media-pak",
                str(media_pak),
                "--so",
                str(dummy_so),
                "--out-dir",
                str(out_dir),
                "--stage-out",
                str(stage_out),
                "--skip-build",
                "--dry-run",
            ],
            env=env,
        )
        self.assertEqual(
            result.returncode,
            0,
            msg=f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}",
        )
        self.assertIn("[dry-run]", result.stdout)
        self.assertIn("release-only", result.stdout)
        self.assertIn(":app:assembleRelease", result.stdout)
        self.assertIn("apksigner", result.stdout)
        self.assertIn("aapt2 dump badging", result.stdout)
        self.assertIn("zipalign -c -P 16 4", result.stdout)
        self.assertIn("staging_manifest.txt", result.stdout)
        self.assertIn(".staging_stamp", result.stdout)
        self.assertIn("ImoutoLife-0.2.0-dry-shell-android-arm64.apk", result.stdout)
        self.assertIn("--platform android-shell", result.stdout)
        self.assertNotIn("fake-release-pass", result.stdout)
        self.assertFalse(self.assets_data.exists())
        self.assertEqual(self.assets.exists(), assets_existed_before)
        self.assertFalse(out_dir.exists())
        self.assertFalse(stage_out.exists())

    def test_skip_build_skip_gradle_stage_manifest_stamp_and_cleanup(self) -> None:
        media_bytes = b"WOLFPAK-synthetic-media-archive-bytes-12345"
        mock_data, clean_sys, media_pak, dummy_so = self._create_synthetic_inputs(
            media_payload=media_bytes
        )
        version = "0.2.0-rc1"
        stage_out_1 = self.root / "stage_run_1"
        stage_out_2 = self.root / "stage_run_2"
        out_dir = self.root / "dist_skipped"

        common_args = [
            "--version",
            version,
            "--data-root",
            str(mock_data),
            "--system-save",
            str(clean_sys),
            "--media-pak",
            str(media_pak),
            "--so",
            str(dummy_so),
            "--out-dir",
            str(out_dir),
            "--skip-build",
            "--skip-gradle",
        ]

        run1 = self._run_script([*common_args, "--stage-out", str(stage_out_1)])
        self.assertEqual(
            run1.returncode,
            0,
            msg=f"stdout:\n{run1.stdout}\nstderr:\n{run1.stderr}",
        )

        # Cleanup trap must never leave assets/Data behind after exit.
        self.assertFalse(
            self.assets_data.exists(),
            msg=f"cleanup trap left behind: {self.assets_data}",
        )

        staged_data = stage_out_1 / "Data"
        self.assertTrue(staged_data.is_dir(), msg=f"missing staged Data: {staged_data}")

        # Verify media.pak was copied intact.
        staged_media = staged_data / "media.pak"
        self.assertTrue(staged_media.is_file())
        self.assertEqual(staged_media.read_bytes(), media_bytes)

        # Verify Save/ contains ONLY clean retail System.sav.
        staged_save_dir = staged_data / "Save"
        self.assertEqual(
            sorted(p.name for p in staged_save_dir.iterdir()), ["System.sav"]
        )
        self.assertEqual(
            (staged_save_dir / "System.sav").read_bytes(), clean_sys.read_bytes()
        )

        # Verify excluded desktop fonts and dirty saves are absent from staged tree.
        for forbidden in (
            *EXCLUDED_DESKTOP_FONTS,
            "Save/SaveData01.sav",
            "Save/System.sav.prev",
            "Save/_bg_resume.sav",
        ):
            self.assertFalse(
                (staged_data / forbidden).exists(),
                msg=f"forbidden file leaked into staged Data: {forbidden}",
            )

        # Verify staging_manifest.txt format, contents, sizes, and exclusions.
        manifest_file = staged_data / "staging_manifest.txt"
        self.assertTrue(manifest_file.is_file())
        raw_manifest = manifest_file.read_bytes()
        self.assertNotIn(b"\r", raw_manifest, msg="staging_manifest.txt must use LF")
        manifest_text = raw_manifest.decode("utf-8")
        lines = manifest_text.splitlines()
        self.assertEqual(lines[0], "# Generated by tools/package-shell-android.sh")
        self.assertRegex(lines[1], r"^# staged-sha256 [0-9a-f]{64}$")

        parsed: list[tuple[str, int]] = []
        for line in lines[2:]:
            self.assertIn("\t", line)
            rel, size_str = line.split("\t", 1)
            self.assertFalse(rel.startswith("/"))
            self.assertNotIn("\\", rel)
            self.assertNotIn("..", rel.split("/"))
            size_val = int(size_str)
            disk_file = staged_data.joinpath(*rel.split("/"))
            self.assertTrue(disk_file.is_file(), msg=f"manifest file missing: {rel}")
            self.assertEqual(size_val, disk_file.stat().st_size)
            parsed.append((rel, size_val))

        listed_paths = [rel for rel, _ in parsed]
        self.assertEqual(listed_paths, sorted(listed_paths))
        listed_set = set(listed_paths)

        for required in (
            "BasicData/Game.dat",
            "MapData/TitleMap.mps",
            "Lolita.ttf",
            "Save/System.sav",
        ):
            self.assertIn(required, listed_set)

        for excluded in (
            "media.pak",
            "staging_manifest.txt",
            ".staging_stamp",
            "Save/SaveData01.sav",
            "Save/System.sav.prev",
            "Save/_bg_resume.sav",
            *EXCLUDED_DESKTOP_FONTS,
        ):
            self.assertNotIn(excluded, listed_set)

        # Verify .staging_stamp format and exact hash derivation.
        stamp_file = staged_data / ".staging_stamp"
        self.assertTrue(stamp_file.is_file())
        raw_stamp = stamp_file.read_bytes()
        self.assertNotIn(b"\r", raw_stamp, msg=".staging_stamp must use LF")
        self.assertTrue(raw_stamp.endswith(b"\n"))
        stamp_text = raw_stamp.decode("utf-8").strip()
        self.assertRegex(
            stamp_text,
            rf"^{re.escape(version)}-[0-9a-f]{{12}}$",
        )
        expected_hash = hashlib.sha256()
        expected_hash.update(raw_manifest)
        expected_hash.update(f"\nmedia.pak\t{len(media_bytes)}\n".encode("ascii"))
        self.assertEqual(stamp_text, f"{version}-{expected_hash.hexdigest()[:12]}")

        # Second identical run must yield an identical stamp and manifest (deterministic).
        run2 = self._run_script([*common_args, "--stage-out", str(stage_out_2)])
        self.assertEqual(run2.returncode, 0, msg=run2.stderr)
        self.assertFalse(self.assets_data.exists())
        self.assertEqual(
            (stage_out_2 / "Data" / "staging_manifest.txt").read_bytes(),
            raw_manifest,
        )
        self.assertEqual(
            (stage_out_2 / "Data" / ".staging_stamp").read_bytes(),
            raw_stamp,
        )

        # Changing media.pak size must produce a different stamp.
        alt_media = self.root / "media_alt.pak"
        alt_media.write_bytes(media_bytes + b"-extra-bytes")
        stage_out_3 = self.root / "stage_run_3"
        run3 = self._run_script(
            [
                "--version",
                version,
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
                "--media-pak",
                str(alt_media),
                "--so",
                str(dummy_so),
                "--out-dir",
                str(out_dir),
                "--skip-build",
                "--skip-gradle",
                "--stage-out",
                str(stage_out_3),
            ]
        )
        self.assertEqual(run3.returncode, 0, msg=run3.stderr)
        self.assertFalse(self.assets_data.exists())
        alt_stamp = (stage_out_3 / "Data" / ".staging_stamp").read_text("utf-8").strip()
        self.assertTrue(alt_stamp.startswith(f"{version}-"))
        self.assertNotEqual(alt_stamp, stamp_text)

        game = mock_data / "BasicData/Game.dat"
        game.write_bytes(b"x" * game.stat().st_size)
        updated = self.root / "stage_updated"
        run4 = self._run_script([*common_args, "--stage-out", str(updated)])
        self.assertEqual(run4.returncode, 0, msg=run4.stderr)
        self.assertNotEqual((updated / "Data/.staging_stamp").read_bytes(), raw_stamp)

    def test_invalid_version_fails_with_helpful_error(self) -> None:
        mock_data, clean_sys, media_pak, _ = self._create_synthetic_inputs()
        for bad_version in ("-0.2.0", "0.2..0", "0.2/bad", "bad version"):
            result = self._run_script(
                [
                    "--version",
                    bad_version,
                    "--data-root",
                    str(mock_data),
                    "--system-save",
                    str(clean_sys),
                    "--media-pak",
                    str(media_pak),
                    "--dry-run",
                ]
            )
            self.assertNotEqual(
                result.returncode, 0, msg=f"version {bad_version!r} should fail"
            )
            self.assertIn("invalid version", result.stderr.lower())

    def test_release_without_keystore_fails_with_helpful_error(self) -> None:
        mock_data, clean_sys, media_pak, dummy_so = self._create_synthetic_inputs()
        for extra in ([], ["--release"]):
            with self.subTest(extra=extra):
                result = self._run_script(
                    [
                        "--version",
                        "0.2.0",
                        *extra,
                        "--data-root",
                        str(mock_data),
                        "--system-save",
                        str(clean_sys),
                        "--media-pak",
                        str(media_pak),
                        "--so",
                        str(dummy_so),
                        "--skip-build",
                        "--dry-run",
                    ]
                )
                self.assertNotEqual(result.returncode, 0)
                stderr_lower = result.stderr.lower()
                self.assertIn("release-only", stderr_lower)
                self.assertIn("--keystore", stderr_lower)
                self.assertIn("imouto_keystore_file", stderr_lower)

    def test_release_with_missing_keystore_file_fails(self) -> None:
        mock_data, clean_sys, media_pak, _ = self._create_synthetic_inputs()
        missing_ks = self.root / "does-not-exist.jks"
        result = self._run_script(
            [
                "--version",
                "0.2.0",
                "--release",
                "--keystore",
                str(missing_ks),
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
                "--media-pak",
                str(media_pak),
                "--dry-run",
            ]
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("keystore", result.stderr.lower())

    def test_cleanup_trap_leaves_no_assets_data_on_staging_failure(self) -> None:
        mock_data, clean_sys, media_pak, _ = self._create_synthetic_inputs()
        # Delete a required non-media manifest file so release_data.py stage fails.
        (mock_data / "BasicData" / "Game.dat").unlink()

        result = self._run_script(
            [
                "--version",
                "0.2.0-fail",
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
                "--media-pak",
                str(media_pak),
                "--skip-build",
                "--skip-gradle",
            ]
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(
            self.assets_data.exists(),
            msg=f"assets/Data was left behind after failure: {self.assets_data}",
        )

    def test_android_manifest_declares_adaptive_launcher_icons(self) -> None:
        manifest_text = ANDROID_MANIFEST_PATH.read_text(encoding="utf-8")
        self.assertIn('android:icon="@mipmap/ic_launcher"', manifest_text)
        self.assertIn('android:roundIcon="@mipmap/ic_launcher_round"', manifest_text)

    def test_adaptive_and_legacy_launcher_icon_resources(self) -> None:
        bg_xml = ANDROID_RES_DIR / "values" / "ic_launcher_background.xml"
        self.assertTrue(bg_xml.is_file(), msg=f"missing {bg_xml}")
        bg_text = bg_xml.read_text(encoding="utf-8")
        self.assertIn('name="ic_launcher_background"', bg_text)
        self.assertIn("#DCDCDC", bg_text)

        for xml_name in ("ic_launcher.xml", "ic_launcher_round.xml"):
            xml_path = ANDROID_RES_DIR / "mipmap-anydpi-v26" / xml_name
            self.assertTrue(xml_path.is_file(), msg=f"missing {xml_path}")
            xml_text = xml_path.read_text(encoding="utf-8")
            self.assertIn("<adaptive-icon", xml_text)
            self.assertIn("@color/ic_launcher_background", xml_text)
            self.assertIn("@mipmap/ic_launcher_foreground", xml_text)

        expected_buckets = (
            ("mdpi", (48, 48), (108, 108)),
            ("hdpi", (72, 72), (162, 162)),
            ("xhdpi", (96, 96), (216, 216)),
            ("xxhdpi", (144, 144), (324, 324)),
            ("xxxhdpi", (192, 192), (432, 432)),
        )
        for bucket, legacy_size, fg_size in expected_buckets:
            bucket_dir = ANDROID_RES_DIR / f"mipmap-{bucket}"
            legacy_png = bucket_dir / "ic_launcher.png"
            fg_png = bucket_dir / "ic_launcher_foreground.png"
            self.assertTrue(legacy_png.is_file(), msg=f"missing {legacy_png}")
            self.assertTrue(fg_png.is_file(), msg=f"missing {fg_png}")
            if Image is not None:
                with Image.open(legacy_png) as legacy_img:
                    self.assertEqual(legacy_img.size, legacy_size)
                with Image.open(fg_png) as fg_img:
                    self.assertEqual(fg_img.size, fg_size)
                    if bucket == "xxxhdpi":
                        self.assertEqual(
                            fg_img.convert("RGBA").getchannel("A").getbbox(),
                            (60, 60, 372, 372),
                        )

    def test_version_code_validation_and_dry_run_output(self) -> None:
        mock_data, clean_sys, media_pak, dummy_so = self._create_synthetic_inputs()
        env = self._clean_env()
        self._add_fake_signing_env(env)
        base_args = [
            "--version",
            "0.2.0-vc",
            "--data-root",
            str(mock_data),
            "--system-save",
            str(clean_sys),
            "--media-pak",
            str(media_pak),
            "--so",
            str(dummy_so),
            "--skip-build",
            "--dry-run",
        ]

        for bad_code in ("105", "0", "abc"):
            rejected = self._run_script([*base_args, "--version-code", bad_code], env=env)
            self.assertNotEqual(
                rejected.returncode,
                0,
                msg=f"--version-code {bad_code!r} should be rejected",
            )
            self.assertIn("version-code", rejected.stderr.lower())

        accepted = self._run_script([*base_args, "--version-code", "107"], env=env)
        self.assertEqual(
            accepted.returncode,
            0,
            msg=f"stdout:\n{accepted.stdout}\nstderr:\n{accepted.stderr}",
        )
        self.assertIn("version-code: 107", accepted.stdout)
        self.assertIn("IMOUTO_VERSION_CODE=107", accepted.stdout)

    def test_build_gradle_uses_dynamic_version_env_and_106_guard(self) -> None:
        gradle_text = ANDROID_BUILD_GRADLE_PATH.read_text(encoding="utf-8")
        self.assertIn("IMOUTO_VERSION_NAME", gradle_text)
        self.assertIn("IMOUTO_VERSION_CODE", gradle_text)
        self.assertIn("IMOUTO_COMPILE_SDK", gradle_text)
        self.assertIn("targetSdk = 35", gradle_text)
        self.assertRegex(gradle_text, r"require\s*\(\s*parsedVersionCode\s*>=\s*106\s*\)")
        self.assertRegex(gradle_text, r"require\s*\(\s*parsedCompileSdk\s*>=\s*35\s*\)")
        self.assertIn("IMOUTO_KEY_ALIAS must be set", gradle_text)
        self.assertIn("IMOUTO_KEYSTORE_PASSWORD must be set", gradle_text)

    def test_stage_out_rejects_paths_overlapping_data_root_or_repo_work_data(self) -> None:
        mock_data, clean_sys, media_pak, dummy_so = self._create_synthetic_inputs()
        # Rename mock_data into <holder>/Data to directly mirror the `work` -> `work/Data` hazard.
        holder_dir = self.root / "holder"
        holder_data = holder_dir / "Data"
        holder_dir.mkdir(parents=True, exist_ok=True)
        shutil.move(str(mock_data), str(holder_data))
        sentinel = holder_data / "BasicData" / "Game.dat"
        sentinel_bytes = sentinel.read_bytes()

        base_args = [
            "--version",
            "0.2.0-guard",
            "--data-root",
            str(holder_data),
            "--system-save",
            str(clean_sys),
            "--media-pak",
            str(media_pak),
            "--so",
            str(dummy_so),
            "--skip-build",
            "--skip-gradle",
        ]

        dangerous_targets = [
            holder_dir,               # parent of --data-root (holder/Data == data_root!)
            holder_data,              # equal to --data-root
            holder_data / "sub",      # child of --data-root
            self.repo / "work",       # would target repo work/Data!
            self.repo / "work" / "Data",
        ]
        for bad_stage_out in dangerous_targets:
            res = self._run_script([*base_args, "--stage-out", str(bad_stage_out)])
            self.assertNotEqual(
                res.returncode,
                0,
                msg=f"unsafe --stage-out {bad_stage_out} MUST be rejected",
            )
            self.assertIn("refusing", res.stderr.lower())
            self.assertEqual(
                sentinel.read_bytes(),
                sentinel_bytes,
                msg=f"data-root was modified when testing unsafe --stage-out {bad_stage_out}",
            )

    def test_release_validates_alias_and_password_and_accepts_env_vars(self) -> None:
        mock_data, clean_sys, media_pak, dummy_so = self._create_synthetic_inputs()
        ks_file = self.root / "release.jks"
        ks_file.write_bytes(b"fake-keystore-bytes")
        base_args = [
            "--version",
            "0.2.0-rel",
            "--data-root",
            str(mock_data),
            "--system-save",
            str(clean_sys),
            "--media-pak",
            str(media_pak),
            "--so",
            str(dummy_so),
            "--skip-build",
            "--dry-run",
        ]

        for mode_args in ([], ["--release"]):
            with self.subTest(mode_args=mode_args):
                # Keystore present, missing alias -> fail fast.
                env_no_alias = self._clean_env()
                env_no_alias["IMOUTO_KEYSTORE_FILE"] = str(ks_file)
                env_no_alias["IMOUTO_KEYSTORE_PASSWORD"] = "secret-pass"
                res_no_alias = self._run_script([*mode_args, *base_args], env=env_no_alias)
                self.assertNotEqual(res_no_alias.returncode, 0)
                self.assertIn("imouto_key_alias", res_no_alias.stderr.lower())

                # Keystore + alias present, missing password -> fail fast.
                env_no_pass = self._clean_env()
                env_no_pass["IMOUTO_KEYSTORE_FILE"] = str(ks_file)
                env_no_pass["IMOUTO_KEY_ALIAS"] = "release-key"
                res_no_pass = self._run_script([*mode_args, *base_args], env=env_no_pass)
                self.assertNotEqual(res_no_pass.returncode, 0)
                self.assertIn("imouto_keystore_password", res_no_pass.stderr.lower())

                # All release credentials provided purely via env vars (no plaintext --ks-pass) -> succeeds.
                env_ok = self._clean_env()
                env_ok["IMOUTO_KEYSTORE_FILE"] = str(ks_file)
                env_ok["IMOUTO_KEY_ALIAS"] = "release-key"
                env_ok["IMOUTO_KEYSTORE_PASSWORD"] = "secret-pass"
                res_ok = self._run_script([*mode_args, *base_args], env=env_ok)
                self.assertEqual(
                    res_ok.returncode,
                    0,
                    msg=f"stdout:\n{res_ok.stdout}\nstderr:\n{res_ok.stderr}",
                )
                self.assertNotIn("secret-pass", res_ok.stdout)
                self.assertNotIn("secret-pass", res_ok.stderr)

    def test_ks_pass_rejected_and_ks_pass_file_reads_password(self) -> None:
        mock_data, clean_sys, media_pak, dummy_so = self._create_synthetic_inputs()
        ks_file = self.root / "release-pass.jks"
        ks_file.write_bytes(b"fake-keystore-bytes")
        pass_file = self.root / "ks pass.txt"
        pass_file.write_bytes(b"file-store-pass\r\nignored-second-line\n")
        pass_file_no_nl = self.root / "ks pass no newline.txt"
        pass_file_no_nl.write_bytes(b"no-newline-pass")

        release_dry_args = [
            "--version",
            "0.2.0-ks",
            "--release",
            "--keystore",
            str(ks_file),
            "--ks-user",
            "release-key",
            "--data-root",
            str(mock_data),
            "--system-save",
            str(clean_sys),
            "--media-pak",
            str(media_pak),
            "--so",
            str(dummy_so),
            "--skip-build",
            "--dry-run",
        ]

        for ks_args in (
            ["--ks-pass", "plaintext-topsecret-123"],
            ["--ks-pass=plaintext-topsecret-123"],
            ["--ks-pass"],
            ["--ks-pass="],
        ):
            with self.subTest(ks_args=ks_args):
                res = self._run_script([*ks_args, *release_dry_args])
                self.assertNotEqual(res.returncode, 0, msg=f"{ks_args} must be rejected")
                self.assertIn("IMOUTO_KEYSTORE_PASSWORD", res.stderr)
                self.assertIn("IMOUTO_KEY_PASSWORD", res.stderr)
                self.assertIn("--ks-pass-file", res.stderr)
                self.assertIn("removed", res.stderr.lower())
                self.assertNotIn("plaintext-topsecret-123", res.stdout)
                self.assertNotIn("plaintext-topsecret-123", res.stderr)

        # --ks-pass-file <path> and --ks-pass-file=<path> both satisfy --release password gate.
        for ks_args in (
            ["--ks-pass-file", str(pass_file)],
            [f"--ks-pass-file={pass_file}"],
            ["--ks-pass-file", str(pass_file_no_nl)],
        ):
            with self.subTest(pass_args=ks_args):
                res = self._run_script([*release_dry_args, *ks_args])
                self.assertEqual(
                    res.returncode,
                    0,
                    msg=f"stdout:\n{res.stdout}\nstderr:\n{res.stderr}",
                )
                self.assertNotIn("file-store-pass", res.stdout)
                self.assertNotIn("file-store-pass", res.stderr)
                self.assertNotIn("no-newline-pass", res.stdout)
                self.assertNotIn("no-newline-pass", res.stderr)

        env_key_override = self._clean_env()
        env_key_override["IMOUTO_KEY_PASSWORD"] = "key-env-override-pass"
        res_override = self._run_script(
            [*release_dry_args, "--ks-pass-file", str(pass_file)],
            env=env_key_override,
        )
        self.assertEqual(res_override.returncode, 0, msg=res_override.stderr)
        self.assertNotIn("key-env-override-pass", res_override.stdout)

        # Missing or empty pass file fails with a clear --ks-pass-file error.
        res_missing = self._run_script(
            [*release_dry_args, "--ks-pass-file", str(self.root / "missing-pass.txt")]
        )
        self.assertNotEqual(res_missing.returncode, 0)
        self.assertIn("--ks-pass-file", res_missing.stderr)

        empty_pass = self.root / "empty-pass.txt"
        empty_pass.write_bytes(b"")
        res_empty = self._run_script(
            [*release_dry_args, "--ks-pass-file", str(empty_pass)]
        )
        self.assertNotEqual(res_empty.returncode, 0)
        self.assertIn("--ks-pass-file", res_empty.stderr)

        # Verify actual KEYSTORE_PASS / KEY_PASS values exported to Gradle:
        # KEYSTORE_PASS comes from pass-file first line; KEY_PASS prefers IMOUTO_KEY_PASSWORD.
        sdk_dir = self._make_synthetic_sdk(self.root / "sdk-ks-file")
        jdk21 = self._make_fake_jdk(self.root / "jdk-21-ks-file", "21.0.5")
        impl_gradle = self._make_mock_gradle(self.root / "mock-gradle-ks-impl")
        store_out = self.root / "recorded-store.txt"
        key_out = self.root / "recorded-key.txt"
        recorder_gradle = self.root / "mock-gradle-ks-recorder"
        recorder_gradle.write_text(
            "#!/usr/bin/env bash\n"
            "set -euo pipefail\n"
            'printf "%s" "${IMOUTO_KEYSTORE_PASSWORD-}" > "$RECORD_STORE_OUT"\n'
            'printf "%s" "${IMOUTO_KEY_PASSWORD-}" > "$RECORD_KEY_OUT"\n'
            f'exec bash "{impl_gradle.as_posix()}" "$@"\n',
            encoding="utf-8",
            newline="\n",
        )
        recorder_gradle.chmod(0o755)

        default_cert = (
            "568b54bb224985839a636b523eee9699652b789225155f4a15bedacb8915d36f"
        )
        apksigner_ok = self._make_mock_apksigner(
            self.root / "apksigner-ks-ok",
            f"Signer #1 certificate SHA-256 digest: {default_cert}\n",
        )
        base_env = self._clean_env()
        base_env["ANDROID_HOME"] = str(sdk_dir)
        base_env["ANDROID_SDK_ROOT"] = str(sdk_dir)
        base_env["JAVA_HOME"] = str(jdk21)
        base_env["APKSIGNER"] = str(apksigner_ok)
        base_env["RECORD_STORE_OUT"] = str(store_out)
        base_env["RECORD_KEY_OUT"] = str(key_out)
        base_env["IMOUTO_KEYSTORE_PASSWORD"] = "env-store-should-not-override-file"

        release_args = [
            "--version",
            "0.2.0-ksrel",
            "--data-root",
            str(mock_data),
            "--system-save",
            str(clean_sys),
            "--media-pak",
            str(media_pak),
            "--so",
            str(dummy_so),
            "--gradle",
            str(recorder_gradle),
            "--skip-build",
            "--keystore",
            str(ks_file),
            "--ks-user",
            "release-key",
            "--ks-pass-file",
            str(pass_file),
        ]

        with self._preserve_android_shell_outputs():
            res_a = self._run_script(release_args, env=base_env)
            self.assertEqual(
                res_a.returncode,
                0,
                msg=f"stdout:\n{res_a.stdout}\nstderr:\n{res_a.stderr}",
            )
            self.assertEqual(store_out.read_text(encoding="utf-8"), "file-store-pass")
            self.assertEqual(key_out.read_text(encoding="utf-8"), "file-store-pass")

            env_with_key = dict(base_env)
            env_with_key["IMOUTO_KEY_PASSWORD"] = "key-pass-env-wins"
            res_b = self._run_script(release_args, env=env_with_key)
            self.assertEqual(
                res_b.returncode,
                0,
                msg=f"stdout:\n{res_b.stdout}\nstderr:\n{res_b.stderr}",
            )
            self.assertEqual(store_out.read_text(encoding="utf-8"), "file-store-pass")
            self.assertEqual(key_out.read_text(encoding="utf-8"), "key-pass-env-wins")

    def test_auto_selects_compile_sdk_36_when_only_36_installed_and_jdk_21_over_27(self) -> None:
        mock_data, clean_sys, media_pak, dummy_so = self._create_synthetic_inputs()

        # Synthetic Android SDK with only android-36 (no android-35).
        sdk36 = self.root / "sdk-36-only"
        (sdk36 / "platform-tools").mkdir(parents=True)
        (sdk36 / "build-tools").mkdir(parents=True)
        (sdk36 / "platforms" / "android-36").mkdir(parents=True)

        # Synthetic JDK 27 (incompatible) and JDK 21 (compatible).
        jdk27 = self.root / "fake-jdk-27"
        jdk21 = self.root / "fake-jdk-21"
        for jdk_dir, ver in ((jdk27, "27.0.1.1"), (jdk21, "21.0.5")):
            java_bin = jdk_dir / "bin" / "java"
            java_bin.parent.mkdir(parents=True, exist_ok=True)
            java_bin.write_text(
                f"#!/usr/bin/env bash\necho 'openjdk version \"{ver}\"' >&2\n",
                encoding="utf-8",
                newline="\n",
            )
            java_bin.chmod(0o755)

        env = self._clean_env()
        env["ANDROID_HOME"] = str(sdk36)
        env["ANDROID_SDK_ROOT"] = str(sdk36)
        env["JAVA_HOME"] = str(jdk27)
        env["JAVA21_HOME"] = str(jdk21)
        self._add_fake_signing_env(env)

        res36 = self._run_script(
            [
                "--version",
                "0.2.0-sdk",
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
                "--media-pak",
                str(media_pak),
                "--so",
                str(dummy_so),
                "--skip-build",
                "--dry-run",
            ],
            env=env,
        )
        self.assertEqual(
            res36.returncode,
            0,
            msg=f"stdout:\n{res36.stdout}\nstderr:\n{res36.stderr}",
        )
        self.assertIn("compile-sdk   : 36", res36.stdout)
        self.assertIn("IMOUTO_COMPILE_SDK=36", res36.stdout)
        self.assertIn("JDK 21", res36.stdout)
        self.assertIn("overriding incompatible JDK 27", res36.stdout)

        # When android-35 IS present, prefer compileSdk=35.
        (sdk36 / "platforms" / "android-35").mkdir(parents=True)
        res35 = self._run_script(
            [
                "--version",
                "0.2.0-sdk",
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
                "--media-pak",
                str(media_pak),
                "--so",
                str(dummy_so),
                "--skip-build",
                "--dry-run",
            ],
            env=env,
        )
        self.assertEqual(res35.returncode, 0, msg=res35.stderr)
        self.assertIn("compile-sdk   : 35", res35.stdout)
        self.assertIn("IMOUTO_COMPILE_SDK=35", res35.stdout)

    @contextmanager
    def _preserve_android_shell_outputs(self):
        """Back up and restore platforms/android jniLibs/build APK paths mutated by mock-Gradle tests."""
        jnilibs_dir = self.app / "src" / "main" / "jniLibs"
        jnilibs_so = jnilibs_dir / "arm64-v8a" / "libwolf_shell.so"
        apk_outputs_dir = self.app / "build" / "outputs" / "apk"
        tracked = [
            jnilibs_so,
            apk_outputs_dir / "release" / "app-release.apk",
            apk_outputs_dir / "debug" / "app-debug.apk",
        ]
        backups: dict[Path, bytes | None] = {
            p: (p.read_bytes() if p.is_file() else None) for p in tracked
        }
        jnilibs_existed = jnilibs_dir.exists()
        apk_outputs_existed = apk_outputs_dir.exists()
        try:
            yield
        finally:
            for p, old_bytes in backups.items():
                if old_bytes is not None:
                    p.parent.mkdir(parents=True, exist_ok=True)
                    p.write_bytes(old_bytes)
                elif p.is_file():
                    p.unlink()
            if not jnilibs_existed and jnilibs_dir.exists():
                shutil.rmtree(jnilibs_dir, ignore_errors=True)
            if not apk_outputs_existed and apk_outputs_dir.exists():
                shutil.rmtree(apk_outputs_dir, ignore_errors=True)

    def _make_fake_jdk(self, jdk_dir: Path, version: str) -> Path:
        java_bin = jdk_dir / "bin" / "java"
        java_bin.parent.mkdir(parents=True, exist_ok=True)
        java_bin.write_text(
            f"#!/usr/bin/env bash\necho 'openjdk version \"{version}\"' >&2\n",
            encoding="utf-8",
            newline="\n",
        )
        java_bin.chmod(0o755)
        return jdk_dir

    @contextmanager
    def _preserve_default_media_pak(self):
        """Back up and restore work/out/android/media.pak when exercising build-pack."""
        default_pak = self.repo / "work" / "out" / "android" / "media.pak"
        backup_pak = self.root / "backup-default-media.pak"
        had_pak = default_pak.is_file()
        if had_pak:
            shutil.move(str(default_pak), str(backup_pak))
        try:
            yield default_pak
        finally:
            if default_pak.is_file():
                default_pak.unlink()
            if had_pak and backup_pak.is_file():
                default_pak.parent.mkdir(parents=True, exist_ok=True)
                shutil.move(str(backup_pak), str(default_pak))

    def _make_stub_media_pack(self, script_path: Path, payload: bytes) -> Path:
        script_path.parent.mkdir(parents=True, exist_ok=True)
        payload_file = script_path.with_suffix(".payload")
        payload_file.write_bytes(payload)
        script_path.write_text(
            f"""#!/usr/bin/env bash
set -euo pipefail
OUT=""
while [ "$#" -gt 0 ]; do
    case "$1" in
        --output) OUT="$2"; shift 2 ;;
        --root|--manifest|--compression|--zstd-level|--include-prefix) shift 2 ;;
        *) echo "unexpected arg: $1" >&2; exit 2 ;;
    esac
done
[ -n "$OUT" ] || {{ echo "missing --output" >&2; exit 2; }}
cp -- "$(dirname "$0")/{payload_file.name}" "$OUT"
""",
            encoding="utf-8",
            newline="\n",
        )
        script_path.chmod(0o755)
        return script_path

    def _make_mock_gradle(
        self,
        script_path: Path,
        *,
        extra_apk_entries: dict[str, bytes] | None = None,
    ) -> Path:
        script_path.parent.mkdir(parents=True, exist_ok=True)
        extra_repr = repr(
            {k: v.decode("latin1") for k, v in (extra_apk_entries or {}).items()}
        )
        helper_source = inspect.getsource(_write_apk_entry)
        script_path.write_text(
            f"""#!/usr/bin/env bash
set -euo pipefail
task="${{1:-}}"
if [ "$task" != ":app:assembleRelease" ]; then
    echo "error: mock gradle expected :app:assembleRelease, got '$task'" >&2
    exit 2
fi
out_apk="app/build/outputs/apk/release/app-release.apk"
mkdir -p "$(dirname "$out_apk")"
python_bin="${{PYTHON_BIN:-}}"
if [ -z "$python_bin" ]; then
    if command -v python3 >/dev/null 2>&1 && python3 -c "" >/dev/null 2>&1; then
        python_bin="python3"
    else
        python_bin="python"
    fi
fi
"$python_bin" - "$out_apk" <<'PY'
import os
import struct
import sys
import zipfile
from pathlib import Path

{helper_source}

out_apk = Path(sys.argv[1])
main_dir = Path("app/src/main")
data_dir = main_dir / "assets" / "Data"
so_path = main_dir / "jniLibs" / "arm64-v8a" / "libwolf_shell.so"
extra_entries = {extra_repr}

with zipfile.ZipFile(out_apk, "w") as zf:
    _write_apk_entry(zf, "lib/arm64-v8a/libwolf_shell.so", so_path.read_bytes())
    for root, _, files in os.walk(data_dir):
        for fname in sorted(files):
            full = Path(root) / fname
            rel = full.relative_to(data_dir).as_posix()
            comp = zipfile.ZIP_STORED if rel == "media.pak" else zipfile.ZIP_DEFLATED
            _write_apk_entry(zf, f"assets/Data/{{rel}}", full.read_bytes(), comp)
    for entry_name, raw_latin1 in extra_entries.items():
        zf.writestr(entry_name, raw_latin1.encode("latin1"), compress_type=zipfile.ZIP_DEFLATED)
PY
""",
            encoding="utf-8",
            newline="\n",
        )
        script_path.chmod(0o755)
        return script_path

    def _make_mock_apksigner(
        self, script_path: Path, stdout_body: str, *, exit_code: int = 0
    ) -> Path:
        if "certificate SHA-256 digest:" in stdout_body and "certificate DN:" not in stdout_body:
            stdout_body = "Signer #1 certificate DN: CN=Synthetic Release\n" + stdout_body
        script_path.parent.mkdir(parents=True, exist_ok=True)
        out_file = script_path.with_suffix(".out")
        out_file.write_bytes(stdout_body.encode("utf-8"))
        script_path.write_text(
            f"""#!/usr/bin/env bash
cat "$(dirname "$0")/{out_file.name}"
exit {exit_code}
""",
            encoding="utf-8",
            newline="\n",
        )
        script_path.chmod(0o755)
        return script_path

    def _make_synthetic_sdk(self, sdk_dir: Path) -> Path:
        (sdk_dir / "platform-tools").mkdir(parents=True, exist_ok=True)
        tools = sdk_dir / "build-tools" / "35.0.0"
        tools.mkdir(parents=True, exist_ok=True)
        for name, body in (
            ("aapt2", """[ "$1 $2" = "dump badging" ] || exit 2
echo "package: name='com.inusuku.imoutolife' versionCode='$IMOUTO_VERSION_CODE' versionName='$IMOUTO_VERSION_NAME'"
echo "minSdkVersion:'26'"
echo "native-code: 'arm64-v8a'"
"""),
            ("zipalign", """[ "$1 $2 $3 $4" = "-c -P 16 4" ] || exit 2
exit "${MOCK_ZIPALIGN_EXIT:-0}"
"""),
        ):
            (tools / name).write_text(
                "#!/usr/bin/env bash\nset -eu\n" + body, encoding="utf-8", newline="\n"
            )
            (tools / name).chmod(0o755)
        (sdk_dir / "platforms" / "android-35").mkdir(parents=True, exist_ok=True)
        return sdk_dir

    def test_badging_rejects_debug_and_incompatible_upgrade_metadata(self) -> None:
        good = (
            "package: name='com.inusuku.imoutolife' versionCode='106' versionName='0.2.0'\n"
            "minSdkVersion:'26'\nnative-code: 'arm64-v8a'\n"
        )
        android_apk.verify_badging(good, "0.2.0", 106)
        android_apk.verify_badging(good.replace("minSdkVersion", "sdkVersion"), "0.2.0", 106)
        for bad in (
            good + "application-debuggable\n",
            good + good,
            good.replace("imoutolife", "other"),
            good.replace("0.2.0", "0.1.5"),
            good.replace("106", "105"),
            good.replace("26", "25"),
            good.replace("'arm64-v8a'", "'arm64-v8a' 'x86_64'"),
        ):
            with self.subTest(badging=bad), self.assertRaises(ValueError):
                android_apk.verify_badging(bad, "0.2.0", 106)

    def test_every_apk_library_and_load_segment_must_support_16_kb(self) -> None:
        apk = self.root / "app.apk"
        staged = self.root / "staged"
        staged.mkdir()
        (staged / "media.pak").write_bytes(b"media")
        helper = "lib/arm64-v8a/libhelper.so"
        stored = zipfile.ZIP_STORED
        for name, payload, compression, error in (
            (helper, _elf(16384, 4096), stored, r"LOAD\[1\]"),
            (helper, _elf(24576), stored, "16 KB"),
            (helper, _elf(), stored, "missing ELF LOAD"),
            (helper, _elf(16384)[:-3], stored, "header table"),
            (helper, _elf(16384).replace(b"\xb7\0", b"\x3e\0"), stored, "AArch64"),
            (helper, _elf(16384), zipfile.ZIP_DEFLATED, "uncompressed"),
            (helper.replace("arm64-v8a", "x86_64"), _elf(16384), stored, "unexpected"),
            (helper, _elf(65536), stored, None),
        ):
            with self.subTest(name=name, expected_error=error):
                with zipfile.ZipFile(apk, "w") as archive:
                    _write_apk_entry(archive, "lib/arm64-v8a/libwolf_shell.so", _elf(16384, 16384))
                    _write_apk_entry(archive, name, payload, compression)
                    _write_apk_entry(archive, "assets/Data/media.pak", b"media")
                if error:
                    with self.assertRaisesRegex(ValueError, error):
                        android_apk.verify_payload(apk, staged)
                else:
                    self.assertEqual(android_apk.verify_payload(apk, staged), (2, 3))
        (staged / "media.pak").write_bytes(b"other")
        with self.assertRaisesRegex(ValueError, "content differs"):
            android_apk.verify_payload(apk, staged)

    def test_default_and_release_alias_enforce_apksigner_cert_verification(self) -> None:
        default_cert = (
            "568b54bb224985839a636b523eee9699652b789225155f4a15bedacb8915d36f"
        )
        default_cert_colons_upper = ":".join(
            default_cert[i : i + 2].upper() for i in range(0, len(default_cert), 2)
        )
        wrong_cert = "de" * 32

        mock_data, clean_sys, media_pak, dummy_so = self._create_synthetic_inputs()
        ks_file = self.root / "release.jks"
        ks_file.write_bytes(b"fake-release-keystore")
        sdk_dir = self._make_synthetic_sdk(self.root / "sdk-cert-test")
        jdk21 = self._make_fake_jdk(self.root / "jdk-21-cert", "21.0.5")
        mock_gradle = self._make_mock_gradle(self.root / "mock-gradle")

        apksigner_ok = self._make_mock_apksigner(
            self.root / "apksigner-ok",
            (
                "Signer #1 certificate DN: CN=ImoutoLife\r\n"
                f"Signer #1 certificate SHA-256 digest: {default_cert_colons_upper}\r\n"
            ),
        )
        apksigner_bad = self._make_mock_apksigner(
            self.root / "apksigner-bad",
            f"Signer #1 certificate SHA-256 digest: {wrong_cert}\n",
        )
        apksigner_err = self._make_mock_apksigner(
            self.root / "apksigner-err",
            "DOES NOT VERIFY\nERROR: No JAR signatures\n",
            exit_code=1,
        )

        def make_env(apksigner_path: Path | None) -> dict[str, str]:
            env = self._clean_env()
            env["ANDROID_HOME"] = str(sdk_dir)
            env["ANDROID_SDK_ROOT"] = str(sdk_dir)
            env["JAVA_HOME"] = str(jdk21)
            env["IMOUTO_KEYSTORE_FILE"] = str(ks_file)
            env["IMOUTO_KEY_ALIAS"] = "imoutolife"
            env["IMOUTO_KEYSTORE_PASSWORD"] = "test-pass"
            if apksigner_path is not None:
                env["APKSIGNER"] = str(apksigner_path)
            return env

        def run_pack(out_dir: Path, extra_args: list[str], env: dict[str, str]):
            return self._run_script(
                [
                    "--version",
                    "0.2.0-cert",
                    "--data-root",
                    str(mock_data),
                    "--system-save",
                    str(clean_sys),
                    "--media-pak",
                    str(media_pak),
                    "--so",
                    str(dummy_so),
                    "--out-dir",
                    str(out_dir),
                    "--gradle",
                    str(mock_gradle),
                    "--skip-build",
                    *extra_args,
                ],
                env=env,
            )

        with self._preserve_android_shell_outputs():
            # 1) Default mode (no --release flag) uses :app:assembleRelease and verifies default v0.1.5 cert.
            out_default = self.root / "dist-cert-default"
            res_default = run_pack(out_default, [], make_env(apksigner_ok))
            self.assertEqual(
                res_default.returncode,
                0,
                msg=f"stdout:\n{res_default.stdout}\nstderr:\n{res_default.stderr}",
            )
            self.assertIn(":app:assembleRelease", res_default.stdout)
            self.assertIn("2 ELF LOAD segments aligned to 16 KB", res_default.stdout)
            self.assertIn("verified APK signing cert SHA-256 (", res_default.stdout)
            self.assertIn("RELEASE_AUDIT_OK", res_default.stdout)
            self.assertTrue((out_default / "ImoutoLife-0.2.0-cert-shell-android-arm64.apk").is_file())
            self.assertTrue((out_default / "SHA256SUMS.txt").is_file())

            # 2) --release compatibility alias behaves identically and passes.
            out_ok = self.root / "dist-cert-ok"
            res_ok = run_pack(out_ok, ["--release"], make_env(apksigner_ok))
            self.assertEqual(
                res_ok.returncode,
                0,
                msg=f"stdout:\n{res_ok.stdout}\nstderr:\n{res_ok.stderr}",
            )
            self.assertIn("verified APK signing cert SHA-256 (", res_ok.stdout)
            self.assertIn("RELEASE_AUDIT_OK", res_ok.stdout)
            self.assertTrue((out_ok / "ImoutoLife-0.2.0-cert-shell-android-arm64.apk").is_file())
            self.assertTrue((out_ok / "SHA256SUMS.txt").is_file())

            # 3) Mismatched fingerprint -> fails before writing SHA256SUMS.txt.
            out_bad = self.root / "dist-cert-bad"
            res_bad = run_pack(out_bad, [], make_env(apksigner_bad))
            self.assertNotEqual(res_bad.returncode, 0)
            self.assertNotIn(wrong_cert, res_bad.stderr)
            self.assertNotIn(default_cert, res_bad.stderr)
            self.assertIn("signing certificate SHA-256 mismatch", res_bad.stderr)
            self.assertIn("v0.1.5", res_bad.stderr)
            self.assertFalse((out_bad / "SHA256SUMS.txt").exists())
            self.assertFalse(list(out_bad.glob("*.apk")))

            multiple = self._make_mock_apksigner(
                self.root / "multiple",
                f"Signer #1 certificate SHA-256 digest: {default_cert}\n"
                f"Signer #2 certificate SHA-256 digest: {wrong_cert}\n",
            )
            res_multi = run_pack(out_bad, [], make_env(multiple))
            self.assertNotEqual(res_multi.returncode, 0)
            self.assertIn("exactly one APK signer", res_multi.stderr)

            env = make_env(apksigner_ok)
            env["MOCK_ZIPALIGN_EXIT"] = "1"
            res_alignment = run_pack(out_bad, [], env)
            self.assertNotEqual(res_alignment.returncode, 0)
            self.assertIn("zipalign 16 KB check failed", res_alignment.stderr)
            self.assertFalse(list(out_bad.glob("*.apk")))

            # 4) apksigner verify exits non-zero -> fails before writing SHA256SUMS.txt.
            out_err = self.root / "dist-cert-err"
            res_err = run_pack(out_err, [], make_env(apksigner_err))
            self.assertNotEqual(res_err.returncode, 0)
            self.assertIn("apksigner verify failed", res_err.stderr)
            self.assertFalse((out_err / "SHA256SUMS.txt").exists())

            # 5) Missing apksigner -> fails with clear error.
            out_missing = self.root / "dist-cert-missing"
            res_missing = run_pack(
                out_missing,
                [],
                make_env(self.root / "does-not-exist-apksigner"),
            )
            self.assertNotEqual(res_missing.returncode, 0)
            self.assertIn("apksigner not found", res_missing.stderr)
            self.assertFalse((out_missing / "SHA256SUMS.txt").exists())

            # 6) --debug is rejected even with valid signing creds and apksigner.
            out_debug = self.root / "dist-cert-debug"
            res_debug = run_pack(out_debug, ["--debug"], make_env(apksigner_ok))
            self.assertNotEqual(res_debug.returncode, 0)
            self.assertIn("release-only", res_debug.stderr.lower())
            self.assertFalse((out_debug / "SHA256SUMS.txt").exists())

    def test_debug_certificate_is_rejected_even_with_matching_pin(self) -> None:
        cert = "ab" * 32
        signer = self._make_mock_apksigner(
            self.root / "debug-signer",
            "Signer #1 certificate DN: CN=Android Debug,O=Android,C=US\n"
            f"Signer #1 certificate SHA-256 digest: {cert}\n",
        )
        data, system, media, native = self._create_synthetic_inputs()
        sdk = self._make_synthetic_sdk(self.root / "sdk")
        jdk = self._make_fake_jdk(self.root / "jdk-21", "21.0.5")
        gradle = self._make_mock_gradle(self.root / "gradle")
        env = self._clean_env()
        self._add_fake_signing_env(env)
        env.update(ANDROID_HOME=str(sdk), ANDROID_SDK_ROOT=str(sdk), JAVA_HOME=str(jdk),
                   APKSIGNER=str(signer), IMOUTO_EXPECTED_CERT_SHA256=cert)
        out = self.root / "rejected-debug"
        with self._preserve_android_shell_outputs():
            result = self._run_script([
                "--version", "0.2.0", "--data-root", str(data), "--system-save", str(system),
                "--media-pak", str(media), "--so", str(native), "--out-dir", str(out),
                "--gradle", str(gradle), "--skip-build",
            ], env=env)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("debug signing certificate refused", result.stderr)
        self.assertFalse(list(out.glob("*.apk")))
        self.assertFalse((out / "SHA256SUMS.txt").exists())

    def test_release_expected_cert_override_and_validation(self) -> None:
        custom_cert = "ab" * 32
        custom_cert_colons = ":".join(
            custom_cert[i : i + 2].upper() for i in range(0, len(custom_cert), 2)
        )
        mock_data, clean_sys, media_pak, dummy_so = self._create_synthetic_inputs()
        ks_file = self.root / "release-override.jks"
        ks_file.write_bytes(b"fake-release-keystore")
        sdk_dir = self._make_synthetic_sdk(self.root / "sdk-override")
        jdk21 = self._make_fake_jdk(self.root / "jdk-21-override", "21.0.5")
        mock_gradle = self._make_mock_gradle(self.root / "mock-gradle-override")
        apksigner_custom = self._make_mock_apksigner(
            self.root / "apksigner-custom",
            f"Signer #1 certificate SHA-256 digest: {custom_cert}\n",
        )

        base_env = self._clean_env()
        base_env["ANDROID_HOME"] = str(sdk_dir)
        base_env["ANDROID_SDK_ROOT"] = str(sdk_dir)
        base_env["JAVA_HOME"] = str(jdk21)
        base_env["IMOUTO_KEYSTORE_FILE"] = str(ks_file)
        base_env["IMOUTO_KEY_ALIAS"] = "imoutolife"
        base_env["IMOUTO_KEYSTORE_PASSWORD"] = "test-pass"
        base_env["APKSIGNER"] = str(apksigner_custom)

        # Reject invalid/empty CLI and env overrides immediately (never silently skip).
        dry_base = [
            "--version",
            "0.2.0-ov",
            "--release",
            "--data-root",
            str(mock_data),
            "--system-save",
            str(clean_sys),
            "--media-pak",
            str(media_pak),
            "--so",
            str(dummy_so),
            "--skip-build",
            "--dry-run",
        ]
        for bad_val in ("", "abcd", "z" * 64, "   "):
            r_cli = self._run_script(
                [*dry_base, "--expected-cert-sha256", bad_val], env=base_env
            )
            self.assertNotEqual(
                r_cli.returncode, 0, msg=f"CLI bad cert {bad_val!r} should fail"
            )
            env_bad = dict(base_env)
            env_bad["IMOUTO_EXPECTED_CERT_SHA256"] = bad_val
            r_env = self._run_script(dry_base, env=env_bad)
            self.assertNotEqual(
                r_env.returncode, 0, msg=f"env bad cert {bad_val!r} should fail"
            )

        with self._preserve_android_shell_outputs():
            # CLI --expected-cert-sha256 override succeeds.
            out_cli = self.root / "dist-override-cli"
            res_cli = self._run_script(
                [
                    "--version",
                    "0.2.0-ov",
                    "--release",
                    "--expected-cert-sha256",
                    custom_cert_colons,
                    "--data-root",
                    str(mock_data),
                    "--system-save",
                    str(clean_sys),
                    "--media-pak",
                    str(media_pak),
                    "--so",
                    str(dummy_so),
                    "--out-dir",
                    str(out_cli),
                    "--gradle",
                    str(mock_gradle),
                    "--skip-build",
                ],
                env=base_env,
            )
            self.assertEqual(
                res_cli.returncode,
                0,
                msg=f"stdout:\n{res_cli.stdout}\nstderr:\n{res_cli.stderr}",
            )
            self.assertIn("verified APK signing cert SHA-256 (", res_cli.stdout)

            # Env IMOUTO_EXPECTED_CERT_SHA256 override succeeds.
            out_env = self.root / "dist-override-env"
            env_override = dict(base_env)
            env_override["IMOUTO_EXPECTED_CERT_SHA256"] = custom_cert_colons
            res_env = self._run_script(
                [
                    "--version",
                    "0.2.0-ov",
                    "--release",
                    "--data-root",
                    str(mock_data),
                    "--system-save",
                    str(clean_sys),
                    "--media-pak",
                    str(media_pak),
                    "--so",
                    str(dummy_so),
                    "--out-dir",
                    str(out_env),
                    "--gradle",
                    str(mock_gradle),
                    "--skip-build",
                ],
                env=env_override,
            )
            self.assertEqual(
                res_env.returncode,
                0,
                msg=f"stdout:\n{res_env.stdout}\nstderr:\n{res_env.stderr}",
            )
            self.assertIn("verified APK signing cert SHA-256 (", res_env.stdout)

    def test_release_discovers_newest_apksigner_in_sdk_build_tools_with_spaces(self) -> None:
        default_cert = (
            "568b54bb224985839a636b523eee9699652b789225155f4a15bedacb8915d36f"
        )
        mock_data, clean_sys, media_pak, dummy_so = self._create_synthetic_inputs()
        ks_file = self.root / "release-bt.jks"
        ks_file.write_bytes(b"fake-release-keystore")
        sdk_dir = self._make_synthetic_sdk(self.root / "Android SDK Space")
        jdk21 = self._make_fake_jdk(self.root / "jdk-21-bt", "21.0.5")
        mock_gradle = self._make_mock_gradle(self.root / "mock-gradle-bt")

        # Older build-tools returns wrong cert; newest build-tools returns right cert.
        self._make_mock_apksigner(
            sdk_dir / "build-tools" / "34.0.0" / "apksigner",
            f"Signer #1 certificate SHA-256 digest: {'11' * 32}\n",
        )
        self._make_mock_apksigner(
            sdk_dir / "build-tools" / "36.0.0" / "apksigner",
            f"Signer #1 certificate SHA-256 digest: {default_cert}\n",
        )

        env = self._clean_env()
        env["ANDROID_HOME"] = str(sdk_dir)
        env["ANDROID_SDK_ROOT"] = str(sdk_dir)
        env["JAVA_HOME"] = str(jdk21)
        env["IMOUTO_KEYSTORE_FILE"] = str(ks_file)
        env["IMOUTO_KEY_ALIAS"] = "imoutolife"
        env["IMOUTO_KEYSTORE_PASSWORD"] = "test-pass"

        with self._preserve_android_shell_outputs():
            out_dir = self.root / "dist-bt"
            res = self._run_script(
                [
                    "--version",
                    "0.2.0-bt",
                    "--release",
                    "--data-root",
                    str(mock_data),
                    "--system-save",
                    str(clean_sys),
                    "--media-pak",
                    str(media_pak),
                    "--so",
                    str(dummy_so),
                    "--out-dir",
                    str(out_dir),
                    "--gradle",
                    str(mock_gradle),
                    "--skip-build",
                ],
                env=env,
            )
            self.assertEqual(
                res.returncode,
                0,
                msg=f"stdout:\n{res.stdout}\nstderr:\n{res.stderr}",
            )
            self.assertIn("build-tools/36.0.0/apksigner", res.stdout)

    def test_jdk_auto_discovery_handles_paths_with_spaces(self) -> None:
        script_text = SCRIPT_PATH.read_text(encoding="utf-8")
        self.assertNotIn("glob_matches=($pattern)", script_text)
        self.assertNotIn("shellcheck disable=SC2206", script_text)

        mock_data, clean_sys, media_pak, dummy_so = self._create_synthetic_inputs()
        sdk_dir = self._make_synthetic_sdk(self.root / "sdk-jdk-space")
        jdk27 = self._make_fake_jdk(self.root / "fake-jdk-27-space", "27.0.1")

        space_root = self.root / "Windows Drive Space"
        self._make_fake_jdk(
            space_root / "Program Files" / "Java" / "jdk-21.0.4", "21.0.4"
        )
        self._make_fake_jdk(
            space_root / "Program Files" / "Java" / "jdk-21.0.9", "21.0.9"
        )

        env = self._clean_env()
        env["ANDROID_HOME"] = str(sdk_dir)
        env["ANDROID_SDK_ROOT"] = str(sdk_dir)
        env["JAVA_HOME"] = str(jdk27)
        env["IMOUTO_JDK_SEARCH_ROOT"] = str(space_root)
        self._add_fake_signing_env(env)

        res = self._run_script(
            [
                "--version",
                "0.2.0-jdk",
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
                "--media-pak",
                str(media_pak),
                "--so",
                str(dummy_so),
                "--skip-build",
                "--dry-run",
            ],
            env=env,
        )
        self.assertEqual(
            res.returncode,
            0,
            msg=f"stdout:\n{res.stdout}\nstderr:\n{res.stderr}",
        )
        self.assertIn("Windows Drive Space/Program Files/Java/jdk-21.0.9", res.stdout)
        self.assertIn("overriding incompatible JDK 27", res.stdout)

    def test_save_dir_only_allows_system_sav_in_stage_and_apk(self) -> None:
        mock_data, clean_sys, media_pak, dummy_so = self._create_synthetic_inputs()
        # Add miscellaneous files under source Save/ in addition to SaveData01.sav.
        (mock_data / "Save" / "misc.dat").write_bytes(b"MISC-SAVE-JUNK")
        (mock_data / "Save" / "System.sav.bak").write_bytes(b"BACKUP-JUNK")
        nested_dir = mock_data / "Save" / "nested"
        nested_dir.mkdir(parents=True, exist_ok=True)
        (nested_dir / "notes.txt").write_bytes(b"NESTED-JUNK")

        sdk_dir = self._make_synthetic_sdk(self.root / "sdk-save-check")
        jdk21 = self._make_fake_jdk(self.root / "jdk-21-save", "21.0.5")
        gradle_clean = self._make_mock_gradle(self.root / "gradle-clean")
        gradle_misc = self._make_mock_gradle(
            self.root / "gradle-misc",
            extra_apk_entries={"assets/Data/Save/extra.dat": b"STRAY-FILE"},
        )
        gradle_savedata = self._make_mock_gradle(
            self.root / "gradle-savedata",
            extra_apk_entries={"assets/Data/Save/SaveData01.sav": b"STRAY-SLOT"},
        )

        default_cert = (
            "568b54bb224985839a636b523eee9699652b789225155f4a15bedacb8915d36f"
        )
        apksigner_ok = self._make_mock_apksigner(
            self.root / "apksigner-save-ok",
            f"Signer #1 certificate SHA-256 digest: {default_cert}\n",
        )
        env = self._clean_env()
        env["ANDROID_HOME"] = str(sdk_dir)
        env["ANDROID_SDK_ROOT"] = str(sdk_dir)
        env["JAVA_HOME"] = str(jdk21)
        env["APKSIGNER"] = str(apksigner_ok)
        self._add_fake_signing_env(env)

        def run_with(gradle_bin: Path, out_dir: Path):
            return self._run_script(
                [
                    "--version",
                    "0.2.0-save",
                    "--data-root",
                    str(mock_data),
                    "--system-save",
                    str(clean_sys),
                    "--media-pak",
                    str(media_pak),
                    "--so",
                    str(dummy_so),
                    "--out-dir",
                    str(out_dir),
                    "--gradle",
                    str(gradle_bin),
                    "--skip-build",
                ],
                env=env,
            )

        with self._preserve_android_shell_outputs():
            # Clean build strips all source Save/ extras and ships only System.sav.
            out_ok = self.root / "dist-save-ok"
            res_ok = run_with(gradle_clean, out_ok)
            self.assertEqual(
                res_ok.returncode,
                0,
                msg=f"stdout:\n{res_ok.stdout}\nstderr:\n{res_ok.stderr}",
            )
            apk_ok = out_ok / "ImoutoLife-0.2.0-save-shell-android-arm64.apk"
            with zipfile.ZipFile(apk_ok, "r") as zf:
                save_entries = sorted(
                    n for n in zf.namelist() if n.lower().startswith("assets/data/save/")
                )
                self.assertEqual(save_entries, ["assets/Data/Save/System.sav"])
                self.assertEqual(
                    zf.read("assets/Data/Save/System.sav"), clean_sys.read_bytes()
                )

            # APK with miscellaneous extra file under assets/Data/Save/ MUST fail.
            out_misc = self.root / "dist-save-misc"
            res_misc = run_with(gradle_misc, out_misc)
            self.assertNotEqual(res_misc.returncode, 0)
            self.assertIn("forbidden save artifact: assets/Data/Save/extra.dat", res_misc.stdout)
            self.assertFalse((out_misc / "SHA256SUMS.txt").exists())

            # APK with SaveData01.sav under assets/Data/Save/ MUST fail.
            out_slot = self.root / "dist-save-slot"
            res_slot = run_with(gradle_savedata, out_slot)
            self.assertNotEqual(res_slot.returncode, 0)
            self.assertIn("forbidden save artifact", res_slot.stdout)
            self.assertFalse((out_slot / "SHA256SUMS.txt").exists())

            # A changed stage can still compare equal to the APK built from it.
            changed = self._make_mock_gradle(self.root / "gradle-changed-stage")
            changed.write_bytes(changed.read_bytes().replace(
                b"with zipfile.ZipFile(out_apk",
                b'save = data_dir / "Save/System.sav"\n'
                b'save.write_bytes(b"x" * save.stat().st_size)\n'
                b"with zipfile.ZipFile(out_apk",
            ))
            out_changed = self.root / "dist-changed"
            result = run_with(changed, out_changed)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("System.sav SHA-256", result.stderr, result.stdout)
            self.assertFalse(out_changed.exists())
            previous = {p.name: p.read_bytes() for p in out_ok.iterdir() if p.is_file()}
            self.assertIn("SHA256SUMS.txt", previous)
            self.assertIn(apk_ok.name, previous)
            result = run_with(changed, out_ok)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("System.sav SHA-256", result.stderr, result.stdout)
            self.assertEqual({p.name: p.read_bytes() for p in out_ok.iterdir() if p.is_file()}, previous)

    def test_media_pack_bin_env_override_and_invalid_error(self) -> None:
        mock_data, clean_sys, _, _ = self._create_synthetic_inputs(include_media=True)
        stub_payload = b"WOLFPAK-from-MEDIA_PACK_BIN-override-v1"
        stub_bin = self._make_stub_media_pack(
            self.root / "media pack dir" / "stub media-pack.sh", stub_payload
        )

        # 1) --dry-run respects MEDIA_PACK_BIN (including paths with spaces).
        env_ok = self._clean_env()
        env_ok["MEDIA_PACK_BIN"] = str(stub_bin)
        res_dry = self._run_script(
            [
                "--version",
                "0.2.0-mp",
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
                "--skip-gradle",
                "--dry-run",
            ],
            env=env_ok,
        )
        self.assertEqual(
            res_dry.returncode,
            0,
            msg=f"stdout:\n{res_dry.stdout}\nstderr:\n{res_dry.stderr}",
        )
        self.assertIn("media-pack available:", res_dry.stdout)
        self.assertIn("stub media-pack.sh", res_dry.stdout)

        # 2) Real build-pack run uses MEDIA_PACK_BIN without clobbering it.
        stage_out = self.root / "stage media pack"
        with self._preserve_default_media_pak():
            res_real = self._run_script(
                [
                    "--version",
                    "0.2.0-mp",
                    "--data-root",
                    str(mock_data),
                    "--system-save",
                    str(clean_sys),
                    "--no-delta",
                    "--skip-gradle",
                    "--stage-out",
                    str(stage_out),
                ],
                env=env_ok,
            )
            self.assertEqual(
                res_real.returncode,
                0,
                msg=f"stdout:\n{res_real.stdout}\nstderr:\n{res_real.stderr}",
            )
            self.assertEqual(
                (stage_out / "Data" / "media.pak").read_bytes(), stub_payload
            )

        # 3) Non-existent MEDIA_PACK_BIN fails fast in real run and warns in dry-run.
        env_bad = self._clean_env()
        env_bad["MEDIA_PACK_BIN"] = str(self.root / "no-such-media-pack")
        res_bad_dry = self._run_script(
            [
                "--version",
                "0.2.0-mp",
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
                "--skip-gradle",
                "--dry-run",
            ],
            env=env_bad,
        )
        self.assertEqual(res_bad_dry.returncode, 0, msg=res_bad_dry.stderr)
        self.assertIn("MEDIA_PACK_BIN", res_bad_dry.stderr)

        with self._preserve_default_media_pak():
            res_bad_real = self._run_script(
                [
                    "--version",
                    "0.2.0-mp",
                    "--data-root",
                    str(mock_data),
                    "--system-save",
                    str(clean_sys),
                    "--skip-gradle",
                ],
                env=env_bad,
            )
            self.assertNotEqual(res_bad_real.returncode, 0)
            self.assertIn("MEDIA_PACK_BIN", res_bad_real.stderr)

    def test_script_hygiene_env_stderr_and_safe_drive_root_loop(self) -> None:
        android_pkg_text = SCRIPT_PATH.read_text(encoding="utf-8")
        build_android_text = (REPO_ROOT / "tools" / "build-shell-android.sh").read_text(
            encoding="utf-8"
        )

        # Neither script may swallow env.sh stderr with 2>&1.
        self.assertNotIn("env.sh >/dev/null 2>&1", android_pkg_text)
        self.assertNotIn("env.sh >/dev/null 2>&1", build_android_text)

        # windows_drive_roots must be read with while IFS= read -r raw (not unquoted word-split for).
        self.assertNotIn("for raw in $(windows_drive_roots)", android_pkg_text)
        self.assertIn("while IFS= read -r raw", android_pkg_text)
        self.assertIn("< <(windows_drive_roots)", android_pkg_text)

        # End-to-end staging with spaces in data-root, system-save, media-pak, and stage-out.
        spaced_base = self.root / "dir with spaces"
        spaced_base.mkdir(parents=True, exist_ok=True)
        mock_data, clean_sys, media_pak, _ = self._create_synthetic_inputs()
        spaced_data = spaced_base / "game data"
        spaced_sys = spaced_base / "retail save" / "System.sav"
        spaced_pak = spaced_base / "media archive.pak"
        spaced_stage = spaced_base / "stage output"
        shutil.move(str(mock_data), str(spaced_data))
        spaced_sys.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(clean_sys, spaced_sys)
        shutil.copy2(media_pak, spaced_pak)

        res = self._run_script(
            [
                "--version",
                "0.2.0-space",
                "--data-root",
                str(spaced_data),
                "--system-save",
                str(spaced_sys),
                "--media-pak",
                str(spaced_pak),
                "--skip-build",
                "--skip-gradle",
                "--stage-out",
                str(spaced_stage),
            ]
        )
        self.assertEqual(
            res.returncode,
            0,
            msg=f"stdout:\n{res.stdout}\nstderr:\n{res.stderr}",
        )
        self.assertEqual(
            sorted(p.name for p in (spaced_stage / "Data" / "Save").iterdir()),
            ["System.sav"],
        )

    def _make_stub_media_raw(self, script_path: Path) -> Path:
        script_path.parent.mkdir(parents=True, exist_ok=True)
        script_path.write_text(
            "#!/usr/bin/env bash\nexit 0\n",
            encoding="utf-8",
            newline="\n",
        )
        script_path.chmod(0o755)
        return script_path

    def _make_recording_media_pack(
        self, script_path: Path, call_log: Path, payload: bytes
    ) -> Path:
        script_path.parent.mkdir(parents=True, exist_ok=True)
        payload_file = script_path.with_suffix(".payload")
        payload_file.write_bytes(payload)
        script_path.write_text(
            f"""#!/usr/bin/env bash
set -euo pipefail
ROOT=""
MANIFEST=""
OUT=""
PREFIXES=()
while [ "$#" -gt 0 ]; do
    case "$1" in
        --root) ROOT="$2"; shift 2 ;;
        --manifest) MANIFEST="$2"; shift 2 ;;
        --output) OUT="$2"; shift 2 ;;
        --include-prefix) PREFIXES+=("$2"); shift 2 ;;
        --compression|--zstd-level) shift 2 ;;
        *) echo "unexpected arg: $1" >&2; exit 2 ;;
    esac
done
[ -n "$OUT" ] || {{ echo "missing --output" >&2; exit 2; }}
python_bin="${{PYTHON_BIN:-}}"
if [ -z "$python_bin" ]; then
    if command -v python3 >/dev/null 2>&1 && python3 -c "" >/dev/null 2>&1; then
        python_bin="python3"
    else
        python_bin="python"
    fi
fi
"$python_bin" - {str(call_log)!r} "$ROOT" "$MANIFEST" "$OUT" "${{PREFIXES[@]}}" <<'PY'
import json
import sys
from pathlib import Path

log_path = Path(sys.argv[1])
entry = {{
    "tool": "media_pack",
    "root": str(Path(sys.argv[2]).resolve()),
    "manifest": str(Path(sys.argv[3]).resolve()),
    "output": sys.argv[4],
    "prefixes": sys.argv[5:],
}}
with log_path.open("a", encoding="utf-8", newline="\\n") as handle:
    handle.write(json.dumps(entry) + "\\n")
PY
cp -- "$(dirname "$0")/{payload_file.name}" "$OUT"
""",
            encoding="utf-8",
            newline="\n",
        )
        script_path.chmod(0o755)
        return script_path

    def _make_mock_delta_media_py(self, script_path: Path, call_log: Path) -> Path:
        script_path.parent.mkdir(parents=True, exist_ok=True)
        script_path.write_text(
            f"""#!/usr/bin/env python3
import argparse
import json
from pathlib import Path

parser = argparse.ArgumentParser()
parser.add_argument("--root", required=True)
parser.add_argument("--manifest", required=True)
parser.add_argument("--dest", required=True)
parser.add_argument("--report-json")
parser.add_argument("--raw-decoder")
parser.add_argument("--include-prefix", action="append", default=[])
parser.add_argument("--verify-only", action="store_true")
parser.add_argument("--dry-run", action="store_true")
args = parser.parse_args()

dest = Path(args.dest).resolve()
entry = {{
    "tool": "delta_media",
    "root": str(Path(args.root).resolve()),
    "manifest": str(Path(args.manifest).resolve()),
    "dest": str(dest),
    "report_json": str(Path(args.report_json).resolve()) if args.report_json else None,
    "raw_decoder": str(Path(args.raw_decoder).resolve()) if args.raw_decoder else None,
    "prefixes": list(args.include_prefix),
    "verify_only": bool(args.verify_only),
    "dry_run": bool(args.dry_run),
}}
log_path = Path({str(call_log)!r})
with log_path.open("a", encoding="utf-8", newline="\\n") as handle:
    handle.write(json.dumps(entry) + "\\n")

if args.verify_only:
    if args.report_json is not None:
        raise SystemExit("error: --report-json cannot be combined with --verify-only")
    if not dest.is_dir():
        raise SystemExit(f"error: delta media staging tree missing: {{dest}}")
    print(f"mock delta_media verified: {{dest}}")
elif not args.dry_run:
    dest.mkdir(parents=True, exist_ok=True)
    (dest / "Picture").mkdir(parents=True, exist_ok=True)
    (dest / "Picture" / "delta_marker.txt").write_text("staged-by-mock-delta\\n", encoding="utf-8")
    if args.report_json:
        report_path = Path(args.report_json).resolve()
        report_path.parent.mkdir(parents=True, exist_ok=True)
        report_path.write_text('{{"schema":"mock-delta"}}\\n', encoding="utf-8")
    print(f"mock delta_media staged: {{dest}}")
else:
    print(f"mock delta_media dry-run: {{dest}}")
""",
            encoding="utf-8",
            newline="\n",
        )
        return script_path

    def test_delta_dry_run_default_plan_and_no_delta(self) -> None:
        mock_data, clean_sys, _, _ = self._create_synthetic_inputs(include_media=True)
        version = "0.2.0-deltadry"
        expected_delta_dir = self.repo / "work" / "out" / "delta" / f"shell-{version}"
        self.assertFalse(expected_delta_dir.exists())

        res_default = self._run_script(
            [
                "--version",
                version,
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
                "--skip-gradle",
                "--dry-run",
            ]
        )
        self.assertEqual(
            res_default.returncode,
            0,
            msg=f"stdout:\n{res_default.stdout}\nstderr:\n{res_default.stderr}",
        )
        self.assertIn(f"work/out/delta/shell-{version}/media-src", res_default.stdout)
        self.assertIn(f"work/out/delta/shell-{version}/delta-report.json", res_default.stdout)
        self.assertIn("lossless delta staging:", res_default.stdout)
        self.assertIn("dry-run: 733 media files (", res_default.stdout)
        self.assertFalse(expected_delta_dir.exists())

        # --no-delta skips delta_media.py and packs directly from data-root.
        res_no_delta = self._run_script(
            [
                "--version",
                version,
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
                "--no-delta",
                "--skip-gradle",
                "--dry-run",
            ]
        )
        self.assertEqual(
            res_no_delta.returncode,
            0,
            msg=f"stdout:\n{res_no_delta.stdout}\nstderr:\n{res_no_delta.stderr}",
        )
        self.assertIn("disabled (--no-delta)", res_no_delta.stdout)
        self.assertNotIn("delta-report.json", res_no_delta.stdout)
        self.assertIn("would pack raw media prefixes", res_no_delta.stdout)

        # --delta-src in --dry-run plans --verify-only reuse.
        existing_delta = self.repo / "work/out/reused_delta/media-src"
        existing_delta.mkdir(parents=True, exist_ok=True)
        res_reuse = self._run_script(
            [
                "--version",
                version,
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
                "--delta-src",
                str(existing_delta),
                "--skip-gradle",
                "--dry-run",
            ]
        )
        self.assertEqual(
            res_reuse.returncode,
            0,
            msg=f"stdout:\n{res_reuse.stdout}\nstderr:\n{res_reuse.stderr}",
        )
        self.assertIn("verify-reuse", res_reuse.stdout)
        self.assertIn("--verify-only", res_reuse.stdout)
        self.assertNotIn("would write report", res_reuse.stdout)

    def test_delta_src_and_no_delta_conflict_and_validation(self) -> None:
        mock_data, clean_sys, _, _ = self._create_synthetic_inputs(include_media=True)
        valid_delta_dir = self.root / "conflict_case" / "media-src"
        valid_delta_dir.mkdir(parents=True, exist_ok=True)

        # Conflict: --delta-src + --no-delta must fail.
        res_conflict = self._run_script(
            [
                "--version",
                "0.2.0-conflict",
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
                "--delta-src",
                str(valid_delta_dir),
                "--no-delta",
                "--dry-run",
            ]
        )
        self.assertNotEqual(res_conflict.returncode, 0)
        self.assertIn("--delta-src", res_conflict.stderr)
        self.assertIn("--no-delta", res_conflict.stderr)

        # Missing --delta-src directory fails.
        res_missing = self._run_script(
            [
                "--version",
                "0.2.0-conflict",
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
                "--delta-src",
                str(self.root / "missing" / "media-src"),
                "--skip-gradle",
                "--dry-run",
            ]
        )
        self.assertNotEqual(res_missing.returncode, 0)
        self.assertIn("missing", res_missing.stderr.lower())

        # Wrong basename for --delta-src fails.
        wrong_name_dir = self.root / "not-media-src"
        wrong_name_dir.mkdir(parents=True, exist_ok=True)
        res_bad_name = self._run_script(
            [
                "--version",
                "0.2.0-conflict",
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
                "--delta-src",
                str(wrong_name_dir),
                "--skip-gradle",
                "--dry-run",
            ]
        )
        self.assertNotEqual(res_bad_name.returncode, 0)
        self.assertIn("media-src", res_bad_name.stderr)

    def test_media_raw_cli_and_env_override_and_invalid_error(self) -> None:
        mock_data, clean_sys, _, _ = self._create_synthetic_inputs(include_media=True)
        env_raw = self._make_stub_media_raw(
            self.root / "raw env dir" / "env media-raw.sh"
        )
        cli_raw = self._make_stub_media_raw(
            self.root / "raw cli dir" / "cli media-raw.sh"
        )
        bad_raw = self.root / "no-such-media-raw"

        base_dry_args = [
            "--version",
            "0.2.0-raw",
            "--data-root",
            str(mock_data),
            "--system-save",
            str(clean_sys),
            "--skip-gradle",
            "--dry-run",
        ]

        # 1) MEDIA_RAW_BIN env override is detected in --dry-run (spaces supported).
        env_with_raw = self._clean_env()
        env_with_raw["MEDIA_RAW_BIN"] = str(env_raw)
        res_env_dry = self._run_script(base_dry_args, env=env_with_raw)
        self.assertEqual(
            res_env_dry.returncode,
            0,
            msg=f"stdout:\n{res_env_dry.stdout}\nstderr:\n{res_env_dry.stderr}",
        )
        self.assertIn("media-raw available:", res_env_dry.stdout)
        self.assertIn("env media-raw.sh", res_env_dry.stdout)

        # 2) --media-raw CLI takes precedence over MEDIA_RAW_BIN env var.
        res_cli_dry = self._run_script(
            [*base_dry_args, "--media-raw", str(cli_raw)], env=env_with_raw
        )
        self.assertEqual(
            res_cli_dry.returncode,
            0,
            msg=f"stdout:\n{res_cli_dry.stdout}\nstderr:\n{res_cli_dry.stderr}",
        )
        self.assertIn("media-raw available:", res_cli_dry.stdout)
        self.assertIn("cli media-raw.sh", res_cli_dry.stdout)
        self.assertNotIn("env media-raw.sh", res_cli_dry.stdout)

        # 3) Invalid MEDIA_RAW_BIN warns in --dry-run and fails in real run.
        env_bad = self._clean_env()
        env_bad["MEDIA_RAW_BIN"] = str(bad_raw)
        res_env_bad_dry = self._run_script(base_dry_args, env=env_bad)
        self.assertEqual(res_env_bad_dry.returncode, 0, msg=res_env_bad_dry.stderr)
        self.assertIn("MEDIA_RAW_BIN", res_env_bad_dry.stderr)

        with self._preserve_default_media_pak():
            res_env_bad_real = self._run_script(
                [
                    "--version",
                    "0.2.0-raw",
                    "--data-root",
                    str(mock_data),
                    "--system-save",
                    str(clean_sys),
                    "--skip-gradle",
                ],
                env=env_bad,
            )
            self.assertNotEqual(res_env_bad_real.returncode, 0)
            self.assertIn("MEDIA_RAW_BIN", res_env_bad_real.stderr)

        # 4) Invalid --media-raw warns in --dry-run and fails in real run (even if MEDIA_RAW_BIN is valid).
        res_cli_bad_dry = self._run_script(
            [*base_dry_args, "--media-raw", str(bad_raw)], env=env_with_raw
        )
        self.assertEqual(res_cli_bad_dry.returncode, 0, msg=res_cli_bad_dry.stderr)
        self.assertIn("--media-raw", res_cli_bad_dry.stderr)

        with self._preserve_default_media_pak():
            res_cli_bad_real = self._run_script(
                [
                    "--version",
                    "0.2.0-raw",
                    "--data-root",
                    str(mock_data),
                    "--system-save",
                    str(clean_sys),
                    "--media-raw",
                    str(bad_raw),
                    "--skip-gradle",
                ],
                env=env_with_raw,
            )
            self.assertNotEqual(res_cli_bad_real.returncode, 0)
            self.assertIn("--media-raw", res_cli_bad_real.stderr)

    def test_delta_e2e_default_reuse_verify_only_and_no_delta_paths(self) -> None:
        mock_data, clean_sys, prebuilt_pak, _ = self._create_synthetic_inputs(
            include_media=True
        )
        game_dat_sentinel = b"ORIGINAL-DATA-ROOT-GAME-DAT-SENTINEL-BYTES"
        (mock_data / "BasicData" / "Game.dat").write_bytes(game_dat_sentinel)

        call_log = self.root / "e2e_calls.jsonl"
        mock_delta_py = self._make_mock_delta_media_py(
            self.root / "mock delta dir" / "mock_delta_media.py", call_log
        )
        packed_payload = b"WOLFPAK-mock-delta-packed-payload-v2"
        mock_pack = self._make_recording_media_pack(
            self.root / "mock pack dir" / "mock_media_pack.sh",
            call_log,
            packed_payload,
        )
        mock_raw = self._make_stub_media_raw(
            self.root / "mock raw dir" / "mock_media_raw.sh"
        )

        base_env = self._clean_env()
        base_env["DELTA_MEDIA_TOOL"] = str(mock_delta_py)
        base_env["MEDIA_PACK_BIN"] = str(mock_pack)

        def read_calls() -> list[dict[str, object]]:
            if not call_log.is_file():
                return []
            return [
                json.loads(line)
                for line in call_log.read_text(encoding="utf-8").splitlines()
                if line.strip()
            ]

        def reset_log() -> None:
            if call_log.exists():
                call_log.unlink()

        unique_ver = f"0.2.0-e2e-{os.getpid()}"
        default_delta_parent = self.repo / "work" / "out" / "delta" / f"shell-{unique_ver}"
        default_delta_dest = default_delta_parent / "media-src"
        default_delta_report = default_delta_parent / "delta-report.json"

        try:
            with self._preserve_default_media_pak():
                # A) Default build-pack: runs delta_media.py -> media-pack(--root delta dest) -> Step 3 stage(--root original DATA_ROOT).
                reset_log()
                stage_default = self.root / "stage_e2e_default"
                res_a = self._run_script(
                    [
                        "--version",
                        unique_ver,
                        "--data-root",
                        str(mock_data),
                        "--system-save",
                        str(clean_sys),
                        "--media-raw",
                        str(mock_raw),
                        "--skip-gradle",
                        "--stage-out",
                        str(stage_default),
                    ],
                    env=base_env,
                )
                self.assertEqual(
                    res_a.returncode,
                    0,
                    msg=f"stdout:\n{res_a.stdout}\nstderr:\n{res_a.stderr}",
                )
                calls_a = read_calls()
                self.assertEqual(
                    [c["tool"] for c in calls_a], ["delta_media", "media_pack"]
                )
                delta_call, pack_call = calls_a
                self.assertEqual(Path(str(delta_call["root"])), mock_data.resolve())
                self.assertEqual(Path(str(delta_call["manifest"])), self.package / MANIFEST_PATH.name)
                self.assertEqual(Path(str(delta_call["dest"])), default_delta_dest.resolve())
                self.assertEqual(
                    Path(str(delta_call["report_json"])), default_delta_report.resolve()
                )
                self.assertEqual(
                    Path(str(delta_call["raw_decoder"])), mock_raw.resolve()
                )
                self.assertFalse(delta_call["verify_only"])
                self.assertEqual(
                    delta_call["prefixes"],
                    [
                        "Picture/",
                        "cg/",
                        "BGM/",
                        "SE/",
                        "CharaChip/",
                        "SystemFile/",
                        "BalloonBase_CafeLatte/",
                    ],
                )
                # media-pack MUST receive the delta staging tree, NOT original DATA_ROOT.
                self.assertEqual(
                    Path(str(pack_call["root"])), default_delta_dest.resolve()
                )
                # Step 3 staging MUST still read non-media files from original DATA_ROOT.
                self.assertEqual(
                    (stage_default / "Data" / "BasicData" / "Game.dat").read_bytes(),
                    game_dat_sentinel,
                )
                self.assertEqual(
                    (stage_default / "Data" / "media.pak").read_bytes(),
                    packed_payload,
                )

                # B) --delta-src reuse: runs delta_media.py --verify-only (no --report-json), then media-pack(--root DELTA_SRC).
                reset_log()
                reused_delta = self.root / "prebuilt delta tree" / "media-src"
                reused_delta.mkdir(parents=True, exist_ok=True)
                stage_reuse = self.root / "stage_e2e_reuse"
                env_reuse = dict(base_env)
                env_reuse["MEDIA_RAW_BIN"] = str(mock_raw)
                res_b = self._run_script(
                    [
                        "--version",
                        unique_ver,
                        "--data-root",
                        str(mock_data),
                        "--system-save",
                        str(clean_sys),
                        "--delta-src",
                        str(reused_delta),
                        "--skip-gradle",
                        "--stage-out",
                        str(stage_reuse),
                    ],
                    env=env_reuse,
                )
                self.assertEqual(
                    res_b.returncode,
                    0,
                    msg=f"stdout:\n{res_b.stdout}\nstderr:\n{res_b.stderr}",
                )
                calls_b = read_calls()
                self.assertEqual(
                    [c["tool"] for c in calls_b], ["delta_media", "media_pack"]
                )
                self.assertTrue(calls_b[0]["verify_only"])
                self.assertIsNone(calls_b[0]["report_json"])
                self.assertEqual(
                    Path(str(calls_b[0]["dest"])), reused_delta.resolve()
                )
                self.assertEqual(
                    Path(str(calls_b[0]["raw_decoder"])), mock_raw.resolve()
                )
                self.assertEqual(
                    Path(str(calls_b[1]["root"])), reused_delta.resolve()
                )
                self.assertEqual(
                    (stage_reuse / "Data" / "BasicData" / "Game.dat").read_bytes(),
                    game_dat_sentinel,
                )

                # C) --no-delta: skips delta_media.py and media-raw completely; packs directly from original DATA_ROOT.
                reset_log()
                stage_nodelta = self.root / "stage_e2e_nodelta"
                env_nodelta = dict(base_env)
                env_nodelta["MEDIA_RAW_BIN"] = str(self.root / "missing-raw-ignored")
                res_c = self._run_script(
                    [
                        "--version",
                        unique_ver,
                        "--data-root",
                        str(mock_data),
                        "--system-save",
                        str(clean_sys),
                        "--no-delta",
                        "--skip-gradle",
                        "--stage-out",
                        str(stage_nodelta),
                    ],
                    env=env_nodelta,
                )
                self.assertEqual(
                    res_c.returncode,
                    0,
                    msg=f"stdout:\n{res_c.stdout}\nstderr:\n{res_c.stderr}",
                )
                calls_c = read_calls()
                self.assertEqual([c["tool"] for c in calls_c], ["media_pack"])
                self.assertEqual(
                    Path(str(calls_c[0]["root"])), mock_data.resolve()
                )
                self.assertEqual(
                    (stage_nodelta / "Data" / "BasicData" / "Game.dat").read_bytes(),
                    game_dat_sentinel,
                )

                # D) Prebuilt --media-pak: skips delta_media.py, media-raw, and media-pack.
                reset_log()
                stage_prebuilt = self.root / "stage_e2e_prebuilt"
                res_d = self._run_script(
                    [
                        "--version",
                        unique_ver,
                        "--data-root",
                        str(mock_data),
                        "--system-save",
                        str(clean_sys),
                        "--media-pak",
                        str(prebuilt_pak),
                        "--delta-src",
                        str(reused_delta),
                        "--skip-gradle",
                        "--stage-out",
                        str(stage_prebuilt),
                    ],
                    env=base_env,
                )
                self.assertEqual(
                    res_d.returncode,
                    0,
                    msg=f"stdout:\n{res_d.stdout}\nstderr:\n{res_d.stderr}",
                )
                self.assertEqual(read_calls(), [])
                self.assertEqual(
                    (stage_prebuilt / "Data" / "media.pak").read_bytes(),
                    prebuilt_pak.read_bytes(),
                )
        finally:
            if default_delta_parent.exists():
                shutil.rmtree(default_delta_parent, ignore_errors=True)


if __name__ == "__main__":
    unittest.main()
