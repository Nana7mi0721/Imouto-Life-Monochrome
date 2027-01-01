#!/usr/bin/env python3
"""Release artifact specification and verification helpers for package_tui."""

from __future__ import annotations

import hashlib
import json
import os
import platform
import re
import shutil
import struct
import subprocess
import sys
import zipfile
from dataclasses import dataclass
from pathlib import Path
from types import SimpleNamespace
from typing import Any, Callable, Iterable, Sequence

REPO_ROOT = Path(__file__).resolve().parent.parent.parent
MB = 1024.0 * 1024.0
CHECKSUM_RE = re.compile(r"^([0-9a-fA-F]{64}) (?: |\*)(.+)$")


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


def _default_rel(path: Path, repo_root: Path) -> str:
    try:
        return str(path.relative_to(repo_root))
    except ValueError:
        return str(path)


DESKTOP = ("macos", "linux")


def source_sha(opts: Any, root: Path) -> str:
    sha = getattr(getattr(opts, "identity", None), "git_sha", None) or getattr(opts, "source_sha", "")
    if not sha:
        import build_manifest

        sha = build_manifest.git_sha(root, clean=False)
    if not re.fullmatch("[0-9a-f]{40}", sha):
        raise ValueError("需要完整的 Git 提交 SHA")
    return sha


def macos_options(opts: Any):
    import macos_bundle

    flags = ["--sign", getattr(opts, "macos_sign", "unsigned")]
    if getattr(opts, "macos_notarize", False):
        flags.append("--notarize")
    number = getattr(opts, "macos_build_number", "")
    if number:
        flags.extend(["--build-number", str(number)])
    return macos_bundle.arguments(["package", "--version", opts.version, *flags])


def linux_input(opts: Any, key: str, root: Path) -> Path | None:
    import linux_bundle

    env = {
        "appimagetool": "APPIMAGETOOL",
        "runtime_file": "APPIMAGETOOL_RUNTIME_FILE",
        "binary": "IMOUTO_LINUX_BINARY",
        "system_save": "IMOUTO_SYSTEM_SAVE",
    }
    value = getattr(opts, "linux_" + key, None)
    if value is None and key in {"binary", "system_save"}:
        value = getattr(opts, key, None)
    if value is None:
        value = os.environ.get(env[key])
    if value is None:
        return None
    if not value or any(ord(ch) < 32 for ch in str(value)):
        raise ValueError("Linux 工具路径无效")
    return linux_bundle.absolute(root / value)


def desktop_specs(name: str, opts: Any, root: Path) -> list[Artifact]:
    version = opts.version
    dist = root / "dist"
    if name == "macos":
        mac = macos_options(opts)
        mode = mac.sign + ("-notarized" if mac.notarize else "")
        base = dist / version / "macos"
        files = [Artifact(base / "ImoutoLife.app", "app"),
                 Artifact(base / f"ImoutoLife-{version}-shell-macos-arm64-{mode}.dmg", "dmg")]
    elif name == "linux":
        import linux_bundle

        sha = source_sha(opts, root)
        build_id = f"imouto/{sha}/{version}/"
        if not linux_bundle.SOURCE.fullmatch(build_id):
            raise ValueError("Linux 版本须为 X.Y.Z 或 X.Y.Z-rcN")
        base = dist / version / "linux"
        _, image, archive = linux_bundle.names(build_id)
        files = [Artifact(base / image, "appimage"), Artifact(base / archive, "tar.gz")]
    else:
        raise ValueError("未知桌面平台")
    return [*files, Artifact(base / "package.json", "receipt"),
            Artifact(base / "SHA256SUMS.txt", "checksums")]


RETAIL_SYSTEM_SAV_SHA256 = "aaf62fc54c1df1ee63f3e5338b05ec349476346ec1a42b532c8cba0e3b3d888d"
OHOS_REQUIRED_ORIENTATION = "auto_rotation_landscape"
OHOS_NATIVE_SO = "libs/arm64-v8a/libwolf_shell.so"
OHOS_MODULE_JSON = "module.json"
OHOS_RAWFILE_PREFIX = "resources/rawfile/wolf_data/"
OHOS_MANIFEST_ENTRY = "resources/rawfile/wolf_data/_wolf_manifest.txt"
OHOS_STAMP_ENTRY = "resources/rawfile/wolf_data/_wolf_stamp.txt"
OHOS_SYSTEM_SAV_ENTRY = "resources/rawfile/wolf_data/Save/System.sav"
OHOS_META_FILES = frozenset({"_wolf_manifest.txt", "_wolf_stamp.txt"})
OHOS_SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
OHOS_FORBIDDEN_SAVE_RE = re.compile(
    r"^(?:savedata.*\.sav|.*\.sav\..*|_bg_resume\.sav)$",
    re.IGNORECASE,
)


def _validate_ohos_rel_path(rel_path: str) -> str | None:
    if not rel_path or rel_path != rel_path.strip():
        return f"invalid staging path: {rel_path!r}"
    if any(ord(ch) < 0x20 or ord(ch) == 0x7F for ch in rel_path):
        return f"control character in staging path: {rel_path!r}"
    if rel_path.startswith("/") or "\\" in rel_path or ":" in rel_path:
        return f"forbidden separator in staging path: {rel_path!r}"
    if any(seg in ("", ".", "..") for seg in rel_path.split("/")):
        return f"invalid segment in staging path: {rel_path!r}"
    return None


def verify_ohos_hap(hap_path: Path) -> list[str]:
    """Verify OHOS HAP archive integrity, required entries, and manifest/stamp consistency."""
    errors: list[str] = []
    if not hap_path.is_file() or hap_path.is_symlink():
        return [f"missing or symlink HAP: {hap_path}"]
    try:
        with zipfile.ZipFile(hap_path) as archive:
            bad_member = archive.testzip()
            if bad_member is not None:
                errors.append(f"corrupt ZIP entry: {bad_member}")
            entries = {
                info.filename.replace("\\", "/"): info
                for info in archive.infolist()
                if not info.filename.endswith("/")
            }

            so_info = entries.get(OHOS_NATIVE_SO)
            if so_info is None or so_info.file_size <= 0:
                errors.append(f"missing non-empty {OHOS_NATIVE_SO}")
            else:
                with archive.open(so_info) as stream:
                    hdr = stream.read(20)
                if len(hdr) < 20 or hdr[:4] != b"\x7fELF" or hdr[4] != 2 or hdr[5] not in (1, 2):
                    errors.append(f"{OHOS_NATIVE_SO} is not a 64-bit ELF binary")
                else:
                    endian = "<" if hdr[5] == 1 else ">"
                    if struct.unpack_from(f"{endian}H", hdr, 18)[0] != 183:
                        errors.append(f"{OHOS_NATIVE_SO} is not AArch64")

            module_info = entries.get(OHOS_MODULE_JSON)
            if module_info is None or module_info.file_size <= 0:
                errors.append(f"missing non-empty {OHOS_MODULE_JSON}")
            else:
                try:
                    module_doc = json.loads(archive.read(module_info).decode("utf-8"))
                except Exception as exc:
                    errors.append(f"invalid {OHOS_MODULE_JSON}: {exc}")
                else:
                    module_obj = module_doc.get("module") if isinstance(module_doc, dict) else None
                    abilities = module_obj.get("abilities") if isinstance(module_obj, dict) else None
                    if not isinstance(abilities, list) or not abilities:
                        errors.append(f"{OHOS_MODULE_JSON} missing non-empty module.abilities")
                    else:
                        main_element = module_obj.get("mainElement")
                        has_landscape = False
                        main_ability_found = False
                        if not isinstance(main_element, str) or not main_element.strip():
                            errors.append(f"{OHOS_MODULE_JSON} missing non-empty module.mainElement")
                        for ability in abilities:
                            if not isinstance(ability, dict):
                                continue
                            orientation = ability.get("orientation")
                            if isinstance(orientation, str):
                                if "portrait" in orientation.lower():
                                    errors.append(
                                        f"{OHOS_MODULE_JSON} ability {ability.get('name')!r} "
                                        f"has forbidden portrait orientation: {orientation!r}"
                                    )
                                if orientation == OHOS_REQUIRED_ORIENTATION:
                                    has_landscape = True
                            if isinstance(main_element, str) and main_element.strip() and ability.get("name") == main_element:
                                main_ability_found = True
                                if orientation != OHOS_REQUIRED_ORIENTATION:
                                    errors.append(
                                        f"{OHOS_MODULE_JSON} main ability {main_element!r} must set "
                                        f"orientation={OHOS_REQUIRED_ORIENTATION!r} (got {orientation!r})"
                                    )
                        if isinstance(main_element, str) and main_element.strip() and not main_ability_found:
                            errors.append(
                                f"{OHOS_MODULE_JSON} mainElement {main_element!r} not found in module.abilities"
                            )
                        if not has_landscape:
                            errors.append(f"{OHOS_MODULE_JSON} missing orientation={OHOS_REQUIRED_ORIENTATION}")

            sys_info = entries.get(OHOS_SYSTEM_SAV_ENTRY)
            if sys_info is None or sys_info.file_size <= 0:
                errors.append(f"missing non-empty {OHOS_SYSTEM_SAV_ENTRY}")
            else:
                sys_digest = hashlib.sha256()
                with archive.open(sys_info) as stream:
                    for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                        sys_digest.update(chunk)
                actual_sys_sha = sys_digest.hexdigest()
                if actual_sys_sha != RETAIL_SYSTEM_SAV_SHA256:
                    errors.append(
                        f"{OHOS_SYSTEM_SAV_ENTRY} SHA-256 mismatch: "
                        f"{actual_sys_sha} != {RETAIL_SYSTEM_SAV_SHA256}"
                    )

            for name in sorted(entries):
                if not name.startswith(OHOS_RAWFILE_PREFIX):
                    continue
                rel_in_data = name[len(OHOS_RAWFILE_PREFIX) :]
                base = rel_in_data.rsplit("/", 1)[-1]
                if (
                    OHOS_FORBIDDEN_SAVE_RE.match(base)
                    or base.casefold().endswith(".prev")
                    or (base.casefold().endswith(".sav") and base.casefold() != "system.sav")
                    or (rel_in_data.casefold().startswith("save/") and rel_in_data != "Save/System.sav")
                ):
                    errors.append(f"forbidden save artifact in HAP: {name}")

            manifest_rels: list[str] | None = None
            manifest_info = entries.get(OHOS_MANIFEST_ENTRY)
            if manifest_info is None or manifest_info.file_size <= 0:
                errors.append(f"missing non-empty {OHOS_MANIFEST_ENTRY}")
            else:
                try:
                    text = archive.read(manifest_info).decode("utf-8")
                except UnicodeDecodeError as exc:
                    errors.append(f"invalid UTF-8 in {OHOS_MANIFEST_ENTRY}: {exc}")
                else:
                    seen: set[str] = set()
                    parsed: list[str] = []
                    ok = True
                    for lineno, raw_line in enumerate(text.splitlines(), 1):
                        rel_path = raw_line.strip()
                        if not rel_path:
                            continue
                        err = _validate_ohos_rel_path(rel_path)
                        if err is not None:
                            errors.append(f"{OHOS_MANIFEST_ENTRY}:{lineno}: {err}")
                            ok = False
                            continue
                        if rel_path in OHOS_META_FILES:
                            errors.append(f"{OHOS_MANIFEST_ENTRY}:{lineno}: forbidden meta entry: {rel_path}")
                            ok = False
                            continue
                        if rel_path in seen:
                            errors.append(f"{OHOS_MANIFEST_ENTRY}:{lineno}: duplicate entry: {rel_path}")
                            ok = False
                            continue
                        seen.add(rel_path)
                        parsed.append(rel_path)
                        if f"{OHOS_RAWFILE_PREFIX}{rel_path}" not in entries:
                            errors.append(f"{OHOS_MANIFEST_ENTRY}:{lineno}: missing HAP entry for {rel_path}")
                            ok = False
                    if not parsed:
                        errors.append(f"{OHOS_MANIFEST_ENTRY} contains no file entries")
                        ok = False
                    else:
                        if "Save/System.sav" not in seen:
                            errors.append(f"{OHOS_MANIFEST_ENTRY} missing Save/System.sav")
                        for name in sorted(entries):
                            if not name.startswith(OHOS_RAWFILE_PREFIX):
                                continue
                            rel_in_data = name[len(OHOS_RAWFILE_PREFIX) :]
                            if rel_in_data in OHOS_META_FILES:
                                continue
                            if rel_in_data not in seen:
                                errors.append(f"undeclared asset in HAP: {name}")
                    if ok:
                        manifest_rels = sorted(parsed)

            stamp_info = entries.get(OHOS_STAMP_ENTRY)
            if stamp_info is None or stamp_info.file_size <= 0:
                errors.append(f"missing non-empty {OHOS_STAMP_ENTRY}")
            else:
                try:
                    stamp_text = archive.read(stamp_info).decode("utf-8")
                except UnicodeDecodeError as exc:
                    errors.append(f"invalid UTF-8 in {OHOS_STAMP_ENTRY}: {exc}")
                else:
                    stamp_body = stamp_text[:-1] if stamp_text.endswith("\n") else stamp_text
                    if OHOS_SHA256_RE.fullmatch(stamp_body) is None:
                        errors.append(f"{OHOS_STAMP_ENTRY} is not a single 64-hex SHA-256 line")
                    elif manifest_rels is not None:
                        digest = hashlib.sha256()
                        for rel_path in manifest_rels:
                            info = entries[f"{OHOS_RAWFILE_PREFIX}{rel_path}"]
                            digest.update(rel_path.encode("utf-8"))
                            digest.update(b"\0")
                            with archive.open(info) as stream:
                                for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                                    digest.update(chunk)
                            digest.update(b"\0")
                        expected = digest.hexdigest()
                        if stamp_body != expected:
                            errors.append(
                                f"{OHOS_STAMP_ENTRY} digest mismatch: stamp={stamp_body[:12]}, expected={expected[:12]}"
                            )
    except (OSError, RuntimeError, zipfile.BadZipFile) as exc:
        errors.append(f"invalid HAP archive: {exc}")
    return errors


def archive_specs(
    profile_name: str,
    version: str,
    *,
    repo_root: Path | None = None,
    source_sha: str | None = None,
    macos_sign: str = "unsigned",
    macos_build_number: str = "",
    macos_notarize: bool = False,
) -> list[Artifact]:
    """Return expected files for one profile.

    Desktop callers may pin ``source_sha`` and macOS signing fields explicitly.
    The defaults retain the existing version-only archive API.
    """
    root = repo_root if repo_root is not None else REPO_ROOT
    dist = root / "dist"
    specs: list[Artifact] = []
    if profile_name in DESKTOP:
        opts = SimpleNamespace(
            version=version,
            source_sha=source_sha or "",
            macos_sign=macos_sign,
            macos_build_number=macos_build_number,
            macos_notarize=macos_notarize,
        )
        return desktop_specs(profile_name, opts, root)
    if profile_name == "cli":
        base = dist / version / "cli"
        specs.extend(
            [
                Artifact(base / "wolf-cli.exe", "pe"),
                Artifact(base / "README.txt", "text"),
                Artifact(base / "Play-ImoutoLife.cmd", "text"),
                Artifact(base / "checksums.txt", "checksums"),
            ]
        )
    elif profile_name == "windows":
        base = dist / version / "windows"
        stem = f"ImoutoLife-{version}-shell-windows-amd64"
        specs.extend(
            [
                Artifact(base / stem / "Imouto Life.exe", "pe"),
                Artifact(base / stem / "Data/Save/System.sav", "any"),
                Artifact(base / f"{stem}.zip", "zip"),
                Artifact(base / f"{stem}-setup.exe", "pe", required=False),
                Artifact(base / "SHA256SUMS.txt", "checksums"),
            ]
        )
    elif profile_name == "android":
        base = dist / version / "android"
        specs.extend(
            [
                Artifact(base / f"ImoutoLife-{version}-shell-android-arm64.apk", "zip"),
                Artifact(base / "SHA256SUMS.txt", "checksums"),
            ]
        )
    elif profile_name in ("ohos", "harmony"):
        base = dist / version / "ohos"
        specs.extend(
            [
                Artifact(
                    base / f"ImoutoLife-{version}-shell-ohos-arm64-full-unsigned.hap",
                    "hap",
                ),
                Artifact(base / "SHA256SUMS.txt", "checksums"),
            ]
        )
    elif profile_name == "ios":
        base = dist / version / "ios"
        specs.extend(
            [
                Artifact(
                    base / f"ImoutoLife-{version}-shell-ios-arm64-full.ipa",
                    "zip",
                ),
                Artifact(base / "SHA256SUMS.txt", "checksums"),
            ]
        )
    return specs


def specs_for_profiles(
    profile_names: Iterable[str],
    opts: Any,
    ios_output: Path | None = None,
    *,
    repo_root: Path | None = None,
    expected_ios_output_fn: Callable[..., Path] | None = None,
) -> list[Artifact]:
    root = repo_root if repo_root is not None else REPO_ROOT
    specs: list[Artifact] = []
    for name in profile_names:
        if name in DESKTOP:
            specs.extend(desktop_specs(name, opts, root))
        elif name == "ios-inject":
            if ios_output is not None:
                target = ios_output
            elif expected_ios_output_fn is not None:
                target = expected_ios_output_fn(opts, "ios-inject")
            else:
                raise ValueError("expected_ios_output_fn is required for ios-inject")
            specs.append(Artifact(target, "zip"))
            specs.append(Artifact(target.parent / "SHA256SUMS.txt", "checksums"))
        elif name == "ios" and getattr(opts, "ios_out", ""):
            if expected_ios_output_fn is None:
                raise ValueError("expected_ios_output_fn is required for custom ios_out")
            output = expected_ios_output_fn(opts, "ios")
            specs.append(Artifact(output, "zip"))
            specs.append(Artifact(output.parent / "SHA256SUMS.txt", "checksums"))
        else:
            specs.extend(archive_specs(name, opts.version, repo_root=root))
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
    elif kind in ("zip", "apk", "ipa", "hap"):
        if not head.startswith(b"PK"):
            return False, "不是 ZIP 容器（缺少 PK 头）"
    elif kind == "appimage" and head != b"\x7fELF":
        return False, "AppImage 缺少 ELF 文件头"
    elif kind == "tar.gz" and not head.startswith(b"\x1f\x8b"):
        return False, "便携包缺少 gzip 文件头"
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


def verify_checksums(
    path: Path,
    summary: CheckSummary,
    *,
    repo_root: Path | None = None,
    rel_fn: Callable[[Path], str] | None = None,
    required: Iterable[str] = (),
) -> bool:
    root = repo_root if repo_root is not None else REPO_ROOT
    fmt_rel = rel_fn if rel_fn is not None else (lambda p: _default_rel(p, root))
    base = path.parent.resolve()
    ok = True
    try:
        lines = path.read_text(encoding="utf-8-sig", errors="replace").splitlines()
    except OSError as exc:
        print(f"  FAIL {fmt_rel(path)}: 无法读取校验和文件: {exc}")
        summary.failed += 1
        return False
    entries = 0
    listed: set[str] = set()
    for line_no, line in enumerate(lines, 1):
        line = line.rstrip()
        if not line or line.lstrip().startswith("#"):
            continue
        match = CHECKSUM_RE.match(line)
        if not match:
            print(f"  FAIL {fmt_rel(path)}:{line_no}: 无法解析校验和行")
            summary.failed += 1
            ok = False
            continue
        expected, name = match.groups()
        name = name.strip()
        if (not name or "\0" in name or Path(name).is_absolute() or ".." in Path(name).parts
                or name in listed or "\\" in name or ":" in name):
            print(f"  FAIL {fmt_rel(path)}:{line_no}: 非法路径 {name!r}")
            summary.failed += 1
            ok = False
            continue
        listed.add(name)
        target = (base / name).resolve()
        if base != target and base not in target.parents:
            print(f"  FAIL {fmt_rel(path)}:{line_no}: 路径逃逸 {name!r}")
            summary.failed += 1
            ok = False
            continue
        if not target.is_file():
            print(f"  FAIL {fmt_rel(path)}:{line_no}: 缺少 {name}")
            summary.failed += 1
            ok = False
            continue
        try:
            actual = hash_file(target)
        except OSError as exc:
            print(f"  FAIL {fmt_rel(target)}: 无法读取: {exc}")
            summary.failed += 1
            ok = False
            continue
        summary.hashed += 1
        if actual.lower() != expected.lower():
            print(f"  FAIL {fmt_rel(target)}: SHA-256 不匹配")
            summary.failed += 1
            ok = False
        entries += 1
    if not listed and ok:
        print(f"  FAIL {fmt_rel(path)}: 没有校验和条目")
        summary.failed += 1
        ok = False
    for missing in sorted(set(required) - listed):
        print(f"  FAIL {fmt_rel(path)}: 未列入 SHA-256 清单 {missing}")
        summary.failed += 1
        ok = False
    if ok:
        print(f"  OK   {fmt_rel(path)} ({entries} 条)")
    return ok


def verify_specs(
    specs: Sequence[Artifact],
    strict: bool,
    *,
    repo_root: Path | None = None,
    rel_fn: Callable[[Path], str] | None = None,
) -> CheckSummary:
    root = repo_root if repo_root is not None else REPO_ROOT
    fmt_rel = rel_fn if rel_fn is not None else (lambda p: _default_rel(p, root))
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
            print(f"  {label} {fmt_rel(spec.path)}: 不存在")
            if spec.required and strict:
                summary.failed += 1
            continue
        if spec.kind == "app" and spec.path.is_dir() and not spec.path.is_symlink():
            print(f"  DIR  {fmt_rel(spec.path)} (待检查 Bundle)")
            continue
        if not spec.path.is_file() or spec.path.is_symlink():
            print(f"  FAIL {fmt_rel(spec.path)}: 不是普通文件")
            summary.failed += 1
            continue
        okay, detail = check_magic(spec.path, spec.kind)
        size_mib = spec.path.stat().st_size / MB
        if okay and spec.kind == "hap":
            hap_errors = verify_ohos_hap(spec.path)
            if hap_errors:
                okay = False
                detail = "; ".join(hap_errors[:3])
        if okay:
            il_note = ""
            if spec.kind == "pe" and spec.path.name.endswith("-setup.exe"):
                if check_low_integrity(spec.path):
                    il_note = " [WARN: Low IL]"
            print(f"  OK   {fmt_rel(spec.path)} ({size_mib:.1f} MiB){il_note}")
        else:
            print(f"  FAIL {fmt_rel(spec.path)} ({size_mib:.1f} MiB): {detail}")
            summary.failed += 1
    for path in checksum_files:
        if not path.is_file() or path.is_symlink():
            summary.missing += 1
            mandatory = strict or path.parent.exists() or path.is_symlink()
            print(f"  {'FAIL' if mandatory else 'MISS'} {fmt_rel(path)}: 缺失普通校验和文件")
            if mandatory:
                summary.failed += 1
            continue
        required = [s.path.name for s in specs if s.path.parent == path.parent
                    and s.kind not in ("app", "checksums") and (s.required or s.path.exists())]
        verify_checksums(path, summary, repo_root=root, rel_fn=fmt_rel, required=required)
    return summary


def desktop_audit_args(name: str, opts: Any, root: Path) -> list[str]:
    folder = desktop_specs(name, opts, root)[0].path.parent
    data_value = Path(getattr(opts, "data_root", "work/Data"))
    data = data_value if data_value.is_absolute() else root / data_value
    build_id = f"imouto/{source_sha(opts, root)}/{opts.version}/"
    args = ["--platform", name + "-shell", "--expected-build-id", build_id,
            "--expected-version", opts.version, "--data-root", str(data), "--check-source"]
    if name == "linux":
        runtime = linux_input(opts, "runtime_file", root)
        if not runtime or not runtime.is_file() or runtime.is_symlink():
            raise ValueError("缺失可信 --linux-runtime-file 或 APPIMAGETOOL_RUNTIME_FILE")
        args.extend(["--dist", str(folder), "--runtime-file", str(runtime)])
        binary = linux_input(opts, "binary", root)
        if binary is not None:
            if not binary.is_file() or binary.is_symlink():
                raise ValueError("缺失可信 Linux wolf-shell binary")
            args.extend(["--linux-binary", str(binary)])
        system_save = linux_input(opts, "system_save", root)
        if system_save is None:
            fallback = root / "work/out/retail_saves/System.sav"
            if fallback.is_file() and not fallback.is_symlink():
                system_save = fallback
            else:
                fallback = data / "Save/System.sav"
                if fallback.is_file() and not fallback.is_symlink():
                    system_save = fallback
        if system_save is None or not system_save.is_file() or system_save.is_symlink():
            raise ValueError("缺失可信零售 System.sav")
        args.extend(["--system-save", str(system_save)])
    else:
        mac = macos_options(opts)
        args.extend(["--dist", str(folder / "ImoutoLife.app"),
                     "--macos-receipt", str(folder / "package.json"),
                     "--macos-build-number", mac.build_number, "--macos-sign", mac.sign])
        if mac.notarize:
            args.append("--macos-notarize")
    return args


def run_release_audit_for_profiles(
    profile_names: Sequence[str],
    opts: Any,
    *,
    strict: bool,
    repo_root: Path | None = None,
    rel_fn: Callable[[Path], str] | None = None,
    expected_ios_output_fn: Callable[..., Path] | None = None,
) -> int:
    root = repo_root if repo_root is not None else REPO_ROOT
    fmt_rel = rel_fn if rel_fn is not None else (lambda p: _default_rel(p, root))
    audit_tool = root / "tools/release_audit.py"
    if not audit_tool.is_file() and set(profile_names) - {"cli", "media-stage"}:
        print("  FAIL 缺少 tools/release_audit.py")
        return 1
    dist = root / "dist"
    version = opts.version
    audit_jobs: list[tuple[str, list[str]]] = []

    failures = 0
    if "windows" in profile_names:
        win_dir = dist / version / "windows"
        if strict or os.path.lexists(win_dir):
            audit_jobs.append(
                (
                    f"windows ({fmt_rel(win_dir)})",
                    ["--dist", str(win_dir), "--platform", "windows-archive"],
                )
            )

    if "android" in profile_names:
        and_dir = dist / version / "android"
        if strict or os.path.lexists(and_dir):
            audit_jobs.append(
                (
                    f"android ({fmt_rel(and_dir)})",
                    ["--dist", str(and_dir), "--platform", "android-shell", "--verify-android-signing"],
                )
            )

    if "ohos" in profile_names or "harmony" in profile_names:
        ohos_dir = dist / version / "ohos"
        if strict or os.path.lexists(ohos_dir):
            audit_jobs.append(
                (
                    f"ohos ({fmt_rel(ohos_dir)})",
                    ["--dist", str(ohos_dir), "--platform", "ohos-shell"],
                )
            )

    for name in ("ios", "ios-inject"):
        if name not in profile_names:
            continue
        if expected_ios_output_fn is not None:
            ipa = expected_ios_output_fn(opts, name)
        else:
            ipa = dist / version / "ios" / f"ImoutoLife-{version}-shell-ios-arm64-full.ipa"
        if strict or os.path.lexists(ipa.parent):
            args = ["--dist", str(ipa), "--platform", "ios",
                    "--dist", str(ipa.parent / "SHA256SUMS.txt")]
            audit_jobs.append((f"{name} ({fmt_rel(ipa)})", args))

    for name in DESKTOP:
        if name not in profile_names:
            continue
        try:
            folder = desktop_specs(name, opts, root)[0].path.parent
            if strict or os.path.lexists(folder):
                audit_jobs.append((name, desktop_audit_args(name, opts, root)))
        except (OSError, ValueError):
            print(f"  FAIL {name} 校验失败，请核对 Git 来源、构建参数和所需本地文件"
                  + ("（含可信 --linux-runtime-file）" if name == "linux" else ""))
            failures += 1

    if not audit_jobs:
        return failures

    print()
    print("==> release_audit 载荷审计")
    for label, job_args in audit_jobs:
        proc = subprocess.run(
            [sys.executable, "-B", "-X", "utf8", str(audit_tool), *job_args],
            cwd=str(root),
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
            failures += 1
    return failures


def verify_many(
    profile_names: Sequence[str],
    opts: Any,
    strict: bool,
    *,
    repo_root: Path | None = None,
    rel_fn: Callable[[Path], str] | None = None,
    expected_ios_output_fn: Callable[..., Path] | None = None,
    print_environment_fn: Callable[[Any], None] | None = None,
) -> int:
    root = repo_root if repo_root is not None else REPO_ROOT
    print()
    print("==> 产物校验")
    if print_environment_fn is not None:
        print_environment_fn(opts)
    specs = specs_for_profiles(
        profile_names,
        opts,
        repo_root=root,
        expected_ios_output_fn=expected_ios_output_fn,
    )
    summary = verify_specs(specs, strict=strict, repo_root=root, rel_fn=rel_fn)
    audit_failures = run_release_audit_for_profiles(
        profile_names,
        opts,
        strict=strict,
        repo_root=root,
        rel_fn=rel_fn,
        expected_ios_output_fn=expected_ios_output_fn,
    )
    print()
    print(
        f"校验汇总: checked={summary.checked} missing={summary.missing} "
        f"failed={summary.failed} hashed={summary.hashed} audit_failed={audit_failures}"
    )
    return 1 if (summary.failed or audit_failures) else 0


def run_verify_all(
    opts: Any,
    *,
    profile_names: Sequence[str],
    repo_root: Path | None = None,
    rel_fn: Callable[[Path], str] | None = None,
    expected_ios_output_fn: Callable[..., Path] | None = None,
    print_environment_fn: Callable[[Any], None] | None = None,
) -> int:
    root = repo_root if repo_root is not None else REPO_ROOT
    names = [name for name in profile_names if name not in {"ios-inject", "media-stage"}]
    if getattr(opts, "ios_ipa", "") or getattr(opts, "ios_out", ""):
        names.append("ios-inject")
    specs = specs_for_profiles(
        names,
        opts,
        repo_root=root,
        expected_ios_output_fn=expected_ios_output_fn,
    )
    print("==> 检查所有已知产物的结构、大小、SHA-256 与 release_audit")
    if print_environment_fn is not None:
        print_environment_fn(opts)
    existing = [spec for spec in specs if spec.path.exists()]
    if not existing:
        print("当前没有任何已构建产物；请先运行 --profile <name>。")
        return 0
    summary = verify_specs(specs, strict=False, repo_root=root, rel_fn=rel_fn)
    audit_failures = run_release_audit_for_profiles(
        names,
        opts,
        strict=False,
        repo_root=root,
        rel_fn=rel_fn,
        expected_ios_output_fn=expected_ios_output_fn,
    )
    print()
    print(
        f"校验汇总: checked={summary.checked} missing={summary.missing} "
        f"failed={summary.failed} hashed={summary.hashed} audit_failed={audit_failures}"
    )
    return 1 if (summary.failed or audit_failures) else 0
