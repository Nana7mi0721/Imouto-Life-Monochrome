#!/usr/bin/env python3
"""Read-only toolchain, media, git, and Android signing probes for package_tui."""

from __future__ import annotations

import json
import os
import platform
import re
import shutil
import subprocess
from pathlib import Path
from typing import Any, Callable

import ios_actions

REPO_ROOT = Path(__file__).resolve().parent.parent.parent
WORK_OUT = REPO_ROOT / "work" / "out"
DELTA_REPORT_SCHEMA = "wolf-lossless-media-v2"


def _msys_to_native(value: str) -> str:
    if platform.system() != "Windows":
        return value
    match = re.match(r"^/([A-Za-z])/(.*)$", value.strip())
    if match:
        return f"{match.group(1).upper()}:/{match.group(2)}"
    return value


def _version_sort_key(text: str) -> tuple[tuple[int, int | str], ...]:
    parts = re.findall(r"\d+|[A-Za-z]+", text)
    return tuple((0, int(p)) if p.isdigit() else (1, p.lower()) for p in parts)


def _windows_drive_roots() -> list[Path]:
    roots: list[Path] = []
    if platform.system() != "Windows":
        return roots
    for letter in "CDEFGHIJKLMNOPQRSTUVWXYZ":
        cand = Path(f"{letter}:/")
        if cand.is_dir():
            roots.append(cand)
    return roots


def _user_path(raw: str | Path, repo_root: Path) -> Path:
    path = Path(raw)
    return path if path.is_absolute() else (repo_root / path)


def _default_rel(path: Path, repo_root: Path) -> str:
    try:
        return str(path.relative_to(repo_root))
    except ValueError:
        return str(path)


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


def find_android_ndk(*, repo_root: Path | None = None) -> tuple[Path | None, str]:
    root = repo_root if repo_root is not None else REPO_ROOT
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
        ndk_candidates.extend((root / "work/out/tools").glob("android-ndk*"))
    except OSError:
        pass

    valid = [p for p in ndk_candidates if _is_valid_ndk_dir(p)]
    if not valid:
        return None, ""
    best = max(valid, key=lambda p: _version_sort_key(_ndk_revision(p) or p.name))
    return best, _ndk_revision(best)


def find_godot(*, repo_root: Path | None = None) -> str | None:
    root = repo_root if repo_root is not None else REPO_ROOT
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
        root.parent
        / "Godot_v4.7.2-stable"
        / "Godot_v4.7.2-stable_win64.exe",
        root.parent.parent
        / "tools"
        / "Godot_v4.7.2-stable"
        / "Godot_v4.7.2-stable_win64.exe",
    ]
    for guess in guesses:
        if guess.is_file():
            return str(guess)
    for parent in (root.parent, Path.home() / "Downloads"):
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


def find_media_raw(*, repo_root: Path | None = None) -> Path | None:
    root = repo_root if repo_root is not None else REPO_ROOT
    for name in ("media-raw.exe", "media-raw"):
        cand = root / "target/debug" / name
        if cand.is_file():
            return cand
    return None


def find_media_pack(*, repo_root: Path | None = None) -> Path | None:
    root = repo_root if repo_root is not None else REPO_ROOT
    for name in ("media-pack.exe", "media-pack"):
        cand = root / "target/release-dist" / name
        if cand.is_file():
            return cand
    return None


def inspect_delta_status(
    version: str,
    *,
    repo_root: Path | None = None,
    schema_name: str = DELTA_REPORT_SCHEMA,
) -> dict[str, Any]:
    root_dir = repo_root if repo_root is not None else REPO_ROOT
    root = root_dir / "work/out/delta" / version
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
    if schema == schema_name and media_src.is_dir():
        info["state"] = "v2"
    else:
        info["state"] = "legacy"
    return info


def inspect_media_pak_status(
    version: str,
    delta_info: dict[str, Any] | None = None,
    *,
    repo_root: Path | None = None,
) -> dict[str, Any]:
    root = repo_root if repo_root is not None else REPO_ROOT
    delta = delta_info or inspect_delta_status(version, repo_root=root)
    godot_pak = root / "work/out/dist/godot" / version / "Data/media.pak"
    android_pak = root / "work/out/android/media.pak"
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


def find_delta_source(
    version: str,
    *,
    repo_root: Path | None = None,
) -> Path | None:
    info = inspect_delta_status(version, repo_root=repo_root)
    if info["state"] == "v2":
        return info["media_src"]
    return None


def discover_ios_engine_ipas(
    version: str,
    *,
    work_out: Path | None = None,
) -> list[Path]:
    base = work_out if work_out is not None else WORK_OUT
    candidates: list[Path] = []
    search_dirs = [
        base / "ios-actions",
        base / "dist/ios" / version,
        base / "dist/ios",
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


def inspect_github_env(*, repo_root: Path | None = None) -> dict[str, Any]:
    root = repo_root if repo_root is not None else REPO_ROOT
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
        "workflow": (root / ".github/workflows/ios-unsigned.yml").is_file(),
    }


def inspect_git_info(*, repo_root: Path | None = None) -> dict[str, Any]:
    root = repo_root if repo_root is not None else REPO_ROOT
    info: dict[str, Any] = {"branch": "?", "commit": "?", "dirty": 0}
    try:
        info["branch"] = subprocess.check_output(
            ["git", "-C", str(root), "rev-parse", "--abbrev-ref", "HEAD"],
            text=True,
            stderr=subprocess.DEVNULL,
            timeout=5,
        ).strip()
        info["commit"] = subprocess.check_output(
            ["git", "-C", str(root), "rev-parse", "--short", "HEAD"],
            text=True,
            stderr=subprocess.DEVNULL,
            timeout=5,
        ).strip()
        status = subprocess.check_output(
            ["git", "-C", str(root), "status", "--porcelain"],
            text=True,
            stderr=subprocess.DEVNULL,
            timeout=5,
        )
        info["dirty"] = len([line for line in status.splitlines() if line.strip()])
    except Exception:
        pass
    return info


def find_android_release_keystore(
    *,
    repo_root: Path | None = None,
    work_out: Path | None = None,
) -> Path | None:
    root = repo_root if repo_root is not None else REPO_ROOT
    base = work_out if work_out is not None else WORK_OUT
    raw = os.environ.get("GODOT_ANDROID_KEYSTORE_RELEASE_PATH", "").strip()
    if raw:
        candidate = _user_path(raw, root)
        if candidate.is_file():
            return candidate
    private = base / "android" / "private"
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


def load_android_release_signing(
    *,
    repo_root: Path | None = None,
    work_out: Path | None = None,
    rel_fn: Callable[[Path], str] | None = None,
) -> dict[str, str] | None:
    root = repo_root if repo_root is not None else REPO_ROOT
    base = work_out if work_out is not None else WORK_OUT
    fmt_rel = rel_fn if rel_fn is not None else (lambda p: _default_rel(p, root))
    env_path = os.environ.get("GODOT_ANDROID_KEYSTORE_RELEASE_PATH", "").strip()
    env_user = os.environ.get("GODOT_ANDROID_KEYSTORE_RELEASE_USER", "").strip()
    env_pass = os.environ.get("GODOT_ANDROID_KEYSTORE_RELEASE_PASSWORD", "")
    if env_path and env_user and env_pass:
        candidate = _user_path(env_path, root)
        if candidate.is_file():
            return {
                "path": str(candidate),
                "user": env_user,
                "password": env_pass,
                "source": "env",
            }
    keystore = find_android_release_keystore(repo_root=root, work_out=base)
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
        "source": fmt_rel(meta_path),
    }
