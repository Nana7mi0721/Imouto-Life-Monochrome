#!/usr/bin/env python3
"""Focused unit tests for tools/package_tui.py (pure Rust shell package flows)."""

from __future__ import annotations

import hashlib
import io
import json
import os
import plistlib
import struct
import sys
import tempfile
import types
import unittest
import zipfile
from contextlib import ExitStack, redirect_stdout
from pathlib import Path
from unittest import mock

TOOLS_DIR = Path(__file__).resolve().parent
REPO_ROOT = TOOLS_DIR.parent
sys.path.insert(0, str(TOOLS_DIR))

import package_tui  # noqa: E402


class PackageTuiTests(unittest.TestCase):
    def save_dispatch(self, cmd, run_id=778899):
        def arg(flag):
            return cmd.argv[cmd.argv.index(flag) + 1]

        payload = {"run_id": run_id, "request_id": arg("--request-id"), "version": arg("--version"),
                   "head_sha": arg("--expected-sha"), "build_number": int(arg("--build-number"))}
        path = Path(arg("--run-id-out"))
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(payload), encoding="utf-8")

    def setUp(self) -> None:
        scratch_root = Path(os.environ.get("WOLF_PACKAGE_TEST_ROOT", REPO_ROOT / "work/out"))
        scratch_root.mkdir(parents=True, exist_ok=True)
        self._temporary = tempfile.TemporaryDirectory(
            prefix="test-package-tui-", dir=scratch_root
        )
        self.root = Path(self._temporary.name)

    def tearDown(self) -> None:
        self._temporary.cleanup()

    def test_is_valid_version(self) -> None:
        self.assertTrue(package_tui.is_valid_version("0.1.6"))
        self.assertTrue(package_tui.is_valid_version("0.1.6-rc1"))
        self.assertTrue(package_tui.is_valid_version("1.2.3.4"))
        self.assertFalse(package_tui.is_valid_version(""))
        self.assertFalse(package_tui.is_valid_version("0.1..6"))
        self.assertFalse(package_tui.is_valid_version("../0.1.6"))
        self.assertFalse(package_tui.is_valid_version("0.1.6/test"))

    def test_pure_rust_shell_profiles_and_no_godot_legacy(self) -> None:
        self.assertEqual(
            package_tui.expand_profile("release"),
            ["windows", "android", "ios"],
        )
        self.assertEqual(
            package_tui.expand_profile("all"),
            ["cli", "windows", "android", "ios"],
        )
        self.assertEqual(
            package_tui.expand_profile("release-all"),
            ["windows", "android", "ios", "macos", "linux"],
        )
        for name in ("macos", "linux", "ohos", "harmony", "release-all"):
            self.assertIn(name, package_tui.ALL_PROFILE_CHOICES)
        self.assertEqual(package_tui.expand_profile("harmony"), ["ohos"])
        self.assertIn("ohos", package_tui.PROFILES)
        for legacy in ("godot", "playable", "ios-shell", "windows-all"):
            self.assertNotIn(legacy, package_tui.PROFILES)
            self.assertNotIn(legacy, package_tui.ALL_PROFILE_CHOICES)
        self.assertFalse(hasattr(package_tui, "find_godot"))
        self.assertFalse(hasattr(package_tui, "find_custom_template"))
        self.assertFalse(hasattr(package_tui.env_probe, "find_godot"))
        self.assertFalse(hasattr(package_tui.env_probe, "inspect_export_templates"))
        for name in ("windows", "android", "ios", "ios-inject", "media-stage", "cli"):
            self.assertIn(name, package_tui.PROFILES)

    def test_windows_profile_commands(self) -> None:
        data = self.root / "Data"
        (data / "BasicData").mkdir(parents=True)
        delta_src = self.root / "work/out/delta/shell-0.1.6/media-src"
        opts = package_tui.Options(
            version="0.1.6",
            data_root=str(data),
            skip_build=True,
            dry_run=True,
        )
        with (
            mock.patch.object(package_tui, "find_delta_source", return_value=delta_src),
            mock.patch.object(package_tui, "find_makensis", return_value="makensis.exe"),
            mock.patch.object(package_tui, "check_nsis_health", return_value=(True, "OK")),
        ):
            commands = package_tui.build_commands("windows", opts, "bash")
        assert commands is not None
        self.assertEqual(len(commands), 1)
        cmd = commands[0]
        self.assertEqual(cmd.profile, "windows")
        self.assertTrue(cmd.native_dry_run)
        self.assertTrue(any("package-shell.sh" in a for a in cmd.argv))
        self.assertIn("--pack-media", cmd.argv)
        self.assertIn("--delta-src", cmd.argv)
        self.assertIn("--nsis", cmd.argv)
        self.assertIn("--skip-build", cmd.argv)
        self.assertIn("--dry-run", cmd.argv)

        # When data_root already has media.pak, --pack-media is omitted.
        (data / "media.pak").write_bytes(b"PAK")
        with mock.patch.object(package_tui, "find_makensis", return_value=None):
            commands2 = package_tui.build_commands("windows", opts, "bash")
        assert commands2 is not None
        self.assertNotIn("--pack-media", commands2[0].argv)
        self.assertNotIn("--nsis", commands2[0].argv)

    def test_android_profile_commands_release_only_and_media_reuse(self) -> None:
        data = self.root / "Data"
        (data / "BasicData").mkdir(parents=True)
        pak = self.root / "work/out/android/media.pak"
        pak.parent.mkdir(parents=True)
        pak.write_bytes(b"PAK")
        delta_src = self.root / "work/out/delta/shell-0.1.6/media-src"
        opts = package_tui.Options(
            version="0.1.6",
            data_root=str(data),
            skip_build=True,
            dry_run=True,
        )
        with mock.patch.object(package_tui, "find_reusable_media_pak", return_value=pak):
            cmds = package_tui.build_commands("android", opts, "bash")
        assert cmds is not None
        argv = cmds[0].argv
        self.assertTrue(any("package-shell-android.sh" in a for a in argv))
        self.assertIn("--release", argv)
        self.assertNotIn("--debug", argv)
        self.assertIn("--out-dir", argv)
        self.assertIn("work/out/dist/shell-android/0.1.6", argv)
        self.assertIn("--media-pak", argv)
        self.assertIn(package_tui.shell_path(pak), argv)
        self.assertIn("--skip-build", argv)
        self.assertIn("--dry-run", argv)

        with (
            mock.patch.object(package_tui, "find_reusable_media_pak", return_value=None),
            mock.patch.object(package_tui, "find_delta_source", return_value=delta_src),
        ):
            cmds2 = package_tui.build_commands("android", opts, "bash")
        assert cmds2 is not None
        argv2 = cmds2[0].argv
        self.assertIn("--delta-src", argv2)
        self.assertNotIn("--media-pak", argv2)
        self.assertNotIn("--debug", argv2)

    def test_run_command_android_hooks_release_signing_env(self) -> None:
        captured_env: dict[str, str] = {}

        class FakeProc:
            def __init__(self, argv: list[str], **kwargs: object) -> None:
                captured_env.update(kwargs.get("env", {}))  # type: ignore[arg-type]
                self.stdout = io.StringIO("ok\n")

            def wait(self) -> int:
                return 0

        cmd = package_tui.Command("android", "Android", ["bash", "script.sh"], False)
        signing = {
            "path": str(self.root / "release.keystore"),
            "user": "imoutolife",
            "password": "store-secret",
            "key_password": "key-secret",
            "source": "test",
        }
        with (
            mock.patch.object(package_tui, "LOG_DIR", self.root / "logs"),
            mock.patch.object(package_tui, "find_makensis", return_value=None),
            mock.patch.object(package_tui, "find_android_ndk", return_value=(None, "")),
            mock.patch.object(package_tui, "load_android_release_signing", return_value=signing),
            mock.patch.object(package_tui.subprocess, "Popen", side_effect=FakeProc),
            mock.patch.dict(os.environ, {}, clear=True),
            redirect_stdout(io.StringIO()),
        ):
            rc = package_tui.run_command(cmd, "test-session")
        self.assertEqual(rc, 0)
        self.assertEqual(captured_env["IMOUTO_KEYSTORE_FILE"], signing["path"])
        self.assertEqual(captured_env["IMOUTO_KEY_ALIAS"], "imoutolife")
        self.assertEqual(captured_env["IMOUTO_KEYSTORE_PASSWORD"], "store-secret")
        self.assertEqual(captured_env["IMOUTO_KEY_PASSWORD"], "key-secret")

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
        delta_dir = self.root / "work/out/delta" / f"shell-{ver}"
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
        delta_dir = self.root / "work/out/delta" / f"shell-{ver}"
        (delta_dir / "media-src").mkdir(parents=True)
        report = delta_dir / "delta-report.json"
        report.write_text(
            json.dumps({"schema": package_tui.DELTA_REPORT_SCHEMA, "entries": 1}),
            encoding="utf-8",
        )
        win_pak = (
            self.root
            / "work/out/dist/shell"
            / ver
            / f"ImoutoLife-{ver}-shell-windows-amd64"
            / "Data/media.pak"
        )
        win_pak.parent.mkdir(parents=True)
        win_pak.write_bytes(b"PAK")
        os.utime(win_pak, (1_700_000_000, 1_700_000_000))
        os.utime(report, (1_700_000_500, 1_700_000_500))

        with mock.patch.object(package_tui, "REPO_ROOT", self.root):
            status = package_tui.inspect_media_pak_status(ver)
            self.assertTrue(status["windows_exists"])
            self.assertTrue(status["windows_stale_vs_v2"])
            self.assertFalse(status["android_exists"])

    def test_dynamic_media_reuse_and_auto_verify_in_release_macro(self) -> None:
        ver = "9.9.7-test"
        data_root = self.root / "work/Data"
        (data_root / "BasicData").mkdir(parents=True)
        (self.root / ".github/workflows").mkdir(parents=True)
        (self.root / ".github/workflows/ios-shell-unsigned.yml").write_text(
            "name: test\n", encoding="utf-8"
        )

        opts = package_tui.Options(version=ver, data_root=str(data_root), yes=True)
        recorded: list[package_tui.Command] = []
        verified: list[list[str]] = []

        def fake_run(cmd: package_tui.Command, _session: str) -> int:
            recorded.append(cmd)
            if cmd.profile == "ios-actions-dispatch":
                self.save_dispatch(cmd)
            if cmd.profile == "windows":
                delta_dir = self.root / "work/out/delta" / f"shell-{ver}"
                (delta_dir / "media-src").mkdir(parents=True, exist_ok=True)
                (delta_dir / "delta-report.json").write_text(
                    json.dumps({"schema": package_tui.DELTA_REPORT_SCHEMA}),
                    encoding="utf-8",
                )
                packaged = (
                    self.root
                    / "work/out/dist/shell"
                    / ver
                    / f"ImoutoLife-{ver}-shell-windows-amd64"
                    / "Data"
                )
                (packaged / "BasicData").mkdir(parents=True, exist_ok=True)
                (packaged / "media.pak").write_bytes(b"PAK")
                (packaged / "Save").mkdir(parents=True, exist_ok=True)
                (packaged / "Save/System.sav").write_bytes(b"System")
            if cmd.profile == "ios-inject":
                output = package_tui.expected_ios_output(opts, "ios")
                output.parent.mkdir(parents=True, exist_ok=True)
                output.write_bytes(b"full-ios-ipa")
            return 0

        def fake_verify(profiles: list[str], _opts: package_tui.Options, strict: bool = False) -> int:
            self.assertTrue(strict)
            verified.append(list(profiles))
            return 0

        with (
            mock.patch.object(package_tui, "REPO_ROOT", self.root),
            mock.patch.object(package_tui, "WORK_OUT", self.root / "work/out"),
            mock.patch.object(package_tui, "CONFIG_PATH", self.root / "work/out/cfg.json"),
            mock.patch.object(package_tui, "find_bash", return_value="bash"),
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
            mock.patch.object(package_tui, "check_nsis_health", return_value=(True, "OK")),
            mock.patch.object(package_tui, "find_jdk", return_value=Path("jdk")),
            mock.patch.object(package_tui, "find_android_ndk", return_value=(Path("ndk"), "30")),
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
            mock.patch.object(package_tui, "run_command", side_effect=fake_run),
            mock.patch.object(package_tui.build_manifest, "git_sha", return_value="a" * 40),
            mock.patch.object(package_tui.build_manifest, "Batch") as batch,
            mock.patch.object(package_tui.ios_actions, "verify_receipt") as receipt,
            mock.patch.object(package_tui, "verify_many", side_effect=fake_verify),
            redirect_stdout(io.StringIO()),
        ):
            rc = package_tui.run_profile("release", opts)

        self.assertEqual(rc, 0)
        self.assertEqual(
            [cmd.profile for cmd in recorded],
            [
                "ios-actions-dispatch",
                "windows",
                "android",
                "ios-actions",
                "ios-inject",
            ],
        )
        by_profile = {cmd.profile: cmd.argv for cmd in recorded}
        self.assertEqual([call.args[0] for call in batch.return_value.record.call_args_list],
                         ["windows", "android", "ios"])
        self.assertEqual(receipt.call_args.kwargs["run_id"], "778899")
        self.assertIn("--version-code", by_profile["android"])
        for flag in ("--request-id", "--expected-sha", "--build-number"):
            dispatch = by_profile["ios-actions-dispatch"]
            follow = by_profile["ios-actions"]
            self.assertEqual(dispatch[dispatch.index(flag) + 1], follow[follow.index(flag) + 1])
        self.assertIn("--pack-media", by_profile["windows"])
        self.assertIn("--release", by_profile["android"])
        self.assertNotIn("--debug", by_profile["android"])
        self.assertIn("--media-pak", by_profile["android"])
        self.assertIn(f"work/out/dist/shell-android/{ver}", by_profile["android"])
        self.assertTrue(any("ios_actions.py" in arg for arg in by_profile["ios-actions"]))
        self.assertIn("--run-id", by_profile["ios-actions"])
        self.assertEqual(
            by_profile["ios-actions"][by_profile["ios-actions"].index("--run-id") + 1],
            "778899",
        )
        self.assertTrue(any("ios_inject_data.py" in arg for arg in by_profile["ios-inject"]))
        packaged_data = (
            self.root
            / "work/out/dist/shell"
            / ver
            / f"ImoutoLife-{ver}-shell-windows-amd64"
            / "Data"
        )
        self.assertIn(str(packaged_data), by_profile["ios-inject"])
        sums = self.root / "work/out/dist/shell-ios" / ver / "SHA256SUMS.txt"
        self.assertTrue(sums.is_file())
        self.assertNotIn(b"\r", sums.read_bytes())
        self.assertIn(
            hashlib.sha256(b"full-ios-ipa").hexdigest(),
            sums.read_text(encoding="utf-8"),
        )
        self.assertEqual(verified, [["windows", "android", "ios"]])

    def test_manual_ios_injection_and_verification_share_full_ipa_destination(self):
        engine = self.root / "work/out/ios-actions/unsigned.ipa"
        opts = package_tui.Options(version="0.2.0", data_root="Data", ios_ipa=str(engine))
        with mock.patch.object(package_tui, "REPO_ROOT", self.root):
            command, = package_tui.build_commands("ios-inject", opts, "bash")
            output = Path(command.argv[command.argv.index("--out") + 1])
            self.assertEqual(output, package_tui._candidate_path("ios", opts))
            self.assertEqual(output, self.root / "work/out/dist/shell-ios/0.2.0/ImoutoLife-0.2.0-shell-ios-arm64-full.ipa")
            self.assertNotEqual(output.parent, engine.parent)

    def test_missing_dispatch_record_or_download_receipt_stops_before_injection(self):
        ipa = self.root / "engine.ipa"
        ipa.write_bytes(b"old")
        data = self.root / "Data"
        (data / "BasicData").mkdir(parents=True)
        (data / "media.pak").write_bytes(b"pak")
        opts = package_tui.Options(version="0.2.0", data_root=str(data), yes=True, ios_ipa=str(ipa))
        with (
            mock.patch.object(package_tui, "REPO_ROOT", self.root),
            mock.patch.object(package_tui, "WORK_OUT", self.root / "work/out"),
            mock.patch.object(package_tui, "save_config"),
            mock.patch.object(package_tui, "find_bash", return_value="bash"),
            mock.patch.object(package_tui, "print_environment"),
            mock.patch.object(package_tui, "preflight", return_value=([], [])),
            mock.patch.object(package_tui.build_manifest, "git_sha", return_value="a" * 40),
            mock.patch.object(package_tui.build_manifest, "Batch") as batch,
            mock.patch.object(package_tui, "run_command", return_value=0) as run,
            redirect_stdout(io.StringIO()),
        ):
            self.assertEqual(package_tui.run_profile("release", opts), 2)
            run.assert_called_once()
            self.assertEqual(run.call_args.args[0].profile, "ios-actions-dispatch")
            run.reset_mock()
            self.assertEqual(package_tui.run_profile("ios-inject", opts), 2)
            run.assert_not_called()
            batch.return_value.record.assert_not_called()

    def test_ios_profile_commands_use_actions_then_ios_inject_data(self) -> None:
        data = self.root / "Data"
        (data / "BasicData").mkdir(parents=True)
        (data / "media.pak").write_bytes(b"PAK")
        (data / "Save").mkdir()
        (data / "Save/System.sav").write_bytes(b"System")
        opts = package_tui.Options(
            version="0.1.6",
            data_root=str(data),
            dry_run=True,
            ios_ref="release",
            no_rayburst=True,
        )
        commands = package_tui.build_commands("ios", opts, "bash")
        assert commands is not None
        self.assertEqual([cmd.profile for cmd in commands], ["ios-actions", "ios-inject"])
        actions, inject = commands
        self.assertTrue(actions.native_dry_run)
        self.assertTrue(any("ios_actions.py" in arg for arg in actions.argv))
        self.assertNotIn("--flavor", actions.argv)
        self.assertNotIn("--template-dir", actions.argv)
        self.assertIn("--dry-run", actions.argv)
        self.assertIn("--ref", actions.argv)
        self.assertIn("release", actions.argv)
        self.assertIn("--no-rayburst", actions.argv)
        engine_arg = actions.argv[actions.argv.index("--engine-out") + 1]
        self.assertTrue(
            engine_arg.endswith("ImoutoLife-0.1.6-shell-ios-arm64-unsigned.ipa")
        )

        self.assertFalse(inject.native_dry_run)
        self.assertTrue(any("ios_inject_data.py" in arg for arg in inject.argv))
        self.assertNotIn("--no-rayburst", inject.argv)
        self.assertIn("--out", inject.argv)
        expected_out = str(
            package_tui.REPO_ROOT
            / "work/out/dist/shell-ios/0.1.6/ImoutoLife-0.1.6-shell-ios-arm64-full.ipa"
        )
        self.assertIn(expected_out, inject.argv)

        with_run_id = package_tui.Options(
            version="0.1.6",
            data_root=str(data),
            dry_run=True,
            ios_run_id="12345",
        )
        commands2 = package_tui.build_commands("ios", with_run_id, "bash")
        assert commands2 is not None
        self.assertIn("--run-id", commands2[0].argv)
        self.assertIn("12345", commands2[0].argv)

    def test_rayburst_summary_text_variants(self) -> None:
        self.assertIn("已禁用", package_tui._rayburst_summary_text({"enabled": False}))
        self.assertIn(
            "回退内置 HTTP",
            package_tui._rayburst_summary_text({"enabled": True, "configured": False}),
        )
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
                package_tui.ios_actions, "resolve_rayburst_config", return_value=cfg
            ),
            mock.patch.object(
                package_tui.ios_actions, "inspect_rayburst", return_value=info
            ),
            mock.patch.object(
                package_tui.ios_actions, "save_local_rayburst_config", return_value=saved
            ) as save_mock,
            mock.patch("builtins.input", side_effect=["", ""]),
            mock.patch.object(
                package_tui, "prompt_secret", side_effect=["rpc-secret-val", ""]
            ) as secret_mock,
            redirect_stdout(out),
        ):
            package_tui.configure_rayburst_interactive()
        self.assertEqual(secret_mock.call_count, 2)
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
        engine = actions_dir / "ImoutoLife-0.1.6-shell-ios-arm64-unsigned.ipa"
        with zipfile.ZipFile(engine, "w") as archive:
            archive.writestr("Payload/Test.app/Info.plist", b"plist")
        full = self.root / "dist/shell-ios/0.1.6/full.ipa"
        full.parent.mkdir(parents=True)
        with zipfile.ZipFile(full, "w") as archive:
            archive.writestr("Payload/Test.app/Info.plist", b"plist")
            archive.writestr("Payload/Test.app/Data/BasicData/x", b"data")
        other_engine = full.parent / "other-engine.ipa"
        with zipfile.ZipFile(other_engine, "w") as archive:
            archive.writestr("Payload/Test.app/Info.plist", b"plist")

        with mock.patch.object(package_tui, "WORK_OUT", self.root):
            found = package_tui.discover_ios_engine_ipas("0.1.6")
        names = {path.name for path in found}
        self.assertEqual(names, {engine.name, "other-engine.ipa"})
        self.assertEqual(found[0].name, engine.name)
        self.assertNotIn("full.ipa", names)

    def test_preflight_ios_checks_shell_workflow_and_staged_data(self) -> None:
        data = self.root / "Data"
        (data / "BasicData").mkdir(parents=True)
        (data / "media.pak").write_bytes(b"PAK")
        (data / "Save").mkdir()
        (data / "Save/System.sav").write_bytes(b"System")
        (self.root / ".github/workflows").mkdir(parents=True)
        workflow = self.root / ".github/workflows/ios-shell-unsigned.yml"
        workflow.write_text("name: test\n", encoding="utf-8")
        opts = package_tui.Options(version="0.1.6", data_root=str(data))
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

            workflow.unlink()
            errors_missing_wf, _ = package_tui.preflight(["ios"], opts, for_dry_run=False)
            self.assertTrue(any("ios-shell-unsigned.yml" in e for e in errors_missing_wf))

            workflow.write_text("name: test\n", encoding="utf-8")
            (data / "media.pak").unlink()
            errors_no_pak, _ = package_tui.preflight(["ios"], opts, for_dry_run=False)
            self.assertTrue(any("media.pak" in e for e in errors_no_pak))

        broken = {"repo": "", "error": "no remote", "auth": [], "workflow": False}
        with (
            mock.patch.object(package_tui, "REPO_ROOT", self.root),
            mock.patch.object(package_tui, "find_bash", return_value="bash"),
            mock.patch.object(package_tui, "inspect_github_env", return_value=broken),
            mock.patch.object(package_tui, "find_ios_font", return_value=Path("font.otf")),
        ):
            errors, _ = package_tui.preflight(["ios"], opts, for_dry_run=False)
        self.assertTrue(any("GitHub" in message for message in errors))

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
                "Copying...",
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
            os.environ.pop("IMOUTO_KEYSTORE_FILE", None)
            self.assertEqual(package_tui.find_android_release_keystore(), auto)

        explicit = self.root / "explicit.jks"
        explicit.write_bytes(b"keystore")
        with (
            mock.patch.object(package_tui, "WORK_OUT", self.root),
            mock.patch.dict(os.environ, {"IMOUTO_KEYSTORE_FILE": str(explicit)}),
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
                "IMOUTO_KEYSTORE_FILE",
                "IMOUTO_KEY_ALIAS",
                "IMOUTO_KEYSTORE_PASSWORD",
                "IMOUTO_KEY_PASSWORD",
            ):
                os.environ.pop(key, None)
            loaded = package_tui.load_android_release_signing()
            assert loaded is not None
            self.assertEqual(loaded["path"], str(ks))
            self.assertEqual(loaded["user"], "imoutolife")
            self.assertEqual(loaded["password"], "file-secret")
            self.assertEqual(loaded["key_password"], "file-secret")

        explicit = self.root / "explicit.jks"
        explicit.write_bytes(b"keystore")
        with (
            mock.patch.object(package_tui, "WORK_OUT", self.root),
            mock.patch.dict(
                os.environ,
                {
                    "IMOUTO_KEYSTORE_FILE": str(explicit),
                    "IMOUTO_KEY_ALIAS": "env-alias",
                    "IMOUTO_KEYSTORE_PASSWORD": "env-secret",
                    "IMOUTO_KEY_PASSWORD": "env-key-secret",
                },
            ),
        ):
            loaded = package_tui.load_android_release_signing()
            assert loaded is not None
            self.assertEqual(loaded["path"], str(explicit))
            self.assertEqual(loaded["user"], "env-alias")
            self.assertEqual(loaded["password"], "env-secret")
            self.assertEqual(loaded["key_password"], "env-key-secret")

    def test_media_stage_command_uses_verify_only_when_v2_ready(self) -> None:
        ver = "9.9.6-test"
        delta_dir = self.root / "work/out/delta" / f"shell-{ver}"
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

    def test_verify_checksums_and_shell_archive_specs(self) -> None:
        with mock.patch.object(package_tui, "REPO_ROOT", self.root):
            win_specs = package_tui.archive_specs("windows", "0.1.6")
            win_names = {spec.path.name for spec in win_specs}
            self.assertIn("Imouto Life.exe", win_names)
            self.assertIn("ImoutoLife-0.1.6-shell-windows-amd64.zip", win_names)
            self.assertIn("SHA256SUMS.txt", win_names)
            self.assertNotIn("wolf_gdext.dll", win_names)

            and_specs = package_tui.archive_specs("android", "0.1.6")
            and_names = {spec.path.name for spec in and_specs}
            self.assertEqual(
                and_names,
                {"ImoutoLife-0.1.6-shell-android-arm64.apk", "SHA256SUMS.txt"},
            )

            ios_specs = package_tui.archive_specs("ios", "0.1.6")
            ios_names = {spec.path.name for spec in ios_specs}
            self.assertEqual(
                ios_names,
                {"ImoutoLife-0.1.6-shell-ios-arm64-full.ipa", "SHA256SUMS.txt"},
            )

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
                    version="0.1.6", data_root="work/Data", skip_build=True
                )
            )
            loaded = package_tui.load_config()
            self.assertEqual(loaded["version"], "0.1.6")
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
            mock.patch.object(package_tui.time, "monotonic", side_effect=[0.0, 6.0]),
        ):
            with self.assertRaises(SystemExit):
                package_tui.save_config(
                    package_tui.Options(
                        version="0.1.6", data_root="work/Data", skip_build=True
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

        inputs = iter(["5", "1", "", "1", "", "0", "0"])
        with (
            mock.patch.object(package_tui, "CONFIG_PATH", cfg_path),
            mock.patch.object(
                package_tui,
                "collect_environment",
                return_value={
                    "git": {"branch": "m", "commit": "1", "dirty": 0},
                    "pillow": "12",
                    "bash": "bash",
                    "makensis": "makensis",
                    "nsis_ok": True,
                    "nsis_detail": "OK",
                    "jdk": "jdk",
                    "ndk_dir": "ndk",
                    "ndk_rev": "30",
                    "android_sdk": "sdk",
                    "rust_android_target": True,
                    "android_release_keystore": None,
                    "android_release_signing": None,
                    "github": {
                        "repo": "org/repo",
                        "error": "",
                        "auth": ["GITHUB_TOKEN"],
                        "workflow": True,
                    },
                    "rayburst": {"enabled": True, "reachable": False},
                    "ios_font": None,
                    "data_path": self.root,
                    "data_ok": True,
                    "retail_save_ok": True,
                    "delta": {"state": "missing"},
                    "media_raw": None,
                    "media_pack": None,
                    "pak": {
                        "windows_exists": False,
                        "android_exists": False,
                        "windows_stale_vs_v2": False,
                        "android_stale_vs_v2": False,
                    },
                    "ios_ipas": [],
                },
            ),
            mock.patch.object(package_tui, "print_menu"),
            mock.patch.object(
                package_tui, "interactive_options", side_effect=fake_interactive_options
            ),
            mock.patch.object(package_tui, "run_profile", return_value=0),
            mock.patch("builtins.input", side_effect=lambda _p="": next(inputs)),
        ):
            rc = package_tui.interactive_loop(package_tui.Options(version="0.1.6"))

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
            "makensis": "makensis",
            "nsis_ok": True,
            "nsis_detail": "OK",
            "jdk": "jdk",
            "ndk_dir": "ndk",
            "ndk_rev": "30",
            "android_sdk": "sdk",
            "rust_android_target": True,
            "android_release_keystore": "ks",
            "android_release_signing": {"path": "ks", "user": "u", "password": "p"},
            "github": {
                "repo": "org/repo",
                "error": "",
                "auth": ["GITHUB_TOKEN"],
                "workflow": True,
            },
            "rayburst": {"enabled": True, "reachable": True},
            "ios_font": "font.otf",
            "data_path": self.root,
            "data_ok": True,
            "retail_save_ok": True,
            "delta": {"state": "v2"},
            "media_raw": None,
            "media_pack": None,
            "pak": {
                "windows_exists": True,
                "windows_bytes": 1024,
                "windows_stale_vs_v2": False,
                "android_exists": False,
                "android_bytes": 0,
                "android_stale_vs_v2": False,
            },
            "ios_ipas": [],
        }
        buf = io.StringIO()
        ui = package_tui.UI()
        ui.console = None
        with redirect_stdout(buf):
            package_tui.render_dashboard(ui, package_tui.Options(version="0.1.6"), env_stub)
        rendered = buf.getvalue()
        for label in ("Windows", "Android", "iOS", "HarmonyOS", "Linux", "macOS"):
            self.assertIn(label, rendered)
        self.assertNotIn("Godot", rendered)

        inputs = iter(["", "", "0"])
        with (
            mock.patch.object(package_tui, "CONFIG_PATH", cfg_path),
            mock.patch.object(package_tui, "collect_environment", return_value=env_stub),
            mock.patch.object(package_tui, "print_menu"),
            mock.patch.object(package_tui, "run_profile", side_effect=fake_run_profile),
            mock.patch("builtins.input", side_effect=lambda _p="": next(inputs)),
        ):
            rc = package_tui.interactive_loop(package_tui.Options(version="0.1.6"))
        self.assertEqual(rc, 0)
        self.assertEqual(seen, [("release-six", True, True)])

    def test_read_masked_secret_win32_behaviors(self) -> None:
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

        value, shown = run_sequence(
            ["a", "b", "\x08", "c", "\x00", "H", "\xe0", "P", "\x07", "d", "\r"]
        )
        self.assertEqual(value, "acd")
        self.assertEqual(shown, "Secret: **\b \b**\n")

        value, _ = run_sequence(["x", "y", "\x1a"])
        self.assertEqual(value, "")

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
        self.assertTrue(
            any("apksigner" in line for line in package_tui.extract_failure_diagnostics(apksigner_log))
        )
        keystore_log = "building\nKeystore was tampered with, or password was incorrect\nend\n"
        self.assertTrue(
            any(
                "Keystore was tampered with" in line
                for line in package_tui.extract_failure_diagnostics(keystore_log)
            )
        )
        py_log = "start\nTraceback (most recent call last):\n  File 'a.py', line 1\n"
        self.assertTrue(
            any("Traceback" in line for line in package_tui.extract_failure_diagnostics(py_log))
        )

    def test_multi_platform_failure_continue_and_fail_fast(self) -> None:
        ver = "9.9.5-test"
        data_root = self.root / "work/Data"
        (data_root / "BasicData").mkdir(parents=True)
        (self.root / ".github/workflows").mkdir(parents=True)
        (self.root / ".github/workflows/ios-shell-unsigned.yml").write_text(
            "name: test\n", encoding="utf-8"
        )

        def run_case(*, yes: bool, prompt_continue: bool) -> tuple[int, list[str], list[list[str]]]:
            executed: list[str] = []
            verified: list[list[str]] = []

            def fake_run(cmd: package_tui.Command, _session: str) -> int:
                executed.append(cmd.profile)
                if cmd.profile == "ios-actions-dispatch":
                    self.save_dispatch(cmd)
                if cmd.profile == "ios-inject":
                    path = Path(cmd.argv[cmd.argv.index("--out") + 1])
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.write_bytes(b"full")
                if cmd.profile == "android":
                    return 17
                return 0

            def fake_verify(profiles: list[str], _opts: package_tui.Options, strict: bool = False) -> int:
                verified.append(list(profiles))
                return 0

            opts = package_tui.Options(
                version=ver, data_root=str(data_root), yes=yes, verify=True, force=True
            )
            fake_stdin = mock.MagicMock()
            fake_stdin.isatty.return_value = True

            with ExitStack() as stack:
                for target, attr, kwargs in (
                    (package_tui, "REPO_ROOT", {"new": self.root}),
                    (package_tui, "WORK_OUT", {"new": self.root / "work/out"}),
                    (package_tui, "CONFIG_PATH", {"new": self.root / "work/out/cfg.json"}),
                    (package_tui, "find_bash", {"return_value": "bash"}),
                    (package_tui, "pillow_version", {"return_value": "12.2.0"}),
                    (package_tui, "print_environment", {}),
                    (
                        package_tui,
                        "inspect_github_env",
                        {
                            "return_value": {
                                "repo": "org/repo",
                                "error": "",
                                "auth": ["GITHUB_TOKEN"],
                                "workflow": True,
                            }
                        },
                    ),
                    (package_tui, "find_makensis", {"return_value": "makensis"}),
                    (package_tui, "check_nsis_health", {"return_value": (True, "OK")}),
                    (package_tui, "find_jdk", {"return_value": Path("jdk")}),
                    (package_tui, "find_android_ndk", {"return_value": (Path("ndk"), "30")}),
                    (
                        package_tui,
                        "load_android_release_signing",
                        {
                            "return_value": {
                                "path": "ks",
                                "user": "u",
                                "password": "p",
                                "source": "test",
                            }
                        },
                    ),
                    (package_tui, "rust_target_installed", {"return_value": True}),
                    (package_tui, "run_command", {"side_effect": fake_run}),
                    (package_tui.build_manifest, "git_sha", {"return_value": "a" * 40}),
                    (package_tui.build_manifest, "Batch", {}),
                    (package_tui.ios_actions, "verify_receipt", {}),
                    (package_tui, "verify_many", {"side_effect": fake_verify}),
                    (package_tui.sys, "stdin", {"new": fake_stdin}),
                    (package_tui, "prompt_yes", {"return_value": prompt_continue}),
                ):
                    stack.enter_context(mock.patch.object(target, attr, **kwargs))
                stack.enter_context(mock.patch("builtins.input", return_value="y"))
                stack.enter_context(redirect_stdout(io.StringIO()))
                rc = package_tui.run_profile("release", opts)
            return rc, executed, verified

        rc, executed, verified = run_case(yes=False, prompt_continue=True)
        self.assertEqual(rc, 17)
        self.assertIn("windows", executed)
        self.assertIn("android", executed)
        self.assertIn("ios-actions", executed)
        self.assertEqual(verified, [["windows", "ios"]])

        rc, executed, verified = run_case(yes=True, prompt_continue=True)
        self.assertEqual(rc, 17)
        self.assertIn("android", executed)
        self.assertNotIn("ios-actions", executed)
        self.assertEqual(verified, [])

    def test_advanced_menu_routes_pure_rust_shell_profiles(self) -> None:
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
            mock.patch("builtins.input", side_effect=["1", "2", "3", "4", "5", "0"]),
            mock.patch.object(
                package_tui, "interactive_options", side_effect=fake_interactive
            ),
            redirect_stdout(out),
        ):
            package_tui._advanced_menu_loop(
                ui,
                package_tui.Options(version="0.1.6"),
                package_tui.Options(version="0.1.6"),
                {},
            )
        self.assertEqual(seen_profiles, ["windows", "android", "ios", "ios-inject", "cli"])
        rendered = out.getvalue()
        self.assertNotIn("godot", rendered.lower())
        self.assertNotIn("ios-shell", rendered.lower())

    def test_advanced_menu_routes_native_and_five_platform_profiles(self) -> None:
        opts = package_tui.Options(version="0.2.0", dry_run=True)
        ui = package_tui.UI()
        ui.console = None
        output = io.StringIO()
        with (
            mock.patch("builtins.input", side_effect=["6", "7", "8", "0"]),
            mock.patch.object(package_tui, "interactive_options", return_value=None) as choose,
            redirect_stdout(output),
        ):
            package_tui._advanced_menu_loop(ui, opts, opts, {})
        self.assertEqual([call.args[0] for call in choose.call_args_list], ["macos", "linux", "release-all"])
        for label in ("macos", "linux", "release-all"):
            self.assertIn(label, output.getvalue())

    def test_ohos_profile_commands_menu_and_audit_wiring(self) -> None:
        data = self.root / "Data"
        (data / "BasicData").mkdir(parents=True)
        pak = self.root / "work/out/android/media.pak"
        pak.parent.mkdir(parents=True)
        pak.write_bytes(b"PAK")
        opts = package_tui.Options(
            version="0.2.0",
            data_root=str(data),
            dry_run=True,
        )
        with mock.patch.object(package_tui, "find_reusable_media_pak", return_value=pak):
            cmds = package_tui.build_commands("ohos", opts, "bash")
        assert cmds is not None
        self.assertEqual(len(cmds), 1)
        cmd = cmds[0]
        self.assertEqual(cmd.profile, "ohos")
        self.assertTrue(cmd.native_dry_run)
        self.assertTrue(any("build-shell-ohos.sh" in a for a in cmd.argv))
        self.assertIn("--build-unsigned-hap", cmd.argv)
        self.assertIn("--profile", cmd.argv)
        self.assertEqual(cmd.argv[cmd.argv.index("--profile") + 1], "release-dist")
        self.assertIn("--game-data", cmd.argv)
        self.assertIn("--media-pak", cmd.argv)
        self.assertIn("--dry-run", cmd.argv)

        ui = package_tui.UI()
        ui.console = None
        output = io.StringIO()
        with (
            mock.patch("builtins.input", side_effect=["h", "0"]),
            mock.patch.object(package_tui, "interactive_options", return_value=None) as choose,
            redirect_stdout(output),
        ):
            package_tui._advanced_menu_loop(ui, opts, opts, {})
        self.assertEqual([call.args[0] for call in choose.call_args_list], ["ohos"])
        self.assertIn("ohos", output.getvalue())

        fake_root = self.root / "ohos-audit-root"
        (fake_root / "tools").mkdir(parents=True)
        (fake_root / "tools/release_audit.py").write_text("", encoding="utf-8")
        ohos_dir = fake_root / "work/out/dist/shell-ohos/0.2.0"
        ohos_dir.mkdir(parents=True)
        calls: list[list[str]] = []

        def fake_audit(argv: list[str], **_: object) -> types.SimpleNamespace:
            calls.append(list(argv))
            return types.SimpleNamespace(returncode=0, stdout="RELEASE_AUDIT_OK\n")

        with (
            mock.patch.object(package_tui, "REPO_ROOT", fake_root),
            mock.patch.object(package_tui.artifact_verify.subprocess, "run", side_effect=fake_audit),
            redirect_stdout(io.StringIO()),
        ):
            failures = package_tui.run_release_audit_for_profiles(
                ["ohos"],
                package_tui.Options(version="0.2.0"),
                strict=True,
            )
        self.assertEqual(failures, 0)
        self.assertEqual(len(calls), 1)
        self.assertEqual(calls[0][calls[0].index("--platform") + 1], "ohos-shell")

    def test_dry_run_survives_main_menu_enter(self) -> None:
        opts = package_tui.Options(version="0.2.0", dry_run=True)
        with (
            mock.patch("builtins.input", side_effect=["", "", "0"]),
            mock.patch.object(package_tui, "collect_environment"),
            mock.patch.object(package_tui, "load_config", return_value={}),
            mock.patch.object(package_tui, "print_menu"),
            mock.patch.object(package_tui, "save_config") as save,
            mock.patch.object(package_tui, "run_profile", return_value=0) as run,
            redirect_stdout(io.StringIO()),
        ):
            self.assertEqual(package_tui.interactive_loop(opts), 0)
        self.assertEqual(run.call_args.args[0], "release-six")
        self.assertTrue(run.call_args.args[1].dry_run)
        save.assert_not_called()

    def test_ios_verify_wrappers_and_release_audit_args(self) -> None:
        full_ipa = self.root / "ImoutoLife-0.1.6-shell-ios-arm64-full.ipa"
        plist_bytes = plistlib.dumps(
            {
                "CFBundleExecutable": "ImoutoLife",
                "CFBundleIdentifier": "com.inusuku.imoutolife",
                "CFBundleShortVersionString": "0.1.6",
                "CFBundleVersion": "106",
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
            archive.writestr("Payload/ImoutoLife.app/Data/BasicData/Game.dat", b"game-data")
            archive.writestr("Payload/ImoutoLife.app/Data/Save/System.sav", b"system-sav")
            media_info = zipfile.ZipInfo("Payload/ImoutoLife.app/Data/media.pak")
            media_info.compress_type = zipfile.ZIP_STORED
            archive.writestr(media_info, b"media-pak")
        opts = package_tui.Options(version="0.1.6", ios_out=str(full_ipa), verify=True)
        package_tui.write_ios_checksums(full_ipa)
        self.assertNotIn(b"\r", (full_ipa.parent / "SHA256SUMS.txt").read_bytes())

        specs = package_tui.specs_for_profiles(["ios"], opts)
        self.assertEqual({spec.kind for spec in specs}, {"zip", "checksums"})
        summary = package_tui.verify_specs(specs, strict=True)
        self.assertEqual(summary.failed, 0)
        self.assertGreaterEqual(summary.hashed, 1)

        with mock.patch.object(package_tui, "print_environment"), mock.patch.object(
            package_tui.build_manifest, "verify", return_value=1
        ) as verify:
            rc = package_tui.verify_many(["ios"], opts, strict=True)
            self.assertEqual(verify.call_args.args[2], {"ios": full_ipa})
            verify.side_effect = package_tui.build_manifest.ManifestError("old IPA")
            self.assertEqual(package_tui.verify_many(["ios"], opts, strict=True), 1)
        self.assertEqual(rc, 0)

        # Verify release_audit platform mapping for windows/android/ios.
        fake_root = self.root / "audit-root"
        (fake_root / "tools").mkdir(parents=True)
        (fake_root / "tools/release_audit.py").write_text("", encoding="utf-8")
        win_dir = fake_root / "work/out/dist/shell/0.1.6"
        and_dir = fake_root / "work/out/dist/shell-android/0.1.6"
        ios_dir = fake_root / "work/out/dist/shell-ios/0.1.6"
        for d in (win_dir, and_dir, ios_dir):
            d.mkdir(parents=True)
        ios_ipa = ios_dir / "ImoutoLife-0.1.6-shell-ios-arm64-full.ipa"
        ios_ipa.write_bytes(b"ipa")
        (ios_dir / "SHA256SUMS.txt").write_text("", encoding="utf-8")

        calls: list[list[str]] = []

        def fake_audit(argv: list[str], **_: object) -> types.SimpleNamespace:
            calls.append(list(argv))
            return types.SimpleNamespace(returncode=0, stdout="RELEASE_AUDIT_OK\n")

        with (
            mock.patch.object(package_tui, "REPO_ROOT", fake_root),
            mock.patch.object(package_tui.artifact_verify.subprocess, "run", side_effect=fake_audit),
            redirect_stdout(io.StringIO()),
        ):
            failures = package_tui.run_release_audit_for_profiles(
                ["windows", "android", "ios"],
                package_tui.Options(version="0.1.6"),
                strict=True,
            )
        self.assertEqual(failures, 0)
        self.assertEqual(len(calls), 3)
        platforms = [c[c.index("--platform") + 1] for c in calls]
        self.assertEqual(platforms, ["windows-archive", "android-shell", "ios"])
        self.assertIn(str(ios_ipa), calls[2])

    def test_cancel_returns_cancelled_and_menus_skip_saving(self) -> None:
        opts = package_tui.Options(version="0.2.0", data_root=str(self.root), yes=False)
        fake_stdin = mock.MagicMock()
        fake_stdin.isatty.return_value = True
        cmd = package_tui.Command("windows", "Windows", ["bash", "package-shell.sh"], False)
        with (
            mock.patch.object(package_tui, "find_bash", return_value="bash"),
            mock.patch.object(package_tui, "print_environment"),
            mock.patch.object(package_tui, "_print_candidate_plan"),
            mock.patch.object(package_tui, "build_commands", return_value=[cmd]),
            mock.patch.object(package_tui, "preflight", return_value=([], [])),
            mock.patch.object(package_tui, "find_reusable_media_pak", return_value=None),
            mock.patch.object(package_tui, "save_config") as save,
            mock.patch.object(package_tui.sys, "stdin", fake_stdin),
            mock.patch("builtins.input", return_value="n"),
            redirect_stdout(io.StringIO()),
        ):
            rc = package_tui._run_profile("windows", opts)
        self.assertEqual(rc, package_tui.CANCELLED)
        save.assert_not_called()

        with (
            mock.patch.object(package_tui, "collect_environment", return_value={}),
            mock.patch.object(package_tui, "load_config", return_value={}),
            mock.patch.object(package_tui, "print_menu"),
            mock.patch.object(package_tui, "run_profile", return_value=package_tui.CANCELLED),
            mock.patch.object(package_tui, "save_config") as save,
            mock.patch("builtins.input", side_effect=["", "", "0"]),
            redirect_stdout(io.StringIO()),
        ):
            rc = package_tui.interactive_loop(package_tui.Options(version="0.2.0"))
        self.assertEqual(rc, 0)
        save.assert_not_called()

    def test_preflight_blocks_existing_outputs_and_player_saves(self) -> None:
        data = self.root / "Data"
        (data / "BasicData").mkdir(parents=True)
        work = self.root / "work/out"
        win_base = work / "dist/shell/0.2.0"
        stage = win_base / "ImoutoLife-0.2.0-shell-windows-amd64"
        (stage / "Data/Save").mkdir(parents=True)
        (stage / "Data/Save/System.sav").write_bytes(b"retail")
        (win_base / "ImoutoLife-0.2.0-shell-windows-amd64.zip").write_bytes(b"PK")
        and_dir = work / "dist/shell-android/0.2.0"
        and_dir.mkdir(parents=True)
        (and_dir / "ImoutoLife-0.2.0-shell-android-arm64.apk").write_bytes(b"PK")
        opts = package_tui.Options(version="0.2.0", data_root=str(data))
        with (
            mock.patch.object(package_tui, "REPO_ROOT", self.root),
            mock.patch.object(package_tui, "WORK_OUT", work),
            mock.patch.object(package_tui, "find_bash", return_value="bash"),
            mock.patch.object(package_tui, "pillow_version", return_value="12"),
            mock.patch.object(package_tui, "find_makensis", return_value=None),
            mock.patch.object(package_tui, "inspect_delta_status", return_value={"state": "missing"}),
            mock.patch.object(package_tui, "find_jdk", return_value=Path("jdk")),
            mock.patch.object(package_tui, "find_android_ndk", return_value=(None, "")),
            mock.patch.object(package_tui, "find_android_sdk", return_value=Path("sdk")),
            mock.patch.object(package_tui, "rust_target_installed", return_value=True),
            mock.patch.object(package_tui, "load_android_release_signing", return_value={"path": "ks"}),
            redirect_stdout(io.StringIO()),
        ):
            errors, _ = package_tui.preflight(["windows", "android"], opts, for_dry_run=False)
        self.assertTrue(any("Windows 输出已存在" in e for e in errors), errors)
        self.assertTrue(any("Android 输出已存在" in e for e in errors), errors)

        (stage / "Data/Save/SaveData01.sav").write_bytes(b"player")
        with (
            mock.patch.object(package_tui, "REPO_ROOT", self.root),
            mock.patch.object(package_tui, "WORK_OUT", work),
            mock.patch.object(package_tui, "find_bash", return_value="bash"),
            mock.patch.object(package_tui, "pillow_version", return_value="12"),
            mock.patch.object(package_tui, "find_makensis", return_value=None),
            mock.patch.object(package_tui, "inspect_delta_status", return_value={"state": "missing"}),
            redirect_stdout(io.StringIO()),
        ):
            errors, _ = package_tui.preflight(
                ["windows"],
                package_tui.Options(version="0.2.0", data_root=str(data), force=True),
                for_dry_run=False,
            )
        self.assertTrue(any("玩家存档" in e for e in errors), errors)


if __name__ == "__main__":
    unittest.main()
