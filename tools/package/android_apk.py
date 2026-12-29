"""Verify the release APK's compiled manifest, native libraries and staged assets."""

from __future__ import annotations

import argparse
import re
import struct
import zipfile
from pathlib import Path
from typing import BinaryIO


PAGE_SIZE = 16 * 1024
MEDIA = "assets/Data/media.pak"
SHELL = "lib/arm64-v8a/libwolf_shell.so"


def verify_badging(text: str, version: str, code: int) -> None:
    if not 106 <= code <= 2_100_000_000:
        raise ValueError("APK versionCode outside the release upgrade range")
    lines = [line.strip() for line in text.splitlines()]
    packages = [line for line in lines if line.startswith("package:")]
    if len(packages) != 1:
        raise ValueError("aapt2 must report a single Android package")
    expected = {
        "name": "com.inusuku.imoutolife",
        "versionName": version,
        "versionCode": str(code),
    }
    for key, value in expected.items():
        if re.findall(rf"\s{key}='([^']*)'(?=\s|$)", packages[0]) != [value]:
            raise ValueError(f"APK {key} mismatch or ambiguous value")
    if any(re.match(r"(?:application-)?(?:debuggable|testOnly)\b", line, re.I)
           for line in lines):
        raise ValueError("debuggable or test-only APK refused")
    sdk = [line for line in lines if line.startswith(("sdkVersion:", "minSdkVersion:"))]
    if len(sdk) != 1 or not re.fullmatch(r"(?:sdkVersion|minSdkVersion):\s*'26'", sdk[0]):
        raise ValueError("APK minSdkVersion must be 26")
    native = [line for line in lines if line.startswith("native-code:")]
    if len(native) != 1 or not re.fullmatch(r"native-code:\s*'arm64-v8a'", native[0]):
        raise ValueError("APK native-code must be arm64-v8a only")


def verify_elf(stream: BinaryIO, size: int, name: str) -> int:
    header = stream.read(64)
    if (len(header) != 64 or header[:7] != b"\x7fELF\x02\x01\x01"
            or struct.unpack_from("<HHI", header, 16) != (3, 183, 1)
            or struct.unpack_from("<H", header, 52)[0] != 64):
        raise ValueError(f"{name}: expected an ELF64 little-endian AArch64 shared library")
    offset = struct.unpack_from("<Q", header, 32)[0]
    entry_size, count = struct.unpack_from("<HH", header, 54)
    if offset < 64 or entry_size != 56 or offset + count * entry_size > size:
        raise ValueError(f"{name}: invalid ELF program header table")
    stream.seek(offset)
    loads = 0
    file_backed = False
    for index in range(count):
        entry = stream.read(entry_size)
        if len(entry) != entry_size:
            raise ValueError(f"{name}: truncated ELF program header table")
        kind, _, start, address, _, length, memory, align = struct.unpack("<IIQQQQQQ", entry)
        if kind != 1:
            continue
        if length > memory or start + length > size or address + memory > 1 << 64:
            raise ValueError(f"{name}: invalid ELF LOAD[{index}] size")
        # ELF requires congruent file and virtual offsets modulo p_align.
        if align < PAGE_SIZE or align & (align - 1) or (address - start) % align:
            raise ValueError(f"{name}: ELF LOAD[{index}] fails 16 KB alignment (p_align={align})")
        file_backed |= length > 0
        loads += 1
    if not file_backed:
        raise ValueError(f"{name}: missing ELF LOAD segments")
    return loads


def verify_stored(raw: BinaryIO, info: zipfile.ZipInfo, alignment: int) -> None:
    if info.compress_type != zipfile.ZIP_STORED or info.file_size != info.compress_size:
        raise ValueError(f"{info.filename} must be stored uncompressed")
    # Android maps the bytes after the local filename and extra field, not the central header.
    raw.seek(info.header_offset)
    header = raw.read(30)
    if len(header) != 30 or header[:4] != b"PK\x03\x04":
        raise ValueError(f"{info.filename}: invalid ZIP local header")
    flags, method = struct.unpack_from("<HH", header, 6)
    if flags != info.flag_bits or flags & 1 or method != info.compress_type:
        raise ValueError(f"{info.filename}: inconsistent ZIP flags or compression method")
    offset = raw.tell() + sum(struct.unpack_from("<HH", header, 26))
    if offset % alignment:
        raise ValueError(f"{info.filename}: ZIP payload is not {alignment}-byte aligned")


def verify_native(archive: zipfile.ZipFile, raw: BinaryIO) -> tuple[int, int]:
    names = set(archive.namelist())
    if len(names) != len(archive.infolist()) or any(
        info.orig_filename != info.filename or "\\" in info.filename
        or any(part in ("", ".", "..") for part in info.filename.removesuffix("/").split("/"))
        for info in archive.infolist()
    ):
        raise ValueError("APK contains duplicate or non-canonical paths")
    libraries = sorted(name for name in names if name.lower().endswith(".so"))
    if SHELL not in libraries:
        raise ValueError(f"APK missing {SHELL}")
    loads = 0
    for name in libraries:
        if not re.fullmatch(r"lib/arm64-v8a/[^/]+\.so", name):
            raise ValueError(f"unexpected APK native library: {name}")
        info = archive.getinfo(name)
        verify_stored(raw, info, PAGE_SIZE)
        with archive.open(info) as stream:
            loads += verify_elf(stream, info.file_size, name)
    if MEDIA not in names or not archive.getinfo(MEDIA).file_size:
        raise ValueError("APK media.pak is missing or empty")
    verify_stored(raw, archive.getinfo(MEDIA), 4)
    return len(libraries), loads


def verify_payload(apk: Path, staged: Path) -> tuple[int, int]:
    with zipfile.ZipFile(apk) as archive, apk.open("rb") as raw:
        counts = verify_native(archive, raw)
        if archive.testzip() is not None:
            raise ValueError("APK ZIP integrity check failed")
        expected = {f"assets/Data/{p.relative_to(staged).as_posix()}": p
                    for p in staged.rglob("*") if p.is_file()}
        actual = {n for n in archive.namelist() if n.startswith("assets/Data/") and not n.endswith("/")}
        if actual != expected.keys():
            raise ValueError(f"APK assets differ from staging: {sorted(actual ^ expected.keys())}")
        for name, path in expected.items():
            with path.open("rb") as original, archive.open(name) as packed:
                while True:
                    chunk = original.read(1024 * 1024)
                    if chunk != packed.read(1024 * 1024):
                        raise ValueError(f"APK asset content differs from staging: {name}")
                    if not chunk:
                        break
        return counts


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("apk", type=Path)
    parser.add_argument("staged", type=Path)
    parser.add_argument("badging", type=Path)
    parser.add_argument("version")
    parser.add_argument("code", type=int)
    args = parser.parse_args()
    try:
        verify_badging(args.badging.read_text(encoding="utf-8"), args.version, args.code)
        libraries, loads = verify_payload(args.apk, args.staged)
    except (ValueError, KeyError, OSError, EOFError, RuntimeError, struct.error, zipfile.BadZipFile) as exc:
        raise SystemExit(f"error: {exc}") from exc
    print(f"verified APK: com.inusuku.imoutolife {args.version} ({args.code}), minSdkVersion=26, "
          f"arm64-v8a, {libraries} libraries, {loads} ELF LOAD segments aligned to 16 KB, "
          "media.pak=stored, assets match staging")


if __name__ == "__main__":
    main()
