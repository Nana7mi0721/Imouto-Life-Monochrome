#!/usr/bin/env python3
"""Offline contract tests for platforms/ios project files and ios-shell-unsigned.yml."""

from __future__ import annotations

import json
import plistlib
import re
import shutil
import struct
import subprocess
import unittest
from pathlib import Path

from metal_test_summary import GPU_SUITES, counts

try:
    import yaml
except ImportError:  # pragma: no cover - exercised on stdlib-only Python
    yaml = None

REPO_ROOT = Path(__file__).resolve().parent.parent
IOS_SHELL_DIR = REPO_ROOT / "platforms" / "ios"
WORKFLOW_PATH = REPO_ROOT / ".github" / "workflows" / "ios-shell-unsigned.yml"


class IosShellProjectTests(unittest.TestCase):
    def test_metal_run_distinguishes_skipped_gpu_cases_from_passes(self) -> None:
        workflow = WORKFLOW_PATH.read_text(encoding="utf-8")
        self.assertIn("--color never -- --nocapture --test-threads=1", workflow)
        self.assertIn("tools/metal_test_summary.py", workflow)
        self.assertIn("GITHUB_STEP_SUMMARY", workflow)
        self.assertIn('exit "$status"', workflow)
        self.assertLess(workflow.index("tools/metal_test_summary.py"),
                        workflow.index("bash tools/build-shell-ios.sh"))
        log = "".join(
            f"     Running tests/{suite}.rs (target/debug/deps/{suite}-abcd)\n"
            "running 5 tests\n"
            "test a ... skipping GPU test: no adapter\nok\n"
            "test b ... [wolf-render] selected backend=Metal adapter=mock\n"
            "skipping font-dependent test: no font\nok\n"
            "test c ... skipping Metal adapter check: unavailable\nok\n"
            "test d ... [wolf-render] selected backend=Metal adapter=mock\nok\n"
            "test e ... ignored\n"
            "test result: ok. 4 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out\n"
            for suite in GPU_SUITES
        )
        self.assertEqual(counts(log), {name: (1, 4) for name in GPU_SUITES})
        for bad in [log + log, log.split("test result:")[0], log.replace("4 passed", "2 passed")]:
            with self.assertRaises(ValueError):
                counts(bad)

    def test_info_plist_required_keys_and_orientation_contract(self) -> None:
        with (IOS_SHELL_DIR / "Info.plist").open("rb") as handle:
            plist = plistlib.load(handle)

        expected_landscape = [
            "UIInterfaceOrientationLandscapeLeft",
            "UIInterfaceOrientationLandscapeRight",
        ]
        self.assertEqual(plist["CFBundleExecutable"], "$(EXECUTABLE_NAME)")
        self.assertEqual(plist["CFBundleIdentifier"], "$(PRODUCT_BUNDLE_IDENTIFIER)")
        self.assertEqual(plist["CFBundleShortVersionString"], "$(MARKETING_VERSION)")
        self.assertEqual(plist["CFBundleVersion"], "$(CURRENT_PROJECT_VERSION)")
        self.assertEqual(plist["CFBundleIconName"], "AppIcon")
        self.assertTrue(plist["LSRequiresIPhoneOS"])
        self.assertEqual(plist["MinimumOSVersion"], "$(IPHONEOS_DEPLOYMENT_TARGET)")
        self.assertEqual(plist["UIRequiredDeviceCapabilities"], ["arm64", "metal"])
        self.assertIs(plist["CADisableMinimumFrameDurationOnPhone"], True)
        self.assertEqual(plist["UISupportedInterfaceOrientations"], expected_landscape)
        self.assertEqual(
            plist["UISupportedInterfaceOrientations~ipad"], expected_landscape
        )
        for orientations in (
            plist["UISupportedInterfaceOrientations"],
            plist["UISupportedInterfaceOrientations~ipad"],
        ):
            self.assertNotIn("UIInterfaceOrientationPortrait", orientations)
        self.assertIs(plist["UIStatusBarHidden"], True)
        self.assertIs(plist["UIViewControllerBasedStatusBarAppearance"], True)
        self.assertIs(plist["UIFileSharingEnabled"], True)
        self.assertIs(plist["LSSupportsOpeningDocumentsInPlace"], True)
        self.assertIsInstance(plist["UILaunchScreen"], dict)
        self.assertNotIn("UILaunchStoryboardName", plist)

    def test_project_yml_xcodegen_contract(self) -> None:
        raw_text = (IOS_SHELL_DIR / "project.yml").read_text(encoding="utf-8")
        self.assertNotIn("DEVELOPMENT_TEAM", raw_text)
        frameworks = (
            "IOSurface",
            "Metal",
            "QuartzCore",
            "UIKit",
            "Foundation",
            "CoreFoundation",
            "CoreGraphics",
            "CoreText",
            "AVFoundation",
            "AVFAudio",
            "AudioToolbox",
            "CoreAudio",
            "UniformTypeIdentifiers",
            "GameController",
        )
        if yaml is None:
            for token in (
                "name: ImoutoLife",
                'iOS: "15.0"',
                "type: application",
                "platform: iOS",
                "PRODUCT_BUNDLE_IDENTIFIER: com.inusuku.imoutolife",
                "PRODUCT_NAME: ImoutoLife",
                "INFOPLIST_FILE: Info.plist",
                "GENERATE_INFOPLIST_FILE: NO",
                "ASSETCATALOG_COMPILER_APPICON_NAME: AppIcon",
                "CLANG_CXX_LANGUAGE_STANDARD: c++17",
                "ARCHS: arm64",
                'TARGETED_DEVICE_FAMILY: "1,2"',
                "ONLY_ACTIVE_ARCH: NO",
                "-force_load",
                "$(WOLF_LIB_DIR)/libwolf_shell.a",
                "libwolf_shell.a",
            ):
                self.assertIn(token, raw_text)
            self.assertNotIn("-framework", raw_text)
            for framework in frameworks:
                self.assertIn(f"sdk: {framework}.framework", raw_text)
            return
        spec = yaml.safe_load(raw_text)
        self.assertEqual(spec["name"], "ImoutoLife")
        self.assertEqual(spec["options"]["deploymentTarget"]["iOS"], "15.0")

        target = spec["targets"]["ImoutoLife"]
        self.assertEqual(target["type"], "application")
        self.assertEqual(target["platform"], "iOS")
        self.assertEqual(target["deploymentTarget"], "15.0")
        self.assertIn("Sources", target["sources"])
        self.assertIn("Assets.xcassets", target["sources"])

        base = target["settings"]["base"]
        self.assertEqual(base["PRODUCT_BUNDLE_IDENTIFIER"], "com.inusuku.imoutolife")
        self.assertEqual(base["PRODUCT_NAME"], "ImoutoLife")
        self.assertEqual(base["INFOPLIST_FILE"], "Info.plist")
        self.assertIn(base["GENERATE_INFOPLIST_FILE"], (False, "NO"))
        self.assertEqual(base["IPHONEOS_DEPLOYMENT_TARGET"], "15.0")
        self.assertEqual(base["ASSETCATALOG_COMPILER_APPICON_NAME"], "AppIcon")
        self.assertIn(base["CLANG_ENABLE_OBJC_ARC"], (True, "YES"))
        self.assertEqual(base["CLANG_CXX_LANGUAGE_STANDARD"], "c++17")
        self.assertEqual(base["ARCHS"], "arm64")
        self.assertEqual(str(base["TARGETED_DEVICE_FAMILY"]), "1,2")
        self.assertNotIn("DEVELOPMENT_TEAM", base)
        self.assertNotIn("DEVELOPMENT_TEAM", raw_text)

        lib_search = " ".join(base["LIBRARY_SEARCH_PATHS"])
        self.assertIn("$(inherited)", lib_search)
        self.assertIn("$(WOLF_LIB_DIR)", lib_search)
        ldflags = " ".join(base["OTHER_LDFLAGS"])
        self.assertIn("-force_load", ldflags)
        self.assertIn("$(WOLF_LIB_DIR)/libwolf_shell.a", ldflags)
        self.assertIn("-lc++", ldflags)
        self.assertIn("$(inherited)", ldflags)
        self.assertNotIn("-framework", ldflags)
        for framework in frameworks:
            self.assertIn(
                {"sdk": f"{framework}.framework"}, target["dependencies"]
            )

        debug_cfg = target["settings"]["configs"]["Debug"]
        self.assertIn(debug_cfg["ONLY_ACTIVE_ARCH"], (True, "YES"))
        release_cfg = target["settings"]["configs"]["Release"]
        self.assertIn(release_cfg["ONLY_ACTIVE_ARCH"], (False, "NO"))
        self.assertIn("ImoutoLife", spec["schemes"])
        self.assertIn("MARKETING_VERSION", spec["settings"]["base"])
        self.assertIn("CURRENT_PROJECT_VERSION", spec["settings"]["base"])

    def test_icon_png_is_1024_rgb_without_alpha_and_json_valid(self) -> None:
        icon_dir = IOS_SHELL_DIR / "Assets.xcassets" / "AppIcon.appiconset"
        png_path = icon_dir / "AppIcon-1024.png"
        data = png_path.read_bytes()
        self.assertEqual(data[:8], b"\x89PNG\r\n\x1a\n")
        width, height, depth, color_type = struct.unpack(">IIBB", data[16:26])
        self.assertEqual((width, height), (1024, 1024))
        self.assertEqual(depth, 8)
        self.assertEqual(color_type, 2, "iOS marketing icon must be RGB without alpha")

        icon_meta = json.loads((icon_dir / "Contents.json").read_text(encoding="utf-8"))
        self.assertEqual(icon_meta["info"]["version"], 1)
        images = icon_meta["images"]
        self.assertEqual(len(images), 1)
        self.assertEqual(images[0]["idiom"], "universal")
        self.assertEqual(images[0]["platform"], "ios")
        self.assertEqual(images[0]["size"], "1024x1024")
        self.assertEqual(images[0]["filename"], "AppIcon-1024.png")

        root_meta = json.loads(
            (IOS_SHELL_DIR / "Assets.xcassets" / "Contents.json").read_text(
                encoding="utf-8"
            )
        )
        self.assertEqual(root_meta["info"], {"version": 1, "author": "xcode"})

        xcodeprojs = [p for p in IOS_SHELL_DIR.rglob("*") if p.suffix in (".xcodeproj", ".pbxproj")]
        self.assertEqual(xcodeprojs, [])

    def test_objc_bridge_and_picker_contracts(self) -> None:
        main_m = (IOS_SHELL_DIR / "Sources" / "main.m").read_text(encoding="utf-8")
        self.assertIn("prepareHostIntegration", main_m)
        self.assertIn("wolf_shell_ios_main()", main_m)
        self.assertNotIn("UIApplicationMain", main_m)
        self.assertIn("@autoreleasepool", main_m)

        header = (IOS_SHELL_DIR / "Sources" / "WolfIosHostBridge.h").read_text(
            encoding="utf-8"
        )
        for proto in (
            "int wolf_shell_ios_main(void);",
            "void wolf_ios_set_safe_area_insets(int left, int top, int right, int bottom);",
            "void wolf_ios_notify_lifecycle(int state);",
            "void wolf_ios_notify_audio_interruption(bool began, bool should_resume);",
            "void wolf_ios_notify_audio_route_lost(void);",
            "void wolf_ios_picker_result(uint64_t request_id, const char *path, int status);",
            "void wolf_ios_present_import_picker(uint64_t request_id);",
            "void wolf_ios_present_export_picker(const char *source_path, const char *suggested_name, uint64_t request_id);",
            "void wolf_ios_cancel_picker(void);",
        ):
            self.assertIn(proto, header)
        self.assertIn("extern \"C\"", header)
        self.assertIn("#include <stdbool.h>", header)
        self.assertIn("#include <stdint.h>", header)
        self.assertIn("@interface WolfIosHostBridge : NSObject", header)

        bridge = (IOS_SHELL_DIR / "Sources" / "WolfIosHostBridge.m").read_text(
            encoding="utf-8"
        )
        self.assertNotIn("+ (void)load", bridge)
        prep_match = re.search(
            r"\+ \(void\)prepareHostIntegration \{(?P<body>.*?)\n\}",
            bridge,
            re.DOTALL,
        )
        self.assertIsNotNone(prep_match)
        prep_body = prep_match.group("body")  # type: ignore[union-attr]
        self.assertNotIn("UIApplication.sharedApplication", prep_body)
        self.assertNotIn("[AVAudioSession sharedInstance]", prep_body)

        for token in (
            "UIApplicationWillResignActiveNotification",
            "UIApplicationDidEnterBackgroundNotification",
            "UIApplicationWillEnterForegroundNotification",
            "UIApplicationDidBecomeActiveNotification",
            "UIApplicationDidReceiveMemoryWarningNotification",
            "UIApplicationDidFinishLaunchingNotification",
            "AVAudioSessionInterruptionNotification",
            "AVAudioSessionRouteChangeNotification",
            "AVAudioSessionMediaServicesWereResetNotification",
            "AVAudioSessionCategoryAmbient",
            "AVAudioSessionInterruptionOptionShouldResume",
            "AVAudioSessionRouteChangeReasonOldDeviceUnavailable",
            "wolf_ios_notify_lifecycle(0)",
            "wolf_ios_notify_lifecycle(1)",
            "wolf_ios_notify_lifecycle(2)",
            "wolf_ios_notify_lifecycle(3)",
            "wolf_ios_notify_lifecycle(4)",
            "wolf_ios_notify_audio_interruption(true, false)",
            "wolf_ios_notify_audio_interruption(false, shouldResume",
            "wolf_ios_notify_audio_route_lost()",
            "wolf_ios_set_safe_area_insets(",
            "safeAreaInsetsDidChange",
            "method_exchangeImplementations",
            "WinitUIViewController",
            "prefersHomeIndicatorAutoHidden",
            "preferredScreenEdgesDeferringSystemGestures",
            "idleTimerDisabled = YES",
            "ImoutoLife-import-",
            "ImoutoLife-export-",
        ):
            self.assertIn(token, bridge)

        picker = (IOS_SHELL_DIR / "Sources" / "WolfIosFilePicker.mm").read_text(
            encoding="utf-8"
        )
        self.assertNotIn("wolf_gdext_ios_picker_result", picker)
        for symbol in (
            'extern "C" void wolf_ios_present_import_picker(uint64_t request_id)',
            'extern "C" void wolf_ios_present_export_picker(',
            'extern "C" void wolf_ios_cancel_picker(void)',
        ):
            self.assertIn(symbol, picker)
        self.assertIn("wolf_ios_picker_result(self.requestId", picker)
        self.assertIn("initForOpeningContentTypes", picker)
        self.assertIn("UTTypeData", picker)
        self.assertIn("asCopy:YES", picker)
        self.assertNotIn("asCopy:NO", picker)
        self.assertNotIn("didPickDocumentAtURL:", picker)
        self.assertIn("initForExportingURLs", picker)
        self.assertIn("ImoutoLife-import-", picker)
        self.assertIn("ImoutoLife-export-", picker)
        self.assertIn("O_RDONLY | O_NOFOLLOW | O_CLOEXEC", picker)
        self.assertIn("64ULL * 1024ULL * 1024ULL", picker)
        self.assertIn("WolfStreamCopyFile", picker)
        self.assertIn("presentationControllerDidDismiss", picker)
        self.assertIn("documentPickerWasCancelled", picker)
        self.assertIsNone(
            re.search(r"\[(?:[A-Za-z_][A-Za-z0-9_.]*\s+)?(?:retain|release|autorelease)\]", picker)
        )


class IosShellWorkflowTests(unittest.TestCase):
    def test_workflow_matches_local_candidate(self) -> None:
        text = WORKFLOW_PATH.read_text(encoding="utf-8")
        self.assertIn("run-name: ios-shell-unsigned ${{ inputs.request_id }} "
                      "${{ inputs.version }} ${{ inputs.build_number }}", text)
        self.assertIn("EXPECTED_SHA: ${{ inputs.expected_sha }}", text)
        self.assertIn('test "$GITHUB_SHA" = "$EXPECTED_SHA"', text)
        self.assertIn('test "$(git rev-parse HEAD)" = "$EXPECTED_SHA"', text)
        build = text.index("bash tools/build-shell-ios.sh")
        for assignment in ("IMOUTO_BUILD_ID=imouto/$EXPECTED_SHA/$VERSION/",
                           "IMOUTO_IOS_BUILD_NUMBER=$BUILD_NUMBER"):
            self.assertLess(text.index(assignment), build)
        package = (REPO_ROOT / "tools/package-shell-ios.sh").read_text(encoding="utf-8")
        self.assertIn('BUILD_NUMBER="$IMOUTO_IOS_BUILD_NUMBER"', package)
        self.assertIn('CURRENT_PROJECT_VERSION="$BUILD_NUMBER"', package)

    def test_workflow_structure_pins_and_steps(self) -> None:
        text = WORKFLOW_PATH.read_text(encoding="utf-8")
        if yaml is None:
            self.assertIn("workflow_dispatch:", text)
            self.assertIsNone(
                re.search(r"(?m)^  (push|pull_request|schedule|workflow_run):", text)
            )
            self.assertIn("runs-on: macos-15", text)
            self.assertIn("contents: read", text)
            self.assertIn("inputs.request_id", text)
            self.assertIn("rustup target add aarch64-apple-ios", text)
            self.assertIn("WOLF_RENDER_BACKEND=metal cargo test -p wolf-render", text)
            self.assertIn("bash tools/build-shell-ios.sh", text)
            self.assertIn("bash tools/package-shell-ios.sh", text)
            self.assertIn('--out-dir "dist/${META_VERSION}/ios"', text)
            self.assertIn("--platform ios-shell", text)
            self.assertIn(
                "name: ImoutoLife-${{ steps.version.outputs.version }}-shell-ios-arm64-unsigned",
                text,
            )
            self.assertIn("SHA256SUMS.txt", text)
            self.assertIn("if-no-files-found: error", text)
            for pin in (
                "actions/checkout@11d5960a326750d5838078e36cf38b85af677262",
                "actions/setup-python@a26af69be951a213d495a4c3e4e4022e16d87065",
                "dtolnay/rust-toolchain@e3de266d830a87de7ef0d2a8fd0427848d6e58f1",
                "actions/cache@0057852bfaa89a56745cba8c7296529d2fc39830",
                "actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02",
            ):
                self.assertIn(pin, text)
            for uses_line in re.findall(r"(?m)^\s*uses:\s*(\S+)", text):
                self.assertRegex(uses_line, r"@[0-9a-f]{40}$")
            self.assertNotIn("gh release", text)
            self.assertNotIn("softprops/action-gh-release", text)
            self.assertNotIn("continue-on-error: true", text)
            self.assertNotIn("components: clippy, rustfmt", text)
            self.assertIn("target/debug/", text)
            self.assertIn("target/aarch64-apple-ios/", text)
            self.assertNotRegex(text, r"(?m)^\s*target/\s*$")

            bash = shutil.which("bash")
            if bash and not re.search(r"system32|sysnative|windowsapps", bash, re.I):
                blocks = re.findall(
                    r"(?m)^        run: \|\n((?:          [^\n]*\n|\n)+)", text
                )
                self.assertGreaterEqual(len(blocks), 4)
                for block in blocks:
                    script = "\n".join(
                        line[10:] if line.startswith("          ") else line
                        for line in block.splitlines()
                    )
                    normalized = re.sub(r"\$\{\{.*?\}\}", "dummy", script)
                    proc = subprocess.run(
                        [bash, "-n"],
                        input=normalized,
                        text=True,
                        capture_output=True,
                        check=False,
                    )
                    self.assertEqual(proc.returncode, 0, msg=proc.stderr)
            return

        doc = yaml.safe_load(text)
        trigger = doc.get("on", doc.get(True))
        self.assertIsNotNone(trigger)
        self.assertEqual(set(trigger.keys()), {"workflow_dispatch"})
        inputs = trigger["workflow_dispatch"]["inputs"]
        self.assertEqual(set(inputs), {"version", "request_id", "expected_sha", "build_number"})
        self.assertTrue(all(value["required"] for value in inputs.values()))
        self.assertEqual(doc["permissions"]["contents"], "read")

        job = doc["jobs"]["build"]
        self.assertEqual(job["runs-on"], "macos-15")
        steps = job["steps"]
        uses_lines = [s["uses"] for s in steps if "uses" in s]
        self.assertTrue(all(re.search(r"@[0-9a-f]{40}$", u) for u in uses_lines), uses_lines)

        expected_pins = (
            "actions/checkout@11d5960a326750d5838078e36cf38b85af677262",
            "actions/setup-python@a26af69be951a213d495a4c3e4e4022e16d87065",
            "dtolnay/rust-toolchain@e3de266d830a87de7ef0d2a8fd0427848d6e58f1",
            "actions/cache@0057852bfaa89a56745cba8c7296529d2fc39830",
            "actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02",
        )
        for pin in expected_pins:
            self.assertIn(pin, text)

        self.assertIn("inputs.request_id", text)
        self.assertIn("rustup target add aarch64-apple-ios", text)
        self.assertIn("xcodegen", text)
        self.assertIn("WOLF_RENDER_BACKEND=metal cargo test -p wolf-render", text)
        self.assertIn("bash tools/build-shell-ios.sh", text)
        self.assertIn("bash tools/package-shell-ios.sh", text)
        self.assertIn('--out-dir "dist/${META_VERSION}/ios"', text)
        self.assertIn("--platform ios-shell", text)
        self.assertIn(
            "name: ImoutoLife-${{ steps.version.outputs.version }}-shell-ios-arm64-unsigned",
            text,
        )
        self.assertIn("SHA256SUMS.txt", text)
        self.assertIn("if-no-files-found: error", text)
        self.assertNotIn("continue-on-error: true", text)
        self.assertNotIn("gh release", text)
        self.assertNotIn("softprops/action-gh-release", text)
        self.assertNotIn("refs/tags", text)
        self.assertNotIn("components: clippy, rustfmt", text)

        cache_steps = [
            s
            for s in steps
            if str(s.get("uses", "")).startswith("actions/cache@")
        ]
        self.assertEqual(len(cache_steps), 3)
        cache_paths = [str(s["with"]["path"]).strip() for s in cache_steps]
        cache_keys = [str(s["with"]["key"]) for s in cache_steps]
        self.assertEqual(len(set(cache_keys)), 3)
        self.assertTrue(any("~/.cargo/registry/" in p and "target/" not in p for p in cache_paths))
        self.assertIn("target/debug/", cache_paths)
        self.assertIn("target/aarch64-apple-ios/", cache_paths)
        self.assertFalse(any(p == "target/" for p in cache_paths))

        self.assertFalse(
            (REPO_ROOT / ".github" / "workflows" / "ios-unsigned.yml").exists(),
            "legacy Godot ios-unsigned.yml should remain archived/removed",
        )

        bash = shutil.which("bash")
        if bash and not re.search(r"system32|sysnative|windowsapps", bash, re.I):
            for step in steps:
                script = step.get("run")
                if not isinstance(script, str):
                    continue
                normalized = re.sub(r"\$\{\{.*?\}\}", "dummy", script)
                proc = subprocess.run(
                    [bash, "-n"],
                    input=normalized,
                    text=True,
                    capture_output=True,
                    check=False,
                )
                self.assertEqual(
                    proc.returncode,
                    0,
                    msg=f"bash -n failed for step {step.get('name')}: {proc.stderr}",
                )


if __name__ == "__main__":
    unittest.main()
