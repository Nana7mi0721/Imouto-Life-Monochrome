import contextlib
import importlib.util
import io
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "tools/build-shell-ohos.sh"
SPEC = importlib.util.spec_from_file_location("ohos_probe", ROOT / "harmony-shell/probe.py")
probe = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(probe)
HAP_SPEC = importlib.util.spec_from_file_location(
    "ohos_build_unsigned_hap", ROOT / "harmony-shell/build_unsigned_hap.py"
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
        harmony_dir = self.root / "harmony-shell"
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

        fake_result = subprocess.CompletedProcess(args=[], returncode=0)
        with (mock.patch.object(build_unsigned_hap, "HARMONY_DIR", harmony_dir),
              mock.patch.object(build_unsigned_hap, "find_bundled_node_and_hvigor_js", return_value=None),
              mock.patch.object(build_unsigned_hap.os, "name", "nt"),
              mock.patch.object(build_unsigned_hap.subprocess, "run", return_value=fake_result) as run_mock):
            build_unsigned_hap.run_hvigor_unsigned(safe_bat, sdk_root)
            self.assertFalse(run_mock.call_args.kwargs.get("shell", False))
            self.assertEqual(Path(run_mock.call_args.args[0][0]), safe_bat)

            for bad_name in ("a&b.bat", "a|b.bat", "a^b.bat", "a%b.bat", "a!b.bat", "a;b.bat"):
                with self.subTest(bad_name=bad_name):
                    with self.assertRaisesRegex(RuntimeError, "metacharacters"):
                        build_unsigned_hap.run_hvigor_unsigned(bat_dir / bad_name, sdk_root)

            for bad_char in ("&", "|", "^", "%", "!", "<", ">", '"', ";"):
                with self.subTest(bad_char=bad_char):
                    with self.assertRaisesRegex(RuntimeError, "metacharacters"):
                        build_unsigned_hap.validate_no_cmd_metacharacters([f"C:\\safe\\{bad_char}x"])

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

    def test_publish_to_dist_writes_canonical_name_and_sha256sums(self):
        fake_hap = self.root / "entry-default-unsigned.hap"
        fake_hap.write_bytes(b"OHOS-HAP-PAYLOAD")
        dist_root = self.root / "dist/shell-ohos"

        dst_full, sums_full, sha_full = build_unsigned_hap.publish_to_dist(
            fake_hap,
            is_full=True,
            version="0.2.0",
            dist_root=dist_root,
        )
        self.assertEqual(dst_full.name, "ImoutoLife-0.2.0-shell-ohos-arm64-full-unsigned.hap")
        self.assertEqual(dst_full.parent, dist_root / "0.2.0")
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
        self.assertRegex(build_unsigned_hap.read_workspace_version(), r"^[0-9]+\.[0-9]+\.[0-9]+")
