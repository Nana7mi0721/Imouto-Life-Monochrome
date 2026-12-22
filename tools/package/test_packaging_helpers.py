#!/usr/bin/env python3
"""Regression tests for packaging helpers and shell NDK/version utilities."""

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
import export_preset_template  # noqa: E402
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
        opts = SimpleNamespace(version="0.1.5")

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

    def test_export_preset_patch_options_and_validation(self) -> None:
        cfg = self.root / "export_presets.cfg"
        cfg.write_text(
            '[preset.0]\nname="Windows Desktop"\nplatform="Windows Desktop"\n\n'
            '[preset.0.options]\napplication/file_version="0.1.4.0"\n\n'
            '[preset.1]\nname="Android"\nplatform="Android"\n\n'
            '[preset.1.options]\nversion/name="0.1.4"\nversion/code=9\n',
            encoding="utf-8",
        )
        export_preset_template.patch_option(
            cfg, "Windows Desktop", "application/file_version", "0.1.5.0"
        )
        export_preset_template.patch_option(
            cfg, "Windows Desktop", "application/product_version", "0.1.5.0"
        )
        export_preset_template.patch_option(
            cfg, "Android", "version/name", "0.1.5"
        )
        export_preset_template.patch_option(
            cfg, "Android", "version/code", "105", raw=True
        )
        template = self.root / "custom template.exe"
        template.write_bytes(b"x")
        rc = export_preset_template.main(
            [
                "--preset-file",
                str(cfg),
                "--preset",
                "Windows Desktop",
                "--template",
                str(template),
            ]
        )
        self.assertEqual(rc, 0)
        text = cfg.read_text(encoding="utf-8")
        self.assertIn('application/file_version="0.1.5.0"', text)
        self.assertIn('application/product_version="0.1.5.0"', text)
        self.assertIn('version/name="0.1.5"', text)
        self.assertIn("version/code=105\n", text)
        self.assertIn(f'custom_template/release="{template.as_posix()}"', text)

        debug_template = self.root / "custom debug template.apk"
        debug_template.write_bytes(b"x")
        rc = export_preset_template.main(
            [
                "--preset-file",
                str(cfg),
                "--preset",
                "Android",
                "--template",
                str(debug_template),
                "--template-key",
                "custom_template/debug",
            ]
        )
        self.assertEqual(rc, 0)
        self.assertIn(
            f'custom_template/debug="{debug_template.as_posix()}"',
            cfg.read_text(encoding="utf-8"),
        )

        quoted_value = r'C:\Godot\tpl "mono".apk'
        export_preset_template.patch_option(
            cfg,
            "Windows Desktop",
            "custom_template/release",
            quoted_value,
        )
        self.assertIn(
            r'custom_template/release="C:\\Godot\\tpl \"mono\".apk"',
            cfg.read_text(encoding="utf-8"),
        )

        before = cfg.read_bytes()
        for bad_value in ("line1\nline2", "line1\rline2", "nul\x00byte"):
            with self.subTest(value=bad_value), self.assertRaises(SystemExit):
                export_preset_template.patch_option(
                    cfg, "Android", "version/name", bad_value
                )
        with self.assertRaises(SystemExit):
            export_preset_template.patch_option(cfg, "Android", "bad key", "x")
        with self.assertRaises(SystemExit):
            export_preset_template.patch_option(cfg, "Missing", "version/name", "1")
        with self.assertRaises(SystemExit):
            export_preset_template.main(
                ["--preset-file", str(cfg), "--preset", "Android"]
            )
        with self.assertRaises(SystemExit):
            export_preset_template.main(
                [
                    "--preset-file",
                    str(cfg),
                    "--preset",
                    "Android",
                    "--set",
                    "missing-equals",
                ]
            )
        self.assertEqual(cfg.read_bytes(), before)

    def test_export_scripts_apply_preset_versions_and_restore(self) -> None:
        godot = (REPO_ROOT / "tools/package-godot.sh").read_text(encoding="utf-8")
        android = (REPO_ROOT / "tools/package-android.sh").read_text(
            encoding="utf-8"
        )
        ios = (REPO_ROOT / "tools/package-ios.sh").read_text(encoding="utf-8")
        self.assertIn('--set "application/file_version=$VERSION4"', godot)
        self.assertIn('--set "application/product_version=$VERSION4"', godot)
        self.assertIn("apply_preset_overrides", godot)
        self.assertIn("trap restore_export_preset EXIT", godot)
        self.assertNotIn("must set application/file_version=", godot)
        self.assertIn('--set "version/name=$VERSION"', android)
        self.assertIn('--set-raw "version/code=$VERSION_CODE"', android)
        self.assertIn("apply_preset_overrides", android)
        self.assertIn('--set "application/short_version=$BASE_VERSION"', ios)
        self.assertIn('--set "application/version=$VERSION_CODE"', ios)
        self.assertIn("apply_preset_overrides", ios)
        self.assertIn(
            'find_latest_aggressive_template "$REPO" windows', godot
        )
        self.assertIn(
            'find_latest_aggressive_template "$REPO" android', android
        )
        self.assertIn('find_latest_aggressive_template "$REPO" ios', ios)
        self.assertIn(
            '--template-key "custom_template/$BUILD_MODE"', android
        )
        for script in (godot, android, ios):
            self.assertIn("source tools/package/custom_template_lookup.sh", script)
            self.assertIn("restore_export_preset", script)

    def test_custom_template_lookup_prefers_newest_aggressive_build(self) -> None:
        bash = shutil.which("bash")
        if bash is None:
            self.skipTest("bash is required for shell template lookup tests")

        lookup_root = self.root / "Repo With Spaces"
        older = lookup_root / "work/out/godot-template/out/4.9.0-aggressive"
        newer = lookup_root / "work/out/godot-template/out/4.10.0-aggressive"
        empty_newest = lookup_root / "work/out/godot-template/out/4.12.0-aggressive"
        non_aggressive = lookup_root / "work/out/godot-template/out/4.13.0"
        files = {
            "windows": "windows/godot_windows_template_release_x86_64.exe",
            "android": "android/android_release.apk",
            "ios": "ios/ios.zip",
        }
        for root in (older, newer, empty_newest, non_aggressive):
            for relative in files.values():
                target = root / relative
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(
                    b"" if root == empty_newest else relative.encode("utf-8")
                )

        helper = REPO_ROOT / "tools/package/custom_template_lookup.sh"
        snippet = f"""
set -euo pipefail
source "{helper.as_posix()}"
for kind in windows android ios; do
    find_latest_aggressive_template "{lookup_root.as_posix()}" "$kind"
done
"""
        result = subprocess.run(
            [bash, "-c", snippet],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(result.returncode, 0, msg=result.stderr)
        lines = result.stdout.strip().splitlines()
        self.assertEqual(len(lines), 3, msg=result.stdout)
        for line in lines:
            self.assertIn("/4.10.0-aggressive/", line)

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
            "package-godot.sh",
            "package-playable.sh",
            "package-ios.sh",
            "package-android.sh",
        )
        for script in scripts:
            script_path = str(REPO_ROOT / "tools" / script)
            for bad in bad_versions:
                with self.subTest(script=script, version=bad):
                    if "\n" in bad:
                        argv = [
                            bash,
                            "-c",
                            'exec bash "$0" --version $\'1.0\\ncalc\'',
                            script_path,
                        ]
                    else:
                        argv = [bash, script_path, "--version", bad]
                    result = subprocess.run(
                        argv,
                        cwd=REPO_ROOT,
                        capture_output=True,
                        text=True,
                        check=False,
                    )
                    self.assertNotEqual(result.returncode, 0, msg=result.stdout)
                    self.assertIn("invalid version", result.stderr)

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

    def test_ios_scripts_handle_bsd_realpath_without_m_option(self) -> None:
        bash = shutil.which("bash")
        if bash is None:
            self.skipTest("bash is required for shell realpath compatibility tests")

        stub_dir = self.root / "bsd-bin"
        stub_dir.mkdir(parents=True, exist_ok=True)
        stub_realpath = stub_dir / "realpath"
        stub_realpath.write_text(
            "#!/usr/bin/env bash\n"
            "for arg in \"$@\"; do\n"
            "    if [ \"$arg\" = \"-m\" ]; then\n"
            "        echo \"realpath: illegal option -- m\" >&2\n"
            "        echo \"usage: realpath [-q] [path ...]\" >&2\n"
            "        exit 1\n"
            "    fi\n"
            "done\n"
            "exit 1\n",
            encoding="utf-8",
        )
        stub_realpath.chmod(0o755)

        env = os.environ.copy()
        stub_posix = stub_dir.as_posix()
        if len(stub_posix) >= 2 and stub_posix[1] == ":":
            stub_posix = f"/{stub_posix[0].lower()}{stub_posix[2:]}"
        env["PATH"] = f"{stub_posix}:{env.get('PATH', '')}"
        env["PYTHON"] = sys.executable
        env["PYTHON_BIN"] = sys.executable

        for script_rel in ("tools/package-ios.sh", "tools/inject-ios-data.sh"):
            script = REPO_ROOT / script_rel
            result = subprocess.run(
                [bash, str(script), "--help"],
                cwd=REPO_ROOT,
                env=env,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(
                result.returncode,
                0,
                msg=f"{script_rel} failed under BSD realpath stub: {result.stderr}",
            )
            self.assertNotIn("illegal option -- m", result.stderr)

        workflow = (REPO_ROOT / ".github/workflows/ios-unsigned.yml").read_text(
            encoding="utf-8"
        )
        self.assertRegex(
            workflow, r"uses:\s+actions/cache/restore@[0-9a-f]{40}\s+#\s*v4"
        )
        self.assertRegex(
            workflow, r"uses:\s+actions/cache/save@[0-9a-f]{40}\s+#\s*v4"
        )
        self.assertIn("id: ios_template_build", workflow)
        self.assertIn(
            "if: steps.ios_template_build.outcome == 'success'",
            workflow,
        )
        self.assertLess(
            workflow.index("name: Save iOS custom template cache"),
            workflow.index("name: Build GDExtension iOS static library"),
        )
        self.assertLess(
            workflow.index("name: Upload custom iOS export template"),
            workflow.index("name: Build GDExtension iOS static library"),
        )

    def test_package_ios_preset_validation_checks_both_header_and_options(self) -> None:
        bash = shutil.which("bash")
        if bash is None:
            self.skipTest("bash is required for shell preset validation tests")

        script = REPO_ROOT / "tools/package-ios.sh"
        preset_file = REPO_ROOT / "godot/export_presets.cfg"
        gdext_file = REPO_ROOT / "godot/bin/wolf_gdext.gdextension"
        snippet = f"""
set -euo pipefail
die() {{ echo "error: $*" >&2; exit 1; }}
PRESET_FILE="{preset_file.as_posix()}"
GDEXT_FILE="{gdext_file.as_posix()}"
eval "$(sed -n '/^PRESET_INDEX=/,/^grep -Eq /p' "{script.as_posix()}")
    die \\"$GDEXT_FILE does not declare ios.release.arm64\\""
"""
        result = subprocess.run(
            [bash, "-c", snippet],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(result.returncode, 0, msg=result.stderr)

    def test_package_ios_audit_uses_generic_for_engine_only_and_ios_for_full(self) -> None:
        bash = shutil.which("bash")
        if bash is None:
            self.skipTest("bash is required for shell audit mode tests")

        script = (REPO_ROOT / "tools/package-ios.sh").read_text(encoding="utf-8")
        self.assertIn('--platform ios', script)
        self.assertIn('--platform generic', script)
        start = script.index('if [ -n "$DATA_DIR" ]; then\n    echo "==> auditing iOS release payload"')
        end = script.index('echo "==> unsigned iOS IPA ready"', start)
        block = script[start:end]

        for data_dir, expected in (("", "generic"), ("/tmp/Data", "ios")):
            snippet = f"""
set -euo pipefail
DATA_DIR="{data_dir}"
PYTHON_BIN="{sys.executable}"
RELEASE_AUDIT_TOOL="audit.py"
IPA_PATH="app.ipa"
OUT_DIR="out"
python_stub() {{ printf '%s\\n' "$*"; }}
PYTHON_BIN="python_stub"
{block}
"""
            result = subprocess.run(
                [bash, "-c", snippet],
                cwd=REPO_ROOT,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(result.returncode, 0, msg=result.stderr)
            self.assertIn(f"--platform {expected}", result.stdout)
            other = "ios" if expected == "generic" else "generic"
            self.assertNotIn(f"--platform {other}", result.stdout)


if __name__ == "__main__":
    unittest.main()
