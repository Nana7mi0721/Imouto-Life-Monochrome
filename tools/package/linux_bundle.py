#!/usr/bin/env python3
"""Build wolf-shell and audit an offline Linux AppImage and portable archive."""

from __future__ import annotations

import argparse
import contextlib
import ctypes
from dataclasses import dataclass
import gzip
import hashlib
import io
import json
import os
from pathlib import Path, PurePosixPath
import re
import secrets
import stat
import struct
import subprocess
import sys
import tarfile
import unicodedata
import zlib

if __package__:
    from . import release_data
else:
    import release_data


ROOT = Path(__file__).resolve().parents[2]
WORK = ROOT / "work/out"
DIST = ROOT / "dist"
TARGET = "x86_64-unknown-linux-gnu"
VERSION = r"(?:0|[1-9][0-9]{0,4})(?:\.(?:0|[1-9][0-9]{0,4})){2}(?:-rc[1-9][0-9]{0,4})?"
SOURCE = re.compile(r"imouto/([0-9a-f]{40})/(" + VERSION + r")/")
RETAIL_SYSTEM = "aaf62fc54c1df1ee63f3e5338b05ec349476346ec1a42b532c8cba0e3b3d888d"
SAVE = release_data.SYSTEM_SAVE_REL
MANIFEST = "tools/package/release-data.manifest"
EXE = "usr/bin/wolf-shell"
DATA = "usr/share/ImoutoLifeMonochrome/Data"
DESKTOP = "ImoutoLife.desktop"
ICON = "ImoutoLife.png"
EXECUTABLES = {"AppRun", DESKTOP, EXE}
SQUASHFS_NO_XATTRS = 0x0200
GZIP_HEADER = b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x02\xff"
CHUNK_SIZE = 1024 * 1024
MAX_BINARY_BYTES = 256 * 1024 * 1024
MAX_RUNTIME_BYTES = 32 * 1024 * 1024
MAX_METADATA_BYTES = 4 * 1024 * 1024
INPUTS = ("Cargo.toml", "Cargo.lock", ".cargo", "crates", "platforms/linux", MANIFEST,
          "tools/build-shell-linux.sh", "tools/package-shell-linux.sh",
          "tools/package/linux_bundle.py", "tools/package/release_data.py")
TOOLS = {"git", "cargo", "readelf", "desktop-file-validate", "unsquashfs", "docker"}


class Invalid(ValueError):
    pass


def require(ok, message: str) -> None:
    if not ok:
        raise Invalid(message)


def sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def encoded(record: dict) -> bytes:
    return (json.dumps(record, sort_keys=True, indent=2) + "\n").encode()


def absolute(path) -> Path:
    raw = os.fspath(path)
    require(raw and ".." not in re.split(r"[/\\]", raw) and "\0" not in raw,
            "use paths without parent traversal")
    return Path(raw).absolute()


def _matches_cargo_link(path: Path, info: os.stat_result) -> bool:
    deps = path.parent / "deps"
    if os.path.lexists(deps):
        safe_stat(deps, directory=True)
        return any(
            not stat.S_ISLNK(p.lstat().st_mode) and os.path.samestat(info, p.lstat())
            for p in deps.glob("wolf_shell-*")
        )
    build_root = path.parent / "build"
    if not os.path.lexists(build_root):
        return False
    safe_stat(build_root, directory=True)
    for unit in build_root.iterdir():
        if unit.name != path.name and not unit.name.startswith(f"{path.name}-"):
            continue
        if stat.S_ISLNK(unit.lstat().st_mode) or not stat.S_ISDIR(unit.lstat().st_mode):
            continue
        safe_stat(unit, directory=True)
        for sub in unit.iterdir():
            if stat.S_ISLNK(sub.lstat().st_mode) or not stat.S_ISDIR(sub.lstat().st_mode):
                continue
            safe_stat(sub, directory=True)
            out_dir = sub / "out"
            candidates = out_dir if os.path.lexists(out_dir) else sub
            if os.path.lexists(out_dir):
                safe_stat(out_dir, directory=True)
            for item in candidates.iterdir():
                if item.name not in (path.name, "wolf_shell") and not item.name.startswith("wolf_shell-"):
                    continue
                item_stat = item.lstat()
                if (
                    not stat.S_ISLNK(item_stat.st_mode)
                    and stat.S_ISREG(item_stat.st_mode)
                    and os.path.samestat(info, item_stat)
                ):
                    return True
    return False


def safe_stat(path: Path, *, directory=False, cargo=False) -> os.stat_result:
    info = path.lstat()
    require(not stat.S_ISLNK(info.st_mode) and not getattr(info, "st_file_attributes", 0) & 0x400,
            "links and reparse points are not allowed")
    if directory:
        require(stat.S_ISDIR(info.st_mode), "expected a directory")
    else:
        require(stat.S_ISREG(info.st_mode), "expected a regular file")
        if info.st_nlink != 1:
            # Cargo links the top-level binary to its internal hashed executable.
            require(cargo and info.st_nlink == 2, "hard links are not allowed")
            require(_matches_cargo_link(path, info), "unexpected Cargo hard link")
    return info


def checked(path: Path, *, directory=False, cargo=False) -> os.stat_result:
    require(path.is_absolute() and ".." not in path.parts, "expected an absolute safe path")
    for parent in reversed(path.parents):
        safe_stat(parent, directory=True)
    return safe_stat(path, directory=directory, cargo=cargo)


def mode(info: os.stat_result, wanted: int) -> None:
    if os.name != "nt":
        require(stat.S_IMODE(info.st_mode) == wanted, "incorrect Linux permissions")


@dataclass(frozen=True)
class Asset:
    """Streaming descriptor for a Data/ file hashed in fixed-size chunks."""

    path: Path
    size: int
    sha256: str


def _entry_size(entry: bytes | Asset) -> int:
    return entry.size if isinstance(entry, Asset) else len(entry)


def _entry_sha(entry: bytes | Asset) -> str:
    return entry.sha256 if isinstance(entry, Asset) else sha(entry)


def _entry_matches_path(entry: bytes | Asset, path: Path) -> bool:
    if isinstance(entry, Asset):
        info = checked(path)
        return info.st_size == entry.size and digest(path) == entry.sha256
    return read(path, max_bytes=MAX_BINARY_BYTES) == entry


def read(path: Path, *, cargo=False, max_bytes: int = MAX_BINARY_BYTES) -> bytes:
    before = checked(path, cargo=cargo)
    require(before.st_size <= max_bytes, "input file exceeds size limit")
    chunks: list[bytes] = []
    total = 0
    with path.open("rb") as stream:
        require(os.path.samestat(before, os.fstat(stream.fileno())), "input replaced")
        while True:
            block = stream.read(min(CHUNK_SIZE, max_bytes - total + 1))
            if not block:
                break
            total += len(block)
            require(total <= max_bytes, "input file exceeds size limit")
            chunks.append(block)
    data = b"".join(chunks)
    require(data and len(data) == before.st_size and
            os.path.samestat(before, checked(path, cargo=cargo)), "empty or replaced input file")
    return data


def asset(path: Path) -> Asset:
    before = checked(path)
    value = hashlib.sha256()
    total = 0
    with path.open("rb") as stream:
        require(os.path.samestat(before, os.fstat(stream.fileno())), "input replaced")
        for block in iter(lambda: stream.read(CHUNK_SIZE), b""):
            total += len(block)
            value.update(block)
    require(total and total == before.st_size and
            os.path.samestat(before, checked(path)), "empty or replaced input file")
    return Asset(path, total, value.hexdigest())


def digest(path: Path) -> str:
    before = checked(path)
    value = hashlib.sha256()
    with path.open("rb") as stream:
        require(os.path.samestat(before, os.fstat(stream.fileno())), "artifact replaced")
        for block in iter(lambda: stream.read(CHUNK_SIZE), b""):
            value.update(block)
    require(before.st_size and os.path.samestat(before, checked(path)), "empty or replaced artifact")
    return value.hexdigest()


def write(path: Path, data: bytes, permissions=0o644) -> None:
    checked(path.parent, directory=True)
    with path.open("xb") as stream:
        stream.write(data)
    path.chmod(permissions)


def copy_asset(entry: Asset, path: Path, permissions=0o644) -> None:
    checked(path.parent, directory=True)
    before = checked(entry.path)
    require(before.st_size == entry.size, "asset size changed")
    value = hashlib.sha256()
    copied = 0
    with entry.path.open("rb") as src, path.open("xb") as dst:
        require(os.path.samestat(before, os.fstat(src.fileno())), "asset replaced")
        for block in iter(lambda: src.read(CHUNK_SIZE), b""):
            value.update(block)
            copied += len(block)
            dst.write(block)
    require(copied == entry.size and value.hexdigest() == entry.sha256 and
            os.path.samestat(before, checked(entry.path)), "asset changed during copy")
    path.chmod(permissions)


class _HashingStream:
    """Wrap a binary reader to verify byte count and SHA-256 while streaming."""

    def __init__(self, stream, expected_size: int, expected_sha: str):
        self._stream = stream
        self._expected_size = expected_size
        self._expected_sha = expected_sha
        self._digest = hashlib.sha256()
        self.total = 0

    def read(self, size: int = -1) -> bytes:
        block = self._stream.read(CHUNK_SIZE if size is None or size < 0 else size)
        if block:
            self._digest.update(block)
            self.total += len(block)
        return block

    def verify(self) -> None:
        require(self.total == self._expected_size and self._digest.hexdigest() == self._expected_sha,
                "asset changed while archiving")


def inventory(root: Path) -> tuple[set[str], set[str]]:
    checked(root, directory=True)
    files, dirs, seen = set(), set(), set()
    pending = [root]
    while pending:
        for child in pending.pop().iterdir():
            name = child.relative_to(root).as_posix()
            key = unicodedata.normalize("NFC", name).casefold()
            require(key not in seen and not re.search(r'[\x00-\x1f\\:"]|[. ]$', child.name),
                    "ambiguous name in file tree")
            seen.add(key)
            is_dir = stat.S_ISDIR(child.lstat().st_mode)
            safe_stat(child, directory=is_dir)
            if is_dir:
                dirs.add(name)
                pending.append(child)
            else:
                files.add(name)
    return files, dirs


def private(name: str) -> bool:
    for part in name.casefold().split("/"):
        if (part.startswith(("save", ".imouto", "_bg_resume", "backup", "restore", "recovery"))
                or re.search(r"\.(sav|prev|bak|tmp|old|zip|backup|restore|recovery|orig|journal)", part)
                or any(token in part for token in ("backup", "recover", "rollback", "restore", ".pending"))):
            return True
    return False


def resources(data: Path, system_save: Path | None) -> dict[str, bytes | Asset]:
    manifest = ROOT / MANIFEST
    checked(manifest)
    with contextlib.redirect_stderr(io.StringIO()):
        try:
            names = release_data.read_manifest(manifest)
        except SystemExit:
            raise Invalid("check release-data.manifest") from None
    require("BasicData/CommonEvent.dat" in names and not any(private(n) for n in names),
            "invalid release manifest or save entry")
    files, dirs = inventory(data)
    require(not any(private(n) for n in (files - {SAVE}) | (dirs - {"Save"})),
            "remove player saves, backups and recovery material from Data")
    require(set(names) <= files, "Data does not contain the release manifest")
    if SAVE in files:
        require(digest(data / SAVE) == RETAIL_SYSTEM, "non-retail System.sav in Data")
    retail = WORK / "retail_saves/System.sav"
    template = system_save or (retail if os.path.lexists(retail) else data / SAVE)
    seed = read(template, max_bytes=MAX_METADATA_BYTES)
    require(template.name == "System.sav" and sha(seed) == RETAIL_SYSTEM,
            "expected the pinned retail System.sav")
    icon = read(ROOT / "crates/wolf-shell/assets/icons/icon_taskbar_48.png", max_bytes=MAX_METADATA_BYTES)
    require(icon.startswith(b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR" + struct.pack(">II", 48, 48))
            and icon.endswith(b"IEND\xaeB\x60\x82"), "invalid taskbar PNG")
    payload: dict[str, bytes | Asset] = {ICON: icon, ".DirIcon": icon, f"{DATA}/{SAVE}": seed}
    for name in ("AppRun", DESKTOP):
        payload[name] = read(ROOT / "platforms/linux" / name, max_bytes=MAX_METADATA_BYTES)
    for name in names:
        payload[f"{DATA}/{name}"] = asset(data / name)
    return payload


def run(*args, cwd=None, env=None) -> bytes:
    name = args[0] if args[0] in TOOLS else "appimagetool"
    try:
        result = subprocess.run(args, cwd=cwd or ROOT, env=env, stdout=subprocess.PIPE,
                                stdin=subprocess.DEVNULL, stderr=subprocess.PIPE)
    except OSError:
        raise Invalid(f"cannot start {name}, check local tools") from None
    require(result.returncode == 0, f"{name} failed, check local tools and inputs")
    return result.stdout


def preview_head() -> str:
    git = ROOT / ".git"
    if git.is_file():
        git = ROOT / git.read_text(encoding="utf-8").strip().removeprefix("gitdir: ")
    head = (git / "HEAD").read_text(encoding="utf-8").strip()
    if not head.startswith("ref: "):
        return head
    ref = head[5:]
    require(ref.startswith("refs/") and ".." not in ref and "\\" not in ref, "invalid Git ref")
    if (git / "commondir").is_file():
        git = git / (git / "commondir").read_text(encoding="utf-8").strip()
    if (git / ref).is_file():
        return (git / ref).read_text(encoding="ascii").strip()
    for row in (git / "packed-refs").read_text(encoding="utf-8").splitlines():
        if row.endswith(" " + ref):
            return row.partition(" ")[0]
    raise Invalid("cannot read Git HEAD")


def identity(version: str, *, preview=False) -> str:
    if preview:
        head = preview_head()
    else:
        head = run("git", "rev-parse", "--verify", "HEAD").decode("ascii").strip()
        require(not run("git", "status", "--porcelain", "--untracked-files=all", "--", *INPUTS),
                "commit changes to Linux build inputs first")
    value = f"imouto/{head}/{version}/"
    require(SOURCE.fullmatch(value), "expected full Git HEAD and release version")
    require((os.environ.get("IMOUTO_BUILD_ID") or value) == value,
            "IMOUTO_BUILD_ID disagrees with HEAD or version")
    return value


def native_host() -> str:
    require(sys.platform == "linux" and os.uname().machine == "x86_64",
            "requires native x86_64 Linux with glibc")
    result = os.confstr("CS_GNU_LIBC_VERSION") or ""
    require(re.fullmatch(r"glibc [0-9]+\.[0-9]+", result), "cannot identify host glibc")
    return result.split()[1]


def region(raw: bytes, off: int, size: int) -> bytes:
    require(0 <= off <= len(raw) and 0 <= size <= len(raw) - off, "invalid ELF file bounds")
    return raw[off:off + size]


def elf_string(table: bytes, index: int) -> bytes:
    end = table.find(b"\0", index)
    require(0 <= index <= end, "invalid ELF string")
    return table[index:end]


def elf_layout(raw: bytes, *, runtime=False):
    header = struct.unpack_from("<16sHHIQQQIHHHHHH", raw)
    ident, kind, machine, ver, entry, ph, sh, flags, size, ps, pn, ss, sn, names = header
    require(ident[:7] == b"\x7fELF\x02\x01\x01" and ident[7] in (0, 3)
            and ident[8:] == (b"AI\x02" + bytes(5) if runtime else bytes(8))
            and (machine, ver, flags, size, ps, ss) == (62, 1, 0, 64, 56, 64)
            and kind in (2, 3) and 0 < pn < 256 and 0 < names < sn and ph >= 64
            and ph + pn * ps <= sh and sh + sn * ss <= len(raw),
            "expected native little-endian ELF64 x86_64")
    segments = list(struct.iter_unpack("<II6Q", region(raw, ph, pn * ps)))
    sections = list(struct.iter_unpack("<IIQQQQIIQQ", region(raw, sh, sn * ss)))
    table = region(raw, *sections[names][4:6])
    locations = {}
    entry_offsets = []
    for section in sections[1:]:
        name = elf_string(table, section[0])
        require(b"android" not in name.lower(), "Android ELF not supported")
        if name == b".rodata":
            require(not section[2] & 4, "executable ELF rodata")
        if name in (b".rodata", b".digest_md5"):
            require(name not in locations and section[1] == 1, "ambiguous ELF data section")
        if section[1] != 8:
            start, length = section[4:6]
            require(start + length <= len(raw), "truncated ELF section")
            if (section[1] == 1 and section[2] & 6 == 6
                    and section[3] <= entry < section[3] + length):
                require(any(s[0] == 1 and s[1] & 1 and s[2] <= start
                            and start + length <= s[2] + s[5] and
                            section[3] == s[3] + start - s[2] for s in segments),
                        "entry section outside executable mapping")
                entry_offsets.append(start + entry - section[3])
            if name == b".rodata" and not runtime:
                require(section[2] & 2 and any(s[0] == 1 and s[1] & 4 and
                        s[2] <= start and start + length <= s[2] + s[5] and
                        section[3] == s[3] + start - s[2] for s in segments),
                        "build identity outside mapped rodata")
            locations[name] = (start, length)
    # Type 2 uses the larger of the last section end and the section table end.
    require(max(sh + ss * sn, sum(sections[-1][4:6])) == len(raw), "unexpected ELF trailer")
    for tag, perm, off, addr, _, length, mem, align in segments:
        require(off + length <= len(raw), "truncated ELF segment")
        if tag == 2:
            require(length % 16 == 0, "invalid ELF dynamic table")
        if tag == 1:
            # Linux maps x86_64 loads on 4 KiB boundaries even for smaller p_align.
            require(length <= mem and addr + mem < 1 << 64 and addr % 4096 == off % 4096
                    and (align < 2 or (align & (align - 1) == 0
                    and addr % align == off % align)), "invalid ELF load segment")
            if addr <= entry < addr + mem:
                require(perm & 1 and entry_offsets == [off + entry - addr],
                        "ELF entry does not match executable code")
        if runtime and tag == 3:
            raise Invalid("Type 2 runtime must be static, without PT_INTERP")
        if runtime and tag == 2:
            # Static PIE may contain relocations, but cannot require shared libraries.
            for key, _ in struct.iter_unpack("<qQ", region(raw, off, length)):
                if key == 0:
                    break
                require(key != 1, "Type 2 runtime requires shared libraries")
            else:
                raise Invalid("unterminated runtime dynamic table")
        if tag == 4:
            require(b"Android\0" not in region(raw, off, length), "Android ABI not supported")
    require(entry and len(entry_offsets) == 1, "ELF entry is not executable")
    pos = entry_offsets[0]
    ro, length = locations.get(b".rodata", (0, 0))
    require(pos >= size and not ph <= pos < ph + pn * ps and not sh <= pos < sh + sn * ss
            and not ro <= pos < ro + length, "ELF entry overlaps headers or rodata")
    return segments, locations


def inspect_elf(raw: bytes, build_id: str) -> dict:
    """Return load-time requirements without loading the executable or shared objects."""
    require(SOURCE.fullmatch(build_id), "invalid expected build identity")
    segments, locations = elf_layout(raw)
    interp = [region(raw, s[2], s[5]) for s in segments if s[0] == 3]
    require(interp == [b"/lib64/ld-linux-x86-64.so.2\0"], "expected Linux GNU x86_64 loader")
    loads = [s for s in segments if s[0] == 1 and s[1] & 4]

    def mapped(address, length):
        matches = [s[2] + address - s[3] for s in loads
                   if s[3] <= address and address + length <= s[3] + s[5]]
        require(len(matches) == 1, "ELF dynamic data is not mapped")
        return matches[0]

    stamps = set(re.findall(rb"imouto/[0-9a-f]{40}/[0-9A-Za-z.-]+/", raw))
    require(stamps == {build_id.encode()} and b".rodata" in locations,
            "missing, stale or mixed embedded build identity")
    off, length = locations[b".rodata"]
    require(build_id.encode() in region(raw, off, length), "build identity outside mapped rodata")
    dynamic = [s for s in segments if s[0] == 2]
    require(len(dynamic) == 1 and mapped(dynamic[0][3], dynamic[0][5]) == dynamic[0][2],
            "missing ELF dynamic table")
    tags = {}
    libs = []
    for tag, value in struct.iter_unpack("<qQ", region(raw, dynamic[0][2], dynamic[0][5])):
        if tag == 0:
            break
        if tag == 1:
            libs.append(value)
        elif tag in (5, 10, 0x6ffffffe, 0x6fffffff):
            require(tag not in tags, "duplicate ELF dynamic tag")
            tags[tag] = value
        else:
            require(tag not in (15, 29) and not 0x6000000f <= tag <= 0x60000012,
                    "unexpected ELF search path or ABI")
    else:
        raise Invalid("unterminated dynamic table")
    require(libs and len(tags) == 4, "missing DT_NEEDED or ELF version requirements")
    strings = region(raw, mapped(tags[5], tags[10]), tags[10])
    needed = sorted(elf_string(strings, i).decode("ascii") for i in libs)
    require("libc.so.6" in needed and len(set(needed)) == len(needed)
            and all(re.fullmatch(r"(?:lib[A-Za-z0-9_+.-]+\.so(?:\.[0-9]+)*|ld-linux-x86-64\.so\.2)", lib)
                    and not lib.startswith("libandroid.") for lib in needed), "invalid DT_NEEDED")
    versions = set()
    addr = tags[0x6ffffffe]
    count = tags[0x6fffffff]
    require(0 < count <= len(libs) + 1, "invalid version requirement count")
    for idx in range(count):
        ver, num, file, aux, nxt = struct.unpack_from("<HHIII", raw, mapped(addr, 16))
        owner = elf_string(strings, file).decode("ascii")
        require(ver == 1 and 0 < num <= 4096 and aux >= 16 and
                (owner in needed or owner == "ld-linux-x86-64.so.2") and
                (nxt >= 16 if idx + 1 < count else nxt == 0), "invalid ELF version chain")
        pos = addr + aux
        for i in range(num):
            _, _, _, name, step = struct.unpack_from("<IHHII", raw, mapped(pos, 16))
            require(step >= 16 if i + 1 < num else step == 0, "invalid ELF version link")
            label = elf_string(strings, name).decode("ascii")
            if label.startswith("GLIBC_"):
                require(re.fullmatch(r"GLIBC_(?:[0-9]+(?:\.[0-9]+){1,2}|ABI_DT_RELR)", label),
                        "unknown glibc requirement")
                versions.add(label)
            pos += step
        addr += nxt
    numbers = [v[6:] for v in versions if v[6:7].isdigit()]
    require(numbers, "missing glibc version information")
    if "GLIBC_ABI_DT_RELR" in versions:
        numbers.append("2.36")
    return {"elf": "ELF64 EM_X86_64 Linux GNU", "interpreter": interp[0][:-1].decode(),
            "dt_needed": needed, "glibc_versions": sorted(versions),
            "glibc_required": max(numbers, key=lambda n: tuple(map(int, n.split("."))))}


def cross_check(path: Path, info: dict) -> None:
    result = run("readelf", "--wide", "--dynamic", "--version-info", path,
                 env=dict(os.environ, LC_ALL="C")).decode("ascii", "replace")
    libs = sorted(re.findall(r"\(NEEDED\)\s+Shared library: \[([^\]]+)\]", result))
    versions = sorted(set(re.findall(r"\bName: (GLIBC_[\w.]+)", result)))
    require(libs == info["dt_needed"] and versions == info["glibc_versions"],
            "readelf disagrees with ELF dynamic requirements")


def build_record(raw: bytes, build_id: str, host: str) -> dict:
    info = inspect_elf(raw, build_id)
    require(isinstance(host, str) and re.fullmatch(r"[0-9]+\.[0-9]+", host),
            "invalid build host glibc")
    return dict(info, schema="imouto-linux-build-v1", target=TARGET,
                build_id=build_id, version=build_id.split("/")[2], git_sha=build_id.split("/")[1],
                executable_sha256=sha(raw), build_host_glibc=host, minimum_tested_glibc=None)


def binary_input(path: Path, build_id: str) -> tuple[bytes, dict]:
    mode(checked(path), 0o755)
    raw = read(path, max_bytes=MAX_BINARY_BYTES)
    receipt = read(path.with_name("build.json"), max_bytes=MAX_METADATA_BYTES)
    record = json.loads(receipt)
    require(isinstance(record, dict), "expected build.json")
    expected = build_record(raw, build_id, record.get("build_host_glibc"))
    require(receipt == encoded(expected), "binary and build.json disagree")
    return raw, expected


def layout(payload: dict[str, bytes | Asset]) -> dict[str, int]:
    modes = {"/": 0o755}
    for name in sorted(payload):
        for parent in reversed(PurePosixPath(name).parents[:-1]):
            modes[parent.as_posix()] = 0o755
        modes[name] = 0o755 if name in EXECUTABLES else 0o644
    return modes


def stage(app: Path, payload: dict[str, bytes | Asset]) -> None:
    for name, permissions in layout(payload).items():
        if name in payload:
            entry = payload[name]
            if isinstance(entry, Asset):
                copy_asset(entry, app / name, permissions)
            else:
                write(app / name, entry, permissions)
        else:
            directory = app if name == "/" else app / name
            directory.mkdir()
            directory.chmod(permissions)


def verify_stage(app: Path, payload: dict[str, bytes | Asset]) -> None:
    files, dirs = inventory(app)
    modes = layout(payload)
    require(files == payload.keys() and dirs == modes.keys() - files - {"/"}, "AppDir inventory changed")
    for name, permissions in modes.items():
        path = app if name == "/" else app / name
        mode(checked(path, directory=name not in files), permissions)
        if name in files:
            require(_entry_matches_path(payload[name], path), "AppDir bytes changed")


def tar_entries(stem: str, payload: dict[str, bytes | Asset]):
    for name, permissions in layout(payload).items():
        item = tarfile.TarInfo(stem if name == "/" else f"{stem}/{name}")
        item.mode = permissions
        body = payload.get(name, b"")
        item.size = _entry_size(body)
        if name not in payload:
            item.type = tarfile.DIRTYPE
        yield item, body


def make_tar(path: Path, stem: str, payload: dict[str, bytes | Asset]) -> None:
    with path.open("xb") as out, gzip.GzipFile(filename="", mode="wb", fileobj=out, mtime=0, compresslevel=9) as gz:
        with tarfile.open(fileobj=gz, mode="w|", format=tarfile.PAX_FORMAT) as tar:
            for item, body in tar_entries(stem, payload):
                if isinstance(body, Asset):
                    before = checked(body.path)
                    require(before.st_size == body.size, "asset size changed")
                    with body.path.open("rb") as src:
                        require(os.path.samestat(before, os.fstat(src.fileno())), "asset replaced")
                        wrapped = _HashingStream(src, body.size, body.sha256)
                        tar.addfile(item, wrapped)
                        wrapped.verify()
                    require(os.path.samestat(before, checked(body.path)), "asset replaced")
                else:
                    tar.addfile(item, io.BytesIO(body))
    path.chmod(0o644)


def verify_tar(path: Path, stem: str, payload: dict[str, bytes | Asset]) -> None:
    # Compare canonical PAX headers as well as contents, including otherwise hidden records.
    before = checked(path)
    mode(before, 0o644)
    with path.open("rb") as source:
        require(os.path.samestat(before, os.fstat(source.fileno())), "archive replaced")
        require(source.read(len(GZIP_HEADER)) == GZIP_HEADER, "unexpected gzip header")
    with gzip.open(path, "rb") as gz:
        for item, body in tar_entries(stem, payload):
            header = item.tobuf(tarfile.PAX_FORMAT, encoding="utf-8")
            size = _entry_size(body)
            padding = bytes(-size % tarfile.BLOCKSIZE)
            require(gz.read(len(header)) == header, "unexpected tar member, mode or content")
            if isinstance(body, Asset):
                value = hashlib.sha256()
                remaining = size
                while remaining > 0:
                    block = gz.read(min(CHUNK_SIZE, remaining))
                    require(block, "unexpected tar member, mode or content")
                    value.update(block)
                    remaining -= len(block)
                require(value.hexdigest() == body.sha256, "unexpected tar member, mode or content")
            else:
                require(gz.read(size) == body, "unexpected tar member, mode or content")
            require(gz.read(len(padding)) == padding, "unexpected tar member, mode or content")
        end = 1024 + (-(gz.tell() + 1024) % tarfile.RECORDSIZE)
        require(gz.read(end + 1) == bytes(end), "unexpected tar trailer")
    require(os.path.samestat(before, checked(path)), "archive replaced")


def runtime_slot(runtime: bytes) -> int:
    _, sections = elf_layout(runtime, runtime=True)
    offset, size = sections.get(b".digest_md5", (0, 0))
    require(offset >= 64 and size == 16 and runtime[offset:offset + size] == bytes(16),
            "expected local unsigned Type 2 runtime with empty digest slot")
    return offset


def image_header(path: Path, runtime: bytes, count: int) -> None:
    mode(checked(path), 0o755)
    slot = runtime_slot(runtime)
    with path.open("rb") as stream:
        prefix = stream.read(len(runtime))
        require(prefix[:slot] == runtime[:slot] and prefix[slot + 16:] == runtime[slot + 16:],
                "AppImage does not contain the selected runtime")
        # The legacy embedded MD5 follows libappimage-specific section rules.
        # The package receipt pins the complete file with SHA-256.
        require(any(prefix[slot:slot + 16]), "missing AppImage digest")
        start = stream.read(96)
        fields = struct.unpack("<5I6H8Q", start)
        used = fields[12]
        size = path.stat().st_size - len(runtime)
        require(start[:4] == b"hsqs" and fields[1] == count and fields[9:11] == (4, 0)
                and fields[5] in (1, 2, 3, 4, 5, 6) and 12 <= fields[6] <= 20
                and fields[3] == 1 << fields[6] and fields[7] & SQUASHFS_NO_XATTRS
                and fields[14] == 0xffffffffffffffff
                and 96 <= fields[15] < fields[16] < used
                and used <= size and size in (used, (used + 4095) & ~4095),
                "invalid SquashFS at Type 2 ELF boundary")
        stream.seek(len(runtime) + used)
        for block in iter(lambda: stream.read(CHUNK_SIZE), b""):
            require(not any(block), "nonzero SquashFS padding")


def verify_pseudo(raw: bytes, payload: dict[str, bytes | Asset]) -> None:
    # unsquashfs -pf streams escaped names and regular file data without extracting any paths.
    marker = b"#\n# START OF DATA - DO NOT MODIFY\n#\n"
    start = raw.find(marker)
    require(0 < start < 4 * 1024 * 1024, "missing SquashFS pseudo listing")
    remaining = layout(payload)
    cursor = start + len(marker)
    view = memoryview(raw)
    for line in raw[:start].decode("utf-8").splitlines():
        match = re.fullmatch(r"((?:\\ |[^\\ ])+) ([DR]) [0-9]+ ([0-7]+) 0 0(.*)", line)
        require(match, "unexpected SquashFS member or ownership")
        name = match[1].replace("\\ ", " ")
        require(remaining.pop(name, None) == int(match[3], 8), "unexpected SquashFS path or mode")
        if name in payload:
            body = payload[name]
            size = _entry_size(body)
            offset = cursor - start - len(marker)
            # Squashfs-tools 4.5 omits the sparse flag introduced in later pseudo files.
            fields = f" {size} {offset}"
            require(match[2] == "R" and match[4] in (fields, fields + " 0", fields + " 1")
                    and cursor + size <= len(raw), "SquashFS payload differs from inputs")
            if isinstance(body, Asset):
                value = hashlib.sha256()
                pos = cursor
                end = cursor + size
                while pos < end:
                    step = min(CHUNK_SIZE, end - pos)
                    value.update(view[pos:pos + step])
                    pos += step
                require(value.hexdigest() == body.sha256, "SquashFS payload differs from inputs")
            else:
                require(raw.startswith(body, cursor), "SquashFS payload differs from inputs")
            cursor += size
        else:
            require(match[2] == "D" and not match[4], "expected SquashFS directory")
    require(not remaining and cursor == len(raw), "incomplete or extra SquashFS data")


def audit_image() -> str:
    image = os.environ.get("IMOUTO_LINUX_AUDIT_IMAGE", "")
    require(not image or re.fullmatch(r"[a-z0-9][a-z0-9._:/@-]{0,254}", image),
            "invalid IMOUTO_LINUX_AUDIT_IMAGE")
    return image


def squashfs_listing(path: Path, offset: int) -> bytes:
    image = audit_image()
    # On Debian 12, '-pf -' creates a file named '-' in the audited directory.
    flags = ("-quiet", "-no-progress", "-strict-errors", "-offset", str(offset), "-pf", "/dev/stdout")
    if image:
        require("," not in str(path), "comma in Docker mount path")
        return run("docker", "run", "--rm", "--pull=never", "--network=none", "--read-only",
                   "--cap-drop=ALL", "--security-opt=no-new-privileges", "--entrypoint=unsquashfs",
                   "--mount", f"type=bind,src={path},dst=/input.AppImage,readonly",
                   "--env", "LC_ALL=C", image, *flags, "/input.AppImage")
    return run("unsquashfs", *flags, path, cwd=path.parent, env=dict(os.environ, LC_ALL="C"))


def inspect_image(path: Path, runtime: bytes, payload: dict[str, bytes | Asset]) -> str:
    pinned = digest(path)
    image_header(path, runtime, len(layout(payload)))
    output = squashfs_listing(path, len(runtime))
    verify_pseudo(output, payload)
    require(digest(path) == pinned, "AppImage changed during inspection")
    return pinned


def package_record(build: dict, payload: dict[str, bytes | Asset], runtime: bytes,
                   image: str, archive: str) -> dict:
    members = {name: _entry_sha(body) for name, body in payload.items()}
    return dict(schema="imouto-linux-package-v1", build=build,
                launch={"entry": "AppRun", "desktop": DESKTOP, "executable": EXE,
                        "default_args": [], "forward_arguments": True, "data": DATA,
                        "save": "$XDG_DATA_HOME/ImoutoLifeMonochrome/Save",
                        "fallback": "$HOME/.local/share/ImoutoLifeMonochrome/Save"},
                runtime_sha256=sha(runtime), appimage_sha256=image, tar_gz_sha256=archive,
                payload_files=len(members), payload_sha256=sha(encoded(members)),
                system_save_sha256=RETAIL_SYSTEM,
                untested=["minimum OS/glibc", "X11", "Wayland", "SteamOS", "FUSE/read-only mount",
                          "portal", "fonts", "audio", "XDG saves"])


def names(build_id: str) -> tuple[str, str, str]:
    stem = f"ImoutoLife-{build_id.split('/')[2]}-shell-linux-x86_64"
    return stem, stem + ".AppImage", stem + ".tar.gz"


def receipts(record: dict) -> dict[str, bytes]:
    _, image, archive = names(record["build"]["build_id"])
    raw = encoded(record)
    sums = (f"{record['appimage_sha256']}  {image}\n"
            f"{record['tar_gz_sha256']}  {archive}\n{sha(raw)}  package.json\n")
    return {"package.json": raw, "SHA256SUMS.txt": sums.encode()}


def verify_output(folder: Path, payload: dict[str, bytes | Asset], runtime: bytes,
                  build: dict, pinned: dict) -> None:
    stem, image, archive = names(build["build_id"])
    require(inventory(folder) == ({image, archive, "package.json", "SHA256SUMS.txt"}, set()),
            "unexpected output inventory")
    mode(checked(folder / image), 0o755)
    verify_tar(folder / archive, stem, payload)
    current = package_record(build, payload, runtime, digest(folder / image), digest(folder / archive))
    require(current == pinned, "container or source changed after verification")
    for name, body in receipts(current).items():
        mode(checked(folder / name), 0o644)
        require(read(folder / name, max_bytes=MAX_METADATA_BYTES) == body, "invalid package receipt or checksums")


def default_binary(build_id: str) -> Path:
    _, head, version, _ = build_id.split("/")
    return WORK / "linux-shell" / head / version / "wolf-shell"


def audit_package(folder: Path, *, expected_build_id: str, runtime_file: Path,
                  expected_version: str | None = None, binary: Path | None = None,
                  data_root: Path | None = None, system_save: Path | None = None) -> list[str]:
    """Check both artifacts against trusted local inputs. Return [] on success or redacted errors."""
    try:
        match = SOURCE.fullmatch(expected_build_id)
        require(match and expected_version in (None, match[2]), "incorrect expected build identity")
        folder = absolute(folder)
        exe = absolute(binary) if binary is not None else default_binary(expected_build_id)
        data = absolute(data_root) if data_root is not None else ROOT / "work/Data"
        template = absolute(system_save) if system_save is not None else None
        runtime = read(absolute(runtime_file), max_bytes=MAX_RUNTIME_BYTES)
        raw, build = binary_input(exe, expected_build_id)
        payload = resources(data, template)
        payload[EXE] = raw
        _, image, archive = names(expected_build_id)
        image_hash = inspect_image(folder / image, runtime, payload)
        record = package_record(build, payload, runtime, image_hash, digest(folder / archive))
        verify_output(folder, payload, runtime, build, record)
    except Invalid as error:
        return [str(error)]
    except (OSError, TypeError, ValueError, EOFError, struct.error, zlib.error, OverflowError, RecursionError):
        return ["cannot audit Linux package, check files, tools and permissions"]
    return []


def ensure_dir(path: Path) -> None:
    require((path.is_relative_to(WORK) or path.is_relative_to(DIST)) and ".." not in path.parts,
            "output must stay under dist or work/out")
    checked(ROOT, directory=True)
    for parent in [*reversed(path.parents), path]:
        if parent.is_relative_to(ROOT) and parent != ROOT:
            parent.mkdir(exist_ok=True)
            safe_stat(parent, directory=True)


def reserve(dest: Path) -> tuple[Path, os.stat_result]:
    require(
        (dest.is_relative_to(WORK) and dest != WORK) or (dest.is_relative_to(DIST) and dest != DIST),
        "output must stay under dist or work/out",
    )
    ensure_dir(dest.parent)
    ensure_dir(WORK)
    require(not os.path.lexists(dest), "output already exists, choose a fresh directory")
    temp = WORK / ("linux-stage-" + secrets.token_hex(12))
    temp.mkdir(mode=0o700)
    return temp, checked(temp, directory=True)


def unchanged(path: Path, original: os.stat_result) -> None:
    require(os.path.samestat(original, checked(path, directory=True)), "staging directory replaced")


def rename_exclusive(source: Path, dest: Path) -> None:
    libc = ctypes.CDLL(None, use_errno=True)
    require(hasattr(libc, "renameat2"), "Linux renameat2 with RENAME_NOREPLACE is required")
    rename = libc.renameat2
    rename.argtypes = (ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint)
    rename.restype = ctypes.c_int
    # Holding parent descriptors prevents a parent path substitution during the rename.
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
    with contextlib.ExitStack() as stack:
        parents = []
        for path in (source.parent, dest.parent):
            before = checked(path, directory=True)
            fd = os.open(path, flags)
            stack.callback(os.close, fd)
            require(os.path.samestat(before, os.fstat(fd)), "output parent changed")
            parents.append(fd)
        require(rename(parents[0], os.fsencode(source.name), parents[1], os.fsencode(dest.name), 1) == 0,
                "atomic publication failed, output exists or filesystem lacks RENAME_NOREPLACE")


def publish(temp: Path, original: os.stat_result, folder_id: os.stat_result, dest: Path) -> None:
    unchanged(temp, original)
    unchanged(temp / "output", folder_id)
    checked(dest.parent, directory=True)
    require(not os.path.lexists(dest), "output was claimed during packaging")
    rename_exclusive(temp / "output", dest)


def build(args, build_id: str, dest: Path, host: str | None) -> None:
    command = ["cargo", "check" if args.check_only else "build", "--locked", "--offline",
               "-p", "wolf-shell", "--bin", "wolf-shell", "--target", TARGET]
    if not args.check_only:
        command.extend(["--profile", "release-dist"])
    print(" ".join(command))
    if args.dry_run:
        return
    target_dir = WORK / "linux-target"
    env = dict(os.environ, IMOUTO_BUILD_ID=build_id, CARGO_TARGET_DIR=str(target_dir))
    if args.check_only:
        run(*command, env=env)
        return
    temp, original = reserve(dest)
    ensure_dir(target_dir)
    run(*command, env=env)
    source = target_dir / TARGET / "release-dist/wolf-shell"
    require(os.name == "nt" or checked(source, cargo=True).st_mode & stat.S_IXUSR,
            "Cargo output is not executable")
    raw = read(source, cargo=True, max_bytes=MAX_BINARY_BYTES)
    record = build_record(raw, build_id, host)
    cross_check(source, record)
    unchanged(temp, original)
    folder = temp / "output"
    folder.mkdir()
    folder_id = checked(folder, directory=True)
    write(folder / "wolf-shell", raw, 0o755)
    write(folder / "build.json", encoded(record))
    require(identity(args.version) == build_id and read(source, cargo=True, max_bytes=MAX_BINARY_BYTES) == raw,
            "source or executable changed during build")
    require(inventory(temp) == ({"output/wolf-shell", "output/build.json"}, {"output"})
            and binary_input(folder / "wolf-shell", build_id) == (raw, record), "modified build output")
    publish(temp, original, folder_id, dest)
    temp.rmdir()
    print("LINUX_BUILD_OK wolf-shell build.json")


def package(args, build_id: str) -> None:
    stem, image, archive = names(build_id)
    if args.dry_run:
        print("Require --appimagetool and --runtime-file (local Type 2 x86_64), readelf,"
              " desktop-file-validate and unsquashfs. No downloads.")
        print(f"AppRun + {DESKTOP} + PNG + {EXE} + release-data.manifest + retail System.sav")
        print(f"{image} + {archive} + package.json + SHA256SUMS.txt")
        print("Minimum tested OS/glibc: unverified")
        return
    require(args.appimagetool and args.runtime_file, "provide local --appimagetool and --runtime-file")
    binary = args.binary or default_binary(build_id)
    dest = args.out_dir or DIST / args.version / "linux"
    require(not dest.is_relative_to(args.data_root) and not WORK.is_relative_to(args.data_root),
            "keep outputs outside Data")
    tool = args.appimagetool
    require(tool not in (binary, args.runtime_file) and os.access(tool, os.X_OK),
            "expected an explicit executable appimagetool")
    tool_hash = digest(tool)
    runtime = read(args.runtime_file, max_bytes=MAX_RUNTIME_BYTES)
    runtime_slot(runtime)
    raw, record = binary_input(binary, build_id)
    payload = resources(args.data_root, args.system_save)
    payload[EXE] = raw
    temp, original = reserve(dest)
    app = temp / "AppDir"
    folder = temp / "output"
    folder.mkdir()
    folder_id = checked(folder, directory=True)
    stage(app, payload)
    app_id = checked(app, directory=True)
    cross_check(binary, record)
    run("desktop-file-validate", app / DESKTOP)
    unchanged(temp, original)
    unchanged(folder, folder_id)
    verify_stage(app, payload)
    require(digest(tool) == tool_hash and read(args.runtime_file, max_bytes=MAX_RUNTIME_BYTES) == runtime
            and inventory(folder) == (set(), set()), "changed tool, runtime or output before packaging")
    env = {k: os.environ[k] for k in ("PATH", "HOME", "LANG") if k in os.environ}
    env.update(ARCH="x86_64", TMPDIR=str(temp))
    run(tool, "--no-appstream", "--mksquashfs-opt=-no-xattrs", "--runtime-file", args.runtime_file,
        app, folder / image,
        env=env, cwd=temp)
    unchanged(temp, original)
    unchanged(folder, folder_id)
    require(inventory(folder) == ({image}, set()), "unexpected appimagetool output")
    image_hash = inspect_image(folder / image, runtime, payload)
    unchanged(temp, original)
    unchanged(folder, folder_id)
    make_tar(folder / archive, stem, payload)
    pinned = package_record(record, payload, runtime, image_hash, digest(folder / archive))
    for name, body in receipts(pinned).items():
        write(folder / name, body)
    require(identity(args.version) == build_id, "source changed during packaging")
    unchanged(temp, original)
    unchanged(app, app_id)
    unchanged(folder, folder_id)
    require(set(temp.iterdir()) == {app, folder} and digest(tool) == tool_hash
            and read(args.runtime_file, max_bytes=MAX_RUNTIME_BYTES) == runtime and binary_input(binary, build_id) == (raw, record),
            "unexpected staging contents or changed build inputs")
    verify_stage(app, payload)
    require(resources(args.data_root, args.system_save) == {k: v for k, v in payload.items() if k != EXE},
            "resources changed during packaging")
    verify_output(folder, payload, runtime, record, pinned)
    publish(temp, original, folder_id, dest)
    # Only remove known members of the checked AppDir after successful publication.
    unchanged(temp, original)
    unchanged(app, app_id)
    for name in reversed(layout(payload)):
        path = app if name == "/" else app / name
        if name in payload:
            require(_entry_matches_path(payload[name], path), "leaving changed scratch files intact")
            path.unlink()
        else:
            checked(path, directory=True)
            path.rmdir()
    temp.rmdir()
    print(f"LINUX_PACKAGE_OK {image} {archive}")
    print("Local candidates only. Minimum tested OS/glibc: unverified")


class Parser(argparse.ArgumentParser):
    def error(self, message):
        self.exit(2, "error: invalid options, see --help\n")


def arguments(argv: list[str]):
    require(argv and argv[0] in ("build", "package"), "select build or package")
    action = argv[0]
    parser = Parser(prog=f"tools/{action}-shell-linux.sh", allow_abbrev=False,
                    description=f"Native {TARGET}, local tools only.")
    parser.add_argument("--version", help="full version, including any -rc suffix")
    parser.add_argument("--out-dir", help="fresh directory under dist or work/out")
    parser.add_argument("--dry-run", action="store_true", help="preview without tool probes or writes")
    if action == "build":
        parser.add_argument("--check-only", action="store_true", help="run cargo check only")
    else:
        parser.add_argument("--data-root", default=str(ROOT / "work/Data"))
        parser.add_argument("--system-save", help="pinned retail System.sav")
        parser.add_argument("--bin", "--binary", dest="binary", help="wolf-shell beside build.json")
        parser.add_argument("--appimagetool", default=os.environ.get("APPIMAGETOOL"),
                            help="local executable path or APPIMAGETOOL")
        parser.add_argument("--runtime-file", default=os.environ.get("APPIMAGETOOL_RUNTIME_FILE"),
                            help="local unsigned x86_64 runtime or APPIMAGETOOL_RUNTIME_FILE")
    args = parser.parse_args(argv[1:])
    for key in ("out_dir", "data_root", "system_save", "binary", "appimagetool", "runtime_file"):
        if getattr(args, key, None) is not None:
            setattr(args, key, absolute(getattr(args, key)))
    require(
        not args.out_dir
        or (args.out_dir != WORK and args.out_dir.is_relative_to(WORK))
        or (args.out_dir != DIST and args.out_dir.is_relative_to(DIST)),
        "choose a new directory under dist or work/out",
    )
    if args.version is None:
        inherited = SOURCE.fullmatch(os.environ.get("IMOUTO_BUILD_ID", ""))
        if inherited:
            args.version = inherited[2]
        else:
            cargo = read(ROOT / "Cargo.toml", max_bytes=MAX_METADATA_BYTES).decode("utf-8")
            section = cargo.partition("[workspace.package]")[2].partition("\n[")[0]
            found = re.search(r'^version\s*=\s*"([^"]+)"', section, re.M)
            require(found, "missing workspace version")
            args.version = found[1]
    require(re.fullmatch(VERSION, args.version), "invalid --version")
    return args


def main(argv: list[str]) -> int:
    try:
        args = arguments(argv)
        preview = args.dry_run or getattr(args, "check_only", False)
        host = None if preview else native_host()
        build_id = identity(args.version, preview=preview)
        print(f"IMOUTO_BUILD_ID={build_id} target={TARGET}")
        if argv[0] == "build":
            build(args, build_id, args.out_dir or default_binary(build_id).parent, host)
        else:
            package(args, build_id)
    except Invalid as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    except (OSError, ValueError, EOFError, struct.error, zlib.error, OverflowError, RecursionError) as error:
        tb = error.__traceback__
        local_tb = None
        while tb is not None:
            if tb.tb_frame.f_code.co_filename == __file__:
                local_tb = tb
            tb = tb.tb_next
        where = f" line {local_tb.tb_lineno}" if local_tb is not None else ""
        code = f" errno={error.errno}" if isinstance(error, OSError) and error.errno is not None else ""
        print(
            f"error: {type(error).__name__}{where}{code}: check Linux inputs, permissions, Git metadata and tool responses",
            file=sys.stderr,
        )
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
