#!/usr/bin/env python3
"""Regression tests for packaging helpers and shell NDK/version utilities."""

from __future__ import annotations

import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

PACKAGE_DIR = Path(__file__).resolve().parent
REPO_ROOT = PACKAGE_DIR.parents[1]
sys.path.insert(0, str(PACKAGE_DIR))

import render_nsis  # noqa: E402


class PackagingHelperTests(unittest.TestCase):
    def setUp(self) -> None:
        scratch_root = REPO_ROOT / "work" / "out"
        scratch_root.mkdir(parents=True, exist_ok=True)
        self._temporary = tempfile.TemporaryDirectory(
            prefix="test-packaging-helpers-", dir=scratch_root
        )
        self.root = Path(self._temporary.name)

    def tearDown(self) -> None:
        self._temporary.cleanup()

    def test_render_nsis_version4_strips_prerelease_suffix(self) -> None:
        self.assertEqual(render_nsis.version4("0.1.4-rc1"), "0.1.4.0")
        self.assertEqual(render_nsis.version4("1.2-beta.1"), "1.2.0.0")
        with self.assertRaises(SystemExit):
            render_nsis.version4("0.1.4.5.6")
        with self.assertRaises(SystemExit):
            render_nsis.version4("bad-rc1")

    def test_pick_latest_ndk_glob_handles_spaces_in_base_dir(self) -> None:
        bash = shutil.which("bash")
        if bash is None:
            self.skipTest("bash is required for shell NDK glob tests")

        ndk_base = self.root / "Android Sdk With Spaces" / "ndk"
        for version in ("27.2.12479018", "29.0.14206865"):
            (
                ndk_base
                / version
                / "toolchains"
                / "llvm"
                / "prebuilt"
                / "windows-x86_64"
                / "bin"
            ).mkdir(parents=True)

        prefix_base = self.root / "Tools With Spaces"
        (
            prefix_base
            / "android-ndk-r28"
            / "toolchains"
            / "llvm"
            / "prebuilt"
            / "windows-x86_64"
            / "bin"
        ).mkdir(parents=True)

        for script_rel in ("tools/build-android.sh", "tools/package-android.sh"):
            script = REPO_ROOT / script_rel
            snippet = f"""
set -euo pipefail
source <(sed -n '/^is_valid_ndk_dir()/,/^}}/p;/^pick_latest_ndk_glob()/,/^}}/p' "{script.as_posix()}")
a="$(pick_latest_ndk_glob "{ndk_base.as_posix()}" "")"
b="$(pick_latest_ndk_glob "{prefix_base.as_posix()}" "android-ndk")"
printf '%s\\n%s\\n' "$a" "$b"
"""
            result = subprocess.run(
                [bash, "-lc", snippet],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(result.returncode, 0, msg=result.stderr)
            lines = result.stdout.strip().splitlines()
            self.assertEqual(len(lines), 2)
            self.assertTrue(lines[0].endswith("/29.0.14206865"))
            self.assertTrue(lines[1].endswith("/android-ndk-r28"))


if __name__ == "__main__":
    unittest.main()
