#!/usr/bin/env python3
"""Offline unit tests for tools/package-shell-android.sh."""

from __future__ import annotations

import hashlib
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

PACKAGE_DIR = Path(__file__).resolve().parent
REPO_ROOT = PACKAGE_DIR.parents[1]
SCRIPT_PATH = REPO_ROOT / "tools" / "package-shell-android.sh"
MANIFEST_PATH = PACKAGE_DIR / "release-data.manifest"
ASSETS_DATA_DIR = (
    REPO_ROOT / "android-shell" / "app" / "src" / "main" / "assets" / "Data"
)
ASSETS_DIR = ASSETS_DATA_DIR.parent

EXCLUDED_DESKTOP_FONTS = (
    "◆GenJyuuGothicX-P-Bold.ttf",
    "07やさしさゴシックボールド.ttf",
)

sys.path.insert(0, str(PACKAGE_DIR))
import release_data  # noqa: E402


def _require_bash() -> str:
    bash = shutil.which("bash")
    if bash is None:
        raise unittest.SkipTest(
            "bash is required to test tools/package-shell-android.sh"
        )
    return bash


class PackageShellAndroidTests(unittest.TestCase):
    def setUp(self) -> None:
        scratch_root = REPO_ROOT / "work" / "out"
        scratch_root.mkdir(parents=True, exist_ok=True)
        # Avoid "test_" / "tests" path segments so release_audit.py never flags temp dirs.
        self._temporary = tempfile.TemporaryDirectory(
            prefix="pkg-shell-android-", dir=scratch_root
        )
        self.root = Path(self._temporary.name)

    def tearDown(self) -> None:
        self._temporary.cleanup()

    def _clean_env(self) -> dict[str, str]:
        env = os.environ.copy()
        for key in (
            "IMOUTO_KEYSTORE_FILE",
            "IMOUTO_KEY_ALIAS",
            "IMOUTO_KEYSTORE_PASSWORD",
            "IMOUTO_KEY_PASSWORD",
            "GRADLE_BIN",
        ):
            env.pop(key, None)
        return env

    def _create_synthetic_inputs(
        self, *, media_payload: bytes = b"WOLFPAK-synthetic-media-archive-v1"
    ) -> tuple[Path, Path, Path, Path]:
        mock_data = self.root / "synthetic_data"
        entries = release_data.read_manifest(MANIFEST_PATH)
        non_media = release_data.filter_entries(
            entries, list(release_data.MEDIA_PREFIXES)
        )
        for rel in non_media:
            target = mock_data.joinpath(*Path(rel).parts)
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(f"synthetic:{rel}\n".encode("utf-8"))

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
        clean_sys.write_bytes(b"CLEAN-RETAIL-SYSTEM-SAVE-BYTES")

        media_pak = self.root / "media.pak"
        media_pak.write_bytes(media_payload)

        dummy_so = self.root / "libwolf_shell.so"
        dummy_so.write_bytes(b"\x7fELF-dummy-arm64-wolf-shell-so")

        return mock_data, clean_sys, media_pak, dummy_so

    def _run_script(
        self, args: list[str], *, env: dict[str, str] | None = None
    ) -> subprocess.CompletedProcess[str]:
        bash = _require_bash()
        return subprocess.run(
            [bash, str(SCRIPT_PATH), *args],
            cwd=REPO_ROOT,
            env=env if env is not None else self._clean_env(),
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            check=False,
        )

    def test_help_exits_zero_and_documents_options(self) -> None:
        for flag in ("--help", "-h"):
            result = self._run_script([flag])
            self.assertEqual(result.returncode, 0, msg=result.stderr)
            for opt in (
                "--version",
                "--data-root",
                "--out-dir",
                "--system-save",
                "--media-pak",
                "--so",
                "--skip-build",
                "--skip-gradle",
                "--stage-out",
                "--debug",
                "--release",
                "--keystore",
                "--ks-user",
                "--ks-pass",
                "--gradle",
                "--dry-run",
                "--help",
            ):
                self.assertIn(opt, result.stdout)

    def test_dry_run_exits_zero_without_modifying_files(self) -> None:
        mock_data, clean_sys, media_pak, dummy_so = self._create_synthetic_inputs()
        out_dir = self.root / "dry_out"
        stage_out = self.root / "dry_stage"
        assets_existed_before = ASSETS_DIR.exists()
        self.assertFalse(ASSETS_DATA_DIR.exists())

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
            ]
        )
        self.assertEqual(
            result.returncode,
            0,
            msg=f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}",
        )
        self.assertIn("[dry-run]", result.stdout)
        self.assertIn("staging_manifest.txt", result.stdout)
        self.assertIn(".staging_stamp", result.stdout)
        self.assertIn("ImoutoLife-0.2.0-dry-shell-android-arm64.apk", result.stdout)
        self.assertFalse(ASSETS_DATA_DIR.exists())
        self.assertEqual(ASSETS_DIR.exists(), assets_existed_before)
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
            ASSETS_DATA_DIR.exists(),
            msg=f"cleanup trap left behind: {ASSETS_DATA_DIR}",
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

        parsed: list[tuple[str, int]] = []
        for line in lines[1:]:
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
        self.assertFalse(ASSETS_DATA_DIR.exists())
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
        self.assertFalse(ASSETS_DATA_DIR.exists())
        alt_stamp = (stage_out_3 / "Data" / ".staging_stamp").read_text("utf-8").strip()
        self.assertTrue(alt_stamp.startswith(f"{version}-"))
        self.assertNotEqual(alt_stamp, stamp_text)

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
        result = self._run_script(
            [
                "--version",
                "0.2.0",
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
        )
        self.assertNotEqual(result.returncode, 0)
        stderr_lower = result.stderr.lower()
        self.assertIn("--release", stderr_lower)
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
            ASSETS_DATA_DIR.exists(),
            msg=f"assets/Data was left behind after failure: {ASSETS_DATA_DIR}",
        )


if __name__ == "__main__":
    unittest.main()
