"""Environment and toolchain probes for all six target platforms."""

from __future__ import annotations

import os
import re
import shutil
import subprocess
from importlib import metadata
from pathlib import Path
from typing import Any

import env_probe
import ios_actions
import linux_actions
import macos_actions

from . import host
from .model import DELTA_REPORT_SCHEMA, Options


def pillow_version() -> str:
    try:
        return metadata.version("Pillow")
    except metadata.PackageNotFoundError:
        return ""


def _is_wsl_bash_shim(path_str: str) -> bool:
    h = host()
    return h.platform.system() == "Windows" and bool(h._WSL_BASH_RE.search(path_str.strip()))


def find_bash() -> str | None:
    h = host()
    candidates: list[str] = []
    for var in ("BASH_BIN", "BASH"):
        raw = os.environ.get(var, "").strip()
        if raw:
            candidates.append(env_probe._msys_to_native(raw))
    if h.platform.system() == "Windows":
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
    if h.platform.system() != "Windows":
        for candidate in ("/bin/bash", "/usr/bin/bash"):
            if Path(candidate).is_file():
                return candidate
    return None


def to_posix_path(value: str | Path) -> str:
    """Convert a Windows path to the Git-Bash spelling when needed."""
    text = str(value)
    if host().platform.system() != "Windows":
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
        return host().to_posix_path(path)
    return str(value).replace("\\", "/")


def find_makensis() -> str | None:
    h = host()
    env_bin = env_probe._msys_to_native(os.environ.get("MAKENSIS_BIN", "").strip())
    if env_bin and Path(env_bin).is_file():
        return env_bin
    bundled = sorted(
        (h.REPO_ROOT / "work/out/tools").glob("nsis-*/nsis-*/makensis.exe"),
        key=lambda p: env_probe._version_sort_key(str(p)),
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
    h = host()
    candidates: list[Path] = []
    for var in ("JAVA_HOME", "JAVA21_HOME", "JAVA17_HOME"):
        raw = os.environ.get(var, "").strip()
        if raw:
            candidates.append(Path(env_probe._msys_to_native(raw)))
    if h.platform.system() == "Windows":
        search_roots: list[Path] = []
        for var in ("ProgramW6432", "PROGRAMFILES"):
            val = os.environ.get(var, "").strip()
            if val:
                search_roots.append(Path(val))
        for drive in env_probe._windows_drive_roots():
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


def find_android_ndk() -> tuple[Path | None, str]:
    return env_probe.find_android_ndk(repo_root=host().REPO_ROOT)


def find_media_raw() -> Path | None:
    return env_probe.find_media_raw(repo_root=host().REPO_ROOT)


def find_media_pack() -> Path | None:
    return env_probe.find_media_pack(repo_root=host().REPO_ROOT)


def inspect_delta_status(version: str) -> dict[str, Any]:
    return env_probe.inspect_delta_status(
        version, repo_root=host().REPO_ROOT, schema_name=DELTA_REPORT_SCHEMA
    )


def inspect_media_pak_status(
    version: str, delta_info: dict[str, Any] | None = None
) -> dict[str, Any]:
    return env_probe.inspect_media_pak_status(
        version, delta_info=delta_info, repo_root=host().REPO_ROOT
    )


def find_delta_source(version: str) -> Path | None:
    return env_probe.find_delta_source(version, repo_root=host().REPO_ROOT)


def discover_ios_engine_ipas(version: str) -> list[Path]:
    return env_probe.discover_ios_engine_ipas(version, work_out=host().WORK_OUT)


def inspect_github_env() -> dict[str, Any]:
    return env_probe.inspect_github_env(repo_root=host().REPO_ROOT)


def inspect_git_info() -> dict[str, Any]:
    return env_probe.inspect_git_info(repo_root=host().REPO_ROOT)


def packaged_data_root(version: str) -> Path | None:
    data = (
        host().REPO_ROOT
        / "dist"
        / version
        / "windows"
        / f"ImoutoLife-{version}-shell-windows-amd64"
        / "Data"
    )
    if (data / "BasicData").is_dir() and (data / "media.pak").is_file():
        return data
    return None


def data_root_ok(raw: str) -> bool:
    return (host().resolve_data_root(raw) / "BasicData").is_dir()


def injection_data_root(opts: Options) -> Path:
    data = host().resolve_data_root(opts.data_root)
    if (data / "media.pak").is_file():
        return data
    packaged = host().packaged_data_root(opts.version)
    if packaged is not None:
        return packaged
    return data


def find_reusable_media_pak(version: str, opts: Options) -> Path | None:
    """Locate a fresh local lossless media.pak to avoid re-packing across platforms."""
    h = host()
    raw_pak = h.resolve_data_root(opts.data_root) / "media.pak"
    if raw_pak.is_file():
        return raw_pak
    status = h.inspect_media_pak_status(version)
    for platform_name in ("windows", "android"):
        if status[f"{platform_name}_exists"] and not status[f"{platform_name}_stale_vs_v2"]:
            path = status[f"{platform_name}_pak"]
            if opts.batch is None or opts.batch.permits_cached_media(path):
                return path
    return None


def find_ios_font(opts: Options) -> Path | None:
    h = host()
    if opts.ios_font:
        candidate = h.user_path(opts.ios_font)
        return candidate if candidate.is_file() else None
    default = h.WORK_OUT / "ios-fonts" / "NotoSansCJKsc-Bold.otf"
    if default.is_file():
        return default
    return None


def find_android_release_keystore() -> Path | None:
    h = host()
    return env_probe.find_android_release_keystore(
        repo_root=h.REPO_ROOT, work_out=h.WORK_OUT
    )


def load_android_release_signing() -> dict[str, str] | None:
    h = host()
    return env_probe.load_android_release_signing(
        repo_root=h.REPO_ROOT, work_out=h.WORK_OUT, rel_fn=h.rel
    )


def inspect_docker_env(*, probe: bool = True) -> dict[str, Any]:
    """Probe Docker CLI, daemon status, and the minimal Linux packager image."""
    docker = shutil.which("docker")
    info: dict[str, Any] = {
        "cli": bool(docker),
        "daemon": False,
        "version": "",
        "image": linux_actions.DEFAULT_IMAGE,
        "image_present": False,
        "detail": "",
    }
    if not docker:
        info["detail"] = "未安装 Docker CLI"
        return info
    if not probe:
        info["detail"] = "dry-run 未探测 daemon"
        return info
    env = os.environ.copy()
    env["MSYS_NO_PATHCONV"] = "1"
    try:
        ver_proc = subprocess.run(
            [docker, "info", "--format", "{{.ServerVersion}}"],
            capture_output=True,
            text=True,
            timeout=6,
            env=env,
            check=False,
        )
    except (OSError, subprocess.TimeoutExpired):
        info["detail"] = "Docker daemon 探测超时"
        return info
    if ver_proc.returncode != 0:
        info["detail"] = "Docker Desktop 未启动"
        return info
    info["daemon"] = True
    info["version"] = ver_proc.stdout.strip()
    try:
        img_proc = subprocess.run(
            [docker, "image", "inspect", linux_actions.DEFAULT_IMAGE],
            capture_output=True,
            text=True,
            timeout=6,
            env=env,
            check=False,
        )
        info["image_present"] = img_proc.returncode == 0
    except (OSError, subprocess.TimeoutExpired):
        info["image_present"] = False
    info["detail"] = (
        f"Docker {info['version']} | 镜像 {'OK' if info['image_present'] else '待构建'}"
    )
    return info


def inspect_ohos_env() -> dict[str, Any]:
    """Probe HarmonyOS Command Line Tools and Rust OHOS target readiness."""
    h = host()
    target = h.rust_target_installed("aarch64-unknown-linux-ohos")
    clt_candidates = [
        os.environ.get("DEVECO_SDK_HOME", "").strip(),
        os.environ.get("OHOS_SDK_HOME", "").strip(),
        os.environ.get("DEVECO_HOME", "").strip(),
    ]
    if h.platform.system() == "Windows":
        for drive in env_probe._windows_drive_roots():
            clt_candidates.append(str(drive / "Program/Huawei/command-line-tools"))
    sdk_dir: Path | None = None
    for raw in clt_candidates:
        if not raw:
            continue
        p = Path(env_probe._msys_to_native(raw))
        if p.is_dir():
            sdk_dir = p
            break
    hvigor = os.environ.get("HVIGOR_HOME", "").strip()
    hvigor_ok = bool(hvigor and Path(env_probe._msys_to_native(hvigor)).is_dir())
    if not hvigor_ok and sdk_dir is not None:
        hvigor_ok = (sdk_dir / "hvigor").is_dir() or (sdk_dir.parent.parent / "hvigor").is_dir()
    return {
        "rust_target": target,
        "sdk_dir": sdk_dir,
        "hvigor_ok": hvigor_ok,
        "ready": bool(target is True and sdk_dir is not None),
    }


def inspect_actions_workflows() -> dict[str, bool]:
    wf_dir = host().REPO_ROOT / ".github" / "workflows"
    return {
        "ios": (wf_dir / ios_actions.WORKFLOW_FILE).is_file(),
        "linux": (wf_dir / linux_actions.WORKFLOW_FILE).is_file(),
        "macos": (wf_dir / macos_actions.WORKFLOW_FILE).is_file(),
    }


def collect_environment(opts: Options) -> dict[str, Any]:
    h = host()
    delta = h.inspect_delta_status(opts.version)
    pak = h.inspect_media_pak_status(opts.version, delta)
    ndk_dir, ndk_rev = h.find_android_ndk()
    makensis = h.find_makensis()
    nsis_ok, nsis_detail = h.check_nsis_health(makensis)
    workflows = inspect_actions_workflows()
    return {
        "git": h.inspect_git_info(),
        "bash": h.find_bash(),
        "makensis": makensis,
        "nsis_ok": nsis_ok,
        "nsis_detail": nsis_detail,
        "jdk": h.find_jdk(),
        "android_sdk": h.find_android_sdk(),
        "ndk_dir": ndk_dir,
        "ndk_rev": ndk_rev,
        "rust_android_target": h.rust_target_installed("aarch64-linux-android"),
        "android_release_keystore": h.find_android_release_keystore(),
        "android_release_signing": None if opts.dry_run else h.load_android_release_signing(),
        "pillow": h.pillow_version(),
        "data_path": h.resolve_data_root(opts.data_root),
        "data_ok": h.data_root_ok(opts.data_root),
        "retail_save_ok": (h.WORK_OUT / "retail_saves/System.sav").is_file(),
        "media_raw": h.find_media_raw(),
        "media_pack": h.find_media_pack(),
        "delta": delta,
        "pak": pak,
        "github": (
            {"workflow": workflows["ios"]}
            if opts.dry_run
            else h.inspect_github_env()
        ),
        "workflows": workflows,
        "docker": inspect_docker_env(probe=not opts.dry_run),
        "ohos": inspect_ohos_env(),
        "rayburst": ios_actions.inspect_rayburst(h.REPO_ROOT, probe=not opts.dry_run),
        "ios_ipas": h.discover_ios_engine_ipas(opts.version),
        "ios_font": h.find_ios_font(opts),
    }
