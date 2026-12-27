#!/usr/bin/env python3
"""Focused unit tests for tools/package_tui.py."""

from __future__ import annotations

import hashlib
import io
import json
import os
import plistlib
import struct
import sys
import tempfile
import unittest
import zipfile
from contextlib import redirect_stdout
from pathlib import Path
from unittest import mock

TOOLS_DIR = Path(__file__).resolve().parent
REPO_ROOT = TOOLS_DIR.parent
sys.path.insert(0, str(TOOLS_DIR))

import package_tui  # noqa: E402


class PackageTuiTests(unittest.TestCase):
    def setUp(self) -> None:
        scratch_root = REPO_ROOT / "work" / "out"
        scratch_root.mkdir(parents=True, exist_ok=True)
        self._temporary = tempfile.TemporaryDirectory(
            prefix="test-package-tui-", dir=scratch_root
        )
        self.root = Path(self._temporary.name)

    def tearDown(self) -> None:
        self._temporary.cleanup()

    def test_is_valid_version(self) -> None:
        self.assertTrue(package_tui.is_valid_version("0.1.3"))
        self.assertTrue(package_tui.is_valid_version("0.1.3-rc1"))
        self.assertTrue(package_tui.is_valid_version("1.2.3.4"))
        self.assertFalse(package_tui.is_valid_version(""))
        self.assertFalse(package_tui.is_valid_version("0.1..3"))
        self.assertFalse(package_tui.is_valid_version("../0.1.3"))
        self.assertFalse(package_tui.is_valid_version("0.1.3/test"))

    def test_find_custom_template_prefers_newest_aggressive_version(self) -> None:
        out = self.root / "work/out/godot-template/out"
        relative = {
            "windows": "windows/godot_windows_template_release_x86_64.exe",
            "android": "android/android_release.apk",
            "ios": "ios/ios.zip",
        }
        for version in ("4.9.0-aggressive", "4.10.0-aggressive", "4.12.0-aggressive"):
            for rel in relative.values():
                target = out / version / rel
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(
                    b"" if version.startswith("4.12") else b"template"
                )
        with mock.patch.object(package_tui, "REPO_ROOT", self.root):
            for kind, rel in relative.items():
                found = package_tui.find_custom_template(kind)
                assert found is not None
                self.assertIn("4.10.0-aggressive", found.as_posix())
                self.assertTrue(found.as_posix().endswith(rel))

    def test_find_android_sdk_requires_platform_and_build_tools(self) -> None:
        sdk = self.root / "Android SDK With Spaces"
        (sdk / "platform-tools").mkdir(parents=True)
        (sdk / "build-tools/36.0.0").mkdir(parents=True)
        with (
            mock.patch.object(package_tui.platform, "system", return_value="Windows"),
            mock.patch.object(package_tui.env_probe, "_windows_drive_roots", return_value=[]),
            mock.patch.dict(
                os.environ,
                {
                    "ANDROID_HOME": str(sdk),
                    "ANDROID_SDK_ROOT": "",
                    "PROGRAMDATA": str(self.root / "empty-program-data"),
                    "LOCALAPPDATA": str(self.root / "empty-local-app-data"),
                },
                clear=True,
            ),
        ):
            self.assertEqual(package_tui.find_android_sdk(), sdk)

        invalid = self.root / "Incomplete SDK"
        (invalid / "platform-tools").mkdir(parents=True)
        with (
            mock.patch.object(package_tui.platform, "system", return_value="Windows"),
            mock.patch.object(package_tui.env_probe, "_windows_drive_roots", return_value=[]),
            mock.patch.dict(
                os.environ,
                {
                    "ANDROID_HOME": str(invalid),
                    "ANDROID_SDK_ROOT": "",
                    "PROGRAMDATA": str(self.root / "empty-program-data"),
                    "LOCALAPPDATA": str(self.root / "empty-local-app-data"),
                },
                clear=True,
            ),
        ):
            self.assertIsNone(package_tui.find_android_sdk())

    def test_template_status_and_custom_template_commands(self) -> None:
        self.assertEqual(package_tui._template_status(True, Path("custom.exe")), "定制")
        self.assertEqual(package_tui._template_status(True, None), "官方")
        self.assertEqual(package_tui._template_status(False, None), "缺失")

        opts = package_tui.Options(
            version="0.1.5", data_root=str(self.root / "Data"), dry_run=True
        )
        templates = {
            "windows": Path("work/out/windows.exe"),
            "android": Path("work/out/android.apk"),
        }
        with (
            mock.patch.object(
                package_tui, "find_custom_template", side_effect=templates.get
            ),
            mock.patch.object(package_tui, "find_delta_source", return_value=None),
        ):
            godot = package_tui.build_commands("godot", opts, "bash")
            android = package_tui.build_commands("android", opts, "bash")
        assert godot is not None and android is not None
        for commands, expected in (
            (godot, templates["windows"]),
            (android, templates["android"]),
        ):
            argv = commands[0].argv
            self.assertIn("--template", argv)
            self.assertEqual(
                argv[argv.index("--template") + 1], expected.as_posix()
            )

    def test_wsl_bash_shim_filter(self) -> None:
        with mock.patch.object(package_tui.platform, "system", return_value="Windows"):
            self.assertTrue(
                package_tui._is_wsl_bash_shim(r"C:\Windows\System32\bash.exe")
            )
            self.assertTrue(
                package_tui._is_wsl_bash_shim(
                    r"C:\Users\Default\AppData\Local\Microsoft\WindowsApps\bash.exe"
                )
            )
            self.assertFalse(
                package_tui._is_wsl_bash_shim(r"D:\Program\Git\bin\bash.exe")
            )

    def test_delta_status_requires_v2_schema(self) -> None:
        ver = "9.9.9-test"
        delta_dir = self.root / "work/out/delta" / ver
        media_src = delta_dir / "media-src"
        media_src.mkdir(parents=True)
        report = delta_dir / "delta-report.json"

        with mock.patch.object(package_tui, "REPO_ROOT", self.root):
            report.write_text(
                json.dumps({"entries": 733, "staged_bytes": 88739542}),
                encoding="utf-8",
            )
            legacy = package_tui.inspect_delta_status(ver)
            self.assertEqual(legacy["state"], "legacy")
            self.assertIsNone(package_tui.find_delta_source(ver))

            report.write_text(
                json.dumps(
                    {
                        "schema": package_tui.DELTA_REPORT_SCHEMA,
                        "entries": 733,
                        "source_bytes": 113002637,
                        "staged_bytes": 70907383,
                        "modes": {"full": 261, "mode1": 287, "mode2": 10, "mode3": 113},
                        "max_depth": 3,
                        "cross_directory_patches": 2,
                    }
                ),
                encoding="utf-8",
            )
            v2 = package_tui.inspect_delta_status(ver)
            self.assertEqual(v2["state"], "v2")
            self.assertEqual(v2["modes"]["mode3"], 113)
            self.assertEqual(package_tui.find_delta_source(ver), media_src)

    def test_media_pak_staleness_vs_v2(self) -> None:
        ver = "9.9.8-test"
        delta_dir = self.root / "work/out/delta" / ver
        (delta_dir / "media-src").mkdir(parents=True)
        report = delta_dir / "delta-report.json"
        report.write_text(
            json.dumps({"schema": package_tui.DELTA_REPORT_SCHEMA, "entries": 1}),
            encoding="utf-8",
        )
        pak = self.root / "work/out/dist/godot" / ver / "Data/media.pak"
        pak.parent.mkdir(parents=True)
        pak.write_bytes(b"PAK")
        os.utime(pak, (1_700_000_000, 1_700_000_000))
        os.utime(report, (1_700_000_500, 1_700_000_500))

        with mock.patch.object(package_tui, "REPO_ROOT", self.root):
            status = package_tui.inspect_media_pak_status(ver)
            self.assertTrue(status["godot_exists"])
            self.assertTrue(status["godot_stale_vs_v2"])

    def test_dynamic_delta_src_handoff_in_macro_run(self) -> None:
        ver = "9.9.7-test"
        data_root = self.root / "work/Data"
        (data_root / "BasicData").mkdir(parents=True)
        (self.root / "tools/package").mkdir(parents=True)
        (self.root / "tools/package/text_cleanup_map.toml").write_text("", encoding="utf-8")
        (self.root / ".github/workflows").mkdir(parents=True)
        (self.root / ".github/workflows/ios-unsigned.yml").write_text(
            "name: test\n", encoding="utf-8"
        )

        opts = package_tui.Options(
            version=ver,
            data_root=str(data_root),
            yes=True,
        )
        recorded: list[package_tui.Command] = []

        def fake_run(cmd: package_tui.Command, _session: str) -> int:
            recorded.append(cmd)
            if cmd.profile == "ios-actions-dispatch":
                out_path = Path(cmd.argv[cmd.argv.index("--run-id-out") + 1])
                out_path.parent.mkdir(parents=True, exist_ok=True)
                out_path.write_text(json.dumps({"run_id": 778899}), encoding="utf-8")
            if cmd.profile == "godot":
                delta_dir = self.root / "work/out/delta" / ver
                (delta_dir / "media-src").mkdir(parents=True, exist_ok=True)
                (delta_dir / "delta-report.json").write_text(
                    json.dumps({"schema": package_tui.DELTA_REPORT_SCHEMA}),
                    encoding="utf-8",
                )
                packaged = self.root / "work/out/dist/godot" / ver / "Data"
                (packaged / "BasicData").mkdir(parents=True, exist_ok=True)
                (packaged / "media.pak").write_bytes(b"PAK")
                (packaged / "Save").mkdir(parents=True, exist_ok=True)
                (packaged / "Save" / "System.sav").write_bytes(b"System")
            if cmd.profile == "ios-inject":
                output = package_tui.expected_ios_output(opts, "ios")
                output.parent.mkdir(parents=True, exist_ok=True)
                output.write_bytes(b"full-ios-ipa")
            return 0

        with (
            mock.patch.object(package_tui, "REPO_ROOT", self.root),
            mock.patch.object(package_tui, "WORK_OUT", self.root / "work/out"),
            mock.patch.object(package_tui, "CONFIG_PATH", self.root / "work/out/cfg.json"),
            mock.patch.object(package_tui, "find_bash", return_value="bash"),
            mock.patch.object(package_tui, "find_godot", return_value="godot"),
            mock.patch.object(package_tui, "pillow_version", return_value="12.2.0"),
            mock.patch.object(package_tui, "print_environment"),
            mock.patch.object(
                package_tui,
                "inspect_github_env",
                return_value={
                    "repo": "org/repo",
                    "error": "",
                    "auth": ["GITHUB_TOKEN"],
                    "workflow": True,
                },
            ),
            mock.patch.object(package_tui, "find_makensis", return_value="makensis"),
            mock.patch.object(
                package_tui, "check_nsis_health", return_value=(True, "OK")
            ),
            mock.patch.object(package_tui, "find_jdk", return_value=Path("jdk")),
            mock.patch.object(
                package_tui,
                "find_android_ndk",
                return_value=(Path("ndk"), "30"),
            ),
            mock.patch.object(
                package_tui,
                "load_android_release_signing",
                return_value={
                    "path": str(self.root / "work/out/android/private/release.keystore"),
                    "user": "imoutolife",
                    "password": "dummy-password",
                    "source": "test",
                },
            ),
            mock.patch.object(package_tui, "rust_target_installed", return_value=True),
            mock.patch.object(
                package_tui,
                "inspect_export_templates",
                return_value={
                    "dir": "templates",
                    "key": "4.7.2.stable",
                    "windows": True,
                    "android": True,
                    "ios": True,
                },
            ),
            mock.patch.object(package_tui, "run_command", side_effect=fake_run),
        ):
            rc = package_tui.run_profile("all", opts)

        self.assertEqual(rc, 0)
        self.assertEqual(
            [cmd.profile for cmd in recorded],
            [
                "ios-actions-dispatch",
                "cli",
                "playable",
                "godot",
                "android",
                "ios-actions",
                "ios-inject",
            ],
        )
        by_profile = {cmd.profile: cmd.argv for cmd in recorded}
        self.assertIn("godot", by_profile)
        self.assertIn("android", by_profile)
        self.assertNotIn("--delta-src", by_profile["godot"])
        self.assertIn("--delta-src", by_profile["android"])
        self.assertIn("--release", by_profile["android"])
        self.assertNotIn("--debug", by_profile["android"])
        self.assertIn(f"work/out/dist/android/{ver}", by_profile["android"])
        self.assertTrue(any("ios_actions.py" in arg for arg in by_profile["ios-actions"]))
        self.assertIn("--run-id", by_profile["ios-actions"])
        self.assertEqual(
            by_profile["ios-actions"][by_profile["ios-actions"].index("--run-id") + 1],
            "778899",
        )
        packaged_data = self.root / "work/out/dist/godot" / ver / "Data"
        self.assertIn(package_tui.shell_path(packaged_data), by_profile["ios-inject"])
        sums = self.root / "work/out/dist/ios" / ver / "SHA256SUMS.txt"
        self.assertTrue(sums.is_file())
        self.assertIn(
            hashlib.sha256(b"full-ios-ipa").hexdigest(),
            sums.read_text(encoding="utf-8"),
        )

    def test_ios_profile_commands_use_actions_then_local_inject(self) -> None:
        data = self.root / "Data"
        (data / "BasicData").mkdir(parents=True)
        (data / "media.pak").write_bytes(b"PAK")
        (data / "Save").mkdir()
        (data / "Save" / "System.sav").write_bytes(b"System")
        opts = package_tui.Options(
            version="0.1.4",
            data_root=str(data),
            dry_run=True,
            ios_ref="release",
        )
        commands = package_tui.build_commands("ios", opts, "bash")
        assert commands is not None
        self.assertEqual([cmd.profile for cmd in commands], ["ios-actions", "ios-inject"])
        actions, inject = commands
        self.assertTrue(actions.native_dry_run)
        self.assertTrue(any("ios_actions.py" in arg for arg in actions.argv))
        self.assertIn("--dry-run", actions.argv)
        self.assertIn("--ref", actions.argv)
        self.assertIn("release", actions.argv)
        self.assertNotIn("--run-id", actions.argv)
        self.assertFalse(inject.native_dry_run)
        self.assertTrue(any("inject-ios-data.sh" in arg for arg in inject.argv))
        self.assertIn("--out", inject.argv)
        expected_out = package_tui.shell_path(
            package_tui.REPO_ROOT
            / "work/out/dist/ios/0.1.4/ImoutoLife-0.1.4-ios-arm64-unsigned.ipa"
        )
        self.assertIn(expected_out, inject.argv)

        with_run_id = package_tui.Options(
            version="0.1.4",
            data_root=str(data),
            dry_run=True,
            ios_run_id="12345",
        )
        commands2 = package_tui.build_commands("ios", with_run_id, "bash")
        assert commands2 is not None
        self.assertIn("--run-id", commands2[0].argv)
        self.assertIn("12345", commands2[0].argv)

    def test_ios_profile_commands_pass_no_rayburst_when_disabled(self) -> None:
        data = self.root / "Data"
        (data / "BasicData").mkdir(parents=True)
        (data / "media.pak").write_bytes(b"PAK")
        (data / "Save").mkdir()
        (data / "Save" / "System.sav").write_bytes(b"System")
        opts = package_tui.Options(
            version="0.1.4",
            data_root=str(data),
            dry_run=True,
            no_rayburst=True,
        )
        commands = package_tui.build_commands("ios", opts, "bash")
        assert commands is not None
        actions, inject = commands
        self.assertIn("--no-rayburst", actions.argv)
        self.assertNotIn("--no-rayburst", inject.argv)

    def test_rayburst_summary_text_variants(self) -> None:
        self.assertIn(
            "已禁用",
            package_tui._rayburst_summary_text({"enabled": False}),
        )
        not_configured = package_tui._rayburst_summary_text(
            {"enabled": True, "configured": False}
        )
        self.assertIn("回退内置 HTTP", not_configured)
        invalid = package_tui._rayburst_summary_text(
            {
                "enabled": True,
                "configured": False,
                "source": "invalid",
                "detail": "bad host",
            }
        )
        self.assertIn("配置无效", invalid)
        self.assertIn("bad host", invalid)
        not_probed = package_tui._rayburst_summary_text(
            {
                "enabled": True,
                "configured": True,
                "reachable": False,
                "detail": "not probed (dry-run)",
                "source": "rayburst-app-config",
            }
        )
        self.assertIn("dry-run 未探测", not_probed)
        ready = package_tui._rayburst_summary_text(
            {
                "enabled": True,
                "configured": True,
                "reachable": True,
                "detail": "ext:29110 (v3)",
                "source": "work/out/rayburst.json",
                "download_dir": r"E:\Downloads",
            }
        )
        self.assertIn("就绪", ready)
        self.assertIn("ext:29110", ready)
        unreachable = package_tui._rayburst_summary_text(
            {
                "enabled": True,
                "configured": True,
                "reachable": False,
                "detail": "connection refused",
            }
        )
        self.assertIn("不可用", unreachable)
        self.assertIn("回退内置 HTTP", unreachable)

    def test_configure_rayburst_interactive_saves_secret_without_printing(self) -> None:
        dl_dir = self.root / "dl"
        cfg = package_tui.ios_actions.RayBurstConfig(
            enabled=True,
            port=29110,
            rpc_port=29100,
            download_dir=str(dl_dir),
        )
        saved = self.root / "work/out/rayburst.json"
        info = {
            "enabled": True,
            "configured": True,
            "reachable": True,
            "detail": "ext:29110 (v3)",
            "source": "work/out/rayburst.json",
            "download_dir": str(dl_dir),
        }
        out = io.StringIO()
        with (
            mock.patch.object(package_tui, "REPO_ROOT", self.root),
            mock.patch.object(
                package_tui.ios_actions,
                "resolve_rayburst_config",
                return_value=cfg,
            ),
            mock.patch.object(
                package_tui.ios_actions, "inspect_rayburst", return_value=info
            ),
            mock.patch.object(
                package_tui.ios_actions,
                "save_local_rayburst_config",
                return_value=saved,
            ) as save_mock,
            mock.patch("builtins.input", side_effect=["", ""]),
            mock.patch.object(
                package_tui, "prompt_secret", side_effect=["rpc-secret-val", ""]
            ) as secret_mock,
            redirect_stdout(out),
        ):
            package_tui.configure_rayburst_interactive()
        self.assertEqual(secret_mock.call_count, 2)
        first_prompt = secret_mock.call_args_list[0].args[0]
        second_prompt = secret_mock.call_args_list[1].args[0]
        self.assertIn("29100", first_prompt)
        self.assertIn("RPC", first_prompt)
        self.assertIn("29110", second_prompt)
        save_mock.assert_called_once_with(
            self.root,
            enabled=True,
            port=29110,
            rpc_port=29100,
            secret="",
            rpc_secret="rpc-secret-val",
            download_dir=str(dl_dir),
        )
        rendered = out.getvalue()
        self.assertNotIn("rpc-secret-val", rendered)
        self.assertIn("29100", rendered)
        self.assertIn("已保存", rendered)

    def test_discover_ios_engine_ipas_skips_full_ipa(self) -> None:
        actions_dir = self.root / "ios-actions"
        actions_dir.mkdir(parents=True)
        engine = actions_dir / "engine.ipa"
        with zipfile.ZipFile(engine, "w") as archive:
            archive.writestr("Payload/Test.app/Info.plist", b"plist")
        full = self.root / "dist/ios/0.1.4/full.ipa"
        full.parent.mkdir(parents=True)
        with zipfile.ZipFile(full, "w") as archive:
            archive.writestr("Payload/Test.app/Info.plist", b"plist")
            archive.writestr("Payload/Test.app/Data/BasicData/x", b"data")
        other_engine = full.parent / "other-engine.ipa"
        with zipfile.ZipFile(other_engine, "w") as archive:
            archive.writestr("Payload/Test.app/Info.plist", b"plist")

        with mock.patch.object(package_tui, "WORK_OUT", self.root):
            found = package_tui.discover_ios_engine_ipas("0.1.4")
        names = {path.name for path in found}
        self.assertEqual(names, {"engine.ipa", "other-engine.ipa"})
        self.assertNotIn("full.ipa", names)

    def test_preflight_ios_requires_actions_readiness_not_macos(self) -> None:
        data = self.root / "Data"
        (data / "BasicData").mkdir(parents=True)
        (data / "media.pak").write_bytes(b"PAK")
        (data / "Save").mkdir()
        (data / "Save" / "System.sav").write_bytes(b"System")
        (self.root / ".github/workflows").mkdir(parents=True)
        (self.root / ".github/workflows/ios-unsigned.yml").write_text(
            "name: test\n", encoding="utf-8"
        )
        (self.root / "tools/package").mkdir(parents=True)
        (self.root / "tools/package/text_cleanup_map.toml").write_text(
            "", encoding="utf-8"
        )
        opts = package_tui.Options(version="0.1.4", data_root=str(data))
        healthy = {
            "repo": "org/repo",
            "error": "",
            "auth": ["GITHUB_TOKEN"],
            "workflow": True,
        }
        with (
            mock.patch.object(package_tui, "REPO_ROOT", self.root),
            mock.patch.object(package_tui.platform, "system", return_value="Windows"),
            mock.patch.object(package_tui, "find_bash", return_value="bash"),
            mock.patch.object(package_tui, "inspect_github_env", return_value=healthy),
            mock.patch.object(package_tui, "find_ios_font", return_value=Path("font.otf")),
        ):
            errors, warnings = package_tui.preflight(["ios"], opts, for_dry_run=False)
        self.assertEqual(errors, [])
        self.assertEqual(warnings, [])

        broken = {
            "repo": "",
            "error": "no remote",
            "auth": [],
            "workflow": False,
        }
        with (
            mock.patch.object(package_tui, "REPO_ROOT", self.root),
            mock.patch.object(package_tui, "find_bash", return_value="bash"),
            mock.patch.object(package_tui, "inspect_github_env", return_value=broken),
            mock.patch.object(package_tui, "find_ios_font", return_value=Path("font.otf")),
        ):
            errors, _ = package_tui.preflight(["ios"], opts, for_dry_run=False)
        self.assertTrue(any("GitHub" in message for message in errors))

    def test_preflight_prefers_custom_templates_over_official(self) -> None:
        data = self.root / "Data"
        (data / "BasicData").mkdir(parents=True)
        (data / "Save").mkdir()
        (data / "Save/System.sav").write_bytes(b"System")
        (self.root / "tools/package").mkdir(parents=True)
        (self.root / "tools/package/text_cleanup_map.toml").write_text(
            "", encoding="utf-8"
        )
        opts = package_tui.Options(version="0.1.5", data_root=str(data))
        custom = {
            "windows": self.root / "windows-template.exe",
            "android": self.root / "android-template.apk",
        }
        out = io.StringIO()
        with (
            mock.patch.object(package_tui, "REPO_ROOT", self.root),
            mock.patch.object(package_tui, "WORK_OUT", self.root / "work/out"),
            mock.patch.object(package_tui, "find_bash", return_value="bash"),
            mock.patch.object(package_tui, "pillow_version", return_value="12.2.0"),
            mock.patch.object(package_tui, "find_godot", return_value="godot"),
            mock.patch.object(
                package_tui,
                "inspect_export_templates",
                return_value={
                    "dir": None,
                    "key": "",
                    "windows": False,
                    "android": False,
                    "ios": False,
                },
            ),
            mock.patch.object(
                package_tui, "find_custom_template", side_effect=custom.get
            ),
            mock.patch.object(package_tui, "find_makensis", return_value="makensis"),
            mock.patch.object(
                package_tui, "check_nsis_health", return_value=(True, "OK")
            ),
            mock.patch.object(package_tui, "find_jdk", return_value=Path("jdk")),
            mock.patch.object(
                package_tui, "find_android_ndk", return_value=(Path("ndk"), "30")
            ),
            mock.patch.object(
                package_tui, "find_android_sdk", return_value=Path("sdk")
            ),
            mock.patch.object(package_tui, "rust_target_installed", return_value=True),
            mock.patch.object(
                package_tui, "inspect_delta_status", return_value={"state": "missing"}
            ),
            redirect_stdout(out),
        ):
            errors, warnings = package_tui.preflight(
                ["godot", "android"], opts, for_dry_run=True
            )
        self.assertEqual(errors, [])
        self.assertFalse(any("导出模板" in warning for warning in warnings))
        rendered = out.getvalue()
        self.assertIn("Windows 模板: 定制 aggressive", rendered)
        self.assertIn("Android 模板: 定制 aggressive", rendered)
        self.assertIn("Android SDK: sdk", rendered)

    def test_all_macro_includes_ios_last(self) -> None:
        self.assertEqual(
            package_tui.expand_profile("all"),
            ["cli", "playable", "godot", "android", "ios"],
        )
        self.assertEqual(
            package_tui.expand_profile("release"),
            ["godot", "android", "ios"],
        )

    def test_check_nsis_health_detects_missing_and_unreadable_modern_exe(self) -> None:
        nsis_dir = self.root / "nsis"
        exe = nsis_dir / "makensis.exe"
        exe.parent.mkdir(parents=True)
        exe.write_bytes(b"MZ")
        ok, detail = package_tui.check_nsis_health(str(exe))
        self.assertFalse(ok)
        self.assertIn("modern.exe", detail)

        modern = nsis_dir / "Contrib/UIs/modern.exe"
        modern.parent.mkdir(parents=True)
        modern.write_bytes(b"MZ")
        ok, detail = package_tui.check_nsis_health(str(exe))
        self.assertTrue(ok)
        self.assertEqual(detail, "OK")

        with mock.patch.object(Path, "open", side_effect=PermissionError("denied")):
            ok, detail = package_tui.check_nsis_health(str(exe))
        self.assertFalse(ok)
        self.assertIn("不可读", detail)

    def test_extract_failure_diagnostics_prioritizes_gradle_and_root_cause(self) -> None:
        gradle_log = "\n".join(
            [
                "Copying dll...",
                "FAILURE: Build failed with an exception.",
                "* What went wrong:",
                "Execution failed for task ':app:signReleaseBundle'.",
                "> Keystore was tampered with, or password was incorrect",
                "Run with --stacktrace option.",
            ]
            + [f"noisy line {i}" for i in range(40)]
        )
        diag = package_tui.extract_failure_diagnostics(gradle_log, max_lines=6)
        self.assertTrue(any("FAILURE: Build failed" in line for line in diag))
        self.assertTrue(any("Keystore" in line for line in diag))

        nsis_log = "\n".join(
            [
                "step 1",
                "Error: Can't read \"E:\\nsis\\Contrib\\UIs\\modern.exe\"!",
                "Error in macro MUI_INTERFACE on macroline 77",
            ]
        )
        nsis_diag = package_tui.extract_failure_diagnostics(nsis_log)
        self.assertTrue(any("modern.exe" in line for line in nsis_diag))

    def test_find_android_release_keystore_detects_private_dir_and_env(self) -> None:
        private = self.root / "android/private"
        private.mkdir(parents=True)
        auto = private / "release.keystore"
        auto.write_bytes(b"keystore")
        with (
            mock.patch.object(package_tui, "WORK_OUT", self.root),
            mock.patch.dict(os.environ, {}, clear=False),
        ):
            os.environ.pop("GODOT_ANDROID_KEYSTORE_RELEASE_PATH", None)
            self.assertEqual(package_tui.find_android_release_keystore(), auto)

        explicit = self.root / "explicit.jks"
        explicit.write_bytes(b"keystore")
        with (
            mock.patch.object(package_tui, "WORK_OUT", self.root),
            mock.patch.dict(
                os.environ, {"GODOT_ANDROID_KEYSTORE_RELEASE_PATH": str(explicit)}
            ),
        ):
            self.assertEqual(package_tui.find_android_release_keystore(), explicit)

    def test_load_android_release_signing_reads_meta_and_prefers_env(self) -> None:
        private = self.root / "android/private"
        private.mkdir(parents=True)
        ks = private / "release.keystore"
        ks.write_bytes(b"keystore")
        (private / "release-keystore.txt").write_text(
            "alias=imoutolife\npassword=file-secret\n",
            encoding="utf-8",
        )
        with (
            mock.patch.object(package_tui, "WORK_OUT", self.root),
            mock.patch.dict(os.environ, {}, clear=False),
        ):
            for key in (
                "GODOT_ANDROID_KEYSTORE_RELEASE_PATH",
                "GODOT_ANDROID_KEYSTORE_RELEASE_USER",
                "GODOT_ANDROID_KEYSTORE_RELEASE_PASSWORD",
            ):
                os.environ.pop(key, None)
            loaded = package_tui.load_android_release_signing()
            self.assertIsNotNone(loaded)
            assert loaded is not None
            self.assertEqual(loaded["path"], str(ks))
            self.assertEqual(loaded["user"], "imoutolife")
            self.assertEqual(loaded["password"], "file-secret")

        explicit = self.root / "explicit.jks"
        explicit.write_bytes(b"keystore")
        with (
            mock.patch.object(package_tui, "WORK_OUT", self.root),
            mock.patch.dict(
                os.environ,
                {
                    "GODOT_ANDROID_KEYSTORE_RELEASE_PATH": str(explicit),
                    "GODOT_ANDROID_KEYSTORE_RELEASE_USER": "env-alias",
                    "GODOT_ANDROID_KEYSTORE_RELEASE_PASSWORD": "env-secret",
                },
            ),
        ):
            loaded = package_tui.load_android_release_signing()
            self.assertIsNotNone(loaded)
            assert loaded is not None
            self.assertEqual(loaded["path"], str(explicit))
            self.assertEqual(loaded["user"], "env-alias")
            self.assertEqual(loaded["password"], "env-secret")

    def test_media_stage_command_uses_verify_only_when_v2_ready(self) -> None:
        ver = "9.9.6-test"
        delta_dir = self.root / "work/out/delta" / ver
        (delta_dir / "media-src").mkdir(parents=True)
        (delta_dir / "delta-report.json").write_text(
            json.dumps({"schema": package_tui.DELTA_REPORT_SCHEMA}),
            encoding="utf-8",
        )
        raw_bin = self.root / "target/debug/media-raw.exe"
        raw_bin.parent.mkdir(parents=True)
        raw_bin.write_bytes(b"MZ")

        with (
            mock.patch.object(package_tui, "REPO_ROOT", self.root),
            mock.patch.object(package_tui, "find_media_raw", return_value=raw_bin),
        ):
            opts = package_tui.Options(version=ver, skip_build=True)
            cmds = package_tui.build_commands("media-stage", opts, "bash")
            assert cmds is not None
            self.assertEqual(len(cmds), 1)
            self.assertIn("--verify-only", cmds[0].argv)
            self.assertNotIn("--report-json", cmds[0].argv)

            force_opts = package_tui.Options(version=ver, skip_build=True, force=True)
            force_cmds = package_tui.build_commands("media-stage", force_opts, "bash")
            assert force_cmds is not None
            self.assertIn("--report-json", force_cmds[0].argv)
            self.assertNotIn("--verify-only", force_cmds[0].argv)

    def test_verify_checksums_and_godot_specs(self) -> None:
        with mock.patch.object(package_tui, "REPO_ROOT", self.root):
            specs = package_tui.archive_specs("godot", "0.1.3")
            names = {spec.path.name for spec in specs}
            self.assertIn("按键功能指引.txt", names)

            dist = self.root / "dist"
            dist.mkdir()
            target = dist / "hello.txt"
            target.write_bytes(b"ok")
            digest = hashlib.sha256(b"ok").hexdigest()
            sums = dist / "checksums.txt"
            sums.write_text(f"{digest}  hello.txt\n", encoding="utf-8")
            summary = package_tui.CheckSummary()
            self.assertTrue(package_tui.verify_checksums(sums, summary))
            self.assertEqual(summary.failed, 0)
            self.assertEqual(summary.hashed, 1)

            sums.write_text(f"{digest}  ../escape.txt\n", encoding="utf-8")
            bad = package_tui.CheckSummary()
            self.assertFalse(package_tui.verify_checksums(sums, bad))
            self.assertEqual(bad.failed, 1)

    def test_config_roundtrip(self) -> None:
        cfg_path = self.root / "work/out/package_tui_config.json"
        with mock.patch.object(package_tui, "CONFIG_PATH", cfg_path):
            package_tui.save_config(
                package_tui.Options(
                    version="0.1.4", data_root="work/Data", skip_build=True
                )
            )
            loaded = package_tui.load_config()
            self.assertEqual(loaded["version"], "0.1.4")
            self.assertTrue(loaded["skip_build"])
            leftovers = sorted(
                path.name for path in cfg_path.parent.iterdir() if path != cfg_path
            )
            self.assertEqual(leftovers, [])

    def test_config_lock_timeout_fails_without_writing(self) -> None:
        cfg_path = self.root / "work/out/package_tui_config.json"
        lock_path = cfg_path.with_name(f".{cfg_path.name}.lock")
        lock_path.parent.mkdir(parents=True)
        lock_path.write_text("held", encoding="utf-8")
        with (
            mock.patch.object(package_tui, "CONFIG_PATH", cfg_path),
            mock.patch.object(
                package_tui.time, "monotonic", side_effect=[0.0, 6.0]
            ),
        ):
            with self.assertRaises(SystemExit):
                package_tui.save_config(
                    package_tui.Options(
                        version="0.1.4", data_root="work/Data", skip_build=True
                    )
                )
        self.assertFalse(cfg_path.exists())
        self.assertTrue(lock_path.exists())

    def test_interactive_loop_does_not_persist_transient_flags(self) -> None:
        cfg_path = self.root / "work/out/package_tui_config.json"
        seen_defaults: list[tuple[bool, bool]] = []

        def fake_interactive_options(
            profile_name: str, base: package_tui.Options, _cfg: dict[str, object]
        ) -> package_tui.Options:
            seen_defaults.append((base.dry_run, base.force))
            return package_tui.Options(
                version=base.version,
                data_root=base.data_root,
                skip_build=base.skip_build,
                force=True,
                dry_run=True,
            )

        inputs = iter(["4", "1", "", "1", "", "0", "0"])
        with (
            mock.patch.object(package_tui, "CONFIG_PATH", cfg_path),
            mock.patch.object(package_tui, "collect_environment", return_value={
                "git": {"branch": "m", "commit": "1", "dirty": 0},
                "pillow": "12",
                "bash": "bash",
                "godot": "godot",
                "makensis": "makensis",
                "jdk": "jdk",
                "ndk_dir": "ndk",
                "ndk_rev": "30",
                "templates": {"windows": None, "android": None, "ios": None},
                "export_templates": {
                    "dir": None,
                    "key": "",
                    "windows": False,
                    "android": False,
                    "ios": False,
                },
                "rust_android_target": True,
                "debug_keystore": False,
                "android_release_keystore": None,
                "github": {
                    "repo": "org/repo",
                    "error": "",
                    "auth": ["GITHUB_TOKEN"],
                    "workflow": True,
                },
                "ios_font": None,
                "data_path": self.root,
                "data_ok": True,
                "retail_save_ok": True,
                "delta": {"state": "missing"},
                "media_raw": None,
                "media_pack": None,
                "pak": {"godot_exists": False, "android_exists": False, "godot_stale_vs_v2": False},
                "ios_ipas": [],
            }),
            mock.patch.object(package_tui, "print_menu"),
            mock.patch.object(package_tui, "interactive_options", side_effect=fake_interactive_options),
            mock.patch.object(package_tui, "run_profile", return_value=0),
            mock.patch("builtins.input", side_effect=lambda _p="": next(inputs)),
        ):
            rc = package_tui.interactive_loop(package_tui.Options(version="0.1.3"))

        self.assertEqual(rc, 0)
        self.assertEqual(seen_defaults, [(False, False), (False, False)])

    def test_main_menu_enter_runs_release_with_auto_verify_and_4_row_dashboard(self) -> None:
        cfg_path = self.root / "work/out/package_tui_config.json"
        seen: list[tuple[str, bool, bool]] = []

        def fake_run_profile(name: str, opts: package_tui.Options) -> int:
            seen.append((name, opts.verify, opts.force))
            return 0

        env_stub = {
            "git": {"branch": "master", "commit": "abc1234", "dirty": 0},
            "pillow": "12",
            "bash": "bash",
            "godot": "godot",
            "makensis": "makensis",
            "nsis_ok": True,
            "nsis_detail": "OK",
            "jdk": "jdk",
            "ndk_dir": "ndk",
            "ndk_rev": "30",
            "android_sdk": "sdk",
            "templates": {"windows": "w", "android": "a", "ios": None},
            "export_templates": {"dir": None, "key": "", "windows": False, "android": False, "ios": False},
            "rust_android_target": True,
            "debug_keystore": True,
            "android_release_keystore": None,
            "github": {"repo": "org/repo", "error": "", "auth": ["GITHUB_TOKEN"], "workflow": True},
            "rayburst": {"enabled": True, "reachable": True},
            "ios_font": "font.otf",
            "data_path": self.root,
            "data_ok": True,
            "retail_save_ok": True,
            "delta": {"state": "v2"},
            "media_raw": None,
            "media_pack": None,
            "pak": {"godot_exists": True, "godot_bytes": 1024, "android_exists": False, "godot_stale_vs_v2": False},
            "ios_ipas": [],
        }
        buf = io.StringIO()
        ui = package_tui.UI()
        ui.console = None
        with redirect_stdout(buf):
            package_tui.render_dashboard(ui, package_tui.Options(version="0.1.5"), env_stub)
        rendered = buf.getvalue()
        for label in ("版本与模式", "本机环境", "资源与模板", "iOS 云端构建"):
            self.assertIn(label, rendered)

        inputs = iter(["", "", "0"])
        with (
            mock.patch.object(package_tui, "CONFIG_PATH", cfg_path),
            mock.patch.object(package_tui, "collect_environment", return_value=env_stub),
            mock.patch.object(package_tui, "print_menu"),
            mock.patch.object(package_tui, "run_profile", side_effect=fake_run_profile),
            mock.patch("builtins.input", side_effect=lambda _p="": next(inputs)),
        ):
            rc = package_tui.interactive_loop(package_tui.Options(version="0.1.5"))
        self.assertEqual(rc, 0)
        self.assertEqual(seen, [("release", True, True)])

    def test_read_masked_secret_win32_behaviors(self) -> None:
        import types

        def run_sequence(keys: list[str]) -> tuple[str, str]:
            it = iter(keys)
            fake_msvcrt = types.SimpleNamespace(getwch=lambda: next(it))
            buf = io.StringIO()
            with (
                mock.patch.dict(sys.modules, {"msvcrt": fake_msvcrt}),
                redirect_stdout(buf),
            ):
                result = package_tui._read_masked_secret_win32("Secret")
            return result, buf.getvalue()

        # Normal chars, backspace, extended keys (\x00 / \xe0 + scancode), control chars
        value, shown = run_sequence(
            ["a", "b", "\x08", "c", "\x00", "H", "\xe0", "P", "\x07", "d", "\r"]
        )
        self.assertEqual(value, "acd")
        self.assertEqual(shown, "Secret: **\b \b**\n")

        # Ctrl+Z cancels to empty string
        value, _ = run_sequence(["x", "y", "\x1a"])
        self.assertEqual(value, "")

        # Ctrl+C raises KeyboardInterrupt
        seq = iter(["x", "\x03"])
        fake_ctrl_c = types.SimpleNamespace(getwch=lambda: next(seq))
        with (
            mock.patch.dict(sys.modules, {"msvcrt": fake_ctrl_c}),
            redirect_stdout(io.StringIO()),
        ):
            with self.assertRaises(KeyboardInterrupt):
                package_tui._read_masked_secret_win32("Secret")

    def test_extract_failure_diagnostics_android_and_python_markers(self) -> None:
        apksigner_log = "step 1\napksigner: error: invalid keystore\nfooter ok\n"
        diag = package_tui.extract_failure_diagnostics(apksigner_log)
        self.assertTrue(any("apksigner" in line for line in diag))

        keystore_log = "building\nKeystore was tampered with, or password was incorrect\nend\n"
        diag = package_tui.extract_failure_diagnostics(keystore_log)
        self.assertTrue(any("Keystore was tampered with" in line for line in diag))

        py_log = "start\nTraceback (most recent call last):\n  File 'a.py', line 1\n"
        diag = package_tui.extract_failure_diagnostics(py_log)
        self.assertTrue(any("Traceback" in line for line in diag))

        gd_log = "init\nSCRIPT ERROR: Invalid call\nParse Error: Unexpected token\n"
        diag = package_tui.extract_failure_diagnostics(gd_log)
        self.assertTrue(any("SCRIPT ERROR:" in line for line in diag))
        self.assertTrue(any("Parse Error:" in line for line in diag))

    def test_multi_platform_failure_continue_and_fail_fast(self) -> None:
        ver = "9.9.5-test"
        data_root = self.root / "work/Data"
        (data_root / "BasicData").mkdir(parents=True)
        (self.root / "tools/package").mkdir(parents=True)
        (self.root / "tools/package/text_cleanup_map.toml").write_text("", encoding="utf-8")
        (self.root / ".github/workflows").mkdir(parents=True)
        (self.root / ".github/workflows/ios-unsigned.yml").write_text("name: test\n", encoding="utf-8")

        def run_case(*, yes: bool, prompt_continue: bool) -> tuple[int, list[str], list[list[str]]]:
            executed: list[str] = []
            verified: list[list[str]] = []

            def fake_run(cmd: package_tui.Command, _session: str) -> int:
                executed.append(cmd.profile)
                if cmd.profile == "ios-actions-dispatch":
                    return 0
                if cmd.profile == "godot":
                    return 0
                if cmd.profile == "android":
                    return 17
                return 0

            def fake_verify(profiles: list[str], _opts: package_tui.Options, strict: bool = False) -> int:
                verified.append(list(profiles))
                return 0

            opts = package_tui.Options(
                version=ver, data_root=str(data_root), yes=yes, verify=True
            )
            fake_stdin = mock.MagicMock()
            fake_stdin.isatty.return_value = True
            from contextlib import ExitStack

            with ExitStack() as stack:
                for target, attr, kwargs in (
                    (package_tui, "REPO_ROOT", {"new": self.root}),
                    (package_tui, "WORK_OUT", {"new": self.root / "work/out"}),
                    (package_tui, "CONFIG_PATH", {"new": self.root / "work/out/cfg.json"}),
                    (package_tui, "find_bash", {"return_value": "bash"}),
                    (package_tui, "find_godot", {"return_value": "godot"}),
                    (package_tui, "pillow_version", {"return_value": "12.2.0"}),
                    (package_tui, "print_environment", {}),
                    (
                        package_tui,
                        "inspect_github_env",
                        {"return_value": {"repo": "org/repo", "error": "", "auth": ["GITHUB_TOKEN"], "workflow": True}},
                    ),
                    (package_tui, "find_makensis", {"return_value": "makensis"}),
                    (package_tui, "check_nsis_health", {"return_value": (True, "OK")}),
                    (package_tui, "find_jdk", {"return_value": Path("jdk")}),
                    (package_tui, "find_android_ndk", {"return_value": (Path("ndk"), "30")}),
                    (
                        package_tui,
                        "load_android_release_signing",
                        {"return_value": {"path": "ks", "user": "u", "password": "p", "source": "test"}},
                    ),
                    (package_tui, "rust_target_installed", {"return_value": True}),
                    (
                        package_tui,
                        "inspect_export_templates",
                        {"return_value": {"dir": "t", "key": "4.7.2.stable", "windows": True, "android": True, "ios": True}},
                    ),
                    (package_tui, "run_command", {"side_effect": fake_run}),
                    (package_tui, "verify_many", {"side_effect": fake_verify}),
                    (package_tui.sys, "stdin", {"new": fake_stdin}),
                    (package_tui, "prompt_yes", {"return_value": prompt_continue}),
                ):
                    stack.enter_context(mock.patch.object(target, attr, **kwargs))
                stack.enter_context(mock.patch("builtins.input", return_value="y"))
                stack.enter_context(redirect_stdout(io.StringIO()))
                rc = package_tui.run_profile("release", opts)
            return rc, executed, verified

        # Interactive + continue=True: runs ios after android failure, verifies only succeeded profiles, returns non-zero
        rc, executed, verified = run_case(yes=False, prompt_continue=True)
        self.assertEqual(rc, 17)
        self.assertIn("godot", executed)
        self.assertIn("android", executed)
        self.assertIn("ios-actions", executed)
        self.assertEqual(verified, [["godot", "ios"]])

        # Non-interactive --yes: fail-fast on android
        rc, executed, verified = run_case(yes=True, prompt_continue=True)
        self.assertEqual(rc, 17)
        self.assertIn("android", executed)
        self.assertNotIn("ios-actions", executed)
        self.assertEqual(verified, [])

    def test_ios_shell_profile_registered_without_changing_macros(self) -> None:
        self.assertIn("ios-shell", package_tui.PROFILES)
        self.assertIn("ios-shell", package_tui.ALL_PROFILE_CHOICES)
        self.assertTrue(package_tui.PROFILES["ios-shell"].needs_data)
        self.assertFalse(package_tui.PROFILES["ios-shell"].macos_only)
        self.assertEqual(
            package_tui.expand_profile("all"),
            ["cli", "playable", "godot", "android", "ios"],
        )
        self.assertEqual(
            package_tui.expand_profile("release"),
            ["godot", "android", "ios"],
        )
        args = package_tui.parse_args(["--profile", "ios-shell", "--dry-run"])
        self.assertEqual(args.profile, "ios-shell")

    def test_ios_shell_build_commands_fetch_then_inject(self) -> None:
        data = self.root / "Data"
        (data / "BasicData").mkdir(parents=True)
        (data / "media.pak").write_bytes(b"PAK")
        (data / "Save").mkdir()
        (data / "Save" / "System.sav").write_bytes(b"System")
        font = self.root / "font.otf"
        font.write_bytes(b"FONT")

        opts = package_tui.Options(
            version="0.1.4",
            data_root=str(data),
            dry_run=True,
            skip_build=True,
            force=True,
            no_clean_text=True,
            no_rayburst=True,
            ios_ref="release",
            ios_font=str(font),
        )
        with mock.patch.object(package_tui, "find_ios_font", return_value=font):
            commands = package_tui.build_commands("ios-shell", opts, "bash")
        self.assertIsNotNone(commands)
        assert commands is not None
        self.assertEqual(
            [cmd.profile for cmd in commands],
            ["ios-shell-actions", "ios-shell-inject"],
        )
        actions, inject = commands
        self.assertTrue(actions.native_dry_run)
        self.assertTrue(any("ios_actions.py" in a for a in actions.argv))
        self.assertIn("--flavor", actions.argv)
        self.assertIn("ios-shell", actions.argv)
        self.assertIn("--dry-run", actions.argv)
        self.assertIn("--no-rayburst", actions.argv)
        self.assertIn("--ref", actions.argv)
        self.assertNotIn("--template-dir", actions.argv)
        engine_arg = actions.argv[actions.argv.index("--engine-out") + 1]
        self.assertTrue(
            engine_arg.endswith("ImoutoLife-0.1.4-shell-ios-arm64-unsigned.ipa")
        )

        self.assertFalse(inject.native_dry_run)
        self.assertTrue(any("inject-ios-data.sh" in a for a in inject.argv))
        self.assertIn(package_tui.shell_path(engine_arg), inject.argv)
        self.assertIn("--out", inject.argv)
        out_arg = inject.argv[inject.argv.index("--out") + 1]
        self.assertTrue(
            out_arg.endswith(
                "work/out/dist/ios-shell-full/0.1.4/ImoutoLife-0.1.4-shell-ios-arm64-full.ipa"
            )
            or "ios-shell-full" in out_arg.replace("\\", "/")
        )
        for flag in ("--font", "--no-clean-text", "--skip-build", "--force"):
            self.assertIn(flag, inject.argv)

        reuse = package_tui.Options(version="0.1.4", ios_run_id="12345")
        cmds2 = package_tui.build_commands("ios-shell", reuse, "bash")
        assert cmds2 is not None
        self.assertIn("--run-id", cmds2[0].argv)
        self.assertIn("12345", cmds2[0].argv)
        self.assertNotIn("--dry-run", cmds2[0].argv)

    def test_preflight_ios_shell_checks_workflow_and_staged_data(self) -> None:
        data = self.root / "Data"
        (data / "BasicData").mkdir(parents=True)
        (data / "media.pak").write_bytes(b"PAK")
        (data / "Save").mkdir()
        (data / "Save" / "System.sav").write_bytes(b"System")
        (self.root / ".github/workflows").mkdir(parents=True)
        workflow = self.root / ".github/workflows/ios-shell-unsigned.yml"
        workflow.write_text("name: test\n", encoding="utf-8")
        (self.root / "tools/package").mkdir(parents=True)
        (self.root / "tools/package/text_cleanup_map.toml").write_text(
            "", encoding="utf-8"
        )
        opts = package_tui.Options(version="0.1.4", data_root=str(data))
        healthy = {
            "repo": "org/repo",
            "error": "",
            "auth": ["GITHUB_TOKEN"],
            "workflow": True,
        }
        with (
            mock.patch.object(package_tui, "REPO_ROOT", self.root),
            mock.patch.object(package_tui.platform, "system", return_value="Windows"),
            mock.patch.object(package_tui, "find_bash", return_value="bash"),
            mock.patch.object(package_tui, "inspect_github_env", return_value=healthy),
            mock.patch.object(package_tui, "find_ios_font", return_value=Path("font.otf")),
        ):
            errors, warnings = package_tui.preflight(
                ["ios-shell"], opts, for_dry_run=False
            )
            self.assertEqual(errors, [])
            self.assertEqual(warnings, [])

            workflow.unlink()
            errors_missing_wf, _ = package_tui.preflight(
                ["ios-shell"], opts, for_dry_run=False
            )
            self.assertTrue(
                any("ios-shell-unsigned.yml" in e for e in errors_missing_wf),
                msg=errors_missing_wf,
            )

            workflow.write_text("name: test\n", encoding="utf-8")
            (data / "media.pak").unlink()
            errors_no_pak, _ = package_tui.preflight(
                ["ios-shell"], opts, for_dry_run=False
            )
            self.assertTrue(
                any("media.pak" in e for e in errors_no_pak), msg=errors_no_pak
            )

    def test_advanced_menu_key_8_routes_ios_shell_and_keeps_existing_keys(self) -> None:
        out = io.StringIO()
        seen_profiles: list[str] = []

        def fake_interactive(
            profile_name: str, base: package_tui.Options, cfg: dict[str, object]
        ) -> None:
            seen_profiles.append(profile_name)
            return None

        ui = package_tui.UI()
        ui.console = None
        with (
            mock.patch("builtins.input", side_effect=["8", "0"]),
            mock.patch.object(
                package_tui, "interactive_options", side_effect=fake_interactive
            ),
            redirect_stdout(out),
        ):
            package_tui._advanced_menu_loop(
                ui,
                package_tui.Options(version="0.1.5"),
                package_tui.Options(version="0.1.5"),
                {},
            )
        self.assertEqual(seen_profiles, ["ios-shell"])
        rendered = out.getvalue()
        self.assertIn("ios-shell", rendered)
        for key in ("1", "2", "3", "4", "5", "6", "7"):
            self.assertIn(f"{key})", rendered)

    def test_ios_shell_specs_and_verify_wrappers(self) -> None:
        full_ipa = self.root / "ImoutoLife-0.1.4-shell-ios-arm64-full.ipa"
        plist_bytes = plistlib.dumps(
            {
                "CFBundleExecutable": "ImoutoLife",
                "CFBundleIdentifier": "com.inusuku.imoutolife",
                "CFBundleShortVersionString": "0.1.4",
                "CFBundleVersion": "1",
                "CFBundleIconName": "AppIcon",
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
        )
        arm64_macho = struct.pack("<IIIIIIII", 0xFEEDFACF, 0x0100000C, 0, 2, 0, 0, 0, 0)
        with zipfile.ZipFile(full_ipa, "w") as archive:
            archive.writestr("Payload/ImoutoLife.app/Info.plist", plist_bytes)
            archive.writestr("Payload/ImoutoLife.app/Assets.car", b"CAR")
            exe_info = zipfile.ZipInfo("Payload/ImoutoLife.app/ImoutoLife")
            exe_info.create_system = 3
            exe_info.external_attr = (0o100755 & 0xFFFF) << 16
            archive.writestr(exe_info, arm64_macho)
            archive.writestr(
                "Payload/ImoutoLife.app/Data/BasicData/Game.dat", b"game-data"
            )
            archive.writestr(
                "Payload/ImoutoLife.app/Data/Save/System.sav", b"system-sav"
            )
            media_info = zipfile.ZipInfo("Payload/ImoutoLife.app/Data/media.pak")
            media_info.compress_type = zipfile.ZIP_STORED
            archive.writestr(media_info, b"media-pak")
        opts = package_tui.Options(
            version="0.1.4", ios_out=str(full_ipa), verify=True
        )
        package_tui.write_ios_checksums(full_ipa)
        self.assertNotIn(
            b"\r", (full_ipa.parent / "SHA256SUMS.txt").read_bytes()
        )

        specs = package_tui.specs_for_profiles(["ios-shell"], opts)
        kinds = {spec.kind for spec in specs}
        self.assertEqual(kinds, {"zip", "checksums"})
        summary = package_tui.verify_specs(specs, strict=True)
        self.assertEqual(summary.failed, 0)
        self.assertGreaterEqual(summary.hashed, 1)

        with mock.patch.object(package_tui, "print_environment"):
            rc = package_tui.verify_many(["ios-shell"], opts, strict=True)
        self.assertEqual(rc, 0)


if __name__ == "__main__":
    unittest.main()
