import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
ENV_SH = ROOT / "tools/env.sh"
ENV_PS1 = ROOT / "tools/env.ps1"
IOS_PACKAGE_SCRIPT = ROOT / "tools/package-shell-ios.sh"

USTC_DIST = "https://mirrors.ustc.edu.cn/rust-static"
USTC_ROOT = "https://mirrors.ustc.edu.cn/rust-static/rustup"


def find_bash() -> str | None:
    found = shutil.which("bash")
    if found and not re.search(r"system32|sysnative|windowsapps", found, re.I):
        return found
    git = shutil.which("git")
    if git:
        git_root = Path(git).resolve().parents[1]
        for candidate in (git_root / "bin/bash.exe", git_root / "usr/bin/bash.exe"):
            if candidate.is_file():
                return str(candidate)
    return None


BASH = find_bash()
POWERSHELL = shutil.which("powershell") or shutil.which("pwsh")


def parse_marker_lines(stdout: str) -> dict[str, str]:
    markers: dict[str, str] = {}
    for line in stdout.splitlines():
        for key in ("DIST", "ROOT"):
            prefix = f"__{key}__="
            if line.startswith(prefix):
                markers[key] = line[len(prefix):].strip()
    return markers


class EnvShRustupMirrorTests(unittest.TestCase):
    def setUp(self):
        scratch = ROOT / "work/out"
        scratch.mkdir(parents=True, exist_ok=True)
        self._tmp = tempfile.TemporaryDirectory(prefix="env-sh-", dir=scratch)
        self.addCleanup(self._tmp.cleanup)
        self.root = Path(self._tmp.name).resolve()
        cargo_bin = self.root / "cargo-home/bin"
        cargo_bin.mkdir(parents=True)
        for tool in ("rustc", "rg"):
            stub = cargo_bin / tool
            stub.write_text(
                '#!/usr/bin/env sh\nif [ "${1:-}" = "--version" ]; then echo "stub 1.0.0"; fi\nexit 0\n',
                encoding="utf-8",
                newline="\n",
            )
            stub.chmod(0o755)

    def _source_env_sh(self, extra_env: dict[str, str]) -> dict[str, str]:
        self.assertIsNotNone(BASH, "bash is required for env.sh tests")
        env = os.environ.copy()
        env.update({
            "HOME": self.root.as_posix(),
            "USERPROFILE": str(self.root),
            "CARGO_HOME": (self.root / "cargo-home").as_posix(),
        })
        env.pop("RUSTUP_DIST_SERVER", None)
        env.pop("RUSTUP_UPDATE_ROOT", None)
        env.update(extra_env)
        command = (
            'source "$1" >/dev/null 2>&1; '
            'printf "__DIST__=%s\\n__ROOT__=%s\\n" "$RUSTUP_DIST_SERVER" "$RUSTUP_UPDATE_ROOT"'
        )
        result = subprocess.run(
            [BASH, "--noprofile", "--norc", "-c", command, "bash", ENV_SH.as_posix()],
            cwd=self.root,
            env=env,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=30,
            check=False,
        )
        self.assertEqual(result.returncode, 0, msg=result.stdout + result.stderr)
        markers = parse_marker_lines(result.stdout)
        self.assertEqual(set(markers), {"DIST", "ROOT"}, msg=result.stdout + result.stderr)
        return markers

    def test_env_sh_preserves_custom_rustup_mirrors(self):
        custom_dist = "https://mirror.example.invalid/dist"
        custom_root = "https://mirror.example.invalid/rustup"
        markers = self._source_env_sh({
            "RUSTUP_DIST_SERVER": custom_dist,
            "RUSTUP_UPDATE_ROOT": custom_root,
        })
        self.assertEqual(markers["DIST"], custom_dist)
        self.assertEqual(markers["ROOT"], custom_root)

    def test_env_sh_assigns_ustc_defaults_when_unset_or_empty(self):
        for case, extra in [
            ("unset", {}),
            ("empty", {"RUSTUP_DIST_SERVER": "", "RUSTUP_UPDATE_ROOT": ""}),
        ]:
            with self.subTest(case=case):
                markers = self._source_env_sh(extra)
                self.assertEqual(markers["DIST"], USTC_DIST)
                self.assertEqual(markers["ROOT"], USTC_ROOT)


@unittest.skipIf(POWERSHELL is None, "PowerShell (powershell/pwsh) is not available")
class EnvPs1RustupMirrorTests(unittest.TestCase):
    def setUp(self):
        scratch = ROOT / "work/out"
        scratch.mkdir(parents=True, exist_ok=True)
        self._tmp = tempfile.TemporaryDirectory(prefix="env-ps1-", dir=scratch)
        self.addCleanup(self._tmp.cleanup)
        self.root = Path(self._tmp.name).resolve()

    def _dot_source_env_ps1(self, extra_env: dict[str, str | None]) -> dict[str, str]:
        env = os.environ.copy()
        env.setdefault("USERPROFILE", env.get("HOME", str(self.root)))
        for key, value in extra_env.items():
            if value is None:
                env.pop(key, None)
            else:
                env[key] = value
        ps1_literal = ENV_PS1.resolve().as_posix().replace("'", "''")
        command = (
            f". '{ps1_literal}'; "
            'Write-Output "__DIST__=$env:RUSTUP_DIST_SERVER"; '
            'Write-Output "__ROOT__=$env:RUSTUP_UPDATE_ROOT"'
        )
        result = subprocess.run(
            [POWERSHELL, "-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", command],
            cwd=str(self.root),
            env=env,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=30,
            check=False,
        )
        self.assertEqual(result.returncode, 0, msg=result.stdout + result.stderr)
        markers = parse_marker_lines(result.stdout)
        self.assertEqual(set(markers), {"DIST", "ROOT"}, msg=result.stdout + result.stderr)
        return markers

    def test_env_ps1_preserves_custom_rustup_mirrors(self):
        custom_dist = "https://mirror.example.invalid/dist"
        custom_root = "https://mirror.example.invalid/rustup"
        markers = self._dot_source_env_ps1({
            "RUSTUP_DIST_SERVER": custom_dist,
            "RUSTUP_UPDATE_ROOT": custom_root,
        })
        self.assertEqual(markers["DIST"], custom_dist)
        self.assertEqual(markers["ROOT"], custom_root)

    def test_env_ps1_assigns_ustc_defaults_when_unset_or_empty(self):
        for case, extra in [
            ("unset", {"RUSTUP_DIST_SERVER": None, "RUSTUP_UPDATE_ROOT": None}),
            ("empty", {"RUSTUP_DIST_SERVER": "", "RUSTUP_UPDATE_ROOT": ""}),
        ]:
            with self.subTest(case=case):
                markers = self._dot_source_env_ps1(extra)
                self.assertEqual(markers["DIST"], USTC_DIST)
                self.assertEqual(markers["ROOT"], USTC_ROOT)


@unittest.skipIf(BASH is None, "bash is not available")
class IosPackageVersionResolutionTests(unittest.TestCase):
    def setUp(self):
        scratch = ROOT / "work/out"
        scratch.mkdir(parents=True, exist_ok=True)
        self._tmp = tempfile.TemporaryDirectory(prefix="ios-pkg-version-", dir=scratch)
        self.addCleanup(self._tmp.cleanup)
        self.root = Path(self._tmp.name).resolve()

    def _make_repo(self, name: str, cargo_toml: str | None) -> Path:
        repo = self.root / name
        tools_dir = repo / "tools"
        ios_dir = repo / "platforms" / "ios"
        tools_dir.mkdir(parents=True)
        ios_dir.mkdir(parents=True)
        script = tools_dir / "package-shell-ios.sh"
        shutil.copyfile(IOS_PACKAGE_SCRIPT, script)
        for placeholder in (
            ios_dir / "project.yml",
            ios_dir / "Info.plist",
            tools_dir / "build-shell-ios.sh",
            tools_dir / "release_audit.py",
        ):
            placeholder.write_text("# stub\n", encoding="utf-8", newline="\n")
        if cargo_toml is not None:
            (repo / "Cargo.toml").write_text(cargo_toml, encoding="utf-8", newline="\n")
        return script

    def _run_script(self, script: Path, args: list[str]) -> subprocess.CompletedProcess[str]:
        env = os.environ.copy()
        env["PYTHON_BIN"] = sys.executable
        env["PYTHONUTF8"] = "1"
        env["PYTHONIOENCODING"] = "utf-8"
        for key in ("WOLF_LIB_DIR", "IMOUTO_IOS_BUILD_NUMBER", "IMOUTO_BUILD_ID", "CARGO_TARGET_DIR"):
            env.pop(key, None)
        return subprocess.run(
            [BASH, "--noprofile", "--norc", script.as_posix(), *args],
            cwd=script.parents[1],
            env=env,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=60,
            check=False,
        )

    def test_cargo_toml_workspace_version_is_used_without_explicit_version(self):
        cargo_toml = (
            '[package]\nname = "demo"\nversion = "8.8.8"\n\n'
            '[workspace]\nmembers = []\n\n'
            '[workspace.package]\nversion = "0.2.7"\nedition = "2021"\n\n'
            '[workspace.dependencies]\nfoo = "1.0"\n'
        )
        script = self._make_repo("valid-version", cargo_toml)
        out_dir = self.root / "dist-should-not-exist"
        result = self._run_script(script, ["--dry-run", "--out-dir", str(out_dir)])
        self.assertEqual(result.returncode, 0, msg=result.stdout + result.stderr)
        self.assertIn("version     : 0.2.7 (MARKETING_VERSION=0.2.7, CURRENT_PROJECT_VERSION=207)", result.stdout)
        self.assertIn("ImoutoLife-0.2.7-shell-ios-arm64-unsigned.ipa", result.stdout)
        self.assertNotIn("ImoutoLife-8.8.8-", result.stdout)
        self.assertFalse(out_dir.exists())

    def test_cargo_toml_missing_or_invalid_version_fails_without_0_1_5_fallback(self):
        cases = {
            "missing-cargo-toml": None,
            "missing-version-key": '[workspace.package]\nedition = "2021"\n',
            "package-version-only": '[package]\nname = "demo"\nversion = "0.2.7"\n',
            "empty-version": '[workspace.package]\nversion = ""\n',
            "malformed-version": '[workspace.package]\nversion = "not a semver"\n',
            "unclosed-quote-version": '[workspace.package]\nversion = "0.2.7\n',
        }
        for name, cargo_text in cases.items():
            with self.subTest(case=name):
                script = self._make_repo(name, cargo_text)
                out_dir = self.root / f"{name}-out"
                result = self._run_script(script, ["--dry-run", "--out-dir", str(out_dir)])
                combined = result.stdout + result.stderr
                self.assertNotEqual(result.returncode, 0, msg=combined)
                self.assertNotIn("ImoutoLife-", result.stdout)
                self.assertNotIn("0.1.5", combined)
                self.assertFalse(out_dir.exists())

        cargo_dir_case = self.root / "cargo-toml-is-dir"
        script = self._make_repo("cargo-toml-is-dir", None)
        (cargo_dir_case / "Cargo.toml").mkdir()
        result = self._run_script(script, ["--dry-run"])
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("0.1.5", result.stdout + result.stderr)

    def test_explicit_version_override_still_works_without_valid_cargo_toml(self):
        script = self._make_repo("explicit-version", None)
        for version in ("0.1.5", "0.2.0", "0.2.7-rc1"):
            with self.subTest(version=version):
                result = self._run_script(script, ["--version", version, "--dry-run"])
                self.assertEqual(result.returncode, 0, msg=result.stdout + result.stderr)
                self.assertIn(f"ImoutoLife-{version}-shell-ios-arm64-unsigned.ipa", result.stdout)
                self.assertIn(f"version     : {version} (MARKETING_VERSION=", result.stdout)

    def test_real_repo_default_version_dry_run_and_no_hardcoded_fallback(self):
        source = IOS_PACKAGE_SCRIPT.read_text(encoding="utf-8")
        self.assertNotIn("0.1.5", source)

        cargo_text = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
        section = re.search(
            r'(?m)^\[workspace\.package\]\s*\n(.*?)(?=^\[|\Z)',
            cargo_text,
            flags=re.S,
        )
        self.assertIsNotNone(section, "root Cargo.toml must have [workspace.package]")
        version_match = re.search(r'(?m)^version\s*=\s*"([^"]+)"', section.group(1))
        self.assertIsNotNone(version_match)
        expected_version = version_match.group(1)

        result = self._run_script(
            IOS_PACKAGE_SCRIPT,
            ["--dry-run", "--out-dir", (self.root / "real-dry-out").as_posix()],
        )
        self.assertEqual(result.returncode, 0, msg=result.stdout + result.stderr)
        self.assertIn(
            f"ImoutoLife-{expected_version}-shell-ios-arm64-unsigned.ipa",
            result.stdout,
        )


if __name__ == "__main__":
    unittest.main()
