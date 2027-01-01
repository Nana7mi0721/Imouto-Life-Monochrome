#!/usr/bin/env python3
"""Offline contracts for the development CI jobs. No runner SDKs required."""

from __future__ import annotations

import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import textwrap
import unittest


ROOT = Path(__file__).resolve().parents[1]
CI = ROOT / ".github/workflows/ci.yml"
CHECKOUT = "actions/checkout"
RUST = "dtolnay/rust-toolchain"
CACHE = "actions/cache"
PYTHON = "actions/setup-python"
PINS = {
    CHECKOUT: "11d5960a326750d5838078e36cf38b85af677262",
    RUST: "e3de266d830a87de7ef0d2a8fd0427848d6e58f1",
    CACHE: "0057852bfaa89a56745cba8c7296529d2fc39830",
    PYTHON: "a26af69be951a213d495a4c3e4e4022e16d87065",
}


def fields(block: str) -> dict:
    """Read only the indented mappings, named steps and literal scripts used by ci.yml."""
    result = {}
    for section in re.split(r"\n(?=\S)", block.strip("\n")):
        header, _, body = section.partition("\n")
        match = re.fullmatch(r"([\w-]+):(?: (.+))?", header)
        if not match or match[1] in result:
            raise ValueError(f"Unsupported or duplicate CI field: {header}")
        key, value = match.groups()
        nested = textwrap.dedent(body.rstrip())
        if value == "|":
            result[key] = nested
        elif value:
            if nested:
                raise ValueError(f"Unexpected continuation of {key}")
            result[key] = value.partition(" #")[0]
        elif key == "steps":
            steps = re.split(r"(?m)^- ", nested)
            if steps[0] or len(steps) == 1:
                raise ValueError("Expected a list of CI steps")
            result[key] = [fields(textwrap.dedent("  " + step)) for step in steps[1:]]
        else:
            result[key] = fields(nested)
    return result


class PlatformCiTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.text = CI.read_text(encoding="utf-8")
        cls.workflow = fields(cls.text)
        cls.jobs = cls.workflow["jobs"]

    def plan(self, job):
        return [s["uses"].split("@")[0] if "uses" in s else s["run"]
                for s in self.jobs[job]["steps"]]

    def inputs(self, job, action):
        (options,) = [s["with"] for s in self.jobs[job]["steps"]
                      if s.get("uses", "").startswith(action + "@")]
        return options

    def test_independent_read_only_jobs_and_isolated_data(self):
        self.assertEqual(set(self.workflow), {"name", "on", "permissions", "env", "jobs"})
        self.assertEqual(self.workflow["on"], {event: {"branches": "[ master, main ]"}
                                               for event in ("push", "pull_request")})
        self.assertEqual(self.workflow["permissions"], {"contents": "read"})
        self.assertEqual(self.workflow["env"], {
            "CARGO_TERM_COLOR": "always",
            "WOLF_DATA_ROOT": "${{ github.workspace }}/work/out/no-data-for-tests",
            "WOLF_GAME_DIR": "${{ github.workspace }}/work/out/no-such-game",
        })
        self.assertEqual({key: job["runs-on"] for key, job in self.jobs.items()}, {
            "check-and-test": "windows-latest",
            "linux-check": "ubuntu-latest",
            "macos-check": "macos-15",
            "android-check": "ubuntu-latest",
            "ios-check": "macos-15",
            "ohos-check": "ubuntu-latest",
            "tooling-and-audit": "ubuntu-latest",
        })
        for key, job in self.jobs.items():
            with self.subTest(job=key):
                allowed = {"name", "runs-on", "steps"}
                if key == "macos-check":
                    allowed.add("env")
                    self.assertEqual(job["env"], {"MACOSX_DEPLOYMENT_TARGET": '"11.0"'})
                self.assertEqual(set(job), allowed)
                self.assertEqual(self.inputs(key, CHECKOUT), {"persist-credentials": "false"})
                for step in job["steps"]:
                    if "uses" in step:
                        self.assertEqual(set(step), {"name", "uses", "with"})
                        action, pin = step["uses"].split("@")
                        self.assertIn(action, PINS)
                        self.assertEqual(pin, PINS[action])
                    else:
                        self.assertEqual(set(step), {"name", "run"})

    def test_no_signing_publishing_or_private_inputs(self):
        self.assertNotRegex(self.text, r"(?i)\b(?:secrets|github\.token|gh\s+(?:release|workflow)|"
                                       r"xcodebuild|codesign|apksigner|assemble\w*|bundleRelease|"
                                       r"workflow_dispatch|upload-artifact|publish)\b|"
                                       r"IMOUTO_KEY|KEYSTORE|--release|release-dist|work/Data|"
                                       r"package-shell-|ios_inject_data|package_tui|git\s+(?:push|tag)")
        for job in ("check-and-test", "macos-check", "linux-check"):
            cache = self.inputs(job, CACHE)
            self.assertEqual(set(cache), {"key", "restore-keys", "path"})
            self.assertEqual(set(cache["path"].splitlines()), {
                "~/.cargo/registry/index/", "~/.cargo/registry/cache/", "~/.cargo/git/db/", "target/",
            })
            self.assertIn("${{ runner.arch }}", cache["key"])

    def test_windows_workspace_gates(self):
        self.assertEqual(self.inputs("check-and-test", RUST),
                         {"toolchain": "stable", "components": "clippy, rustfmt"})
        self.assertEqual(self.plan("check-and-test"), [
            CHECKOUT, RUST, CACHE,
            "cargo fmt --all -- --check",
            "cargo clippy --workspace --all-targets --locked -- -D warnings",
            "cargo test --workspace --locked --no-fail-fast -- --show-output",
        ])

    def test_ios_checks_only_the_device_library(self):
        self.assertEqual(self.inputs("ios-check", RUST),
                         {"toolchain": "stable", "targets": "aarch64-apple-ios"})
        self.assertEqual(self.plan("ios-check"), [
            CHECKOUT, RUST,
            "cargo check --target aarch64-apple-ios -p wolf-shell --lib --locked",
        ])

    def test_ohos_checks_only_the_device_library(self):
        self.assertEqual(self.inputs("ohos-check", RUST),
                         {"toolchain": "stable", "targets": "aarch64-unknown-linux-ohos"})
        self.assertEqual(self.plan("ohos-check"), [
            CHECKOUT, RUST,
            "cargo check --target aarch64-unknown-linux-ohos -p wolf-shell --lib --locked",
        ])

    def shell(self, script, *, cwd=ROOT, ok=True, **env):
        bash = shutil.which("bash")
        if os.name == "nt" and (git := shutil.which("git")):
            candidate = Path(git).parents[1] / "bin/bash.exe"
            if candidate.is_file():
                bash = str(candidate)
        if not bash:
            self.skipTest("Bash is required to exercise CI shell guards")
        prefix = 'cd "$(git rev-parse --show-toplevel)" && source tools/env.sh >/dev/null 2>&1 && cd "$1" || exit 1\n'
        proc = subprocess.run([bash, "-e", "-c", prefix + script, "ci-test", cwd.as_posix()],
                              cwd=ROOT, env={**os.environ, **env}, capture_output=True, text=True)
        self.assertEqual(proc.returncode == 0, ok, msg=proc.stderr)
        return proc.stdout.splitlines()

    def test_android_checks_ndk_and_compiles_kotlin_without_assembling(self):
        self.assertEqual(self.inputs("android-check", RUST), {
            "toolchain": "stable", "components": "clippy", "targets": "aarch64-linux-android",
        })
        *before, kotlin = self.plan("android-check")
        self.assertEqual(before, [CHECKOUT, RUST, "bash tools/build-shell-android.sh --check-only"])
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            wrapper = root / "platforms/android/gradlew"
            wrapper.parent.mkdir(parents=True)
            wrapper.write_bytes(b'#!/bin/sh\necho "$JAVA_HOME $IMOUTO_COMPILE_SDK $*"\n')
            wrapper.chmod(0o755)
            script = 'sdkmanager() { echo "sdk $*"; }\n' + kotlin
            options = dict(cwd=root, JAVA_HOME_17_X64="jdk17", ANDROID_HOME="sdk")
            command = "-p platforms/android --no-daemon :app:compileDebugKotlin"
            self.assertEqual(self.shell(script, **options), ["sdk platforms;android-35", f"jdk17 35 {command}"])
            for sdk in (36, 35):
                jar = root / f"sdk/platforms/android-{sdk}/android.jar"
                jar.parent.mkdir(parents=True)
                jar.touch()
                self.assertEqual(self.shell(script, **options), [f"jdk17 {sdk} {command}"])

    def test_native_builds_and_synthetic_packaging_on_matching_hosts(self):
        for platform, arch, triple in (("linux", "x86_64", "x86_64-unknown-linux-gnu"),
                                       ("macos", "arm64", "aarch64-apple-darwin")):
            with self.subTest(platform=platform):
                job = platform + "-check"
                self.assertEqual(self.inputs(job, RUST), {"toolchain": "stable"})
                self.assertEqual(self.inputs(job, PYTHON), {"python-version": '"3.11"'})
                plan = self.plan(job)
                if platform == "linux":
                    self.assertEqual(plan.pop(1).splitlines(), [
                        "sudo apt-get update",
                        "sudo apt-get install -y --no-install-recommends libasound2-dev libudev-dev pkg-config",
                    ])
                    plan.remove(self.portal_guard())
                host = plan[3]
                self.assertEqual(plan, [
                    CHECKOUT, RUST, CACHE, host,
                    f"cargo check -p wolf-shell --all-targets --locked --target {triple}",
                    f"cargo build -p wolf-shell --bin wolf-shell --locked --target {triple}",
                    f"cargo test -p wolf-shell --lib --locked --target {triple} -- --show-output",
                    PYTHON, f"python3 tools/package/test_package_shell_{platform}.py -v",
                ])
                script = 'uname() { echo "$ARCH"; }\nrustc() { echo "host: $HOST_TRIPLE"; }\n' + host
                self.shell(script, ARCH=arch, HOST_TRIPLE=triple)
                self.shell(script, ARCH="other", HOST_TRIPLE=triple, ok=False)
                self.shell(script, ARCH=arch, HOST_TRIPLE="other", ok=False)

    def portal_guard(self):
        (guard,) = [s["run"] for s in self.jobs["linux-check"]["steps"]
                    if s["name"] == "Require xdg-portal without GTK"]
        return guard

    def test_linux_dependency_gate_rejects_gtk_and_missing_portal(self):
        script = 'cargo() { echo "$*" >&2; echo "$TREE"; }\n' + self.portal_guard()
        self.assertIn("cargo tree --locked --color never -p wolf-shell --target x86_64-unknown-linux-gnu "
                      "--prefix none -e features", script)
        portal = 'rfd feature "xdg-portal"'
        self.shell(script, TREE=portal)
        self.shell(script, TREE="rfd v0.17.2", ok=False)
        self.shell(script, TREE=portal + "\ngtk-sys v0.18.0", ok=False)

    def test_tooling_discovery_audit_and_mobile_redlines(self):
        self.assertEqual(self.inputs("tooling-and-audit", PYTHON), {"python-version": '"3.11"'})
        *before, guard = self.plan("tooling-and-audit")
        self.assertEqual(before, [
            CHECKOUT, PYTHON,
            "python3 -m pip install --disable-pip-version-check pillow",
            "set -euo pipefail\nfind tools -name '*.sh' -print0 | xargs -0 -n 1 bash -n",
            'python3 -m unittest discover -s tools -p "test_*.py" -v\n'
            'python3 -m unittest discover -s tools/package -p "test_*.py" -v',
            "python3 tools/release_audit.py --repo-scan",
        ])
        android = 'android:screenOrientation="sensorLandscape"\n'
        ios = ("<string>UIInterfaceOrientationLandscapeLeft</string>\n"
               "<string>UIInterfaceOrientationLandscapeRight</string>\n"
               "<key>CADisableMinimumFrameDurationOnPhone</key>\n")
        ohos = '"orientation": "auto_rotation_landscape"\n'
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            manifest = root / "platforms/android/app/src/main/AndroidManifest.xml"
            plist = root / "platforms/ios/Info.plist"
            module = root / "platforms/harmony/entry/src/main/module.json5"
            manifest.parent.mkdir(parents=True)
            plist.parent.mkdir(parents=True)
            module.parent.mkdir(parents=True)
            cases = [
                (android, ios, ohos, True),
                ("", ios, ohos, False),
                (android * 2, ios, ohos, False),
                (android + 'android:screenOrientation="sensorPortrait"', ios, ohos, False),
                (android, ios + "UIInterfaceOrientationPortrait", ohos, False),
                (android, ios, "", False),
                (android, ios, ohos * 2, False),
                (android, ios, ohos + '"orientation": "portrait"\n', False),
                (android, ios, ohos + '"orientation": "auto_rotation_portrait"\n', False),
            ]
            cases.extend((android, ios.replace(item, ""), ohos, False) for item in ios.splitlines())
            for manifest_text, plist_text, module_text, valid in cases:
                with self.subTest(android=manifest_text, ios=plist_text, ohos=module_text):
                    manifest.write_bytes(manifest_text.encode())
                    plist.write_bytes(plist_text.encode())
                    module.write_bytes(module_text.encode())
                    self.shell(guard, cwd=root, ok=valid)


if __name__ == "__main__":
    unittest.main()
