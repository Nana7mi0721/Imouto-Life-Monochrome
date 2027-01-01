#!/usr/bin/env python3
"""Audit release payloads and repository hygiene before upload.

The payload audit is intentionally conservative: it checks the files a release
actually ships, the names inside ZIP/APK/IPA archives, checksum manifests, and
the text files users can open. It never extracts an archive or starts a game.
"""

from __future__ import annotations

import argparse
import fnmatch
import hashlib
import json
import os
import plistlib
import re
import shutil
import struct
import subprocess
import sys
import zipfile
from pathlib import Path, PurePosixPath


TEXT_SUFFIXES = {
    ".bat",
    ".cfg",
    ".checksums",
    ".cmd",
    ".desktop",
    ".ets",
    ".gd",
    ".gdextension",
    ".gdshader",
    ".godot",
    ".gradle",
    ".h",
    ".import",
    ".ini",
    ".java",
    ".json",
    ".json5",
    ".kt",
    ".kts",
    ".m",
    ".md",
    ".mm",
    ".properties",
    ".ps1",
    ".py",
    ".rs",
    ".sha256",
    ".sh",
    ".toml",
    ".ts",
    ".tscn",
    ".tsv",
    ".txt",
    ".xml",
    ".yaml",
    ".yml",
}
ARCHIVE_SUFFIXES = {".apk", ".hap", ".ipa", ".zip"}
EXPORT_PACK_SUFFIXES = {".pck"}
LARGE_TEXT_THRESHOLD = 2 * 1024 * 1024
FORBIDDEN_EXPORT_MARKERS = (b"addons/godot_ai", b"_mcp_game_helper")
FORBIDDEN_EXPORT_TEXT_MARKERS = tuple(
    marker.decode("ascii") for marker in FORBIDDEN_EXPORT_MARKERS
)
FORBIDDEN_SEGMENTS = {
    "tests",
    "addons/godot_ai",
}
FORBIDDEN_PATTERNS = (
    ("slim package name", re.compile(r"(?:^|[-_/])slim(?:[-_/.]|$)", re.IGNORECASE)),
    ("debug symbols", re.compile(r"\.pdb$", re.IGNORECASE)),
    ("Wolf archive", re.compile(r"\.wolf$", re.IGNORECASE)),
    ("signing keystore", re.compile(r"\.(?:keystore|jks|p12|pfx|pem|key|p8|pk8)(?:$|\.)", re.IGNORECASE)),
    ("private configuration", re.compile(r"(?:^|/)(?:release-keystore\.txt|\.env(?:\..*)?|github_token\.txt)$", re.IGNORECASE)),
    ("user log", re.compile(r"\.(?:log|dmp|crash|ips)(?:$|\.)", re.IGNORECASE)),
    ("debug APK", re.compile(r"(?:^|[-_/])debug(?:[-_.][^/]*)?\.apk$", re.IGNORECASE)),
    ("provisioning profile", re.compile(r"\.mobileprovision$", re.IGNORECASE)),
    ("development addon", re.compile(r"addons/godot_ai", re.IGNORECASE)),
    ("MCP dev helper", re.compile(r"_mcp_game_helper", re.IGNORECASE)),
    ("test payload", re.compile(r"(?:^|/)tests?/|(?:^|/)test_[^/]*$", re.IGNORECASE)),
    (
        "engine-only IPA",
        re.compile(r"(?:^|[-_])engine(?:-only)?[^/]*\.ipa$", re.IGNORECASE),
    ),
)
RELEASE_PATH_PATTERNS = (
    ("absolute Windows path", re.compile(r"(?<![A-Za-z0-9_])[A-Za-z]:[/\\][^\r\n\t\"']+")),
    (
        "absolute POSIX home path",
        re.compile(r"(?:^|[\s\"'=(])/(?:Users|home)/(?!runner\b)[^/\s]+/"),
    ),
    (
        "personal email",
        re.compile(
            r"\b(?!inusuku@)[A-Za-z0-9._%+-]{1,64}@"
            r"(?!example\.(?:com|org|net)\b|users\.noreply\.github\.com\b|github\.com\b)"
            r"(?:[A-Za-z0-9-]{1,63}\.){1,10}"
            r"(?!png\b|jpg\b|jpeg\b|webp\b|gif\b|svg\b|tres\b|tscn\b|mps\b)[A-Za-z]{2,}\b",
            re.IGNORECASE,
        ),
    ),
)
REPO_PATH_PATTERNS = (
    (
        "absolute Windows user path",
        re.compile(
            r"(?<![A-Za-z0-9_])[A-Za-z]:[/\\]Users[/\\]"
            r"(?!(?:Public|Default|Default User|All Users|runner)\b)[^/\\\s]+",
            re.IGNORECASE,
        ),
    ),
    (
        "absolute POSIX home path",
        re.compile(r"(?:^|[\s\"'=(])/(?:Users|home)/(?!runner\b)[^/\s]+/"),
    ),
    RELEASE_PATH_PATTERNS[2],
)
CHECKSUM_RE = re.compile(r"^([0-9a-fA-F]{64})\s+\*?(.+)$")
ANDROID_SHELL_REQUIRED_ENTRIES = (
    "lib/arm64-v8a/libwolf_shell.so",
    "assets/Data/media.pak",
    "assets/Data/staging_manifest.txt",
    "assets/Data/.staging_stamp",
    "assets/Data/Save/System.sav",
    "assets/Data/Lolita.ttf",
)
ANDROID_SHELL_STAGING_META_FILES = frozenset(
    {
        "media.pak",
        "staging_manifest.txt",
        ".staging_stamp",
    }
)
ANDROID_SHELL_MANIFEST_REQUIRED_ENTRIES = (
    "Save/System.sav",
    "Lolita.ttf",
)
# Stock AndroidX AppCompat drawable resource bundled inside APKs (not a repo test payload).
ANDROID_ALLOWED_STOCK_RESOURCES = frozenset({"res/drawable/test_level_drawable.xml"})
ANDROID_SHELL_STAGING_SIZE_RE = re.compile(r"^[0-9]+$")
ANDROID_SHELL_STAGING_STAMP_RE = re.compile(
    r"^[0-9A-Za-z][0-9A-Za-z._+-]*-[0-9a-f]{12}$"
)
ANDROID_SHELL_EXCLUDED_FONTS = frozenset(
    name.casefold()
    for name in (
        "◆GenJyuuGothicX-P-Bold.ttf",
        "07やさしさゴシックボールド.ttf",
    )
)
FORBIDDEN_SAVE_RE = re.compile(
    r"^(?:savedata.*\.sav|.*\.sav\..*|_bg_resume\.sav)$",
    re.IGNORECASE,
)
IOS_SHELL_ENGINE_ONLY_NAME_RE = re.compile(
    r"ImoutoLife-.*-shell-ios-arm64-unsigned(?!-full).*\.ipa$", re.IGNORECASE
)
IOS_SHELL_FULL_NAME_RE = re.compile(
    r"ImoutoLife-.*-shell-ios-arm64-(?:unsigned-)?full[^/]*\.ipa$", re.IGNORECASE
)
IOS_FULL_IPA_GLOBS = (
    "ImoutoLife-*-ios-arm64-unsigned*.ipa",
    "ImoutoLife-*-shell-ios-arm64-unsigned-full*.ipa",
    "ImoutoLife-*-shell-ios-arm64-full*.ipa",
)
IOS_SHELL_IPA_GLOB = "ImoutoLife-*-shell-ios-arm64-unsigned*.ipa"
IOS_SHELL_LANDSCAPE_ORIENTATIONS = frozenset(
    {
        "UIInterfaceOrientationLandscapeLeft",
        "UIInterfaceOrientationLandscapeRight",
    }
)
MACHO_MAGIC_64_LE = b"\xcf\xfa\xed\xfe"
FAT_MAGIC_BE = b"\xca\xfe\xba\xbe"
FAT_MAGIC_64_BE = b"\xca\xfe\xba\xbf"
MACHO_CPU_TYPE_ARM64 = 0x0100000C
MAX_IOS_PLIST_BYTES = 1024 * 1024
MAX_IOS_EXECUTABLE_BYTES = 256 * 1024 * 1024
MAX_FAT_ARCH_ENTRIES = 64
IOS_READ_CHUNK_SIZE = 1024 * 1024
PE_MZ_MAGIC = b"MZ"
PE_SIGNATURE = b"PE\x00\x00"
PE_MACHINE_AMD64 = 0x8664
PE_HEADER_READ_LIMIT = 1024 * 1024
RETAIL_SYSTEM_SAV_SHA256 = "aaf62fc54c1df1ee63f3e5338b05ec349476346ec1a42b532c8cba0e3b3d888d"
OHOS_SHELL_HAP_GLOB = "ImoutoLife-*-shell-ohos-arm64*.hap"
OHOS_SHELL_NATIVE_SO_ENTRY = "libs/arm64-v8a/libwolf_shell.so"
OHOS_SHELL_MODULE_JSON_ENTRY = "module.json"
OHOS_SHELL_RAWFILE_PREFIX = "resources/rawfile/wolf_data/"
OHOS_SHELL_MANIFEST_ENTRY = "resources/rawfile/wolf_data/_wolf_manifest.txt"
OHOS_SHELL_STAMP_ENTRY = "resources/rawfile/wolf_data/_wolf_stamp.txt"
OHOS_SHELL_SYSTEM_SAV_ENTRY = "resources/rawfile/wolf_data/Save/System.sav"
OHOS_SHELL_META_FILES = frozenset({"_wolf_manifest.txt", "_wolf_stamp.txt"})
OHOS_SHELL_SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
OHOS_SHELL_REQUIRED_ORIENTATION = "auto_rotation_landscape"
MAX_OHOS_MODULE_JSON_BYTES = 1024 * 1024
ELF_MAGIC = b"\x7fELF"
ELF_CLASS_64 = 2
ELF_DATA_LSB = 1
ELF_DATA_MSB = 2
ELF_MACHINE_AARCH64 = 183  # 0x00B7


def _posix(path: Path, root: Path) -> str:
    try:
        return path.relative_to(root).as_posix()
    except ValueError:
        return path.as_posix()


def _is_forbidden_save_name(name: str) -> bool:
    normalized = name.replace("\\", "/")
    base = PurePosixPath(normalized).name
    return (FORBIDDEN_SAVE_RE.match(base) is not None
            or base.casefold().endswith(".sav") and base.casefold() != "system.sav")


def _scan_name(
    relative: str,
    errors: list[str],
    label: str,
    *,
    platform: str = "generic",
) -> None:
    if _is_forbidden_save_name(relative):
        errors.append(
            f"{label}: forbidden save artifact (SaveData*.sav, *.sav.*, _bg_resume.sav): {relative}"
        )
    normalized = relative.replace("\\", "/")
    is_ios_shell_full = IOS_SHELL_FULL_NAME_RE.search(normalized) is not None
    if (
        platform != "ios-shell"
        and not (platform == "ios" and is_ios_shell_full)
        and IOS_SHELL_ENGINE_ONLY_NAME_RE.search(normalized)
    ):
        errors.append(
            f"{label}: forbidden engine-only iOS shell IPA on platform {platform}: {relative}"
        )
    for pattern_label, pattern in FORBIDDEN_PATTERNS:
        if pattern.search(normalized):
            errors.append(f"{label}: forbidden {pattern_label}: {relative}")
    parts = PurePosixPath(normalized).parts
    for index, part in enumerate(parts):
        joined = "/".join(parts[index:])
        if part in FORBIDDEN_SEGMENTS or joined in FORBIDDEN_SEGMENTS:
            errors.append(f"{label}: forbidden development path: {relative}")
            break


def _scan_text_line(
    line: str,
    lineno: int,
    relative: str,
    errors: list[str],
    *,
    repo: bool,
    seen: set[tuple[int, str]] | None = None,
) -> None:
    patterns = REPO_PATH_PATTERNS if repo else RELEASE_PATH_PATTERNS
    for label, pattern in patterns:
        if pattern.search(line):
            key = (lineno, label)
            if seen is not None:
                if key in seen:
                    continue
                seen.add(key)
            errors.append(f"{relative}:{lineno}: {label}: [redacted]")
    if not repo:
        if re.search(r"-----BEGIN (?:[A-Z0-9 ]+ )?PRIVATE KEY-----", line):
            errors.append(f"{relative}:{lineno}: private key [redacted]")
        lowered = line.lower()
        for marker in FORBIDDEN_EXPORT_TEXT_MARKERS:
            if marker in lowered:
                label = f"forbidden export reference ({marker})"
                key = (lineno, label)
                if seen is not None:
                    if key in seen:
                        continue
                    seen.add(key)
                errors.append(f"{relative}:{lineno}: {label}: [redacted]")


def _scan_text(text: str, relative: str, errors: list[str], *, repo: bool) -> None:
    for lineno, line in enumerate(text.splitlines(), 1):
        _scan_text_line(line, lineno, relative, errors, repo=repo)


def _scan_text_stream(
    stream,
    relative: str,
    errors: list[str],
    *,
    repo: bool,
    chunk_size: int = 1024 * 1024,
    overlap_bytes: int = 4096,
) -> None:
    carry = b""
    pending_cr = False
    lineno = 1
    seen: set[tuple[int, str]] = set()
    while True:
        chunk = stream.read(chunk_size)
        if not chunk:
            break
        if pending_cr:
            pending_cr = False
            if chunk.startswith(b"\n"):
                chunk = chunk[1:]
        if chunk.endswith(b"\r"):
            pending_cr = True
            trailing_cr = True
            chunk = chunk[:-1]
        else:
            trailing_cr = False
        normalized = chunk.replace(b"\r\n", b"\n").replace(b"\r", b"\n")
        data = carry + normalized
        lines = data.split(b"\n")
        carry = lines.pop()
        for raw_line in lines:
            _scan_text_line(
                raw_line.decode("utf-8", errors="ignore"),
                lineno,
                relative,
                errors,
                repo=repo,
                seen=seen,
            )
            lineno += 1
        if trailing_cr:
            _scan_text_line(
                carry.decode("utf-8", errors="ignore"),
                lineno,
                relative,
                errors,
                repo=repo,
                seen=seen,
            )
            carry = b""
            lineno += 1
        elif len(carry) > chunk_size:
            _scan_text_line(
                carry.decode("utf-8", errors="ignore"),
                lineno,
                relative,
                errors,
                repo=repo,
                seen=seen,
            )
            carry = carry[-overlap_bytes:] if overlap_bytes > 0 else b""
    if carry:
        _scan_text_line(
            carry.decode("utf-8", errors="ignore"),
            lineno,
            relative,
            errors,
            repo=repo,
            seen=seen,
        )


def _scan_binary_markers(
    stream,
    relative: str,
    errors: list[str],
    *,
    chunk_size: int = 1024 * 1024,
) -> None:
    overlap = max(len(marker) for marker in FORBIDDEN_EXPORT_MARKERS) - 1
    tail = b""
    found: set[bytes] = set()
    while True:
        chunk = stream.read(chunk_size)
        if not chunk:
            break
        window = (tail + chunk).lower()
        for marker in FORBIDDEN_EXPORT_MARKERS:
            if marker not in found and marker in window:
                found.add(marker)
                errors.append(
                    f"{relative}: forbidden export reference ({marker.decode('ascii')})"
                )
        if len(found) == len(FORBIDDEN_EXPORT_MARKERS):
            return
        tail = window[-overlap:] if overlap else b""


def _scan_text_file(path: Path, relative: str, errors: list[str], *, repo: bool) -> None:
    try:
        if path.stat().st_size > LARGE_TEXT_THRESHOLD:
            with path.open("rb") as handle:
                _scan_text_stream(handle, relative, errors, repo=repo)
            return
        text = path.read_text(encoding="utf-8", errors="ignore")
    except OSError as error:
        errors.append(f"{relative}: cannot read text file: {error}")
        return
    _scan_text(text, relative, errors, repo=repo)


def _sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _verify_checksums(
    manifest: Path,
    errors: list[str],
    stats: dict[str, int],
) -> None:
    base = manifest.parent
    resolved_base = base.resolve()
    listed: set[str] = set()
    saw_nonempty = False
    for lineno, raw_line in enumerate(
        manifest.read_text(encoding="utf-8", errors="replace").splitlines(), 1
    ):
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        saw_nonempty = True
        match = CHECKSUM_RE.match(line)
        if match is None:
            errors.append(
                f"{manifest.name}:{lineno}: malformed checksum line"
            )
            continue
        expected, relative = match.groups()
        rel_posix = PurePosixPath(relative.replace("\\", "/"))
        if (
            Path(relative).is_absolute()
            or rel_posix.is_absolute()
            or re.match(r"^[A-Za-z]:", relative)
            or ".." in rel_posix.parts
        ):
            errors.append(
                f"{manifest.name}:{lineno}: invalid checksum path: {relative}"
            )
            continue
        if "\0" in relative or rel_posix.as_posix() in listed:
            errors.append(f"{manifest.name}:{lineno}: invalid or duplicate checksum path")
            continue
        listed.add(rel_posix.as_posix())
        target = base / relative
        try:
            resolved_target = target.resolve()
        except OSError:
            errors.append(
                f"{manifest.name}:{lineno}: invalid checksum path: {relative}"
            )
            continue
        if not resolved_target.is_relative_to(resolved_base):
            errors.append(
                f"{manifest.name}:{lineno}: checksum path escapes directory: {relative}"
            )
            continue
        if not target.is_file():
            errors.append(
                f"{manifest.name}:{lineno}: checksum target missing: {relative}"
            )
            continue
        actual = _sha256(target)
        if actual.lower() != expected.lower():
            errors.append(
                f"{manifest.name}:{lineno}: checksum mismatch: {relative}"
            )
            continue
        stats["hashed"] += 1
    if not listed and not saw_nonempty:
        errors.append(f"{manifest.name}: empty checksum manifest")


def _checksum_listed_relpaths(manifest: Path) -> set[str]:
    listed: set[str] = set()
    for raw_line in manifest.read_text(encoding="utf-8", errors="replace").splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        match = CHECKSUM_RE.match(line)
        if match is None:
            continue
        relative = match.group(2)
        rel_posix = PurePosixPath(relative.replace("\\", "/"))
        if (
            Path(relative).is_absolute()
            or rel_posix.is_absolute()
            or re.match(r"^[A-Za-z]:", relative)
            or ".." in rel_posix.parts
        ):
            continue
        listed.add(rel_posix.as_posix())
    return listed


def _verify_windows_archive_directory(path: Path, errors: list[str]) -> None:
    top_files = sorted(
        (item for item in path.iterdir() if item.is_file()),
        key=lambda item: item.name,
    )
    has_installer = any(
        item.name != "SHA256SUMS.txt" and item.suffix.lower() in (".zip", ".exe")
        for item in top_files
    )
    if not has_installer:
        errors.append(
            "Windows archive directory has no top-level .zip or .exe installer"
        )
    manifest = path / "SHA256SUMS.txt"
    if not manifest.is_file():
        errors.append("Windows archive directory missing: SHA256SUMS.txt")
        return
    listed = _checksum_listed_relpaths(manifest)
    for item in top_files:
        if item.name == "SHA256SUMS.txt":
            continue
        if item.name not in listed:
            errors.append(
                f"SHA256SUMS.txt does not cover top-level file: {item.name}"
            )


def _verify_macho_arm64(data: bytes, label: str, errors: list[str]) -> None:
    if len(data) < 4:
        errors.append(f"{label}: executable is too small to be a Mach-O binary")
        return
    magic = data[:4]
    if magic == MACHO_MAGIC_64_LE:
        if len(data) < 32:
            errors.append(f"{label}: truncated 64-bit Mach-O header")
            return
        cputype = struct.unpack_from("<I", data, 4)[0]
        if cputype != MACHO_CPU_TYPE_ARM64:
            errors.append(
                f"{label}: Mach-O executable is not arm64 (cputype=0x{cputype:08x})"
            )
        return

    if magic in (FAT_MAGIC_BE, FAT_MAGIC_64_BE):
        if len(data) < 8:
            errors.append(f"{label}: truncated Fat Mach-O header")
            return
        nfat_arch = struct.unpack_from(">I", data, 4)[0]
        is_fat64 = magic == FAT_MAGIC_64_BE
        entry_size = 32 if is_fat64 else 20
        header_end = 8 + nfat_arch * entry_size
        if nfat_arch == 0 or header_end > len(data):
            errors.append(
                f"{label}: invalid or truncated Fat Mach-O header (nfat_arch={nfat_arch})"
            )
            return
        for index in range(nfat_arch):
            entry_offset = 8 + index * entry_size
            if is_fat64:
                cputype, _cpusubtype, slice_offset, slice_size, _align, _reserved = (
                    struct.unpack_from(">IIQQII", data, entry_offset)
                )
            else:
                cputype, _cpusubtype, slice_offset, slice_size, _align = (
                    struct.unpack_from(">IIIII", data, entry_offset)
                )
            if cputype != MACHO_CPU_TYPE_ARM64:
                continue
            if (
                slice_offset < header_end
                or slice_size < 4
                or slice_offset + slice_size > len(data)
            ):
                errors.append(
                    f"{label}: Fat Mach-O arm64 slice out of bounds "
                    f"(offset={slice_offset}, size={slice_size}, len={len(data)})"
                )
                return
            if data[slice_offset : slice_offset + 4] != MACHO_MAGIC_64_LE:
                errors.append(
                    f"{label}: Fat Mach-O arm64 slice does not start with 64-bit Mach-O magic"
                )
                return
            return
        errors.append(f"{label}: Fat Mach-O does not contain an arm64 slice")
        return

    errors.append(f"{label}: executable is not a 64-bit arm64 Mach-O binary")


def _read_pe_header(stream) -> bytes:
    header = stream.read(4096)
    if len(header) >= 0x40 and header[:2] == PE_MZ_MAGIC:
        pe_offset = struct.unpack_from("<I", header, 0x3C)[0]
        needed = pe_offset + 6
        if needed > len(header) and needed <= PE_HEADER_READ_LIMIT:
            header += stream.read(needed - len(header))
    return header


def _verify_pe_amd64(data: bytes, label: str, errors: list[str]) -> None:
    if len(data) < 0x40 or data[:2] != PE_MZ_MAGIC:
        errors.append(f"{label}: executable is not a PE binary")
        return
    pe_offset = struct.unpack_from("<I", data, 0x3C)[0]
    if pe_offset < 0x40 or pe_offset + 6 > len(data):
        errors.append(
            f"{label}: invalid or truncated PE header (e_lfanew=0x{pe_offset:x})"
        )
        return
    if data[pe_offset : pe_offset + 4] != PE_SIGNATURE:
        errors.append(f"{label}: executable is missing PE signature")
        return
    machine = struct.unpack_from("<H", data, pe_offset + 4)[0]
    if machine != PE_MACHINE_AMD64:
        errors.append(
            f"{label}: PE executable is not AMD64 (machine=0x{machine:04x})"
        )


def _verify_elf_aarch64(data: bytes, label: str, errors: list[str]) -> None:
    if len(data) < 20 or data[:4] != ELF_MAGIC:
        errors.append(f"{label}: executable is not a 64-bit AArch64 ELF binary")
        return
    ei_class = data[4]
    if ei_class != ELF_CLASS_64:
        errors.append(
            f"{label}: ELF binary is not 64-bit (EI_CLASS={ei_class})"
        )
        return
    ei_data = data[5]
    if ei_data == ELF_DATA_LSB:
        endian = "<"
    elif ei_data == ELF_DATA_MSB:
        endian = ">"
    else:
        errors.append(
            f"{label}: ELF binary has invalid endianness (EI_DATA={ei_data})"
        )
        return
    e_machine = struct.unpack_from(f"{endian}H", data, 18)[0]
    if e_machine != ELF_MACHINE_AARCH64:
        errors.append(
            f"{label}: ELF binary is not AArch64 (e_machine=0x{e_machine:04x})"
        )


def _verify_pe_file_amd64(path: Path, label: str, errors: list[str]) -> None:
    try:
        with path.open("rb") as handle:
            header = _read_pe_header(handle)
    except OSError as error:
        errors.append(f"{label}: cannot read PE executable: {error}")
        return
    _verify_pe_amd64(header, label, errors)


def _validate_staging_rel_path(rel_path: str) -> str | None:
    if not rel_path:
        return "empty staging path"
    if rel_path != rel_path.strip():
        return f"staging path has leading/trailing whitespace: {rel_path!r}"
    if any(ord(ch) < 0x20 or ord(ch) == 0x7F for ch in rel_path):
        return f"staging path contains control character: {rel_path!r}"
    if rel_path.startswith("/"):
        return f"staging path must be relative: {rel_path!r}"
    if "\\" in rel_path or ":" in rel_path:
        return f"staging path contains forbidden separator: {rel_path!r}"
    for segment in rel_path.split("/"):
        if segment in ("", ".", ".."):
            return f"staging path contains invalid segment: {rel_path!r}"
    return None


def _verify_android_shell_apk(
    archive: zipfile.ZipFile,
    infos: list[zipfile.ZipInfo],
    relative: str,
    errors: list[str],
) -> None:
    entries = {
        info.filename.replace("\\", "/"): info
        for info in infos
        if not info.filename.endswith("/")
    }
    for required in ANDROID_SHELL_REQUIRED_ENTRIES:
        info = entries.get(required)
        if info is None or info.file_size <= 0:
            errors.append(
                f"{relative}: Android shell APK missing non-empty {required}"
            )
    media_info = entries.get("assets/Data/media.pak")
    if media_info is not None and media_info.compress_type != zipfile.ZIP_STORED:
        errors.append(
            f"{relative}: assets/Data/media.pak must be uncompressed (STORE), "
            f"got compress_type={media_info.compress_type}"
        )
    so_info = entries.get("lib/arm64-v8a/libwolf_shell.so")
    if so_info is not None and so_info.file_size > 0:
        try:
            with archive.open(so_info) as stream:
                so_header = stream.read(64)
        except (KeyError, OSError, RuntimeError) as error:
            errors.append(
                f"{relative}: cannot read lib/arm64-v8a/libwolf_shell.so: {error}"
            )
        else:
            _verify_elf_aarch64(
                so_header,
                f"{relative}!lib/arm64-v8a/libwolf_shell.so",
                errors,
            )

    flagged_data_entries: set[str] = set()
    for name in sorted(entries):
        if not name.startswith("assets/Data/"):
            continue
        base = PurePosixPath(name).name
        lower = base.casefold()
        if (
            _is_forbidden_save_name(name)
            or lower.endswith(".prev")
            or lower == "_bg_resume.sav"
            or (
                name.casefold().startswith("assets/data/save/")
                and name != "assets/Data/Save/System.sav"
            )
        ):
            flagged_data_entries.add(name)
            errors.append(
                f"{relative}: Android shell APK contains forbidden save artifact: {name}"
            )
        if lower in ANDROID_SHELL_EXCLUDED_FONTS:
            flagged_data_entries.add(name)
            errors.append(
                f"{relative}: Android shell APK contains excluded desktop font: {name}"
            )

    manifest_bytes: bytes | None = None
    manifest_info = entries.get("assets/Data/staging_manifest.txt")
    if manifest_info is not None and manifest_info.file_size > 0:
        try:
            manifest_bytes = archive.read(manifest_info)
        except (KeyError, OSError, RuntimeError) as error:
            errors.append(
                f"{relative}: cannot read assets/Data/staging_manifest.txt: {error}"
            )
        else:
            try:
                manifest_text = manifest_bytes.decode("utf-8")
            except UnicodeDecodeError as error:
                errors.append(
                    f"{relative}: assets/Data/staging_manifest.txt is not valid UTF-8: {error}"
                )
            else:
                seen_rels: set[str] = set()
                for lineno, raw_line in enumerate(manifest_text.splitlines(), 1):
                    line = raw_line.strip()
                    if not line or line.startswith("#"):
                        continue
                    if "\t" not in line:
                        errors.append(
                            f"{relative}: assets/Data/staging_manifest.txt:{lineno}: "
                            f"malformed entry (expected '<rel_path>\\t<byte_size>'): {line!r}"
                        )
                        continue
                    rel, size_str = line.split("\t", 1)
                    path_error = _validate_staging_rel_path(rel)
                    if path_error is not None:
                        errors.append(
                            f"{relative}: assets/Data/staging_manifest.txt:{lineno}: {path_error}"
                        )
                        continue
                    if rel in ANDROID_SHELL_STAGING_META_FILES:
                        errors.append(
                            f"{relative}: assets/Data/staging_manifest.txt:{lineno}: "
                            f"forbidden meta entry in manifest: {rel}"
                        )
                        continue
                    if rel in seen_rels:
                        errors.append(
                            f"{relative}: assets/Data/staging_manifest.txt:{lineno}: "
                            f"duplicate manifest entry: {rel}"
                        )
                        continue
                    seen_rels.add(rel)
                    if ANDROID_SHELL_STAGING_SIZE_RE.fullmatch(size_str) is None:
                        errors.append(
                            f"{relative}: assets/Data/staging_manifest.txt:{lineno}: "
                            f"invalid byte size for {rel}: {size_str!r}"
                        )
                        continue
                    expected_size = int(size_str)
                    apk_asset = f"assets/Data/{rel}"
                    asset_info = entries.get(apk_asset)
                    if asset_info is None:
                        errors.append(
                            f"{relative}: assets/Data/staging_manifest.txt:{lineno}: "
                            f"declared asset missing from APK: {apk_asset}"
                        )
                    elif asset_info.file_size != expected_size:
                        errors.append(
                            f"{relative}: assets/Data/staging_manifest.txt:{lineno}: "
                            f"asset size mismatch for {apk_asset}: "
                            f"manifest={expected_size}, apk={asset_info.file_size}"
                        )

                if not seen_rels:
                    errors.append(
                        f"{relative}: assets/Data/staging_manifest.txt contains no file entries"
                    )
                else:
                    for required_rel in ANDROID_SHELL_MANIFEST_REQUIRED_ENTRIES:
                        if required_rel not in seen_rels:
                            errors.append(
                                f"{relative}: assets/Data/staging_manifest.txt missing "
                                f"required entry: {required_rel}"
                            )
                    for name in sorted(entries):
                        if not name.startswith("assets/Data/") or name in flagged_data_entries:
                            continue
                        rel = name[len("assets/Data/") :]
                        if rel in ANDROID_SHELL_STAGING_META_FILES:
                            continue
                        if rel not in seen_rels:
                            errors.append(
                                f"{relative}: APK contains asset under assets/Data/ "
                                f"not declared in staging_manifest.txt: {name}"
                            )

    stamp_info = entries.get("assets/Data/.staging_stamp")
    if stamp_info is not None and stamp_info.file_size > 0:
        try:
            stamp_bytes = archive.read(stamp_info)
        except (KeyError, OSError, RuntimeError) as error:
            errors.append(
                f"{relative}: cannot read assets/Data/.staging_stamp: {error}"
            )
        else:
            try:
                stamp_text = stamp_bytes.decode("utf-8")
            except UnicodeDecodeError as error:
                errors.append(
                    f"{relative}: assets/Data/.staging_stamp is not valid UTF-8: {error}"
                )
            else:
                stamp_body = stamp_text[:-1] if stamp_text.endswith("\n") else stamp_text
                if not stamp_body or "\n" in stamp_body or "\r" in stamp_body:
                    errors.append(
                        f"{relative}: assets/Data/.staging_stamp must be a single "
                        f"non-empty LF line: {stamp_text!r}"
                    )
                elif (
                    stamp_body != stamp_body.strip()
                    or any(ord(ch) < 0x20 or ord(ch) == 0x7F for ch in stamp_body)
                ):
                    errors.append(
                        f"{relative}: assets/Data/.staging_stamp contains control "
                        f"characters or surrounding whitespace: {stamp_body!r}"
                    )
                elif (
                    ".." in stamp_body
                    or ANDROID_SHELL_STAGING_STAMP_RE.fullmatch(stamp_body) is None
                ):
                    errors.append(
                        f"{relative}: assets/Data/.staging_stamp has invalid format "
                        f"(expected <version>-<12-hex>): {stamp_body!r}"
                    )
                elif (
                    manifest_bytes is not None
                    and media_info is not None
                    and media_info.file_size > 0
                ):
                    expected_hash = hashlib.sha256()
                    expected_hash.update(manifest_bytes)
                    expected_hash.update(b"\nmedia.pak\t")
                    expected_hash.update(str(media_info.file_size).encode("ascii"))
                    expected_hash.update(b"\n")
                    expected_suffix = expected_hash.hexdigest()[:12]
                    actual_suffix = stamp_body.rsplit("-", 1)[1]
                    if actual_suffix != expected_suffix:
                        errors.append(
                            f"{relative}: assets/Data/.staging_stamp digest mismatch: "
                            f"stamp={actual_suffix}, expected={expected_suffix}"
                        )


def _collect_ios_ipa_members(
    infos: list[zipfile.ZipInfo],
    relative: str,
    errors: list[str],
    *,
    engine_only: bool,
) -> tuple[set[str], dict[str, zipfile.ZipInfo]]:
    app_names: set[str] = set()
    file_infos: dict[str, zipfile.ZipInfo] = {}
    flagged_data: set[str] = set()

    for info in infos:
        raw = getattr(info, "orig_filename", info.filename)
        normalized = info.filename
        pure = PurePosixPath(normalized.rstrip("/")) if normalized else PurePosixPath("")
        raw_segments = PurePosixPath(str(raw).replace("\\", "/")).parts
        if (
            not raw
            or not normalized
            or "\x00" in str(raw)
            or "\\" in str(raw)
            or str(raw).startswith("/")
            or re.match(r"^[A-Za-z]:", str(raw))
            or ".." in raw_segments
        ):
            errors.append(f"{relative}: unsafe IPA member path: {raw!r}")
            continue
        parts = pure.parts
        if info.is_dir() or normalized.endswith("/"):
            if parts and parts[0] != "Payload":
                errors.append(f"{relative}: IPA entry outside Payload/: {normalized}")
            elif len(parts) >= 2 and parts[1].endswith(".app"):
                app_names.add(parts[1])
                if engine_only and len(parts) >= 3 and parts[2].casefold() == "data":
                    if normalized not in flagged_data:
                        flagged_data.add(normalized)
                        errors.append(
                            f"{relative}: engine-only IPA must not contain Data/ payload: {normalized}"
                        )
            continue

        if normalized in file_infos:
            errors.append(f"{relative}: duplicate IPA member: {normalized}")
        file_infos[normalized] = info

        if len(parts) < 3 or parts[0] != "Payload" or not parts[1].endswith(".app"):
            errors.append(f"{relative}: IPA file member outside Payload/*.app/: {normalized}")
        else:
            app_names.add(parts[1])
            if engine_only and parts[2].casefold() == "data" and normalized not in flagged_data:
                flagged_data.add(normalized)
                errors.append(
                    f"{relative}: engine-only IPA must not contain Data/ payload: {normalized}"
                )

        base_cf = parts[-1].casefold() if parts else ""
        if engine_only:
            if any(part.casefold() == "basicdata" for part in parts) or base_cf == "media.pak":
                if normalized not in flagged_data:
                    flagged_data.add(normalized)
                    errors.append(
                        f"{relative}: engine-only IPA contains game data asset (media.pak/BasicData): {normalized}"
                    )
            if (
                base_cf.endswith(".sav.prev")
                or base_cf == "_bg_resume.sav"
                or (base_cf.endswith(".sav") and not _is_forbidden_save_name(normalized))
            ):
                errors.append(f"{relative}: engine-only IPA contains forbidden .sav file: {normalized}")

    return app_names, file_infos


def _read_zip_bounded(
    archive: zipfile.ZipFile,
    info: zipfile.ZipInfo,
    limit: int,
) -> bytes:
    if info.file_size > limit:
        raise ValueError(f"entry exceeds size limit ({limit} bytes)")
    chunks: list[bytes] = []
    total = 0
    with archive.open(info) as stream:
        while True:
            chunk = stream.read(min(IOS_READ_CHUNK_SIZE, limit - total + 1))
            if not chunk:
                break
            total += len(chunk)
            if total > limit:
                raise ValueError(f"decompressed entry exceeds size limit ({limit} bytes)")
            chunks.append(chunk)
    return b"".join(chunks)


def _read_exact(stream, size: int) -> bytes:
    chunks: list[bytes] = []
    remaining = size
    while remaining > 0:
        chunk = stream.read(min(IOS_READ_CHUNK_SIZE, remaining))
        if not chunk:
            break
        chunks.append(chunk)
        remaining -= len(chunk)
    return b"".join(chunks)


def _verify_macho_arm64_stream(
    stream,
    total_size: int,
    label: str,
    errors: list[str],
) -> None:
    if total_size > MAX_IOS_EXECUTABLE_BYTES:
        errors.append(
            f"{label}: executable exceeds size limit ({MAX_IOS_EXECUTABLE_BYTES} bytes)"
        )
        return
    header = _read_exact(stream, 32)
    if len(header) < 4:
        errors.append(f"{label}: executable is too small to be a Mach-O binary")
        return
    magic = header[:4]
    if magic == MACHO_MAGIC_64_LE:
        _verify_macho_arm64(header, label, errors)
        return
    if magic not in (FAT_MAGIC_BE, FAT_MAGIC_64_BE):
        _verify_macho_arm64(header, label, errors)
        return
    if len(header) < 8:
        errors.append(f"{label}: truncated Fat Mach-O header")
        return
    nfat_arch = struct.unpack_from(">I", header, 4)[0]
    is_fat64 = magic == FAT_MAGIC_64_BE
    entry_size = 32 if is_fat64 else 20
    header_end = 8 + nfat_arch * entry_size
    if nfat_arch == 0 or nfat_arch > MAX_FAT_ARCH_ENTRIES or header_end > total_size:
        errors.append(
            f"{label}: invalid or truncated Fat Mach-O header (nfat_arch={nfat_arch})"
        )
        return
    if header_end > len(header):
        header += _read_exact(stream, header_end - len(header))
    if len(header) < header_end:
        errors.append(
            f"{label}: invalid or truncated Fat Mach-O header (nfat_arch={nfat_arch})"
        )
        return
    consumed = len(header)
    for index in range(nfat_arch):
        entry_offset = 8 + index * entry_size
        if is_fat64:
            cputype, _cpusubtype, slice_offset, slice_size, _align, _reserved = (
                struct.unpack_from(">IIQQII", header, entry_offset)
            )
        else:
            cputype, _cpusubtype, slice_offset, slice_size, _align = (
                struct.unpack_from(">IIIII", header, entry_offset)
            )
        if cputype != MACHO_CPU_TYPE_ARM64:
            continue
        if (
            slice_offset < header_end
            or slice_size < 4
            or slice_offset + slice_size > total_size
            or slice_offset + 4 > MAX_IOS_EXECUTABLE_BYTES
        ):
            errors.append(
                f"{label}: Fat Mach-O arm64 slice out of bounds "
                f"(offset={slice_offset}, size={slice_size}, len={total_size})"
            )
            return
        if slice_offset < consumed:
            slice_magic = header[slice_offset : slice_offset + 4]
        else:
            skip = slice_offset - consumed
            while skip > 0:
                discarded = stream.read(min(IOS_READ_CHUNK_SIZE, skip))
                if not discarded:
                    errors.append(
                        f"{label}: Fat Mach-O arm64 slice out of bounds "
                        f"(offset={slice_offset}, size={slice_size}, len={total_size})"
                    )
                    return
                skip -= len(discarded)
            slice_magic = _read_exact(stream, 4)
        if slice_magic != MACHO_MAGIC_64_LE:
            errors.append(
                f"{label}: Fat Mach-O arm64 slice does not start with 64-bit Mach-O magic"
            )
            return
        return
    errors.append(f"{label}: Fat Mach-O does not contain an arm64 slice")


def _verify_ios_plist_and_executable(
    archive: zipfile.ZipFile,
    file_infos: dict[str, zipfile.ZipInfo],
    prefix: str,
    relative: str,
    errors: list[str],
    *,
    kind_label: str,
) -> None:
    plist_info = file_infos.get(f"{prefix}/Info.plist")
    if plist_info is None or plist_info.file_size <= 0:
        errors.append(f"{relative}: {kind_label} missing non-empty {prefix}/Info.plist")
        return
    if plist_info.file_size > MAX_IOS_PLIST_BYTES:
        errors.append(
            f"{relative}: Info.plist exceeds size limit ({MAX_IOS_PLIST_BYTES} bytes)"
        )
        return

    try:
        plist_bytes = _read_zip_bounded(archive, plist_info, MAX_IOS_PLIST_BYTES)
        plist = plistlib.loads(plist_bytes)
    except Exception as error:
        errors.append(f"{relative}: invalid Info.plist in IPA: {error}")
        return
    if not isinstance(plist, dict):
        errors.append(f"{relative}: Info.plist root is not a dictionary")
        return

    for key in (
        "UISupportedInterfaceOrientations",
        "UISupportedInterfaceOrientations~ipad",
    ):
        value = plist.get(key)
        if (
            not isinstance(value, list)
            or not value
            or not all(isinstance(item, str) for item in value)
            or not set(value).issubset(IOS_SHELL_LANDSCAPE_ORIENTATIONS)
        ):
            errors.append(
                f"{relative}: Info.plist {key} must be non-empty and contain only "
                f"landscape orientations (got {value!r})"
            )

    if plist.get("CADisableMinimumFrameDurationOnPhone") is not True:
        errors.append(
            f"{relative}: Info.plist CADisableMinimumFrameDurationOnPhone must be true"
        )
    for sharing_key in ("UIFileSharingEnabled", "LSSupportsOpeningDocumentsInPlace"):
        if plist.get(sharing_key) is not True:
            errors.append(f"{relative}: Info.plist {sharing_key} must be true")

    icons = plist.get("CFBundleIcons")
    has_bundle_icons = isinstance(icons, dict) and len(icons) > 0
    icon_name = plist.get("CFBundleIconName")
    has_icon_name = isinstance(icon_name, str) and bool(icon_name.strip())
    assets_car = file_infos.get(f"{prefix}/Assets.car")
    has_assets_car = assets_car is not None and assets_car.file_size > 0
    if not (has_bundle_icons or (has_icon_name and has_assets_car)):
        errors.append(
            f"{relative}: {kind_label} missing home screen icon metadata "
            "(requires non-empty CFBundleIcons dict or CFBundleIconName with non-empty Assets.car)"
        )

    exec_name = plist.get("CFBundleExecutable")
    if (
        not isinstance(exec_name, str)
        or not exec_name
        or "/" in exec_name
        or "\\" in exec_name
        or exec_name in (".", "..")
    ):
        errors.append(f"{relative}: Info.plist CFBundleExecutable invalid: {exec_name!r}")
        return
    bin_info = file_infos.get(f"{prefix}/{exec_name}")
    if bin_info is None or bin_info.file_size <= 0:
        errors.append(
            f"{relative}: {kind_label} missing non-empty executable {prefix}/{exec_name}"
        )
        return
    if bin_info.file_size > MAX_IOS_EXECUTABLE_BYTES:
        errors.append(
            f"{relative}: executable {prefix}/{exec_name} exceeds size limit "
            f"({MAX_IOS_EXECUTABLE_BYTES} bytes)"
        )
        return
    if ((bin_info.external_attr >> 16) & 0o111) == 0:
        errors.append(
            f"{relative}: executable {prefix}/{exec_name} lacks Unix executable mode in IPA"
        )
    try:
        with archive.open(bin_info) as bin_stream:
            _verify_macho_arm64_stream(
                bin_stream,
                bin_info.file_size,
                f"{relative}!{prefix}/{exec_name}",
                errors,
            )
    except (KeyError, OSError, RuntimeError) as error:
        errors.append(f"{relative}: cannot read executable {prefix}/{exec_name}: {error}")
        return


def _verify_ios_shell_ipa(
    archive: zipfile.ZipFile,
    infos: list[zipfile.ZipInfo],
    relative: str,
    errors: list[str],
) -> None:
    app_names, file_infos = _collect_ios_ipa_members(
        infos, relative, errors, engine_only=True
    )
    if len(app_names) != 1:
        errors.append(
            f"{relative}: iOS shell IPA must contain exactly one Payload/*.app bundle "
            f"(found {len(app_names)})"
        )
        return

    app_name = next(iter(app_names))
    prefix = f"Payload/{app_name}"
    _verify_ios_plist_and_executable(
        archive, file_infos, prefix, relative, errors, kind_label="iOS shell IPA"
    )


def _verify_ios_ipa(
    archive: zipfile.ZipFile,
    infos: list[zipfile.ZipInfo],
    relative: str,
    errors: list[str],
) -> None:
    app_names, file_infos = _collect_ios_ipa_members(
        infos, relative, errors, engine_only=False
    )
    if len(app_names) != 1:
        errors.append(
            f"{relative}: iOS IPA must contain exactly one Payload/*.app bundle "
            f"(found {len(app_names)})"
        )
        return

    app_name = next(iter(app_names))
    prefix = f"Payload/{app_name}"
    _verify_ios_plist_and_executable(
        archive, file_infos, prefix, relative, errors, kind_label="iOS IPA"
    )

    basic_prefix = f"{prefix}/Data/BasicData/"
    if not any(
        name == f"{prefix}/Data/BasicData" or name.startswith(basic_prefix)
        for name in file_infos
    ):
        errors.append(
            f"{relative}: iOS IPA missing {prefix}/Data/BasicData (engine-only IPA rejected)"
        )

    media_info = file_infos.get(f"{prefix}/Data/media.pak")
    if media_info is None or media_info.file_size <= 0:
        errors.append(
            f"{relative}: iOS IPA missing non-empty {prefix}/Data/media.pak"
        )
    elif media_info.compress_type != zipfile.ZIP_STORED:
        errors.append(
            f"{relative}: {prefix}/Data/media.pak must be uncompressed (STORE), "
            f"got compress_type={media_info.compress_type}"
        )

    system_save_info = file_infos.get(f"{prefix}/Data/Save/System.sav")
    if system_save_info is None or system_save_info.file_size <= 0:
        errors.append(
            f"{relative}: iOS IPA missing non-empty {prefix}/Data/Save/System.sav"
        )


def _sha256_zip_entry(archive: zipfile.ZipFile, info: zipfile.ZipInfo) -> str:
    digest = hashlib.sha256()
    with archive.open(info) as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _verify_ohos_shell_hap(
    archive: zipfile.ZipFile,
    infos: list[zipfile.ZipInfo],
    relative: str,
    errors: list[str],
) -> None:
    entries = {
        info.filename.replace("\\", "/"): info
        for info in infos
        if not info.filename.endswith("/")
    }
    so_info = entries.get(OHOS_SHELL_NATIVE_SO_ENTRY)
    if so_info is None or so_info.file_size <= 0:
        errors.append(
            f"{relative}: OHOS shell HAP missing non-empty {OHOS_SHELL_NATIVE_SO_ENTRY}"
        )
    else:
        try:
            with archive.open(so_info) as stream:
                so_header = stream.read(64)
        except (KeyError, OSError, RuntimeError) as error:
            errors.append(
                f"{relative}: cannot read {OHOS_SHELL_NATIVE_SO_ENTRY}: {error}"
            )
        else:
            _verify_elf_aarch64(
                so_header,
                f"{relative}!{OHOS_SHELL_NATIVE_SO_ENTRY}",
                errors,
            )

    module_info = entries.get(OHOS_SHELL_MODULE_JSON_ENTRY)
    if module_info is None or module_info.file_size <= 0:
        errors.append(
            f"{relative}: OHOS shell HAP missing non-empty {OHOS_SHELL_MODULE_JSON_ENTRY}"
        )
    else:
        try:
            raw_module = _read_zip_bounded(
                archive, module_info, MAX_OHOS_MODULE_JSON_BYTES
            )
            module_doc = json.loads(raw_module.decode("utf-8"))
        except Exception as error:
            errors.append(
                f"{relative}: invalid {OHOS_SHELL_MODULE_JSON_ENTRY} in HAP: {error}"
            )
        else:
            module_obj = module_doc.get("module") if isinstance(module_doc, dict) else None
            abilities = module_obj.get("abilities") if isinstance(module_obj, dict) else None
            if not isinstance(abilities, list) or not abilities:
                errors.append(
                    f"{relative}: {OHOS_SHELL_MODULE_JSON_ENTRY} missing non-empty module.abilities"
                )
            else:
                main_element = module_obj.get("mainElement")
                has_landscape = False
                for ability in abilities:
                    if not isinstance(ability, dict):
                        continue
                    orientation = ability.get("orientation")
                    if isinstance(orientation, str):
                        if "portrait" in orientation.lower():
                            errors.append(
                                f"{relative}: {OHOS_SHELL_MODULE_JSON_ENTRY} ability "
                                f"{ability.get('name')!r} has forbidden portrait orientation: {orientation!r}"
                            )
                        if orientation == OHOS_SHELL_REQUIRED_ORIENTATION:
                            has_landscape = True
                    if main_element and ability.get("name") == main_element:
                        if orientation != OHOS_SHELL_REQUIRED_ORIENTATION:
                            errors.append(
                                f"{relative}: {OHOS_SHELL_MODULE_JSON_ENTRY} main ability "
                                f"{main_element!r} must set orientation={OHOS_SHELL_REQUIRED_ORIENTATION!r} "
                                f"(got {orientation!r})"
                            )
                if not has_landscape:
                    errors.append(
                        f"{relative}: {OHOS_SHELL_MODULE_JSON_ENTRY} missing required "
                        f"orientation={OHOS_SHELL_REQUIRED_ORIENTATION!r}"
                    )

    sys_info = entries.get(OHOS_SHELL_SYSTEM_SAV_ENTRY)
    if sys_info is None or sys_info.file_size <= 0:
        errors.append(
            f"{relative}: OHOS shell HAP missing non-empty {OHOS_SHELL_SYSTEM_SAV_ENTRY}"
        )
    else:
        try:
            actual_sha = _sha256_zip_entry(archive, sys_info)
        except (KeyError, OSError, RuntimeError) as error:
            errors.append(
                f"{relative}: cannot read {OHOS_SHELL_SYSTEM_SAV_ENTRY}: {error}"
            )
        else:
            if actual_sha != RETAIL_SYSTEM_SAV_SHA256:
                errors.append(
                    f"{relative}: {OHOS_SHELL_SYSTEM_SAV_ENTRY} SHA-256 mismatch: "
                    f"{actual_sha} != {RETAIL_SYSTEM_SAV_SHA256}"
                )

    flagged_rawfiles: set[str] = set()
    for name in sorted(entries):
        if not name.startswith(OHOS_SHELL_RAWFILE_PREFIX):
            continue
        rel_in_data = name[len(OHOS_SHELL_RAWFILE_PREFIX) :]
        if (
            _is_forbidden_save_name(name)
            or rel_in_data.casefold().endswith(".prev")
            or (
                rel_in_data.casefold().startswith("save/")
                and rel_in_data != "Save/System.sav"
            )
        ):
            flagged_rawfiles.add(name)
            errors.append(
                f"{relative}: OHOS shell HAP contains forbidden save artifact: {name}"
            )

    manifest_rels: list[str] | None = None
    manifest_info = entries.get(OHOS_SHELL_MANIFEST_ENTRY)
    if manifest_info is None or manifest_info.file_size <= 0:
        errors.append(
            f"{relative}: OHOS shell HAP missing non-empty {OHOS_SHELL_MANIFEST_ENTRY}"
        )
    else:
        try:
            manifest_text = _read_zip_bounded(
                archive, manifest_info, 16 * 1024 * 1024
            ).decode("utf-8")
        except Exception as error:
            errors.append(
                f"{relative}: invalid {OHOS_SHELL_MANIFEST_ENTRY}: {error}"
            )
        else:
            seen_rels: set[str] = set()
            parsed: list[str] = []
            valid_manifest = True
            for lineno, raw_line in enumerate(manifest_text.splitlines(), 1):
                rel_path = raw_line.strip()
                if not rel_path:
                    continue
                path_error = _validate_staging_rel_path(rel_path)
                if path_error is not None:
                    errors.append(
                        f"{relative}: {OHOS_SHELL_MANIFEST_ENTRY}:{lineno}: {path_error}"
                    )
                    valid_manifest = False
                    continue
                if rel_path in OHOS_SHELL_META_FILES:
                    errors.append(
                        f"{relative}: {OHOS_SHELL_MANIFEST_ENTRY}:{lineno}: "
                        f"forbidden meta entry in manifest: {rel_path}"
                    )
                    valid_manifest = False
                    continue
                if rel_path in seen_rels:
                    errors.append(
                        f"{relative}: {OHOS_SHELL_MANIFEST_ENTRY}:{lineno}: "
                        f"duplicate manifest entry: {rel_path}"
                    )
                    valid_manifest = False
                    continue
                seen_rels.add(rel_path)
                parsed.append(rel_path)
                if f"{OHOS_SHELL_RAWFILE_PREFIX}{rel_path}" not in entries:
                    errors.append(
                        f"{relative}: {OHOS_SHELL_MANIFEST_ENTRY}:{lineno}: "
                        f"declared asset missing from HAP: {OHOS_SHELL_RAWFILE_PREFIX}{rel_path}"
                    )
                    valid_manifest = False
            if not parsed:
                errors.append(
                    f"{relative}: {OHOS_SHELL_MANIFEST_ENTRY} contains no file entries"
                )
                valid_manifest = False
            else:
                if "Save/System.sav" not in seen_rels:
                    errors.append(
                        f"{relative}: {OHOS_SHELL_MANIFEST_ENTRY} missing Save/System.sav"
                    )
                for name in sorted(entries):
                    if not name.startswith(OHOS_SHELL_RAWFILE_PREFIX) or name in flagged_rawfiles:
                        continue
                    rel_in_data = name[len(OHOS_SHELL_RAWFILE_PREFIX) :]
                    if rel_in_data in OHOS_SHELL_META_FILES:
                        continue
                    if rel_in_data not in seen_rels:
                        errors.append(
                            f"{relative}: HAP contains asset under {OHOS_SHELL_RAWFILE_PREFIX} "
                            f"not declared in _wolf_manifest.txt: {name}"
                        )
            if valid_manifest:
                manifest_rels = sorted(parsed)

    stamp_info = entries.get(OHOS_SHELL_STAMP_ENTRY)
    if stamp_info is None or stamp_info.file_size <= 0:
        errors.append(
            f"{relative}: OHOS shell HAP missing non-empty {OHOS_SHELL_STAMP_ENTRY}"
        )
    else:
        try:
            stamp_text = _read_zip_bounded(archive, stamp_info, 4096).decode("utf-8")
        except Exception as error:
            errors.append(
                f"{relative}: invalid {OHOS_SHELL_STAMP_ENTRY}: {error}"
            )
        else:
            stamp_body = stamp_text[:-1] if stamp_text.endswith("\n") else stamp_text
            if OHOS_SHELL_SHA256_RE.fullmatch(stamp_body) is None:
                errors.append(
                    f"{relative}: {OHOS_SHELL_STAMP_ENTRY} must be a single 64-hex SHA-256 line: {stamp_text!r}"
                )
            elif manifest_rels is not None:
                digest = hashlib.sha256()
                for rel_path in manifest_rels:
                    entry_info = entries[f"{OHOS_SHELL_RAWFILE_PREFIX}{rel_path}"]
                    digest.update(rel_path.encode("utf-8"))
                    digest.update(b"\0")
                    with archive.open(entry_info) as stream:
                        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                            digest.update(chunk)
                    digest.update(b"\0")
                expected_stamp = digest.hexdigest()
                if stamp_body != expected_stamp:
                    errors.append(
                        f"{relative}: {OHOS_SHELL_STAMP_ENTRY} digest mismatch: "
                        f"stamp={stamp_body[:12]}, expected={expected_stamp[:12]}"
                    )


def _audit_archive(
    path: Path,
    relative: str,
    errors: list[str],
    stats: dict[str, int],
    *,
    platform: str = "generic",
) -> None:
    try:
        with zipfile.ZipFile(path) as archive:
            bad = archive.testzip()
            if bad is not None:
                errors.append(f"{relative}: corrupt ZIP entry: {bad}")
            infos = archive.infolist()
            if platform == "ios" and path.suffix.lower() == ".ipa":
                _verify_ios_ipa(archive, infos, relative, errors)
            elif platform == "ios-shell" and path.suffix.lower() == ".ipa":
                _verify_ios_shell_ipa(archive, infos, relative, errors)
            elif platform == "android-shell" and path.suffix.lower() == ".apk":
                _verify_android_shell_apk(archive, infos, relative, errors)
            elif platform == "ohos-shell" and path.suffix.lower() == ".hap":
                _verify_ohos_shell_hap(archive, infos, relative, errors)
            for info in infos:
                name = info.filename.replace("\\", "/")
                if (
                    platform == "android-shell"
                    and path.suffix.lower() == ".apk"
                    and name in ANDROID_ALLOWED_STOCK_RESOURCES
                ):
                    continue
                if (
                    platform in ("windows", "windows-archive")
                    and path.suffix.lower() == ".zip"
                    and not info.is_dir()
                ):
                    norm_cf = name.casefold()
                    base_cf = PurePosixPath(name).name.casefold()
                    if base_cf == "imouto life.exe" or (
                        platform == "windows" and norm_cf.endswith("bin/wolf_gdext.dll")
                    ):
                        try:
                            with archive.open(info) as stream:
                                pe_header = _read_pe_header(stream)
                        except (KeyError, OSError, RuntimeError) as error:
                            errors.append(
                                f"{relative}: cannot read PE entry {name}: {error}"
                            )
                        else:
                            _verify_pe_amd64(pe_header, f"{relative}!{name}", errors)
                _scan_name(name, errors, f"{relative}!", platform=platform)
                suffix = PurePosixPath(name).suffix.lower()
                if suffix in EXPORT_PACK_SUFFIXES:
                    try:
                        with archive.open(info) as stream:
                            _scan_binary_markers(
                                stream, f"{relative}!{name}", errors
                            )
                    except (KeyError, OSError, RuntimeError) as error:
                        errors.append(
                            f"{relative}: cannot read pack entry {name}: {error}"
                        )
                    continue
                if suffix not in TEXT_SUFFIXES:
                    continue
                try:
                    if info.file_size > LARGE_TEXT_THRESHOLD:
                        with archive.open(info) as stream:
                            _scan_text_stream(
                                stream,
                                f"{relative}!{name}",
                                errors,
                                repo=False,
                            )
                    else:
                        data = archive.read(info)
                        _scan_text(
                            data.decode("utf-8", errors="ignore"),
                            f"{relative}!{name}",
                            errors,
                            repo=False,
                        )
                except (KeyError, OSError, RuntimeError) as error:
                    errors.append(f"{relative}: cannot read text entry {name}: {error}")
                    continue
            stats["archives"] += 1
    except (OSError, RuntimeError, zipfile.BadZipFile):
        errors.append(f"{relative}: invalid archive [redacted]")


def _audit_linux_package(
    path: Path, errors: list[str], stats: dict[str, int], *, expected_build_id: str | None,
    expected_version: str | None, runtime_file: Path | None, data_root: Path | None,
    binary: Path | None, system_save: Path | None, check_source: bool,
) -> None:
    from package import linux_bundle as linux

    if not expected_build_id or not runtime_file:
        errors.append("Linux audit requires --expected-build-id and a trusted --runtime-file")
        return
    match = linux.SOURCE.fullmatch(expected_build_id)
    if not match or expected_version not in (None, match[2]):
        errors.append("invalid Linux source or version")
        return
    if check_source and linux.identity(match[2]) != expected_build_id:
        errors.append("Linux source differs from the current checkout")
        return
    data = data_root or linux.ROOT / "work/Data"
    findings = linux.audit_package(
        path, expected_build_id=expected_build_id, expected_version=match[2],
        runtime_file=runtime_file, binary=binary, data_root=data, system_save=system_save,
    )
    if findings:
        errors.append("Linux package audit failed [redacted]")
        return
    # audit_package has matched both payloads byte for byte to these local inputs.
    for entry in (linux.ROOT / linux.MANIFEST).read_text(encoding="utf-8").splitlines():
        if not entry:
            continue
        findings = []
        _scan_name(entry, findings, "payload", platform="linux-shell")
        if Path(entry).suffix.lower() in TEXT_SUFFIXES:
            _scan_text_file(data / entry, entry, findings, repo=False)
        if findings:
            errors.append("Linux payload contains restricted files or private text [redacted]")
            return
    for item in path.iterdir():
        stats["files"] += 1
        stats["bytes"] += item.stat().st_size
    stats["archives"] += 2
    stats["hashed"] += 3


def _verify_macos_candidate(app: Path, receipt: Path | None, args: argparse.Namespace,
                            errors: list[str], stats: dict[str, int]) -> None:
    from package import macos_bundle as mac

    identity = args.expected_build_id
    if not identity or not mac.SOURCE.fullmatch(identity.encode("utf-8")):
        errors.append("expected a full macOS --expected-build-id")
        return
    version = identity.split("/")[2]
    if args.expected_version not in (None, version) or (
        args.check_source and mac.build_identity(version) != identity
    ):
        errors.append("macOS version or source differs from the requested checkout")
        return
    receipt = receipt or app.parent / "package.json"
    record = mac.checked_receipt(app, receipt)
    if (record["build_id"] != identity or record["version"] != version
            or args.macos_build_number is not None and str(record["build_number"]) != args.macos_build_number
            or args.macos_sign is not None and record["signing"] != args.macos_sign
            or record["notarized"] != args.macos_notarize):
        errors.append("macOS receipt does not match expected source, build number or signing status")
        return
    if receipt.parent == app.parent and {p.name for p in app.parent.iterdir()} != {
        mac.APP, record["dmg"], "package.json", "SHA256SUMS.txt"
    }:
        errors.append("unexpected entries in macOS output directory [redacted]")
        return
    data = Path(args.data_root).absolute() if args.data_root else mac.ROOT / "work/Data"
    save, entries = mac.source_files(data, None)
    if mac.resources_digest(data, entries, mac.icon_bytes(), save=save) != record["resources_sha256"]:
        errors.append("macOS resources do not match local inputs")
        return
    stats["hashed"] += 2


def _verify_android_signing(folder: Path, errors: list[str]) -> None:
    sys.path.insert(0, str(Path(__file__).resolve().parent / "package"))
    try:
        import env_probe
    finally:
        sys.path.pop(0)

    apks = list(folder.glob("*.apk"))
    if len(apks) != 1 or not apks[0].is_file():
        errors.append("expected exactly one release APK")
        return
    tool = os.environ.get("APKSIGNER")
    if not tool:
        sdk = env_probe.find_android_sdk()
        name = "apksigner.bat" if os.name == "nt" else "apksigner"
        tools = list((sdk / "build-tools").glob("*/" + name)) if sdk else []
        tool = str(max(tools, key=lambda t: env_probe._version_sort_key(t.parent.name))) if tools else shutil.which("apksigner")
    if not tool:
        errors.append("apksigner missing, Android signing unverified")
        return
    expected = os.environ.get("IMOUTO_EXPECTED_CERT_SHA256",
                              "568b54bb224985839a636b523eee9699652b789225155f4a15bedacb8915d36f")
    expected = expected.replace(":", "").lower()
    try:
        output = subprocess.check_output(
            [tool, "verify", "--print-certs", str(apks[0])], stderr=subprocess.STDOUT,
            timeout=60, encoding="utf-8", errors="replace",
        )
    except (OSError, subprocess.SubprocessError):
        errors.append("release APK signature verification failed [redacted]")
        return
    subjects = re.findall(r"^Signer #(\S+) certificate DN: (.*)$", output, re.M)
    digests = re.findall(r"^Signer #(\S+) certificate SHA-256 digest: (.*)$", output, re.M)
    if (len(subjects) != 1 or subjects[0][0] != "1" or not subjects[0][1].strip()
            or re.search(r"android\s*debug", subjects[0][1], re.I)
            or not re.fullmatch("[a-f0-9]{64}", expected) or len(digests) != 1
            or digests[0][0] != "1" or digests[0][1].replace(":", "").lower() != expected):
        errors.append("expected one non-debug APK signer matching the release certificate [redacted]")


def _audit_macos_app(
    path: Path, errors: list[str], stats: dict[str, int],
    receipt: Path | None = None,
) -> None:
    try:
        _inspect_macos_app(path, errors, stats, receipt)
    except OSError:
        errors.append("cannot inspect macOS bundle or receipt: check readable paths [redacted]")


def _inspect_macos_app(
    path: Path, errors: list[str], stats: dict[str, int],
    receipt: Path | None,
    candidate: argparse.Namespace | None = None,
) -> None:
    if path.suffix.casefold() != ".app" or not path.is_dir():
        errors.append("macOS audit requires an .app directory; inspect mounted DMG contents separately")
        return

    from package.macos_bundle import audit_app, audit_receipt

    bundle_errors = (audit_app(path, expected_build_id=candidate.expected_build_id,
                               expected_version=candidate.expected_version)
                     if candidate else audit_app(path))
    errors.extend(bundle_errors)
    if bundle_errors:
        return
    if receipt is None:
        sibling = path.parent / "package.json"
        try:
            sibling.lstat()
        except FileNotFoundError:
            pass
        else:
            receipt = sibling
    if receipt is not None:
        receipt_errors = audit_receipt(path, receipt)
        errors.extend(receipt_errors)
        if receipt_errors:
            return
    if candidate:
        _verify_macos_candidate(path, receipt, candidate, errors, stats)
        if errors:
            return

    # Bundle validation rejects redirected paths before payload files are opened.
    for item in sorted(path.rglob("*")):
        if item.is_symlink():
            errors.append("macOS bundle changed during audit: symbolic link found")
            return
        if not item.is_file():
            continue
        relative = item.relative_to(path).as_posix()
        stats["files"] += 1
        stats["bytes"] += item.stat().st_size
        _scan_name(relative, errors, "payload", platform="macos-shell")
        found: list[str] = []
        if item.suffix.lower() == ".plist":
            try:
                with item.open("rb") as handle:
                    values = [plistlib.load(handle)]
                while values:
                    value = values.pop()
                    if isinstance(value, str):
                        _scan_text(value, relative, found, repo=False)
                    elif isinstance(value, dict):
                        values.extend(value.keys())
                        values.extend(value.values())
                    elif isinstance(value, list):
                        values.extend(value)
            except (OSError, ValueError, plistlib.InvalidFileException):
                errors.append(f"{relative}: cannot inspect property list")
        elif item.suffix.lower() in TEXT_SUFFIXES:
            _scan_text_file(item, relative, found, repo=False)
        if found:
            errors.append(f"{relative}: private path, email or development reference found [redacted]")


def _audit_path(
    path: Path,
    platform: str,
    errors: list[str],
    stats: dict[str, int],
    *,
    macos_receipt: Path | None = None,
    expected_build_id: str | None = None,
    expected_version: str | None = None,
    runtime_file: Path | None = None,
    data_root: Path | None = None,
    linux_binary: Path | None = None,
    system_save: Path | None = None,
    check_source: bool = False,
) -> None:
    if platform == "linux-shell":
        try:
            _audit_linux_package(path, errors, stats, expected_build_id=expected_build_id,
                                 expected_version=expected_version, runtime_file=runtime_file,
                                 data_root=data_root, binary=linux_binary, system_save=system_save,
                                 check_source=check_source)
        except (OSError, ValueError, TypeError, OverflowError, RuntimeError):
            errors.append("cannot verify Linux source, runtime or package [redacted]")
        return
    if platform == "macos-shell":
        _audit_macos_app(path, errors, stats, macos_receipt)
        return
    root = path.parent
    if path.is_file():
        relative = path.name
        stats["files"] += 1
        stats["bytes"] += path.stat().st_size
        _scan_name(relative, errors, "payload", platform=platform)
        suffix = path.suffix.lower()
        if suffix in ARCHIVE_SUFFIXES:
            _audit_archive(path, relative, errors, stats, platform=platform)
        elif suffix in EXPORT_PACK_SUFFIXES:
            try:
                with path.open("rb") as handle:
                    _scan_binary_markers(handle, relative, errors)
            except OSError as error:
                errors.append(f"{relative}: cannot read pack file: {error}")
        elif suffix in TEXT_SUFFIXES or path.name.endswith((".sha256", "checksums.txt")):
            _scan_text_file(path, relative, errors, repo=False)
            if path.name in ("checksums.txt", "SHA256SUMS.txt"):
                _verify_checksums(path, errors, stats)
        if platform in ("windows", "windows-archive"):
            name_cf = path.name.casefold()
            if name_cf == "imouto life.exe" or (
                platform == "windows" and name_cf == "wolf_gdext.dll"
            ):
                _verify_pe_file_amd64(path, relative, errors)
        if platform == "ios-shell" and suffix == ".ipa":
            if not fnmatch.fnmatchcase(path.name, IOS_SHELL_IPA_GLOB):
                errors.append(f"iOS shell IPA has unexpected filename: {path.name}")
            manifest = path.parent / "SHA256SUMS.txt"
            if not manifest.is_file():
                errors.append("iOS shell release missing: SHA256SUMS.txt")
            else:
                if path.name not in _checksum_listed_relpaths(manifest):
                    errors.append(
                        f"SHA256SUMS.txt does not cover iOS shell IPA: {path.name}"
                    )
                _verify_checksums(manifest, errors, stats)
        return
    if not path.is_dir():
        errors.append(f"payload path missing: {path}")
        return

    if platform == "windows":
        for required in (
            "Imouto Life.exe",
            "bin/wolf_gdext.dll",
            "Data/media.pak",
            "README.txt",
            "按键功能指引.txt",
            "checksums.txt",
        ):
            target = path / required
            if not target.is_file():
                errors.append(f"Windows release missing: {required}")
            elif required in ("Imouto Life.exe", "bin/wolf_gdext.dll"):
                _verify_pe_file_amd64(target, required, errors)
    elif platform == "android":
        if not any(path.glob("ImoutoLife-*-android-arm64*.apk")):
            errors.append("Android release has no arm64 APK")
        for required in ("README_ANDROID.txt", "checksums.txt", "SHA256SUMS.txt"):
            if not (path / required).is_file():
                errors.append(f"Android release missing: {required}")
    elif platform == "android-shell":
        if not any(path.glob("ImoutoLife-*-shell-android-arm64*.apk")):
            errors.append("Android shell release has no arm64 APK")
        if not (path / "SHA256SUMS.txt").is_file():
            errors.append("Android shell release missing: SHA256SUMS.txt")
        else:
            listed = _checksum_listed_relpaths(path / "SHA256SUMS.txt")
            for apk in path.glob("*.apk"):
                if apk.name not in listed:
                    errors.append("SHA256SUMS.txt does not cover Android APK")
    elif platform == "ohos-shell":
        haps = sorted(
            item for item in path.glob(OHOS_SHELL_HAP_GLOB) if item.is_file()
        )
        if not haps:
            errors.append(
                f"OHOS shell release has no matching HAP ({OHOS_SHELL_HAP_GLOB})"
            )
        manifest = path / "SHA256SUMS.txt"
        if not manifest.is_file():
            errors.append("OHOS shell release missing: SHA256SUMS.txt")
        else:
            listed = _checksum_listed_relpaths(manifest)
            for hap in path.glob("*.hap"):
                if hap.name not in listed:
                    errors.append("SHA256SUMS.txt does not cover OHOS HAP")
    elif platform == "ios":
        if not any(
            any(path.glob(pattern)) for pattern in IOS_FULL_IPA_GLOBS
        ):
            errors.append("iOS release has no unsigned IPA")
        if not (path / "SHA256SUMS.txt").is_file():
            errors.append("iOS release missing: SHA256SUMS.txt")
        else:
            listed = _checksum_listed_relpaths(path / "SHA256SUMS.txt")
            for ipa in path.glob("*.ipa"):
                if ipa.name not in listed:
                    errors.append("SHA256SUMS.txt does not cover iOS IPA")
    elif platform == "ios-shell":
        ipas = sorted(
            item
            for item in path.glob(IOS_SHELL_IPA_GLOB)
            if item.is_file()
        )
        if not ipas:
            errors.append(
                f"iOS shell release has no matching IPA ({IOS_SHELL_IPA_GLOB})"
            )
        manifest = path / "SHA256SUMS.txt"
        if not manifest.is_file():
            errors.append("iOS shell release missing: SHA256SUMS.txt")
        else:
            listed = _checksum_listed_relpaths(manifest)
            for ipa in ipas:
                if ipa.name not in listed:
                    errors.append(
                        f"SHA256SUMS.txt does not cover iOS shell IPA: {ipa.name}"
                    )
    elif platform == "windows-archive":
        _verify_windows_archive_directory(path, errors)

    for item in sorted(path.rglob("*")):
        if not item.is_file():
            continue
        relative = _posix(item, root)
        stats["files"] += 1
        stats["bytes"] += item.stat().st_size
        _scan_name(relative, errors, "payload", platform=platform)
        if platform == "windows-archive" and item.name.casefold() == "imouto life.exe":
            _verify_pe_file_amd64(item, relative, errors)
        suffix = item.suffix.lower()
        if suffix in ARCHIVE_SUFFIXES:
            _audit_archive(item, relative, errors, stats, platform=platform)
        elif suffix in EXPORT_PACK_SUFFIXES:
            try:
                with item.open("rb") as handle:
                    _scan_binary_markers(handle, relative, errors)
            except OSError as error:
                errors.append(f"{relative}: cannot read pack file: {error}")
        elif suffix in TEXT_SUFFIXES or item.name in ("checksums.txt", "SHA256SUMS.txt"):
            _scan_text_file(item, relative, errors, repo=False)
            if item.name in ("checksums.txt", "SHA256SUMS.txt"):
                _verify_checksums(item, errors, stats)


REPO_WALK_SKIP_DIRS = frozenset({
    ".git",
    ".gradle",
    ".hvigor",
    "dist",
    "oh_modules",
    "target",
    "work",
    "__pycache__",
})


def _walk_repo_files(repo: Path) -> list[str]:
    files: list[str] = []
    for directory, dirnames, filenames in os.walk(repo, followlinks=False):
        dirnames[:] = sorted(
            name for name in dirnames if name not in REPO_WALK_SKIP_DIRS
        )
        root = Path(directory)
        for name in sorted(filenames):
            path = root / name
            if path.is_symlink():
                continue
            files.append(path.relative_to(repo).as_posix())
    return files


def _repo_files(repo: Path) -> list[str]:
    git_dir = repo / ".git"
    is_git_root = git_dir.is_file() or (git_dir / "HEAD").is_file()
    if is_git_root:
        try:
            result = subprocess.run(
                ["git", "-C", str(repo), "ls-files"],
                capture_output=True,
                text=True,
                check=False,
            )
        except OSError:
            result = None
        if result is not None and result.returncode == 0:
            return [line.strip() for line in result.stdout.splitlines() if line.strip()]
    return _walk_repo_files(repo)


def _repo_scan(repo: Path) -> list[str]:
    errors: list[str] = []
    for relative in _repo_files(repo):
        normalized = relative.replace("\\", "/")
        parts = PurePosixPath(normalized).parts
        if parts and parts[0] == "dist":
            errors.append(f"{normalized}: forbidden tracked dist/ output in repository")
            continue
        path = repo / relative
        if not path.is_file() or path.suffix.lower() not in TEXT_SUFFIXES:
            continue
        if path.stat().st_size > 4 * 1024 * 1024:
            continue
        _scan_text_file(path, relative, errors, repo=True)
    return errors


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--dist",
        action="append",
        default=[],
        help="release file or directory to audit (repeatable)",
    )
    parser.add_argument(
        "--platform",
        choices=(
            "windows",
            "windows-archive",
            "android",
            "android-shell",
            "ohos-shell",
            "ios",
            "ios-shell",
            "macos-shell",
            "linux-shell",
            "generic",
        ),
        default="generic",
    )
    parser.add_argument(
        "--ohos-hap",
        help="HarmonyOS NEXT .hap file to audit under ohos-shell rules",
    )
    parser.add_argument("--repo-scan", action="store_true")
    parser.add_argument(
        "--macos-receipt",
        help="original package.json for a separately mounted macOS app; otherwise use a sibling receipt if present",
    )
    parser.add_argument("--expected-build-id", help="trusted imouto/<40-hex Git SHA>/<version>/")
    parser.add_argument("--expected-version")
    parser.add_argument("--check-source", action="store_true", help="also require a matching clean checkout")
    parser.add_argument("--data-root", help="trusted unpacked desktop resources")
    parser.add_argument("--runtime-file", "--linux-runtime-file", default=None,
                        help="trusted local Linux Type 2 runtime or APPIMAGETOOL_RUNTIME_FILE")
    parser.add_argument("--linux-binary", help="trusted wolf-shell beside build.json")
    parser.add_argument("--system-save", help="trusted retail System.sav for Linux resource verification")
    parser.add_argument("--macos-build-number")
    parser.add_argument("--macos-sign", choices=["unsigned", "ad-hoc", "developer-id"])
    parser.add_argument("--macos-notarize", action="store_true", help="require a notarized receipt")
    parser.add_argument("--verify-android-signing", action="store_true",
                        help="require apksigner verification against the expected release certificate")
    args = parser.parse_args(argv)
    if args.verify_android_signing and (args.platform != "android-shell" or not args.dist):
        parser.error("--verify-android-signing requires --platform android-shell and --dist")
    if args.ohos_hap and args.platform not in ("generic", "ohos-shell"):
        parser.error("--ohos-hap requires --platform ohos-shell")
    if (args.linux_binary is not None or args.runtime_file is not None or args.system_save is not None) and args.platform != "linux-shell":
        parser.error("Linux input options require --platform linux-shell")
    if (args.macos_build_number is not None or args.macos_sign or args.macos_notarize) and args.platform != "macos-shell":
        parser.error("macOS options require --platform macos-shell")
    if (args.expected_version or args.expected_build_id or args.data_root or args.check_source) and (
        args.platform not in ("linux-shell", "macos-shell") or not args.dist
    ):
        parser.error("desktop source options require a desktop --platform and --dist")
    if args.macos_receipt is not None and (args.platform != "macos-shell" or not args.dist):
        parser.error("--macos-receipt requires --platform macos-shell and --dist")

    errors: list[str] = []
    stats = {"files": 0, "bytes": 0, "archives": 0, "hashed": 0}
    if args.platform in ("linux-shell", "macos-shell") and not args.dist:
        errors.append("missing desktop --dist")
    strict_mac = any((args.expected_build_id is not None, args.expected_version is not None,
                      args.data_root is not None, args.check_source, args.macos_build_number is not None,
                      args.macos_sign, args.macos_notarize))
    for raw_path in args.dist:
        if args.platform == "linux-shell":
            from package import linux_bundle as linux

            try:
                runtime = args.runtime_file if args.runtime_file is not None else os.environ.get("APPIMAGETOOL_RUNTIME_FILE")
                _audit_path(linux.absolute(raw_path), args.platform, errors, stats,
                            runtime_file=linux.absolute(runtime) if runtime else None,
                            expected_build_id=args.expected_build_id, expected_version=args.expected_version,
                            data_root=linux.absolute(args.data_root) if args.data_root is not None else None,
                            linux_binary=linux.absolute(args.linux_binary) if args.linux_binary is not None else None,
                            system_save=linux.absolute(args.system_save) if args.system_save is not None else None,
                            check_source=args.check_source)
            except (OSError, ValueError):
                errors.append("invalid Linux audit path [redacted]")
        elif args.platform == "macos-shell":
            try:
                path = Path(raw_path)
                receipt = Path(args.macos_receipt) if args.macos_receipt is not None else None
                if ".." in path.parts or receipt is not None and ".." in receipt.parts:
                    errors.append("macOS audit paths must not contain parent traversal")
                    continue
                if not path.is_absolute():
                    path = Path.cwd() / path
                if receipt is not None and not receipt.is_absolute():
                    receipt = Path.cwd() / receipt
                if strict_mac:
                    _inspect_macos_app(path, errors, stats, receipt, candidate=args)
                else:
                    _audit_path(path, args.platform, errors, stats, macos_receipt=receipt)
            except (OSError, ValueError, TypeError, KeyError, IndexError, AttributeError, RuntimeError, OverflowError,
                    struct.error, plistlib.InvalidFileException):
                errors.append("cannot inspect macOS bundle or receipt: check readable paths [redacted]")
        else:
            path = Path(raw_path).resolve()
            _audit_path(path, args.platform, errors, stats)
            if args.verify_android_signing and not errors:
                _verify_android_signing(path, errors)
    if args.ohos_hap:
        _audit_path(Path(args.ohos_hap).resolve(), "ohos-shell", errors, stats)
    if args.repo_scan:
        errors.extend(_repo_scan(Path(__file__).resolve().parent.parent))

    if errors:
        print("RELEASE_AUDIT_FAIL" if args.dist or not args.repo_scan else "REPO_AUDIT_FAIL")
        for error in errors:
            print(f"- {error}")
        return 1
    if args.repo_scan and not args.dist:
        print("REPO_AUDIT_OK leaks=0")
        return 0
    print(
        "RELEASE_AUDIT_OK "
        f"files={stats['files']} bytes={stats['bytes']} "
        f"archives={stats['archives']} hashed={stats['hashed']}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
