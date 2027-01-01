import contextlib
import importlib.util
import io
import os
import pathlib
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "tools/build-shell-ohos.sh"
SPEC = importlib.util.spec_from_file_location("ohos_probe", ROOT / "platforms/harmony/probe.py")
probe = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(probe)
HAP_SPEC = importlib.util.spec_from_file_location(
    "ohos_build_unsigned_hap", ROOT / "platforms/harmony/build_unsigned_hap.py"
)
build_unsigned_hap = importlib.util.module_from_spec(HAP_SPEC)
HAP_SPEC.loader.exec_module(build_unsigned_hap)
BASH = shutil.which("bash")


class HostProbeTests(unittest.TestCase):
    def setUp(self):
        scratch = ROOT / "work/out/m17-checks/host"
        scratch.mkdir(parents=True, exist_ok=True)
        stack = contextlib.ExitStack()
        self.addCleanup(stack.close)
        self.root = Path(stack.enter_context(tempfile.TemporaryDirectory(
            prefix="synthetic sdk ", dir=scratch,
        )))
        self.output = stack.enter_context(contextlib.redirect_stdout(io.StringIO()))

    @unittest.skipUnless(BASH and not re.search(r"system32|sysnative|windowsapps", BASH, re.I),
                         "requires native Bash")
    def test_preview_and_bad_flags_do_not_require_tools(self):
        env = dict(os.environ, PATH=str(self.root), PYTHON_BIN="unavailable-python", BASH_ENV="")
        for args, status, expected in [
            (["--help"], 0, "Usage:"),
            (["--check-only", "--dry-run"], 0, "cargo tree --offline --frozen"),
            (["--dry-run", "--release"], 2, "unsupported option"),
            (["--help", "--build"], 2, "unsupported option"),
            (["--check-only"], 1, "Python interpreter unavailable"),
        ]:
            with self.subTest(args=args):
                result = subprocess.run(
                    [BASH, "--noprofile", "--norc", SCRIPT.as_posix(), *args],
                    cwd=self.root, env=env, capture_output=True, text=True, timeout=10,
                )
                self.assertEqual(result.returncode, status)
                self.assertIn(expected, result.stdout + result.stderr)
                self.assertFalse(list(self.root.iterdir()))

    @unittest.skipUnless(BASH and not re.search(r"system32|sysnative|windowsapps", BASH, re.I),
                         "requires native Bash")
    def test_game_data_empty_equals_rejected_and_dry_run_uses_profile_build_mode(self):
        env = dict(os.environ, PATH=str(self.root), PYTHON_BIN="unavailable-python", BASH_ENV="")
        data_arg = (self.root / "game data").as_posix()

        for args, expected_phrase in (
            (["--game-data="], "non-empty"),
            (["--game-data=", "--check-only"], "non-empty"),
            (["--game-data=", "--build-unsigned-hap", "--profile", "release"], "non-empty"),
            (["--build-unsigned-hap", "--game-data="], "non-empty"),
            (["--game-data", ""], "non-empty"),
            (["--game-data"], "missing value"),
        ):
            with self.subTest(args=args):
                result = subprocess.run(
                    [BASH, "--noprofile", "--norc", SCRIPT.as_posix(), *args],
                    cwd=self.root, env=env, capture_output=True, text=True, timeout=10,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("--game-data", result.stderr + result.stdout)
                self.assertIn(expected_phrase, (result.stderr + result.stdout).lower())
                self.assertFalse(list(self.root.iterdir()))

        for args, expected_mode, wrong_mode in [
            (["--game-data", data_arg, "--build-unsigned-hap", "--dry-run"],
             "buildMode=release", "buildMode=debug"),
            ([f"--game-data={data_arg}", "--build-unsigned-hap", "--dry-run", "--profile", "debug"],
             "buildMode=debug", "buildMode=release"),
            (["--build-unsigned-hap", "--profile", "release", "--dry-run"],
             "buildMode=release", "buildMode=debug"),
            (["--build-unsigned-hap", "--profile", "release-dist", "--dry-run"],
             "buildMode=release", "buildMode=debug"),
            (["--build-unsigned-hap", "--profile=release-dist", "--dry-run"],
             "buildMode=release", "buildMode=debug"),
        ]:
            with self.subTest(args=args):
                result = subprocess.run(
                    [BASH, "--noprofile", "--norc", SCRIPT.as_posix(), *args],
                    cwd=self.root, env=env, capture_output=True, text=True, timeout=10,
                )
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn(expected_mode, result.stdout)
                self.assertNotIn(wrong_mode, result.stdout)
                if "release-dist" in " ".join(args):
                    self.assertIn("--profile release-dist", result.stdout)
                    self.assertIn("profile=release-dist", result.stdout)
                self.assertFalse(list(self.root.iterdir()))

    def test_target_list_is_not_proof_of_installed_std_or_correct_cfg(self):
        def rust(tool, *args):
            if args == ("--version",):
                return tool + " 1.100.1"
            return {
                "target-list": probe.TARGET,
                "cfg": 'target_arch="aarch64"\ntarget_env="gnu"\ntarget_os="linux"\nunix',
                "target-libdir": str(self.root),
            }[args[-1]]

        (self.root / "libstd-xyz.rmeta").touch()
        with mock.patch.object(probe, "run", rust):
            missing = probe.check_rust("rustc", "cargo")
            self.assertIn("rust-std missing for " + probe.TARGET, missing)
            (self.root / "libstd-xyz.rlib").touch()
            self.assertEqual(probe.check_rust("rustc", "cargo"), ['missing cfg target_env="ohos"'])

    def test_unavailable_tree_never_passes_or_prints_diagnostics(self):
        failure = subprocess.CalledProcessError(101, "cargo", output=b"private", stderr=b"private")
        with mock.patch.object(probe.subprocess, "run", side_effect=failure) as invoke:
            errors = probe.check_tree("cargo")
        self.assertIn("unavailable", errors[0])
        args = invoke.call_args.args[0]
        self.assertEqual(args[:4], ("cargo", "tree", "--offline", "--frozen"))
        self.assertIn(probe.TARGET, args)
        self.assertIn("exit 101", self.output.getvalue())
        self.assertNotIn("private", self.output.getvalue())
        for tree in ("", "wolf-shell v1.0.0", "other v0.1.0\nfoo v1.0.0",
                     "wolf-shell vbroken\nfoo v1.0.0\nbar v1.0.0",
                     "wolf-shell v1.0.0\nfoo v1.0.0\ncpal invalid"):
            with mock.patch.object(probe, "run", return_value=tree):
                self.assertTrue(probe.check_tree("cargo"))

    def test_dependency_checks_survive_removal_of_desktop_dialog_and_gamepad(self):
        tree = ("wolf-shell v1.0.0 (private)\nwgpu-hal v30.0.1\nwinit v0.30.13 (*)\n"
                "cpal v0.18.2\nalsa-sys v0.4.0\nalsa-sys v0.4.0 (*)\nwayland-client v0.31.15")
        with mock.patch.object(probe, "run", return_value=tree):
            issues = probe.check_tree("cargo")
        self.assertTrue(any("event loop" in s for s in issues))
        self.assertTrue(any("OHAudio" in s for s in issues))
        self.assertEqual(issues.count("desktop dependency alsa-sys"), 1)
        self.assertIn("desktop dependency wayland-client", issues)
        self.assertIn("wgpu-hal 30.0.1", self.output.getvalue())
        self.assertNotIn("private", self.output.getvalue())
        with mock.patch.object(probe, "run", return_value="wolf-shell v1.0.0\nwinit v0.40.0"):
            self.assertIn("review", probe.check_tree("cargo")[0])

    def test_wayland_sys_allowed_only_when_sole_parent_is_wgpu_hal(self):
        tree = "wolf-shell v1.0.0\nwgpu-hal v30.0.1\nwayland-sys v0.31.11"
        only_hal = "wayland-sys v0.31.11\n└── wgpu-hal v30.0.1\n    └── wgpu v30.0.1"
        with_other = (
            "wayland-sys v0.31.11\n├── wayland-client v0.31.15\n└── wgpu-hal v30.0.1"
        )
        with mock.patch.object(probe, "run", side_effect=[tree, only_hal]):
            self.assertEqual(probe.check_tree("cargo"), [])
        self.assertIn("pulled solely by wgpu-hal", self.output.getvalue())
        with mock.patch.object(probe, "run", side_effect=[tree, with_other]):
            self.assertEqual(probe.check_tree("cargo"), ["desktop dependency wayland-sys"])

    def test_probe_accumulates_independent_blockers(self):
        with (mock.patch.dict(os.environ), mock.patch.object(probe, "rust_tools", return_value=("", "")),
              mock.patch.object(probe, "local_roots", return_value=([], [])),
              mock.patch.object(probe.os, "get_exec_path", return_value=[]),
              mock.patch.object(probe, "run", side_effect=AssertionError)):
            os.environ.pop("HVIGOR_HOME", None)
            self.assertEqual(probe.main(), 1)
            self.assertEqual(os.environ["CARGO_NET_OFFLINE"], "true")
            self.assertEqual(os.environ["RUSTUP_AUTO_INSTALL"], "0")
        for reason in ("rustc target", "SDK missing", "hvigor/hvigorw", "cargo tree", "RESULT blocked"):
            self.assertIn(reason, self.output.getvalue())

    def test_clean_synthetic_probe_checks_metadata_only(self):
        (self.root / "libstd-xyz.rlib").touch()
        responses = {
            ("rustc", "--version"): "rustc 1.100.1",
            ("cargo", "--version"): "cargo 1.100.1",
            ("rustc", "--print", "target-list"): probe.TARGET,
            ("rustc", "--target", probe.TARGET, "--print", "cfg"):
                'target_arch="aarch64"\ntarget_env="ohos"\ntarget_os="linux"\nunix',
            ("rustc", "--target", probe.TARGET, "--print", "target-libdir"): str(self.root),
            ("cargo", "tree", "--offline", "--frozen", "--target", probe.TARGET,
             "-p", "wolf-shell", "--edges", "normal", "--prefix", "none", "--color", "never"):
                "wolf-shell v1.0.0 (private)\nsynthetic-host v1.0.0",
        }
        with (mock.patch.dict(os.environ),
              mock.patch.object(probe, "rust_tools", return_value=("rustc", "cargo")),
              mock.patch.object(probe, "check_sdk", return_value=[]),
              mock.patch.object(probe, "run", side_effect=lambda *args: responses.pop(args))):
            self.assertEqual(probe.main(), 0)
        self.assertFalse(responses)
        self.assertIn("dependency check passed (no desktop/winit/cpal crates)", self.output.getvalue())
        self.assertIn("checks passed (no build, HAP or device test)", self.output.getvalue())
        self.assertNotIn("private", self.output.getvalue())

    def test_sdk_must_have_all_markers_in_one_installation(self):
        sdk = self.root / "sdk"
        api = sdk / "default/openharmony"
        usr = api / "native/sysroot/usr"
        (usr / "lib/aarch64-linux-ohos").mkdir(parents=True)
        (sdk / "12/ets").mkdir(parents=True)
        for header in probe.HEADERS:
            path = usr / "include" / header
            path.parent.mkdir(parents=True, exist_ok=True)
            path.touch()
        for tool in (api / "native/llvm/bin/clang", self.root / "tools/hvigor/bin/hvigorw"):
            if os.name == "nt":
                tool = tool.with_suffix(".exe" if tool.name == "clang" else ".bat")
            tool.parent.mkdir(parents=True, exist_ok=True)
            tool.touch()
            tool.chmod(0o755)
        with (mock.patch.dict(os.environ, DEVECO_HOME=str(self.root), DEVECO_SDK_HOME=str(sdk)),
              mock.patch.object(probe.os, "get_exec_path", return_value=[])):
            studios, roots = probe.local_roots()
            self.assertIn(self.root, studios)
            self.assertIn(sdk, roots)
            with mock.patch.object(probe, "local_roots", return_value=([self.root], [sdk])):
                self.assertIn("SDK missing", probe.check_sdk()[0])
                (api / "ets").mkdir()
                self.assertEqual(probe.check_sdk(), [])
                (usr / "include/napi/native_api.h").unlink()
                self.assertIn("SDK missing", probe.check_sdk()[0])
        self.assertNotIn(str(self.root), self.output.getvalue())

    def test_launcher_lookup_excludes_implicit_working_directory(self):
        tool = self.root / ("hvigorw.cmd" if os.name == "nt" else "hvigorw")
        tool.touch()
        tool.chmod(0o755)
        with mock.patch.object(probe.os, "get_exec_path", return_value=["", "."]):
            self.assertFalse(probe.has_tool([], ["hvigorw"]))
        with mock.patch.object(probe.os, "get_exec_path", return_value=[str(self.root)]):
            self.assertTrue(probe.has_tool([], ["hvigorw"]))


class UnsignedHapBuilderTests(unittest.TestCase):
    def setUp(self):
        scratch = ROOT / "work/out/m17-checks/host"
        scratch.mkdir(parents=True, exist_ok=True)
        stack = contextlib.ExitStack()
        self.addCleanup(stack.close)
        self.root = Path(stack.enter_context(tempfile.TemporaryDirectory(
            prefix="ohos-hap-builder-", dir=scratch,
        )))
        self.output = stack.enter_context(contextlib.redirect_stdout(io.StringIO()))

    def _make_fake_harmony_dir(self) -> Path:
        harmony_dir = self.root / "platforms/harmony"
        hap_path = harmony_dir / "entry/build/default/outputs/default/entry-default-unsigned.hap"
        hap_path.parent.mkdir(parents=True, exist_ok=True)
        hap_path.write_bytes(b"fake-hap")
        return harmony_dir

    def test_run_hvigor_prefers_bundled_node_and_hvigorw_js_without_shell(self):
        harmony_dir = self._make_fake_harmony_dir()
        clt = self.root / "clt"
        hvigor_bin = clt / "hvigor/bin"
        hvigor_bin.mkdir(parents=True)
        hvigorw = hvigor_bin / ("hvigorw.bat" if os.name == "nt" else "hvigorw")
        hvigorw.touch()
        hvigorw_js = hvigor_bin / "hvigorw.js"
        hvigorw_js.touch()
        node_dir = clt / "tool/node"
        node_dir.mkdir(parents=True)
        node_exe = node_dir / ("node.exe" if os.name == "nt" else "node")
        node_exe.touch()
        node_exe.chmod(0o755)
        jre_bin = clt / "tool/jre/bin"
        jre_bin.mkdir(parents=True)
        sdk_root = clt / "sdk/default/openharmony"
        sdk_root.mkdir(parents=True)

        fake_result = subprocess.CompletedProcess(args=[], returncode=0)
        with (mock.patch.object(build_unsigned_hap, "HARMONY_DIR", harmony_dir),
              mock.patch.dict(os.environ, {}, clear=False),
              mock.patch.object(build_unsigned_hap.subprocess, "run", return_value=fake_result) as run_mock):
            os.environ.pop("JAVA_HOME", None)
            os.environ.pop("HVIGOR_HOME", None)
            hap = build_unsigned_hap.run_hvigor_unsigned(hvigorw, sdk_root)

        self.assertTrue(hap.name.endswith(".hap"))
        cmd = run_mock.call_args.args[0]
        kwargs = run_mock.call_args.kwargs
        self.assertFalse(kwargs.get("shell", False))
        self.assertEqual(Path(cmd[0]), node_exe)
        self.assertEqual(cmd[1], "--")
        self.assertEqual(Path(cmd[2]), hvigorw_js)
        self.assertIn(str(jre_bin), kwargs["env"]["PATH"])

    def test_run_hvigor_batch_fallback_never_uses_shell_and_rejects_metacharacters(self):
        harmony_dir = self._make_fake_harmony_dir()
        sdk_root = self.root / "sdk/default/openharmony"
        sdk_root.mkdir(parents=True)
        bat_dir = self.root / "hvigor/bin"
        bat_dir.mkdir(parents=True)
        safe_bat = bat_dir / "hvigorw.bat"
        safe_bat.touch()

        bad_bats = [bat_dir / name for name in (
            "a&b.bat", "a|b.bat", "a^b.bat", "a%b.bat", "a!b.bat", "a;b.bat",
        )]
        fake_result = subprocess.CompletedProcess(args=[], returncode=0)
        with (mock.patch.object(build_unsigned_hap, "HARMONY_DIR", harmony_dir),
              mock.patch.object(build_unsigned_hap, "find_bundled_node_and_hvigor_js", return_value=None),
              mock.patch.dict(build_unsigned_hap.os.environ, {}, clear=True),
              mock.patch.object(build_unsigned_hap.os, "name", "nt"),
              mock.patch.object(build_unsigned_hap.subprocess, "run", return_value=fake_result) as run_mock):
            build_unsigned_hap.run_hvigor_unsigned(safe_bat, sdk_root)
            self.assertFalse(run_mock.call_args.kwargs.get("shell", False))
            self.assertEqual(run_mock.call_args.args[0][0], str(safe_bat))

            calls_before = run_mock.call_count
            for bad_bat, bad_name in zip(
                bad_bats,
                ("a&b.bat", "a|b.bat", "a^b.bat", "a%b.bat", "a!b.bat", "a;b.bat"),
            ):
                with self.subTest(bad_name=bad_name):
                    with self.assertRaisesRegex(RuntimeError, "metacharacters"):
                        build_unsigned_hap.run_hvigor_unsigned(bad_bat, sdk_root)
            self.assertEqual(run_mock.call_count, calls_before)

            for bad_char in ("&", "|", "^", "%", "!", "<", ">", '"', ";"):
                with self.subTest(bad_char=bad_char):
                    with self.assertRaisesRegex(RuntimeError, "metacharacters"):
                        build_unsigned_hap.validate_no_cmd_metacharacters([f"hvigor-dir\\{bad_char}x"])

    def test_run_hvigor_fallback_survives_linux_windows_path_refusal(self):
        harmony_dir = self._make_fake_harmony_dir()
        sdk_root = self.root / "sdk/default/openharmony"
        sdk_root.mkdir(parents=True)
        bat_dir = self.root / "hvigor/bin"
        bat_dir.mkdir(parents=True)
        safe_bat = bat_dir / "hvigorw.bat"
        safe_bat.touch()
        bad_bats = [bat_dir / name for name in ("a&b.bat", "a|b.bat", "a;b.bat")]

        fake_result = subprocess.CompletedProcess(args=[], returncode=0)
        for os_name in ("posix", "nt"):
            for profile, expected_mode, wrong_mode in [
                ("debug", "buildMode=debug", "buildMode=release"),
                ("release", "buildMode=release", "buildMode=debug"),
            ]:
                with self.subTest(os_name=os_name, profile=profile):
                    with (mock.patch.object(build_unsigned_hap, "HARMONY_DIR", harmony_dir),
                          mock.patch.object(build_unsigned_hap, "find_bundled_node_and_hvigor_js", return_value=None),
                          mock.patch.dict(build_unsigned_hap.os.environ, {}, clear=True),
                          mock.patch.object(build_unsigned_hap.os, "name", os_name),
                          mock.patch.object(pathlib.WindowsPath._flavour, "is_supported", False),
                          mock.patch.object(build_unsigned_hap.subprocess, "run", return_value=fake_result) as run_mock):
                        build_unsigned_hap.run_hvigor_unsigned(safe_bat, sdk_root, profile)
                        self.assertFalse(run_mock.call_args.kwargs.get("shell", False))
                        cmd = run_mock.call_args.args[0]
                        self.assertTrue(all(isinstance(part, str) for part in cmd))
                        self.assertEqual(cmd[0], str(safe_bat))
                        self.assertIn(expected_mode, cmd)
                        self.assertNotIn(wrong_mode, cmd)
                        self.assertIn("assembleHap", cmd)
                        self.assertIn("product=default", cmd)

                        if os_name == "nt":
                            calls_before = run_mock.call_count
                            for bad_bat in bad_bats:
                                with self.assertRaisesRegex(RuntimeError, "metacharacters"):
                                    build_unsigned_hap.run_hvigor_unsigned(bad_bat, sdk_root, profile)
                            self.assertEqual(run_mock.call_count, calls_before)

    def test_run_hvigor_unsigned_maps_profile_to_build_mode(self):
        harmony_dir = self._make_fake_harmony_dir()
        clt = self.root / "clt"
        hvigor_bin = clt / "hvigor/bin"
        hvigor_bin.mkdir(parents=True)
        hvigorw = hvigor_bin / ("hvigorw.bat" if os.name == "nt" else "hvigorw")
        hvigorw.touch()
        hvigorw_js = hvigor_bin / "hvigorw.js"
        hvigorw_js.touch()
        node_dir = clt / "tool/node"
        node_dir.mkdir(parents=True)
        node_exe = node_dir / ("node.exe" if os.name == "nt" else "node")
        node_exe.touch()
        node_exe.chmod(0o755)
        (clt / "tool/jre/bin").mkdir(parents=True)
        sdk_root = clt / "sdk/default/openharmony"
        sdk_root.mkdir(parents=True)

        fake_result = subprocess.CompletedProcess(args=[], returncode=0)
        with (mock.patch.object(build_unsigned_hap, "HARMONY_DIR", harmony_dir),
              mock.patch.dict(build_unsigned_hap.os.environ, {}, clear=True),
              mock.patch.object(build_unsigned_hap.subprocess, "run", return_value=fake_result) as run_mock):
            for profile, expected_mode, wrong_mode in [
                ("debug", "buildMode=debug", "buildMode=release"),
                ("release", "buildMode=release", "buildMode=debug"),
                ("release-dist", "buildMode=release", "buildMode=debug"),
            ]:
                with self.subTest(branch="bundled-node", profile=profile):
                    run_mock.reset_mock()
                    hap = build_unsigned_hap.run_hvigor_unsigned(hvigorw, sdk_root, profile)
                    self.assertTrue(hap.name.endswith(".hap"))
                    cmd = run_mock.call_args.args[0]
                    self.assertEqual(cmd[:3], [str(node_exe), "--", str(hvigorw_js)])
                    self.assertFalse(run_mock.call_args.kwargs.get("shell", False))
                    self.assertIn(expected_mode, cmd)
                    self.assertNotIn(wrong_mode, cmd)
                    mode_index = cmd.index(expected_mode)
                    self.assertEqual(cmd[mode_index - 1], "-p")
                    self.assertIn("product=default", cmd)

        with (mock.patch.object(build_unsigned_hap, "HARMONY_DIR", harmony_dir),
              mock.patch.dict(build_unsigned_hap.os.environ, {}, clear=True),
              mock.patch.object(build_unsigned_hap, "find_bundled_node_and_hvigor_js", return_value=None),
              mock.patch.object(build_unsigned_hap.subprocess, "run", return_value=fake_result) as run_mock):
            for profile, expected_mode, wrong_mode in [
                ("debug", "buildMode=debug", "buildMode=release"),
                ("release", "buildMode=release", "buildMode=debug"),
                ("release-dist", "buildMode=release", "buildMode=debug"),
            ]:
                with self.subTest(branch="hvigorw-launcher", profile=profile):
                    run_mock.reset_mock()
                    build_unsigned_hap.run_hvigor_unsigned(hvigorw, sdk_root, profile=profile)
                    cmd = run_mock.call_args.args[0]
                    self.assertEqual(cmd[0], str(hvigorw))
                    self.assertFalse(run_mock.call_args.kwargs.get("shell", False))
                    self.assertIn(expected_mode, cmd)
                    self.assertNotIn(wrong_mode, cmd)
                    mode_index = cmd.index(expected_mode)
                    self.assertEqual(cmd[mode_index - 1], "-p")

            calls_before = run_mock.call_count
            for bad_profile in ("", "nightly", "DEBUG"):
                with self.subTest(bad_profile=bad_profile):
                    with self.assertRaises(ValueError):
                        build_unsigned_hap.run_hvigor_unsigned(hvigorw, sdk_root, profile=bad_profile)
            self.assertEqual(run_mock.call_count, calls_before)

    def test_main_forwards_cli_profile_to_rust_and_hvigor_build_mode(self):
        harmony_dir = self._make_fake_harmony_dir()
        sdk_root = self.root / "sdk/default/openharmony"
        sdk_root.mkdir(parents=True)
        hvigorw = self.root / "hvigor/bin/hvigorw"
        hvigorw.parent.mkdir(parents=True)
        hvigorw.touch()
        so_path = self.root / "libwolf_shell.so"
        so_path.write_bytes(b"fake-so")

        fake_result = subprocess.CompletedProcess(args=[], returncode=0)
        for cli_extra, profile, expected_mode, wrong_mode in [
            (["--profile", "debug"], "debug", "buildMode=debug", "buildMode=release"),
            (["--profile", "release"], "release", "buildMode=release", "buildMode=debug"),
            (["--profile", "release-dist"], "release-dist", "buildMode=release", "buildMode=debug"),
            ([], "release", "buildMode=release", "buildMode=debug"),
        ]:
            with self.subTest(cli_extra=cli_extra, profile=profile):
                with (mock.patch.object(build_unsigned_hap, "HARMONY_DIR", harmony_dir),
                      mock.patch.dict(build_unsigned_hap.os.environ, {}, clear=True),
                      mock.patch.object(build_unsigned_hap.probe, "main", return_value=0),
                      mock.patch.object(build_unsigned_hap, "find_sdk_root", return_value=sdk_root),
                      mock.patch.object(build_unsigned_hap, "find_hvigorw", return_value=hvigorw),
                      mock.patch.object(build_unsigned_hap.probe, "rust_tools", return_value=("rustc", "cargo")),
                      mock.patch.object(build_unsigned_hap, "resolve_game_data_dir", return_value=None),
                      mock.patch.object(build_unsigned_hap, "build_rust_so", return_value=so_path) as build_so_mock,
                      mock.patch.object(build_unsigned_hap, "find_bundled_node_and_hvigor_js", return_value=None),
                      mock.patch.object(build_unsigned_hap, "publish_to_dist",
                                        return_value=(self.root / "dist.hap", self.root / "SHA256SUMS.txt", "0" * 64)),
                      mock.patch.object(build_unsigned_hap, "verify_save_dir_clean"),
                      mock.patch.object(build_unsigned_hap.subprocess, "run", return_value=fake_result) as run_mock,
                      mock.patch.object(sys, "argv", ["build_unsigned_hap.py", *cli_extra])):
                    self.assertEqual(build_unsigned_hap.main(), 0)
                    self.assertEqual(build_so_mock.call_args.args, ("cargo", sdk_root, profile))
                    run_mock.assert_called_once()
                    cmd = run_mock.call_args.args[0]
                    self.assertEqual(cmd[0], str(hvigorw))
                    self.assertFalse(run_mock.call_args.kwargs.get("shell", False))
                    self.assertIn(expected_mode, cmd)
                    self.assertNotIn(wrong_mode, cmd)

    def test_stage_game_data_rejects_symlink_directory(self):
        data_dir = self.root / "data"
        real_dir = self.root / "outside"
        data_dir.mkdir()
        real_dir.mkdir()
        (data_dir / "CommonEvent.dat").write_bytes(b"ok")
        (real_dir / "secret.txt").write_bytes(b"secret")
        link_dir = data_dir / "linked_dir"
        try:
            link_dir.symlink_to(real_dir, target_is_directory=True)
        except OSError:
            self.skipTest("OS does not permit creating directory symlinks without privilege")

        dest_dir = self.root / "dest"
        with self.assertRaisesRegex(RuntimeError, "symlink directory"):
            build_unsigned_hap.stage_game_data(data_dir, dest_dir)

    def test_stage_game_data_prunes_media_and_extra_fonts_with_media_pak(self):
        data_dir = self.root / "data"
        (data_dir / "BasicData").mkdir(parents=True)
        (data_dir / "MapData").mkdir(parents=True)
        (data_dir / "Save").mkdir(parents=True)
        (data_dir / "Picture").mkdir(parents=True)
        (data_dir / "BGM").mkdir(parents=True)
        (data_dir / "BasicData/CommonEvent.dat").write_bytes(b"common")
        (data_dir / "MapData/TitleMap.mps").write_bytes(b"map")
        (data_dir / "Save/System.sav").write_bytes(b"sys")
        (data_dir / "Save/SaveData1.sav").write_bytes(b"player")
        (data_dir / "Picture/bg.png").write_bytes(b"loose-pic")
        (data_dir / "BGM/theme.ogg").write_bytes(b"loose-bgm")
        (data_dir / "Lolita.ttf").write_bytes(b"lolita")
        (data_dir / "◆GenJyuuGothicX-P-Bold.ttf").write_bytes(b"extra-jp-1")
        (data_dir / "07やさしさゴシックボールド.ttf").write_bytes(b"extra-jp-2")
        media_pak = self.root / "media.pak"
        media_pak.write_bytes(b"FAKEPAKDATA")

        dest_dir = self.root / "dest"
        count, total_bytes, stamp = build_unsigned_hap.stage_game_data(
            data_dir,
            dest_dir,
            media_pak=media_pak,
            exclude_fonts=True,
        )
        manifest = (dest_dir / build_unsigned_hap.MANIFEST_NAME).read_text(encoding="utf-8").splitlines()
        self.assertEqual(
            manifest,
            [
                "BasicData/CommonEvent.dat",
                "Lolita.ttf",
                "MapData/TitleMap.mps",
                "Save/System.sav",
                "media.pak",
            ],
        )
        self.assertEqual(count, 5)
        self.assertGreater(total_bytes, 0)
        self.assertEqual((dest_dir / build_unsigned_hap.STAMP_NAME).read_text(encoding="utf-8").strip(), stamp)
        self.assertFalse((dest_dir / "Picture/bg.png").exists())
        self.assertFalse((dest_dir / "BGM/theme.ogg").exists())
        self.assertFalse((dest_dir / "Save/SaveData1.sav").exists())
        self.assertFalse((dest_dir / "◆GenJyuuGothicX-P-Bold.ttf").exists())
        self.assertFalse((dest_dir / "07やさしさゴシックボールド.ttf").exists())
        self.assertEqual((dest_dir / "media.pak").read_bytes(), b"FAKEPAKDATA")

    def test_build_rust_so_passes_profile_flags(self):
        sdk_root = self.root / "sdk/default/openharmony"
        sdk_root.mkdir(parents=True)
        so_path = self.root / "libwolf_shell.so"
        so_path.write_bytes(b"fake-so")
        json_line = (
            '{"reason":"compiler-artifact","target":{"name":"wolf_shell"},'
            f'"filenames":["{so_path.as_posix()}"]}}\n'
        )
        fake_result = subprocess.CompletedProcess(args=[], returncode=0, stdout=json_line)
        for profile, expected_subseq, forbidden in [
            ("debug", None, ("--release", "release-dist")),
            ("release", ("--release",), ("release-dist",)),
            ("release-dist", ("--profile", "release-dist"), ("--release",)),
        ]:
            with self.subTest(profile=profile):
                with mock.patch.object(
                    build_unsigned_hap.subprocess, "run", return_value=fake_result
                ) as run_mock:
                    emitted = build_unsigned_hap.build_rust_so("cargo", sdk_root, profile)
                self.assertEqual(emitted, so_path)
                cmd = run_mock.call_args.args[0]
                if expected_subseq is not None:
                    for token in expected_subseq:
                        self.assertIn(token, cmd)
                for token in forbidden:
                    self.assertNotIn(token, cmd)

    def test_publish_to_dist_writes_canonical_name_and_sha256sums(self):
        import inspect

        self.assertEqual(
            inspect.signature(build_unsigned_hap.publish_to_dist).parameters["dist_root"].default,
            ROOT / "dist",
        )
        fake_hap = self.root / "entry-default-unsigned.hap"
        fake_hap.write_bytes(b"OHOS-HAP-PAYLOAD")
        dist_root = self.root / "dist"

        dst_full, sums_full, sha_full = build_unsigned_hap.publish_to_dist(
            fake_hap,
            is_full=True,
            version="0.2.0",
            dist_root=dist_root,
        )
        self.assertEqual(dst_full.name, "ImoutoLife-0.2.0-shell-ohos-arm64-full-unsigned.hap")
        self.assertEqual(dst_full.parent, dist_root / "0.2.0" / "ohos")
        self.assertEqual(
            sums_full.read_text(encoding="utf-8"),
            f"{sha_full}  ImoutoLife-0.2.0-shell-ohos-arm64-full-unsigned.hap\n",
        )

        dst_empty, _, _ = build_unsigned_hap.publish_to_dist(
            fake_hap,
            is_full=False,
            version="0.2.0",
            dist_root=dist_root,
        )
        self.assertEqual(dst_empty.name, "ImoutoLife-0.2.0-shell-ohos-arm64-unsigned.hap")
        self.assertEqual(dst_empty.parent, dist_root / "0.2.0" / "ohos")
        self.assertRegex(build_unsigned_hap.read_workspace_version(), r"^[0-9]+\.[0-9]+\.[0-9]+")
