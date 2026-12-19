#!/usr/bin/env python3
"""Interactive TUI and command-line front-end for the release packagers.

The repository already has one shell script per release channel. This tool
does not duplicate their staging logic; it provides a unified control surface:

* an optional ``rich`` dashboard + numbered menu (gracefully degrades to plain text);
* a non-interactive ``--profile`` entry point for CI and scripts;
* dynamic per-step ``WOLFDLT1`` v2 ``--delta-src`` reuse across multi-target runs;
* one plain-text UTF-8 log file per executed profile under ``work/out/package-logs/``;
* post-build ``--verify`` with PE/ZIP magic, SHA-256 checksums, ``release_audit.py``,
  and Windows Low-IL inspection.

It never stores signing passwords and never launches a game window. The
optional RayBurst API secret is stored only in untracked
``work/out/rayburst.json`` with current-user-only permissions. Windows
executables are only opened for a PE/ZIP magic check.
"""

from __future__ import annotations

import argparse
import contextlib
import getpass
import hashlib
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
from dataclasses import dataclass, replace
from importlib import metadata
from pathlib import Path
from typing import Any, Iterable, Sequence

_PACKAGE_DIR = Path(__file__).resolve().parent / "package"
if str(_PACKAGE_DIR) not in sys.path:
    sys.path.insert(0, str(_PACKAGE_DIR))

import ios_actions  # noqa: E402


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
CHECKSUM_RE = re.compile(r"^([0-9a-fA-F]{64}) (?: |\*)(.+)$")
VERSION_RE = re.compile(r"^\d+(?:\.\d+){1,3}(?:-[0-9A-Za-z]+(?:\.[0-9A-Za-z]+)*)?$")
DELTA_REPORT_SCHEMA = "wolf-lossless-media-v2"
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
    """One release channel implemented by an existing script."""

    name: str
    title: str
    summary: str
    script: str
    needs_data: bool = False
    macos_only: bool = False
    native_dry_run: bool = False


PROFILES: dict[str, Profile] = {
    "cli": Profile(
        "cli",
        "诊断 CLI 包",
        "wolf-cli.exe + README + Play-ImoutoLife.cmd，不含游戏数据",
        "tools/package.sh",
    ),
    "playable": Profile(
        "playable",
        "Windows 可双击完整包",
        "GUI 启动器 + 引擎 + 完整 Data，可 zip",
        "tools/package-playable.sh",
        needs_data=True,
        native_dry_run=True,
    ),
    "godot": Profile(
        "godot",
        "Godot Windows 统一无损媒体版",
        "完整 VP8L + JPG 元数据剥离 + WOLFDLT1 Modes 1-3 有界差分：Godot release 导出 + GDExtension",
        "tools/package-godot.sh",
        needs_data=True,
        native_dry_run=True,
    ),
    "android": Profile(
        "android",
        "Android arm64 统一无损媒体版",
        "完整 VP8L + JPG 元数据剥离 + WOLFDLT1 Modes 1-3 有界差分：Godot Android 导出，"
        "默认 release 签名并输出到 dist/android",
        "tools/package-android.sh",
        needs_data=True,
        native_dry_run=True,
    ),
    "ios": Profile(
        "ios",
        "iOS GitHub Actions + 本地注入完整包",
        "GitHub Actions 用 aggressive iOS 定制模板构建 engine-only IPA；"
        "下载后在本地注入 Data 生成 full IPA（无需本机 Xcode）",
        "tools/package/ios_actions.py + tools/inject-ios-data.sh",
        needs_data=True,
    ),
    "ios-inject": Profile(
        "ios-inject",
        "向 iOS IPA 注入 Data",
        "在 Windows/macOS 上把已打包 Data 写入 engine-only IPA",
        "tools/inject-ios-data.sh",
        needs_data=True,
    ),
    "media-stage": Profile(
        "media-stage",
        "预生成 WOLFDLT1 v2 无损媒体 staging",
        "构建 media-raw 并生成/核验 work/out/delta/<version>/media-src (schema=wolf-lossless-media-v2)",
        "tools/package/delta_media.py",
        needs_data=True,
        native_dry_run=True,
    ),
}

MACROS: dict[str, tuple[str, ...]] = {
    "release": ("godot", "android", "ios"),
    "windows-all": ("playable", "godot"),
    "all": (
        "cli",
        "playable",
        "godot",
        "android",
        "ios",
    ),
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
    no_clean_text: bool = False


@dataclass
class Command:
    profile: str
    label: str
    argv: list[str]
    native_dry_run: bool


@dataclass(frozen=True)
class Artifact:
    path: Path
    kind: str
    required: bool = True


@dataclass
class CheckSummary:
    checked: int = 0
    missing: int = 0
    failed: int = 0
    hashed: int = 0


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


def _msys_to_native(value: str) -> str:
    if platform.system() != "Windows":
        return value
    match = re.match(r"^/([A-Za-z])/(.*)$", value.strip())
    if match:
        return f"{match.group(1).upper()}:/{match.group(2)}"
    return value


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


def find_custom_template(kind: str) -> Path | None:
    roots = sorted(
        (REPO_ROOT / "work/out/godot-template/out").glob("*-aggressive"),
        key=lambda path: _version_sort_key(path.name),
        reverse=True,
    )
    relative = {
        "windows": Path("windows/godot_windows_template_release_x86_64.exe"),
        "android": Path("android/android_release.apk"),
        "ios": Path("ios/ios.zip"),
    }[kind]
    for root in roots:
        candidate = root / relative
        try:
            if candidate.is_file() and candidate.stat().st_size > 0:
                return candidate
        except OSError:
            continue
    return None


def _version_sort_key(text: str) -> tuple[tuple[int, int | str], ...]:
    parts = re.findall(r"\d+|[A-Za-z]+", text)
    return tuple((0, int(p)) if p.isdigit() else (1, p.lower()) for p in parts)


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


def _windows_drive_roots() -> list[Path]:
    roots: list[Path] = []
    if platform.system() != "Windows":
        return roots
    for letter in "CDEFGHIJKLMNOPQRSTUVWXYZ":
        cand = Path(f"{letter}:/")
        if cand.is_dir():
            roots.append(cand)
    return roots


def find_jdk() -> Path | None:
    candidates: list[Path] = []
    for var in ("JAVA_HOME", "JAVA21_HOME"):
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
            for pattern in ("Java/jdk-*", "Eclipse Adoptium/jdk-*", "jdk-*"):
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


def _is_valid_ndk_dir(path: Path) -> bool:
    if platform.system() == "Windows":
        return (path / "toolchains/llvm/prebuilt/windows-x86_64/bin").is_dir()
    return (path / "toolchains/llvm/prebuilt").is_dir()


def _ndk_revision(path: Path) -> str:
    props = path / "source.properties"
    if not props.is_file():
        return ""
    try:
        for line in props.read_text(encoding="utf-8", errors="replace").splitlines():
            if line.strip().startswith("Pkg.Revision"):
                _, _, rhs = line.partition("=")
                return rhs.strip()
    except OSError:
        pass
    return ""


def _android_sdk_roots() -> list[Path]:
    sdk_roots: list[Path] = []
    for var in ("ANDROID_HOME", "ANDROID_SDK_ROOT"):
        raw = os.environ.get(var, "").strip()
        if raw:
            sdk_roots.append(Path(_msys_to_native(raw)))
    prog_data = os.environ.get("PROGRAMDATA", "").strip()
    if prog_data:
        sdk_roots.append(Path(prog_data) / "android-sdk")
    for drive in _windows_drive_roots():
        sdk_roots.append(drive / "ProgramData/android-sdk")
    local_app = os.environ.get("LOCALAPPDATA", "").strip()
    if local_app:
        sdk_roots.append(Path(local_app) / "Android/Sdk")
    return sdk_roots


def _is_valid_android_sdk_dir(path: Path) -> bool:
    return (path / "platform-tools").is_dir() and (path / "build-tools").is_dir()


def find_android_sdk() -> Path | None:
    for sdk in _android_sdk_roots():
        if _is_valid_android_sdk_dir(sdk):
            return sdk
    return None


def find_android_ndk() -> tuple[Path | None, str]:
    for var in ("ANDROID_NDK_HOME", "ANDROID_NDK_ROOT"):
        raw = os.environ.get(var, "").strip()
        if raw:
            cand = Path(_msys_to_native(raw))
            if _is_valid_ndk_dir(cand):
                return cand, _ndk_revision(cand)

    ndk_candidates: list[Path] = []
    for sdk in _android_sdk_roots():
        try:
            ndk_candidates.extend(sdk.glob("ndk/*"))
        except OSError:
            continue
    try:
        ndk_candidates.extend((REPO_ROOT / "work/out/tools").glob("android-ndk*"))
    except OSError:
        pass

    valid = [p for p in ndk_candidates if _is_valid_ndk_dir(p)]
    if not valid:
        return None, ""
    best = max(valid, key=lambda p: _version_sort_key(_ndk_revision(p) or p.name))
    return best, _ndk_revision(best)


def find_godot() -> str | None:
    for var in ("GODOT_BIN", "GODOT"):
        raw = os.environ.get(var, "").strip()
        if raw:
            native = _msys_to_native(raw)
            if Path(native).is_file():
                return native
    found = shutil.which("godot") or shutil.which("Godot")
    if found:
        return found
    guesses = [
        REPO_ROOT.parent
        / "Godot_v4.7.2-stable"
        / "Godot_v4.7.2-stable_win64.exe",
        REPO_ROOT.parent.parent
        / "tools"
        / "Godot_v4.7.2-stable"
        / "Godot_v4.7.2-stable_win64.exe",
    ]
    for guess in guesses:
        if guess.is_file():
            return str(guess)
    for parent in (REPO_ROOT.parent, Path.home() / "Downloads"):
        try:
            for candidate in sorted(parent.glob("Godot_v4.*"), reverse=True):
                for exe in candidate.glob("Godot*_win64.exe"):
                    return str(exe)
        except OSError:
            continue
    return None


def inspect_export_templates(godot: str | None) -> dict[str, Any]:
    key = ""
    if godot:
        try:
            proc = subprocess.run(
                [godot, "--version"],
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=5,
                check=False,
            )
            if proc.returncode == 0:
                first = ((proc.stdout or "") + "\n" + (proc.stderr or "")).splitlines()
                line = first[0].strip() if first else ""
                match = re.match(
                    r"^([0-9]+\.[0-9]+(?:\.[0-9]+)?)\.(stable|beta[0-9]+|rc[0-9]+)",
                    line,
                )
                if match:
                    key = f"{match.group(1)}.{match.group(2)}"
        except (OSError, subprocess.TimeoutExpired):
            key = ""
    roots: list[Path] = []
    raw_root = os.environ.get("GODOT_EXPORT_TEMPLATES", "").strip()
    if raw_root:
        roots.append(Path(raw_root))
    if platform.system() == "Windows":
        appdata = os.environ.get("APPDATA") or str(Path.home() / "AppData/Roaming")
        roots.append(Path(appdata) / "Godot" / "export_templates")
    elif platform.system() == "Darwin":
        roots.append(
            Path.home() / "Library" / "Application Support" / "Godot" / "export_templates"
        )
    else:
        roots.append(Path.home() / ".local" / "share" / "godot" / "export_templates")
    for root in roots:
        if not key:
            continue
        directory = root / key
        if directory.is_dir():
            return {
                "dir": str(directory),
                "key": key,
                "windows": all(
                    (directory / name).is_file()
                    for name in (
                        "windows_release_x86_64.exe",
                        "windows_debug_x86_64.exe",
                    )
                ),
                "android": all(
                    (directory / name).is_file()
                    for name in ("android_debug.apk", "android_release.apk")
                ),
                "ios": (directory / "ios.zip").is_file(),
            }
    return {
        "dir": None,
        "key": key,
        "windows": False,
        "android": False,
        "ios": False,
    }


def rust_target_installed(target: str) -> bool | None:
    rustc = shutil.which("rustc")
    if not rustc:
        return None
    try:
        sysroot = subprocess.check_output(
            [rustc, "--print", "sysroot"],
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=5,
        ).strip()
    except (OSError, subprocess.SubprocessError):
        return None
    return (Path(sysroot) / "lib" / "rustlib" / target / "lib").is_dir()


def find_media_raw() -> Path | None:
    for name in ("media-raw.exe", "media-raw"):
        cand = REPO_ROOT / "target/debug" / name
        if cand.is_file():
            return cand
    return None


def find_media_pack() -> Path | None:
    for name in ("media-pack.exe", "media-pack"):
        cand = REPO_ROOT / "target/release-dist" / name
        if cand.is_file():
            return cand
    return None


def inspect_delta_status(version: str) -> dict[str, Any]:
    root = REPO_ROOT / "work/out/delta" / version
    media_src = root / "media-src"
    report = root / "delta-report.json"
    info: dict[str, Any] = {
        "state": "missing",
        "root": root,
        "media_src": media_src,
        "report": report,
        "schema": "",
        "entries": 0,
        "source_bytes": 0,
        "staged_bytes": 0,
        "modes": {},
        "max_depth": 0,
        "cross_dir": 0,
        "mtime": 0.0,
    }
    if not report.is_file():
        if media_src.is_dir():
            info["state"] = "legacy"
        return info
    try:
        payload = json.loads(report.read_text(encoding="utf-8"))
        info["mtime"] = report.stat().st_mtime
    except (OSError, ValueError):
        return info
    if not isinstance(payload, dict):
        return info
    schema = str(payload.get("schema") or "")
    info["schema"] = schema
    info["entries"] = int(payload.get("entries") or 0)
    info["source_bytes"] = int(payload.get("source_bytes") or 0)
    info["staged_bytes"] = int(payload.get("staged_bytes") or 0)
    info["max_depth"] = int(payload.get("max_depth") or 0)
    info["cross_dir"] = int(payload.get("cross_directory_patches") or 0)
    modes = payload.get("modes")
    if isinstance(modes, dict):
        info["modes"] = dict(modes)
    if schema == DELTA_REPORT_SCHEMA and media_src.is_dir():
        info["state"] = "v2"
    else:
        info["state"] = "legacy"
    return info


def inspect_media_pak_status(
    version: str, delta_info: dict[str, Any] | None = None
) -> dict[str, Any]:
    delta = delta_info or inspect_delta_status(version)
    godot_pak = REPO_ROOT / "work/out/dist/godot" / version / "Data/media.pak"
    android_pak = REPO_ROOT / "work/out/android/media.pak"
    res: dict[str, Any] = {
        "godot_pak": godot_pak,
        "godot_exists": godot_pak.is_file(),
        "godot_bytes": godot_pak.stat().st_size if godot_pak.is_file() else 0,
        "godot_mtime": godot_pak.stat().st_mtime if godot_pak.is_file() else 0.0,
        "android_pak": android_pak,
        "android_exists": android_pak.is_file(),
        "android_bytes": android_pak.stat().st_size if android_pak.is_file() else 0,
        "godot_stale_vs_v2": False,
    }
    if (
        res["godot_exists"]
        and delta.get("state") == "v2"
        and res["godot_mtime"] < float(delta.get("mtime") or 0.0)
    ):
        res["godot_stale_vs_v2"] = True
    return res


def find_delta_source(version: str) -> Path | None:
    info = inspect_delta_status(version)
    if info["state"] == "v2":
        return info["media_src"]
    return None


def discover_ios_engine_ipas(version: str) -> list[Path]:
    candidates: list[Path] = []
    search_dirs = [
        WORK_OUT / "ios-actions",
        WORK_OUT / "dist/ios" / version,
        WORK_OUT / "dist/ios",
    ]
    seen: set[Path] = set()
    for directory in search_dirs:
        if not directory.is_dir():
            continue
        try:
            for item in sorted(directory.rglob("*.ipa")):
                if not item.is_file():
                    continue
                name_low = item.name.lower()
                if name_low.endswith("-full.ipa"):
                    continue
                if ios_actions.is_full_ipa(item):
                    continue
                resolved = item.resolve()
                if resolved not in seen:
                    seen.add(resolved)
                    candidates.append(item)
        except OSError:
            continue
    candidates.sort(
        key=lambda p: (
            0 if "engine" in p.name.lower() else 1,
            0 if version in p.name else 1,
            -p.stat().st_mtime,
        )
    )
    return candidates


def inspect_github_env() -> dict[str, Any]:
    repo = ""
    error = ""
    try:
        repo = ios_actions.parse_repo_slug()
    except ios_actions.IosActionsError as exc:
        error = str(exc)
    try:
        auth_sources = ios_actions.available_auth_sources()
    except Exception:
        auth_sources = []
    return {
        "repo": repo,
        "error": error,
        "auth": auth_sources,
        "workflow": (REPO_ROOT / ".github/workflows/ios-unsigned.yml").is_file(),
    }


def inspect_git_info() -> dict[str, Any]:
    info: dict[str, Any] = {"branch": "?", "commit": "?", "dirty": 0}
    try:
        info["branch"] = subprocess.check_output(
            ["git", "-C", str(REPO_ROOT), "rev-parse", "--abbrev-ref", "HEAD"],
            text=True,
            stderr=subprocess.DEVNULL,
            timeout=5,
        ).strip()
        info["commit"] = subprocess.check_output(
            ["git", "-C", str(REPO_ROOT), "rev-parse", "--short", "HEAD"],
            text=True,
            stderr=subprocess.DEVNULL,
            timeout=5,
        ).strip()
        status = subprocess.check_output(
            ["git", "-C", str(REPO_ROOT), "status", "--porcelain"],
            text=True,
            stderr=subprocess.DEVNULL,
            timeout=5,
        )
        info["dirty"] = len([line for line in status.splitlines() if line.strip()])
    except Exception:
        pass
    return info


def user_path(raw: str | Path) -> Path:
    path = Path(raw)
    return path if path.is_absolute() else (REPO_ROOT / path)


def resolve_data_root(raw: str) -> Path:
    return user_path(raw)


def packaged_data_root(version: str) -> Path | None:
    data = REPO_ROOT / "work/out/dist" / "godot" / version / "Data"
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


def find_ios_font(opts: Options) -> Path | None:
    if opts.ios_font:
        candidate = user_path(opts.ios_font)
        return candidate if candidate.is_file() else None
    default = WORK_OUT / "ios-fonts" / "NotoSansCJKsc-Bold.otf"
    if default.is_file():
        return default
    return None


def find_android_release_keystore() -> Path | None:
    raw = os.environ.get("GODOT_ANDROID_KEYSTORE_RELEASE_PATH", "").strip()
    if raw:
        candidate = user_path(raw)
        if candidate.is_file():
            return candidate
    private = WORK_OUT / "android" / "private"
    if not private.is_dir():
        return None
    candidates = [
        path
        for path in private.iterdir()
        if path.is_file() and path.suffix.lower() in {".keystore", ".jks"}
    ]
    if not candidates:
        return None
    candidates.sort(key=lambda path: path.stat().st_mtime, reverse=True)
    return candidates[0]


def load_android_release_signing() -> dict[str, str] | None:
    env_path = os.environ.get("GODOT_ANDROID_KEYSTORE_RELEASE_PATH", "").strip()
    env_user = os.environ.get("GODOT_ANDROID_KEYSTORE_RELEASE_USER", "").strip()
    env_pass = os.environ.get("GODOT_ANDROID_KEYSTORE_RELEASE_PASSWORD", "")
    if env_path and env_user and env_pass:
        candidate = user_path(env_path)
        if candidate.is_file():
            return {
                "path": str(candidate),
                "user": env_user,
                "password": env_pass,
                "source": "env",
            }
    keystore = find_android_release_keystore()
    if keystore is None:
        return None
    meta_path = keystore.parent / "release-keystore.txt"
    if not meta_path.is_file():
        return None
    parsed: dict[str, str] = {}
    try:
        for line in meta_path.read_text(encoding="utf-8", errors="replace").splitlines():
            if "=" not in line:
                continue
            key, value = line.split("=", 1)
            key = key.strip()
            value = value.strip()
            if key in {"alias", "password"} and value:
                parsed[key] = value
    except OSError:
        return None
    alias = env_user or parsed.get("alias", "")
    password = env_pass or parsed.get("password", "")
    if not alias or not password:
        return None
    return {
        "path": str(keystore),
        "user": alias,
        "password": password,
        "source": rel(meta_path),
    }


def rel(path: Path) -> str:
    try:
        return str(path.relative_to(REPO_ROOT))
    except ValueError:
        return str(path)


def fmt_mib(num_bytes: int) -> str:
    return f"{num_bytes / MB:.2f} MiB"


def format_command(argv: Sequence[str]) -> str:
    if platform.system() == "Windows":
        return subprocess.list2cmdline(list(argv))
    return shlex.join(argv)


def collect_environment(opts: Options) -> dict[str, Any]:
    delta = inspect_delta_status(opts.version)
    pak = inspect_media_pak_status(opts.version, delta)
    ndk_dir, ndk_rev = find_android_ndk()
    godot = find_godot()
    makensis = find_makensis()
    nsis_ok, nsis_detail = check_nsis_health(makensis)
    return {
        "git": inspect_git_info(),
        "bash": find_bash(),
        "godot": godot,
        "makensis": makensis,
        "nsis_ok": nsis_ok,
        "nsis_detail": nsis_detail,
        "jdk": find_jdk(),
        "android_sdk": find_android_sdk(),
        "ndk_dir": ndk_dir,
        "ndk_rev": ndk_rev,
        "export_templates": inspect_export_templates(godot),
        "rust_android_target": rust_target_installed("aarch64-linux-android"),
        "debug_keystore": (WORK_OUT / "android/debug.keystore").is_file(),
        "android_release_keystore": find_android_release_keystore(),
        "pillow": pillow_version(),
        "data_path": resolve_data_root(opts.data_root),
        "data_ok": data_root_ok(opts.data_root),
        "retail_save_ok": (WORK_OUT / "retail_saves/System.sav").is_file(),
        "templates": {
            "windows": find_custom_template("windows"),
            "android": find_custom_template("android"),
            "ios": find_custom_template("ios"),
        },
        "media_raw": find_media_raw(),
        "media_pack": find_media_pack(),
        "delta": delta,
        "pak": pak,
        "github": inspect_github_env(),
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
        return f"旧版 Mode 1 缓存{extra}（不复用，构建时按 v2 重建）"
    return "未生成（构建 godot/android 时生成，或执行 media-stage）"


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


def _template_status(official: bool, custom: object) -> str:
    if custom:
        return "定制"
    return "官方" if official else "缺失"


def print_environment(opts: Options, env_info: dict[str, Any] | None = None) -> None:
    env = env_info or collect_environment(opts)
    delta = env["delta"]
    pak = env["pak"]
    templates = env.get("export_templates") or {}
    custom_templates = env.get("templates") or {}
    github = env.get("github") or {}
    auth_sources = github.get("auth") or []
    github_text = (
        f"{github.get('repo') or github.get('error') or '未解析'} | "
        f"凭据候选={','.join(auth_sources) if auth_sources else '无'} | "
        f"workflow={'OK' if github.get('workflow') else '缺失'}"
    )
    print(f"仓库      : {REPO_ROOT}")
    print(f"版本      : {opts.version}")
    print(f"主机      : {platform.system()} {platform.machine()}")
    print(f"Python    : {platform.python_version()} ({sys.executable})")
    print(f"Pillow    : {env['pillow'] or '未安装（Godot/Android 媒体打包必需）'}")
    print(f"Bash      : {env['bash'] or '未找到（Windows 需 Git Bash）'}")
    print(f"Godot     : {env['godot'] or '未找到（Godot/Android 打包需要）'}")
    print(f"NSIS      : {env['makensis'] or '未找到（生成安装包需要）'}")
    print(
        "导出模板  : "
        f"Windows={_template_status(bool(templates.get('windows')), custom_templates.get('windows'))} | "
        f"Android={_template_status(bool(templates.get('android')), custom_templates.get('android'))} | "
        "iOS=Actions 构建"
        + (f" | 官方目录={templates.get('dir')}" if templates.get("dir") else "")
    )
    ndk_text = (
        f"{env['ndk_dir']} ({env['ndk_rev'] or 'unknown'})"
        if env["ndk_dir"]
        else "未检测到（Android 非 --skip-build 需要）"
    )
    sdk_text = str(env.get("android_sdk") or "未检测到")
    print(f"Android   : SDK={sdk_text} | JDK={env['jdk'] or '未找到'} | NDK={ndk_text}")
    release_keystore = env.get("android_release_keystore")
    print(
        "Android 签名: debug keystore="
        + ("OK" if env.get("debug_keystore") else "按需生成")
        + " | release keystore="
        + (str(release_keystore) if release_keystore else "未发现（--release 手动指定）")
    )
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
    print(f"iOS 链路  : GitHub Actions + 本地注入 | {github_text}")
    rayburst = env.get("rayburst")
    print(
        "RayBurst  : "
        + (
            _rayburst_summary_text(rayburst)
            if isinstance(rayburst, dict)
            else "未知"
        )
    )
    print(
        f"iOS 字体  : {env.get('ios_font') or '未找到 work/out/ios-fonts/NotoSansCJKsc-Bold.otf（可使用系统字体）'}"
    )
    print(f"数据根    : {env['data_path']} [{'OK' if env['data_ok'] else '缺失 BasicData'}]")
    print(f"媒体 v2   : {_delta_summary_text(delta)}")
    if pak["godot_exists"]:
        stale = " [警告: 早于当前 v2 staging]" if pak["godot_stale_vs_v2"] else ""
        print(f"Godot pak : {rel(pak['godot_pak'])} ({fmt_mib(pak['godot_bytes'])}){stale}")
    print(f"日志目录  : {rel(LOG_DIR)}")


def render_dashboard(ui: UI, opts: Options, env: dict[str, Any]) -> None:
    git_info = env["git"]
    official = env.get("export_templates") or {}
    tpls = env.get("templates") or {"windows": None, "android": None, "ios": None}
    nsis_ok = bool(env.get("nsis_ok", bool(env.get("makensis"))))
    nsis_detail = str(env.get("nsis_detail") or ("OK" if nsis_ok else "缺失"))
    rust_target = env.get("rust_android_target")
    android_sdk = env.get("android_sdk")
    windows_tpl_ok = bool(official.get("windows") or tpls.get("windows"))
    android_tpl_ok = bool(official.get("android") or tpls.get("android"))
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
        ver_issues.append(f"数据根缺失({opts.data_root})")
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
    if not env["godot"]:
        env_issues.append("Godot 缺失")
    if not nsis_ok:
        env_issues.append(f"NSIS: {nsis_detail}")
    if not env["jdk"]:
        env_issues.append("JDK 缺失")
    if not android_sdk:
        env_issues.append("Android SDK 缺失")
    if not env["ndk_dir"]:
        env_issues.append("NDK 缺失")
    if rust_target is False:
        env_issues.append("Rust 目标 aarch64-linux-android 缺失")
    if not env["pillow"]:
        env_issues.append("Pillow 未安装")
    host_ok = not env_issues
    host_summary = (
        "Win/Godot/NSIS/Android/JDK/NDK 全部就绪"
        if host_ok
        else " | ".join(env_issues)
    )

    # Row 3: 资源与模板
    res_issues: list[str] = []
    if not windows_tpl_ok:
        res_issues.append("Windows 导出模板缺失")
    if not android_tpl_ok:
        res_issues.append("Android 导出模板缺失")
    if delta["state"] != "v2":
        res_issues.append(f"媒体 v2={_delta_summary_text(delta)}")
    if pak["godot_exists"] and pak["godot_stale_vs_v2"]:
        res_issues.append("Godot media.pak 早于 v2 staging")
    tpl_tag = (
        "定制"
        if tpls.get("windows") and tpls.get("android")
        else f"Win={'定制' if tpls.get('windows') else ('官方' if official.get('windows') else '缺失')}/"
        f"Android={'定制' if tpls.get('android') else ('官方' if official.get('android') else '缺失')}"
    )
    pak_tag = fmt_mib(pak["godot_bytes"]) if pak["godot_exists"] else "按需构建"
    res_ok = bool(windows_tpl_ok and android_tpl_ok and delta["state"] == "v2" and not pak["godot_stale_vs_v2"])
    res_summary = f"模板={tpl_tag} | 媒体 v2={'OK' if delta['state'] == 'v2' else '待生成'} | pak={pak_tag}"
    if res_issues:
        res_summary += " | " + "; ".join(res_issues)

    # Row 4: iOS 云端构建
    ios_issues: list[str] = []
    if not github.get("repo"):
        ios_issues.append(str(github.get("error") or "未解析 GitHub 仓库"))
    if not auth_sources:
        ios_issues.append("缺少 GitHub 凭据")
    if not github.get("workflow"):
        ios_issues.append("iOS workflow 缺失")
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
        print(" 妹！生活 ～単色～ · 发包控制台")
        print(f"  版本与模式  : [{'OK' if ver_ok else 'MISSING'}] {ver_summary}")
        print(f"  本机环境    : [{'OK' if host_ok else 'MISSING'}] {host_summary}")
        print(f"  资源与模板  : [{'OK' if res_ok else 'WARN'}] {res_summary}")
        print(f"  iOS 云端构建: [{'OK' if github_ok else 'WARN'}] {ios_summary}")
        print("=" * 72)
        return

    dirty = (
        f" [yellow]({git_info['dirty']} 未提交)[/yellow]"
        if git_info["dirty"]
        else " [green](干净)[/green]"
    )
    header = (
        f"妹！生活 ～単色～ · 发包控制台  "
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
    table.add_row("本机环境", badge(host_ok, warn=bool(env["bash"] and env["godot"] and not host_ok)), rich_escape(host_summary))
    table.add_row("资源与模板", badge(res_ok, warn=bool(windows_tpl_ok and android_tpl_ok)), rich_escape(res_summary))
    table.add_row("iOS 云端构建", badge(github_ok, warn=True), rich_escape(ios_summary))
    ui.console.print(table)


def print_profile_table() -> None:
    print("可用的打包 profile：")
    print()
    for profile in PROFILES.values():
        flags = []
        if profile.needs_data:
            flags.append("需要 Data")
        if profile.macos_only:
            flags.append("仅 macOS")
        suffix = f" [{', '.join(flags)}]" if flags else ""
        print(f"  {profile.name:<13} {profile.title}{suffix}")
        print(f"  {'':<13} {profile.summary}")
        print(f"  {'':<13} 脚本: {profile.script}")
        print()
    print("宏与检查：")
    print("  windows-all   playable + godot")
    all_items = "cli + Windows 全套 + Android + iOS (GitHub Actions + 本地注入)"
    print(f"  all           {all_items}")
    print("  verify        检查已存在产物的结构、大小、SHA-256 与 release_audit")


def profile_available(profile: Profile) -> tuple[bool, str]:
    if profile.macos_only and platform.system() != "Darwin":
        return False, "该 profile 需要 macOS + Xcode"
    return True, ""


def expand_profile(name: str) -> list[str]:
    if name in MACROS:
        return list(MACROS[name])
    if name == "verify":
        return []
    return [name]


def append_option(args: list[str], flag: str, value: str | None = None) -> None:
    args.append(flag)
    if value is not None:
        args.append(value)


def expected_ios_output(opts: Options, profile_name: str = "ios-inject") -> Path:
    if opts.ios_out:
        return user_path(opts.ios_out)
    if profile_name == "ios":
        return (
            REPO_ROOT
            / "work/out/dist/ios"
            / opts.version
            / f"ImoutoLife-{opts.version}-ios-arm64-unsigned.ipa"
        )
    if not opts.ios_ipa:
        return REPO_ROOT / "work/out/dist/ios/ios-inject-output.ipa"
    path = user_path(opts.ios_ipa)
    return path.with_name(path.stem + "-full.ipa")


def expected_ios_engine_ipa(opts: Options) -> Path:
    return (
        WORK_OUT
        / "ios-actions"
        / f"ImoutoLife-{opts.version}-ios-arm64-unsigned-engine.ipa"
    )


def write_ios_checksums(output: Path) -> Path:
    sums = output.parent / "SHA256SUMS.txt"
    temp = sums.with_name(f".{sums.name}.tmp-{os.getpid()}-{time.time_ns()}")
    sums.parent.mkdir(parents=True, exist_ok=True)
    try:
        temp.write_text(f"{hash_file(output)}  {output.name}\n", encoding="utf-8")
        os.replace(temp, sums)
    finally:
        if temp.exists():
            temp.unlink(missing_ok=True)
    return sums


def build_commands(profile_name: str, opts: Options, bash: str) -> list[Command] | None:
    profile = PROFILES[profile_name]
    version = opts.version
    data_root = shell_path(opts.data_root)
    commands: list[Command] = []

    if profile_name == "media-stage":
        delta_root = REPO_ROOT / "work/out/delta" / version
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
        commands.append(
            Command("media-stage", label, args, native_dry_run=True)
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
            "--template-dir",
            str(WORK_OUT / "godot-template" / "out" / "4.7.2-aggressive" / "ios"),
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
                "GitHub Actions 构建 iOS 定制模板 + engine-only IPA",
                actions_args,
                native_dry_run=bool(opts.dry_run),
            )
        )

        inject_script = to_posix_path(REPO_ROOT / "tools/inject-ios-data.sh")
        output = expected_ios_output(opts, "ios")
        inject_args = [
            bash,
            inject_script,
            shell_path(engine_out),
            shell_path(injection_data_root(opts)),
            "--out",
            shell_path(output),
        ]
        font = find_ios_font(opts)
        if font is not None:
            inject_args.extend(["--font", shell_path(font)])
        if opts.no_clean_text:
            inject_args.append("--no-clean-text")
        if opts.skip_build:
            inject_args.append("--skip-build")
        if opts.force:
            inject_args.append("--force")
        commands.append(
            Command(
                "ios-inject",
                "本地注入 Data 生成完整 iOS IPA",
                inject_args,
                native_dry_run=False,
            )
        )
        return commands

    script = {
        "cli": "tools/package.sh",
        "playable": "tools/package-playable.sh",
        "godot": "tools/package-godot.sh",
        "android": "tools/package-android.sh",
        "ios-inject": "tools/inject-ios-data.sh",
    }[profile_name]
    script_path = to_posix_path(REPO_ROOT / script)

    def common(include_data: bool = True) -> list[str]:
        args: list[str] = []
        if profile_name != "ios-inject":
            append_option(args, "--version", version)
        if include_data and profile.needs_data:
            append_option(args, "--data-root", data_root)
        if opts.skip_build and profile_name in {
            "cli",
            "playable",
            "godot",
            "android",
            "ios",
        }:
            args.append("--skip-build")
        if opts.force and profile_name in {
            "playable",
            "godot",
            "android",
            "ios",
            "ios-inject",
        }:
            args.append("--force")
        return args

    if profile_name == "cli":
        args = [bash, script_path, "--version", version]
        if opts.skip_build:
            args.append("--skip-build")
        if opts.verify:
            args.extend(["--verify", "--data-root", data_root])
        commands.append(
            Command("cli", "诊断 CLI 包", args, native_dry_run=False)
        )
    elif profile_name == "playable":
        args = [bash, script_path, *common()]
        if opts.dry_run:
            args.append("--dry-run")
        commands.append(
            Command(
                "playable",
                "Windows 可双击完整包",
                args,
                native_dry_run=profile.native_dry_run,
            )
        )
    elif profile_name == "godot":
        args = [bash, script_path, *common()]
        delta_source = find_delta_source(version)
        if delta_source is not None:
            args.extend(["--delta-src", shell_path(delta_source)])
        template = find_custom_template("windows")
        if template is not None:
            args.extend(["--template", shell_path(template)])
        if opts.no_clean_text:
            args.append("--no-clean-text")
        if opts.dry_run:
            args.append("--dry-run")
        commands.append(
            Command(profile_name, profile.title, args, native_dry_run=profile.native_dry_run)
        )
    elif profile_name == "android":
        args = [bash, script_path, *common()]
        delta_source = find_delta_source(version)
        if delta_source is not None:
            args.extend(["--delta-src", shell_path(delta_source)])
        release_out = f"work/out/dist/android/{version}"
        template = find_custom_template("android")
        if template is not None:
            args.extend(["--template", shell_path(template)])
        if opts.no_clean_text:
            args.append("--no-clean-text")
        args.extend(["--release", "--out-dir", release_out])
        if opts.dry_run:
            args.append("--dry-run")
        commands.append(
            Command(profile_name, profile.title, args, native_dry_run=profile.native_dry_run)
        )
    elif profile_name == "ios-inject":
        if not opts.ios_ipa:
            return None
        output = expected_ios_output(opts)
        args = [
            bash,
            script_path,
            shell_path(opts.ios_ipa),
            shell_path(injection_data_root(opts)),
            "--out",
            shell_path(output),
        ]
        font = find_ios_font(opts)
        if font is not None:
            args.extend(["--font", shell_path(font)])
        if opts.no_clean_text:
            args.append("--no-clean-text")
        if opts.skip_build:
            args.append("--skip-build")
        if opts.force:
            args.append("--force")
        commands.append(Command("ios-inject", profile.title, args, native_dry_run=False))
    return commands


def print_plan(commands: Sequence[Command], *, dynamic_delta_hint: bool = False) -> None:
    print("将要执行：")
    for command in commands:
        print(f"  [{command.profile}] {command.label}")
        print(f"    $ {format_command(command.argv)}")
    if dynamic_delta_hint:
        print("  提示: 前序步骤生成 WOLFDLT1 v2 media-src 后，后续平台会自动追加 --delta-src 复用。")


def preflight(
    profile_names: Sequence[str], opts: Options, for_dry_run: bool
) -> tuple[list[str], list[str]]:
    errors: list[str] = []
    warnings: list[str] = []
    if not is_valid_version(opts.version):
        errors.append(
            f"版本号格式无效: {opts.version!r}（仅允许数字点分段与可选 -suffix，如 0.1.3）"
        )

    bash = find_bash()
    if not bash:
        errors.append("未找到 bash（已排除 WSL system32 shim）。Windows 请安装 Git for Windows。")
    else:
        print(f"Bash: {bash}")

    profiles = [PROFILES[name] for name in profile_names if name in PROFILES]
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
            errors.append(f"数据根缺少 BasicData: {data}")
        else:
            print(f"数据根: {data} [OK]")
        if not opts.no_clean_text and any(
            p in {"godot", "android", "ios", "ios-inject"} for p in profile_names
        ):
            text_map = REPO_ROOT / "tools/package/text_cleanup_map.toml"
            if not text_map.is_file():
                errors.append(f"显示文本清洗映射缺失: {text_map}")
            else:
                print(f"Text cleanup: {text_map.name} [OK]")

    if any(profile.name in {"godot", "android", "media-stage"} for profile in profiles):
        if not pillow_version():
            errors.append(
                "Pillow 未安装；Godot/Android/media-stage 媒体打包需要 Pillow。"
                f' 请运行: "{sys.executable}" -m pip install Pillow'
            )

    if any(profile.name in {"godot", "android"} for profile in profiles):
        godot = find_godot()
        if godot:
            print(f"Godot: {godot}")
        elif for_dry_run:
            warnings.append("未找到 Godot；实际导出前请设置 GODOT_BIN 或加入 PATH。")
        else:
            errors.append("未找到 Godot；请设置 GODOT_BIN 或加入 PATH。")

        delta_status = inspect_delta_status(opts.version)
        if delta_status["state"] == "legacy":
            warnings.append(
                f"work/out/delta/{opts.version} 为旧版 Mode 1 缓存（缺少 schema={DELTA_REPORT_SCHEMA}），"
                "将被忽略并按 v2 重建。"
            )
        elif delta_status["state"] == "v2":
            print(f"媒体 v2 缓存: {_delta_summary_text(delta_status)}")

        if godot:
            templates = inspect_export_templates(godot)
            custom_windows = find_custom_template("windows")
            custom_android = find_custom_template("android")
            if "godot" in profile_names:
                if custom_windows:
                    print(f"Windows 模板: 定制 aggressive ({rel(custom_windows)})")
                elif templates.get("windows"):
                    print("Windows 模板: 官方回退")
                else:
                    warnings.append(
                        "未探测到官方或定制 Godot Windows 导出模板；Godot 导出可能失败。"
                    )
            if "android" in profile_names:
                if custom_android:
                    print(f"Android 模板: 定制 aggressive ({rel(custom_android)})")
                elif templates.get("android"):
                    print("Android 模板: 官方回退")
                else:
                    warnings.append(
                        "未探测到官方或定制 Godot Android 导出模板；Android 导出可能失败。"
                    )

    if "godot" in profile_names:
        makensis = find_makensis()
        if makensis:
            print(f"NSIS: {makensis}")
            nsis_ok, nsis_detail = check_nsis_health(makensis)
            if not nsis_ok:
                msg = f"NSIS 环境异常：{nsis_detail}"
                if for_dry_run:
                    warnings.append(msg)
                else:
                    errors.append(msg)
        else:
            warnings.append("未找到 makensis.exe；实际导出到 NSIS 安装程序阶段会报错。")

    if "android" in profile_names:
        jdk = find_jdk()
        ndk_dir, ndk_rev = find_android_ndk()
        if jdk:
            print(f"JDK: {jdk}")
        else:
            warnings.append("未探测到 JDK/keytool；Android 签名需要 JAVA_HOME / JAVA21_HOME。")
        if ndk_dir:
            print(f"NDK: {ndk_dir} ({ndk_rev or 'unknown'})")
        elif not opts.skip_build:
            warnings.append("未探测到 Android NDK；非 --skip-build 需要 ANDROID_NDK_HOME。")
        sdk_dir = find_android_sdk()
        if sdk_dir:
            print(f"Android SDK: {sdk_dir}")
        else:
            warnings.append(
                "未探测到 Android SDK（platform-tools/build-tools）；"
                "请设置 ANDROID_HOME/ANDROID_SDK_ROOT 或在 Godot 中配置 Android SDK。"
            )
        rust_target = rust_target_installed("aarch64-linux-android")
        if rust_target is True:
            print("Rust 目标: aarch64-linux-android [OK]")
        elif rust_target is False and not opts.skip_build:
            warnings.append(
                "未安装 Rust 目标 aarch64-linux-android；非 --skip-build 需要执行 "
                "rustup target add aarch64-linux-android。"
            )
        signing = load_android_release_signing()
        if signing is not None:
            print(
                f"Android 签名: release ({rel(Path(signing['path']))}, alias={signing['user']})"
            )
        else:
            msg = (
                "未找到完整的 Android release 签名材料；需要 "
                "work/out/android/private/*.keystore + release-keystore.txt，"
                "或设置 GODOT_ANDROID_KEYSTORE_RELEASE_PATH/_USER/_PASSWORD。"
            )
            if for_dry_run:
                warnings.append(msg)
            else:
                errors.append(msg)

    def check_injection_data(
        data: Path, label: str, *, godot_will_build: bool
    ) -> None:
        media = data / "media.pak"
        if not media.is_file():
            if godot_will_build:
                print(
                    f"{label}: Data/media.pak 将由前序 godot 步骤生成 "
                    f"({rel(packaged_data_root(opts.version) or (WORK_OUT / 'dist/godot' / opts.version / 'Data'))})"
                )
            elif for_dry_run:
                warnings.append(
                    f"{label} 需要已打包的 Data/media.pak: {data}"
                    "（可由 godot/android 生成，或用 --data-root 指定对应 Data）"
                )
            else:
                errors.append(
                    f"{label} 需要已打包的 Data/media.pak: {data}；请先构建 godot/android "
                    "标准包，或用 --data-root 指定对应 Data。"
                )
        else:
            delta_status = inspect_delta_status(opts.version)
            if (
                delta_status["state"] == "v2"
                and media.stat().st_mtime < float(delta_status["mtime"] or 0.0)
            ):
                warnings.append(
                    f"{rel(media)} 早于当前 v2 delta 报告；建议先重跑 godot 刷新 media.pak。"
                )
            elif delta_status["state"] == "legacy":
                warnings.append(
                    f"当前仅发现旧版 Mode 1 delta 缓存，请确认 {rel(media)} 已由新版 v2 流程产出。"
                )
        if not (data / "Save/System.sav").is_file():
            if godot_will_build:
                warnings.append(
                    f"{label}: 当前 Data 缺少 Save/System.sav，将使用前序 godot 步骤生成的 packaged Data。"
                )
            elif for_dry_run:
                warnings.append(f"{label} 的 Data 缺少 Save/System.sav: {data}")
            else:
                errors.append(f"{label} 的 Data 缺少 Save/System.sav: {data}")

    if "ios" in profile_names:
        github = inspect_github_env()
        workflow_path = REPO_ROOT / ".github/workflows/ios-unsigned.yml"
        if not workflow_path.is_file():
            errors.append(f"缺少 iOS Actions workflow: {workflow_path}")
        if not github.get("repo"):
            message = (
                "未解析到 GitHub 仓库，无法触发 iOS Actions: "
                f"{github.get('error') or '未知错误'}"
            )
            if for_dry_run:
                warnings.append(message)
            else:
                errors.append(message)
        elif not github.get("auth"):
            message = (
                "未找到 GitHub 凭据；请设置有 Actions 写权限的 GITHUB_TOKEN/GH_TOKEN、"
                "配置 gh / Git Credential Manager，或写入 work/out/github_token.txt"
            )
            if for_dry_run:
                warnings.append(message)
            else:
                errors.append(message)
        else:
            print(
                f"GitHub Actions: {github['repo']} | "
                f"凭据候选={','.join(github['auth'])} | workflow=OK"
            )
        if opts.ios_ref:
            try:
                print(f"iOS Actions ref: {ios_actions.resolve_ref(opts.ios_ref)}")
            except ios_actions.IosActionsError as exc:
                errors.append(f"--ios-ref 无效: {exc}")
        if opts.ios_run_id:
            raw_run_id = str(opts.ios_run_id).strip()
            if not raw_run_id.isdigit() or int(raw_run_id) <= 0:
                errors.append(f"--ios-run-id 必须是正整数: {opts.ios_run_id!r}")
            else:
                print(f"iOS Actions 复用 run: #{int(raw_run_id)}")
                if opts.ios_ref:
                    warnings.append("已指定 --ios-run-id，--ios-ref 不参与本次下载。")
        check_injection_data(
            injection_data_root(opts),
            "ios",
            godot_will_build="godot" in profile_names,
        )
        if opts.ios_font and not user_path(opts.ios_font).is_file():
            errors.append(f"--ios-font 指定的字体不存在: {opts.ios_font}")
        elif not find_ios_font(opts):
            warnings.append(
                "未找到 work/out/ios-fonts/NotoSansCJKsc-Bold.otf；iOS 将回退到系统字体。"
            )
        output = expected_ios_output(opts, "ios")
        if output.exists() and not opts.force:
            errors.append(f"iOS 输出已存在且未加 --force: {output}")

    if "ios-inject" in profile_names:
        if not opts.ios_ipa:
            errors.append("ios-inject 需要 --ios-ipa 指定 engine-only IPA。")
        elif not user_path(opts.ios_ipa).is_file():
            errors.append(f"iOS 输入 IPA 不存在: {opts.ios_ipa}")
        check_injection_data(
            injection_data_root(opts), "ios-inject", godot_will_build=False
        )
        if opts.ios_font and not user_path(opts.ios_font).is_file():
            errors.append(f"--ios-font 指定的字体不存在: {opts.ios_font}")
        elif not find_ios_font(opts):
            warnings.append(
                "未找到 work/out/ios-fonts/NotoSansCJKsc-Bold.otf；iOS 将回退到系统字体。"
            )
        output = expected_ios_output(opts)
        if output.exists() and not opts.force:
            errors.append(f"iOS 输出已存在且未加 --force: {output}")

    if opts.skip_build:
        exe_ext = ".exe" if platform.system() == "Windows" else ""
        if "cli" in profile_names and not (REPO_ROOT / f"target/release/wolf-cli{exe_ext}").is_file():
            errors.append(f"--skip-build 但 target/release/wolf-cli{exe_ext} 不存在。")
        if "playable" in profile_names:
            for binary in (f"wolf-cli{exe_ext}", f"imouto-life{exe_ext}"):
                if not (REPO_ROOT / "target/release" / binary).is_file():
                    errors.append(f"--skip-build 但 target/release/{binary} 不存在。")
        if "godot" in profile_names:
            if not (REPO_ROOT / "godot/bin/wolf_gdext.dll").is_file():
                errors.append("--skip-build 但 godot/bin/wolf_gdext.dll 不存在。")
        if "android" in profile_names:
            if not (REPO_ROOT / "godot/bin/android/arm64-v8a/libwolf_gdext.so").is_file():
                errors.append(
                    "--skip-build 但 godot/bin/android/arm64-v8a/libwolf_gdext.so 不存在。"
                )
        if any(name in profile_names for name in ("ios", "ios-inject")):
            if not opts.no_clean_text and not (
                REPO_ROOT / f"target/release/wolf-cli{exe_ext}"
            ).is_file():
                errors.append(
                    f"--skip-build 但 target/release/wolf-cli{exe_ext} 不存在"
                    "（iOS 注入文本清洗需要）。"
                )
        if "media-stage" in profile_names and find_media_raw() is None and not for_dry_run:
            warnings.append("--skip-build 但 media-raw 不存在，将自动编译 media-raw。")

    if "playable" in profile_names or "godot" in profile_names:
        if not (WORK_OUT / "retail_saves/System.sav").is_file() and not (
            resolve_data_root(opts.data_root) / "Save/System.sav"
        ).is_file():
            warnings.append("未找到干净 System.sav；打包脚本会失败或回退到本地模板。")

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

    # Priority 1: Gradle failure blocks often precede noisy trailing logs.
    for idx, line in enumerate(raw_lines):
        if "FAILURE: Build failed with an exception." in line or "* What went wrong:" in line:
            block = [ln for ln in raw_lines[idx : idx + 12] if ln.strip()]
            return block[:max_lines]

    # Priority 2: Direct root-cause markers (NSIS, Cargo, Python, AV access denied, NDK).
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
        r"SCRIPT ERROR:",
        r"Parse Error:",
        r"\bFAILED\b",
        r"FAIL\b",
    )
    compiled = re.compile("|".join(patterns), re.IGNORECASE)
    matched = [line for line in non_empty if compiled.search(line)]
    if matched:
        return matched[-max_lines:]
    return non_empty[-max_lines:]


def _pending_ios_run_path(version: str) -> Path:
    return WORK_OUT / "ios-actions" / f"pending-run-{version}.json"


def _build_ios_dispatch_command(opts: Options, run_id_out: Path) -> Command:
    args = [
        sys.executable,
        str(REPO_ROOT / "tools/package/ios_actions.py"),
        "--version",
        opts.version,
        "--dispatch-only",
        "--run-id-out",
        str(run_id_out),
    ]
    if opts.ios_ref:
        args.extend(["--ref", opts.ios_ref])
    if opts.dry_run:
        args.append("--dry-run")
    return Command(
        "ios-actions-dispatch",
        "提前并行触发 GitHub Actions iOS 构建",
        args,
        native_dry_run=bool(opts.dry_run),
    )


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
    godot = find_godot()
    if godot:
        env.setdefault("GODOT_BIN", godot)
    makensis = find_makensis()
    if makensis:
        env.setdefault("MAKENSIS_BIN", makensis)
    ndk_dir, _ = find_android_ndk()
    if ndk_dir:
        env.setdefault("ANDROID_NDK_HOME", str(ndk_dir))
    if command.profile == "android":
        signing = load_android_release_signing()
        if signing is not None:
            env.setdefault("GODOT_ANDROID_KEYSTORE_RELEASE_PATH", signing["path"])
            env.setdefault("GODOT_ANDROID_KEYSTORE_RELEASE_USER", signing["user"])
            env.setdefault("GODOT_ANDROID_KEYSTORE_RELEASE_PASSWORD", signing["password"])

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
                print(line, end="")
                log.write(line)
                captured_lines.append(line)
            code = process.wait()
    except FileNotFoundError as exc:
        print(f"ERROR: {exc}")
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


def run_profile(name: str, opts: Options) -> int:
    profile_names = expand_profile(name)
    if name == "verify":
        return run_verify_all(opts)
    if not profile_names:
        print(f"unknown profile: {name}")
        return 2
    for profile_name in profile_names:
        available, reason = profile_available(PROFILES[profile_name])
        if not available and not opts.dry_run:
            print(f"ERROR: {reason}")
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

    print_environment(opts)
    will_reuse_later = (
        len(profile_names) > 1
        and "godot" in profile_names
        and "android" in profile_names
        and find_delta_source(opts.version) is None
    )
    print_plan(commands, dynamic_delta_hint=will_reuse_later)
    errors, _ = preflight(profile_names, opts, for_dry_run=opts.dry_run)
    if errors and not opts.dry_run:
        print()
        print("预检失败，未执行打包。")
        return 2

    if opts.dry_run:
        if name == "all":
            print()
            print("all 为计划模式：已列出全部命令；如需逐步预检，请单独运行各 profile。")
            return 0
        ran = False
        for command in commands:
            if command.native_dry_run:
                code = run_command(command, time.strftime("%Y%m%d-%H%M%S"))
                if code != 0:
                    return code
                ran = True
            else:
                print()
                print(f"[{command.profile}] 该脚本没有 --dry-run；实际执行时会运行上一条命令。")
        if not ran:
            print()
            print("dry-run 完成：未执行构建或复制。")
        print("注意: 当前为 --dry-run 预检模式，未生成或修改任何文件；如需实际生成，请在“只做预检 / dry-run？”输入 n。")
        return 0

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
            return 0

    save_config(opts)
    session = time.strftime("%Y%m%d-%H%M%S")
    run_opts = replace(opts)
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
        if run_id_out.is_file():
            try:
                payload = json.loads(run_id_out.read_text(encoding="utf-8"))
                dispatched_id = int(payload.get("run_id") or 0)
                if dispatched_id > 0:
                    run_opts.ios_run_id = str(dispatched_id)
                    print(f"==> 已并行触发 iOS Actions run_id={dispatched_id}，继续本地构建。")
            except (OSError, ValueError, TypeError):
                pass
    # Rebuild per-profile commands dynamically so a v2 media-src generated by
    # an earlier step (e.g. godot) is picked up via --delta-src by android.
    failed_profiles: list[tuple[str, int]] = []
    succeeded_profiles: list[str] = []
    interactive_batch = len(profile_names) > 1 and not opts.yes and sys.stdin.isatty()
    for idx, profile_name in enumerate(profile_names):
        step_commands = build_commands(profile_name, run_opts, bash)
        step_failed_code: int | None = None
        if step_commands is None:
            step_failed_code = 2
        else:
            for command in step_commands:
                code = run_command(command, session)
                if code != 0:
                    step_failed_code = code
                    break
        if step_failed_code is not None:
            # code == 130 represents KeyboardInterrupt caught inside run_command.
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
        succeeded_profiles.append(profile_name)
        if profile_name == "ios":
            output = expected_ios_output(run_opts, "ios")
            if output.is_file():
                sums = write_ios_checksums(output)
                print(f"==> [ios] 校验和已更新: {rel(sums)}")

    verify_failures = 0
    if run_opts.verify and succeeded_profiles:
        verify_failures = verify_many(succeeded_profiles, run_opts, strict=True)
    if failed_profiles:
        summary = ", ".join(f"{name}(exit={code})" for name, code in failed_profiles)
        print(f"==> 以下平台构建失败: {summary}")
        return failed_profiles[0][1]
    if verify_failures:
        return 1
    return 0


def archive_specs(profile_name: str, version: str) -> list[Artifact]:
    dist = REPO_ROOT / "work/out/dist"
    specs: list[Artifact] = []
    if profile_name == "cli":
        base = dist / version
        specs.extend(
            [
                Artifact(base / "wolf-cli.exe", "pe"),
                Artifact(base / "README.txt", "text"),
                Artifact(base / "Play-ImoutoLife.cmd", "text"),
                Artifact(base / "checksums.txt", "checksums"),
            ]
        )
    elif profile_name == "playable":
        base = dist / f"{version}-playable"
        specs.extend(
            [
                Artifact(base / "Imouto Life.exe", "pe"),
                Artifact(base / "runtime/wolf-cli.exe", "pe"),
                Artifact(base / "README.txt", "text"),
                Artifact(base / "checksums.txt", "checksums"),
                Artifact(
                    dist / f"Imouto Life-{version}-playable.zip",
                    "zip",
                    required=False,
                ),
            ]
        )
    elif profile_name == "godot":
        base = dist / "godot" / version
        stem = f"ImoutoLife-{version}-windows-amd64"
        specs.extend(
            [
                Artifact(base / "Imouto Life.exe", "pe"),
                Artifact(base / "bin/wolf_gdext.dll", "pe"),
                Artifact(base / "Data/media.pak", "any"),
                Artifact(base / "README.txt", "text"),
                Artifact(base / "按键功能指引.txt", "text"),
                Artifact(base / "checksums.txt", "checksums"),
                Artifact(dist / "godot" / "SHA256SUMS.txt", "checksums"),
                Artifact(dist / "godot" / f"{stem}.zip", "zip", required=False),
                Artifact(
                    dist / "godot" / f"{stem}-setup.exe",
                    "pe",
                    required=False,
                ),
            ]
        )
    elif profile_name == "android":
        folders = ["android", "android-debug"]
        apk_name = f"ImoutoLife-{version}-android-arm64.apk"
        present = [
            folder
            for folder in folders
            if (dist / folder / version / apk_name).is_file()
        ]
        for folder in present or [folders[0]]:
            base = dist / folder / version
            specs.extend(
                [
                    Artifact(base / apk_name, "zip"),
                    Artifact(base / "checksums.txt", "checksums"),
                    Artifact(base / "SHA256SUMS.txt", "checksums"),
                ]
            )
    elif profile_name == "ios":
        base = dist / "ios" / version
        specs.extend(
            [
                Artifact(
                    base / f"ImoutoLife-{version}-ios-arm64-unsigned.ipa",
                    "zip",
                ),
                Artifact(base / "SHA256SUMS.txt", "checksums"),
            ]
        )
    return specs


def specs_for_profiles(
    profile_names: Iterable[str], opts: Options, ios_output: Path | None = None
) -> list[Artifact]:
    specs: list[Artifact] = []
    for name in profile_names:
        if name == "ios-inject":
            specs.append(Artifact(ios_output or expected_ios_output(opts), "zip"))
        elif name == "ios" and opts.ios_out:
            output = expected_ios_output(opts, "ios")
            specs.append(Artifact(output, "zip"))
            specs.append(Artifact(output.parent / "SHA256SUMS.txt", "checksums"))
        else:
            specs.extend(archive_specs(name, opts.version))
    deduped: dict[Path, Artifact] = {}
    for spec in specs:
        deduped.setdefault(spec.path, spec)
    return list(deduped.values())


def check_magic(path: Path, kind: str) -> tuple[bool, str]:
    try:
        with path.open("rb") as handle:
            head = handle.read(4)
    except OSError as exc:
        return False, f"无法读取: {exc}"
    if head == b"":
        return False, "空文件"
    if kind in ("pe", "dll"):
        if head[:2] != b"MZ":
            return False, "不是 PE 文件（缺少 MZ 头）"
    elif kind in ("zip", "apk", "ipa"):
        if not head.startswith(b"PK"):
            return False, "不是 ZIP 容器（缺少 PK 头）"
    return True, ""


def hash_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def check_low_integrity(path: Path) -> bool:
    if platform.system() != "Windows" or not path.is_file():
        return False
    icacls = shutil.which("icacls.exe") or shutil.which("icacls")
    if not icacls:
        return False
    try:
        proc = subprocess.run(
            [icacls, str(path)],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=5,
            check=False,
        )
        out = (proc.stdout or "") + "\n" + (proc.stderr or "")
        return bool(
            re.search(r"Low Mandatory Level|低强制级别|低完整性", out)
        )
    except Exception:
        return False


def verify_checksums(path: Path, summary: CheckSummary) -> bool:
    base = path.parent.resolve()
    ok = True
    try:
        lines = path.read_text(encoding="utf-8-sig", errors="replace").splitlines()
    except OSError as exc:
        print(f"  FAIL {rel(path)}: 无法读取校验和文件: {exc}")
        summary.failed += 1
        return False
    entries = 0
    for line_no, line in enumerate(lines, 1):
        line = line.rstrip()
        if not line or line.lstrip().startswith("#"):
            continue
        match = CHECKSUM_RE.match(line)
        if not match:
            print(f"  FAIL {rel(path)}:{line_no}: 无法解析校验和行")
            summary.failed += 1
            ok = False
            continue
        expected, name = match.groups()
        name = name.strip()
        if not name or Path(name).is_absolute() or ".." in Path(name).parts:
            print(f"  FAIL {rel(path)}:{line_no}: 非法路径 {name!r}")
            summary.failed += 1
            ok = False
            continue
        target = (base / name).resolve()
        if base != target and base not in target.parents:
            print(f"  FAIL {rel(path)}:{line_no}: 路径逃逸 {name!r}")
            summary.failed += 1
            ok = False
            continue
        if not target.is_file():
            print(f"  FAIL {rel(path)}:{line_no}: 缺少 {name}")
            summary.failed += 1
            ok = False
            continue
        try:
            actual = hash_file(target)
        except OSError as exc:
            print(f"  FAIL {rel(target)}: 无法读取: {exc}")
            summary.failed += 1
            ok = False
            continue
        summary.hashed += 1
        if actual.lower() != expected.lower():
            print(f"  FAIL {rel(target)}: SHA-256 不匹配")
            summary.failed += 1
            ok = False
        entries += 1
    if entries == 0:
        print(f"  WARN {rel(path)}: 没有校验和条目")
    else:
        print(f"  OK   {rel(path)} ({entries} 条)")
    return ok


def verify_specs(specs: Sequence[Artifact], strict: bool) -> CheckSummary:
    summary = CheckSummary()
    checksum_files: list[Path] = []
    for spec in specs:
        if spec.kind == "checksums":
            checksum_files.append(spec.path)
            continue
        summary.checked += 1
        if not spec.path.exists():
            summary.missing += 1
            label = "FAIL" if spec.required and strict else "MISS"
            print(f"  {label} {rel(spec.path)}: 不存在")
            if spec.required and strict:
                summary.failed += 1
            continue
        if not spec.path.is_file():
            print(f"  FAIL {rel(spec.path)}: 不是普通文件")
            summary.failed += 1
            continue
        okay, detail = check_magic(spec.path, spec.kind)
        size_mib = spec.path.stat().st_size / MB
        if okay:
            il_note = ""
            if spec.kind == "pe" and spec.path.name.endswith("-setup.exe"):
                if check_low_integrity(spec.path):
                    il_note = " [WARN: Low IL]"
            print(f"  OK   {rel(spec.path)} ({size_mib:.1f} MiB){il_note}")
        else:
            print(f"  FAIL {rel(spec.path)} ({size_mib:.1f} MiB): {detail}")
            summary.failed += 1
    for path in checksum_files:
        if not path.exists():
            print(f"  MISS {rel(path)}: 校验和文件不存在")
            if strict:
                summary.failed += 1
            continue
        verify_checksums(path, summary)
    return summary


def run_release_audit_for_profiles(
    profile_names: Sequence[str], opts: Options, *, strict: bool
) -> int:
    audit_tool = REPO_ROOT / "tools/release_audit.py"
    if not audit_tool.is_file():
        return 0
    dist = REPO_ROOT / "work/out/dist"
    version = opts.version
    audit_jobs: list[tuple[str, list[str]]] = []

    if "godot" in profile_names:
        win_dir = dist / "godot" / version
        if win_dir.is_dir():
            audit_jobs.append(
                (f"windows ({rel(win_dir)})", ["--dist", str(win_dir), "--platform", "windows"])
            )
        stem = f"ImoutoLife-{version}-windows-amd64"
        win_archives = [
            dist / "godot" / f"{stem}.zip",
            dist / "godot" / f"{stem}-setup.exe",
            dist / "godot" / "SHA256SUMS.txt",
        ]
        existing_archives = [str(p) for p in win_archives if p.exists()]
        if existing_archives:
            args = ["--platform", "windows-archive"]
            for item in existing_archives:
                args.extend(["--dist", item])
            audit_jobs.append(("windows-archive", args))

    if "android" in profile_names:
        for folder in ("android", "android-debug"):
            and_dir = dist / folder / version
            if and_dir.is_dir():
                audit_jobs.append(
                    (f"android ({rel(and_dir)})", ["--dist", str(and_dir), "--platform", "android"])
                )

    if "ios" in profile_names:
        ios_dir = (
            expected_ios_output(opts, "ios").parent
            if opts.ios_out
            else dist / "ios" / version
        )
        if ios_dir.is_dir():
            audit_jobs.append(
                (f"ios ({rel(ios_dir)})", ["--dist", str(ios_dir), "--platform", "ios"])
            )

    if "ios-inject" in profile_names:
        out_ipa = expected_ios_output(opts)
        if out_ipa.is_file():
            audit_jobs.append(
                (f"ios-inject ({rel(out_ipa)})", ["--dist", str(out_ipa), "--platform", "generic"])
            )

    if not audit_jobs:
        return 0

    print()
    print("==> release_audit 载荷审计")
    failures = 0
    for label, job_args in audit_jobs:
        proc = subprocess.run(
            [sys.executable, str(audit_tool), *job_args],
            cwd=str(REPO_ROOT),
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            check=False,
        )
        lines = [line.strip() for line in (proc.stdout or "").splitlines() if line.strip()]
        head = lines[0] if lines else f"exit={proc.returncode}"
        if proc.returncode == 0:
            print(f"  OK   {label}: {head}")
        else:
            print(f"  FAIL {label}: {head}")
            for extra in lines[1:]:
                print(f"       {extra}")
            if strict or proc.returncode != 0:
                failures += 1
    return failures


def verify_many(profile_names: Sequence[str], opts: Options, strict: bool) -> int:
    print()
    print("==> 产物校验")
    print_environment(opts)
    specs = specs_for_profiles(profile_names, opts)
    summary = verify_specs(specs, strict=strict)
    audit_failures = run_release_audit_for_profiles(profile_names, opts, strict=strict)
    print()
    print(
        f"校验汇总: checked={summary.checked} missing={summary.missing} "
        f"failed={summary.failed} hashed={summary.hashed} audit_failed={audit_failures}"
    )
    return 1 if (summary.failed or audit_failures) else 0


def run_verify_all(opts: Options) -> int:
    names = [name for name in PROFILES if name not in {"ios-inject", "media-stage"}]
    if opts.ios_ipa or opts.ios_out:
        names.append("ios-inject")
    specs = specs_for_profiles(names, opts)
    print("==> 检查所有已知产物的结构、大小、SHA-256 与 release_audit")
    print_environment(opts)
    existing = [spec for spec in specs if spec.path.exists()]
    if not existing:
        print("当前没有任何已构建产物；请先运行 --profile <name>。")
        return 0
    summary = verify_specs(specs, strict=False)
    audit_failures = run_release_audit_for_profiles(names, opts, strict=False)
    print()
    print(
        f"校验汇总: checked={summary.checked} missing={summary.missing} "
        f"failed={summary.failed} hashed={summary.hashed} audit_failed={audit_failures}"
    )
    return 1 if (summary.failed or audit_failures) else 0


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
    if profile_name in PROFILES or profile_name in MACROS:
        opts.skip_build = prompt_yes(
            "复用已有 release 产物（--skip-build）？", bool(config.get("skip_build", False))
        )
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
    elif profile_name not in ("verify",):
        opts.force = prompt_yes("覆盖已存在的输出目录/缓存（--force）？", False)
    if profile_name in {"godot", "android", "ios", "ios-inject"}:
        opts.no_clean_text = prompt_yes(
            "跳过显示文本清洗（--no-clean-text）？", False
        )
    opts.dry_run = prompt_yes("只做预检 / dry-run？", base.dry_run)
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
        ("1", "一键三端发包（Win + Android + 并行 iOS CI + 自动验真，回车默认）", "bold green"),
        ("2", "修改版本号（直接输入新版本号并保存）", "yellow"),
        ("3", "校验已有 dist/ 产物", "cyan"),
        ("4", "高级菜单（单端 / CLI / playable / 媒体缓存 / 体检 / 权限修复 / 详细配置）", "white"),
        ("0", "退出", "dim"),
    ]
    _print_menu_items(ui, items)


def _print_advanced_menu(ui: UI) -> None:
    print()
    print("---- 高级菜单 ----")
    items = [
        ("1", "cli           诊断 CLI 包（不含 Data）", "cyan"),
        ("2", "playable      Windows 可双击完整包（含 Data）", "cyan"),
        ("3", "godot         Godot Windows 统一无损媒体版", "green"),
        ("4", "android       Android arm64 统一无损媒体版（release）", "green"),
        ("5", "ios           iOS：GitHub Actions 定制模板 + 本地注入", "green"),
        ("6", "ios-inject    手动向 iOS engine-only IPA 注入 Data", "cyan"),
        ("7", "windows-all   playable + godot（并自动接力缓存）", "green"),
        ("a", "all           五项全打（cli + playable + godot + android + ios）", "bold cyan"),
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


def _advanced_menu_loop(ui: UI, base: Options, opts: Options, config: dict[str, object]) -> tuple[Options, dict[str, object]]:
    menu_map = {
        "1": "cli",
        "2": "playable",
        "3": "godot",
        "4": "android",
        "5": "ios",
        "6": "ios-inject",
        "7": "windows-all",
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
            print("无效选择，请输入 1-7、a、m、d、n、r、c、l 或 0。")
            continue
        local = interactive_options(profile_name, opts, config)
        if local is None:
            continue
        if profile_name in MACROS:
            print()
            print(f"{profile_name} 将依次执行: {', '.join(expand_profile(profile_name))}")
        code = run_profile(profile_name, local)
        if code == 0:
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
            code = run_verify_all(opts)
            print(f"校验退出码: {code}")
            if (
                platform.system() == "Windows"
                and (WORK_OUT / "dist").is_dir()
                and prompt_yes("是否在资源管理器中打开 work/out/dist？", False)
            ):
                os.startfile(str(WORK_OUT / "dist"))  # type: ignore[attr-defined]
            continue
        if choice == "4":
            opts, config = _advanced_menu_loop(ui, base, opts, config)
            continue
        if choice != "1":
            print("无效选择，请输入 1（默认）、2、3、4 或 0。")
            continue
        local = replace(
            opts,
            force=True,
            dry_run=False,
            verify=True,
            yes=False,
        )
        print()
        print(f"即将一键三端发包 v{local.version}: {', '.join(expand_profile('release'))}（提前并行触发 iOS CI，完成后自动验真）")
        code = run_profile("release", local)
        if code == 0:
            print("三端发包与自动验真完成。")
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
        description="Imouto! Life ～単色～ 打包控制台（TUI + CLI）",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=(
            "无参数时进入交互菜单。\n"
            "示例:\n"
            "  python tools/package_tui.py --list\n"
            "  python tools/package_tui.py --profile media-stage --dry-run\n"
            "  python tools/package_tui.py --profile windows-all --yes\n"
            "  python tools/package_tui.py --profile ios --dry-run\n"
            "  python tools/package_tui.py --profile android --verify --yes"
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
    parser.add_argument("--skip-build", action="store_true", help="复用已有 release 产物")
    parser.add_argument("--force", action="store_true", help="替换已有输出目录/文件")
    parser.add_argument("--dry-run", action="store_true", help="只打印命令并做预检")
    parser.add_argument("--yes", action="store_true", help="跳过执行前确认")
    parser.add_argument("--verify", action="store_true", help="构建后校验产物")
    parser.add_argument("--no-pause", action="store_true", help="供 .bat 使用：结束后不暂停")
    parser.add_argument("--ios-ipa", default="", help="ios-inject 手动兜底的 engine-only IPA")
    parser.add_argument("--ios-out", default="", help="ios / ios-inject 的输出 IPA")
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
        help="ios profile 复用已有 Actions run id，不触发新构建",
    )
    parser.add_argument(
        "--no-rayburst",
        action="store_true",
        help="iOS Actions artifact 下载禁用 RayBurst，强制使用内置 HTTP",
    )
    parser.add_argument(
        "--no-clean-text",
        action="store_true",
        help="跳过打包前的显示文本清洗（仅用于对照排查）",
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
        no_clean_text=bool(args.no_clean_text),
    )

    if args.list:
        print_environment(opts)
        print()
        print_profile_table()
        return 0
    if args.profile is None:
        if args.verify:
            return run_verify_all(opts)
        return interactive_loop(opts)
    try:
        return run_profile(args.profile, opts)
    except KeyboardInterrupt:
        print("\n已中断。")
        return 130


if __name__ == "__main__":
    raise SystemExit(main())
