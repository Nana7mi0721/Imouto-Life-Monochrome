"""Six-platform ``dist/`` artifact status matrix and SHA checker."""

from __future__ import annotations

import hashlib
import json
import re
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Sequence

from . import host
from .model import Options

_SUMS_RE = re.compile(r"^([0-9a-fA-F]{64})\s+[ *]?(.+)$")


@dataclass(frozen=True)
class PlatformStatus:
    """One row of the six-platform packaging matrix."""

    key: str
    label: str
    channel: str
    ready: bool
    ready_detail: str
    state: str  # "OK" | "MISSING" | "BAD"
    artifact_name: str
    size_bytes: int
    git_sha: str
    kind_label: str
    sums_ok: bool | None
    notes: str = ""


def _sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _check_sums(sums_path: Path, target_names: Sequence[str], *, verify_hashes: bool) -> bool | None:
    if not sums_path.is_file():
        return None
    try:
        entries: dict[str, str] = {}
        for raw in sums_path.read_text(encoding="utf-8-sig", errors="replace").splitlines():
            line = raw.strip()
            if not line:
                continue
            m = _SUMS_RE.fullmatch(line)
            if not m:
                return False
            entries[m.group(2)] = m.group(1).lower()
    except OSError:
        return False
    if not all(name in entries for name in target_names):
        return False
    if not verify_hashes:
        return True
    for name in target_names:
        file_path = sums_path.parent / name
        if not file_path.is_file():
            return False
        if _sha256_file(file_path) != entries[name]:
            return False
    return True


def _read_json(path: Path) -> dict[str, Any]:
    if not path.is_file():
        return {}
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
        return data if isinstance(data, dict) else {}
    except (OSError, ValueError):
        return {}


def _manifest_sha(version: str, platform: str, repo_root: Path) -> str:
    manifest_dir = repo_root / "dist" / version / "manifests"
    if not manifest_dir.is_dir():
        return ""
    best: tuple[int, float, str] | None = None
    for path in manifest_dir.glob("*.json"):
        data = _read_json(path)
        sha = data.get("git_sha")
        plats = data.get("platforms")
        if not isinstance(sha, str) or not isinstance(plats, dict) or platform not in plats:
            continue
        info = plats[platform]
        build_no = info.get("build_number", 0) if isinstance(info, dict) else 0
        if not isinstance(build_no, int):
            build_no = 0
        try:
            mtime = path.stat().st_mtime
        except OSError:
            mtime = 0.0
        cand = (build_no, mtime, sha)
        if best is None or cand > best:
            best = cand
    return best[2] if best is not None else ""


def _ready_flags(env: dict[str, Any]) -> dict[str, tuple[bool, str]]:
    workflows = env.get("workflows") if isinstance(env.get("workflows"), dict) else {}
    github = env.get("github") if isinstance(env.get("github"), dict) else {}
    dry_probe = "auth" not in github and "repo" not in github
    auth_ok = bool(github.get("repo") and (github.get("auth") or []))
    docker = env.get("docker") if isinstance(env.get("docker"), dict) else {}
    ohos = env.get("ohos") if isinstance(env.get("ohos"), dict) else {}
    data_ok = bool(env.get("data_ok"))

    win_ok = bool(env.get("bash") and env.get("pillow") and data_ok)
    win_detail = "OK" if win_ok else "缺 Bash/Pillow/Data"

    and_ok = bool(
        env.get("bash")
        and env.get("pillow")
        and env.get("jdk")
        and env.get("android_sdk")
        and env.get("ndk_dir")
        and env.get("rust_android_target") is not False
        and env.get("android_release_keystore")
        and data_ok
    )
    and_detail = "OK" if and_ok else "缺 SDK/NDK/签名"

    ios_ok = bool(workflows.get("ios") and auth_ok and data_ok)
    ios_detail = (
        "dry-run" if dry_probe and workflows.get("ios") and data_ok
        else ("OK" if ios_ok else ("缺 Actions 凭据" if workflows.get("ios") and not auth_ok else "缺 workflow/Data"))
    )

    ohos_ok = bool(env.get("bash") and ohos.get("ready") and data_ok)
    ohos_detail = "OK" if ohos_ok else "缺 OHOS CLT/Target"

    linux_ok = bool(workflows.get("linux") and auth_ok and docker.get("daemon") and data_ok)
    if not workflows.get("linux"):
        linux_detail = "缺 workflow"
    elif dry_probe:
        linux_detail = "dry-run"
    elif not auth_ok:
        linux_detail = "缺 Actions 凭据"
    elif not docker.get("daemon"):
        linux_detail = str(docker.get("detail") or "Docker 未启动")
    else:
        linux_detail = "OK" if docker.get("image_present") else "镜像待构建"

    macos_ok = bool(workflows.get("macos") and auth_ok and data_ok)
    macos_detail = (
        "dry-run" if dry_probe and workflows.get("macos") and data_ok
        else ("OK" if macos_ok else ("缺 Actions 凭据" if workflows.get("macos") and not auth_ok else "缺 workflow/Data"))
    )

    return {
        "windows": (win_ok, win_detail),
        "android": (and_ok, and_detail),
        "ios": (ios_ok, ios_detail),
        "ohos": (ohos_ok, ohos_detail),
        "linux-ci": (linux_ok, linux_detail),
        "macos-ci": (macos_ok, macos_detail),
    }


def inspect_six_matrix(
    opts: Options,
    env_info: dict[str, Any] | None = None,
    *,
    verify_hashes: bool = False,
) -> list[PlatformStatus]:
    """Build the six-platform readiness + artifact status matrix."""
    h = host()
    env = env_info if env_info is not None else {}
    ready = _ready_flags(env)
    repo_root = h.REPO_ROOT
    ver = opts.version
    ver_dist = repo_root / "dist" / ver
    rows: list[PlatformStatus] = []

    # 1. Windows
    win_dir = ver_dist / "windows"
    win_zip = win_dir / f"ImoutoLife-{ver}-shell-windows-amd64.zip"
    win_setup = win_dir / f"ImoutoLife-{ver}-shell-windows-amd64-setup.exe"
    if win_zip.is_file():
        names = [win_zip.name] + ([win_setup.name] if win_setup.is_file() else [])
        size = win_zip.stat().st_size + (win_setup.stat().st_size if win_setup.is_file() else 0)
        sums_ok = _check_sums(win_dir / "SHA256SUMS.txt", names, verify_hashes=verify_hashes)
        rows.append(PlatformStatus(
            "windows", "Windows", "windows", *ready["windows"],
            "BAD" if sums_ok is False else "OK",
            "ZIP+NSIS" if win_setup.is_file() else "ZIP",
            size, _manifest_sha(ver, "windows", repo_root),
            "便携/安装", sums_ok,
        ))
    else:
        rows.append(PlatformStatus(
            "windows", "Windows", "windows", *ready["windows"],
            "MISSING", "-", 0, "", "便携/安装", None,
        ))

    # 2. Android
    and_dir = ver_dist / "android"
    and_apk = and_dir / f"ImoutoLife-{ver}-shell-android-arm64.apk"
    if and_apk.is_file():
        sums_ok = _check_sums(and_dir / "SHA256SUMS.txt", [and_apk.name], verify_hashes=verify_hashes)
        rows.append(PlatformStatus(
            "android", "Android", "android", *ready["android"],
            "BAD" if sums_ok is False else "OK",
            and_apk.name, and_apk.stat().st_size,
            _manifest_sha(ver, "android", repo_root),
            "正式签名 APK", sums_ok,
        ))
    else:
        rows.append(PlatformStatus(
            "android", "Android", "android", *ready["android"],
            "MISSING", "-", 0, "", "正式签名 APK", None,
        ))

    # 3. iOS
    ios_dir = ver_dist / "ios"
    ios_ipa = ios_dir / f"ImoutoLife-{ver}-shell-ios-arm64-full.ipa"
    if ios_ipa.is_file():
        sums_ok = _check_sums(ios_dir / "SHA256SUMS.txt", [ios_ipa.name], verify_hashes=verify_hashes)
        rows.append(PlatformStatus(
            "ios", "iOS", "ios", *ready["ios"],
            "BAD" if sums_ok is False else "OK",
            ios_ipa.name, ios_ipa.stat().st_size,
            _manifest_sha(ver, "ios", repo_root),
            "full IPA (未签)", sums_ok,
        ))
    else:
        rows.append(PlatformStatus(
            "ios", "iOS", "ios", *ready["ios"],
            "MISSING", "-", 0, "", "full IPA (未签)", None,
        ))

    # 4. HarmonyOS
    ohos_dir = ver_dist / "ohos"
    ohos_hap = ohos_dir / f"ImoutoLife-{ver}-shell-ohos-arm64-full-unsigned.hap"
    if ohos_hap.is_file():
        sums_ok = _check_sums(ohos_dir / "SHA256SUMS.txt", [ohos_hap.name], verify_hashes=verify_hashes)
        rows.append(PlatformStatus(
            "ohos", "HarmonyOS", "ohos", *ready["ohos"],
            "BAD" if sums_ok is False else "OK",
            ohos_hap.name, ohos_hap.stat().st_size,
            _manifest_sha(ver, "ohos", repo_root),
            "未签名 HAP", sums_ok,
        ))
    else:
        rows.append(PlatformStatus(
            "ohos", "HarmonyOS", "ohos", *ready["ohos"],
            "MISSING", "-", 0, "", "未签名 HAP", None,
        ))

    # 5. Linux (Actions -> Docker or native)
    lin_dir = ver_dist / "linux"
    if lin_dir.is_dir():
        appimg = lin_dir / f"ImoutoLife-{ver}-shell-linux-x86_64.AppImage"
        tarball = lin_dir / f"ImoutoLife-{ver}-shell-linux-x86_64.tar.gz"
        meta = _read_json(lin_dir / "package.json")
        build = meta.get("build") if isinstance(meta.get("build"), dict) else {}
        sha = str(build.get("git_sha") or meta.get("git_sha") or _manifest_sha(ver, "linux", repo_root))
        names = [p.name for p in (appimg, tarball) if p.is_file()]
        if names:
            size = sum((lin_dir / n).stat().st_size for n in names)
            sum_targets = [*names, "package.json"] if (lin_dir / "package.json").is_file() else names
            sums_ok = _check_sums(lin_dir / "SHA256SUMS.txt", sum_targets, verify_hashes=verify_hashes)
            kind = "AppImage+tar.gz" if len(names) == 2 else names[0].split(".")[-1]
            rows.append(PlatformStatus(
                "linux-ci", "Linux", "linux-ci", *ready["linux-ci"],
                "BAD" if sums_ok is False else "OK",
                kind, size, sha,
                f"glibc {build.get('glibc_required') or '?'}", sums_ok,
            ))
        else:
            rows.append(PlatformStatus(
                "linux-ci", "Linux", "linux-ci", *ready["linux-ci"],
                "MISSING", "-", 0, "", "AppImage+tar.gz", None,
            ))
    else:
        rows.append(PlatformStatus(
            "linux-ci", "Linux", "linux-ci", *ready["linux-ci"],
            "MISSING", "-", 0, "", "AppImage+tar.gz", None,
        ))

    # 6. macOS (Actions unsigned .app.zip or native DMG)
    mac_dir = ver_dist / "macos"
    if mac_dir.is_dir():
        app_zip = mac_dir / f"ImoutoLife-{ver}-shell-macos-arm64-unsigned.app.zip"
        info = _read_json(mac_dir / "build-info.json")
        pkg = _read_json(mac_dir / "package.json")
        if app_zip.is_file():
            sha = str(info.get("git_sha") or _manifest_sha(ver, "macos", repo_root))
            sum_targets = [app_zip.name, "build-info.json"] if (mac_dir / "build-info.json").is_file() else [app_zip.name]
            sums_ok = _check_sums(
                mac_dir / "SHA256SUMS.txt", sum_targets, verify_hashes=verify_hashes
            )
            linker_tag = "linker-signed" if info.get("linker_signed") else "unsigned"
            rows.append(PlatformStatus(
                "macos-ci", "macOS", "macos-ci", *ready["macos-ci"],
                "BAD" if sums_ok is False else "OK",
                ".app.zip", app_zip.stat().st_size, sha,
                f"arm64 {linker_tag}", sums_ok,
            ))
        else:
            dmg_name = pkg.get("dmg") if isinstance(pkg.get("dmg"), str) else ""
            dmg = (mac_dir / dmg_name) if dmg_name and (mac_dir / dmg_name).is_file() else None
            if dmg is None:
                dmgs = sorted(mac_dir.glob(f"ImoutoLife-{ver}-shell-macos-arm64-*.dmg"))
                dmg = dmgs[0] if dmgs else None
            if dmg is not None and dmg.is_file():
                sha = str(pkg.get("git_sha") or _manifest_sha(ver, "macos", repo_root))
                sum_targets = [dmg.name, "package.json"] if (mac_dir / "package.json").is_file() else [dmg.name]
                sums_ok = _check_sums(
                    mac_dir / "SHA256SUMS.txt", sum_targets, verify_hashes=verify_hashes
                )
                sign_tag = str(pkg.get("signing") or "unsigned")
                rows.append(PlatformStatus(
                    "macos-ci", "macOS", "macos-ci", *ready["macos-ci"],
                    "BAD" if sums_ok is False else "OK",
                    ".dmg", dmg.stat().st_size, sha,
                    f"arm64 {sign_tag}", sums_ok,
                ))
            else:
                rows.append(PlatformStatus(
                    "macos-ci", "macOS", "macos-ci", *ready["macos-ci"],
                    "MISSING", "-", 0, "", ".app.zip", None,
                ))
    else:
        rows.append(PlatformStatus(
            "macos-ci", "macOS", "macos-ci", *ready["macos-ci"],
            "MISSING", "-", 0, "", ".app.zip", None,
        ))

    return rows


def detect_sha_mismatch(rows: Sequence[PlatformStatus]) -> list[str]:
    """Return distinct short SHAs if built artifacts span more than one commit."""
    shas = sorted({r.git_sha[:7] for r in rows if r.state == "OK" and r.git_sha})
    return shas if len(shas) > 1 else []
