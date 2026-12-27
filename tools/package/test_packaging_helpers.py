#!/usr/bin/env python3
"""Regression tests for packaging helpers and pure Rust shell script utilities."""

from __future__ import annotations

import os
import shutil
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock
from pathlib import Path

PACKAGE_DIR = Path(__file__).resolve().parent
REPO_ROOT = PACKAGE_DIR.parents[1]
sys.path.insert(0, str(PACKAGE_DIR))

import render_nsis  # noqa: E402
import release_data  # noqa: E402
import artifact_verify  # noqa: E402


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

    def test_release_data_rejects_symlinked_directories(self) -> None:
        data = self.root / "data"
        (data / "Picture").mkdir(parents=True)
        (data / "Picture" / "ok.png").write_bytes(b"ok")
        outside = self.root / "outside"
        outside.mkdir()
        (outside / "secret.png").write_bytes(b"secret")
        try:
            (data / "Linked").symlink_to(outside, target_is_directory=True)
        except (OSError, NotImplementedError):
            self.skipTest("directory symlinks are unavailable on this host")

        with self.assertRaises(SystemExit):
            list(release_data.iter_data_files(data))
        with self.assertRaises(SystemExit):
            release_data.resolve_source(data, "Linked/secret.png")

    def test_ios_inject_audit_forces_ios_data_verification(self) -> None:
        (self.root / "tools").mkdir(parents=True)
        audit_tool = self.root / "tools" / "release_audit.py"
        audit_tool.write_text("", encoding="utf-8")
        out_ipa = self.root / "work" / "out" / "dist" / "full.ipa"
        out_ipa.parent.mkdir(parents=True)
        out_ipa.write_bytes(b"ipa")
        opts = SimpleNamespace(version="0.1.6")

        with mock.patch.object(
            artifact_verify.subprocess,
            "run",
            return_value=SimpleNamespace(
                returncode=0,
                stdout="OK\n",
            ),
        ) as run:
            failures = artifact_verify.run_release_audit_for_profiles(
                ["ios-inject"],
                opts,
                strict=True,
                repo_root=self.root,
                expected_ios_output_fn=lambda *_args: out_ipa,
            )

        self.assertEqual(failures, 0)
        command = run.call_args.args[0]
        self.assertIn(str(out_ipa), command)
        self.assertEqual(
            command[command.index("--platform") + 1],
            "ios",
        )

    def test_release_data_stage_ios_excludes_local_saves_and_uses_clean_system_save(self) -> None:
        source = self.root / "source"
        (source / "BasicData").mkdir(parents=True)
        (source / "BasicData" / "Game.dat").write_bytes(b"game")
        (source / "Picture").mkdir()
        (source / "Picture" / "bg.png").write_bytes(b"media")
        (source / "Save").mkdir()
        (source / "Save" / "System.sav").write_bytes(b"local-system")
        (source / "Save" / "SaveData01.sav").write_bytes(b"local-save")
        media_pak = source / "media.pak"
        media_pak.write_bytes(b"media-pack")

        clean_system = self.root / "retail" / "System.sav"
        clean_system.parent.mkdir(parents=True)
        clean_system.write_bytes(b"clean-system")
        manifest = self.root / "release.manifest"
        manifest.write_text(
            "BasicData/Game.dat\nPicture/bg.png\n", encoding="utf-8"
        )
        dest = self.root / "stage" / "Data"

        release_data.stage_ios(source, manifest, dest, clean_system, media_pak)

        actual = release_data.actual_stage_files(dest)
        self.assertEqual(
            actual,
            {"BasicData/Game.dat", "Save/System.sav", "media.pak"},
        )
        self.assertEqual((dest / "Save" / "System.sav").read_bytes(), b"clean-system")
        self.assertEqual((dest / "media.pak").read_bytes(), b"media-pack")
        self.assertFalse((dest / "Save" / "SaveData01.sav").exists())

    def test_render_nsis_field_rejects_nsis_injection_and_controls(self) -> None:
        for bad in (
            "${EXEC}",
            "name${",
            "$(calc)",
            "$!PATH",
            "trailing\\",
            "line\nbreak",
            "line\rbreak",
            "nul\x00byte",
            "del\x7fchar",
            'quote"',
            "",
        ):
            with self.subTest(value=bad), self.assertRaises(SystemExit):
                render_nsis.field(bad, "app name")
        self.assertEqual(render_nsis.field("Price $5", "publisher"), "Price $$5")

    def test_render_nsis_app_name_rejects_path_characters(self) -> None:
        for bad in (
            "Imouto/Life",
            "Imouto\\Life",
            "C:Imouto",
            "Imouto..Life",
            "..",
        ):
            with self.subTest(app_name=bad), self.assertRaises(SystemExit):
                render_nsis.validate_app_name(bad)
        self.assertEqual(
            render_nsis.validate_app_name("Imouto Life Monochrome"),
            "Imouto Life Monochrome",
        )

    def test_render_nsis_substitutes_in_one_pass_and_rejects_bad_cli_fields(self) -> None:
        template = self.root / "template.nsi"
        template.write_text(
            "@APP_NAME@|@PUBLISHER@|@APP_VERSION@|@APP_VERSION4@",
            encoding="utf-8",
        )
        output = self.root / "out.nsi"
        common = [
            sys.executable,
            str(render_nsis.__file__),
            "--template",
            str(template),
            "--source-dir",
            str(self.root),
            "--output-file",
            str(self.root / "setup.exe"),
            "--setup-icon",
            str(self.root / "icon.ico"),
            "--version",
            "1.2.3",
        ]
        result = subprocess.run(
            common
            + [
                "--output",
                str(output),
                "--app-name",
                "@PUBLISHER@",
                "--publisher",
                "Real Publisher",
                "--copyright",
                "(c)",
            ],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(result.returncode, 0, msg=result.stderr)
        self.assertEqual(
            output.read_text(encoding="utf-8-sig"),
            "@PUBLISHER@|Real Publisher|1.2.3|1.2.3.0",
        )

        bad_output = self.root / "bad.nsi"
        result = subprocess.run(
            common
            + [
                "--output",
                str(bad_output),
                "--app-name",
                "${EXEC}",
                "--publisher",
                "Publisher",
                "--copyright",
                "(c)",
            ],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(bad_output.exists())

    def test_packaging_scripts_reject_malformed_versions_before_side_effects(self) -> None:
        bash = shutil.which("bash")
        if bash is None:
            self.skipTest("bash is not available")
        bad_versions = ("../../../tmp/x", "1.0/e", "1.0\ncalc", "..")
        scripts = (
            "package.sh",
            "package-shell.sh",
            "package-shell-android.sh",
            "package-shell-ios.sh",
        )
        for script in scripts:
            script_path = REPO_ROOT / "tools" / script
            if not script_path.is_file():
                continue
            for bad in bad_versions:
                with self.subTest(script=script, version=bad):
                    if "\n" in bad:
                        argv = [
                            bash,
                            "-c",
                            'exec bash "$0" --version $\'1.0\\ncalc\'',
                            str(script_path),
                        ]
                    else:
                        argv = [bash, str(script_path), "--version", bad]
                    result = subprocess.run(
                        argv,
                        cwd=REPO_ROOT,
                        capture_output=True,
                        text=True,
                        check=False,
                    )
                    self.assertNotEqual(result.returncode, 0, msg=result.stdout)
                    self.assertIn("invalid version", result.stderr)

    def test_shell_ios_workflow_pins_actions_and_uses_ios_shell_script(self) -> None:
        workflow = (REPO_ROOT / ".github/workflows/ios-shell-unsigned.yml").read_text(
            encoding="utf-8"
        )
        self.assertRegex(
            workflow, r"uses:\s+actions/checkout@[0-9a-f]{40}\s+#\s*v4"
        )
        self.assertRegex(
            workflow, r"uses:\s+actions/setup-python@[0-9a-f]{40}\s+#\s*v5"
        )
        self.assertIn("bash tools/package-shell-ios.sh", workflow)
        self.assertIn("--platform ios-shell", workflow)

    def test_artifact_verify_shell_profiles_and_no_godot_paths(self) -> None:
        win_specs = artifact_verify.archive_specs("windows", "0.1.6", repo_root=self.root)
        win_paths = [s.path.as_posix() for s in win_specs]
        self.assertTrue(any("/dist/shell/0.1.6/" in p for p in win_paths))
        self.assertFalse(any("godot" in p.lower() or "wolf_gdext" in p.lower() for p in win_paths))

        and_specs = artifact_verify.archive_specs("android", "0.1.6", repo_root=self.root)
        and_paths = [s.path.as_posix() for s in and_specs]
        self.assertTrue(any("/dist/shell-android/0.1.6/" in p for p in and_paths))

        ios_specs = artifact_verify.archive_specs("ios", "0.1.6", repo_root=self.root)
        ios_paths = [s.path.as_posix() for s in ios_specs]
        self.assertTrue(any("/dist/shell-ios/0.1.6/" in p for p in ios_paths))


if __name__ == "__main__":
    unittest.main()
