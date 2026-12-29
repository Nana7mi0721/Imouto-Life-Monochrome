"""Standalone Apple Silicon build, bundle inspection and local DMG packaging."""

from __future__ import annotations

import argparse
import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import platform
import plistlib
import re
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
import unicodedata
from xml.parsers.expat import ExpatError

if __package__:
    from . import release_data
else:
    import release_data


ROOT = Path(__file__).resolve().parents[2]
WORK = ROOT / "work/out"
MANIFEST = ROOT / "tools/package/release-data.manifest"
TEMPLATE = ROOT / "macos-shell/Info.plist"
RETAIL_SYSTEM = "aaf62fc54c1df1ee63f3e5338b05ec349476346ec1a42b532c8cba0e3b3d888d"
TARGET = "aarch64-apple-darwin"
MINIMUM = "11.0"
VERSION = r"[0-9]{1,5}(?:\.[0-9]{1,5}){2}(?:-[0-9A-Za-z]+(?:\.[0-9A-Za-z]+)*)?"
SOURCE = re.compile(rb"imouto/([a-f0-9]{40})/(" + VERSION.encode("ascii") + rb")/")
APP = "ImoutoLife.app"
EXE = "Contents/MacOS/ImoutoLife"
PLIST = "Contents/Info.plist"
ICON = "Contents/Resources/ImoutoLife.icns"
DATA = "Contents/Resources/Data"
SAVE = release_data.SYSTEM_SAVE_REL
ICON_SOURCES = (
    (b"icp4", 16, "crates/wolf-shell/assets/icons/icon_titlebar_16.png"),
    (b"icp5", 32, "crates/wolf-shell/assets/icons/icon_titlebar_32.png"),
    (b"ic10", 1024, "ios-shell/Assets.xcassets/AppIcon.appiconset/AppIcon-1024.png"),
)


class Invalid(ValueError):
    """Only constant, non-sensitive diagnostics may cross the CLI boundary."""


def require(ok: object, message: str) -> None:
    if not ok:
        raise Invalid(message)


def digest(path: Path) -> str:
    result = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            result.update(chunk)
    return result.hexdigest()


def resources_digest(data: Path, entries: set[str], icon: bytes, *, save: Path | None = None) -> str:
    items = {"Data/" + name: digest(data / name) for name in entries}
    if save is not None:
        items["Data/" + SAVE] = digest(save)
    items["ImoutoLife.icns"] = hashlib.sha256(icon).hexdigest()
    return hashlib.sha256(json.dumps(items, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def linked(info: os.stat_result) -> bool:
    return stat.S_ISLNK(info.st_mode) or bool(getattr(info, "st_file_attributes", 0)
                                             & stat.FILE_ATTRIBUTE_REPARSE_POINT)


def check_path(path: Path, *, directory: bool = False, cargo_output: bool = False) -> None:
    require(".." not in path.parts, "use a path without parent traversal")
    for parent in reversed(path.parents):
        info = parent.lstat()
        require(stat.S_ISDIR(info.st_mode) and not linked(info), "unsafe path ancestor or link")
    info = path.lstat()
    require(not linked(info), "symbolic links and reparse points are forbidden")
    if directory:
        require(stat.S_ISDIR(info.st_mode), "expected an input directory")
    else:
        # Cargo may hard-link its final binary to the internal deps directory.
        require(stat.S_ISREG(info.st_mode) and (cargo_output or info.st_nlink == 1)
                and info.st_size > 0, "expected a nonempty regular file without links")


def inventory(root: Path, errors: list[str]) -> tuple[set[str], set[str]]:
    check_path(root, directory=True)
    files, dirs, seen = set(), set(), set()
    pending = [root]
    while pending:
        for path in pending.pop().iterdir():
            name = path.relative_to(root).as_posix()
            key = unicodedata.normalize("NFC", name).casefold()
            if (key in seen or any(c in path.name for c in "\\:") or path.name.endswith((" ", "."))
                    or any(ord(c) < 32 for c in path.name)):
                errors.append("ambiguous or invalid file name in input tree")
                continue
            seen.add(key)
            info = path.lstat()
            if linked(info):
                errors.append("remove symbolic links or reparse points from input tree")
            elif stat.S_ISDIR(info.st_mode):
                dirs.add(name)
                pending.append(path)
            elif stat.S_ISREG(info.st_mode) and info.st_nlink == 1:
                files.add(name)
            else:
                errors.append("remove hard links or special files from input tree")
    return files, dirs


def personal(name: str) -> bool:
    base = name.rsplit("/", 1)[-1].casefold()
    return (base == "save" or base.startswith(("save-backup", "savedata", ".imouto-", "_bg_resume"))
            or ".sav" in base or base.endswith(".prev"))


def stage_tool(function, *args):
    with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
        try:
            return function(*args)
        except SystemExit:
            raise Invalid("check release-data.manifest and required source files") from None


def allowlist() -> set[str]:
    check_path(MANIFEST)
    entries = set(stage_tool(release_data.read_manifest, MANIFEST))
    require("BasicData/CommonEvent.dat" in entries and
            not any(personal(part) for name in entries for part in name.split("/")),
            "invalid release manifest or save entry")
    return entries


def icon_bytes() -> bytes:
    chunks = bytearray()
    for tag, side, source in ICON_SOURCES:
        path = ROOT / source
        check_path(path)
        png = path.read_bytes()
        require(png.startswith(b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR" + struct.pack(">II", side, side))
                and png.endswith(b"IEND\xaeB\x60\x82"), "check source PNG for bundle icon")
        chunks.extend(tag + struct.pack(">I", len(png) + 8) + png)
    return b"icns" + struct.pack(">I", len(chunks) + 8) + chunks


def check_binary(path: Path, expected: str | None = None, *, cargo_output: bool = False) -> str:
    check_path(path, cargo_output=cargo_output)
    info = path.stat()
    require(os.name == "nt" or stat.S_IMODE(info.st_mode) == 0o755
            or cargo_output and info.st_mode & stat.S_IXUSR and not info.st_mode & 0o7022,
            "ImoutoLife must have executable mode 0755")
    require(32 <= info.st_size <= 256 * 1024 * 1024, "invalid Mach-O size")
    binary = path.read_bytes()
    magic, cpu, subtype, kind, count, size = struct.unpack_from("<6I", binary)
    require((magic, cpu, subtype, kind) == (0xFEEDFACF, 0x0100000C, 0, 2),
            "expected thin arm64 Mach-O MH_EXECUTE")
    pos, end = 32, 32 + size
    require(end <= len(binary) and 0 < count <= min(size // 8, 4096), "invalid Mach-O commands")
    minimum = sum(int(n) << shift for n, shift in zip(MINIMUM.split("."), (16, 8, 0)))
    platforms = []
    entry = text_end = None
    for _ in range(count):
        require(pos + 8 <= end, "truncated Mach-O command")
        cmd, length = struct.unpack_from("<II", binary, pos)
        require(length >= 8 and length % 8 == 0 and pos + length <= end, "invalid Mach-O command length")
        if cmd == 0x32:  # LC_BUILD_VERSION is required to distinguish macOS from other arm64 platforms.
            require(length >= 24, "truncated LC_BUILD_VERSION")
            target, min_os, sdk, tools = struct.unpack_from("<4I", binary, pos + 8)
            require(length == 24 + tools * 8 and min_os == minimum and sdk >= min_os,
                    "invalid macOS deployment target or LC_BUILD_VERSION")
            platforms.append(target)
        elif cmd in (0x24, 0x25, 0x2F, 0x30):
            raise Invalid("conflicting legacy Mach-O platform command")
        elif cmd == 0x80000028:  # LC_MAIN
            require(length == 24 and entry is None, "invalid or duplicate LC_MAIN")
            entry = struct.unpack_from("<Q", binary, pos + 8)[0]
        elif cmd == 0x19:  # LC_SEGMENT_64
            require(length >= 72, "truncated LC_SEGMENT_64")
            vmaddr, vmsize, offset, size, maxprot, prot, sections = struct.unpack_from(
                "<4Q3I", binary, pos + 24)
            require(length == 72 + sections * 80 and offset + size <= len(binary)
                    and size <= vmsize and vmaddr + vmsize <= 1 << 64, "invalid Mach-O segment bounds")
            if binary[pos + 8:pos + 24].rstrip(b"\0") == b"__TEXT":
                require(text_end is None and offset == 0 and vmaddr % 4 == 0 and size >= end
                        and prot & 4 and not prot & ~maxprot, "invalid executable __TEXT segment")
                text_end = size
        pos += length
    require(pos == end and platforms == [1], "expected a single macOS LC_BUILD_VERSION")
    require(entry is not None and text_end is not None and end <= entry <= text_end - 4 and entry % 4 == 0,
            "expected LC_MAIN inside executable __TEXT")
    ids = {match[0] for match in SOURCE.finditer(binary)}
    require(len(ids) == 1 and SOURCE.search(binary, end, text_end),
            "expected unique embedded IMOUTO_BUILD_ID in __TEXT")
    identity = ids.pop().decode("ascii")
    require(expected is None or identity == expected, "IMOUTO_BUILD_ID does not match HEAD and version")
    return identity


def plist_defaults() -> dict:
    check_path(TEMPLATE)
    values = plistlib.loads(TEMPLATE.read_bytes())
    values["LSMinimumSystemVersion"] = MINIMUM
    return values


def valid_number(value: object) -> bool:
    return (isinstance(value, str) and bool(re.fullmatch(r"[1-9][0-9]{0,9}", value))
            and int(value) <= 2100000000)


def audit_app(app: Path, *, expected_version: str | None = None,
              expected_build_id: str | None = None, require_data: bool = True) -> list[str]:
    """Inspect the bundle offline. Caller-supplied identity pins it to a specific checkout."""
    errors: list[str] = []
    if app.name != APP:
        errors.append("expected ImoutoLife.app")
    try:
        files, dirs = inventory(app, errors)
    except (OSError, Invalid, ValueError):
        return errors + ["check readable .app directory and remove links in its path"]

    expected = {EXE, PLIST, ICON}
    signature = "Contents/_CodeSignature/CodeResources"
    if "Contents/_CodeSignature" in dirs:
        expected.add(signature)
        if signature not in files:
            errors.append("missing _CodeSignature/CodeResources")
        elif "Contents/CodeResources" in files:
            # stapler puts the app ticket next to Info.plist, outside the signature seal.
            expected.add("Contents/CodeResources")
        try:
            for name in files & {signature, "Contents/CodeResources"}:
                if not 0 < (app / name).stat().st_size <= 4 * 1024 * 1024:
                    errors.append("check CodeResources signature and ticket size")
        except OSError:
            errors.append("check readability of CodeResources")
    entries = set()
    if require_data or DATA in dirs:
        try:
            entries = allowlist() | {SAVE}
            expected.update(DATA + "/" + name for name in entries)
        except (OSError, Invalid):
            errors.append("invalid or unreadable release-data.manifest")
        if DATA not in dirs:
            errors.append("missing Contents/Resources/Data")
        elif any(DATA + "/" + name not in files for name in entries):
            errors.append("restore missing Data files from release-data.manifest and retail System.sav")
    allowed_dirs = {p.as_posix() for name in expected for p in Path(name).parents}
    if files - expected or dirs - allowed_dirs:
        errors.append("remove unexpected bundle entries outside the release allowlist")
    if any(personal(name) for name in (files | dirs) - {DATA + "/Save", DATA + "/" + SAVE}):
        errors.append("remove player saves and recovery files from the bundle")

    info = {}
    try:
        require(PLIST in files and (app / PLIST).stat().st_size <= 1024 * 1024, "invalid Info.plist size")
        values = plistlib.loads((app / PLIST).read_bytes())
        require(isinstance(values, dict), "invalid Info.plist structure")
        info = values
        defaults = plist_defaults()
        for key, value in defaults.items():
            if type(info.get(key)) is not type(value) or info[key] != value:
                errors.append("verify Info.plist " + key)
        if info.keys() - defaults.keys() - {
            "CFBundleVersion", "CFBundleShortVersionString", "ImoutoVersion",
            "ImoutoBuildID", "ImoutoResourcesSHA256",
        }:
            errors.append("remove unexpected Info.plist keys")
    except (OSError, ValueError, TypeError, KeyError, IndexError, AttributeError, OverflowError, RecursionError,
            struct.error, ExpatError, plistlib.InvalidFileException):
        errors.append("restore a valid Contents/Info.plist and bundle template")
    version = info.get("ImoutoVersion")
    if not isinstance(version, str) or not re.fullmatch(VERSION, version):
        errors.append("invalid Info.plist ImoutoVersion")
    elif (info.get("CFBundleShortVersionString") != version.partition("-")[0]
          or expected_version is not None and version != expected_version):
        errors.append("check marketing version and full package version including rc")
    if not valid_number(info.get("CFBundleVersion")):
        errors.append("invalid CFBundleVersion build number")
    if expected_build_id is not None and info.get("ImoutoBuildID") != expected_build_id:
        errors.append("Info.plist ImoutoBuildID does not match requested source")
    try:
        require(EXE in files, "restore Contents/MacOS/ImoutoLife")
        identity = check_binary(app / EXE, expected_build_id)
        if identity != info.get("ImoutoBuildID") or identity.split("/")[2] != version:
            errors.append("match Info.plist ImoutoBuildID and version to the executable")
    except Invalid as exc:
        errors.append(str(exc))
    except (OSError, struct.error):
        errors.append("check readability and Mach-O header of Contents/MacOS/ImoutoLife")
    try:
        icon = icon_bytes()
        if ICON not in files or (app / ICON).stat().st_size != len(icon) or (app / ICON).read_bytes() != icon:
            errors.append("regenerate ImoutoLife.icns from the project PNGs")
    except (OSError, Invalid):
        errors.append("check ImoutoLife.icns and project icon sources")
        icon = b""
    try:
        if entries and (DATA + "/" + SAVE not in files or digest(app / DATA / SAVE) != RETAIL_SYSTEM):
            errors.append("use the pinned retail System.sav")
        if entries and all(DATA + "/" + name in files for name in entries):
            if any((app / DATA / name).stat().st_size == 0 for name in entries):
                errors.append("replace empty Data files")
            if info.get("ImoutoResourcesSHA256") != resources_digest(app / DATA, entries, icon):
                errors.append("resource SHA-256 mismatch, restage Data and icon")
    except OSError:
        errors.append("check readability of Data and retail System.sav")
    return list(dict.fromkeys(errors))


def source_files(data: Path, requested: Path | None) -> tuple[Path, set[str]]:
    errors = []
    files, dirs = inventory(data, errors)
    require(not errors, "unsafe Data tree, remove links, special files and ambiguous names")
    require("Save" not in files and SAVE not in dirs
            and not any(personal(name) for name in (files | dirs) - {"Save", SAVE})
            and not any(name.startswith("Save/") and name != SAVE for name in files | dirs),
            "remove player saves and recovery files from the source Data tree")
    if SAVE in files:
        require(digest(data / SAVE) == RETAIL_SYSTEM, "non-retail System.sav in source Data")
    template = WORK / "retail_saves/System.sav"
    save = requested or (template if os.path.lexists(template) else data / SAVE)
    check_path(save)
    require(save.name == "System.sav" and digest(save) == RETAIL_SYSTEM,
            "expected a pinned retail System.sav template")
    entries = allowlist()
    require(entries <= files, "source Data is missing files from release-data.manifest")
    return save, entries


def assemble(app: Path, binary: Path, data: Path, save: Path, entries: set[str],
             version: str, number: str, identity: str) -> None:
    check_binary(binary, identity)
    icon = icon_bytes()
    (app / EXE).parent.mkdir(parents=True)
    shutil.copyfile(binary, app / EXE)
    (app / EXE).chmod(0o755)
    stage_tool(release_data.stage, data, MANIFEST, app / DATA, save, [], False)
    for name in entries | {SAVE}:
        (app / DATA / name).chmod(0o644)
    (app / ICON).write_bytes(icon)
    info = plist_defaults()
    info.update(CFBundleVersion=number, CFBundleShortVersionString=version.partition("-")[0],
                ImoutoBuildID=identity, ImoutoVersion=version,
                ImoutoResourcesSHA256=resources_digest(data, entries, icon, save=save))
    (app / PLIST).write_bytes(plistlib.dumps(info))
    verify_bundle(app, version, identity)


def verify_bundle(app: Path, version: str, identity: str) -> None:
    errors = audit_app(app, expected_version=version, expected_build_id=identity)
    require(not errors, " | ".join(errors))


def run(*args, env: dict[str, str] | None = None, capture: bool = False) -> bytes:
    try:
        result = subprocess.run(args, cwd=ROOT, env=env, stdin=subprocess.DEVNULL,
                                stdout=subprocess.PIPE if capture else subprocess.DEVNULL,
                                stderr=subprocess.DEVNULL, check=False)
    except OSError:
        raise Invalid(f"cannot launch {args[0]}, check the installed tools") from None
    require(result.returncode == 0, f"{args[0]} {args[1]} failed (exit {result.returncode})")
    return result.stdout or b""


def preview_head() -> str:
    # A preview cannot run git, including optional index updates.
    git = ROOT / ".git"
    if git.is_file():
        git = ROOT / git.read_text(encoding="utf-8").strip().removeprefix("gitdir: ")
    head = (git / "HEAD").read_text(encoding="utf-8").strip()
    if not head.startswith("ref: "):
        return head
    ref = head[5:]
    require(ref.startswith("refs/") and ".." not in ref, "invalid Git HEAD reference")
    if (git / "commondir").is_file():
        git = git / (git / "commondir").read_text(encoding="utf-8").strip()
    if (git / ref).is_file():
        return (git / ref).read_text(encoding="utf-8").strip()
    for line in (git / "packed-refs").read_text(encoding="utf-8").splitlines():
        if line.endswith(" " + ref):
            return line.partition(" ")[0]
    raise Invalid("cannot read Git HEAD, check the checkout")


def build_identity(version: str, *, dry: bool = False, clean: bool = True) -> str:
    if dry:
        head = preview_head()
    else:
        head = run("git", "rev-parse", "--verify", "HEAD", capture=True).decode("ascii").strip()
        if clean:
            changes = run("git", "status", "--porcelain", "--", "Cargo.*", ".cargo", "crates",
                          "tools", "macos-shell", "ios-shell/Assets.xcassets", capture=True)
            require(not changes.strip(), "commit build input changes before creating a candidate")
    require(re.fullmatch("[a-f0-9]{40}", head), "expected a full Git HEAD")
    identity = f"imouto/{head}/{version}/"
    require((os.environ.get("IMOUTO_BUILD_ID") or identity) == identity,
            "IMOUTO_BUILD_ID does not match HEAD and version")
    return identity


def fresh_directory(path: Path) -> None:
    require(not os.path.lexists(path), "output exists, choose a new --out-dir or build number")
    require(".." not in path.parts, "use an output path without parent traversal")
    existing = next((p for p in path.parents if os.path.lexists(p)), None)
    require(existing is not None, "output filesystem is unavailable")
    check_path(existing, directory=True)


def prepare_work() -> None:
    if not os.path.lexists(WORK):
        fresh_directory(WORK)
        WORK.mkdir(parents=True, exist_ok=True)
    check_path(WORK, directory=True)


@contextlib.contextmanager
def scratch_area():
    prepare_work()
    scratch = Path(tempfile.mkdtemp(prefix="macos-", dir=WORK))
    original = scratch.lstat()
    removed = False
    try:
        yield scratch
        # Tool-created descendants can outlive the operation. Never remove them recursively.
        try:
            if os.path.samestat(original, scratch.lstat()):
                scratch.rmdir()
                removed = True
        except OSError:
            pass
    finally:
        if not removed:
            print(f"Scratch retained at work/out/{scratch.name}", file=sys.stderr)


def rename_exclusive(stage: Path, dest: Path) -> None:
    if os.name == "nt":
        stage.rename(dest)
        return
    # POSIX rename may replace an empty directory created after preflight.
    import ctypes
    libc = ctypes.CDLL(None, use_errno=True)
    src, dst = os.fsencode(stage), os.fsencode(dest)
    if sys.platform == "darwin" and hasattr(libc, "renamex_np"):
        rename = libc.renamex_np
        rename.argtypes = [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_uint]
        rename.restype = ctypes.c_int
        result = rename(src, dst, 0x4)  # RENAME_EXCL
    elif sys.platform == "linux" and hasattr(libc, "renameat2"):
        rename = libc.renameat2
        rename.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint]
        rename.restype = ctypes.c_int
        result = rename(-100, src, -100, dst, 1)  # AT_FDCWD, RENAME_NOREPLACE
    else:
        raise Invalid("exclusive directory rename unavailable on this host")
    require(result == 0, "exclusive output rename failed, check permissions or choose a new destination")


def publish(stage: Path, dest: Path) -> None:
    fresh_directory(dest)
    dest.parent.mkdir(parents=True, exist_ok=True)
    check_path(dest.parent, directory=True)
    check_path(stage, directory=True)
    require(stage.stat().st_dev == dest.parent.stat().st_dev,
            "use an output directory on the same filesystem as work/out for atomic publication")
    rename_exclusive(stage, dest)


def build(args, identity: str, dest: Path) -> None:
    command = ["cargo", "check" if args.check_only else "build", "--locked",
               "-p", "wolf-shell", "--bin", "wolf-shell", "--target", TARGET]
    if not args.check_only:
        command += ["--profile", "release-dist"]
    print(" ".join(command))
    if args.dry_run:
        return
    if not args.check_only:
        require(platform.system() == "Darwin", "native build requires macOS and Xcode")
        fresh_directory(dest)
    env = dict(os.environ, MACOSX_DEPLOYMENT_TARGET=MINIMUM, IMOUTO_BUILD_ID=identity)
    target_dir = ROOT / os.environ.get("CARGO_TARGET_DIR", "target")
    env["CARGO_TARGET_DIR"] = str(target_dir)
    run(*command, env=env)
    if args.check_only:
        return
    require(build_identity(args.version) == identity, "source changed during build")
    source = target_dir / TARGET / "release-dist/wolf-shell"
    check_binary(source, identity, cargo_output=True)
    with scratch_area() as scratch:
        stage = scratch / "bin"
        stage.mkdir()
        shutil.copyfile(source, stage / "wolf-shell")
        (stage / "wolf-shell").chmod(0o755)
        check_binary(stage / "wolf-shell", identity)
        require(set(stage.iterdir()) == {stage / "wolf-shell"}, "unexpected files beside wolf-shell")
        publish(stage, dest)
    print("MACOS_BUILD_OK wolf-shell")


DEVELOPER_REQUIREMENT = (
    "=anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists "
    "and certificate leaf[field.1.2.840.113635.100.6.1.13] exists"
)


def artifact_digest(path: Path, signed: bool, stapled: bool) -> str:
    if path.suffix != ".app":
        check_path(path)
        return digest(path)
    errors = []
    files, dirs = inventory(path, errors)
    require(not errors, "unsafe entries in assessed app")
    require(("Contents/_CodeSignature/CodeResources" in files) == signed
            and ("Contents/CodeResources" in files) == stapled,
            "signature or notarization ticket does not match assessment")
    tree = [sorted(dirs), {name: digest(path / name) for name in files}]
    return hashlib.sha256(json.dumps(tree, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def check_volume(volume: Path, assessment: dict, app_hash: str) -> tuple:
    check_path(volume, directory=True)
    link = volume / "Applications"
    app = volume / APP
    require({p.name for p in volume.iterdir()} == {APP, "Applications"} and link.is_symlink(),
            "DMG source must contain only ImoutoLife.app and the Applications link")
    target = os.readlink(link)
    require((target.replace("\\", "/") if os.name == "nt" else target) == "/Applications",
            "invalid DMG Applications link")
    require(artifact_digest(app, assessment["codesign_verified"], assessment["notarized"]) == app_hash,
            "app inventory or resource SHA-256 changed during DMG creation")
    return tuple((st.st_dev, st.st_ino, st.st_mtime_ns) for st in
                 (volume.lstat(), app.lstat(), link.lstat()))


def sign_and_assess(path: Path, mode: str, notarize: bool) -> tuple[dict, str]:
    status = dict(signing=mode, codesign_verified=False, notarized=False, gatekeeper="not-assessed")
    if mode == "unsigned":
        return status, artifact_digest(path, False, False)
    app = path.suffix == ".app"
    sign = ["codesign", "--force", "--sign"]
    verify = ["codesign", "--verify", "--strict"]
    if app:
        verify.append("--deep")
    if mode == "developer-id":
        # The generic selector must resolve to one local Developer ID Application identity.
        sign += ["Developer ID Application:", "--timestamp"]
        if app:
            sign += ["--options", "runtime"]
        verify += ["--test-requirement", DEVELOPER_REQUIREMENT]
    else:
        sign += ["-", "--timestamp=none"]
    if not app:
        sign += ["--identifier", "com.inusuku.imoutolife.dmg"]
    run(*sign, path)
    fingerprint = artifact_digest(path, True, False)
    run(*verify, path)
    status["codesign_verified"] = True
    if notarize:
        upload = path
        if app:
            upload = path.parent.parent / "notary.zip"
            run("ditto", "-c", "-k", "--keepParent", path, upload)
        result = run("xcrun", "notarytool", "submit", upload, "--keychain-profile",
                     "imouto-macos-notary", "--wait", "--output-format", "json", capture=True)
        response = json.loads(result)
        require(isinstance(response, dict) and response.get("status") == "Accepted",
                "notarytool did not return Accepted")
        require(artifact_digest(path, True, False) == fingerprint, "artifact changed before stapling")
        run("xcrun", "stapler", "staple", path)
        fingerprint = artifact_digest(path, True, True)
        run("xcrun", "stapler", "validate", path)
        run(*verify, path)
        status["notarized"] = True
    if mode == "developer-id":
        assessment = ["execute"] if app else ["open", "--context", "context:primary-signature"]
        run("spctl", "--assess", "--type", *assessment, path)
        status["gatekeeper"] = "accepted"
    require(artifact_digest(path, True, status["notarized"]) == fingerprint,
            "artifact changed during signature or Gatekeeper verification")
    return status, fingerprint


def package_record(app: Path, dmg: Path, status: dict, app_hash: str, dmg_hash: str) -> dict:
    info = plistlib.loads((app / PLIST).read_bytes())
    identity = info["ImoutoBuildID"]
    return {
        "version": info["ImoutoVersion"], "build_number": int(info["CFBundleVersion"]),
        "git_sha": identity.split("/")[1], "build_id": identity,
        "target": TARGET, "architecture": "arm64", "minimum_macos": MINIMUM,
        "bundle_id": info["CFBundleIdentifier"], "executable_sha256": digest(app / EXE),
        "plist_sha256": digest(app / PLIST), "manifest_sha256": digest(MANIFEST),
        "resources_sha256": info["ImoutoResourcesSHA256"], "icon_sha256": digest(app / ICON),
        "icon_sources": [source for _, _, source in ICON_SOURCES],
        "app_sha256": app_hash, "dmg": dmg.name, "dmg_sha256": dmg_hash, **status,
    }


def record_bytes(record: dict) -> bytes:
    return (json.dumps(record, indent=2, sort_keys=True) + "\n").encode("ascii")


def checksums(record: dict, raw: bytes) -> bytes:
    return (f"{record['dmg_sha256']}  {record['dmg']}\n"
            f"{hashlib.sha256(raw).hexdigest()}  package.json\n").encode("ascii")


def checked_receipt(app: Path, receipt: Path) -> dict:
    errors = audit_app(app)
    require(not errors, " | ".join(errors))
    require(receipt.name == "package.json", "expected package.json")
    sums = receipt.parent / "SHA256SUMS.txt"
    for path in (receipt, sums):
        check_path(path)
        require(path.stat().st_size <= 65536, "oversized receipt or checksums")
    raw = receipt.read_bytes()
    supplied = json.loads(raw)
    require(isinstance(supplied, dict), "invalid package.json structure")
    signing, notarized = supplied.get("signing"), supplied.get("notarized")
    require(signing in ("unsigned", "ad-hoc", "developer-id") and type(notarized) is bool
            and (not notarized or signing == "developer-id"), "invalid receipt signing status")
    status = dict(signing=signing, codesign_verified=signing != "unsigned", notarized=notarized,
                  gatekeeper="accepted" if signing == "developer-id" else "not-assessed")
    version = plistlib.loads((app / PLIST).read_bytes())["ImoutoVersion"]
    mode = signing + ("-notarized" if notarized else "")
    name = f"ImoutoLife-{version}-shell-macos-arm64-{mode}.dmg"
    require(supplied.get("dmg") == name, "invalid receipt DMG name")
    dmg = receipt.parent / name
    app_hash = artifact_digest(app, status["codesign_verified"], notarized)
    record = package_record(app, dmg, status, app_hash, artifact_digest(dmg, False, False))
    # Only the canonical receipt produced here is accepted, including exact JSON field types.
    require(raw == record_bytes(record), "package.json does not match the app and DMG")
    require(sums.read_bytes() == checksums(record, raw), "SHA256SUMS.txt does not match DMG and package.json")
    return record


def audit_receipt(app: Path, receipt: Path | None = None) -> list[str]:
    """Check local artifacts against a receipt, including a separately mounted app."""
    try:
        checked_receipt(app, app.parent / "package.json" if receipt is None else receipt)
    except Invalid as exc:
        return [str(exc)]
    except (OSError, ValueError, TypeError, KeyError, IndexError, AttributeError, RecursionError,
            OverflowError, struct.error, ExpatError, plistlib.InvalidFileException):
        return ["check readability, format and paths of package.json, SHA256SUMS.txt, app and DMG"]
    return []


def verify_receipt(folder: Path, dmg: Path, identity: str, args, *, pinned: dict | None = None) -> None:
    record = checked_receipt(folder / APP, folder / "package.json")
    require(dmg == folder / record["dmg"] and identity == record["build_id"]
            and args.version == record["version"] and args.build_number == str(record["build_number"])
            and args.sign == record["signing"] and args.notarize == record["notarized"],
            "unexpected macOS build identity or signing status")
    require(pinned is None or record == pinned, "artifacts differ from the verified signing results")


def write_receipt(folder: Path, record: dict) -> None:
    receipt = folder / "package.json"
    raw = record_bytes(record)
    with receipt.open("xb") as stream:
        stream.write(raw)
    with (folder / "SHA256SUMS.txt").open("xb") as stream:
        stream.write(checksums(record, raw))


def package(args, identity: str, default_bin: Path) -> None:
    mode = args.sign + ("-notarized" if args.notarize else "")
    dest = args.out_dir or WORK / "dist/macos-shell" / args.version / f"{args.build_number}-{mode}"
    binary = args.binary or default_bin
    stem = f"ImoutoLife-{args.version}-shell-macos-arm64-{mode}"
    print(f"build_number={args.build_number} signing={args.sign} notarize={args.notarize}")
    if args.dry_run:
        print(f"{APP} <- wolf-shell + Info.plist + icns + release-data.manifest + retail System.sav")
        if args.sign != "unsigned":
            print("After assembly, codesign and verify app, then repeat for DMG")
        if args.notarize:
            print("notarytool submit and stapler validate for app and DMG")
        if args.sign == "developer-id":
            print("Require Gatekeeper approval via spctl for app and DMG")
        print(f"hdiutil create {stem}.dmg with /Applications, verify and write SHA256SUMS.txt + package.json")
        return
    require(platform.system() == "Darwin", "DMG packaging requires macOS")
    fresh_directory(dest)
    require(not dest.is_relative_to(args.data_root), "keep output outside the source Data tree")
    save, entries = source_files(args.data_root, args.system_save)
    with scratch_area() as scratch:
        root = scratch / "volume"
        folder = scratch / "output"
        folder.mkdir()
        app = root / APP
        assemble(app, binary, args.data_root, save, entries, args.version, args.build_number, identity)
        before = digest(app / PLIST)
        assessment, app_hash = sign_and_assess(app, args.sign, args.notarize)
        verify_bundle(app, args.version, identity)
        require(digest(app / PLIST) == before, "Info.plist changed after assembly")
        (root / "Applications").symlink_to("/Applications", target_is_directory=True)
        dmg = folder / (stem + ".dmg")
        volume_state = check_volume(root, assessment, app_hash)
        run("hdiutil", "create", "-volname", "ImoutoLife", "-srcfolder", root,
            "-fs", "HFS+", "-format", "UDZO", dmg)
        require(check_volume(root, assessment, app_hash) == volume_state, "DMG source changed during creation")
        check_path(dmg)
        disk_assessment, dmg_hash = sign_and_assess(dmg, args.sign, args.notarize)
        require(disk_assessment == assessment, "inconsistent app and DMG assessment")
        run("hdiutil", "verify", dmg)
        require(artifact_digest(dmg, False, False) == dmg_hash, "DMG changed after assessment")
        require(set(folder.iterdir()) == {dmg}, "unexpected files beside DMG")
        rename_exclusive(app, folder / APP)
        app = folder / APP
        verify_bundle(app, args.version, identity)
        require(digest(app / PLIST) == before and
                artifact_digest(app, assessment["codesign_verified"], assessment["notarized"]) == app_hash,
                "app changed during DMG creation")
        pinned = package_record(app, dmg, assessment, app_hash, dmg_hash)
        write_receipt(folder, pinned)
        require(build_identity(args.version) == identity, "source changed during packaging")
        require(set(folder.iterdir()) == {app, dmg, folder / "package.json", folder / "SHA256SUMS.txt"},
                "unexpected files in final output")
        verify_receipt(folder, dmg, identity, args, pinned=pinned)
        publish(folder, dest)
    print(f"MACOS_PACKAGE_OK {stem}.dmg")
    if not args.notarize:
        print("Local candidate only. No notarization.")


class Parser(argparse.ArgumentParser):
    def error(self, message):
        self.exit(2, "error: invalid options, see --help\n")


def arguments(argv: list[str]):
    require(argv and argv[0] in ("build", "package"), "select build or package")
    action = argv[0]
    parser = Parser(prog=f"tools/{action}-shell-macos.sh", allow_abbrev=False,
                    description=f"Native {TARGET}, macOS {MINIMUM} or later.")
    parser.add_argument("--version", help="full package version, including any -rc suffix")
    parser.add_argument("--dry-run", action="store_true", help="print only, no tool probes or writes")
    parser.add_argument("--out-dir", type=Path, help="new destination on the work/out filesystem")
    if action == "build":
        parser.add_argument("--check-only", action="store_true", help="cargo check only")
    else:
        parser.add_argument("--bin", "--binary", dest="binary", type=Path,
                            help="prebuilt wolf-shell, defaults to the matching build script output")
        parser.add_argument("--data-root", type=Path, default=ROOT / "work/Data")
        parser.add_argument("--system-save", type=Path, help="pinned retail System.sav only")
        parser.add_argument("--build-number", help="CFBundleVersion, or IMOUTO_MACOS_BUILD_NUMBER")
        parser.add_argument("--sign", choices=("unsigned", "ad-hoc", "developer-id"), default="unsigned",
                            help="Developer ID requires one matching local identity and Gatekeeper approval")
        parser.add_argument("--notarize", action="store_true",
                            help="send signed app and DMG to Apple via Keychain profile imouto-macos-notary")
    args = parser.parse_args(argv[1:])
    for key, value in vars(args).items():
        if isinstance(value, Path):
            setattr(args, key, value.absolute())
    if args.version is None:
        inherited = SOURCE.fullmatch(os.environ.get("IMOUTO_BUILD_ID", "").encode())
        if inherited:
            args.version = inherited[2].decode("ascii")
        else:
            cargo = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
            section = cargo.partition("[workspace.package]")[2].partition("\n[")[0]
            found = re.search(r'^version\s*=\s*"([^"]+)"', section, re.M)
            require(found, "missing workspace version, supply --version")
            args.version = found[1]
    require(len(args.version) <= 64 and re.fullmatch(VERSION, args.version), "invalid --version")
    if action == "package":
        require(not args.notarize or args.sign == "developer-id", "--notarize requires --sign developer-id")
        major, minor, patch = map(int, args.version.partition("-")[0].split("."))
        requested = os.environ.get("IMOUTO_MACOS_BUILD_NUMBER")
        if args.build_number is None:
            args.build_number = requested or str(max(1, major * 10000 + minor * 100 + patch))
        require(valid_number(args.build_number) and (not requested or args.build_number == requested),
                "invalid or conflicting macOS build number")
    return args


def main(argv: list[str]) -> int:
    try:
        args = arguments(argv)
        identity = build_identity(args.version, dry=args.dry_run, clean=not getattr(args, "check_only", False))
        print(f"IMOUTO_BUILD_ID={identity} MACOSX_DEPLOYMENT_TARGET={MINIMUM} target={TARGET}")
        bin_dir = WORK / "macos-shell" / identity.split("/")[1] / args.version
        if argv[0] == "build":
            build(args, identity, args.out_dir or bin_dir)
        else:
            package(args, identity, bin_dir / "wolf-shell")
    except Invalid as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 1
    except (OSError, ValueError, struct.error, plistlib.InvalidFileException, ExpatError):
        print("error: check input files, permissions, Git metadata and tool responses", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
