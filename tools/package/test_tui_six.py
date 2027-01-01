#!/usr/bin/env python3
"""Unit tests for the refactored tools/package/tui/ six-platform features."""

from __future__ import annotations

import hashlib
import io
import json
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest import mock

TOOLS_DIR = Path(__file__).resolve().parents[1]
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import package_tui  # noqa: E402


def _sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


class TuiSixPlatformTests(unittest.TestCase):
    def test_release_six_expansion_and_platforms_filter(self) -> None:
        self.assertEqual(
            package_tui.expand_profile("release-six"),
            ["windows", "android", "ios", "ohos", "linux-ci", "macos-ci"],
        )
        self.assertEqual(
            package_tui.expand_profile("release-six", "macos-ci, linux-ci"),
            ["linux-ci", "macos-ci"],
        )
        with self.assertRaises(ValueError):
            package_tui.expand_profile("release-six", "unknown-os")

    def test_build_commands_for_linux_ci_and_macos_ci(self) -> None:
        opts = package_tui.Options(
            version="0.2.0",
            reuse_latest=True,
            no_rayburst=True,
            skip_docker=True,
            skip_pack=True,
            macos_build_number="205",
            dry_run=True,
        )
        lin_cmds = package_tui.build_commands("linux-ci", opts, "bash")
        self.assertIsNotNone(lin_cmds)
        lin_argv = lin_cmds[0].argv
        self.assertIn("linux_actions.py", lin_argv[4])
        for flag in ("--reuse-latest", "--no-rayburst", "--skip-docker", "--dry-run"):
            self.assertIn(flag, lin_argv)

        mac_cmds = package_tui.build_commands("macos-ci", opts, "bash")
        self.assertIsNotNone(mac_cmds)
        mac_argv = mac_cmds[0].argv
        self.assertIn("macos_actions.py", mac_argv[4])
        for flag in ("--reuse-latest", "--no-rayburst", "--skip-pack", "--dry-run"):
            self.assertIn(flag, mac_argv)
        self.assertEqual(mac_argv[mac_argv.index("--build-number") + 1], "205")

    def test_six_matrix_scans_all_platforms_and_detects_sha_mismatch(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo_root = Path(tmp)
            ver = "0.2.0"
            dist_ver = repo_root / "dist" / ver
            sha_a = "a" * 40
            sha_b = "b" * 40
            sha_c = "c" * 40

            # Manifests under dist/<ver>/manifests/ supplying SHAs for windows/android/ios/ohos
            man_dir = dist_ver / "manifests"
            man_dir.mkdir(parents=True)
            (man_dir / "batch.json").write_text(
                json.dumps(
                    {
                        "schema": "imouto-build-manifest-v1",
                        "version": ver,
                        "git_sha": sha_a,
                        "platforms": {
                            "windows": {"build_number": 201},
                            "android": {"build_number": 202},
                            "ios": {"build_number": 203},
                            "ohos": {"build_number": 204},
                        },
                    }
                ),
                encoding="utf-8",
            )

            # Windows
            win_dir = dist_ver / "windows"
            win_dir.mkdir(parents=True)
            wz = win_dir / f"ImoutoLife-{ver}-shell-windows-amd64.zip"
            wz.write_bytes(b"win-zip")
            (win_dir / "SHA256SUMS.txt").write_text(f"{_sha256(b'win-zip')}  {wz.name}\n", encoding="utf-8")

            # Android
            and_dir = dist_ver / "android"
            and_dir.mkdir(parents=True)
            apk = and_dir / f"ImoutoLife-{ver}-shell-android-arm64.apk"
            apk.write_bytes(b"and-apk")
            (and_dir / "SHA256SUMS.txt").write_text(f"{_sha256(b'and-apk')}  {apk.name}\n", encoding="utf-8")

            # iOS (intentionally left missing on first pass to verify MISSING state)

            # OHOS
            ohos_dir = dist_ver / "ohos"
            ohos_dir.mkdir(parents=True)
            hap = ohos_dir / f"ImoutoLife-{ver}-shell-ohos-arm64-full-unsigned.hap"
            hap.write_bytes(b"ohos-hap")
            (ohos_dir / "SHA256SUMS.txt").write_text(f"{_sha256(b'ohos-hap')}  {hap.name}\n", encoding="utf-8")

            # Linux-CI (dist/<ver>/linux/ with git_sha in package.json)
            lin_dir = dist_ver / "linux"
            lin_dir.mkdir(parents=True)
            ai = lin_dir / f"ImoutoLife-{ver}-shell-linux-x86_64.AppImage"
            tg = lin_dir / f"ImoutoLife-{ver}-shell-linux-x86_64.tar.gz"
            pj = lin_dir / "package.json"
            ai.write_bytes(b"appimg")
            tg.write_bytes(b"tarball")
            pj.write_text(json.dumps({"build": {"git_sha": sha_a, "glibc_required": "2.35"}}), encoding="utf-8")
            (lin_dir / "SHA256SUMS.txt").write_text(
                f"{_sha256(b'appimg')}  {ai.name}\n"
                f"{_sha256(b'tarball')}  {tg.name}\n"
                f"{_sha256(pj.read_bytes())}  package.json\n",
                encoding="utf-8",
            )

            # macOS-CI (dist/<ver>/macos/ with git_sha in build-info.json)
            mac_dir = dist_ver / "macos"
            mac_dir.mkdir(parents=True)
            mz = mac_dir / f"ImoutoLife-{ver}-shell-macos-arm64-unsigned.app.zip"
            bi = mac_dir / "build-info.json"
            mz.write_bytes(b"mac-zip")
            bi.write_text(json.dumps({"git_sha": sha_b, "linker_signed": True}), encoding="utf-8")
            (mac_dir / "SHA256SUMS.txt").write_text(
                f"{_sha256(b'mac-zip')}  {mz.name}\n"
                f"{_sha256(bi.read_bytes())}  build-info.json\n",
                encoding="utf-8",
            )

            opts = package_tui.Options(version=ver)
            with mock.patch.object(package_tui, "REPO_ROOT", repo_root):
                rows = package_tui.inspect_six_matrix(opts, {}, verify_hashes=True)

            by_key = {row.key: row for row in rows}
            self.assertEqual(by_key["windows"].state, "OK")
            self.assertEqual(by_key["windows"].git_sha, sha_a)
            self.assertEqual(by_key["android"].state, "OK")
            self.assertEqual(by_key["android"].git_sha, sha_a)
            self.assertEqual(by_key["ios"].state, "MISSING")
            self.assertEqual(by_key["ohos"].state, "OK")
            self.assertEqual(by_key["ohos"].git_sha, sha_a)
            self.assertEqual(by_key["linux-ci"].state, "OK")
            self.assertEqual(by_key["linux-ci"].git_sha, sha_a)
            self.assertEqual(by_key["macos-ci"].state, "OK")
            self.assertEqual(by_key["macos-ci"].git_sha, sha_b)
            self.assertTrue(by_key["linux-ci"].sums_ok)
            self.assertTrue(by_key["macos-ci"].sums_ok)
            self.assertEqual(package_tui.detect_sha_mismatch(rows), ["aaaaaaa", "bbbbbbb"])

            # Add iOS full IPA and switch macOS to native DMG + package.json with sha_c
            ios_dir = dist_ver / "ios"
            ios_dir.mkdir(parents=True)
            ipa = ios_dir / f"ImoutoLife-{ver}-shell-ios-arm64-full.ipa"
            ipa.write_bytes(b"ios-ipa")
            (ios_dir / "SHA256SUMS.txt").write_text(f"{_sha256(b'ios-ipa')}  {ipa.name}\n", encoding="utf-8")

            mz.unlink()
            bi.unlink()
            dmg = mac_dir / f"ImoutoLife-{ver}-shell-macos-arm64-ad-hoc.dmg"
            dmg.write_bytes(b"mac-dmg")
            mac_pkg = mac_dir / "package.json"
            mac_pkg.write_text(
                json.dumps({"git_sha": sha_c, "dmg": dmg.name, "signing": "ad-hoc"}),
                encoding="utf-8",
            )
            (mac_dir / "SHA256SUMS.txt").write_text(
                f"{_sha256(b'mac-dmg')}  {dmg.name}\n"
                f"{_sha256(mac_pkg.read_bytes())}  package.json\n",
                encoding="utf-8",
            )
            with mock.patch.object(package_tui, "REPO_ROOT", repo_root):
                rows_dmg = package_tui.inspect_six_matrix(opts, {}, verify_hashes=True)
            by_key_dmg = {row.key: row for row in rows_dmg}
            self.assertEqual(by_key_dmg["ios"].state, "OK")
            self.assertEqual(by_key_dmg["ios"].git_sha, sha_a)
            self.assertEqual(by_key_dmg["macos-ci"].state, "OK")
            self.assertEqual(by_key_dmg["macos-ci"].artifact_name, ".dmg")
            self.assertEqual(by_key_dmg["macos-ci"].git_sha, sha_c)
            self.assertEqual(package_tui.detect_sha_mismatch(rows_dmg), ["aaaaaaa", "ccccccc"])

            # Corrupt Linux AppImage -> BAD state
            ai.write_bytes(b"corrupt")
            with mock.patch.object(package_tui, "REPO_ROOT", repo_root):
                rows_bad = package_tui.inspect_six_matrix(opts, {}, verify_hashes=True)
            self.assertEqual({r.key: r for r in rows_bad}["linux-ci"].state, "BAD")

    def test_interactive_options_ohos_no_longer_crashes(self) -> None:
        answers = iter(["0.2.0", "work/Data", "n", "y"])
        base = package_tui.Options(version="0.2.0")
        with mock.patch("builtins.input", side_effect=lambda _: next(answers)):
            opts = package_tui.interactive_options("ohos", base, {})
        self.assertIsNotNone(opts)
        self.assertEqual(opts.version, "0.2.0")
        self.assertTrue(opts.dry_run)

    def test_matrix_cli_exits_zero(self) -> None:
        buf = io.StringIO()
        with (
            mock.patch.object(package_tui, "collect_environment", return_value={}),
            redirect_stdout(buf),
        ):
            rc = package_tui.main(["--matrix", "--dry-run"])
        self.assertEqual(rc, 0)
        self.assertIn("Windows", buf.getvalue())
        self.assertIn("HarmonyOS", buf.getvalue())
        self.assertIn("macOS", buf.getvalue())


if __name__ == "__main__":
    unittest.main()
