#!/usr/bin/env python3
"""Focused unit tests for tools/package_tui.py."""

from __future__ import annotations

import hashlib
import json
import os
import sys
import tempfile
import unittest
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

        opts = package_tui.Options(
            version=ver,
            data_root=str(data_root),
            yes=True,
        )
        recorded: list[package_tui.Command] = []

        def fake_run(cmd: package_tui.Command, _session: str) -> int:
            recorded.append(cmd)
            if cmd.profile == "godot":
                delta_dir = self.root / "work/out/delta" / ver
                (delta_dir / "media-src").mkdir(parents=True, exist_ok=True)
                (delta_dir / "delta-report.json").write_text(
                    json.dumps({"schema": package_tui.DELTA_REPORT_SCHEMA}),
                    encoding="utf-8",
                )
            return 0

        with (
            mock.patch.object(package_tui, "REPO_ROOT", self.root),
            mock.patch.object(package_tui, "WORK_OUT", self.root / "work/out"),
            mock.patch.object(package_tui, "CONFIG_PATH", self.root / "work/out/cfg.json"),
            mock.patch.object(package_tui, "find_bash", return_value="bash"),
            mock.patch.object(package_tui, "find_godot", return_value="godot"),
            mock.patch.object(package_tui, "pillow_version", return_value="12.2.0"),
            mock.patch.object(package_tui, "run_command", side_effect=fake_run),
        ):
            rc = package_tui.run_profile("all", opts)

        self.assertEqual(rc, 0)
        by_profile = {cmd.profile: cmd.argv for cmd in recorded}
        self.assertIn("godot", by_profile)
        self.assertIn("android", by_profile)
        self.assertNotIn("--delta-src", by_profile["godot"])
        self.assertIn("--delta-src", by_profile["android"])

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

        inputs = iter(["1", "", "1", "", "q"])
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


if __name__ == "__main__":
    unittest.main()
