"""Exercise release-four through the CLI with synthetic local artifacts."""

from __future__ import annotations

import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from contextlib import ExitStack, redirect_stdout
from unittest import mock

TOOLS = Path(__file__).resolve().parent
sys.path.insert(0, str(TOOLS))
import package_tui as tui  # noqa: E402


VERSION = "0.2.0"
SHA = "a" * 40
THREE = ["windows", "android", "ios"]
FOUR = [*THREE, "linux"]
AUDITS = ["windows-archive", "android-shell", "ios", "linux-shell"]


def arg(argv, flag):
    return argv[argv.index(flag) + 1]


class ReleaseFourTests(unittest.TestCase):
    def setUp(self):
        stack = ExitStack()
        self.addCleanup(stack.close)
        base = Path(os.environ.get("WOLF_PACKAGE_TEST_ROOT", TOOLS.parent / "work/out"))
        base.mkdir(parents=True, exist_ok=True)
        self.root = Path(stack.enter_context(tempfile.TemporaryDirectory(dir=base))).resolve()
        self.work = self.root / "work/out"
        self.dist = self.root / "dist"
        self.data = self.root / "Data"
        (self.data / "BasicData").mkdir(parents=True)
        self.binary = self.root / "wolf-shell"
        self.runtime = self.root / "runtime"
        seed = self.root / "synthetic-seed"
        for path in (self.binary, self.runtime, seed, self.root / "build.json",
                     self.root / "tools/release_audit.py",
                     self.root / ".github/workflows/ios-shell-unsigned.yml"):
            path.parent.mkdir(parents=True, exist_ok=True)
            path.touch()
        self.out = stack.enter_context(redirect_stdout(io.StringIO()))
        stack.enter_context(mock.patch.object(os, "environ", {"IMOUTO_SYSTEM_SAVE": str(seed)}))
        stack.enter_context(mock.patch.multiple(
            tui, REPO_ROOT=self.root, WORK_OUT=self.work, LOG_DIR=self.work / "logs",
            CONFIG_PATH=self.work / "settings.json",
        ))

        def patch(obj, name, **kwargs):
            return stack.enter_context(mock.patch.object(obj, name, **kwargs))

        self.system = patch(tui.platform, "system", return_value="Windows")
        self.sha = patch(tui.build_manifest, "git_sha", return_value=SHA)
        patch(tui.shutil, "which", return_value="tool")
        patch(tui, "find_bash", return_value="bash")
        patch(tui, "find_android_ndk", return_value=(None, ""))
        self.nsis = patch(tui, "find_makensis", return_value="makensis")
        patch(tui, "check_nsis_health", return_value=(True, "OK"))
        for name in ("find_jdk", "find_android_sdk"):
            patch(tui, name, return_value=None)
        patch(tui, "rust_target_installed", return_value=True)
        patch(tui, "pillow_version", return_value="12")
        self.github = patch(tui, "inspect_github_env", return_value={"repo": "org/repo", "auth": ["test"]})
        self.signing = patch(tui, "load_android_release_signing", return_value={"user": "test"})
        patch(tui.ios_actions, "verify_receipt", return_value={})
        self.batch = patch(tui.build_manifest, "Batch")
        self.batch.return_value.path = self.work / "manifest.json"
        self.manifest = patch(tui.build_manifest, "verify", return_value=3)
        self.command = patch(tui, "run_command", side_effect=AssertionError("unexpected build or dispatch"))
        patch(subprocess, "Popen", side_effect=AssertionError("unexpected subprocess"))
        self.audit = patch(subprocess, "run", return_value=subprocess.CompletedProcess([], 0, "OK"))
        patch(tui.artifact_verify, "check_low_integrity", return_value=False)

    def cli(self, *flags):
        return tui.main(["--profile", "release-four", "--version", VERSION, "--data-root", str(self.data),
                         "--linux-runtime-file", str(self.runtime), "--linux-binary", str(self.binary), *flags])

    def stage(self, name):
        headers = {"appimage": b"\x7fELF", "tar.gz": b"\x1f\x8b", "receipt": b"{}",
                   "pe": b"MZ", "zip": b"PK", "any": b"fixture"}
        specs = tui.specs_for_profiles([name], tui.Options(version=VERSION))
        sums = next(spec.path for spec in specs if spec.kind == "checksums")
        rows = []
        for spec in specs:
            self.assertTrue(spec.path.resolve().is_relative_to(self.dist))
            if spec.kind == "checksums":
                continue
            body = headers[spec.kind]
            spec.path.parent.mkdir(parents=True, exist_ok=True)
            spec.path.write_bytes(body)
            relative = spec.path.relative_to(sums.parent).as_posix()
            rows.append(f"{hashlib.sha256(body).hexdigest()}  {relative}\n")
        sums.write_text("".join(rows), encoding="utf-8")
        return sums.parent

    def audited(self):
        return [arg(call.args[0], "--platform") for call in self.audit.call_args_list]

    def assert_no_build(self):
        self.command.assert_not_called()
        self.batch.assert_not_called()
        self.assertFalse(tui.CONFIG_PATH.exists())

    def test_release_macros_keep_their_distinct_platform_order(self):
        self.assertEqual(tui.expand_profile("release"), THREE)
        self.assertEqual(tui.expand_profile("release-all"), [*THREE, "macos", "linux"])
        self.assertEqual(tui.expand_profile("release-four"), FOUR)

    def test_dry_run_reports_missing_linux_reuse_without_dispatch_or_audit(self):
        self.runtime.unlink()
        self.assertEqual(self.cli("--dry-run", "--yes"), 0)
        preview = self.out.getvalue()
        for name in THREE:
            self.assertRegex(preview, rf"\[{name}\].*拟构建")
        for suffix in (".AppImage", ".tar.gz"):
            self.assertTrue(any("[linux]" in line and "拟复用" in line and "缺失" in line
                                and suffix in line for line in preview.splitlines()), preview)
        self.assertIn("--linux-runtime-file", preview)
        for text in ("[macos]", ".dmg", "package-shell-linux.sh", "build-shell-linux.sh"):
            self.assertNotIn(text, preview)
        self.assertFalse(self.work.exists())
        self.runtime.touch()
        self.stage("linux")
        self.assertEqual(self.cli("--dry-run", "--yes"), 0)
        self.assert_no_build()
        self.audit.assert_not_called()
        self.github.assert_not_called()
        self.signing.assert_not_called()

    def test_wrong_commit_cannot_supply_missing_linux_package(self):
        self.stage("linux")
        wrong_sha = "b" * 40
        self.sha.return_value = wrong_sha
        self.audit.side_effect = lambda argv, **kw: subprocess.CompletedProcess(
            argv,
            int(arg(argv, "--expected-build-id") != f"imouto/{SHA}/{VERSION}/"),
            "build-id mismatch",
        )
        self.assertEqual(self.cli("--yes"), 1)
        self.assertEqual(self.audited(), ["linux-shell"])
        self.assertEqual(
            arg(self.audit.call_args.args[0], "--expected-build-id"),
            f"imouto/{wrong_sha}/{VERSION}/",
        )
        self.assert_no_build()

    def test_missing_trusted_inputs_block_preflight(self):
        self.stage("linux")
        self.runtime.unlink()
        self.binary.with_name("build.json").unlink()
        self.assertEqual(self.cli("--yes"), 2)
        for text in ("--linux-runtime-file", "build.json"):
            self.assertIn(text, self.out.getvalue())
        self.assert_no_build()
        self.audit.assert_not_called()

    def test_combined_build_requires_windows_even_with_complete_linux_inputs(self):
        self.stage("linux")
        self.system.return_value = "Linux"
        self.assertEqual(self.cli("--yes"), 2)
        self.assert_no_build()

    def test_four_platform_release_requires_an_installer(self):
        self.stage("linux")
        self.nsis.return_value = None
        self.assertEqual(self.cli("--yes"), 2)
        self.assert_no_build()
        for name in THREE:
            self.stage(name)
        next(self.dist.rglob("*-setup.exe")).unlink()
        self.assertEqual(self.cli("--verify-only"), 1)
        self.assert_no_build()

    def test_four_platform_menu_routes_readonly_without_persisting_settings(self):
        opts = tui.Options(version=VERSION, verify_only=True)
        with mock.patch("builtins.input", side_effect=["5", "9", "", "0", "0"]), \
                mock.patch.object(tui, "collect_environment"), mock.patch.object(tui, "print_menu"), \
                mock.patch.object(tui, "interactive_options", return_value=opts), \
                mock.patch.object(tui, "run_profile", return_value=0) as run:
            self.assertEqual(tui.interactive_loop(tui.Options(version=VERSION)), 0)
        run.assert_called_once_with("release-four", opts)
        self.assert_no_build()

    def test_failed_linux_source_audit_blocks_all_three_builds_and_dispatch(self):
        folder = self.stage("linux")
        self.audit.return_value = subprocess.CompletedProcess([], 1, "source mismatch")
        self.assertEqual(self.cli("--yes"), 1)
        self.assertEqual(self.audited(), ["linux-shell"])
        argv = self.audit.call_args.args[0]
        self.assertIn("--check-source", argv)
        self.assertEqual(arg(argv, "--expected-build-id"), f"imouto/{SHA}/{VERSION}/")
        self.assertEqual(arg(argv, "--expected-version"), VERSION)
        self.assertEqual(arg(argv, "--dist"), str(folder))
        self.assertEqual(arg(argv, "--runtime-file"), str(self.runtime))
        self.assertEqual(arg(argv, "--linux-binary"), str(self.binary))
        self.assert_no_build()

    def test_changed_linux_archive_blocks_dispatch_despite_passing_external_audit(self):
        folder = self.stage("linux")
        next(folder.glob("*.tar.gz")).write_bytes(b"\x1f\x8bchanged")
        self.assertEqual(self.cli("--yes"), 1)
        self.assertIn("SHA-256", self.out.getvalue())
        self.assert_no_build()

    def test_verify_only_strictly_checks_all_four_without_allocating_a_build(self):
        for name in THREE:
            self.stage(name)
        with mock.patch.object(tui.build_manifest, "plan") as plan:
            self.assertEqual(self.cli("--verify-only"), 1)
            self.audit.reset_mock()
            self.stage("linux")
            self.assertEqual(self.cli("--verify-only"), 0)
            self.assertCountEqual(self.audited(), AUDITS)
            self.assertEqual(set(self.manifest.call_args.args[2]), set(FOUR))
            self.assertTrue(self.manifest.call_args.kwargs["strict"])
            plan.assert_not_called()
        self.assert_no_build()
        self.github.assert_not_called()
        self.signing.assert_not_called()

    def simulate_build(self, cmd, _session):
        self.assertEqual(self.audited(), ["linux-shell"])
        if "--run-id-out" in cmd.argv:
            path = Path(arg(cmd.argv, "--run-id-out"))
            self.assertTrue(path.resolve().is_relative_to(self.work))
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(json.dumps({
                "version": VERSION, "head_sha": SHA, "run_id": 17,
                "request_id": arg(cmd.argv, "--request-id"),
                "build_number": int(arg(cmd.argv, "--build-number")),
            }), encoding="utf-8")
        elif cmd.profile in ("windows", "android"):
            self.stage(cmd.profile)
        elif cmd.profile == "ios-inject":
            self.stage("ios")
        return 0

    def test_linux_is_audited_before_dispatch_and_again_with_the_three_builds(self):
        self.stage("linux")
        self.command.side_effect = self.simulate_build
        self.assertEqual(self.cli("--yes"), 0, self.out.getvalue())
        self.assertCountEqual(self.audited()[1:], AUDITS)
        profiles = [call.args[0].profile for call in self.command.call_args_list]
        self.assertIn("ios-actions-dispatch", profiles)
        self.assertNotIn("linux", profiles)
        self.assertNotIn("macos", profiles)
        self.assertTrue(self.manifest.call_args.kwargs["strict"])
        self.assertCountEqual([call.args[0] for call in self.batch.return_value.record.call_args_list], THREE)

    def test_linux_disappearing_during_build_fails_final_strict_verification(self):
        folder = self.stage("linux")

        def execute(cmd, session):
            if cmd.profile == "windows":
                folder.rename(self.root / "withdrawn")
            return self.simulate_build(cmd, session)

        self.command.side_effect = execute
        self.assertEqual(self.cli("--yes"), 1, self.out.getvalue())
        self.assertCountEqual(self.audited()[1:], AUDITS)


if __name__ == "__main__":
    unittest.main()
