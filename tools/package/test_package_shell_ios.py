#!/usr/bin/env python3
"""Offline unit and synthetic E2E tests for iOS shell build/package scripts."""

from __future__ import annotations

import hashlib
import os
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path

PACKAGE_DIR = Path(__file__).resolve().parent
REPO_ROOT = PACKAGE_DIR.parents[1]
TOOLS_DIR = REPO_ROOT / "tools"
BUILD_SCRIPT = TOOLS_DIR / "build-shell-ios.sh"
PACKAGE_SCRIPT = TOOLS_DIR / "package-shell-ios.sh"
AUDIT_SCRIPT = TOOLS_DIR / "release_audit.py"
INFO_PLIST_SRC = REPO_ROOT / "platforms" / "ios" / "Info.plist"

for entry in (str(TOOLS_DIR), str(PACKAGE_DIR)):
    if entry not in sys.path:
        sys.path.insert(0, entry)

import build_manifest  # noqa: E402
import ios_actions  # noqa: E402
import package_tui  # noqa: E402
from test_ios_inject_data import make_macho_arm64, make_staged_data, run_fixture_cli  # noqa: E402


def find_git_bash() -> str:
    found = package_tui.find_bash()
    if not found:
        raise unittest.SkipTest("Git Bash is required for shell script tests")
    return found


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


class PackageShellIosTests(unittest.TestCase):
    def setUp(self) -> None:
        scratch_root = REPO_ROOT / "work" / "out"
        scratch_root.mkdir(parents=True, exist_ok=True)
        self._temporary = tempfile.TemporaryDirectory(
            prefix="pkg-shell-ios-", dir=scratch_root
        )
        self.root = Path(self._temporary.name).resolve()
        self.bash = find_git_bash()

    def tearDown(self) -> None:
        self._temporary.cleanup()

    def _env(self) -> dict[str, str]:
        env = os.environ.copy()
        env["PYTHONUTF8"] = "1"
        env["PYTHONIOENCODING"] = "utf-8"
        env["PYTHON_BIN"] = sys.executable
        env.pop("WOLF_LIB_DIR", None)
        env.pop("IMOUTO_IOS_BUILD_NUMBER", None)
        env.pop("IMOUTO_BUILD_ID", None)
        return env

    def _run_bash(
        self, script: Path, args: list[str], *, env: dict[str, str] | None = None
    ) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [self.bash, str(script), *args],
            cwd=REPO_ROOT,
            env=env or self._env(),
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            check=False,
        )

    def _make_synthetic_app(
        self, name: str = "Synthetic.app", version: str = "0.1.5", build_number: str = "105"
    ) -> Path:
        app = self.root / f"{name}-{len(list(self.root.iterdir()))}" / "ImoutoLife.app"
        app.mkdir(parents=True)
        with INFO_PLIST_SRC.open("rb") as handle:
            plist = plistlib.load(handle)

        replacements = {
            "$(EXECUTABLE_NAME)": "ImoutoLife",
            "$(PRODUCT_BUNDLE_IDENTIFIER)": "com.inusuku.imoutolife",
            "$(PRODUCT_NAME)": "ImoutoLife",
            "$(MARKETING_VERSION)": version,
            "$(CURRENT_PROJECT_VERSION)": build_number,
            "$(IPHONEOS_DEPLOYMENT_TARGET)": "15.0",
        }

        def render(value: object) -> object:
            if isinstance(value, str):
                for key, replacement in replacements.items():
                    value = value.replace(key, replacement)
                return value
            if isinstance(value, list):
                return [render(item) for item in value]
            if isinstance(value, dict):
                return {k: render(v) for k, v in value.items()}
            return value

        with (app / "Info.plist").open("wb") as handle:
            plistlib.dump(render(plist), handle)
        (app / "ImoutoLife").write_bytes(make_macho_arm64())
        os.chmod(app / "ImoutoLife", 0o755)
        (app / "Assets.car").write_bytes(b"SYNTHETIC-ASSET-CATALOG")
        (app / ".DS_Store").write_bytes(b"SHOULD-BE-EXCLUDED")
        (app / "._Info.plist").write_bytes(b"APPLEDOUBLE-SHOULD-BE-EXCLUDED")
        return app

    def test_build_script_help_dry_run_and_argument_validation(self) -> None:
        for flag in ("--help", "-h"):
            res = self._run_bash(BUILD_SCRIPT, [flag])
            self.assertEqual(res.returncode, 0, msg=res.stderr)
            for opt in ("--profile", "--out-dir", "--check-only", "--dry-run", "--help"):
                self.assertIn(opt, res.stdout)

        dry = self._run_bash(BUILD_SCRIPT, ["--dry-run"])
        self.assertEqual(dry.returncode, 0, msg=dry.stderr)
        self.assertIn("cargo rustc --profile release-dist --target aarch64-apple-ios -p wolf-shell --lib --crate-type staticlib", dry.stdout)
        self.assertIn("libwolf_shell.a", dry.stdout)

        rel = self._run_bash(BUILD_SCRIPT, ["--profile", "release", "--dry-run"])
        self.assertEqual(rel.returncode, 0, msg=rel.stderr)
        self.assertIn("--profile release", rel.stdout)
        self.assertIn("/release/libwolf_shell.a", rel.stdout.replace("\\", "/"))

        dev_clippy = self._run_bash(
            BUILD_SCRIPT, ["--profile", "dev", "--check-only", "--dry-run"]
        )
        self.assertEqual(dev_clippy.returncode, 0, msg=dev_clippy.stderr)
        self.assertIn("cargo clippy -p wolf-shell --lib --target aarch64-apple-ios", dev_clippy.stdout)
        self.assertIn("-D warnings", dev_clippy.stdout)

        # ubuntu-latest tooling CI has rustup but lacks aarch64-apple-ios: --dry-run
        # must still succeed without side effects and report the planned target add.
        stub_dir = self.root / "missing-target-bin"
        stub_dir.mkdir()
        rustup_stub = stub_dir / "rustup"
        rustup_stub.write_text(
            "#!/usr/bin/env bash\n"
            "if [ \"${1:-}\" = \"target\" ] && [ \"${2:-}\" = \"list\" ]; then exit 0; fi\n"
            "exit 1\n",
            encoding="utf-8",
            newline="\n",
        )
        rustup_stub.chmod(0o755)
        env = self._env()
        env["PATH"] = str(stub_dir) + os.pathsep + env.get("PATH", "")
        missing_target = self._run_bash(BUILD_SCRIPT, ["--dry-run"], env=env)
        self.assertEqual(missing_target.returncode, 0, msg=missing_target.stderr)
        self.assertIn("rustup target add aarch64-apple-ios", missing_target.stdout)
        self.assertIn("dry-run: exiting without executing cargo", missing_target.stdout)

        for bad_args in (
            ["--profile", "bogus"],
            ["--profile"],
            ["--profile="],
            ["--unknown-option"],
        ):
            bad = self._run_bash(BUILD_SCRIPT, bad_args)
            self.assertNotEqual(bad.returncode, 0, msg=f"{bad_args} unexpectedly succeeded")

    def _stub_build(self, root: Path) -> tuple[Path, dict[str, str]]:
        tools = root / "tools"
        tools.mkdir(parents=True)
        script = tools / BUILD_SCRIPT.name
        shutil.copyfile(BUILD_SCRIPT, script)
        (root / "Cargo.toml").write_text('[workspace.package]\nversion = "1.2.3"\n',
                                         encoding="utf-8", newline="\n")
        (tools / "env.sh").write_text(
            r"""
uname() { echo Darwin; }
rustup() { [[ "$*" == "target list --installed" ]] && echo aarch64-apple-ios; }
if [[ "$0" == *build-shell-ios.sh ]]; then printf '%s\n' "$@" > build.args; fi
cargo() {
    printf '%s\n' "$1" >> cargo.calls
    [[ "$1" != clippy ]] || return 0
    [[ "$1" == rustc ]] || return 2
    local dir=target/aarch64-apple-ios/release-dist
    mkdir -p "$dir"
    printenv IMOUTO_BUILD_ID > "$dir/cargo.id"
    printf '%s\n' "$STUB_ARCH" > "$dir/libwolf_shell.a"
}
xcrun() {
    printf '%s\n' "$PWD" "$@" >> xcrun.args
    [[ $# == 4 && "$1" == lipo && -s "$2" && "$3" == -verify_arch ]] || return 2
    [[ $(<"$2") == "$4" ]]
}
""",
            encoding="utf-8",
            newline="\n",
        )
        env = self._env()
        env.pop("CARGO_TARGET_DIR", None)
        env["STUB_ARCH"] = "arm64"
        return script, env

    def test_build_script_verifies_arm64_before_copying_staticlib(self) -> None:
        for arch in ("arm64", "x86_64"):
            with self.subTest(arch=arch):
                root = self.root / f"iOS build {arch}"
                script, env = self._stub_build(root)
                env["STUB_ARCH"] = arch
                res = self._run_bash(script, ["--out-dir", "export"], env=env)
                log = root / "xcrun.args"
                self.assertTrue(log.is_file(), msg=res.stdout + res.stderr)
                cwd, *args = log.read_text(encoding="utf-8").splitlines()
                library = f"{cwd}/target/aarch64-apple-ios/release-dist/libwolf_shell.a"
                self.assertEqual(args, ["lipo", library, "-verify_arch", "arm64"])
                copied = root / "export" / "libwolf_shell.a"
                if arch == "arm64":
                    self.assertEqual(res.returncode, 0, msg=res.stdout + res.stderr)
                    self.assertEqual(copied.read_bytes(), b"arm64\n")
                else:
                    self.assertNotEqual(res.returncode, 0)
                    self.assertIn("static library is missing arm64", res.stderr)
                    self.assertFalse(copied.exists())

    def test_build_identity_reaches_cargo_and_conflicts_stop_before_compilation(self) -> None:
        head = build_manifest.git_sha(REPO_ROOT, clean=False)
        other = ("0" if head[0] != "0" else "1") + head[1:]
        candidate = f"imouto/{head}/0.2.0-rc1/"
        for case, args, inherited, expected in (
            ("workspace", [], "", f"imouto/{head}/1.2.3/"),
            ("explicit", ["--version", "0.2.0-rc1"], "", candidate),
            ("workflow", [], candidate, candidate),
            ("matching", ["--version=0.2.0-rc1"], candidate, candidate),
            ("stale commit", [], f"imouto/{other}/0.2.0-rc1/", None),
            ("stale version", ["--version", "0.2.0-rc2"], candidate, None),
        ):
            with self.subTest(case=case):
                root = self.root / case
                script, env = self._stub_build(root)
                if inherited:
                    env["IMOUTO_BUILD_ID"] = inherited
                result = self._run_bash(script, args, env=env)
                calls = root / "cargo.calls"
                if expected is None:
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("IMOUTO_BUILD_ID", result.stderr)
                    self.assertFalse(calls.exists())
                    self.assertFalse((root / "xcrun.args").exists())
                else:
                    self.assertEqual(result.returncode, 0, msg=result.stdout + result.stderr)
                    self.assertEqual(calls.read_text().splitlines(), ["rustc"])
                    identity = root / "target/aarch64-apple-ios/release-dist/cargo.id"
                    self.assertEqual(identity.read_text().splitlines(), [expected])

    def test_check_only_and_dry_run_do_not_invoke_lipo(self) -> None:
        for args in (["--dry-run"], ["--check-only"], ["--check-only", "--dry-run"]):
            with self.subTest(args=args):
                root = self.root / " ".join(args)
                script, env = self._stub_build(root)
                result = self._run_bash(script, args, env=env)
                self.assertEqual(result.returncode, 0, msg=result.stdout + result.stderr)
                self.assertFalse((root / "xcrun.args").exists())
                calls = root / "cargo.calls"
                if "--dry-run" in args:
                    self.assertFalse(calls.exists())
                else:
                    self.assertEqual(calls.read_text().splitlines(), ["clippy"])

    def test_local_packager_forwards_candidate_and_audits_reused_library_and_app(self) -> None:
        root = self.root / "local packaging"
        build, env = self._stub_build(root)
        package = build.parent / PACKAGE_SCRIPT.name
        shutil.copyfile(PACKAGE_SCRIPT, package)
        shutil.copyfile(AUDIT_SCRIPT, build.parent / AUDIT_SCRIPT.name)
        env["PYTHONPATH"] = os.pathsep.join((str(TOOLS_DIR), str(PACKAGE_DIR)))
        (root / "platforms" / "ios").mkdir(parents=True)
        for filename in ("project.yml", "Info.plist"):
            shutil.copyfile(INFO_PLIST_SRC.parent / filename, root / "platforms" / "ios" / filename)
        (root / "Fixture.xcodeproj").mkdir()
        app = self._make_synthetic_app(version="0.2.0", build_number="200")
        (app / "ImoutoLife").write_bytes(make_macho_arm64(source_id="stub"))
        shutil.copytree(app, root / "template")
        with (build.parent / "env.sh").open("a", encoding="utf-8", newline="\n") as stubs:
            stubs.write(r"""
stub_xcodebuild() {
    local arg lib="" app=derived/Build/Products/Release-iphoneos/ImoutoLife.app
    for arg in "$@"; do
        case "$arg" in WOLF_LIB_DIR=*) lib="${arg#*=}" ;; esac
    done
    mkdir -p "$app"
    cp -R template/. "$app"
    cat "$lib/cargo.id" >> "$app/ImoutoLife"
}
""")
        args = ["--skip-xcodegen", "--project", "Fixture.xcodeproj", "--xcodebuild",
                "stub_xcodebuild", "--derived-data", "derived", "--out-dir", "dist"]
        result = self._run_bash(package, [*args, "--version", "0.2.0-rc1"], env=env)
        self.assertEqual(result.returncode, 0, msg=result.stdout + result.stderr)
        build_args = (root / "build.args").read_text().splitlines()
        self.assertEqual(build_args[build_args.index("--version") + 1], "0.2.0-rc1")
        self.assertIn("IOS_SHELL_OK version=0.2.0-rc1 build=200", result.stdout)
        self.assertIn("RELEASE_AUDIT_OK", result.stdout)
        library = "target/aarch64-apple-ios/release-dist/libwolf_shell.a"
        prebuilt = "derived/Build/Products/Release-iphoneos/ImoutoLife.app"
        for reuse in (["--lib", library], ["--app-dir", prebuilt]):
            with self.subTest(reuse=reuse):
                stale = self._run_bash(package, [*args, "--version", "0.2.0-rc2", *reuse], env=env)
                self.assertNotEqual(stale.returncode, 0)
                self.assertIn("IMOUTO_BUILD_ID", stale.stderr)
                self.assertFalse((root / "dist/ImoutoLife-0.2.0-rc2-shell-ios-arm64-unsigned.ipa").exists())
        self.assertEqual((root / "cargo.calls").read_text().splitlines(), ["rustc"])

    def test_package_script_help_dry_run_and_version_validation(self) -> None:
        for flag in ("--help", "-h"):
            res = self._run_bash(PACKAGE_SCRIPT, [flag])
            self.assertEqual(res.returncode, 0, msg=res.stderr)
            for opt in (
                "--version",
                "--out-dir",
                "--lib",
                "--app-dir",
                "--from-app",
                "--derived-data",
                "--project",
                "--skip-build",
                "--skip-xcodegen",
                "--skip-xcodebuild",
                "--dry-run",
                "--help",
            ):
                self.assertIn(opt, res.stdout)

        dry_out = self.root / "dry-run-dist"
        dry = self._run_bash(
            PACKAGE_SCRIPT, ["--version", "0.1.5", "--out-dir", str(dry_out), "--dry-run"]
        )
        self.assertEqual(dry.returncode, 0, msg=dry.stderr)
        self.assertIn("xcodegen generate", dry.stdout)
        self.assertIn("xcodebuild", dry.stdout)
        self.assertIn("ImoutoLife-0.1.5-shell-ios-arm64-unsigned.ipa", dry.stdout)
        self.assertFalse(dry_out.exists(), "dry-run must not create output directory")

        for bad_version in ("../0.1.5", "0.1..5", "-1.0", "1.0/2", "1 2"):
            bad = self._run_bash(
                PACKAGE_SCRIPT,
                ["--version", bad_version, "--out-dir", str(self.root / "v"), "--dry-run"],
            )
            self.assertNotEqual(bad.returncode, 0, msg=f"accepted bad version {bad_version!r}")
        for bad_args in (["--version="], ["--version"], ["--bogus"]):
            bad = self._run_bash(PACKAGE_SCRIPT, bad_args)
            self.assertNotEqual(bad.returncode, 0)

    def test_synthetic_app_e2e_packaging_audit_and_real_injection(self) -> None:
        app = self._make_synthetic_app(version="0.1.5")
        out_dir = self.root / "dist-out"

        res = self._run_bash(
            PACKAGE_SCRIPT,
            [
                "--app-dir",
                str(app),
                "--skip-build",
                "--skip-xcodegen",
                "--version",
                "0.1.5",
                "--out-dir",
                str(out_dir),
            ],
        )
        self.assertEqual(res.returncode, 0, msg=f"{res.stdout}\n{res.stderr}")
        self.assertIn("RELEASE_AUDIT_OK", res.stdout)

        ipa = out_dir / "ImoutoLife-0.1.5-shell-ios-arm64-unsigned.ipa"
        sums = out_dir / "SHA256SUMS.txt"
        self.assertTrue(ipa.is_file())
        self.assertTrue(sums.is_file())
        raw_sums = sums.read_bytes()
        self.assertNotIn(b"\r", raw_sums)
        expected_line = f"{sha256_file(ipa)}  {ipa.name}\n".encode("utf-8")
        self.assertEqual(raw_sums, expected_line)

        with zipfile.ZipFile(ipa) as archive:
            self.assertIsNone(archive.testzip())
            infos = archive.infolist()
            names = [info.filename for info in infos]
            self.assertIn("Payload/", names)
            self.assertIn("Payload/ImoutoLife.app/", names)
            self.assertIn("Payload/ImoutoLife.app/ImoutoLife", names)
            self.assertIn("Payload/ImoutoLife.app/Info.plist", names)
            self.assertFalse(any("Data/" in n or n.endswith("/Data") for n in names))
            self.assertFalse(any("__MACOSX" in n or ".DS_Store" in n or "._" in n for n in names))
            for info in infos:
                self.assertEqual(info.create_system, 3)
                self.assertFalse(info.filename.startswith("/"))
                self.assertNotIn("\\", info.filename)
                self.assertNotIn("..", info.filename.split("/"))
            exe_info = archive.getinfo("Payload/ImoutoLife.app/ImoutoLife")
            self.assertEqual((exe_info.external_attr >> 16) & 0o777, 0o755)
            self.assertNotEqual((exe_info.external_attr >> 16) & 0o111, 0)
            plist_info = archive.getinfo("Payload/ImoutoLife.app/Info.plist")
            self.assertEqual((plist_info.external_attr >> 16) & 0o777, 0o644)
            packaged_plist = plistlib.loads(archive.read(plist_info))
            self.assertEqual(packaged_plist["CFBundleExecutable"], "ImoutoLife")
            self.assertEqual(packaged_plist["CFBundleIdentifier"], "com.inusuku.imoutolife")

        audit = subprocess.run(
            [sys.executable, str(AUDIT_SCRIPT), "--platform", "ios-shell", "--dist", str(out_dir)],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            check=False,
        )
        self.assertEqual(audit.returncode, 0, msg=audit.stdout + audit.stderr)
        self.assertIn("RELEASE_AUDIT_OK", audit.stdout)

        data_dir = make_staged_data(self.root / "clean-data")
        font = self.root / "font.otf"
        font.write_bytes(b"OTTO-SYNTHETIC-FONT")

        full_ipa = self.root / "injected" / "ImoutoLife-0.1.5-shell-ios-arm64-full.ipa"
        inject = run_fixture_cli(
            str(ipa), str(data_dir), "--out", str(full_ipa), "--font", str(font)
        )
        self.assertEqual(inject.returncode, 0, msg=inject.stdout + inject.stderr)
        self.assertIn("RELEASE_AUDIT_OK", inject.stdout)
        marker = f"executable_sha256={sha256_file(app / 'ImoutoLife')}"
        self.assertIn(marker, res.stdout)
        self.assertEqual(inject.stdout.count(marker), 2)

        with zipfile.ZipFile(full_ipa) as archive:
            names = archive.namelist()
            self.assertIn("Payload/ImoutoLife.app/Data/media.pak", names)
            self.assertIn("Payload/ImoutoLife.app/Data/BasicData/Game.dat", names)
            self.assertIn("Payload/ImoutoLife.app/Data/Save/System.sav", names)
            self.assertEqual(archive.read("Payload/ImoutoLife.app/Data/NotoSansCJKsc-Bold.otf"),
                             font.read_bytes())
            self.assertFalse(any(re.search(r"savedata.*\.sav", n, re.I) for n in names))
            exe_info = archive.getinfo("Payload/ImoutoLife.app/ImoutoLife")
            self.assertEqual(exe_info.create_system, 3)
            self.assertEqual((exe_info.external_attr >> 16) & 0o777, 0o755)

        previous = sha256_file(full_ipa)
        with self.assertRaisesRegex(ios_actions.IosActionsError, "retail template"):
            ios_actions.inject_into_ipa(ipa, data_dir, full_ipa, font=None, force=True)
        self.assertEqual(sha256_file(full_ipa), previous)

    def test_packager_rejects_game_data_and_sav_files_in_app(self) -> None:
        app_with_data = self._make_synthetic_app(name="WithData")
        (app_with_data / "Data" / "BasicData").mkdir(parents=True)
        (app_with_data / "Data" / "BasicData" / "Game.dat").write_bytes(b"COPYRIGHT")
        res = self._run_bash(
            PACKAGE_SCRIPT,
            [
                "--app-dir",
                str(app_with_data),
                "--version",
                "0.1.5",
                "--out-dir",
                str(self.root / "out-data"),
            ],
        )
        self.assertNotEqual(res.returncode, 0)
        self.assertIn("Data", res.stderr)

        app_with_sav = self._make_synthetic_app(name="WithSav")
        (app_with_sav / "SaveData01.sav").write_bytes(b"LOCAL-SAVE")
        res2 = self._run_bash(
            PACKAGE_SCRIPT,
            [
                "--app-dir",
                str(app_with_sav),
                "--version",
                "0.1.5",
                "--out-dir",
                str(self.root / "out-sav"),
            ],
        )
        self.assertNotEqual(res2.returncode, 0)
        self.assertIn("save", res2.stderr.lower())

    def test_packager_checks_requested_build_and_source_before_replacing_ipa(self) -> None:
        app = self._make_synthetic_app()
        out = self.root / "candidate"
        out.mkdir()
        ipa = out / "ImoutoLife-0.1.5-shell-ios-arm64-unsigned.ipa"
        ipa.write_bytes(b"previous")
        args = ["--app-dir", str(app), "--version", "0.1.5", "--out-dir", str(out)]
        env = self._env()
        env["IMOUTO_IOS_BUILD_NUMBER"] = "106"
        mismatch = self._run_bash(PACKAGE_SCRIPT, args, env=env)
        self.assertNotEqual(mismatch.returncode, 0)
        self.assertIn("CFBundleVersion", mismatch.stderr)
        self.assertEqual(ipa.read_bytes(), b"previous")
        env["IMOUTO_IOS_BUILD_NUMBER"] = "105"
        env["IMOUTO_BUILD_ID"] = f"imouto/{'a' * 40}/0.1.5/"
        stale = self._run_bash(PACKAGE_SCRIPT, args, env=env)
        self.assertNotEqual(stale.returncode, 0)
        self.assertIn("IMOUTO_BUILD_ID", stale.stderr)
        self.assertEqual(ipa.read_bytes(), b"previous")
        with (app / "ImoutoLife").open("ab") as executable:
            executable.write(env["IMOUTO_BUILD_ID"].encode("ascii"))
        ambiguous = self._run_bash(PACKAGE_SCRIPT, args, env=env)
        self.assertNotEqual(ambiguous.returncode, 0)
        self.assertIn("unique embedded IMOUTO_BUILD_ID", ambiguous.stderr)
        self.assertEqual(ipa.read_bytes(), b"previous")
        (app / "ImoutoLife").write_bytes(make_macho_arm64())
        env.pop("IMOUTO_BUILD_ID")
        good = self._run_bash(PACKAGE_SCRIPT, args, env=env)
        self.assertEqual(good.returncode, 0, msg=good.stderr)
        self.assertIn("IOS_SHELL_OK version=0.1.5 build=105", good.stdout)
        self.assertIn(sha256_file(app / "ImoutoLife"), good.stdout)

    def test_stubbed_xcodegen_xcodebuild_and_lib_override(self) -> None:
        template_app = self._make_synthetic_app(name="TemplateApp")
        stub_bin = self.root / "stub-bin"
        stub_bin.mkdir()
        log_dir = self.root / "stub-logs"
        log_dir.mkdir()

        xcodeproj_dest = self.root / "StubBuild" / "ImoutoLife.xcodeproj"
        xcodegen_stub = stub_bin / "xcodegen"
        xcodegen_stub.write_text(
            "#!/usr/bin/env bash\n"
            "set -euo pipefail\n"
            'printf "%s\\n" "$@" > "$LOG_DIR/xcodegen.args"\n'
            'mkdir -p "$XCODEPROJ_DEST"\n'
            'touch "$LOG_DIR/xcodegen.ran"\n',
            encoding="utf-8",
            newline="\n",
        )
        xcodebuild_stub = stub_bin / "xcodebuild"
        xcodebuild_stub.write_text(
            "#!/usr/bin/env bash\n"
            "set -euo pipefail\n"
            'printf "%s\\n" "$@" > "$LOG_DIR/xcodebuild.args"\n'
            'touch "$LOG_DIR/xcodebuild.ran"\n'
            'derived=""\n'
            'prev=""\n'
            'for arg in "$@"; do\n'
            '  if [ "$prev" = "-derivedDataPath" ]; then derived="$arg"; fi\n'
            '  prev="$arg"\n'
            "done\n"
            '[ -n "$derived" ]\n'
            'dest="$derived/Build/Products/Release-iphoneos/ImoutoLife.app"\n'
            'mkdir -p "$(dirname "$dest")"\n'
            'cp -R "$SYNTHETIC_APP_SRC" "$dest"\n',
            encoding="utf-8",
            newline="\n",
        )
        xcodegen_stub.chmod(0o755)
        xcodebuild_stub.chmod(0o755)

        custom_lib_dir = self.root / "custom-lib-dir"
        custom_lib_dir.mkdir()
        (custom_lib_dir / "libwolf_shell.a").write_bytes(b"!<arch>\nFAKE-A\n")

        env = self._env()
        env["PATH"] = str(stub_bin) + os.pathsep + env.get("PATH", "")
        env["LOG_DIR"] = str(log_dir)
        env["SYNTHETIC_APP_SRC"] = str(template_app)
        env["XCODEPROJ_DEST"] = str(xcodeproj_dest)

        out_dir = self.root / "stub-dist"
        derived = self.root / "stub-derived"
        res = self._run_bash(
            PACKAGE_SCRIPT,
            [
                "--project",
                str(xcodeproj_dest),
                "--lib",
                str(custom_lib_dir),
                "--version",
                "0.1.5",
                "--out-dir",
                str(out_dir),
                "--derived-data",
                str(derived),
                "--xcodegen",
                str(xcodegen_stub),
                "--xcodebuild",
                str(xcodebuild_stub),
            ],
            env=env,
        )
        self.assertEqual(res.returncode, 0, msg=f"{res.stdout}\n{res.stderr}")
        self.assertTrue((log_dir / "xcodegen.ran").is_file())
        self.assertTrue((log_dir / "xcodebuild.ran").is_file())
        self.assertIn("RELEASE_AUDIT_OK", res.stdout)

        xcode_args = (log_dir / "xcodebuild.args").read_text(encoding="utf-8").splitlines()
        self.assertIn("-scheme", xcode_args)
        self.assertIn("ImoutoLife", xcode_args)
        self.assertIn("CODE_SIGNING_ALLOWED=NO", xcode_args)
        self.assertIn("CODE_SIGNING_REQUIRED=NO", xcode_args)
        self.assertIn("build", xcode_args)
        wolf_entries = [line for line in xcode_args if line.startswith("WOLF_LIB_DIR=")]
        self.assertEqual(len(wolf_entries), 1)
        self.assertTrue(wolf_entries[0].replace("\\", "/").endswith("/custom-lib-dir"))
        ls_entries = [line for line in xcode_args if line.startswith("LIBRARY_SEARCH_PATHS=")]
        self.assertEqual(ls_entries, [])

        # --lib with wrong .a basename must fail explicitly; libwolf_shell.a path succeeds.
        wrong_a = self.root / "libwrong_name.a"
        wrong_a.write_bytes(b"!<arch>\nFAKE-A\n")
        bad_lib = self._run_bash(
            PACKAGE_SCRIPT,
            [
                "--lib",
                str(wrong_a),
                "--version",
                "0.1.5",
                "--out-dir",
                str(self.root / "bad-lib-out"),
                "--dry-run",
            ],
        )
        self.assertNotEqual(bad_lib.returncode, 0)
        self.assertIn("libwolf_shell.a", bad_lib.stderr)

        exact_a = custom_lib_dir / "libwolf_shell.a"
        good_lib = self._run_bash(
            PACKAGE_SCRIPT,
            [
                "--lib",
                str(exact_a),
                "--version",
                "0.1.5",
                "--out-dir",
                str(self.root / "good-lib-out"),
                "--dry-run",
            ],
        )
        self.assertEqual(good_lib.returncode, 0, msg=good_lib.stderr)
        self.assertIn("custom-lib-dir", good_lib.stdout.replace("\\", "/"))

        # DerivedData reuse path with --skip-xcodebuild and no --app-dir.
        derived2 = self.root / "reuse-derived"
        reuse_app = derived2 / "Build" / "Products" / "Release-iphoneos" / "ImoutoLife.app"
        shutil.copytree(template_app, reuse_app)
        reuse_out = self.root / "reuse-out"
        reuse = self._run_bash(
            PACKAGE_SCRIPT,
            [
                "--skip-build",
                "--skip-xcodegen",
                "--skip-xcodebuild",
                "--derived-data",
                str(derived2),
                "--version",
                "0.1.5",
                "--out-dir",
                str(reuse_out),
            ],
        )
        self.assertEqual(reuse.returncode, 0, msg=reuse.stdout + reuse.stderr)
        self.assertTrue(
            (reuse_out / "ImoutoLife-0.1.5-shell-ios-arm64-unsigned.ipa").is_file()
        )


if __name__ == "__main__":
    unittest.main()
