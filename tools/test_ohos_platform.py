"""Real target configuration and dependency checks for the OHOS boundary."""

from __future__ import annotations

import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
TARGET = "aarch64-unknown-linux-ohos"
DESKTOP_PACKAGES = {"rfd", "gilrs", "gilrs-core", "libudev-sys"}
OHOS_BLOCKED_PACKAGES = DESKTOP_PACKAGES | {
    "alsa", "alsa-sys", "cpal", "wayland-client", "winit", "x11-dl", "x11rb",
}


class OhosPlatformContractTests(unittest.TestCase):
    def invoke(self, tool: str, *args: str) -> subprocess.CompletedProcess:
        if not shutil.which(tool):
            self.skipTest(tool + " is unavailable in this tooling-only environment")
        environment = dict(os.environ, CARGO_NET_OFFLINE="true", RUSTUP_AUTO_INSTALL="0")
        return subprocess.run(
            [tool, *args], cwd=ROOT, env=environment, stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
            encoding="utf-8", errors="replace", timeout=60, check=False,
        )

    def packages(self, target: str, *, expect_winit: bool = True) -> set[str]:
        result = self.invoke(
            "cargo", "tree", "--offline", "--frozen", "--target", target,
            "-p", "wolf-shell", "--edges", "normal", "--prefix", "none", "--color", "never",
        )
        if result.returncode and any(reason in result.stderr for reason in (
            "no matching package named", "attempting to make an HTTP request",
            "failed to download", "no default is configured",
        )):
            self.skipTest("local Cargo toolchain or offline dependency cache is unavailable")
        self.assertEqual(result.returncode, 0, "locked target dependency resolution failed")
        packages = set(re.findall(r"^([A-Za-z0-9_-]+) v[^\s]+", result.stdout, re.MULTILINE))
        self.assertIn("wolf-shell", packages)
        if expect_winit:
            self.assertIn("winit", packages)
        return packages

    def test_desktop_targets_retain_native_dialogs_and_gamepads(self) -> None:
        for target in ("x86_64-pc-windows-msvc", "aarch64-apple-darwin", "x86_64-unknown-linux-gnu"):
            with self.subTest(target=target):
                self.assertTrue({"rfd", "gilrs", "winit"}.issubset(self.packages(target)))

    def test_rust_target_reports_linux_with_the_ohos_environment(self) -> None:
        result = self.invoke("rustc", "--print", "cfg", "--target", TARGET)
        self.assertEqual(result.returncode, 0, "Rust cannot describe the OHOS target")
        cfg = set(result.stdout.splitlines())
        for expected in ('target_os="linux"', 'target_env="ohos"', 'target_arch="aarch64"', 'unix'):
            self.assertIn(expected, cfg)

    def test_android_and_ios_do_not_select_desktop_backends(self) -> None:
        for target in ("aarch64-linux-android", "aarch64-apple-ios"):
            with self.subTest(target=target):
                self.assertTrue(DESKTOP_PACKAGES.isdisjoint(self.packages(target)))

    def test_ohos_tree_has_no_project_desktop_backends(self) -> None:
        packages = self.packages(TARGET, expect_winit=False)
        self.assertTrue(
            OHOS_BLOCKED_PACKAGES.isdisjoint(packages),
            sorted(OHOS_BLOCKED_PACKAGES & packages),
        )
        if "wayland-sys" in packages:
            # Upstream wgpu-hal 30.0.1 unconditionally attaches dlopen-only wayland-sys
            # under cfg(unix) + gles (identical to Android). Guard that nothing else pulls it.
            inv = self.invoke(
                "cargo", "tree", "--offline", "--frozen", "--target", TARGET,
                "-p", "wolf-shell", "--edges", "normal", "-i", "wayland-sys", "--color", "never",
            )
            self.assertEqual(inv.returncode, 0, "failed to inspect wayland-sys parents")
            parents = {
                m.group(1)
                for line in inv.stdout.splitlines()[1:]
                if line.startswith(("├── ", "└── "))
                and (m := re.match(r"^[├└]── ([A-Za-z0-9_-]+) v", line))
            }
            self.assertEqual(parents, {"wgpu-hal"}, sorted(parents))

    def test_mobile_migration_picker_compiles_without_desktop_crates(self) -> None:
        text = (ROOT / "crates/wolf-shell/src/platform/paths.rs").read_text(encoding="utf-8")
        start = text.rfind("#[cfg(", 0, text.index("fn choose_legacy("))
        end = text.index("\nimpl PathEnvironment", start)
        # Native metadata compilation checks the real bodies under namespaced target facts.
        source = text[start:end].replace("target_os", "wolf_probe_os").replace("target_env", "wolf_probe_env")
        scratch = ROOT / "work/out"
        scratch.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix="migration-cfg-", dir=scratch) as folder:
            probe = Path(folder) / "picker.rs"
            with probe.open("w", encoding="utf-8", newline="") as stream:
                stream.write("use std::path::Path;\n" + source
                             + "\nfn require_picker() { let _ = choose_legacy(Path::new(\"old\"), "
                               "Path::new(\"new\")); }\n")
            for target in (TARGET, "aarch64-linux-android", "aarch64-apple-ios"):
                with self.subTest(target=target):
                    cfg = self.invoke("rustc", "--print", "cfg", "--target", target)
                    self.assertEqual(cfg.returncode, 0, "Rust cannot describe the mobile target")
                    flags = []
                    for fact in cfg.stdout.splitlines():
                        if fact.startswith(("target_os=", "target_env=")):
                            flags.extend(["--cfg", fact.replace("target_", "wolf_probe_", 1)])
                    result = self.invoke(
                        "rustc", "--edition=2021", "--crate-type=lib", "--emit=metadata",
                        "-A", "dead_code", *flags, str(probe), "-o", str(Path(folder) / "picker.rmeta"),
                    )
                    self.assertEqual(result.returncode, 0, "mobile migration picker requires a desktop crate")


if __name__ == "__main__":
    unittest.main()
