"""Isolated controller tests for local native packaging and cross-host verification."""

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


VERSION = "0.2.0-rc2"
SHA = "a" * 40
SOURCE = f"imouto/{SHA}/{VERSION}/"
FIVE = ["windows", "android", "ios", "macos", "linux"]


def arg(argv, flag):
    return argv[argv.index(flag) + 1]


class MultiplatformTests(unittest.TestCase):
    def setUp(self):
        stack = ExitStack()
        self.addCleanup(stack.close)
        base = Path(os.environ.get("WOLF_PACKAGE_TEST_ROOT", TOOLS.parent / "work/out"))
        base.mkdir(parents=True, exist_ok=True)
        self.root = Path(stack.enter_context(tempfile.TemporaryDirectory(dir=base)))
        self.work = self.root / "work/out"
        self.data = self.root / "sensitive fixtures/Data"
        (self.data / "BasicData").mkdir(parents=True)
        self.runtime = self.data.parent / "runtime"
        self.tool = self.data.parent / "appimagetool"
        self.bin = self.data.parent / "wolf-shell"
        self.env = {"PATH": os.environ.get("PATH", "")}
        stack.enter_context(mock.patch.dict(os.environ, self.env, clear=True))
        self.out = stack.enter_context(redirect_stdout(io.StringIO()))
        stack.enter_context(mock.patch.multiple(
            tui, REPO_ROOT=self.root, WORK_OUT=self.work, LOG_DIR=self.work / "logs",
            CONFIG_PATH=self.work / "settings.json",
        ))
        self.patch = lambda obj, key, **kwargs: stack.enter_context(mock.patch.object(obj, key, **kwargs))
        self.patch(tui.build_manifest, "git_sha", return_value=SHA)
        self.patch(tui, "find_bash", return_value="bash")
        self.patch(tui, "find_makensis", return_value=None)
        self.patch(tui, "find_jdk", return_value=None)
        self.patch(tui, "find_android_sdk", return_value=None)
        self.patch(tui, "find_android_ndk", return_value=(None, ""))
        self.patch(tui, "rust_target_installed", return_value=True)
        self.patch(tui, "pillow_version", return_value="12")
        self.system = self.patch(tui.platform, "system", return_value="Windows")
        self.which = self.patch(tui.shutil, "which", return_value="tool")
        self.github = self.patch(tui, "inspect_github_env", return_value={"repo": "org/repo", "auth": ["test"]})
        self.signing = self.patch(tui, "load_android_release_signing", return_value={"user": "sensitive alias"})
        self.command_fn = tui.run_command
        self.run = self.patch(tui, "run_command", side_effect=AssertionError("unexpected execution"))
        self.audit = self.patch(subprocess, "run", side_effect=AssertionError("unexpected audit or local tool"))
        self.batch = self.patch(tui.build_manifest, "Batch")
        self.manifest = self.patch(tui.build_manifest, "verify", return_value=3)
        self.cli = ["--version", VERSION, "--data-root", str(self.data)]
        self.native = ["--linux-runtime-file", str(self.runtime), "--linux-appimagetool", str(self.tool),
                       "--linux-binary", str(self.bin)]
        self.opts = tui.Options(version=VERSION, data_root=str(self.data), linux_runtime_file=str(self.runtime),
                                linux_binary=str(self.bin), linux_appimagetool=str(self.tool))
        for file in ("tools/release_audit.py", "tools/build-shell-macos.sh", "tools/package-shell-macos.sh",
                     "tools/build-shell-linux.sh", "tools/package-shell-linux.sh",
                     ".github/workflows/ios-shell-unsigned.yml"):
            path = self.root / file
            path.parent.mkdir(parents=True, exist_ok=True)
            path.touch()

    def inputs(self):
        (self.data / "Save").mkdir(exist_ok=True)
        (self.data / "Save/System.sav").write_bytes(b"synthetic-retail-seed")
        for path in (self.bin, self.bin.with_name("build.json"), self.runtime, self.tool):
            path.write_bytes(b"fixture")
        self.tool.chmod(0o755)

    def bundle(self, name, opts=None):
        files = tui.specs_for_profiles([name], opts or self.opts)
        self.assertEqual(len(files), 4)
        folder = files[0].path.parent
        folder.mkdir(parents=True, exist_ok=True)
        rows = []
        for spec in files:
            if spec.kind == "app":
                spec.path.mkdir()
            elif spec.kind != "checksums":
                body = {"appimage": b"\x7fELF", "tar.gz": b"\x1f\x8b", "receipt": b"{}", "dmg": b"DMG"}[spec.kind]
                spec.path.write_bytes(body)
                rows.append(f"{hashlib.sha256(body).hexdigest()}  {spec.path.name}\n")
        (folder / "SHA256SUMS.txt").write_bytes("".join(rows).encode("utf-8"))
        return files

    def test_five_way_preview_only_plans_and_reports_missing_inputs(self):
        with mock.patch.object(tui.build_manifest, "package_lock") as lock:
            self.assertEqual(tui.main(["--profile", "release-all", *self.cli, "--dry-run", "--yes"]), 0)
            lock.assert_not_called()
        preview = self.out.getvalue()
        for name in FIVE:
            self.assertIn(f"[{name}]", preview)
        for fragment in ("拟复用", "缺失", "拟构建", ".app", ".dmg", ".AppImage", ".tar.gz",
                         "--linux-runtime-file", "build.json", "full.ipa"):
            self.assertIn(fragment, preview)
        self.assertNotIn("package-shell-linux.sh", preview)
        self.assertNotIn("package-shell-macos.sh", preview)
        self.assertNotIn("sensitive", preview)
        self.assertNotIn(str(self.root), preview)
        self.assertFalse(self.work.exists())
        self.run.assert_not_called()
        self.audit.assert_not_called()
        self.signing.assert_not_called()
        self.github.assert_not_called()
        self.batch.assert_not_called()

    def test_native_preview_and_non_native_execution_gate(self):
        for name in ("macos", "linux"):
            with self.subTest(name=name):
                self.assertEqual(tui.main(["--profile", name, *self.cli, "--dry-run"]), 0)
                self.assertEqual(tui.main(["--profile", name, *self.cli, "--yes"]), 2)
                text = self.out.getvalue()
                self.assertIn(f"tools/build-shell-{name}.sh", text)
                self.assertIn(f"tools/package-shell-{name}.sh", text)
                self.assertIn("主机", text)
        self.assertIn("--linux-appimagetool", self.out.getvalue())
        self.assertNotIn("sensitive", self.out.getvalue())
        self.assertFalse(self.work.exists())
        self.run.assert_not_called()
        self.audit.assert_not_called()

    def test_macos_signed_build_parameters_match_audited_delivery(self):
        self.system.return_value = "Darwin"
        self.patch(tui.platform, "machine", return_value="arm64")
        self.opts.macos_build_number = "201"
        self.opts.macos_sign = "developer-id"
        self.opts.macos_notarize = True
        self.opts.yes = True
        self.run.side_effect = None
        self.run.return_value = 0
        with mock.patch.object(tui, "verify_many", return_value=1) as verify:
            self.assertEqual(tui.run_profile("macos", self.opts), 1)
        build, package = [call.args[0] for call in self.run.call_args_list]
        self.assertEqual(build.argv[1], "tools/build-shell-macos.sh")
        self.assertEqual(package.argv[1], "tools/package-shell-macos.sh")
        self.assertEqual(build.source_id, SOURCE)
        self.assertEqual(package.source_id, SOURCE)
        self.assertEqual(arg(package.argv, "--build-number"), "201")
        self.assertEqual(arg(package.argv, "--sign"), "developer-id")
        self.assertIn("--notarize", package.argv)
        self.assertEqual(verify.call_args.args[0], ["macos"])
        self.assertTrue(verify.call_args.kwargs["strict"])
        self.batch.return_value.record.assert_called_once()
        self.assertEqual(self.batch.return_value.record.call_args.args[0], "macos")
        specs = self.bundle("macos")
        self.assertEqual(specs[0].path.parent, self.root / "dist" / VERSION / "macos")
        self.audit.side_effect = None
        self.audit.return_value = subprocess.CompletedProcess([], 0, "OK")
        self.assertEqual(tui.verify_many(["macos"], self.opts, True), 0)
        argv = self.audit.call_args.args[0]
        self.assertEqual(arg(argv, "--macos-receipt"), str(specs[2].path))
        self.assertEqual(arg(argv, "--macos-sign"), "developer-id")
        self.assertEqual(arg(argv, "--macos-build-number"), "201")
        self.assertEqual(arg(argv, "--expected-build-id"), SOURCE)
        self.assertIn("--macos-notarize", argv)
        self.assertIn("--check-source", argv)
        self.manifest.assert_called_once()
        self.assertEqual(self.manifest.call_args.args[2], {"macos": specs[1].path})
        self.assertTrue(self.manifest.call_args.kwargs["strict"])

    def test_mac_signing_invalid_options_and_missing_tools_stop_before_build(self):
        for flags in (["--macos-notarize"], ["--macos-build-number", "0"],
                      ["--macos-build-number", "sensitive"]):
            self.assertEqual(tui.main(["--profile", "macos", *self.cli, *flags, "--dry-run"]), 2)
        self.which.return_value = None
        self.assertEqual(tui.main(["--profile", "macos", *self.cli, "--macos-sign", "developer-id",
                                  "--macos-notarize", "--yes"]), 2)
        for tool in ("spctl", "hdiutil", "codesign", "xcrun"):
            self.assertIn(tool, self.out.getvalue())
        self.assertNotIn("sensitive", self.out.getvalue())
        self.run.assert_not_called()

    def test_linux_inputs_go_to_package_and_strict_audit_without_logging_paths(self):
        self.inputs()
        self.system.return_value = "Linux"
        self.patch(tui.linux_bundle, "native_host", return_value="2.35")
        self.run.side_effect = lambda *_: self.bundle("linux") and 0
        self.audit.side_effect = None
        self.audit.return_value = subprocess.CompletedProcess([], 0, "OK")
        with mock.patch.dict(os.environ, IMOUTO_LINUX_BINARY=str(self.root / "stale-program")):
            self.assertEqual(tui.main(["--profile", "linux", *self.cli, *self.native, "--yes"]), 0)
        self.run.assert_called_once()
        package = self.run.call_args.args[0]
        self.assertEqual(package.argv[1], "tools/package-shell-linux.sh")
        self.assertEqual(package.source_id, SOURCE)
        for flag, path in (("--bin", self.bin), ("--appimagetool", self.tool), ("--runtime-file", self.runtime),
                           ("--data-root", self.data)):
            self.assertEqual(arg(package.argv, flag), tui.shell_path(path))
        self.audit.assert_called_once()
        argv = self.audit.call_args.args[0]
        self.assertEqual(arg(argv, "--platform"), "linux-shell")
        self.assertEqual(arg(argv, "--linux-binary"), str(self.bin))
        self.assertEqual(arg(argv, "--runtime-file"), str(self.runtime))
        self.assertEqual(arg(argv, "--data-root"), str(self.data))
        self.assertEqual(arg(argv, "--expected-version"), VERSION)
        self.assertEqual(arg(argv, "--expected-build-id"), SOURCE)
        self.assertIn("--check-source", argv)
        self.assertNotIn("--appimagetool", argv)
        self.assertNotIn("sensitive", self.out.getvalue())
        self.assertNotIn("linux", tui.CONFIG_PATH.read_text(encoding="utf-8"))
        self.manifest.assert_called_once()
        self.assertEqual(
            self.manifest.call_args.args[2],
            {"linux": self.root / "dist" / VERSION / "linux" / f"ImoutoLife-{VERSION}-shell-linux-x86_64.tar.gz"},
        )
        self.assertTrue(self.manifest.call_args.kwargs["strict"])

    def test_linux_environment_binary_is_shared_by_package_and_audit(self):
        self.inputs()
        self.system.return_value = "Linux"
        self.patch(tui.linux_bundle, "native_host", return_value="2.35")
        self.run.side_effect = lambda *_: self.bundle("linux") and 0
        self.audit.side_effect = None
        self.audit.return_value = subprocess.CompletedProcess([], 0, "OK")
        with mock.patch.dict(os.environ, IMOUTO_LINUX_BINARY=str(self.bin)):
            self.assertEqual(tui.main(["--profile", "linux", *self.cli, *self.native[:4], "--yes"]), 0)
        self.run.assert_called_once()
        command = self.run.call_args.args[0]
        self.assertEqual(command.argv[1], "tools/package-shell-linux.sh")
        self.assertEqual(arg(command.argv, "--bin"), tui.shell_path(self.bin))
        self.audit.assert_called_once()
        self.assertEqual(arg(self.audit.call_args.args[0], "--linux-binary"), str(self.bin))
        self.assertNotIn("sensitive", self.out.getvalue())

    def test_stale_environment_binary_stops_before_package_despite_default_binary(self):
        self.inputs()
        self.system.return_value = "Linux"
        self.patch(tui.linux_bundle, "native_host", return_value="2.35")
        binary = self.work / "linux-shell" / SHA / VERSION / "wolf-shell"
        binary.parent.mkdir(parents=True)
        binary.write_bytes(b"synthetic-program")
        binary.with_name("build.json").write_bytes(b"synthetic-build")
        with mock.patch.dict(os.environ, IMOUTO_LINUX_BINARY=str(self.root / "stale-program")):
            self.assertEqual(tui.main(["--profile", "linux", *self.cli, *self.native[:4],
                                       "--skip-build", "--yes"]), 2)
        self.assertIn("可信 wolf-shell", self.out.getvalue())
        self.run.assert_not_called()
        self.audit.assert_not_called()
        self.assertFalse((self.root / "dist" / VERSION / "linux").exists())

    def test_linux_default_build_and_environment_runtime_and_tool(self):
        self.system.return_value = "Linux"
        opts = tui.Options(version=VERSION, dry_run=True)
        with mock.patch.dict(os.environ, APPIMAGETOOL="tools/tool", APPIMAGETOOL_RUNTIME_FILE="tools/runtime"):
            build, package = tui.build_commands("linux", opts, "bash")
        self.assertEqual(build.argv[1], "tools/build-shell-linux.sh")
        self.assertIn("--dry-run", build.argv)
        self.assertIn("--dry-run", package.argv)
        self.assertEqual(arg(package.argv, "--runtime-file"), tui.shell_path(self.root / "tools/runtime"))
        self.assertEqual(arg(package.argv, "--appimagetool"), tui.shell_path(self.root / "tools/tool"))
        binary = self.work / "linux-shell" / SHA / VERSION / "wolf-shell"
        self.assertEqual(arg(package.argv, "--bin"), tui.shell_path(binary))
        binary.parent.mkdir(parents=True)
        errors, _ = tui.preflight(["linux"], opts, for_dry_run=False)
        self.assertTrue(any("--skip-build" in message for message in errors))

    def test_missing_binary_receipt_or_audit_utility_stops_before_package(self):
        self.inputs()
        self.bin.with_name("build.json").unlink()
        self.which.side_effect = lambda name: None if name == "unsquashfs" else name
        self.patch(tui.linux_bundle, "native_host", return_value="2.35")
        self.assertEqual(tui.main(["--profile", "linux", *self.cli, *self.native, "--yes"]), 2)
        self.assertIn("build.json", self.out.getvalue())
        self.assertIn("unsquashfs", self.out.getvalue())
        self.assertNotIn("sensitive", self.out.getvalue())
        self.run.assert_not_called()

    def test_verify_only_performs_strict_audit_without_packaging_tool_or_manifest(self):
        self.inputs()
        self.tool.unlink()
        files = self.bundle("linux")
        self.audit.side_effect = None
        self.audit.return_value = subprocess.CompletedProcess([], 0, "OK")
        request = ["--profile", "linux", *self.cli, "--linux-runtime-file", str(self.runtime), "--verify-only"]
        with mock.patch.object(tui.build_manifest, "plan") as plan:
            self.assertEqual(tui.main(request), 0)
            plan.assert_not_called()
        self.assertEqual(self.audit.call_count, 1)
        self.assertIn("--check-source", self.audit.call_args.args[0])
        files[1].path.write_bytes(b"\x1f\x8bbad")
        self.assertEqual(tui.main(request), 1)
        self.assertIn("SHA-256", self.out.getvalue())
        self.run.assert_not_called()
        self.batch.assert_not_called()
        self.assertEqual(self.manifest.call_count, 2)
        self.assertEqual(self.manifest.call_args.args[2], {"linux": files[1].path})
        self.assertTrue(self.manifest.call_args.kwargs["strict"])
        self.assertFalse(tui.CONFIG_PATH.exists())

    def test_incomplete_inventory_never_loses_desktop_audit_failure(self):
        self.inputs()
        files = self.bundle("linux")
        self.bundle("macos")
        files[2].path.unlink()
        self.audit.side_effect = lambda argv, **kw: subprocess.CompletedProcess(
            argv, int(arg(argv, "--platform") == "macos-shell"), "audit"
        )
        self.assertEqual(tui.main(["--profile", "verify", *self.cli, *self.native]), 1)
        self.assertEqual({arg(c.args[0], "--platform") for c in self.audit.call_args_list},
                         {"linux-shell", "macos-shell"})
        self.assertIn("package.json", self.out.getvalue())
        self.assertIn("audit_failed=1", self.out.getvalue())
        self.run.assert_not_called()

    def test_five_way_missing_or_failed_reuse_blocks_dispatch(self):
        self.inputs()
        self.opts.yes = True
        self.assertEqual(tui.run_profile("release-all", self.opts), 2)
        self.bundle("macos")
        self.bundle("linux")
        self.audit.side_effect = lambda argv, **kw: subprocess.CompletedProcess(
            argv, int(arg(argv, "--platform") == "linux-shell"), "audit"
        )
        self.assertEqual(tui.run_profile("release-all", self.opts), 1)
        self.assertEqual(len(self.audit.call_args_list), 2)
        self.run.assert_not_called()
        self.batch.assert_not_called()
        self.manifest.assert_called_once()
        self.assertEqual(set(self.manifest.call_args.args[2]), {"macos", "linux"})
        self.assertTrue(self.manifest.call_args.kwargs["strict"])

    def test_five_way_rechecks_both_reused_packages_after_original_three(self):
        self.inputs()
        self.bundle("macos")
        self.bundle("linux")
        self.patch(tui.ios_actions, "verify_receipt", return_value={})
        events = []

        def verify(profiles, opts, *, strict):
            self.assertTrue(strict)
            self.assertEqual(set(opts.identity.numbers), {"windows", "android", "ios"})
            events.append(list(profiles))
            return int(list(profiles) == FIVE)

        def execute(cmd, _session):
            events.append(cmd.profile)
            if cmd.profile == "ios-actions-dispatch":
                path = Path(arg(cmd.argv, "--run-id-out"))
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(json.dumps({
                    "version": VERSION, "head_sha": SHA, "run_id": 17,
                    "build_number": int(arg(cmd.argv, "--build-number")),
                    "request_id": arg(cmd.argv, "--request-id"),
                }), encoding="utf-8")
            elif cmd.profile == "ios-inject":
                ipa = Path(arg(cmd.argv, "--out"))
                ipa.parent.mkdir(parents=True, exist_ok=True)
                ipa.write_bytes(b"synthetic")
            return 0

        self.patch(tui, "verify_many", side_effect=verify)
        self.run.side_effect = execute
        self.batch.return_value.path = self.work / "manifest.json"
        self.assertEqual(tui.main(["--profile", "release-all", *self.cli, *self.native, "--yes"]), 1)
        self.assertEqual(events, [["macos", "linux"], "ios-actions-dispatch", "windows",
                                  "android", "ios-actions", "ios-inject", FIVE])
        self.assertEqual([c.args[0] for c in self.batch.return_value.record.call_args_list], FIVE[:3])
        self.assertNotIn("sensitive", self.out.getvalue())

    def test_strict_five_way_selection_needs_every_platform(self):
        self.inputs()
        self.audit.side_effect = None
        self.audit.return_value = subprocess.CompletedProcess([], 0, "OK")
        self.assertEqual(tui.main(["--profile", "release-all", *self.cli, *self.native, "--verify-only"]), 1)
        self.assertEqual(set(self.manifest.call_args.args[2]), set(FIVE))
        self.assertEqual({arg(call.args[0], "--platform") for call in self.audit.call_args_list},
                         {"windows-archive", "android-shell", "ios", "macos-shell", "linux-shell"})
        self.run.assert_not_called()

    def test_no_raw_command_inputs_or_credentials_in_console_or_log(self):
        self.system.return_value = "Linux"
        cmd, = tui.build_commands("linux", self.opts, "bash")
        proc = mock.Mock(stdout=io.StringIO(f"error: {self.tool}\nsecret-value\n"))
        proc.wait.return_value = 1
        with mock.patch.dict(os.environ, GH_TOKEN="secret-value"), mock.patch.object(subprocess, "Popen", return_value=proc) as popen:
            self.assertEqual(self.command_fn(cmd, "sample"), 1)
        self.assertEqual(popen.call_args.kwargs["env"]["IMOUTO_BUILD_ID"], SOURCE)
        log = (tui.LOG_DIR / "sample-linux.log").read_text(encoding="utf-8")
        self.assertIn("--appimagetool", log)
        for private in ("sensitive fixtures", str(self.root), "secret-value"):
            self.assertNotIn(private, log + self.out.getvalue())


if __name__ == "__main__":
    unittest.main()
