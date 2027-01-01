"""Shared data models, constants, config persistence and formatting helpers."""

from __future__ import annotations

import contextlib
import json
import os
import platform
import re
import shlex
import subprocess
import tempfile
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Iterable, Sequence

import artifact_verify
import build_manifest

from . import host

REPO_ROOT = Path(__file__).resolve().parents[3]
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
    r"(?:^|[\\/])windows[\\/]system32[\\/]bash(?:\.exe)?$|"
    r"(?:^|[\\/])windowsapps[\\/]bash(?:\.exe)?$",
    re.IGNORECASE,
)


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
    "linux-ci": Profile(
        "linux-ci",
        "Linux x86_64：Actions + Docker 封装",
        "触发/复用 linux-shell-build.yml 编译二进制（不上传 Data），"
        "并在本地极简 Docker 容器中封装 AppImage + tar.gz",
        "tools/package/linux_actions.py",
        needs_data=True,
        native_dry_run=True,
    ),
    "macos-ci": Profile(
        "macos-ci",
        "macOS arm64：Actions + 本地离线 .app.zip",
        "触发/复用 macos-shell-build.yml 编译 arm64 二进制（不上传 Data），"
        "本地离线组装 ImoutoLife.app、审计并打包 unsigned .app.zip",
        "tools/package/macos_actions.py",
        needs_data=True,
        native_dry_run=True,
    ),
    "macos": Profile(
        "macos",
        "macOS Apple Silicon（原生 DMG）",
        "在 macOS 上生成 arm64 .app、DMG 和签名回执，默认 unsigned",
        "tools/package-shell-macos.sh",
        needs_data=True,
        native_dry_run=True,
    ),
    "linux": Profile(
        "linux",
        "Linux / SteamOS x86_64（原生）",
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
SIX_PLATFORMS = ("windows", "android", "ios", "ohos", "linux-ci", "macos-ci")
MACROS: dict[str, tuple[str, ...]] = {
    "release": RELEASE,
    "all": ("cli", *RELEASE),
    "release-four": (*RELEASE, "linux"),
    "release-all": (*RELEASE, *artifact_verify.DESKTOP),
    "release-six": SIX_PLATFORMS,
    "harmony": ("ohos",),
}

ALL_PROFILE_CHOICES = tuple(PROFILES) + tuple(MACROS) + ("verify",)

PROFILE_TO_MANIFEST_PLATFORM: dict[str, str] = {
    "windows": "windows",
    "android": "android",
    "ios": "ios",
    "ios-inject": "ios",
    "ohos": "ohos",
    "harmony": "ohos",
    "linux": "linux",
    "linux-ci": "linux",
    "macos": "macos",
    "macos-ci": "macos",
}


def manifest_platform(profile_name: str) -> str | None:
    return PROFILE_TO_MANIFEST_PLATFORM.get(profile_name)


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
    reuse_latest: bool = False
    skip_docker: bool = False
    skip_pack: bool = False
    platforms: str = ""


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


def is_valid_version(version: str) -> bool:
    cleaned = version.strip()
    return bool(cleaned and ".." not in cleaned and VERSION_RE.fullmatch(cleaned))


def workspace_version() -> str:
    cargo = host().REPO_ROOT / "Cargo.toml"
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
        raw = json.loads(host().CONFIG_PATH.read_text(encoding="utf-8"))
    except (OSError, ValueError, TypeError):
        return {}
    return raw if isinstance(raw, dict) else {}


@contextlib.contextmanager
def _config_lock() -> Iterable[None]:
    cfg_path = host().CONFIG_PATH
    lock_path = cfg_path.with_name(f".{cfg_path.name}.lock")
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
    cfg_path = host().CONFIG_PATH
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
            cfg_path.parent.mkdir(parents=True, exist_ok=True)
            descriptor, tmp_name = tempfile.mkstemp(
                prefix=f".{cfg_path.name}.",
                suffix=".tmp",
                dir=cfg_path.parent,
            )
            tmp = Path(tmp_name)
            with os.fdopen(descriptor, "w", encoding="utf-8", newline="") as handle:
                descriptor = None
                handle.write(text)
                handle.flush()
                os.fsync(handle.fileno())
            os.replace(tmp, cfg_path)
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


def user_path(raw: str | Path) -> Path:
    path = Path(raw)
    return path if path.is_absolute() else (host().REPO_ROOT / path)


def resolve_data_root(raw: str) -> Path:
    return host().user_path(raw)


def rel(path: Path) -> str:
    root = host().REPO_ROOT
    if path.is_relative_to(root) and ".." not in path.parts:
        return str(path.relative_to(root))
    return "<外部路径>"


def fmt_mib(num_bytes: int) -> str:
    return f"{num_bytes / MB:.2f} MiB"


def format_command(argv: Sequence[str]) -> str:
    h = host()
    hidden = {
        "--data-root", "--delta-src", "--bin", "--appimagetool", "--runtime-file",
        "--font", "--ref", "--media-pak", "--engine-out", "--out", "--run-id-out",
        "--request-id", "--system-save", "--bin-dir", "--out-root",
    }
    display = []
    for index, value in enumerate(argv):
        if index == 0:
            value = "python" if value == h.sys.executable else "bash"
        elif argv[index - 1] in hidden:
            value = "<已隐藏>"
        elif value.startswith("/") or Path(value).is_absolute():
            value = Path(value).name if value.endswith((".sh", ".py")) else "<本地文件>"
        display.append(value)
    return subprocess.list2cmdline(display) if h.platform.system() == "Windows" else shlex.join(display)


def _safe_message(message: str) -> str:
    if re.search(r"(?:[a-zA-Z]:[\\/]|\\\\|(?<![\w.])/(?!/)|://)", message):
        return "[已隐藏包含本地路径或 URL 的输出]" + ("\n" if message.endswith("\n") else "")
    return message
