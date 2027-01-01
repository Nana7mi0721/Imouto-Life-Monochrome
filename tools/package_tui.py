#!/usr/bin/env python3
"""Interactive TUI and command-line front-end for the pure Rust shell packagers.

The repository already has one script per pure Rust shell release channel. This
tool does not duplicate their staging logic; it provides a unified control surface:

* an optional ``rich`` dashboard + numbered menu (gracefully degrades to plain text);
* a non-interactive ``--profile`` entry point for CI and scripts;
* dynamic per-step ``WOLFDLT1`` v2 ``--delta-src`` / ``media.pak`` reuse across
  multi-target runs (``windows``, ``android``, ``ios``);
* one plain-text UTF-8 log file per executed profile under ``work/out/package-logs/``;
* local build manifests and post-build ``--verify`` (automatic for release and native desktop packages).

It never stores signing passwords and never launches a game window. The
optional RayBurst API secret is stored only in untracked
``work/out/rayburst.json`` with current-user-only permissions.
"""

from __future__ import annotations

import argparse
import contextlib
import getpass
import json
import os
import platform
import re
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import uuid
from dataclasses import dataclass, replace
from importlib import metadata
from pathlib import Path
from typing import Any, Iterable, Sequence

_PACKAGE_DIR = Path(__file__).resolve().parent / "package"
if str(_PACKAGE_DIR) not in sys.path:
    sys.path.insert(0, str(_PACKAGE_DIR))

import artifact_verify  # noqa: E402
import build_manifest  # noqa: E402
import env_probe  # noqa: E402
import ios_actions  # noqa: E402
import linux_bundle  # noqa: E402
import macos_bundle  # noqa: E402


if sys.version_info < (3, 9):
    print("error: Python 3.9 or newer is required for tools/package_tui.py")
    raise SystemExit(2)


try:
    from rich import box
    from rich.console import Console
    from rich.markup import escape as rich_escape
    from rich.panel import Panel
    from rich.rule import Rule
    from rich.table import Table

    HAS_RICH = True
except ImportError:  # pragma: no cover - graceful fallback without rich
    HAS_RICH = False
    Console = None  # type: ignore[assignment]
    rich_escape = lambda text: text  # type: ignore[assignment]


REPO_ROOT = Path(__file__).resolve().parent.parent
WORK_OUT = REPO_ROOT / "work" / "out"
LOG_DIR = WORK_OUT / "package-logs"
CONFIG_PATH = WORK_OUT / "package_tui_config.json"
DEFAULT_DATA_ROOT = "work/Data"
MB = 1024.0 * 1024.0
VERSION_RE = re.compile(r"^\d+(?:\.\d+){1,3}(?:-[0-9A-Za-z]+(?:\.[0-9A-Za-z]+)*)?$")
DELTA_REPORT_SCHEMA = "wolf-lossless-media-v2"
CANCELLED = 130
MEDIA_PREFIXES: tuple[str, ...] = (
    "Picture/",
    "cg/",
    "BGM/",
    "SE/",
    "CharaChip/",
    "SystemFile/",
    "BalloonBase_CafeLatte/",
)
_WSL_BASH_RE = re.compile(
    r"[/\\](?:system32|sysnative|windowsapps)[/\\]bash\.exe$", re.IGNORECASE
)


def _reconfigure_stdout() -> None:
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(
                encoding="utf-8", errors="replace", line_buffering=True
            )
        except (AttributeError, ValueError):
            pass


_reconfigure_stdout()


class UI:
    """Presentation wrapper that uses rich when available and falls back cleanly."""

    def __init__(self) -> None:
        self.console = Console() if HAS_RICH else None

    def clear(self) -> None:
        if self.console:
            self.console.clear()
        else:
            os.system("cls" if os.name == "nt" else "clear")

    def print(self, *args: Any, **kwargs: Any) -> None:
        if self.console:
            self.console.print(*args, **kwargs)
        else:
            print(*args, **kwargs)

    def rule(self, title: str) -> None:
        if self.console:
            self.console.print(Rule(title))
        else:
            print()
            print(f"=== {title} ===")


def pillow_version() -> str:
    try:
        return metadata.version("Pillow")
    except metadata.PackageNotFoundError:
        return ""


def is_valid_version(version: str) -> bool:
    cleaned = version.strip()
    return bool(cleaned and ".." not in cleaned and VERSION_RE.fullmatch(cleaned))


@dataclass(frozen=True)
class Profile:
    """One release channel implemented by a repository script."""

    name: str
    title: str
    summary: str
    script: str
    needs_data: bool = False
    native_dry_run: bool = False


PROFILES: dict[str, Profile] = {
    "windows": Profile(
        "windows",
        "Windows 纯 Rust 单文件版",
        "wolf-shell 便携包（含无损 media.pak、可选 NSIS 安装器与 SHA256SUMS.txt）",
        "tools/package-shell.sh",
        needs_data=True,
        native_dry_run=True,
    ),
    "android": Profile(
        "android",
        "Android arm64 纯 Rust 正式签名版",
        "wolf-shell Android 正式签名 release APK（自动读取 release keystore，无 debug 包）",
        "tools/package-shell-android.sh",
        needs_data=True,
        native_dry_run=True,
    ),
    "ohos": Profile(
        "ohos",
        "HarmonyOS NEXT arm64 未签名 HAP",
        "wolf-shell HarmonyOS NEXT 未签名 HAP（--profile release-dist，含 pruned media.pak 与 SHA256SUMS.txt）",
        "tools/build-shell-ohos.sh",
        needs_data=True,
        native_dry_run=True,
    ),
    "ios": Profile(
        "ios",
        "iOS 纯 Rust Metal 壳：Actions + 本地注入",
        "触发/拉取 ios-shell-unsigned.yml 构建的 engine-only IPA，并调用 "
        "tools/package/ios_inject_data.py 注入 Data 生成可重签 full IPA",
        "tools/package/ios_actions.py + tools/package/ios_inject_data.py",
        needs_data=True,
    ),
    "macos": Profile(
        "macos",
        "macOS Apple Silicon",
        "在 macOS 上生成 arm64 .app、DMG 和签名回执，默认 unsigned",
        "tools/package-shell-macos.sh",
        needs_data=True,
        native_dry_run=True,
    ),
    "linux": Profile(
        "linux",
        "Linux / SteamOS x86_64",
        "在 x86_64 glibc Linux 上使用本地 appimagetool 和 runtime 生成 AppImage 与便携包",
        "tools/package-shell-linux.sh",
        needs_data=True,
        native_dry_run=True,
    ),
    "ios-inject": Profile(
        "ios-inject",
        "手动向 iOS shell IPA 注入 Data",
        "把已暂存的 Data/（BasicData + media.pak + 干净 System.sav）注入现有 "
        "ImoutoLife-*-shell-ios-arm64-unsigned.ipa",
        "tools/package/ios_inject_data.py",
        needs_data=True,
    ),
    "media-stage": Profile(
        "media-stage",
        "预生成 WOLFDLT1 v2 无损媒体 staging",
        "构建 media-raw 并生成/核验 work/out/delta/shell-<version>/media-src "
        "(schema=wolf-lossless-media-v2)",
        "tools/package/delta_media.py",
        needs_data=True,
        native_dry_run=True,
    ),
    "cli": Profile(
        "cli",
        "诊断 CLI 包",
        "wolf-cli.exe + README + Play-ImoutoLife.cmd，不含游戏数据",
        "tools/package.sh",
    ),
}

RELEASE = ("windows", "android", "ios")
MACROS: dict[str, tuple[str, ...]] = {
    "release": RELEASE,
    "all": ("cli", *RELEASE),
    "release-four": (*RELEASE, "linux"),
    "release-all": (*RELEASE, *artifact_verify.DESKTOP),
    "harmony": ("ohos",),
}

ALL_PROFILE_CHOICES = tuple(PROFILES) + tuple(MACROS) + ("verify",)


@dataclass
class Options:
    version: str
    data_root: str = DEFAULT_DATA_ROOT
    skip_build: bool = False
    force: bool = False
    dry_run: bool = False
    yes: bool = False
    verify: bool = False
    ios_ipa: str = ""
    ios_out: str = ""
    ios_font: str = ""
    ios_ref: str = ""
    ios_run_id: str = ""
    no_rayburst: bool = False
    ios_request_id: str = ""
    identity: build_manifest.Identity | None = None
    batch: build_manifest.Batch | None = None
    verify_only: bool = False
    macos_sign: str = "unsigned"
    macos_build_number: str = ""
    macos_notarize: bool = False
    linux_appimagetool: str | None = None
    linux_runtime_file: str | None = None
    linux_binary: str | None = None
    source_sha: str = ""


@dataclass
class Command:
    profile: str
    label: str
    argv: list[str]
    native_dry_run: bool
    identity: build_manifest.Identity | None = None
    media: Path | None = None
    engine: Path | None = None
    source_id: str = ""


Artifact = artifact_verify.Artifact
CheckSummary = artifact_verify.CheckSummary


def workspace_version() -> str:
    cargo = REPO_ROOT / "Cargo.toml"
    try:
        text = cargo.read_text(encoding="utf-8")
    except OSError as error:
        raise SystemExit(f"error: cannot read {cargo}: {error}") from error
    in_workspace_package = False
    for raw_line in text.splitlines():
        line = raw_line.strip()
        if line.startswith("["):
            in_workspace_package = line == "[workspace.package]"
            continue
        if not in_workspace_package or not line.startswith("version"):
            continue
        match = re.fullmatch(r'version\s*=\s*"([^"]+)"', line)
        if match:
            return match.group(1)
    raise SystemExit(f"error: [workspace.package].version is missing from {cargo}")


def load_config() -> dict[str, object]:
    try:
        raw = json.loads(CONFIG_PATH.read_text(encoding="utf-8"))
    except (OSError, ValueError, TypeError):
        return {}
    return raw if isinstance(raw, dict) else {}


@contextlib.contextmanager
def _config_lock() -> Iterable[None]:
    lock_path = CONFIG_PATH.with_name(f".{CONFIG_PATH.name}.lock")
    try:
        lock_path.parent.mkdir(parents=True, exist_ok=True)
    except OSError:
        raise SystemExit(f"error: cannot create config directory for {lock_path}")
    deadline = time.monotonic() + 5.0
    handle: int | None = None
    while handle is None:
        try:
            handle = os.open(lock_path, os.O_CREAT | os.O_EXCL | os.O_WRONLY)
        except FileExistsError:
            try:
                if time.time() - lock_path.stat().st_mtime > 30.0:
                    lock_path.unlink(missing_ok=True)
                    continue
            except OSError:
                pass
            if time.monotonic() >= deadline:
                raise SystemExit(f"error: timed out waiting for config lock {lock_path}")
            time.sleep(0.05)
        except OSError:
            raise SystemExit(f"error: cannot create config lock {lock_path}")
    try:
        yield
    finally:
        if handle is not None:
            try:
                os.close(handle)
            finally:
                try:
                    lock_path.unlink(missing_ok=True)
                except OSError:
                    pass


def save_config(opts: Options) -> None:
    payload = {
        "version": opts.version,
        "data_root": opts.data_root,
        "skip_build": opts.skip_build,
    }
    text = json.dumps(payload, ensure_ascii=False, indent=2) + "\n"
    with _config_lock():
        descriptor: int | None = None
        tmp: Path | None = None
        try:
            CONFIG_PATH.parent.mkdir(parents=True, exist_ok=True)
            descriptor, tmp_name = tempfile.mkstemp(
                prefix=f".{CONFIG_PATH.name}.",
                suffix=".tmp",
                dir=CONFIG_PATH.parent,
            )
            tmp = Path(tmp_name)
            with os.fdopen(descriptor, "w", encoding="utf-8", newline="") as handle:
                descriptor = None
                handle.write(text)
                handle.flush()
                os.fsync(handle.fileno())
            os.replace(tmp, CONFIG_PATH)
        except OSError:
            if descriptor is not None:
                try:
                    os.close(descriptor)
                except OSError:
                    pass
            if tmp is not None:
                try:
                    tmp.unlink(missing_ok=True)
                except OSError:
                    pass


def _is_wsl_bash_shim(path_str: str) -> bool:
    return platform.system() == "Windows" and bool(_WSL_BASH_RE.search(path_str.strip()))


_msys_to_native = env_probe._msys_to_native
_version_sort_key = env_probe._version_sort_key
_windows_drive_roots = env_probe._windows_drive_roots


def find_bash() -> str | None:
    candidates: list[str] = []
    for var in ("BASH_BIN", "BASH"):
        raw = os.environ.get(var, "").strip()
        if raw:
            candidates.append(_msys_to_native(raw))
    if platform.system() == "Windows":
        for prog in (
            os.environ.get("ProgramW6432", ""),
            os.environ.get("PROGRAMFILES", r"C:\Program Files"),
            os.environ.get("PROGRAMFILES(X86)", r"C:\Program Files (x86)"),
        ):
            if prog:
                candidates.append(str(Path(prog) / "Git/bin/bash.exe"))
                candidates.append(str(Path(prog) / "Git/usr/bin/bash.exe"))
        local_app = os.environ.get("LOCALAPPDATA", "")
        if local_app:
            candidates.append(str(Path(local_app) / "Programs/Git/bin/bash.exe"))
        candidates.extend(
            [
                str(Path.home() / "scoop/apps/git/current/bin/bash.exe"),
                r"C:\msys64\usr\bin\bash.exe",
                r"C:\msys32\usr\bin\bash.exe",
            ]
        )
    for candidate in candidates:
        if candidate and Path(candidate).is_file() and not _is_wsl_bash_shim(candidate):
            return candidate
    found = shutil.which("bash")
    if found and not _is_wsl_bash_shim(found):
        return found
    if platform.system() != "Windows":
        for candidate in ("/bin/bash", "/usr/bin/bash"):
            if Path(candidate).is_file():
                return candidate
    return None


def to_posix_path(value: str | Path) -> str:
    """Convert a Windows path to the Git-Bash spelling when needed."""

    text = str(value)
    if platform.system() != "Windows":
        return text
    match = re.match(r"^([A-Za-z]):([\\/])(.*)$", text)
    if match:
        drive, _, rest = match.groups()
        rest = rest.replace("\\", "/")
        return f"/{drive.lower()}/{rest}" if rest else f"/{drive.lower()}/"
    return text.replace("\\", "/")


def shell_path(value: str | Path) -> str:
    """Keep relative paths relative; normalise absolute ones for bash."""

    path = Path(value)
    if path.is_absolute():
        return to_posix_path(path)
    return str(value).replace("\\", "/")


def find_makensis() -> str | None:
    env_bin = _msys_to_native(os.environ.get("MAKENSIS_BIN", "").strip())
    if env_bin and Path(env_bin).is_file():
        return env_bin
    bundled = sorted(
        (REPO_ROOT / "work/out/tools").glob("nsis-*/nsis-*/makensis.exe"),
        key=lambda p: _version_sort_key(str(p)),
        reverse=True,
    )
    for cand in bundled:
        if cand.is_file():
            return str(cand)
    for cand in (
        Path(r"C:\Program Files (x86)\NSIS\makensis.exe"),
        Path(r"C:\Program Files\NSIS\makensis.exe"),
    ):
        if cand.is_file():
            return str(cand)
    return shutil.which("makensis.exe") or shutil.which("makensis")


def check_nsis_health(makensis: str | None) -> tuple[bool, str]:
    """Verify makensis exists and its MUI modern.exe stub is readable."""
    if not makensis:
        return False, "未找到 makensis.exe"
    exe = Path(makensis)
    if not exe.is_file():
        return False, f"makensis 不存在: {makensis}"
    modern_ui = exe.resolve().parent / "Contrib" / "UIs" / "modern.exe"
    if not modern_ui.is_file():
        return False, "缺失 Contrib/UIs/modern.exe（可能被杀软隔离）"
    try:
        with modern_ui.open("rb") as fh:
            if not fh.read(1):
                return False, "Contrib/UIs/modern.exe 为空"
    except OSError as exc:
        return False, f"Contrib/UIs/modern.exe 不可读（可能被杀软拦截: {exc.__class__.__name__}）"
    return True, "OK"


def find_jdk() -> Path | None:
    candidates: list[Path] = []
    for var in ("JAVA_HOME", "JAVA21_HOME", "JAVA17_HOME"):
        raw = os.environ.get(var, "").strip()
        if raw:
            candidates.append(Path(_msys_to_native(raw)))
    if platform.system() == "Windows":
        search_roots: list[Path] = []
        for var in ("ProgramW6432", "PROGRAMFILES"):
            val = os.environ.get(var, "").strip()
            if val:
                search_roots.append(Path(val))
        for drive in _windows_drive_roots():
            search_roots.extend([drive / "Program Files", drive])
        local_app = os.environ.get("LOCALAPPDATA", "").strip()
        if local_app:
            search_roots.append(Path(local_app) / "Programs/Eclipse Adoptium")
        search_roots.append(Path.home() / ".jdks")
        for root in search_roots:
            for pattern in (
                "Java/latest/jdk-*",
                "Java/jdk-*",
                "Eclipse Adoptium/jdk-*",
                "jdk-*",
            ):
                try:
                    candidates.extend(sorted(root.glob(pattern), reverse=True))
                except OSError:
                    continue
    for cand in candidates:
        if (cand / "bin/keytool.exe").is_file() or (cand / "bin/keytool").is_file():
            return cand
    keytool = shutil.which("keytool.exe") or shutil.which("keytool")
    if keytool:
        return Path(keytool).resolve().parent.parent
    return None


_is_valid_ndk_dir = env_probe._is_valid_ndk_dir
_ndk_revision = env_probe._ndk_revision
_android_sdk_roots = env_probe._android_sdk_roots
_is_valid_android_sdk_dir = env_probe._is_valid_android_sdk_dir
find_android_sdk = env_probe.find_android_sdk
rust_target_installed = env_probe.rust_target_installed


def find_android_ndk() -> tuple[Path | None, str]:
    return env_probe.find_android_ndk(repo_root=REPO_ROOT)


def find_media_raw() -> Path | None:
    return env_probe.find_media_raw(repo_root=REPO_ROOT)


def find_media_pack() -> Path | None:
    return env_probe.find_media_pack(repo_root=REPO_ROOT)


def inspect_delta_status(version: str) -> dict[str, Any]:
    return env_probe.inspect_delta_status(
        version, repo_root=REPO_ROOT, schema_name=DELTA_REPORT_SCHEMA
    )


def inspect_media_pak_status(
    version: str, delta_info: dict[str, Any] | None = None
) -> dict[str, Any]:
    return env_probe.inspect_media_pak_status(
        version, delta_info=delta_info, repo_root=REPO_ROOT
    )


def find_delta_source(version: str) -> Path | None:
    return env_probe.find_delta_source(version, repo_root=REPO_ROOT)


def discover_ios_engine_ipas(version: str) -> list[Path]:
    return env_probe.discover_ios_engine_ipas(version, work_out=WORK_OUT)


def inspect_github_env() -> dict[str, Any]:
    return env_probe.inspect_github_env(repo_root=REPO_ROOT)


def inspect_git_info() -> dict[str, Any]:
    return env_probe.inspect_git_info(repo_root=REPO_ROOT)


def user_path(raw: str | Path) -> Path:
    path = Path(raw)
    return path if path.is_absolute() else (REPO_ROOT / path)


def resolve_data_root(raw: str) -> Path:
    return user_path(raw)


def packaged_data_root(version: str) -> Path | None:
    data = (
        REPO_ROOT
        / "work/out/dist/shell"
        / version
        / f"ImoutoLife-{version}-shell-windows-amd64"
        / "Data"
    )
    if (data / "BasicData").is_dir() and (data / "media.pak").is_file():
        return data
    return None


def data_root_ok(raw: str) -> bool:
    return (resolve_data_root(raw) / "BasicData").is_dir()


def injection_data_root(opts: Options) -> Path:
    data = resolve_data_root(opts.data_root)
    if (data / "media.pak").is_file():
        return data
    packaged = packaged_data_root(opts.version)
    if packaged is not None:
        return packaged
    return data


def find_reusable_media_pak(version: str, opts: Options) -> Path | None:
    """Locate a fresh local lossless media.pak to avoid re-packing across platforms."""
    raw_pak = resolve_data_root(opts.data_root) / "media.pak"
    if raw_pak.is_file():
        return raw_pak
    status = inspect_media_pak_status(version)
    for platform_name in ("windows", "android"):
        if status[f"{platform_name}_exists"] and not status[f"{platform_name}_stale_vs_v2"]:
            path = status[f"{platform_name}_pak"]
            if opts.batch is None or opts.batch.permits_cached_media(path):
                return path
    return None


def find_ios_font(opts: Options) -> Path | None:
    if opts.ios_font:
        candidate = user_path(opts.ios_font)
        return candidate if candidate.is_file() else None
    default = WORK_OUT / "ios-fonts" / "NotoSansCJKsc-Bold.otf"
    if default.is_file():
        return default
    return None


def find_android_release_keystore() -> Path | None:
    return env_probe.find_android_release_keystore(
        repo_root=REPO_ROOT, work_out=WORK_OUT
    )


def load_android_release_signing() -> dict[str, str] | None:
    return env_probe.load_android_release_signing(
        repo_root=REPO_ROOT, work_out=WORK_OUT, rel_fn=rel
    )


def rel(path: Path) -> str:
    if path.is_relative_to(REPO_ROOT) and ".." not in path.parts:
        return str(path.relative_to(REPO_ROOT))
    return "<外部路径>"


def fmt_mib(num_bytes: int) -> str:
    return f"{num_bytes / MB:.2f} MiB"


def format_command(argv: Sequence[str]) -> str:
    hidden = {
        "--data-root", "--delta-src", "--bin", "--appimagetool", "--runtime-file",
        "--font", "--ref", "--media-pak", "--engine-out", "--out", "--run-id-out",
        "--request-id",
    }
    display = []
    for index, value in enumerate(argv):
        if index == 0:
            value = "python" if value == sys.executable else "bash"
        elif argv[index - 1] in hidden:
            value = "<已隐藏>"
        elif value.startswith("/") or Path(value).is_absolute():
            value = Path(value).name if value.endswith((".sh", ".py")) else "<本地文件>"
        display.append(value)
    return subprocess.list2cmdline(display) if platform.system() == "Windows" else shlex.join(display)


def collect_environment(opts: Options) -> dict[str, Any]:
    delta = inspect_delta_status(opts.version)
    pak = inspect_media_pak_status(opts.version, delta)
    ndk_dir, ndk_rev = find_android_ndk()
    makensis = find_makensis()
    nsis_ok, nsis_detail = check_nsis_health(makensis)
    return {
        "git": inspect_git_info(),
        "bash": find_bash(),
        "makensis": makensis,
        "nsis_ok": nsis_ok,
        "nsis_detail": nsis_detail,
        "jdk": find_jdk(),
        "android_sdk": find_android_sdk(),
        "ndk_dir": ndk_dir,
        "ndk_rev": ndk_rev,
        "rust_android_target": rust_target_installed("aarch64-linux-android"),
        "android_release_keystore": find_android_release_keystore(),
        "android_release_signing": None if opts.dry_run else load_android_release_signing(),
        "pillow": pillow_version(),
        "data_path": resolve_data_root(opts.data_root),
        "data_ok": data_root_ok(opts.data_root),
        "retail_save_ok": (WORK_OUT / "retail_saves/System.sav").is_file(),
        "media_raw": find_media_raw(),
        "media_pack": find_media_pack(),
        "delta": delta,
        "pak": pak,
        "github": ({"workflow": (REPO_ROOT / ".github/workflows" / ios_actions.WORKFLOW_FILE).is_file()}
                   if opts.dry_run else inspect_github_env()),
        "rayburst": ios_actions.inspect_rayburst(REPO_ROOT, probe=not opts.dry_run),
        "ios_ipas": discover_ios_engine_ipas(opts.version),
        "ios_font": find_ios_font(opts),
    }


def _delta_summary_text(delta: dict[str, Any]) -> str:
    state = delta["state"]
    if state == "v2":
        src = int(delta["source_bytes"])
        staged = int(delta["staged_bytes"])
        pct = 0.0 if src == 0 else 100.0 * (1.0 - staged / src)
        modes = delta.get("modes") or {}
        return (
            f"v2 就绪 ({delta['entries']} 条, {fmt_mib(staged)} / {fmt_mib(src)}, "
            f"-{pct:.1f}%, full={modes.get('full', 0)} m1={modes.get('mode1', 0)} "
            f"m2={modes.get('mode2', 0)} m3={modes.get('mode3', 0)} depth<={delta['max_depth']})"
        )
    if state == "legacy":
        staged = int(delta.get("staged_bytes") or 0)
        extra = f", {fmt_mib(staged)}" if staged else ""
        return f"旧版缓存{extra}（不复用，构建时按 v2 重建）"
    return "未生成（构建 windows/android 时生成，或执行 media-stage）"


def _rayburst_summary_text(info: dict[str, Any]) -> str:
    if not info.get("enabled", True):
        return "已禁用（--no-rayburst / LWSMF_NO_RAYBURST）"
    if info.get("source") == "invalid":
        return f"配置无效（{info.get('detail') or 'unknown'}）→ 回退内置 HTTP"
    if not info.get("configured"):
        return (
            "未配置密钥（回退内置 HTTP；可设置 RAYBURST_SECRET 或 "
            "work/out/rayburst.json）"
        )
    if str(info.get("detail") or "").startswith("not probed"):
        return (
            f"已配置（source={info.get('source') or '-'}；dry-run 未探测，"
            "实际运行将优先使用）"
        )
    if info.get("reachable"):
        return (
            f"就绪 ({info.get('detail') or 'ok'}) | "
            f"source={info.get('source') or '-'} | "
            f"保存目录={info.get('download_dir') or '-'}"
        )
    return f"不可用（{info.get('detail') or 'unknown'}）→ 回退内置 HTTP"


def print_environment(opts: Options, env_info: dict[str, Any] | None = None) -> None:
    env = env_info or collect_environment(opts)
    delta = env["delta"]
    pak = env["pak"]
    github = env.get("github") or {}
    auth_sources = github.get("auth") or []
    github_text = "预览不探测凭据" if opts.dry_run else ("已配置" if auth_sources else "无凭据")
    print(f"版本      : {opts.version}")
    print(f"主机      : {platform.system()} {platform.machine()}")
    print(f"Python    : {platform.python_version()}")
    print(f"Pillow    : {env['pillow'] or '未安装（无损媒体打包必需）'}")
    for label, key in (("Bash", "bash"), ("NSIS（可选）", "nsis_ok"), ("Android SDK", "android_sdk"),
                       ("JDK", "jdk"), ("NDK", "ndk_dir")):
        print(f"{label}: {'OK' if env.get(key) else '未就绪'}")
    signing_text = "预览不读取凭据" if opts.dry_run else (
        "就绪" if env.get("android_release_signing") else "未就绪"
    )
    print(f"Android 签名: {signing_text}")
    print(
        "Rust 目标 : aarch64-linux-android="
        + (
            "OK"
            if env.get("rust_android_target") is True
            else "未安装"
            if env.get("rust_android_target") is False
            else "未知（rustc 未找到）"
        )
    )
    print(f"iOS 链路  : GitHub Actions ({ios_actions.WORKFLOW_FILE}) + 本地注入 | {github_text}")
    rayburst = env.get("rayburst")
    print(
        "RayBurst  : "
        + (
            _rayburst_summary_text(rayburst)
            if isinstance(rayburst, dict)
            else "未知"
        )
    )
    print(f"iOS 字体  : {'已配置' if env.get('ios_font') else '系统字体'}")
    print(f"数据根    : [{'OK' if env['data_ok'] else '缺失 BasicData'}]")
    print(f"媒体 v2   : {_delta_summary_text(delta)}")
    if pak.get("windows_exists"):
        stale = " [警告: 早于当前 v2 staging]" if pak.get("windows_stale_vs_v2") else ""
        print(f"Win pak   : {rel(pak['windows_pak'])} ({fmt_mib(pak['windows_bytes'])}){stale}")
    if pak.get("android_exists"):
        stale = " [警告: 早于当前 v2 staging]" if pak.get("android_stale_vs_v2") else ""
        print(f"And pak   : {rel(pak['android_pak'])} ({fmt_mib(pak['android_bytes'])}){stale}")
    print(f"日志目录  : {rel(LOG_DIR)}")


def render_dashboard(ui: UI, opts: Options, env: dict[str, Any]) -> None:
    git_info = env["git"]
    nsis_ok = bool(env.get("nsis_ok", bool(env.get("makensis"))))
    nsis_detail = str(env.get("nsis_detail") or ("OK" if nsis_ok else "缺失"))
    rust_target = env.get("rust_android_target")
    android_sdk = env.get("android_sdk")
    signing_ok = bool(env.get("android_release_signing"))
    delta = env["delta"]
    pak = env["pak"]
    github = env.get("github") or {}
    auth_sources = github.get("auth") or []
    github_ok = bool(github.get("repo") and auth_sources and github.get("workflow"))
    rayburst = env.get("rayburst") if isinstance(env.get("rayburst"), dict) else {}
    rb_enabled = bool(rayburst.get("enabled", True))
    rb_reachable = bool(rayburst.get("reachable"))
    ipas: list[Path] = env["ios_ipas"]
    ios_font = env.get("ios_font")

    # Row 1: 版本与模式
    ver_issues: list[str] = []
    if not env["data_ok"]:
        ver_issues.append("数据根缺失")
    if not env["retail_save_ok"]:
        ver_issues.append("retail System.sav 回退本地")
    ver_summary = (
        f"v{opts.version} | {git_info['branch']}@{git_info['commit']}"
        + (f" ({git_info['dirty']} 未提交)" if git_info["dirty"] else "")
        + f" | 数据根={'OK' if env['data_ok'] else '缺失'}"
        + (" | --skip-build 开" if opts.skip_build else "")
    )
    if ver_issues:
        ver_summary += " | " + "; ".join(ver_issues)
    ver_ok = bool(env["data_ok"])
    ver_warn = bool(env["data_ok"] and not env["retail_save_ok"])

    # Row 2: 本机环境
    env_issues: list[str] = []
    if not env["bash"]:
        env_issues.append("Bash 缺失")
    if not nsis_ok:
        env_issues.append(f"NSIS(可选): {nsis_detail}")
    if not env["jdk"]:
        env_issues.append("JDK 缺失")
    if not android_sdk:
        env_issues.append("Android SDK 缺失")
    if not env["ndk_dir"]:
        env_issues.append("NDK 缺失")
    if rust_target is False:
        env_issues.append("Rust 目标 aarch64-linux-android 缺失")
    if not signing_ok:
        env_issues.append("Android release 签名缺失")
    if not env["pillow"]:
        env_issues.append("Pillow 未安装")
    host_ok = not env_issues
    host_summary = (
        "Bash/NSIS/Android SDK/JDK/NDK/Rust/签名 全部就绪"
        if host_ok
        else " | ".join(env_issues)
    )

    # Row 3: 无损媒体缓存
    res_issues: list[str] = []
    if delta["state"] != "v2":
        res_issues.append(f"媒体 v2={_delta_summary_text(delta)}")
    if pak.get("windows_exists") and pak.get("windows_stale_vs_v2"):
        res_issues.append("Windows media.pak 早于 v2 staging")
    if pak.get("android_exists") and pak.get("android_stale_vs_v2"):
        res_issues.append("Android media.pak 早于 v2 staging")
    if pak.get("windows_exists"):
        pak_tag = f"Win={fmt_mib(pak['windows_bytes'])}"
    elif pak.get("android_exists"):
        pak_tag = f"And={fmt_mib(pak['android_bytes'])}"
    else:
        pak_tag = "按需构建"
    res_ok = bool(
        delta["state"] == "v2"
        and not pak.get("windows_stale_vs_v2")
        and not pak.get("android_stale_vs_v2")
    )
    res_summary = f"媒体 v2={'OK' if delta['state'] == 'v2' else '待生成'} | media.pak={pak_tag}"
    if res_issues:
        res_summary += " | " + "; ".join(res_issues)

    # Row 4: iOS 云端构建
    ios_issues: list[str] = []
    if not github.get("repo"):
        ios_issues.append("未解析 GitHub 仓库")
    if not auth_sources:
        ios_issues.append("缺少 GitHub 凭据")
    if not github.get("workflow"):
        ios_issues.append(f"{ios_actions.WORKFLOW_FILE} 缺失")
    rb_tag = "OFF" if not rb_enabled else ("RayBurst" if rb_reachable else "HTTP")
    ios_summary = (
        f"Actions={'OK' if github_ok else '异常'} | 下载={rb_tag} | 字体={'OK' if ios_font else '系统字体'}"
        + (f" | 缓存IPA={len(ipas)}" if ipas else "")
    )
    if ios_issues:
        ios_summary += " | " + "; ".join(ios_issues)

    if not ui.console:
        print()
        print("=" * 72)
        print(" 妹！生活 ～単色～ · 纯 Rust 壳发包控制台")
        print(f"  版本与模式  : [{'OK' if ver_ok else 'MISSING'}] {ver_summary}")
        print(f"  本机环境    : [{'OK' if host_ok else 'MISSING'}] {host_summary}")
        print(f"  无损媒体缓存: [{'OK' if res_ok else 'WARN'}] {res_summary}")
        print(f"  iOS 云端构建: [{'OK' if github_ok else 'WARN'}] {ios_summary}")
        print("=" * 72)
        return

    dirty = (
        f" [yellow]({git_info['dirty']} 未提交)[/yellow]"
        if git_info["dirty"]
        else " [green](干净)[/green]"
    )
    header = (
        f"妹！生活 ～単色～ · 纯 Rust 壳发包控制台  "
        f"[dim]branch={git_info['branch']}@{git_info['commit']}[/dim]{dirty}"
    )
    ui.console.print(Panel(header, style="bold cyan", box=box.ROUNDED))

    table = Table(
        box=box.SIMPLE_HEAVY, expand=True, show_header=True, header_style="bold white"
    )
    table.add_column("项目", style="cyan", width=16)
    table.add_column("状态", width=10)
    table.add_column("摘要", overflow="fold")

    def badge(ok: bool, warn: bool = False) -> str:
        if ok:
            return "[bold green]OK[/bold green]"
        if warn:
            return "[bold yellow]WARN[/bold yellow]"
        return "[bold red]MISSING[/bold red]"

    table.add_row("版本与模式", badge(ver_ok and not ver_warn, warn=ver_warn), rich_escape(ver_summary))
    table.add_row("本机环境", badge(host_ok, warn=bool(env["bash"] and not host_ok)), rich_escape(host_summary))
    table.add_row("无损媒体缓存", badge(res_ok, warn=True), rich_escape(res_summary))
    table.add_row("iOS 云端构建", badge(github_ok, warn=True), rich_escape(ios_summary))
    ui.console.print(table)


def print_profile_table() -> None:
    print("可用的打包 profile：")
    print()
    for profile in PROFILES.values():
        flags = ["需要 Data"] if profile.needs_data else []
        suffix = f" [{', '.join(flags)}]" if flags else ""
        print(f"  {profile.name:<13} {profile.title}{suffix}")
        print(f"  {'':<13} {profile.summary}")
        print(f"  {'':<13} 脚本: {profile.script}")
        print()
    print("宏与检查：")
    print("  release       windows + android + ios（一键三端，自动复用 media.pak 并跑 release_audit）")
    print("  release-four  Windows 上核验并复用同提交 Linux 双包，再构建三端并严格校验四端（含 NSIS）")
    print("  all           cli + windows + android + ios")
    print("  release-all   Windows 上先校验并复用 macos + linux，再执行 release，最终严格校验五端")
    print("  --verify-only 仅严格校验所选 profile，不构建、不派发 Actions")
    print("  verify        检查已存在产物的结构、大小、SHA-256 与 release_audit")


def expand_profile(name: str) -> list[str]:
    if name in MACROS:
        return list(MACROS[name])
    if name == "verify":
        return []
    return [name]


def reused_desktops(names: Sequence[str]) -> tuple[str, ...]:
    if "windows" not in names:
        return ()
    return tuple(name for name in names if name in artifact_verify.DESKTOP)


def _scan_player_saves(root: Path) -> list[str]:
    """Return player save/backup files under root that packaging must not delete."""
    if not root.is_dir():
        return []
    found: list[str] = []
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames.sort()
        for name in sorted(filenames):
            path = Path(dirpath) / name
            lower = name.casefold()
            reason = None
            if lower.startswith("savedata") and ".sav" in lower:
                reason = "player save slot"
            elif lower == "_bg_resume.sav":
                reason = "background resume save"
            elif lower.endswith(".sav.prev") or ".sav." in lower:
                reason = "save backup"
            elif lower.endswith(".sav"):
                if lower == "system.sav":
                    try:
                        if build_manifest.hash_file(path) != build_manifest.RETAIL_SYSTEM:
                            reason = "non-retail System.sav"
                    except OSError:
                        reason = "unreadable System.sav"
                else:
                    reason = "player save"
            if reason:
                found.append(f"{path.relative_to(root).as_posix()} ({reason})")
    return found


def append_option(args: list[str], flag: str, value: str | None = None) -> None:
    args.append(flag)
    if value is not None:
        args.append(value)


def expected_ios_output(opts: Options, profile_name: str = "ios-inject") -> Path:
    if opts.ios_out:
        return user_path(opts.ios_out)
    return (
        REPO_ROOT
        / "work/out/dist/shell-ios"
        / opts.version
        / f"ImoutoLife-{opts.version}-shell-ios-arm64-full.ipa"
    )


def expected_ios_engine_ipa(opts: Options) -> Path:
    return (
        WORK_OUT
        / "ios-actions"
        / f"ImoutoLife-{opts.version}-shell-ios-arm64-unsigned.ipa"
    )


def write_ios_checksums(output: Path) -> Path:
    sums = output.parent / "SHA256SUMS.txt"
    sums.parent.mkdir(parents=True, exist_ok=True)
    fd, temp_name = tempfile.mkstemp(
        prefix=f".{sums.name}.",
        suffix=".tmp",
        dir=str(sums.parent),
    )
    temp = Path(temp_name)
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as handle:
            fd = -1
            handle.write(f"{hash_file(output)}  {output.name}\n")
        os.replace(temp, sums)
    finally:
        if fd >= 0:
            try:
                os.close(fd)
            except OSError:
                pass
        if temp.exists():
            temp.unlink(missing_ok=True)
    return sums


def _ios_identity_args(opts: Options) -> list[str]:
    args = []
    if opts.identity:
        args.extend(["--expected-sha", opts.identity.git_sha,
                     "--build-number", str(opts.identity.numbers["ios"])])
    if opts.ios_request_id:
        args.extend(["--request-id", opts.ios_request_id])
    return args


def _candidate_path(platform_name: str, opts: Options) -> Path:
    if platform_name in ("ios", "ios-inject"):
        return expected_ios_output(opts, platform_name)
    suffix = ".zip" if platform_name == "windows" else ".apk"
    return next(spec.path for spec in archive_specs(platform_name, opts.version)
                if spec.path.suffix == suffix)


def _desktop_binary(name: str, opts: Options) -> Path:
    if name == "linux":
        binary = artifact_verify.linux_input(opts, "binary", REPO_ROOT)
        if binary is not None:
            return binary
    sha = artifact_verify.source_sha(opts, REPO_ROOT)
    return REPO_ROOT / f"work/out/{name}-shell" / sha / opts.version / "wolf-shell"


def _reuse_binary(name: str, opts: Options) -> bool:
    return opts.skip_build or (
        name == "linux" and artifact_verify.linux_input(opts, "binary", REPO_ROOT) is not None
    )


def _desktop_commands(name: str, opts: Options, bash: str) -> list[Command]:
    profile = PROFILES[name]
    source_id = f"imouto/{artifact_verify.source_sha(opts, REPO_ROOT)}/{opts.version}/"
    common = ["--version", opts.version]
    if opts.dry_run:
        common.append("--dry-run")
    commands = []
    if not _reuse_binary(name, opts):
        commands.append(Command(
            f"{name}-build", f"原生编译 {name} wolf-shell",
            [bash, f"tools/build-shell-{name}.sh", *common], True, source_id=source_id,
        ))
    args = [bash, profile.script, *common, "--data-root", shell_path(resolve_data_root(opts.data_root)),
            "--bin", shell_path(_desktop_binary(name, opts))]
    if name == "macos":
        mac = artifact_verify.macos_options(opts)
        args.extend(["--build-number", mac.build_number, "--sign", mac.sign])
        if mac.notarize:
            args.append("--notarize")
    else:
        for key in ("appimagetool", "runtime_file"):
            value = artifact_verify.linux_input(opts, key, REPO_ROOT)
            if value is not None:
                args.extend(["--" + key.replace("_", "-"), shell_path(value)])
    commands.append(Command(name, profile.title, args, True, source_id=source_id))
    return commands


def build_commands(profile_name: str, opts: Options, bash: str) -> list[Command] | None:
    if profile_name in artifact_verify.DESKTOP:
        return _desktop_commands(profile_name, opts, bash)
    profile = PROFILES[profile_name]
    version = opts.version
    data_root = shell_path(opts.data_root)
    commands: list[Command] = []

    if profile_name == "media-stage":
        delta_root = REPO_ROOT / "work/out/delta" / f"shell-{version}"
        delta_dest = delta_root / "media-src"
        delta_report = delta_root / "delta-report.json"
        delta_script = str(REPO_ROOT / "tools/package/delta_media.py")
        data_abs = str(resolve_data_root(opts.data_root))
        manifest_abs = str(REPO_ROOT / "tools/package/release-data.manifest")

        if opts.dry_run:
            args = [
                sys.executable,
                delta_script,
                "--root",
                data_abs,
                "--manifest",
                manifest_abs,
                "--dest",
                str(delta_dest),
                "--dry-run",
            ]
            for prefix in MEDIA_PREFIXES:
                args.extend(["--include-prefix", prefix])
            commands.append(
                Command("media-stage", profile.title, args, native_dry_run=True)
            )
            return commands

        media_raw = find_media_raw()
        if not (opts.skip_build and media_raw is not None):
            commands.append(
                Command(
                    "media-stage-build",
                    "构建 canonical RGBA 解码器 (media-raw)",
                    [
                        bash,
                        "-c",
                        "source tools/env.sh >/dev/null 2>&1 && "
                        "cargo build -q -p wolf-game --bin media-raw",
                    ],
                    native_dry_run=False,
                )
            )
        raw_exe = (
            str(media_raw)
            if media_raw is not None
            else str(
                REPO_ROOT
                / "target/debug"
                / ("media-raw.exe" if platform.system() == "Windows" else "media-raw")
            )
        )
        delta_status = inspect_delta_status(version)
        verify_existing = delta_status["state"] == "v2" and not opts.force
        args = [
            sys.executable,
            delta_script,
            "--root",
            data_abs,
            "--manifest",
            manifest_abs,
            "--raw-decoder",
            raw_exe,
            "--dest",
            str(delta_dest),
        ]
        for prefix in MEDIA_PREFIXES:
            args.extend(["--include-prefix", prefix])
        if verify_existing:
            args.append("--verify-only")
            label = "核验现有 WOLFDLT1 v2 媒体 staging"
        else:
            args.extend(["--report-json", str(delta_report)])
            label = "生成 WOLFDLT1 v2 无损媒体 staging"
        commands.append(Command("media-stage", label, args, native_dry_run=True))
        return commands

    if profile_name == "windows":
        script_path = to_posix_path(REPO_ROOT / profile.script)
        args = [bash, script_path, "--version", version, "--data-root", data_root]
        if not (resolve_data_root(opts.data_root) / "media.pak").is_file():
            args.append("--pack-media")
            delta_source = find_delta_source(version)
            if delta_source is not None:
                args.extend(["--delta-src", shell_path(delta_source)])
        makensis = find_makensis()
        if makensis and check_nsis_health(makensis)[0]:
            args.append("--nsis")
        if opts.skip_build:
            args.append("--skip-build")
        if opts.force:
            args.append("--force")
        if opts.dry_run:
            args.append("--dry-run")
        commands.append(
            Command(
                "windows",
                profile.title,
                args,
                native_dry_run=profile.native_dry_run,
                identity=opts.identity,
                media=_candidate_path("windows", opts).with_suffix("") / "Data/media.pak",
            )
        )
        return commands

    if profile_name == "android":
        script_path = to_posix_path(REPO_ROOT / profile.script)
        release_out = f"work/out/dist/shell-android/{version}"
        args = [
            bash,
            script_path,
            "--version",
            version,
            "--data-root",
            data_root,
            "--release",
            "--out-dir",
            release_out,
        ]
        if opts.identity:
            args.extend(["--version-code", str(opts.identity.numbers["android"])])
        reusable_pak = None if opts.force else find_reusable_media_pak(version, opts)
        if reusable_pak is not None:
            args.extend(["--media-pak", shell_path(reusable_pak)])
        else:
            if opts.batch and opts.skip_build and (WORK_OUT / "android/media.pak").exists():
                raise build_manifest.ManifestError("无法确认 Android 缓存媒体来源，请取消 --skip-build")
            delta_source = find_delta_source(version)
            if delta_source is not None:
                args.extend(["--delta-src", shell_path(delta_source)])
        if opts.skip_build:
            args.append("--skip-build")
        if opts.dry_run:
            args.append("--dry-run")
        commands.append(
            Command(
                "android",
                profile.title,
                args,
                native_dry_run=profile.native_dry_run,
                identity=opts.identity,
                media=reusable_pak or WORK_OUT / "android/media.pak",
            )
        )
        return commands

    if profile_name == "ohos":
        script_path = to_posix_path(REPO_ROOT / profile.script)
        args = [
            bash,
            script_path,
            "--build-unsigned-hap",
            "--profile",
            "release-dist",
            "--game-data",
            data_root,
        ]
        reusable_pak = None if opts.force else find_reusable_media_pak(version, opts)
        if reusable_pak is not None:
            args.extend(["--media-pak", shell_path(reusable_pak)])
        if opts.dry_run:
            args.append("--dry-run")
        commands.append(
            Command(
                "ohos",
                profile.title,
                args,
                native_dry_run=profile.native_dry_run,
            )
        )
        return commands

    if profile_name == "ios":
        engine_out = expected_ios_engine_ipa(opts)
        actions_args = [
            sys.executable,
            str(REPO_ROOT / "tools/package/ios_actions.py"),
            "--version",
            version,
            "--engine-out",
            str(engine_out),
            *_ios_identity_args(opts),
        ]
        if opts.ios_ref:
            actions_args.extend(["--ref", opts.ios_ref])
        if opts.ios_run_id:
            actions_args.extend(["--run-id", opts.ios_run_id])
        if opts.dry_run:
            actions_args.append("--dry-run")
        if opts.no_rayburst:
            actions_args.append("--no-rayburst")
        commands.append(
            Command(
                "ios-actions",
                "GitHub Actions 构建纯 Rust iOS shell engine-only IPA",
                actions_args,
                native_dry_run=bool(opts.dry_run),
            )
        )

        output = expected_ios_output(opts, "ios")
        data = injection_data_root(opts)
        inject_args = [
            sys.executable,
            str(REPO_ROOT / "tools/package/ios_inject_data.py"),
            str(engine_out),
            str(data),
            "--out",
            str(output),
        ]
        font = find_ios_font(opts)
        if font is not None:
            inject_args.extend(["--font", str(font)])
        if opts.force:
            inject_args.append("--force")
        commands.append(
            Command(
                "ios-inject",
                "本地注入 Data 与 media.pak 生成可重签完整 iOS IPA",
                inject_args,
                native_dry_run=False,
                media=data / "media.pak",
                engine=engine_out,
            )
        )
        return commands

    if profile_name == "ios-inject":
        if not opts.ios_ipa:
            return None
        output = expected_ios_output(opts, "ios-inject")
        data = injection_data_root(opts)
        engine = user_path(opts.ios_ipa)
        inject_args = [
            sys.executable,
            str(REPO_ROOT / "tools/package/ios_inject_data.py"),
            str(engine),
            str(data),
            "--out",
            str(output),
        ]
        font = find_ios_font(opts)
        if font is not None:
            inject_args.extend(["--font", str(font)])
        if opts.force:
            inject_args.append("--force")
        commands.append(
            Command("ios-inject", profile.title, inject_args, native_dry_run=False,
                    media=data / "media.pak", engine=engine)
        )
        return commands

    if profile_name == "cli":
        script_path = to_posix_path(REPO_ROOT / profile.script)
        args = [bash, script_path, "--version", version]
        if opts.skip_build:
            args.append("--skip-build")
        if opts.verify:
            args.extend(["--verify", "--data-root", data_root])
        commands.append(Command("cli", profile.title, args, native_dry_run=False))
        return commands

    return None


def print_plan(commands: Sequence[Command], *, dynamic_media_hint: bool = False) -> None:
    print("将要执行：")
    for command in commands:
        print(f"  [{command.profile}] {command.label}")
        print(f"    $ {format_command(command.argv)}")
    if dynamic_media_hint:
        print(
            "  提示: 前序步骤生成无损 media-src / media.pak 后，"
            "后续平台会自动复用 --media-pak / --delta-src。"
        )


def _desktop_preflight(
    name: str, opts: Options, *, reuse: bool,
) -> list[str]:
    problems: list[str] = []
    specs = artifact_verify.desktop_specs(name, opts, REPO_ROOT)
    folder = specs[0].path.parent
    binary = _desktop_binary(name, opts)
    required = {"git"}
    if not (REPO_ROOT / "tools/release_audit.py").is_file():
        problems.append("缺少 tools/release_audit.py")
    if reuse:
        for spec in specs:
            exists = spec.path.is_dir() if spec.kind == "app" else spec.path.is_file()
            if not exists or spec.path.is_symlink():
                problems.append(f"{name} 缺少可复用的 {spec.path.name}，请先在原生主机构建并同步完整目录")
    else:
        if os.path.lexists(folder):
            problems.append(f"{name} 输出目录已存在，原生脚本不支持覆盖，请先核对或移走旧产物")
        if not (REPO_ROOT / PROFILES[name].script).is_file():
            problems.append(f"缺少 {PROFILES[name].script}")
        if not _reuse_binary(name, opts):
            required.add("cargo")
            if not (REPO_ROOT / f"tools/build-shell-{name}.sh").is_file():
                problems.append(f"缺少 tools/build-shell-{name}.sh")
            if os.path.lexists(binary.parent):
                problems.append(f"{name} 编译目录已存在，核对来源后可用 --skip-build")
        if name == "macos":
            if platform.system() != "Darwin" or platform.machine().lower() not in {"arm64", "aarch64"}:
                problems.append("macos 需在 Apple Silicon macOS 主机上打包")
            required.add("hdiutil")
            if opts.macos_sign != "unsigned":
                required.add("codesign")
            if opts.macos_sign == "developer-id":
                required.add("spctl")
                print("macOS 需在钥匙串中配置唯一的 Developer ID Application 身份")
            if opts.macos_notarize:
                required.update(("ditto", "xcrun"))
                print("公证将提交 app 和 DMG 给 Apple，需配置 imouto-macos-notary 钥匙串配置")
        else:
            try:
                linux_bundle.native_host()
            except (ValueError, OSError, AttributeError):
                problems.append("linux 需在 x86_64 Linux (glibc) 主机上打包")
            required.update(("readelf", "desktop-file-validate"))
            tool = artifact_verify.linux_input(opts, "appimagetool", REPO_ROOT)
            if not tool or not tool.is_file() or tool.is_symlink() or not os.access(tool, os.X_OK):
                problems.append("缺少可执行的 --linux-appimagetool 或 APPIMAGETOOL")
            elif tool in (binary, artifact_verify.linux_input(opts, "runtime_file", REPO_ROOT)):
                problems.append("appimagetool、runtime 与 wolf-shell 必须使用不同文件")
    if name == "linux":
        required.add("docker" if linux_bundle.audit_image() else "unsquashfs")
        runtime = artifact_verify.linux_input(opts, "runtime_file", REPO_ROOT)
        if not runtime or not runtime.is_file() or runtime.is_symlink():
            problems.append("缺少可信 --linux-runtime-file 或 APPIMAGETOOL_RUNTIME_FILE")
        elif runtime == binary:
            problems.append("runtime 和 wolf-shell 必须使用不同文件")
    if (reuse and name == "linux") or (not reuse and _reuse_binary(name, opts)):
        if not binary.is_file() or binary.is_symlink():
            problems.append(f"{name} 缺少可信 wolf-shell" + ("，可指定 --linux-binary" if name == "linux" else ""))
        if name == "linux" and not binary.with_name("build.json").is_file():
            problems.append("linux 缺少可信 wolf-shell 同目录的 build.json")
    missing = [tool for tool in sorted(required) if not shutil.which(tool)]
    if missing:
        problems.append(f"{name} 缺少工具 {', '.join(missing)}")
    return problems


def _print_candidate_plan(names: Sequence[str], opts: Options, *, reuse: Sequence[str]) -> None:
    print("候选产物（存在性检查，完整校验另行执行）")
    required = {spec.path for spec in specs_for_profiles(names, opts) if spec.required}
    for name in names:
        for spec in specs_for_profiles([name], opts):
            state = "拟复用" if name in reuse else "拟构建"
            if spec.path.is_symlink():
                state = "校验失败，链接"
            elif not spec.path.exists():
                state += "，缺失" if spec.path in required else "，可选未生成"
            elif spec.path.is_dir() != (spec.kind == "app"):
                state = "校验失败，类型错误"
            else:
                state += "，已存在待核验" if name in reuse else "，已有旧产物"
            print(f"  [{name}] {state}  {rel(spec.path)}")
        if name in artifact_verify.DESKTOP and name not in reuse:
            print(f"  [{name}] {'复用' if _reuse_binary(name, opts) else '拟原生编译'} wolf-shell")
        if name == "ios" and name not in reuse and opts.ios_run_id:
            print("  [ios] 拟复用已记录的 Actions run，注入后只交付 full IPA")


def preflight(
    profile_names: Sequence[str], opts: Options, for_dry_run: bool
) -> tuple[list[str], list[str]]:
    errors: list[str] = []
    warnings: list[str] = []
    if not is_valid_version(opts.version):
        errors.append(
            f"版本号格式无效: {opts.version!r}（仅允许数字点分段与可选 -suffix，如 0.1.6）"
        )

    bash = find_bash()
    if not bash:
        errors.append("未找到 bash（已排除 WSL system32 shim）。Windows 请安装 Git for Windows。")
    else:
        print("Bash: OK")

    profiles = [PROFILES[name] for name in profile_names if name in PROFILES]
    desktop = [p.name for p in profiles if p.name in artifact_verify.DESKTOP]
    reuse = bool(reused_desktops(profile_names))
    if desktop and reuse and platform.system() != "Windows":
        (warnings if for_dry_run else errors).append(
            f"组合构建须在 Windows 执行，先在原生环境生成 {' / '.join(desktop)} 产物"
        )
    for name in desktop:
        try:
            problems = _desktop_preflight(name, opts, reuse=reuse)
        except (ValueError, OSError):
            errors.append(f"{name} 版本、来源或输入参数无效，请核对 --list 及 --help")
        else:
            (warnings if for_dry_run else errors).extend(problems)
    needs_data_profiles = [profile for profile in profiles if profile.needs_data]
    if needs_data_profiles:
        only_injection = all(
            profile.name in {"ios", "ios-inject"} for profile in needs_data_profiles
        )
        data = (
            injection_data_root(opts)
            if only_injection
            else resolve_data_root(opts.data_root)
        )
        if not (data / "BasicData").is_dir():
            errors.append("数据根缺少 BasicData，请检查 --data-root")
        else:
            print("数据根: [OK]")

    if any(profile.name in {"windows", "android", "media-stage"} for profile in profiles):
        if not pillow_version():
            errors.append(
                "Pillow 未安装；无损媒体打包需要 Pillow。"
                " 请运行 python -m pip install Pillow"
            )

    if any(profile.name in {"windows", "android"} for profile in profiles):
        delta_status = inspect_delta_status(opts.version)
        if delta_status["state"] == "legacy":
            warnings.append(
                f"work/out/delta/shell-{opts.version} 为旧版缓存（缺少 schema={DELTA_REPORT_SCHEMA}），"
                "将被忽略并按 v2 重建。"
            )
        elif delta_status["state"] == "v2":
            print(f"媒体 v2 缓存: {_delta_summary_text(delta_status)}")

    if "windows" in profile_names:
        makensis = find_makensis()
        if makensis and check_nsis_health(makensis)[0]:
            print("NSIS: OK")
        elif tuple(profile_names) == MACROS["release-four"]:
            errors.append("四端候选需要 NSIS 安装器，请检查 makensis 和插件")
        elif makensis:
            warnings.append("NSIS 环境异常（将跳过安装包）")
        else:
            warnings.append("未找到 makensis.exe；windows 将只生成便携目录和 zip。")
        if not (WORK_OUT / "retail_saves/System.sav").is_file() and not (
            resolve_data_root(opts.data_root) / "Save/System.sav"
        ).is_file():
            warnings.append("未找到干净 System.sav；打包脚本会失败或回退到本地模板。")
        win_zip = next(
            (spec.path for spec in specs_for_profiles(["windows"], opts) if spec.path.suffix == ".zip"),
            None,
        )
        if win_zip is not None:
            win_base = win_zip.parent
            win_stage = win_base / f"ImoutoLife-{opts.version}-shell-windows-amd64"
            existing = [
                path for path in (
                    win_stage,
                    win_zip,
                    win_base / f"{win_stage.name}-setup.exe",
                    win_base / "SHA256SUMS.txt",
                )
                if path.exists()
            ]
            if existing and not opts.force:
                errors.append(f"Windows 输出已存在且未加 --force: {rel(existing[0])}")
            saves = _scan_player_saves(win_base)
            if saves:
                errors.append(
                    "Windows 输出目录含玩家存档或备份，拒绝覆盖: " + ", ".join(saves[:5])
                )

    if "android" in profile_names:
        jdk = find_jdk()
        ndk_dir, ndk_rev = find_android_ndk()
        if jdk:
            print("JDK: OK")
        else:
            warnings.append("未探测到 JDK/keytool；Android 签名构建需要 JDK 17-24。")
        if ndk_dir:
            print("NDK: OK")
        elif not opts.skip_build:
            warnings.append("未探测到 Android NDK；非 --skip-build 需要 ANDROID_NDK_HOME。")
        sdk_dir = find_android_sdk()
        if sdk_dir:
            print("Android SDK: OK")
        else:
            warnings.append(
                "未探测到 Android SDK（platform-tools/build-tools）；"
                "请设置 ANDROID_HOME / ANDROID_SDK_ROOT。"
            )
        rust_target = rust_target_installed("aarch64-linux-android")
        if rust_target is True:
            print("Rust 目标: aarch64-linux-android [OK]")
        elif rust_target is False and not opts.skip_build:
            warnings.append(
                "未安装 Rust 目标 aarch64-linux-android；非 --skip-build 需要执行 "
                "rustup target add aarch64-linux-android。"
            )
        if for_dry_run:
            print("Android 签名: 预览不读取凭据，执行时必须提供正式签名")
        elif load_android_release_signing() is not None:
            print("Android 签名: release 就绪")
        else:
            msg = (
                "未找到完整的 Android release 签名材料；需要 "
                "work/out/android/private/*.keystore + release-keystore.txt，"
                "或设置 IMOUTO_KEYSTORE_FILE / IMOUTO_KEY_ALIAS / IMOUTO_KEYSTORE_PASSWORD。"
            )
            errors.append(msg)
        android_dir = WORK_OUT / "dist/shell-android" / opts.version
        android_apk = android_dir / f"ImoutoLife-{opts.version}-shell-android-arm64.apk"
        if android_apk.exists() and not opts.force:
            errors.append(f"Android 输出已存在且未加 --force: {rel(android_apk)}")
        saves = _scan_player_saves(android_dir)
        if saves:
            errors.append(
                "Android 输出目录含玩家存档或备份，拒绝覆盖: " + ", ".join(saves[:5])
            )

    if "ohos" in profile_names:
        ohos_rust_target = rust_target_installed("aarch64-unknown-linux-ohos")
        if ohos_rust_target is True:
            print("Rust 目标: aarch64-unknown-linux-ohos [OK]")
        elif ohos_rust_target is False:
            warnings.append(
                "未安装 Rust 目标 aarch64-unknown-linux-ohos；需要执行 "
                "rustup target add aarch64-unknown-linux-ohos。"
            )
        ohos_dir = WORK_OUT / "dist/shell-ohos" / opts.version
        ohos_hap = ohos_dir / f"ImoutoLife-{opts.version}-shell-ohos-arm64-full-unsigned.hap"
        if ohos_hap.exists() and not opts.force:
            errors.append(f"OHOS 输出已存在且未加 --force: {rel(ohos_hap)}")
        saves = _scan_player_saves(ohos_dir)
        if saves:
            errors.append(
                "OHOS 输出目录含玩家存档或备份，拒绝覆盖: " + ", ".join(saves[:5])
            )

    def check_injection_data(
        data: Path, label: str, *, windows_will_build: bool
    ) -> None:
        media = data / "media.pak"
        if not media.is_file():
            if windows_will_build:
                print(
                    f"{label}: Data/media.pak 将由前序 windows 步骤生成 "
                    f"({rel(WORK_OUT / 'dist/shell' / opts.version / f'ImoutoLife-{opts.version}-shell-windows-amd64' / 'Data')})"
                )
            elif for_dry_run:
                warnings.append(
                    f"{label} 需要已打包的 Data/media.pak"
                    "（可由 windows 生成，或用 --data-root 指定含 media.pak 的 Data）"
                )
            else:
                errors.append(
                    f"{label} 需要已打包的 Data/media.pak；请先运行 windows "
                    "生成标准 Data，或用 --data-root 指定对应 Data。"
                )
        else:
            delta_status = inspect_delta_status(opts.version)
            if (
                delta_status["state"] == "v2"
                and media.stat().st_mtime < float(delta_status["mtime"] or 0.0)
            ):
                warnings.append(
                    f"{rel(media)} 早于当前 v2 delta 报告；建议先重跑 windows 刷新 media.pak。"
                )
            elif delta_status["state"] == "legacy":
                warnings.append(
                    f"当前仅发现旧版 delta 缓存，请确认 {rel(media)} 已由新版 v2 流程产出。"
                )
        if not (data / "Save/System.sav").is_file():
            if windows_will_build:
                warnings.append(
                    f"{label}: 当前 Data 缺少 Save/System.sav，将使用前序 windows 步骤生成的 packaged Data。"
                )
            elif for_dry_run:
                warnings.append(f"{label} 的 Data 缺少 Save/System.sav")
            else:
                errors.append(f"{label} 的 Data 缺少 Save/System.sav")

    if "ios" in profile_names:
        workflow_path = REPO_ROOT / ".github/workflows" / ios_actions.WORKFLOW_FILE
        if not workflow_path.is_file():
            errors.append(f"缺少 iOS shell Actions workflow: {ios_actions.WORKFLOW_FILE}")
        if for_dry_run:
            print("iOS Actions: 预览不探测凭据或派发任务")
        else:
            github = inspect_github_env()
            if not github.get("repo"):
                errors.append("未解析到 GitHub 仓库，无法触发 iOS Actions")
            elif not github.get("auth"):
                errors.append("未找到 GitHub 凭据，请设置 GITHUB_TOKEN/GH_TOKEN 或配置本地凭据管理器")
            else:
                print("GitHub Actions: 凭据已配置")
        if opts.ios_ref:
            try:
                ios_actions.resolve_ref(opts.ios_ref)
            except ios_actions.IosActionsError:
                errors.append("--ios-ref 无效")
        if opts.ios_run_id:
            raw_run_id = str(opts.ios_run_id).strip()
            if not raw_run_id.isdigit() or int(raw_run_id) <= 0:
                errors.append("--ios-run-id 必须是正整数")
            else:
                print(f"iOS Actions 复用 run: #{int(raw_run_id)}")
        check_injection_data(
            injection_data_root(opts),
            "ios",
            windows_will_build="windows" in profile_names,
        )
        if opts.ios_font and not user_path(opts.ios_font).is_file():
            errors.append("--ios-font 指定的字体不存在")
        elif not find_ios_font(opts):
            warnings.append(
                "未找到 work/out/ios-fonts/NotoSansCJKsc-Bold.otf；iOS 将回退到系统字体。"
            )
        output = expected_ios_output(opts, "ios")
        if output.exists() and not opts.force:
            errors.append("iOS 输出已存在且未加 --force")

    if "ios-inject" in profile_names:
        if not opts.ios_ipa:
            errors.append("ios-inject 需要 --ios-ipa 指定 engine-only IPA。")
        elif not user_path(opts.ios_ipa).is_file():
            errors.append("iOS 输入 IPA 不存在")
        check_injection_data(
            injection_data_root(opts), "ios-inject", windows_will_build=False
        )
        if opts.ios_font and not user_path(opts.ios_font).is_file():
            errors.append("--ios-font 指定的字体不存在")
        elif not find_ios_font(opts):
            warnings.append(
                "未找到 work/out/ios-fonts/NotoSansCJKsc-Bold.otf；iOS 将回退到系统字体。"
            )
        output = expected_ios_output(opts, "ios-inject")
        if output.exists() and not opts.force:
            errors.append("iOS 输出已存在且未加 --force")

    if opts.skip_build:
        exe_ext = ".exe" if platform.system() == "Windows" else ""
        if "cli" in profile_names and not (REPO_ROOT / f"target/release/wolf-cli{exe_ext}").is_file():
            errors.append(f"--skip-build 但 target/release/wolf-cli{exe_ext} 不存在。")
        if "windows" in profile_names and not (
            REPO_ROOT / f"target/release-dist/wolf-shell{exe_ext}"
        ).is_file():
            errors.append(
                f"--skip-build 但 target/release-dist/wolf-shell{exe_ext} 不存在。"
            )
        if "android" in profile_names and not (
            REPO_ROOT / "android-shell/app/src/main/jniLibs/arm64-v8a/libwolf_shell.so"
        ).is_file():
            errors.append(
                "--skip-build 但 android-shell/app/src/main/jniLibs/arm64-v8a/libwolf_shell.so 不存在。"
            )
        if "media-stage" in profile_names and find_media_raw() is None and not for_dry_run:
            warnings.append("--skip-build 但 media-raw 不存在，将自动编译 media-raw。")

    for message in warnings:
        print(f"WARN: {message}")
    for message in errors:
        print(f"ERROR: {message}")
    return errors, warnings


def _kill_process_tree(proc: subprocess.Popen[str]) -> None:
    if proc.poll() is not None:
        return
    if platform.system() == "Windows":
        subprocess.run(
            ["taskkill", "/F", "/T", "/PID", str(proc.pid)],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            check=False,
        )
    else:
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except (ProcessLookupError, PermissionError):
            proc.kill()


def extract_failure_diagnostics(log_text: str, max_lines: int = 12) -> list[str]:
    """Extract the most actionable root-cause lines from a failed build log."""
    raw_lines = [line.rstrip() for line in log_text.splitlines()]
    non_empty = [line for line in raw_lines if line.strip()]
    if not non_empty:
        return []

    for idx, line in enumerate(raw_lines):
        if "FAILURE: Build failed with an exception." in line or "* What went wrong:" in line:
            block = [ln for ln in raw_lines[idx : idx + 12] if ln.strip()]
            return block[:max_lines]

    patterns = (
        r"\bError:\s",
        r"\berror:\s",
        r"\berror\[E\d+\]",
        r"\bERROR:\s",
        r"Can't read",
        r"Access (?:is )?denied",
        r"PermissionError",
        r"Android NDK was not found",
        r"not found",
        r"Keystore was tampered with",
        r"\b(?:apksigner|jarsigner|zipalign|aapt2)\b.*(?:error|fail|exception|invalid|unable)",
        r"Traceback \(most recent call last\):",
        r"\bFAILED\b",
        r"FAIL\b",
    )
    compiled = re.compile("|".join(patterns), re.IGNORECASE)
    matched = [line for line in non_empty if compiled.search(line)]
    if matched:
        return matched[-max_lines:]
    return non_empty[-max_lines:]


def _pending_ios_run_path(version: str) -> Path:
    return WORK_OUT / "ios-actions" / f"pending-run-{version}-{uuid.uuid4().hex}.json"


def _build_ios_dispatch_command(opts: Options, run_id_out: Path) -> Command:
    args = [
        sys.executable,
        str(REPO_ROOT / "tools/package/ios_actions.py"),
        "--version",
        opts.version,
        "--dispatch-only",
        "--run-id-out",
        str(run_id_out),
        *_ios_identity_args(opts),
    ]
    if opts.ios_ref:
        args.extend(["--ref", opts.ios_ref])
    if opts.dry_run:
        args.append("--dry-run")
    return Command(
        "ios-actions-dispatch",
        "提前并行触发 GitHub Actions iOS shell 构建",
        args,
        native_dry_run=bool(opts.dry_run),
    )


def _safe_message(message: str) -> str:
    if re.search(r"(?:[a-zA-Z]:[\\/]|\\\\|(?<![\w.])/(?!/)|://)", message):
        return "[已隐藏包含本地路径或 URL 的输出]" + ("\n" if message.endswith("\n") else "")
    return message


def run_command(command: Command, session: str) -> int:
    LOG_DIR.mkdir(parents=True, exist_ok=True)
    log_path = LOG_DIR / f"{session}-{command.profile}.log"
    print()
    print(f"==> [{command.profile}] {command.label}")
    print(f"    $ {format_command(command.argv)}")
    print(f"    日志: {rel(log_path)}")
    env = os.environ.copy()
    env.setdefault("PYTHONUTF8", "1")
    env.setdefault("PYTHONIOENCODING", "utf-8")
    python_bin = to_posix_path(sys.executable)
    env["PYTHON_BIN"] = python_bin
    env["PYTHON"] = python_bin
    if command.source_id:
        env["IMOUTO_BUILD_ID"] = command.source_id
        env.pop("IMOUTO_PACKAGE_ID", None)
    if command.identity:
        env["IMOUTO_BUILD_ID"] = command.identity.source_id
        env["IMOUTO_PACKAGE_ID"] = command.identity.package_id(command.profile)
    if command.profile == "windows":
        makensis = find_makensis()
        if makensis:
            env.setdefault("MAKENSIS_BIN", makensis)
    if command.profile == "android":
        ndk_dir, _ = find_android_ndk()
        if ndk_dir:
            env.setdefault("ANDROID_NDK_HOME", str(ndk_dir))
        signing = load_android_release_signing()
        if signing is not None:
            env.setdefault("IMOUTO_KEYSTORE_FILE", signing["path"])
            env.setdefault("IMOUTO_KEY_ALIAS", signing["user"])
            env.setdefault("IMOUTO_KEYSTORE_PASSWORD", signing["password"])
            env.setdefault(
                "IMOUTO_KEY_PASSWORD",
                signing.get("key_password") or signing["password"],
            )

    sensitive = {env.get(key) for key in (
        "IMOUTO_KEYSTORE_FILE", "IMOUTO_KEY_ALIAS", "IMOUTO_KEYSTORE_PASSWORD",
        "IMOUTO_KEY_PASSWORD", "GITHUB_TOKEN", "GH_TOKEN", "RAYBURST_SECRET",
        "LWSMF_RAYBURST_SECRET", "LWSMF_RAYBURST_RPC_SECRET", "RAYBURST_RPC_SECRET",
    )}
    sensitive.update(value for flag, value in zip(command.argv, command.argv[1:])
                     if flag in ("--appimagetool", "--runtime-file", "--bin", "--data-root", "--request-id"))
    sensitive.discard(None)
    sensitive.discard("")
    popen_kwargs: dict[str, Any] = {}
    if platform.system() != "Windows":
        popen_kwargs["start_new_session"] = True

    process: subprocess.Popen[str] | None = None
    captured_lines: list[str] = []
    try:
        with log_path.open("w", encoding="utf-8", errors="replace") as log:
            log.write(f"$ {format_command(command.argv)}\n")
            log.flush()
            process = subprocess.Popen(
                command.argv,
                cwd=str(REPO_ROOT),
                env=env,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                text=True,
                encoding="utf-8",
                errors="replace",
                bufsize=1,
                **popen_kwargs,
            )
            assert process.stdout is not None
            for line in process.stdout:
                line = _safe_message(line)
                for value in sensitive:
                    line = line.replace(value, "<已隐藏>")
                print(line, end="")
                log.write(line)
                captured_lines.append(line)
            code = process.wait()
    except FileNotFoundError:
        print("ERROR: 找不到打包命令或工作目录")
        return 127
    except KeyboardInterrupt:
        if process is not None and process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=3.0)
            except subprocess.TimeoutExpired:
                _kill_process_tree(process)
        print("\n已中断。")
        return 130
    if code == 0:
        print(f"==> [{command.profile}] 完成")
    else:
        print(f"==> [{command.profile}] 失败，退出码 {code}")
        diag = extract_failure_diagnostics("".join(captured_lines))
        if diag:
            print("---- 失败摘要 ----")
            for line in diag:
                print(f"  {line}")
            print("------------------")
        print(f"    日志: {rel(log_path)}")
    return code


def _check_desktop_options(names: Sequence[str], opts: Options) -> None:
    if not is_valid_version(opts.version):
        raise ValueError("无效版本号")
    if "macos" in names:
        if (opts.macos_sign not in ("unsigned", "ad-hoc", "developer-id")
                or opts.macos_notarize and opts.macos_sign != "developer-id"):
            raise ValueError("--macos-notarize 需要 --macos-sign developer-id")
        if opts.macos_build_number and not macos_bundle.valid_number(str(opts.macos_build_number)):
            raise ValueError("--macos-build-number 必须是 1 到 2100000000 的整数")
        artifact_verify.macos_options(opts)
    if "linux" in names:
        linux_bundle.audit_image()
        if not re.fullmatch(linux_bundle.VERSION, opts.version):
            raise ValueError("Linux 版本须为 X.Y.Z 或 X.Y.Z-rcN")
        artifact_verify.linux_input(opts, "runtime_file", REPO_ROOT)
        if "windows" not in names and not opts.verify_only:
            artifact_verify.linux_input(opts, "appimagetool", REPO_ROOT)
        if opts.linux_binary is not None:
            _desktop_binary("linux", opts)


def run_profile(name: str, opts: Options) -> int:
    names = expand_profile(name)
    platforms = ["ios" if p == "ios-inject" else p for p in names
                 if p in (*build_manifest.ARCH, "ios-inject")]
    try:
        if opts.verify_only and (name in {"verify", "media-stage"} or opts.dry_run):
            print("ERROR: --verify-only 需要具体产物或宏，不能与 --dry-run 同用")
            return 2
        _check_desktop_options(names, opts)
        if name == "verify":
            return run_verify_all(opts)
        if opts.verify_only:
            return verify_many(names, opts, strict=True)
        if not platforms:
            if name in artifact_verify.DESKTOP:
                opts = replace(opts, source_sha=build_manifest.git_sha(REPO_ROOT, clean=False))
            return _run_profile(name, opts)
        lock = contextlib.nullcontext() if opts.dry_run else build_manifest.package_lock(REPO_ROOT)
        with lock:
            identity = build_manifest.plan(REPO_ROOT, opts.version, platforms, dry_run=opts.dry_run)
            if "ios" in platforms and opts.ios_out and user_path(opts.ios_out).name != identity.filename("ios"):
                raise build_manifest.ManifestError(f"iOS 输出文件名应为 {identity.filename('ios')}")
            request_id = opts.ios_request_id
            if "ios" in platforms and not opts.ios_run_id and name != "ios-inject":
                request_id = request_id or uuid.uuid4().hex
            print(f"候选包 {identity.version} | Git {identity.git_sha} | 构建号 {identity.numbers}")
            return _run_profile(name, replace(opts, identity=identity, ios_request_id=request_id))
    except (ValueError, ios_actions.IosActionsError) as exc:
        print(f"ERROR: 构建身份或输入校验失败，{_safe_message(str(exc))}")
        return 2
    except OSError:
        print("ERROR: 无法读取或写入打包文件，请检查路径和权限。")
        return 2


def _run_profile(name: str, opts: Options) -> int:
    selected = expand_profile(name)
    reuse = reused_desktops(selected)
    profile_names = [p for p in selected if p not in reuse]
    if not profile_names:
        print(f"unknown profile: {name}")
        return 2
    bash = find_bash()
    if bash is None:
        print("ERROR: 未找到 bash。")
        return 2

    commands: list[Command] = []
    for profile_name in profile_names:
        built = build_commands(profile_name, opts, bash)
        if built is None:
            return 2
        commands.extend(built)
    if not commands:
        return 2

    if name in artifact_verify.DESKTOP or reuse:
        print(f"候选来源 {artifact_verify.source_sha(opts, REPO_ROOT)} | 版本 {opts.version}")
    else:
        print_environment(opts)
    if name != "media-stage":
        _print_candidate_plan(selected, opts, reuse=reuse)
    will_reuse_later = (
        len(profile_names) > 1
        and "windows" in profile_names
        and ("android" in profile_names or "ios" in profile_names)
        and find_reusable_media_pak(opts.version, opts) is None
    )
    print_plan(commands, dynamic_media_hint=will_reuse_later)
    errors, _ = preflight(selected, opts, for_dry_run=opts.dry_run)
    if errors and not opts.dry_run:
        print()
        print("预检失败，未执行打包。")
        return 2

    if opts.dry_run:
        print("dry-run 仅预览计划和依赖，未执行脚本、远程构建或产物审计。")
        return 0

    if reuse and verify_many(reuse, opts, strict=True):
        print(f"{' / '.join(reuse)} 复用校验失败，未触发 Actions 或构建。")
        return 1

    if not opts.yes:
        if not sys.stdin.isatty():
            print()
            print("非交互环境执行打包需要显式 --yes。")
            return 2
        try:
            answer = input("确认执行以上命令？[y/N]: ").strip().lower()
        except EOFError:
            print()
            print("没有收到确认输入；非交互执行请加 --yes。")
            return 2
        if answer not in ("y", "yes"):
            print("已取消。")
            return CANCELLED

    save_config(opts)
    session = time.strftime("%Y%m%d-%H%M%S")
    run_opts = replace(opts)
    if opts.identity:
        run_opts.batch = build_manifest.Batch(
            REPO_ROOT, opts.identity, resolve_data_root(opts.data_root), find_ios_font(opts)
        )
    if (
        len(profile_names) > 1
        and "ios" in profile_names
        and not run_opts.ios_run_id
    ):
        run_id_out = _pending_ios_run_path(run_opts.version)
        run_id_out.unlink(missing_ok=True)
        dispatch_cmd = _build_ios_dispatch_command(run_opts, run_id_out)
        code = run_command(dispatch_cmd, session)
        if code != 0:
            return code
        try:
            payload = json.loads(run_id_out.read_text(encoding="utf-8"))
            if (not isinstance(payload, dict) or type(payload.get("run_id")) is not int
                    or payload["run_id"] <= 0 or payload.get("request_id") != run_opts.ios_request_id
                    or payload.get("version") != run_opts.version
                    or payload.get("head_sha") != run_opts.identity.git_sha
                    or payload.get("build_number") != run_opts.identity.numbers["ios"]):
                raise ValueError
        except (OSError, ValueError):
            print("ERROR: 未得到与本次请求匹配的 iOS 运行记录，停止打包。")
            return 2
        run_opts.ios_run_id = str(payload["run_id"])
        print(f"==> 已并行触发 iOS Actions run_id={run_opts.ios_run_id}，继续本地构建。")

    failed_profiles: list[tuple[str, int]] = []
    succeeded_profiles: list[str] = []
    interactive_batch = len(profile_names) > 1 and not opts.yes and sys.stdin.isatty()
    for idx, profile_name in enumerate(profile_names):
        step_commands = build_commands(profile_name, run_opts, bash)
        step_failed_code: int | None = None
        receipt = None
        if step_commands is None:
            step_failed_code = 2
        else:
            for command in step_commands:
                if command.engine is not None and run_opts.batch:
                    if not command.media or not run_opts.batch.permits_cached_media(command.media):
                        raise build_manifest.ManifestError("iOS 媒体与当前源数据不符，请重新暂存 Windows 数据")
                    receipt = ios_actions.verify_receipt(
                        command.engine, run_opts.identity,
                        run_id=run_opts.ios_run_id, request_id=run_opts.ios_request_id,
                        ref=run_opts.ios_ref,
                    )
                code = run_command(command, session)
                if code != 0:
                    step_failed_code = code
                    break
        if step_failed_code is not None:
            if (
                step_failed_code != 130
                and interactive_batch
                and idx < len(profile_names) - 1
            ):
                print(f"==> [{profile_name}] 失败（exit={step_failed_code}）。")
                if prompt_yes(
                    f"[{profile_name}] 失败（exit={step_failed_code}），是否继续执行剩余平台？",
                    default=False,
                ):
                    failed_profiles.append((profile_name, step_failed_code))
                    continue
            return step_failed_code
        platform_name = "ios" if profile_name == "ios-inject" else profile_name
        if run_opts.batch and platform_name in build_manifest.ARCH:
            output = _candidate_path(profile_name, run_opts)
            command = step_commands[-1]
            if not command.media:
                raise build_manifest.ManifestError(f"{platform_name} 缺少媒体来源")
            run_opts.batch.record(platform_name, output, command.media, installer="--nsis" in command.argv,
                                  receipt=receipt)
            print(f"==> [{platform_name}] 构建清单 {rel(run_opts.batch.path)}")
            if platform_name == "ios":
                sums = write_ios_checksums(output)
                print(f"==> [ios] 校验和已更新: {rel(sums)}")
        succeeded_profiles.append(profile_name)

    verify_failures = 0
    if (run_opts.verify or name == "release" or reuse or name in artifact_verify.DESKTOP) and succeeded_profiles:
        verify_failures = verify_many([*succeeded_profiles, *reuse], run_opts, strict=True)
    if failed_profiles:
        summary = ", ".join(f"{pname}(exit={code})" for pname, code in failed_profiles)
        print(f"==> 以下平台构建失败: {summary}")
        return failed_profiles[0][1]
    if verify_failures:
        return 1
    return 0


check_magic = artifact_verify.check_magic
hash_file = artifact_verify.hash_file
check_low_integrity = artifact_verify.check_low_integrity


def archive_specs(profile_name: str, version: str) -> list[Artifact]:
    return artifact_verify.archive_specs(profile_name, version, repo_root=REPO_ROOT)


def specs_for_profiles(
    profile_names: Iterable[str], opts: Options, ios_output: Path | None = None
) -> list[Artifact]:
    names = tuple(profile_names)
    specs = artifact_verify.specs_for_profiles(
        names,
        opts,
        ios_output=ios_output,
        repo_root=REPO_ROOT,
        expected_ios_output_fn=expected_ios_output,
    )
    if names == MACROS["release-four"]:
        return [replace(spec, required=True) if spec.path.name.endswith("-setup.exe") else spec
                for spec in specs]
    return specs


def verify_checksums(path: Path, summary: CheckSummary) -> bool:
    return artifact_verify.verify_checksums(
        path, summary, repo_root=REPO_ROOT, rel_fn=rel
    )


def verify_specs(specs: Sequence[Artifact], strict: bool) -> CheckSummary:
    return artifact_verify.verify_specs(
        specs, strict, repo_root=REPO_ROOT, rel_fn=rel
    )


def run_release_audit_for_profiles(
    profile_names: Sequence[str], opts: Options, *, strict: bool
) -> int:
    names = list(profile_names)
    failures = 0
    if names:
        failures += artifact_verify.run_release_audit_for_profiles(
            names, opts, strict=strict, repo_root=REPO_ROOT, rel_fn=rel,
            expected_ios_output_fn=expected_ios_output,
        )
    return failures


def _verify_manifest(profiles: Sequence[str], opts: Options, strict: bool) -> int:
    paths = {("ios" if p == "ios-inject" else p): _candidate_path(p, opts)
             for p in profiles if p in (*build_manifest.ARCH, "ios-inject")}
    if not paths:
        return 0
    try:
        count = build_manifest.verify(REPO_ROOT, opts.version, paths, resolve_data_root(opts.data_root),
                                      find_ios_font(opts), strict=strict)
        print(f"构建清单已核对 {count} 个平台")
        return 0
    except (build_manifest.ManifestError, OSError) as exc:
        print(f"ERROR: 构建清单校验失败，{_safe_message(str(exc))}")
        return 1


def verify_many(profile_names: Sequence[str], opts: Options, strict: bool) -> int:
    print()
    print("==> 产物校验")
    specs = specs_for_profiles(profile_names, opts)
    summary = verify_specs(specs, strict=strict)
    summary.failed += _verify_manifest(profile_names, opts, strict)
    audit_failures = run_release_audit_for_profiles(
        profile_names, opts, strict=strict
    )
    print()
    print(
        f"校验汇总: checked={summary.checked} missing={summary.missing} "
        f"failed={summary.failed} hashed={summary.hashed} audit_failed={audit_failures}"
    )
    return 1 if (summary.failed or audit_failures) else 0


def run_verify_all(opts: Options) -> int:
    names = [name for name in PROFILES if name not in {"ios-inject", "media-stage", *artifact_verify.DESKTOP}]
    dist = REPO_ROOT / "work/out/dist"
    desktop = []
    if os.path.lexists(dist / "macos-shell" / opts.version):
        desktop.append("macos")
    linux = dist / "linux-shell"
    if linux.is_dir() and any(os.path.lexists(d / opts.version) for d in linux.iterdir()):
        desktop.append("linux")
    _check_desktop_options(desktop, replace(opts, verify_only=True))
    if opts.dry_run:
        _print_candidate_plan([*names, *desktop], opts, reuse=[*names, *desktop])
        print("dry-run 仅列出校验计划，未执行审计。")
        return 0
    failures = verify_many(names, opts, strict=False)
    if desktop:
        failures |= verify_many(desktop, opts, strict=True)
    return failures


def run_deep_diagnostics(opts: Options) -> int:
    print()
    print("==> 环境与仓库深度体检")
    print_environment(opts)
    audit_tool = REPO_ROOT / "tools/release_audit.py"
    if not audit_tool.is_file():
        print("WARN: tools/release_audit.py 不存在，跳过 --repo-scan")
        return 0
    print()
    print("==> 仓库隐私与路径审计 (release_audit --repo-scan)")
    proc = subprocess.run(
        [sys.executable, str(audit_tool), "--repo-scan"],
        cwd=str(REPO_ROOT),
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=False,
    )
    output = (proc.stdout or "") + (proc.stderr or "")
    for line in output.splitlines():
        if line.strip():
            print(f"  {line}")
    return proc.returncode


def run_integrity_repair(opts: Options) -> int:
    if platform.system() != "Windows":
        print("NTFS Low Integrity 修复仅适用于 Windows。")
        return 0
    bash = find_bash()
    fixer = REPO_ROOT / "tools/package/normalize_windows_integrity.sh"
    if not bash or not fixer.is_file():
        print("ERROR: 缺少 Git Bash 或 tools/package/normalize_windows_integrity.sh")
        return 2
    dist_root = REPO_ROOT / "work/out/dist"
    targets: list[Path] = []
    if dist_root.is_dir():
        targets.extend(sorted(dist_root.rglob("*.exe")))
    if not targets:
        print("work/out/dist 下没有找到 .exe 文件。")
        return 0
    low_targets = [p for p in targets if check_low_integrity(p)]
    if not low_targets:
        print(f"已检查 {len(targets)} 个 .exe，均已是 Medium/非 Low 完整性标签，无需修复。")
        return 0
    print(f"发现 {len(low_targets)} 个 Low IL 可执行文件：")
    for p in low_targets:
        print(f"  - {rel(p)}")
    cmd = Command(
        "integrity",
        "修复 Windows Low 完整性标签",
        [bash, to_posix_path(fixer), *(to_posix_path(p) for p in low_targets)],
        native_dry_run=False,
    )
    return run_command(cmd, time.strftime("%Y%m%d-%H%M%S"))


def prompt(text: str, default: str = "") -> str:
    suffix = f" [{default}]" if default else ""
    try:
        value = input(f"{text}{suffix}: ").strip()
    except EOFError:
        return default
    return value or default


def prompt_yes(text: str, default: bool = False) -> bool:
    hint = "Y/n" if default else "y/N"
    try:
        value = input(f"{text} [{hint}]: ").strip().lower()
    except EOFError:
        return default
    if not value:
        return default
    return value in ("y", "yes")


def _read_masked_secret_win32(prompt_text: str) -> str:
    # msvcrt is Windows-only; import lazily so POSIX/test stubs work cleanly.
    import msvcrt

    sys.stdout.write(f"{prompt_text}: ")
    sys.stdout.flush()
    buf: list[str] = []
    while True:
        ch = msvcrt.getwch()
        if ch in ("\r", "\n"):
            sys.stdout.write("\n")
            sys.stdout.flush()
            return "".join(buf).strip()
        if ch in ("\x08", "\x7f"):
            if buf:
                buf.pop()
                sys.stdout.write("\b \b")
                sys.stdout.flush()
            continue
        if ch == "\x03":
            sys.stdout.write("\n")
            sys.stdout.flush()
            raise KeyboardInterrupt
        if ch in ("\x04", "\x1a"):
            sys.stdout.write("\n")
            sys.stdout.flush()
            return ""
        if ch in ("\x00", "\xe0"):
            msvcrt.getwch()
            continue
        if ord(ch) < 0x20:
            continue
        buf.append(ch)
        sys.stdout.write("*")
        sys.stdout.flush()


def prompt_secret(text: str) -> str:
    try:
        if os.name == "nt" and sys.stdin.isatty() and sys.stdout.isatty():
            return _read_masked_secret_win32(text)
        return getpass.getpass(f"{text}: ").strip()
    except (EOFError, OSError):
        return ""


def configure_rayburst_interactive() -> None:
    try:
        cfg = ios_actions.resolve_rayburst_config(REPO_ROOT)
    except ios_actions.IosActionsError as exc:
        print(f"WARN: 当前 RayBurst 配置无效: {exc}")
        return
    print()
    print("--- RayBurst 本地下载加速 ---")
    print("提示：填写 29100 RPC 密钥即可静默下载到目标目录；仅填 29110 扩展密钥时每次下载会弹出桌面确认窗。")
    print(f"当前状态: {_rayburst_summary_text(ios_actions.inspect_rayburst(REPO_ROOT))}")
    enabled = prompt_yes("启用 RayBurst 优先下载 GitHub Actions 产物？", cfg.enabled)
    secret = ""
    rpc_secret = ""
    download_dir = cfg.download_dir
    if enabled:
        rpc_secret = prompt_secret(
            "RayBurst/Aria2 RPC 密钥（端口 29100，静默无弹窗推荐，留空保持现有设置）"
        )
        secret = prompt_secret(
            "RayBurst 扩展 API 密钥（端口 29110，可选备用，会弹桌面确认窗，留空保持现有设置）"
        )
        download_dir = prompt(
            "RayBurst 默认保存目录（用于定位产物，留空自动识别）", download_dir
        )
    try:
        saved = ios_actions.save_local_rayburst_config(
            REPO_ROOT,
            enabled=enabled,
            port=cfg.port,
            rpc_port=cfg.rpc_port,
            secret=secret,
            rpc_secret=rpc_secret,
            download_dir=download_dir,
        )
    except ios_actions.IosActionsError as exc:
        print(f"WARN: 保存 RayBurst 配置失败: {exc}")
        return
    info = ios_actions.inspect_rayburst(REPO_ROOT)
    print(f"已保存 {rel(saved)}：{_rayburst_summary_text(info)}")


def _choose_ios_ipa_interactive(opts: Options) -> str:
    discovered = discover_ios_engine_ipas(opts.version)
    default_ipa = opts.ios_ipa or (rel(discovered[0]) if discovered else "")
    if discovered:
        print("本地发现的候选 IPA：")
        for idx, cand in enumerate(discovered[:5], 1):
            print(f"  {idx}) {rel(cand)} ({fmt_mib(cand.stat().st_size)})")
    raw = prompt("engine-only IPA 路径（可输入序号或路径）", default_ipa)
    if raw.isdigit():
        pick = int(raw)
        if 1 <= pick <= min(len(discovered), 5):
            return rel(discovered[pick - 1])
    return raw


def interactive_options(
    profile_name: str, base: Options, config: dict[str, object]
) -> Options | None:
    opts = replace(base)
    default_version = opts.version
    default_data = opts.data_root
    opts.version = prompt("版本号", default_version) or default_version
    if profile_name in MACROS or (
        profile_name in PROFILES and PROFILES[profile_name].needs_data
    ):
        opts.data_root = prompt("数据根", default_data) or default_data
    names = expand_profile(profile_name)
    if any(name in artifact_verify.DESKTOP for name in names):
        opts.verify_only = prompt_yes("仅严格校验已有产物（--verify-only）？", opts.verify_only)
    if profile_name in PROFILES or profile_name in MACROS:
        if profile_name != "ios-inject" and not opts.verify_only:
            opts.skip_build = prompt_yes(
                "复用已有编译产物（--skip-build）？",
                bool(config.get("skip_build", False)),
            )
    if "macos" in names:
        opts.macos_sign = prompt("macOS 签名模式 unsigned / ad-hoc / developer-id", opts.macos_sign)
        opts.macos_build_number = prompt("macOS 构建号（留空按脚本推导）", opts.macos_build_number)
        opts.macos_notarize = opts.macos_sign == "developer-id" and prompt_yes(
            "要求 Apple 公证（原生打包时将提交 app 和 DMG）？", opts.macos_notarize
        )
    if "linux" in names:
        opts.linux_runtime_file = prompt("可信 Linux runtime 路径（留空沿用参数或环境变量）") or opts.linux_runtime_file
        if profile_name == "linux" and not opts.verify_only:
            opts.linux_appimagetool = prompt("本地 appimagetool 路径（留空沿用参数或环境变量）") or opts.linux_appimagetool
        if "windows" in names or opts.skip_build or opts.verify_only:
            opts.linux_binary = prompt("可信 wolf-shell 路径（旁需 build.json，留空沿用默认）") or opts.linux_binary
    if opts.verify_only:
        return opts
    if profile_name == "ohos":
        script_path = to_posix_path(REPO_ROOT / profile.script)
        args = [
            bash,
            script_path,
            "--build-unsigned-hap",
            "--profile",
            "release-dist",
            "--game-data",
            data_root,
        ]
        reusable_pak = None if opts.force else find_reusable_media_pak(version, opts)
        if reusable_pak is not None:
            args.extend(["--media-pak", shell_path(reusable_pak)])
        if opts.dry_run:
            args.append("--dry-run")
        commands.append(
            Command(
                "ohos",
                profile.title,
                args,
                native_dry_run=profile.native_dry_run,
            )
        )
        return commands

    if profile_name == "ios":
        opts.ios_ref = prompt(
            "iOS Actions 触发分支/标签（留空=当前分支）", opts.ios_ref
        )
        opts.ios_run_id = prompt(
            "复用已有 Actions run id（留空=新触发构建）", opts.ios_run_id
        )
        opts.ios_font = prompt(
            "可选 CJK 字体路径（留空=自动探测 work/out/ios-fonts）", opts.ios_font
        )
        opts.force = prompt_yes("覆盖已存在的输出 IPA（--force）？", False)
    elif profile_name == "ios-inject":
        opts.ios_ipa = _choose_ios_ipa_interactive(opts)
        if not opts.ios_ipa:
            print("未提供 IPA，返回菜单。")
            return None
        opts.ios_out = prompt(
            "输出 IPA 路径（留空=<输入>-full.ipa）", opts.ios_out
        )
        opts.ios_font = prompt(
            "可选 CJK 字体路径（留空=自动探测 work/out/ios-fonts）", opts.ios_font
        )
        opts.force = prompt_yes("覆盖已存在的输出 IPA（--force）？", False)
    elif profile_name not in ("verify", *artifact_verify.DESKTOP):
        opts.force = prompt_yes("覆盖已存在的输出目录/缓存（--force）？", False)
    opts.dry_run = base.dry_run or prompt_yes("只做预检 / dry-run？", False)
    return opts


def edit_config_interactive(opts: Options) -> Options:
    updated = replace(opts)
    ver = prompt("默认版本号", updated.version)
    if is_valid_version(ver):
        updated.version = ver
    else:
        print(f"WARN: 忽略无效版本号 {ver!r}")
    updated.data_root = prompt("默认数据根", updated.data_root)
    updated.skip_build = prompt_yes("默认开启 --skip-build？", updated.skip_build)
    save_config(updated)
    print(f"配置已保存到 {rel(CONFIG_PATH)}")
    return updated


def _print_menu_items(ui: UI, items: Sequence[tuple[str, str, str]]) -> None:
    if ui.console:
        table = Table(box=box.SIMPLE, show_header=False, pad_edge=False)
        table.add_column("Key", style="bold", width=5)
        table.add_column("Action")
        for key, desc, style in items:
            table.add_row(rich_escape(f"[{key}]"), f"[{style}]{rich_escape(desc)}[/{style}]")
        ui.console.print(table)
    else:
        for key, desc, _ in items:
            print(f"  {key}) {desc}")
        print("=" * 72)


def print_menu(ui: UI, opts: Options, env_info: dict[str, Any]) -> None:
    render_dashboard(ui, opts, env_info)
    items = [
        ("1", "构建三端候选  Windows / Android / iOS（回车默认）", "green"),
        ("5", "四端候选      加入 Linux AppImage 和 tar.gz（预检 / 构建 / 只读复验）", "bold green"),
        ("2", "修改版本号（直接输入新版本号并保存）", "yellow"),
        ("3", "检查 dist/ 已有产物（清点模式）", "cyan"),
        ("4", "高级菜单（单端 / 手动 iOS 注入 / CLI / 媒体缓存 / 体检 / 权限修复 / 配置）", "white"),
        ("0", "退出", "dim"),
    ]
    _print_menu_items(ui, items)


def _print_advanced_menu(ui: UI) -> None:
    print()
    print("---- 高级菜单 ----")
    items = [
        ("1", "windows       Windows 纯 Rust 单文件版（wolf-shell）", "green"),
        ("2", "android       Android arm64 纯 Rust 正式签名版（release）", "green"),
        ("3", "ios           iOS 纯 Rust Metal 壳：Actions + 本地注入", "green"),
        ("4", "ios-inject    手动向 iOS shell IPA 注入 Data", "cyan"),
        ("5", "cli           诊断 CLI 包（不含 Data）", "cyan"),
        ("6", "macos         Apple Silicon .app + DMG", "green"),
        ("7", "linux         Linux / SteamOS AppImage + tar.gz", "green"),
        ("8", "release-all   Windows 上复用已核验 macos + linux，执行三端并严格校验五端", "bold green"),
        ("9", "release-four  Windows ZIP 与 NSIS、Android、iOS、Linux 双包", "bold green"),
        ("h", "ohos          HarmonyOS NEXT arm64 未签名 HAP (release-dist)", "green"),
        ("a", "all           cli + windows + android + ios", "bold cyan"),
        ("m", "media-stage   预生成 / 核验 WOLFDLT1 v2 无损媒体 staging", "magenta"),
        ("d", "diagnose      环境体检与仓库隐私路径审计（release_audit --repo-scan）", "white"),
        ("n", "integrity     检测并修复 Windows Low Integrity 可执行文件", "dim"),
        ("r", "rayburst      配置/检测本地 RayBurst 下载加速", "cyan"),
        ("c", "config        修改并保存默认版本 / 数据根 / skip-build", "yellow"),
        ("l", "list          查看 profile 详情", "dim"),
        ("0", "返回主菜单", "dim"),
    ]
    _print_menu_items(ui, items)


def _pause_return() -> bool:
    try:
        input("按 Enter 返回菜单（Ctrl+C 退出）...")
        return True
    except (EOFError, KeyboardInterrupt):
        return False


def _advanced_menu_loop(
    ui: UI, base: Options, opts: Options, config: dict[str, object]
) -> tuple[Options, dict[str, object]]:
    menu_map = {
        "1": "windows",
        "2": "android",
        "3": "ios",
        "4": "ios-inject",
        "5": "cli",
        "6": "macos",
        "7": "linux",
        "8": "release-all",
        "9": "release-four",
        "h": "ohos",
        "a": "all",
        "m": "media-stage",
    }
    while True:
        _print_advanced_menu(ui)
        try:
            choice = input("高级> ").strip().lower()
        except (EOFError, KeyboardInterrupt):
            return opts, config
        if choice in ("0", "b", "back", "q", "quit", "exit"):
            return opts, config
        if choice in ("l", "list"):
            print_profile_table()
            continue
        if choice in ("c", "config"):
            opts = edit_config_interactive(opts)
            config = load_config()
            continue
        if choice in ("d", "diagnose"):
            code = run_deep_diagnostics(opts)
            print(f"体检退出码: {code}")
            if not _pause_return():
                return opts, config
            continue
        if choice in ("n", "integrity"):
            code = run_integrity_repair(opts)
            print(f"修复退出码: {code}")
            if not _pause_return():
                return opts, config
            continue
        if choice in ("r", "rayburst"):
            configure_rayburst_interactive()
            continue
        profile_name = menu_map.get(choice)
        if profile_name is None:
            print("无效选择，请输入 1-9、h、a、m、d、n、r、c、l 或 0。")
            continue
        local = interactive_options(profile_name, opts, config)
        if local is None:
            continue
        if profile_name in MACROS:
            print()
            print(f"{profile_name} 选择平台: {', '.join(expand_profile(profile_name))}")
        code = run_profile(profile_name, local)
        if code == CANCELLED:
            print("已取消，未保存配置。")
        elif code == 0 and (local.dry_run or local.verify_only):
            print("预览完成。" if local.dry_run else "校验通过。")
        elif code == 0:
            print("完成。")
            config = {
                "version": local.version,
                "data_root": local.data_root,
                "skip_build": local.skip_build,
            }
            save_config(local)
            opts = replace(
                base,
                version=local.version,
                data_root=local.data_root,
                skip_build=local.skip_build,
                ios_ipa=local.ios_ipa,
                ios_out=local.ios_out,
                ios_font=local.ios_font,
                ios_ref=local.ios_ref,
            )
        else:
            print(f"失败，退出码 {code}。日志在 {rel(LOG_DIR)}。")
        if not _pause_return():
            return opts, config


def interactive_loop(base: Options) -> int:
    ui = UI()
    config = load_config()
    opts = replace(base)
    while True:
        env_info = collect_environment(opts)
        print_menu(ui, opts, env_info)
        try:
            choice = input("选择 [1]> ").strip().lower()
        except EOFError:
            print()
            return 0
        except KeyboardInterrupt:
            print("\n已取消。")
            return 130
        if choice == "":
            choice = "1"
        if choice in ("0", "q", "quit", "exit"):
            return 0
        if choice == "2":
            ver = prompt("新版本号", opts.version)
            if is_valid_version(ver):
                opts = replace(opts, version=ver)
                save_config(opts)
                config = load_config()
                print(f"版本号已更新并保存: {ver}")
            else:
                print(f"WARN: 忽略无效版本号 {ver!r}")
            continue
        if choice == "3":
            code = run_profile("verify", opts)
            print(f"校验退出码: {code}")
            if (
                not opts.dry_run
                and platform.system() == "Windows"
                and (WORK_OUT / "dist").is_dir()
                and prompt_yes("是否在资源管理器中打开 work/out/dist？", False)
            ):
                os.startfile(str(WORK_OUT / "dist"))  # type: ignore[attr-defined]
            continue
        if choice == "4":
            opts, config = _advanced_menu_loop(ui, base, opts, config)
            continue
        if choice not in {"1", "5"}:
            print("无效选择，请输入 1（默认）、2、3、4、5 或 0。")
            continue
        profile_name = "release-four" if choice == "5" else "release"
        if choice == "5":
            local = interactive_options(profile_name, opts, config)
            if local is None:
                continue
        else:
            local = replace(opts, force=True, verify=True, yes=False)
        print()
        print(f"{profile_name} v{local.version}  {' / '.join(expand_profile(profile_name))}")
        code = run_profile(profile_name, local)
        if code == CANCELLED:
            print("已取消，未保存配置。")
        elif code == 0 and (local.dry_run or local.verify_only):
            print("预览完成。" if local.dry_run else "校验通过。")
        elif code == 0:
            print("本地候选构建和校验完成，尚未公开发布。")
            config = {
                "version": local.version,
                "data_root": local.data_root,
                "skip_build": local.skip_build,
            }
            save_config(local)
            opts = replace(
                base,
                version=local.version,
                data_root=local.data_root,
                skip_build=local.skip_build,
                ios_ipa=local.ios_ipa,
                ios_out=local.ios_out,
                ios_font=local.ios_font,
                ios_ref=local.ios_ref,
            )
        else:
            print(f"失败，退出码 {code}。日志在 {rel(LOG_DIR)}。")
        if not _pause_return():
            return 0


def parse_args(argv: Sequence[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Imouto! Life ～単色～ 纯 Rust 壳五端打包控制台（TUI + CLI）",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=(
            "无参数时进入交互菜单。\n"
            "示例:\n"
            "  python tools/package_tui.py --list\n"
            "  python tools/package_tui.py --profile release --dry-run\n"
            "  python tools/package_tui.py --profile release-four --linux-runtime-file FILE --dry-run\n"
            "  python tools/package_tui.py --profile release-all --dry-run\n"
            "  python tools/package_tui.py --profile macos --macos-sign ad-hoc --dry-run\n"
            "  python tools/package_tui.py --profile linux --linux-appimagetool TOOL --linux-runtime-file FILE --dry-run\n"
            "  python tools/package_tui.py --profile release-all --verify-only --linux-runtime-file FILE\n"
            "  python tools/package_tui.py --profile windows --skip-build --yes\n"
            "  python tools/package_tui.py --profile android --verify --yes\n"
            "  python tools/package_tui.py --profile ohos --dry-run\n"
            "  python tools/package_tui.py --profile ios --dry-run\n"
            "  python tools/package_tui.py --profile ios-inject --ios-ipa <ipa>"
        ),
    )
    parser.add_argument("--list", action="store_true", help="列出 profile 并退出")
    parser.add_argument(
        "--profile",
        choices=ALL_PROFILE_CHOICES,
        help="要执行的 profile（不填则进入交互菜单）",
    )
    parser.add_argument("--version", default="", help="覆盖版本号")
    parser.add_argument("--data-root", default="", help=f"解包 Data 根（默认 {DEFAULT_DATA_ROOT}）")
    parser.add_argument("--skip-build", action="store_true", help="复用已有编译产物")
    parser.add_argument("--force", action="store_true", help="替换已有输出目录/文件")
    parser.add_argument("--dry-run", action="store_true", help="只打印命令并做预检")
    parser.add_argument("--yes", action="store_true", help="跳过执行前确认")
    parser.add_argument("--verify", action="store_true", help="构建后校验产物")
    parser.add_argument("--verify-only", action="store_true", help="仅严格校验所选平台及来源，不构建或派发")
    parser.add_argument("--macos-build-number", default="", help="CFBundleVersion，默认沿用原生脚本推导规则")
    parser.add_argument("--macos-sign", choices=("unsigned", "ad-hoc", "developer-id"), default="unsigned",
                        help="macOS 打包和校验使用同一签名模式")
    parser.add_argument("--macos-notarize", action="store_true",
                        help="要求公证，原生打包时向 Apple 提交，需 --macos-sign developer-id")
    parser.add_argument("--linux-appimagetool", "--appimagetool", help="本地工具路径，默认 APPIMAGETOOL")
    parser.add_argument("--linux-runtime-file", "--runtime-file", help="打包及审计用的可信 runtime，默认 APPIMAGETOOL_RUNTIME_FILE")
    parser.add_argument("--linux-binary", "--linux-bin", help="复用可信 wolf-shell 和相邻 build.json，打包与审计共用")
    parser.add_argument("--no-pause", action="store_true", help="供 .bat 使用：结束后不暂停")
    parser.add_argument("--ios-ipa", default="", help="ios-inject 输入，须同时保留下载的 IPA 和对应的 .ipa.json")
    parser.add_argument("--ios-out", default="", help="iOS 输出路径，文件名须为 ImoutoLife-<version>-shell-ios-arm64-full.ipa")
    parser.add_argument(
        "--ios-font",
        default="",
        help="iOS 可选 CJK 字体（默认自动探测 work/out/ios-fonts/NotoSansCJKsc-Bold.otf）",
    )
    parser.add_argument(
        "--ios-ref",
        default="",
        help="ios profile 触发 GitHub Actions 的分支/标签（默认当前分支）",
    )
    parser.add_argument(
        "--ios-run-id",
        default="",
        help="复用本地记录中已核验的 iOS Actions run id，不触发新构建",
    )
    parser.add_argument(
        "--no-rayburst",
        action="store_true",
        help="iOS Actions artifact 下载禁用 RayBurst，强制使用内置 HTTP",
    )
    return parser.parse_args(argv)


def main(argv: Sequence[str] | None = None) -> int:
    args = parse_args(argv)
    config = load_config()
    version = args.version or str(config.get("version") or workspace_version())
    data_root = args.data_root or str(config.get("data_root") or DEFAULT_DATA_ROOT)
    opts = Options(
        version=version,
        data_root=data_root,
        skip_build=bool(args.skip_build or config.get("skip_build", False)),
        force=bool(args.force),
        dry_run=bool(args.dry_run),
        yes=bool(args.yes),
        verify=bool(args.verify),
        ios_ipa=str(args.ios_ipa),
        ios_out=str(args.ios_out),
        ios_font=str(args.ios_font),
        ios_ref=str(args.ios_ref),
        ios_run_id=str(args.ios_run_id),
        no_rayburst=bool(args.no_rayburst),
        verify_only=args.verify_only,
        macos_build_number=args.macos_build_number,
        macos_sign=args.macos_sign,
        macos_notarize=args.macos_notarize,
        linux_appimagetool=args.linux_appimagetool,
        linux_runtime_file=args.linux_runtime_file,
        linux_binary=args.linux_binary,
    )

    if args.list:
        print_environment(replace(opts, dry_run=True))
        print()
        print_profile_table()
        return 0
    if args.profile is None:
        if args.verify_only:
            print("ERROR: --verify-only 必须指定 --profile")
            return 2
        if args.verify:
            return run_profile("verify", opts)
        return interactive_loop(opts)
    try:
        return run_profile(args.profile, opts)
    except KeyboardInterrupt:
        print("\n已中断。")
        return 130


if __name__ == "__main__":
    raise SystemExit(main())
