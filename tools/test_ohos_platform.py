"""Real target configuration and dependency checks for the OHOS boundary."""

from __future__ import annotations

import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]
TARGET = "aarch64-unknown-linux-ohos"
OHOS_APP_ICONS = (
    ROOT / "platforms/harmony/AppScope/resources/base/media/app_icon.png",
    ROOT / "platforms/harmony/entry/src/main/resources/base/media/icon.png",
    ROOT / "platforms/harmony/entry/src/main/resources/base/media/startIcon.png",
)
SOURCE_APP_ICON = ROOT / "platforms/ios/Assets.xcassets/AppIcon.appiconset/AppIcon-1024.png"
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

    def test_ohos_app_icons_are_opaque_and_high_res(self) -> None:
        png_sig = b"\x89PNG\r\n\x1a\n"
        try:
            from PIL import Image, ImageStat
        except ImportError:
            Image = None
            ImageStat = None

        src_mean = None
        if Image is not None and SOURCE_APP_ICON.is_file():
            with Image.open(SOURCE_APP_ICON) as src:
                src_mean = ImageStat.Stat(src.convert("RGB")).mean

        for icon_path in OHOS_APP_ICONS:
            with self.subTest(icon=str(icon_path.relative_to(ROOT))):
                self.assertTrue(icon_path.is_file(), f"missing icon: {icon_path}")
                data = icon_path.read_bytes()
                self.assertGreater(len(data), 5058, "icon still matches tiny placeholder size")
                self.assertTrue(data.startswith(png_sig), "not a valid PNG signature")
                self.assertGreaterEqual(len(data), 33, "truncated PNG header")
                ihdr_len, ihdr_type = struct.unpack(">I4s", data[8:16])
                self.assertEqual(ihdr_type, b"IHDR", "first PNG chunk must be IHDR")
                self.assertEqual(ihdr_len, 13, "unexpected IHDR chunk length")
                width, height, _bit_depth, color_type = struct.unpack(">IIBB", data[16:26])
                self.assertEqual(width, height, f"icon must be square, got {width}x{height}")
                self.assertGreaterEqual(width, 256, f"icon resolution too low: {width}x{height}")
                # PNG color types: 0=grayscale, 2=RGB (opaque without tRNS); 3=indexed, 4=gray+alpha, 6=RGBA.
                has_trns = False
                offset = 8
                while offset + 8 <= len(data):
                    chunk_len, chunk_type = struct.unpack(">I4s", data[offset:offset + 8])
                    if chunk_type == b"tRNS":
                        has_trns = True
                        break
                    if chunk_type == b"IEND":
                        break
                    offset += 12 + chunk_len
                if Image is not None:
                    with Image.open(icon_path) as img:
                        self.assertEqual(img.size, (width, height))
                        if img.mode in ("RGB", "L"):
                            self.assertFalse(has_trns, f"unexpected tRNS transparency chunk in {img.mode} PNG")
                        elif img.mode in ("RGBA", "LA", "P"):
                            alpha_min, _ = img.convert("RGBA").getchannel("A").getextrema()
                            self.assertEqual(alpha_min, 255, f"icon contains transparent pixel (min alpha={alpha_min})")
                        else:
                            self.fail(f"unsupported PNG mode: {img.mode}")
                        if src_mean is not None:
                            icon_mean = ImageStat.Stat(img.convert("RGB")).mean
                            max_diff = max(abs(a - b) for a, b in zip(icon_mean, src_mean))
                            self.assertLess(
                                max_diff, 5.0,
                                f"icon average RGB {icon_mean} diverges from source {src_mean}",
                            )
                else:
                    self.assertIn(color_type, (0, 2), f"expected opaque PNG color type 0 or 2, got {color_type}")
                    self.assertFalse(has_trns, "unexpected tRNS transparency chunk")


class OhosArkTsHostContractTests(unittest.TestCase):
    INDEX_ETS = ROOT / "platforms/harmony/entry/src/main/ets/pages/Index.ets"
    SAVE_TRANSFER_RS = ROOT / "crates/wolf-shell/src/save_transfer.rs"

    def setUp(self) -> None:
        self.text = self.INDEX_ETS.read_text(encoding="utf-8")

    def test_document_picker_does_not_use_bare_suffix_filters(self) -> None:
        self.assertIn("selectMode: picker.DocumentSelectMode.FILE", self.text)
        self.assertIn("maxSelectNumber: 1", self.text)
        self.assertNotIn("fileSuffixFilters: ['.sav'", self.text)
        self.assertNotIn("fileSuffixFilters: ['.zip'", self.text)
        self.assertNotRegex(self.text, r"fileSuffixFilters\s*:")

    def test_import_copy_enforces_rust_max_archive_bytes(self) -> None:
        rs = self.SAVE_TRANSFER_RS.read_text(encoding="utf-8")
        m_rs = re.search(
            r"pub\s+const\s+MAX_ARCHIVE_BYTES\s*:\s*usize\s*=\s*(\d+)\s*\*\s*(\d+)\s*\*\s*(\d+)\s*;",
            rs,
        )
        self.assertIsNotNone(m_rs, "MAX_ARCHIVE_BYTES not found in save_transfer.rs")
        rs_limit = int(m_rs.group(1)) * int(m_rs.group(2)) * int(m_rs.group(3))

        m_ets = re.search(
            r"const\s+MAX_ARCHIVE_BYTES\s*:\s*number\s*=\s*(\d+)\s*\*\s*(\d+)\s*\*\s*(\d+)\s*;",
            self.text,
        )
        self.assertIsNotNone(m_ets, "MAX_ARCHIVE_BYTES not found in Index.ets")
        ets_limit = int(m_ets.group(1)) * int(m_ets.group(2)) * int(m_ets.group(3))

        self.assertEqual(ets_limit, rs_limit)
        self.assertIn("totalBytes > maxBytes", self.text)
        self.assertIn("ERR_FILE_TOO_LARGE", self.text)
        self.assertIn("copyFileDescriptors(srcFile.fd, dstFile.fd, MAX_ARCHIVE_BYTES)", self.text)

    def test_status_polling_stops_on_error(self) -> None:
        self.assertRegex(
            self.text,
            r"currentStage\s*===\s*'error'[\s\S]{0,80}this\.clearPollTimer\(\)",
        )
        self.assertRegex(
            self.text,
            r"this\.stage\s*===\s*'error'[\s\S]{0,80}this\.clearPollTimer\(\)",
        )
        self.assertIn("if (currentStage !== 'error')", self.text)

    def test_import_and_export_guard_paths_and_symlinks(self) -> None:
        self.assertIn("ensureDirectoryNoSymlink(importDir)", self.text)
        self.assertIn("assertNoSymlinkForCreate(candidatePath)", self.text)
        self.assertIn("fileIo.OpenMode.NOFOLLOW", self.text)
        self.assertIn("fileIo.lstatSync", self.text)
        self.assertIn("isSymbolicLink()", self.text)
        self.assertIn("isValidExportStagedPath(stagedPath, abilityContext.cacheDir, abilityContext.filesDir)", self.text)
        self.assertIn("export_tmp/", self.text)
        self.assertIn("saf_export_pending.tmp", self.text)
        self.assertIn("part === '..'", self.text)
        self.assertIn("if (stagedPathValid)", self.text)
        self.assertIn("assertRegularFileNoSymlink(stagedPath)", self.text)
        self.assertNotRegex(
            self.text,
            r"Missing UIAbilityContext[\s\S]{0,200}unlinkBestEffort",
        )


if __name__ == "__main__":
    unittest.main()
