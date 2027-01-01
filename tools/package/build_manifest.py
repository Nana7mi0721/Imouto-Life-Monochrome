"""Local candidate identity and inspection of the actual shell packages."""

from __future__ import annotations

import contextlib
import hashlib
import json
import os
import plistlib
import re
import shutil
import struct
import subprocess
import sys
import tarfile
import tempfile
import uuid
import zipfile
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Iterable, Iterator

TOOLS = Path(__file__).resolve().parent.parent
if str(TOOLS) not in sys.path:
    sys.path.insert(0, str(TOOLS))

import android_data
import artifact_verify
import env_probe
import release_audit
import release_data
import render_nsis
import windows_version_language as pe


ARCH = {
    "windows": "x86_64",
    "android": "arm64-v8a",
    "ios": "arm64",
    "macos": "arm64",
    "linux": "x86_64",
    "ohos": "arm64-v8a",
}
SUFFIX = {
    "windows": "windows-amd64.zip",
    "android": "android-arm64.apk",
    "ios": "ios-arm64-full.ipa",
    "macos": "macos-arm64-unsigned.app.zip",
    "linux": "linux-x86_64.tar.gz",
    "ohos": "ohos-arm64-full-unsigned.hap",
}
MEDIA_PAK_PLATFORMS = frozenset({"windows", "android", "ios"})
DESKTOP_FONT_PLATFORMS = frozenset({"windows", "macos", "linux"})
LOOSE_MEDIA_PLATFORMS = frozenset({"macos", "linux"})
MACOS_DMG_MODES = ("unsigned", "ad-hoc", "developer-id", "developer-id-notarized")
RETAIL_SYSTEM = "aaf62fc54c1df1ee63f3e5338b05ec349476346ec1a42b532c8cba0e3b3d888d"
SCHEMA = "imouto-build-manifest-v1"
FONT = "NotoSansCJKsc-Bold.otf"
MAX_EXECUTABLE_BYTES = 256 * 1024 * 1024
MAX_INSTALLER_BYTES = 256 * 1024 * 1024
MAX_PLIST_BYTES = 1024 * 1024
MAX_MANIFEST_JSON_BYTES = 4 * 1024 * 1024
CHUNK_SIZE = 1024 * 1024
hash_file = artifact_verify.hash_file


def _read_zip_bounded(zf: zipfile.ZipFile, name: str, limit: int, label: str) -> bytes:
    """Read a ZIP member with central-directory and streaming byte caps."""
    info = zf.getinfo(name)
    require(info.file_size <= limit, f"{label} 超出大小上限（{limit} 字节）")
    chunks: list[bytes] = []
    total = 0
    with zf.open(info) as stream:
        while True:
            chunk = stream.read(min(CHUNK_SIZE, limit - total + 1))
            if not chunk:
                break
            total += len(chunk)
            require(total <= limit, f"{label} 实际解压大小超出上限（{limit} 字节）")
            chunks.append(chunk)
    return b"".join(chunks)


def _read_file_bounded(path: Path, limit: int, label: str) -> bytes:
    """Read a regular file with stat and streaming byte caps."""
    require(path.stat().st_size <= limit, f"{label} 超出大小上限（{limit} 字节）")
    chunks: list[bytes] = []
    total = 0
    with path.open("rb") as stream:
        while True:
            chunk = stream.read(min(CHUNK_SIZE, limit - total + 1))
            if not chunk:
                break
            total += len(chunk)
            require(total <= limit, f"{label} 实际大小超出上限（{limit} 字节）")
            chunks.append(chunk)
    return b"".join(chunks)


def _stream_elf_hash_and_search(
    stream: Any, declared_size: int, limit: int, label: str, needle: bytes
) -> tuple[bytes, str, bool]:
    """Stream an ELF reader to collect its header, SHA-256, and needle presence."""
    require(declared_size <= limit, f"{label} 超出大小上限（{limit} 字节）")
    digest = hashlib.sha256()
    header = bytearray()
    overlap = max(len(needle) - 1, 0)
    tail = b""
    found = False
    total = 0
    while True:
        chunk = stream.read(min(CHUNK_SIZE, limit - total + 1))
        if not chunk:
            break
        total += len(chunk)
        require(total <= limit, f"{label} 实际解压大小超出上限（{limit} 字节）")
        if len(header) < 64:
            header.extend(chunk[: 64 - len(header)])
        digest.update(chunk)
        if not found:
            window = tail + chunk
            if needle in window:
                found = True
            elif overlap:
                tail = window[-overlap:]
    return bytes(header), digest.hexdigest(), found


def _stream_zip_elf_hash_and_search(
    zf: zipfile.ZipFile, name: str, limit: int, label: str, needle: bytes
) -> tuple[bytes, str, bool]:
    """Stream a ZIP ELF member to collect its header, SHA-256, and needle presence."""
    info = zf.getinfo(name)
    with zf.open(info) as stream:
        return _stream_elf_hash_and_search(stream, info.file_size, limit, label, needle)


def _verify_elf_x86_64(header: bytes, label: str, errors: list[str]) -> None:
    if len(header) < 20 or header[:4] != b"\x7fELF" or header[4] != 2 or header[5] != 1:
        errors.append(f"{label} 不是 64 位小端 ELF 可执行文件")
        return
    machine = struct.unpack_from("<H", header, 18)[0]
    if machine != 62:
        errors.append(f"{label} 架构不是 x86_64 (e_machine={machine})")


class ManifestError(ValueError):
    """A candidate cannot be tied to the requested build or source data."""


def require(ok: object, message: str) -> None:
    if not ok:
        raise ManifestError(message)


def _directory(root: Path) -> Path:
    return root / "dist"


def manifests_dir(root: Path, version: str) -> Path:
    return _directory(root) / version / "manifests"


@contextlib.contextmanager
def package_lock(root: Path) -> Iterator[None]:
    """The Android staging directory and build numbers are shared by all profiles."""
    directory = _directory(root)
    directory.mkdir(parents=True, exist_ok=True)
    with (directory / ".lock").open("a+b") as handle:
        try:
            if os.name == "nt":
                import msvcrt
                handle.seek(0, os.SEEK_END)
                if handle.tell() == 0:
                    handle.write(b"\0")
                    handle.flush()
                handle.seek(0)
                msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
            else:
                import fcntl
                fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError as exc:
            raise ManifestError("无法锁定打包工作区，请确认没有其他打包任务正在运行") from exc
        yield


def git_sha(root: Path, *, clean: bool = True) -> str:
    def git(*args: str) -> str:
        try:
            return subprocess.check_output(
                ["git", *args], cwd=root, stderr=subprocess.PIPE, timeout=30
            ).decode("utf-8", "replace").strip()
        except (OSError, subprocess.SubprocessError) as exc:
            raise ManifestError("无法读取 Git 构建来源") from exc

    sha = git("rev-parse", "--verify", "HEAD")
    require(re.fullmatch("[a-f0-9]{40}", sha), "需要完整的 Git 提交 SHA")
    if clean:
        changes = git("status", "--porcelain", "--", "Cargo.*", ".cargo", "crates", "tools",
                      "platforms", ".github/workflows", "PLAYER_GUIDE.md",
                      "README.md", "DISCLAIMER.md", "LICENSE")
        require(not changes, "构建输入有未提交改动，无法将候选包绑定到 Git 提交")
    return sha


def _history(root: Path) -> Iterator[dict[str, Any]]:
    for path in _directory(root).glob("*/manifests/*.json"):
        try:
            row = json.loads(_read_file_bounded(path, MAX_MANIFEST_JSON_BYTES, "构建记录").decode("utf-8"))
            require(row["schema"] == SCHEMA and row["version"] == path.parent.parent.name, "schema")
            require(re.fullmatch("[a-f0-9]{40}", row["git_sha"]), "git_sha")
            for platform, info in row["platforms"].items():
                require(platform in ARCH and type(info["build_number"]) is int
                        and info["build_number"] > 105, "platform")
        except (ValueError, TypeError, AttributeError, KeyError, OSError) as exc:
            raise ManifestError(f"本地构建记录损坏，无法确定上次构建号：{path}") from exc
        yield row


@dataclass(frozen=True)
class Identity:
    version: str
    git_sha: str
    numbers: dict[str, int]

    @property
    def source_id(self) -> str:
        return f"imouto/{self.git_sha}/{self.version}/"

    def package_id(self, platform: str) -> str:
        return f"{self.source_id}{self.numbers[platform]}/"

    def filename(self, platform: str) -> str:
        return f"ImoutoLife-{self.version}-shell-{SUFFIX[platform]}"


def plan(
    root: Path,
    version: str,
    platforms: Iterable[str],
    *,
    dry_run: bool = False,
    overrides: dict[str, int] | None = None,
) -> Identity:
    require(re.fullmatch(r"[0-9]+(?:\.[0-9]+){1,3}(?:-[0-9A-Za-z]+(?:\.[0-9A-Za-z]+)*)?", version),
            f"版本号无效：{version!r}")
    platforms = tuple(platforms)
    require(platforms and all(platform in ARCH for platform in platforms), "包含不支持的发行平台")
    parts = list(map(int, version.partition("-")[0].split(".")))
    require(max(parts) <= 65535, "版本号分量超出 PE 上限")
    previous = dict.fromkeys(platforms, 105)
    for row in _history(root):
        for platform, info in row["platforms"].items():
            if platform in previous:
                previous[platform] = max(previous[platform], info["build_number"])
    numbers = {}
    base = parts[0] * 10000 + parts[1] * 100 + (parts[2] if len(parts) > 2 else 0)
    explicit = overrides or {}
    for platform, last in previous.items():
        if platform in explicit:
            number = explicit[platform]
            require(type(number) is int and number > 0, f"{platform} 构建号必须是正整数")
        else:
            env_name = {
                "android": "IMOUTO_VERSION_CODE",
                "ios": "IMOUTO_IOS_BUILD_NUMBER",
                "macos": "IMOUTO_MACOS_BUILD_NUMBER",
            }.get(platform)
            requested = os.environ.get(env_name, "") if env_name else ""
            require(not requested or requested.isdecimal(), f"{env_name} 必须是正整数")
            number = int(requested) if requested else max(base, last + 1)
        require(last < number <= 2100000000, f"{platform} 构建号 {number} 必须大于 {last} 且不超过 2100000000")
        numbers[platform] = number
    return Identity(version, git_sha(root, clean=not dry_run), numbers)


def _digest(files: dict[str, str]) -> str:
    canonical = json.dumps(files, sort_keys=True, separators=(",", ":")).encode("utf-8")
    return hashlib.sha256(canonical).hexdigest()


@dataclass(frozen=True)
class Sources:
    manifest_sha256: str
    media_input_sha256: str
    common: dict[str, str]
    fonts: dict[str, dict[str, str]]
    prepacked: str | None
    media_files: dict[str, str] = field(default_factory=dict)

    @classmethod
    def read(cls, root: Path, data: Path, platforms: Iterable[str], ios_font: Path | None) -> Sources:
        manifest = root / "tools/package/release-data.manifest"
        data = data.resolve()
        packed = data / "media.pak"
        prepacked = hash_file(packed) if packed.is_file() else None
        media, common = {}, {}
        fonts: dict[str, dict[str, str]] = {p: {} for p in platforms}
        needs_loose_media = any(p in LOOSE_MEDIA_PLATFORMS for p in fonts)
        try:
            for rel in release_data.read_manifest(manifest):
                if release_data.top_level(rel) in release_data.MEDIA_PREFIXES:
                    if not prepacked or needs_loose_media:
                        media[rel] = hash_file(release_data.resolve_source(data, rel))
                elif rel.lower().endswith((".otf", ".ttf", ".ttc")):
                    for platform in fonts:
                        if platform in DESKTOP_FONT_PLATFORMS or not android_data.is_android_excluded_font(rel):
                            fonts[platform][rel] = hash_file(release_data.resolve_source(data, rel))
                else:
                    common[rel] = hash_file(release_data.resolve_source(data, rel))
        except (OSError, ValueError, TypeError, KeyError, SystemExit) as exc:
            raise ManifestError("发行资源清单与输入目录不匹配") from exc
        if ios_font and "ios" in fonts:
            fonts["ios"][FONT] = hash_file(ios_font)
        template = root / "work/out/retail_saves/System.sav"
        save = template if template.is_file() else data / release_data.SYSTEM_SAVE_REL
        require(hash_file(save) == RETAIL_SYSTEM, "System.sav 不是干净的零售模板")
        common[release_data.SYSTEM_SAVE_REL] = RETAIL_SYSTEM
        return cls(hash_file(manifest), prepacked or _digest(media), common, fonts, prepacked, media)


def _pe_version(binary: bytes, version: str, *, installer: bool = False) -> tuple[str, bytes]:
    """Read VS_FIXEDFILEINFO from RT_VERSION, never from an arbitrary byte match."""
    try:
        file = pe.PeFile(binary)
        machine = pe.u16(binary, file.coff_offset)
        if machine == 0x14C and installer:
            require(file.optional_magic == 0x10B, "Windows 安装器架构与 PE 格式不匹配")
            arch = "x86"
        else:
            require(machine == 0x8664 and file.optional_magic == 0x20B, "Windows 主程序架构不是 x86_64")
            arch = "x86_64"
        directory = 0
        for level in range(3):
            found = [target for _, name, target in file.resource_entries(directory)
                     if level or name == pe.RT_VERSION]
            require(len(found) == 1 and bool(found[0] & 0x80000000) == (level < 2),
                    "缺少唯一 PE 版本资源")
            directory = found[0] & 0x7FFFFFFF
        rva, size = struct.unpack_from("<II", binary, file.resource_offset + directory)
        offset = file.rva_to_offset(rva)
        block = binary[offset:offset + size]
        require(block[6:38] == "VS_VERSION_INFO\0".encode("utf-16le"), "PE 版本资源无效")
        sig, _, fms, fls, pms, pls = struct.unpack_from("<6I", block, 40)
        a, b, c, d = map(int, render_nsis.version4(version).split("."))
        require(sig == 0xFEEF04BD and fms == pms == (a << 16 | b) and fls == pls == (c << 16 | d),
                "PE 文件或产品版本不匹配")
        return arch, block
    except (struct.error, SystemExit) as exc:
        raise ManifestError("无法读取 PE 版本资源") from exc


def _android_version(path: Path) -> tuple[str, int]:
    sdk = env_probe.find_android_sdk()
    candidates = list((sdk / "build-tools").glob("*/aapt2.exe" if os.name == "nt" else "*/aapt2")) if sdk else []
    tool = max(candidates, key=lambda p: env_probe._version_sort_key(p.parent.name)) if candidates else shutil.which("aapt2")
    require(tool, "核对 APK 包内版本需要 Android SDK build-tools 中的 aapt2")
    try:
        output = subprocess.check_output([str(tool), "dump", "badging", str(path)],
                                         stderr=subprocess.PIPE, encoding="utf-8", timeout=60)
    except (OSError, subprocess.SubprocessError) as exc:
        raise ManifestError("aapt2 无法读取 APK 包内版本") from exc
    lines = [line for line in output.splitlines() if line.startswith("package:")]
    require(len(lines) == 1, "没有唯一的 Android 包标识")
    attrs = dict(re.findall(r"(\w+)='([^']*)'", lines[0]))
    require(attrs.get("name") == "com.inusuku.imoutolife"
            and attrs.get("versionCode", "").isdecimal() and attrs.get("versionName"),
            "Android 应用 ID 或版本元数据无效")
    require("application-debuggable" not in output.splitlines(), "禁止调试 APK")
    return attrs["versionName"], int(attrs["versionCode"])


def ios_executable(zf: zipfile.ZipFile, identity: Identity) -> tuple[str, bytes]:
    plists = [n for n in zf.namelist() if re.fullmatch(r"Payload/[^/]+\.app/Info\.plist", n)]
    require(len(plists) == 1 and len(set(zf.namelist())) == len(zf.infolist()),
            "IPA 应包含唯一主程序且无重名文件")
    prefix = plists[0][:-len("Info.plist")]
    try:
        info = plistlib.loads(_read_zip_bounded(zf, plists[0], MAX_PLIST_BYTES, "Info.plist"))
        binary = _read_zip_bounded(zf, prefix + "ImoutoLife", MAX_EXECUTABLE_BYTES, "iOS 主程序")
    except (KeyError, ValueError, plistlib.InvalidFileException) as exc:
        if isinstance(exc, ManifestError):
            raise
        raise ManifestError("IPA 缺少主程序或 Info.plist 无效") from exc
    marketing = ".".join(render_nsis.version4(identity.version).split(".")[:3])
    require(isinstance(info, dict) and info.get("CFBundleExecutable") == "ImoutoLife"
            and info.get("CFBundleIdentifier") == "com.inusuku.imoutolife"
            and info.get("CFBundleShortVersionString") == marketing
            and info.get("CFBundleVersion") == str(identity.numbers["ios"]),
            "iOS 主程序或包内版本不匹配")
    errors: list[str] = []
    release_audit._verify_macho_arm64(binary, "ImoutoLife", errors)
    require(not errors, ", ".join(errors))
    require(identity.source_id.encode("ascii") in binary, "iOS 主程序来源提交或版本不匹配")
    return prefix, binary


def _verify_ohos_module_json(zf: zipfile.ZipFile) -> None:
    try:
        raw = _read_zip_bounded(zf, "module.json", MAX_PLIST_BYTES, "HarmonyOS module.json")
        doc = json.loads(raw.decode("utf-8"))
    except (KeyError, ValueError, UnicodeDecodeError) as exc:
        if isinstance(exc, ManifestError):
            raise
        raise ManifestError("HAP 缺少有效的 module.json") from exc
    module_obj = doc.get("module") if isinstance(doc, dict) else None
    abilities = module_obj.get("abilities") if isinstance(module_obj, dict) else None
    require(isinstance(abilities, list) and abilities, "HarmonyOS module.json 缺少 abilities")
    main_element = module_obj.get("mainElement") if isinstance(module_obj, dict) else None
    has_landscape = False
    main_landscape = False
    for ability in abilities:
        if not isinstance(ability, dict):
            continue
        orient = str(ability.get("orientation") or "")
        require("portrait" not in orient.lower(), f"HarmonyOS ability 禁止竖屏方向：{orient}")
        if orient == "auto_rotation_landscape":
            has_landscape = True
            if main_element and ability.get("name") == main_element:
                main_landscape = True
    require(has_landscape, "HarmonyOS module.json 缺少 auto_rotation_landscape")
    if isinstance(main_element, str) and main_element:
        require(main_landscape, f"HarmonyOS 主 ability ({main_element}) 必须声明 auto_rotation_landscape")


def _valid_macos_filename(version: str, name: str) -> bool:
    if name == f"ImoutoLife-{version}-shell-macos-arm64-unsigned.app.zip":
        return True
    return any(
        name == f"ImoutoLife-{version}-shell-macos-arm64-{mode}.dmg"
        for mode in MACOS_DMG_MODES
    )


def _check_macos_plist_and_binary(
    info: Any, binary: bytes, identity: Identity
) -> tuple[str, str]:
    marketing = ".".join(render_nsis.version4(identity.version).split(".")[:3])
    require(
        isinstance(info, dict)
        and info.get("CFBundleExecutable") == "ImoutoLife"
        and info.get("CFBundleIdentifier") == "com.inusuku.imoutolife"
        and info.get("CFBundleShortVersionString") == marketing,
        "macOS 主程序或包内版本不匹配",
    )
    if "ImoutoVersion" in info:
        require(info["ImoutoVersion"] == identity.version, "macOS ImoutoVersion 不匹配")
    if "ImoutoBuildID" in info:
        require(info["ImoutoBuildID"] == identity.source_id, "macOS ImoutoBuildID 不匹配")
    bundle_ver = str(info.get("CFBundleVersion") or "")
    require(bundle_ver.isdecimal() and int(bundle_ver) > 0, "macOS CFBundleVersion 无效")
    errors: list[str] = []
    release_audit._verify_macho_arm64(binary, "ImoutoLife", errors)
    require(not errors, ", ".join(errors))
    require(identity.source_id.encode("ascii") in binary, "macOS 主程序来源提交或版本不匹配")
    return hashlib.sha256(binary).hexdigest(), bundle_ver


def _inspect_executable(
    zf: zipfile.ZipFile, path: Path, platform: str, identity: Identity, receipt: dict[str, Any],
) -> tuple[str, str]:
    errors: list[str] = []
    source_needle = identity.source_id.encode("ascii")
    if platform == "windows":
        prefix = path.stem + "/Data/"
        binary = _read_zip_bounded(zf, path.stem + "/Imouto Life.exe", MAX_EXECUTABLE_BYTES, "Windows 主程序")
        _pe_version(binary, identity.version)
        require(zf.comment == identity.package_id(platform).encode("ascii"), "Windows ZIP 构建号或来源不匹配")
        digest = hashlib.sha256(binary).hexdigest()
        has_source = source_needle in binary
    elif platform == "android":
        prefix = "assets/Data/"
        require(_android_version(path) == (identity.version, identity.numbers[platform]),
                "APK versionName 或 versionCode 不匹配")
        header, digest, has_source = _stream_zip_elf_hash_and_search(
            zf, "lib/arm64-v8a/libwolf_shell.so", MAX_EXECUTABLE_BYTES, "Android 原生库", source_needle
        )
        release_audit._verify_elf_aarch64(header, path.name, errors)
        require(all(name.startswith("lib/arm64-v8a/") for name in zf.namelist()
                    if name.startswith("lib/") and name.endswith(".so")), "APK 混入其他架构")
    elif platform == "ohos":
        prefix = "resources/rawfile/wolf_data/"
        _verify_ohos_module_json(zf)
        header, digest, has_source = _stream_zip_elf_hash_and_search(
            zf, "libs/arm64-v8a/libwolf_shell.so", MAX_EXECUTABLE_BYTES, "HarmonyOS 原生库", source_needle
        )
        release_audit._verify_elf_aarch64(header, path.name, errors)
        require(all(name.startswith("libs/arm64-v8a/") for name in zf.namelist()
                    if name.startswith("libs/") and name.endswith(".so")), "HAP 混入其他架构")
    else:
        app_prefix, binary = ios_executable(zf, identity)
        prefix = app_prefix + "Data/"
        digest = hashlib.sha256(binary).hexdigest()
        has_source = True
    require(not errors, ", ".join(errors))
    if platform == "ios":
        require(digest == receipt.get("executable_sha256"), "注入后的 iOS 主程序与已核验工作流产物不符")
    else:
        require(has_source, "主程序来源提交或版本不匹配，请重新编译")
    return prefix, digest


def _data_hashes(zf: zipfile.ZipFile, prefix: str, platform: str) -> dict[str, str]:
    hashes = {}
    for entry in zf.infolist():
        if not entry.filename.startswith(prefix) or entry.is_dir():
            continue
        name = entry.filename[len(prefix):]
        if platform == "android" and name in ("staging_manifest.txt", ".staging_stamp"):
            continue
        if platform == "ohos" and name in ("_wolf_manifest.txt", "_wolf_stamp.txt"):
            continue
        digest = hashlib.sha256()
        with zf.open(entry) as fp:
            for chunk in iter(lambda: fp.read(1024 * 1024), b""):
                digest.update(chunk)
        hashes[name] = digest.hexdigest()
    return hashes


def _dir_data_hashes(data_dir: Path) -> dict[str, str]:
    require(data_dir.is_dir() and not data_dir.is_symlink(), f"缺少有效 Data 目录：{data_dir.name}")
    hashes: dict[str, str] = {}
    for root_dir, dirnames, filenames in os.walk(data_dir):
        dirnames.sort()
        cur = Path(root_dir)
        for dirname in dirnames:
            require(not (cur / dirname).is_symlink(), f"Data 目录包含符号链接：{dirname}")
        for filename in sorted(filenames):
            entry = cur / filename
            require(entry.is_file() and not entry.is_symlink(), f"Data 目录包含非法条目：{filename}")
            rel = entry.relative_to(data_dir).as_posix()
            hashes[rel] = hash_file(entry)
    return hashes


def _inspect_linux_tar(
    path: Path, identity: Identity
) -> tuple[str, dict[str, str]]:
    stem = f"ImoutoLife-{identity.version}-shell-linux-x86_64/"
    exe_member = stem + "usr/bin/wolf-shell"
    data_prefix = stem + "usr/share/ImoutoLifeMonochrome/Data/"
    source_needle = identity.source_id.encode("ascii")
    seen: set[str] = set()
    exe_sha: str | None = None
    actual: dict[str, str] = {}
    errors: list[str] = []
    try:
        with tarfile.open(path, "r:gz") as tf:
            for member in tf.getmembers():
                name = member.name.lstrip("./")
                require(name not in seen, f"Linux 归档包含重名文件：{name}")
                seen.add(name)
                if name == exe_member:
                    require(member.isfile(), "Linux 主程序不是普通文件")
                    extracted = tf.extractfile(member)
                    require(extracted is not None, "无法读取 Linux 主程序")
                    with extracted as stream:
                        header, exe_sha, has_source = _stream_elf_hash_and_search(
                            stream, member.size, MAX_EXECUTABLE_BYTES, "Linux 主程序", source_needle
                        )
                    _verify_elf_x86_64(header, path.name, errors)
                    require(not errors, ", ".join(errors))
                    require(has_source, "Linux 主程序来源提交或版本不匹配，请重新编译")
                elif name.startswith(data_prefix) and not member.isdir():
                    require(member.isfile(), f"Linux Data 包含非普通文件：{name}")
                    rel = name[len(data_prefix):]
                    extracted = tf.extractfile(member)
                    require(extracted is not None, f"无法读取 Linux Data 文件：{rel}")
                    digest = hashlib.sha256()
                    with extracted as stream:
                        for chunk in iter(lambda: stream.read(CHUNK_SIZE), b""):
                            digest.update(chunk)
                    actual[rel] = digest.hexdigest()
    except (OSError, tarfile.TarError, EOFError, RuntimeError) as exc:
        if isinstance(exc, ManifestError):
            raise
        raise ManifestError(f"无法核对 {path.name} 内部文件：{exc}") from exc
    require(exe_sha is not None, "Linux 归档缺少 usr/bin/wolf-shell")
    return exe_sha, actual


def _inspect_macos_package(
    path: Path, identity: Identity
) -> tuple[str, dict[str, str], str]:
    if path.name.endswith(".app.zip"):
        try:
            with zipfile.ZipFile(path) as zf:
                require(len(set(zf.namelist())) == len(zf.infolist()), "包内包含重名文件")
                info = plistlib.loads(
                    _read_zip_bounded(zf, "ImoutoLife.app/Contents/Info.plist", MAX_PLIST_BYTES, "macOS Info.plist")
                )
                binary = _read_zip_bounded(
                    zf, "ImoutoLife.app/Contents/MacOS/ImoutoLife", MAX_EXECUTABLE_BYTES, "macOS 主程序"
                )
                exe_sha, bundle_ver = _check_macos_plist_and_binary(info, binary, identity)
                actual = _data_hashes(zf, "ImoutoLife.app/Contents/Resources/Data/", "macos")
        except (OSError, KeyError, zipfile.BadZipFile, plistlib.InvalidFileException, RuntimeError) as exc:
            if isinstance(exc, ManifestError):
                raise
            raise ManifestError(f"无法核对 {path.name} 内部文件：{exc}") from exc
        return exe_sha, actual, bundle_ver

    app_dir = path.parent / "ImoutoLife.app"
    require(app_dir.is_dir() and not app_dir.is_symlink(), "缺少与 DMG 同目录的 ImoutoLife.app")
    require(path.is_file() and not path.is_symlink(), f"macOS DMG 不是普通文件：{path.name}")
    try:
        info = plistlib.loads(
            _read_file_bounded(app_dir / "Contents/Info.plist", MAX_PLIST_BYTES, "macOS Info.plist")
        )
        binary = _read_file_bounded(
            app_dir / "Contents/MacOS/ImoutoLife", MAX_EXECUTABLE_BYTES, "macOS 主程序"
        )
    except (OSError, ValueError, plistlib.InvalidFileException) as exc:
        if isinstance(exc, ManifestError):
            raise
        raise ManifestError(f"无法核对 {app_dir.name} 内部文件：{exc}") from exc
    exe_sha, bundle_ver = _check_macos_plist_and_binary(info, binary, identity)
    actual = _dir_data_hashes(app_dir / "Contents/Resources/Data")
    return exe_sha, actual, bundle_ver


def inspect_package(
    identity: Identity, sources: Sources, platform: str, path: Path, media_sha: str | None = None, *,
    installer: bool = False, receipt: dict[str, Any] | None = None,
) -> dict[str, Any]:
    require(platform in ARCH, f"不支持的发行平台：{platform}")
    if platform == "macos":
        require(_valid_macos_filename(identity.version, path.name), f"候选包文件名不符：{path.name}")
    else:
        require(path.name == identity.filename(platform), f"候选包文件名不符：{path.name}")
    receipt = receipt or {}
    bundle_ver = ""
    if platform == "linux":
        exe_sha, actual = _inspect_linux_tar(path, identity)
    elif platform == "macos":
        exe_sha, actual, bundle_ver = _inspect_macos_package(path, identity)
    else:
        try:
            with zipfile.ZipFile(path) as zf:
                require(len(set(zf.namelist())) == len(zf.infolist()), "包内包含重名文件")
                prefix, exe_sha = _inspect_executable(zf, path, platform, identity, receipt)
                actual = _data_hashes(zf, prefix, platform)
        except (
            OSError,
            KeyError,
            zipfile.BadZipFile,
            plistlib.InvalidFileException,
            RuntimeError,
        ) as exc:
            raise ManifestError(f"无法核对 {path.name} 内部文件：{exc}") from exc
    fonts = sources.fonts[platform]
    if platform in MEDIA_PAK_PLATFORMS:
        require(bool(media_sha), f"{platform} 缺少 media.pak 摘要")
        expected = {**sources.common, **fonts, "media.pak": str(media_sha)}
    elif platform == "ohos":
        if media_sha:
            expected = {**sources.common, **fonts, "media.pak": media_sha}
        else:
            expected = {**sources.common, **fonts, **sources.media_files}
    else:
        expected = {**sources.common, **fonts, **sources.media_files}
    mismatch = sorted(name for name in set(actual) | set(expected) if actual.get(name) != expected.get(name))
    require(not mismatch, f"{platform} 包内资源与输入不符：{mismatch[:3]}")
    digest = hash_file(path)
    record: dict[str, Any] = {
        "build_number": identity.numbers[platform], "architecture": ARCH[platform],
        "executable_sha256": exe_sha, "fonts": fonts, "resources_sha256": _digest(expected),
        "packages": {path.name: digest},
    }
    if platform == "windows":
        setup = path.with_name(path.stem + "-setup.exe")
        require(setup.is_file() == installer, "NSIS 安装包缺失或混入旧安装包")
        if installer:
            setup_bytes = _read_file_bounded(setup, MAX_INSTALLER_BYTES, "NSIS 安装包")
            arch, block = _pe_version(setup_bytes, identity.version, installer=True)
            marker = f"{identity.package_id(platform)} {digest}\0".encode("utf-16le")
            require(marker in block, "NSIS 安装包与本次便携包不匹配")
            record["installer_stub"] = arch
            record["packages"][setup.name] = hashlib.sha256(setup_bytes).hexdigest()
    elif platform == "ios":
        require(type(receipt.get("run_id")) is int and receipt["run_id"] > 0
                and re.fullmatch(r"[0-9A-Za-z_-]{1,64}", str(receipt.get("request_id", "")))
                and re.fullmatch("[a-f0-9]{64}", str(receipt.get("engine_sha256", "")))
                and re.fullmatch("sha256:[a-f0-9]{64}", str(receipt.get("artifact_digest", ""))),
                "缺少有效的 iOS 构建凭据")
        record["actions"] = {key: receipt[key] for key in
                             ("run_id", "request_id", "engine_sha256", "artifact_digest")}
    elif platform == "linux":
        appimage = path.with_name(f"ImoutoLife-{identity.version}-shell-linux-x86_64.AppImage")
        pkg_json = path.parent / "package.json"
        pkg_meta: dict[str, Any] = {}
        if pkg_json.is_file():
            try:
                pkg_meta = json.loads(
                    _read_file_bounded(pkg_json, MAX_MANIFEST_JSON_BYTES, "Linux package.json").decode("utf-8")
                )
            except (OSError, ValueError, UnicodeDecodeError) as exc:
                raise ManifestError(f"无法读取 Linux package.json：{exc}") from exc
            require(isinstance(pkg_meta, dict), "Linux package.json 格式无效")
            build_meta = pkg_meta.get("build")
            if isinstance(build_meta, dict):
                if "git_sha" in build_meta:
                    require(build_meta["git_sha"] == identity.git_sha, "Linux package.json Git 提交不匹配")
                if "version" in build_meta:
                    require(build_meta["version"] == identity.version, "Linux package.json 版本不匹配")
                if "executable_sha256" in build_meta:
                    require(build_meta["executable_sha256"] == exe_sha, "Linux package.json 可执行文件摘要不匹配")
            if "tar_gz_sha256" in pkg_meta:
                require(pkg_meta["tar_gz_sha256"] == digest, "Linux package.json tar.gz 摘要不匹配")
        if appimage.is_file():
            with appimage.open("rb") as fp:
                head = fp.read(4)
            require(head == b"\x7fELF", "Linux AppImage 缺少 ELF 文件头")
            appimage_sha = hash_file(appimage)
            if "appimage_sha256" in pkg_meta:
                require(pkg_meta["appimage_sha256"] == appimage_sha, "Linux package.json AppImage 摘要不匹配")
            record["packages"][appimage.name] = appimage_sha
        elif "appimage_sha256" in pkg_meta:
            raise ManifestError(f"缺少与 package.json 对应的 Linux AppImage：{appimage.name}")
    elif platform == "macos":
        meta_path = path.parent / ("build-info.json" if path.name.endswith(".app.zip") else "package.json")
        if meta_path.is_file():
            try:
                mac_meta = json.loads(
                    _read_file_bounded(meta_path, MAX_MANIFEST_JSON_BYTES, f"macOS {meta_path.name}").decode("utf-8")
                )
            except (OSError, ValueError, UnicodeDecodeError) as exc:
                raise ManifestError(f"无法读取 macOS {meta_path.name}：{exc}") from exc
            require(isinstance(mac_meta, dict), f"macOS {meta_path.name} 格式无效")
            if "git_sha" in mac_meta:
                require(mac_meta["git_sha"] == identity.git_sha, f"macOS {meta_path.name} Git 提交不匹配")
            if "version" in mac_meta:
                require(mac_meta["version"] == identity.version, f"macOS {meta_path.name} 版本不匹配")
            if "build_number" in mac_meta and bundle_ver:
                require(str(mac_meta["build_number"]) == bundle_ver, f"macOS {meta_path.name} 构建号与 Info.plist 不匹配")
            if "executable_sha256" in mac_meta and mac_meta["executable_sha256"]:
                require(mac_meta["executable_sha256"] == exe_sha, f"macOS {meta_path.name} 可执行文件摘要不匹配")
            if path.name.endswith(".app.zip"):
                if "archive" in mac_meta:
                    require(mac_meta["archive"] == path.name, "macOS build-info.json 归档名不匹配")
                if "archive_sha256" in mac_meta:
                    require(mac_meta["archive_sha256"] == digest, "macOS build-info.json 归档摘要不匹配")
            else:
                if "dmg" in mac_meta:
                    require(mac_meta["dmg"] == path.name, "macOS package.json DMG 名称不匹配")
                if "dmg_sha256" in mac_meta:
                    require(mac_meta["dmg_sha256"] == digest, "macOS package.json DMG 摘要不匹配")
    return record


def _write_atomic(path: Path, row: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, temp = tempfile.mkstemp(prefix=f".{path.name}-", suffix=".new", dir=path.parent)
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline="") as stream:
            json.dump(row, stream, ensure_ascii=False, indent=2, sort_keys=True)
            stream.write("\n")
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(temp, path)
    finally:
        Path(temp).unlink(missing_ok=True)


def _header(identity: Identity, sources: Sources) -> dict[str, Any]:
    return {
        "schema": SCHEMA, "version": identity.version, "git_sha": identity.git_sha,
        "manifest_sha256": sources.manifest_sha256,
        "media_input_sha256": sources.media_input_sha256,
        "common_data_sha256": _digest(sources.common),
    }


def reject_mixed_packages(root: Path, platform: str, path: Path) -> None:
    require(platform in ARCH, f"不支持的发行平台：{platform}")
    dist_root = _directory(root).resolve()
    parent = path.parent.resolve()
    if parent.name != platform or parent.parent.parent != dist_root or not path.parent.is_dir():
        return
    allowed = {path.name}
    if platform == "windows":
        allowed.add(path.stem + "-setup.exe")
    elif platform == "linux":
        if path.name.endswith(".tar.gz"):
            allowed.add(path.name[:-len(".tar.gz")] + ".AppImage")
        elif path.name.endswith(".AppImage"):
            allowed.add(path.name[:-len(".AppImage")] + ".tar.gz")
    package_suffixes = {".exe", ".zip", ".ipa", ".apk", ".hap", ".dmg", ".appimage", ".gz"}
    extras = [p.name for p in path.parent.iterdir() if p.is_file()
              and p.suffix.lower() in package_suffixes and p.name not in allowed]
    require(not extras, f"{platform} 交付目录混入其他包：{extras[:3]}")


class Batch:
    """Only completed package inspections advance the next build number."""

    def __init__(self, root: Path, identity: Identity, data: Path, ios_font: Path | None):
        self.root = root
        self.identity = identity
        self.data = data
        self.ios_font = ios_font
        self.path = manifests_dir(root, identity.version) / f"{uuid.uuid4().hex}.json"
        self.sources = Sources.read(root, data, identity.numbers, ios_font)
        self.row = _header(identity, self.sources)
        self.row["platforms"] = {}

    def permits_cached_media(self, path: Path) -> bool:
        if not path.is_file():
            return False
        actual = hash_file(path)
        if self.row.get("media_sha256"):
            return actual == self.row["media_sha256"]
        if self.sources.prepacked:
            return actual == self.sources.prepacked
        return any(
            row.get("manifest_sha256") == self.sources.manifest_sha256
            and row.get("media_input_sha256") == self.sources.media_input_sha256
            and row.get("media_sha256") == actual
            for row in _history(self.root)
        )

    def record(
        self, platform: str, path: Path, media_path: Path | None = None, *, installer: bool = False,
        receipt: dict[str, Any] | None = None,
    ) -> None:
        reject_mixed_packages(self.root, platform, path)
        require(git_sha(self.root) == self.identity.git_sha, "打包期间 Git 提交已变化")
        current = Sources.read(self.root, self.data, self.identity.numbers, self.ios_font)
        require(current == self.sources, "打包期间资源输入已变化")
        media_sha: str | None = None
        if platform in MEDIA_PAK_PLATFORMS:
            require(media_path is not None, f"{platform} 缺少 media.pak 路径")
            media_sha = hash_file(media_path)
            expected = self.row.get("media_sha256") or self.sources.prepacked
            require(not expected or media_sha == expected, "各平台 media.pak 内容不一致")
        elif platform == "ohos" and media_path is not None:
            media_sha = hash_file(media_path)
            expected = self.row.get("media_sha256") or self.sources.prepacked
            require(not expected or media_sha == expected, "各平台 media.pak 内容不一致")
        info = inspect_package(self.identity, self.sources, platform, path, media_sha,
                               installer=installer, receipt=receipt)
        if media_sha is not None:
            self.row["media_sha256"] = media_sha
        self.row["platforms"][platform] = info
        _write_atomic(self.path, self.row)


def verify(
    root: Path, version: str, paths: dict[str, Path], data: Path, ios_font: Path | None,
    *, strict: bool,
) -> int:
    """Reinspect files against prior records without regenerating those records."""
    latest: dict[str, dict[str, Any]] = {}
    for row in _history(root):
        if row["version"] != version:
            continue
        for key, value in row["platforms"].items():
            if key not in latest or latest[key]["platforms"][key]["build_number"] < value["build_number"]:
                latest[key] = row
    for platform, path in paths.items():
        reject_mixed_packages(root, platform, path)
    selected = {k: p for k, p in paths.items() if strict or p.exists() or k in latest}
    if not selected:
        return 0
    require(set(selected) <= set(latest), "缺少候选包清单，请从打包入口重新构建")
    source = Sources.read(root, data, selected, ios_font)
    numbers = {k: latest[k]["platforms"][k]["build_number"] for k in selected}
    identity = Identity(version, git_sha(root), numbers)
    header = _header(identity, source)
    shared = source.prepacked
    for platform, path in selected.items():
        saved = latest[platform]
        require(all(saved.get(k) == v for k, v in header.items()),
                f"{platform} 清单与当前源码或输入资源不一致")
        pkg_media_sha: str | None = None
        if platform in MEDIA_PAK_PLATFORMS:
            shared = shared or saved.get("media_sha256")
            require(shared and shared == saved.get("media_sha256"), "候选包媒体清单不一致")
            pkg_media_sha = shared
        elif platform == "ohos" and saved.get("media_sha256"):
            shared = shared or saved.get("media_sha256")
            require(shared and shared == saved.get("media_sha256"), "候选包媒体清单不一致")
            pkg_media_sha = shared
        info = saved["platforms"][platform]
        receipt = {**info.get("actions", {}), "executable_sha256": info.get("executable_sha256")}
        actual = inspect_package(identity, source, platform, path, pkg_media_sha,
                                 installer="installer_stub" in info, receipt=receipt)
        require(info == actual, f"{platform} 构建信息或包 SHA-256 不匹配")
    return len(selected)
