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
import tempfile
import uuid
import zipfile
from dataclasses import dataclass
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


ARCH = {"windows": "x86_64", "android": "arm64-v8a", "ios": "arm64"}
SUFFIX = {"windows": "windows-amd64.zip", "android": "android-arm64.apk", "ios": "ios-arm64-full.ipa"}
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


def _stream_zip_elf_hash_and_search(
    zf: zipfile.ZipFile, name: str, limit: int, label: str, needle: bytes
) -> tuple[bytes, str, bool]:
    """Stream a ZIP ELF member to collect its header, SHA-256, and needle presence."""
    info = zf.getinfo(name)
    require(info.file_size <= limit, f"{label} 超出大小上限（{limit} 字节）")
    digest = hashlib.sha256()
    header = bytearray()
    overlap = max(len(needle) - 1, 0)
    tail = b""
    found = False
    total = 0
    with zf.open(info) as stream:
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


class ManifestError(ValueError):
    """A candidate cannot be tied to the requested build or source data."""


def require(ok: object, message: str) -> None:
    if not ok:
        raise ManifestError(message)


def _directory(root: Path) -> Path:
    return root / "work/out/build-manifests"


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
                      "android-shell", "ios-shell", ".github/workflows", "PLAYER_GUIDE.md",
                      "README.md", "DISCLAIMER.md", "LICENSE")
        require(not changes, "构建输入有未提交改动，无法将候选包绑定到 Git 提交")
    return sha


def _history(root: Path) -> Iterator[dict[str, Any]]:
    for path in _directory(root).glob("*/*.json"):
        try:
            row = json.loads(_read_file_bounded(path, MAX_MANIFEST_JSON_BYTES, "构建记录").decode("utf-8"))
            require(row["schema"] == SCHEMA and row["version"] == path.parent.name, "schema")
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


def plan(root: Path, version: str, platforms: Iterable[str], *, dry_run: bool = False) -> Identity:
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
    for platform, last in previous.items():
        env_name = {"android": "IMOUTO_VERSION_CODE", "ios": "IMOUTO_IOS_BUILD_NUMBER"}.get(platform)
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

    @classmethod
    def read(cls, root: Path, data: Path, platforms: Iterable[str], ios_font: Path | None) -> Sources:
        manifest = root / "tools/package/release-data.manifest"
        data = data.resolve()
        packed = data / "media.pak"
        prepacked = hash_file(packed) if packed.is_file() else None
        media, common = {}, {}
        fonts: dict[str, dict[str, str]] = {p: {} for p in platforms}
        try:
            for rel in release_data.read_manifest(manifest):
                if release_data.top_level(rel) in release_data.MEDIA_PREFIXES:
                    if not prepacked:
                        media[rel] = hash_file(release_data.resolve_source(data, rel))
                elif rel.lower().endswith((".otf", ".ttf", ".ttc")):
                    for platform in fonts:
                        if platform == "windows" or not android_data.is_android_excluded_font(rel):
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
        return cls(hash_file(manifest), prepacked or _digest(media), common, fonts, prepacked)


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


def _inspect_executable(
    zf: zipfile.ZipFile, path: Path, platform: str, identity: Identity, receipt: dict[str, Any],
) -> tuple[str, str]:
    errors: list[str] = []
    source_needle = identity.source_id.encode("ascii")
    if platform == "windows":
        prefix = path.stem + "/"
        binary = _read_zip_bounded(zf, prefix + "Imouto Life.exe", MAX_EXECUTABLE_BYTES, "Windows 主程序")
        _pe_version(binary, identity.version)
        require(zf.comment == identity.package_id(platform).encode("ascii"), "Windows ZIP 构建号或来源不匹配")
        digest = hashlib.sha256(binary).hexdigest()
        has_source = source_needle in binary
    elif platform == "android":
        prefix = "assets/"
        require(_android_version(path) == (identity.version, identity.numbers[platform]),
                "APK versionName 或 versionCode 不匹配")
        header, digest, has_source = _stream_zip_elf_hash_and_search(
            zf, "lib/arm64-v8a/libwolf_shell.so", MAX_EXECUTABLE_BYTES, "Android 原生库", source_needle
        )
        release_audit._verify_elf_aarch64(header, path.name, errors)
        require(all(name.startswith("lib/arm64-v8a/") for name in zf.namelist()
                    if name.startswith("lib/") and name.endswith(".so")), "APK 混入其他架构")
    else:
        prefix, binary = ios_executable(zf, identity)
        digest = hashlib.sha256(binary).hexdigest()
        has_source = True
    require(not errors, ", ".join(errors))
    if platform == "ios":
        require(digest == receipt.get("executable_sha256"), "注入后的 iOS 主程序与已核验工作流产物不符")
    else:
        require(has_source, "主程序来源提交或版本不匹配，请重新编译")
    return prefix + "Data/", digest


def _data_hashes(zf: zipfile.ZipFile, prefix: str, platform: str) -> dict[str, str]:
    hashes = {}
    for entry in zf.infolist():
        if not entry.filename.startswith(prefix) or entry.is_dir():
            continue
        name = entry.filename[len(prefix):]
        if platform == "android" and name in ("staging_manifest.txt", ".staging_stamp"):
            continue
        digest = hashlib.sha256()
        with zf.open(entry) as fp:
            for chunk in iter(lambda: fp.read(1024 * 1024), b""):
                digest.update(chunk)
        hashes[name] = digest.hexdigest()
    return hashes


def inspect_package(
    identity: Identity, sources: Sources, platform: str, path: Path, media_sha: str, *,
    installer: bool = False, receipt: dict[str, Any] | None = None,
) -> dict[str, Any]:
    require(path.name == identity.filename(platform), f"候选包文件名不符：{path.name}")
    receipt = receipt or {}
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
    expected = {**sources.common, **fonts, "media.pak": media_sha}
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
    if platform == "ios":
        require(type(receipt.get("run_id")) is int and receipt["run_id"] > 0
                and re.fullmatch(r"[0-9A-Za-z_-]{1,64}", str(receipt.get("request_id", "")))
                and re.fullmatch("[a-f0-9]{64}", str(receipt.get("engine_sha256", "")))
                and re.fullmatch("sha256:[a-f0-9]{64}", str(receipt.get("artifact_digest", ""))),
                "缺少有效的 iOS 构建凭据")
        record["actions"] = {key: receipt[key] for key in
                             ("run_id", "request_id", "engine_sha256", "artifact_digest")}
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
    directory = root / "work/out/dist" / {"windows": "shell", "android": "shell-android", "ios": "shell-ios"}[platform]
    if path.parent.parent.resolve() != directory.resolve() or not path.parent.is_dir():
        return
    allowed = {path.name}
    if platform == "windows":
        allowed.add(path.stem + "-setup.exe")
    extras = [p.name for p in path.parent.iterdir() if p.is_file()
              and p.suffix.lower() in {".exe", ".zip", ".ipa", ".apk"} and p.name not in allowed]
    require(not extras, f"{platform} 交付目录混入其他包：{extras[:3]}")


class Batch:
    """Only completed package inspections advance the next build number."""

    def __init__(self, root: Path, identity: Identity, data: Path, ios_font: Path | None):
        self.root = root
        self.identity = identity
        self.data = data
        self.ios_font = ios_font
        self.path = _directory(root) / identity.version / f"{uuid.uuid4().hex}.json"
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
        self, platform: str, path: Path, media_path: Path, *, installer: bool = False,
        receipt: dict[str, Any] | None = None,
    ) -> None:
        reject_mixed_packages(self.root, platform, path)
        require(git_sha(self.root) == self.identity.git_sha, "打包期间 Git 提交已变化")
        current = Sources.read(self.root, self.data, self.identity.numbers, self.ios_font)
        require(current == self.sources, "打包期间资源输入已变化")
        media_sha = hash_file(media_path)
        expected = self.row.get("media_sha256") or self.sources.prepacked
        require(not expected or media_sha == expected, "各平台 media.pak 内容不一致")
        info = inspect_package(self.identity, self.sources, platform, path, media_sha,
                               installer=installer, receipt=receipt)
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
        shared = shared or saved.get("media_sha256")
        require(shared and shared == saved.get("media_sha256"), "候选包媒体清单不一致")
        info = saved["platforms"][platform]
        receipt = {**info.get("actions", {}), "executable_sha256": info.get("executable_sha256")}
        actual = inspect_package(identity, source, platform, path, shared,
                                 installer="installer_stub" in info, receipt=receipt)
        require(info == actual, f"{platform} 构建信息或包 SHA-256 不匹配")
    return len(selected)
