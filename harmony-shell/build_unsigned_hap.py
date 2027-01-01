"""Build an unsigned HarmonyOS NEXT HAP from `wolf-shell` + `harmony-shell/`."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import probe


ROOT = Path(__file__).resolve().parents[1]
HARMONY_DIR = ROOT / "harmony-shell"
RAWFILE_DATA_DIR = HARMONY_DIR / "entry/src/main/resources/rawfile/wolf_data"
MANIFEST_NAME = "_wolf_manifest.txt"
# Avoid a leading dot inside rawfile/: hvigor's resource compiler skips dotfiles.
STAMP_NAME = "_wolf_stamp.txt"
TARGET = probe.TARGET
SAVE_DIR = ROOT / "work/Data/Save"
DEFAULT_MEDIA_PAK = ROOT / "work/out/android/media.pak"
DEFAULT_RELEASE_MANIFEST = ROOT / "tools/package/release-data.manifest"
RELEASE_DATA_TOOL = ROOT / "tools/package/release_data.py"
MEDIA_PREFIXES = (
    "Picture/",
    "cg/",
    "BGM/",
    "SE/",
    "CharaChip/",
    "SystemFile/",
    "BalloonBase_CafeLatte/",
)
MEDIA_PREFIXES_LOWER = tuple(prefix.casefold() for prefix in MEDIA_PREFIXES)
EXCLUDED_FONTS = (
    "◆GenJyuuGothicX-P-Bold.ttf",
    "07やさしさゴシックボールド.ttf",
)
EXCLUDED_FONTS_LOWER = frozenset(name.casefold() for name in EXCLUDED_FONTS)
RETAIL_SYSTEM_SAV_SHA256 = "aaf62fc54c1df1ee63f3e5338b05ec349476346ec1a42b532c8cba0e3b3d888d"
SAVEDATA_RE = re.compile(r"^savedata.*\.sav$", re.IGNORECASE)
CMD_META_RE = re.compile(r'[&|^%!<>";\r\n\0]')
SUPPORTED_PROFILES = ("debug", "release", "release-dist")


def hvigor_build_mode(profile: str) -> str:
    if profile == "debug":
        return "debug"
    if profile in ("release", "release-dist"):
        return "release"
    raise ValueError(f"Unsupported profile: {profile!r}")


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def find_sdk_root() -> Path | None:
    _, sdks = probe.local_roots()
    candidates = set()
    for sdk in sdks:
        if not sdk.is_dir():
            continue
        if sdk.name == "native":
            sdk = sdk.parent
        candidates.update((sdk, sdk / "openharmony", sdk / "default/openharmony"))
        candidates.update(p for p in sdk.glob("[0-9]*") if p.name.isdecimal())
    for root in sorted(candidates):
        native = root / "native"
        usr = native / "sysroot/usr"
        if (
            (root / "ets").is_dir()
            and probe.local_tool(native / "llvm/bin", "clang")
            and (usr / "lib/aarch64-linux-ohos").is_dir()
            and all((usr / "include" / header).is_file() for header in probe.HEADERS)
        ):
            return root
    return None


def find_tool(dirs: list[Path], names: tuple[str, ...]) -> Path | None:
    suffixes = (".exe", ".cmd", ".bat") if os.name == "nt" else ("",)
    search = [*dirs, *(Path(p) for p in os.get_exec_path() if p and Path(p).is_absolute())]
    for directory in search:
        for name in names:
            for suffix in suffixes:
                candidate = directory / (name + suffix)
                if candidate.is_file() and os.access(candidate, os.X_OK):
                    return candidate
    return None


def find_hvigorw() -> Path | None:
    studios, _ = probe.local_roots()
    dirs = [p / "tools/hvigor/bin" for p in studios]
    if os.environ.get("HVIGOR_HOME"):
        hv = Path(os.environ["HVIGOR_HOME"])
        dirs.extend((hv / "bin", hv / "hvigor/bin"))
    return find_tool(dirs, ("hvigorw", "hvigor"))


def verify_save_dir_clean() -> None:
    system_sav = SAVE_DIR / "System.sav"
    if not system_sav.is_file():
        return
    actual = sha256_file(system_sav)
    if actual != RETAIL_SYSTEM_SAV_SHA256:
        raise RuntimeError(
            f"work/Data/Save/System.sav sha256 mismatch: {actual} != {RETAIL_SYSTEM_SAV_SHA256}"
        )


def is_valid_game_data_dir(data_dir: Path) -> bool:
    if not data_dir.is_dir():
        return False
    return (data_dir / "BasicData/CommonEvent.dat").is_file() or (
        data_dir / "CommonEvent.dat"
    ).is_file()


def resolve_game_data_dir(explicit: str | None, allow_empty: bool) -> Path | None:
    if explicit is not None:
        candidate = Path(explicit).expanduser().resolve()
        if not is_valid_game_data_dir(candidate):
            raise RuntimeError(
                f"--game-data path is missing BasicData/CommonEvent.dat or CommonEvent.dat: {candidate}"
            )
        return candidate

    default_data = ROOT / "work/Data"
    if is_valid_game_data_dir(default_data):
        return default_data

    if allow_empty:
        print("WARN: No game data found; building empty-shell HAP (--allow-empty-data).")
        return None

    raise RuntimeError(
        "No game data found (checked work/Data). Pass --game-data <path> or --allow-empty-data."
    )


def resolve_media_pak(
    explicit: str | None,
    data_dir: Path | None,
    *,
    no_media_pak: bool = False,
) -> Path | None:
    if no_media_pak:
        if explicit is not None:
            raise RuntimeError("Cannot combine --media-pak with --no-media-pak.")
        return None
    if explicit is not None:
        candidate = Path(explicit).expanduser().resolve()
        if candidate.is_symlink() or not candidate.is_file() or candidate.stat().st_size <= 0:
            raise RuntimeError(f"--media-pak is missing, empty, or a symlink: {candidate}")
        return candidate
    if data_dir is not None:
        local = data_dir / "media.pak"
        if local.is_symlink():
            raise RuntimeError(f"Refusing to use symlink media.pak: {local}")
        if local.is_file() and local.stat().st_size > 0:
            return local
    if DEFAULT_MEDIA_PAK.is_file() and not DEFAULT_MEDIA_PAK.is_symlink() and DEFAULT_MEDIA_PAK.stat().st_size > 0:
        return DEFAULT_MEDIA_PAK
    return None


def should_include_rel_path(
    rel_posix: str,
    *,
    exclude_media: bool = False,
    exclude_fonts: bool = False,
) -> bool:
    parts = rel_posix.split("/")
    name = parts[-1]
    lower_name = name.lower()
    if any(p in ("", ".", "..") for p in parts):
        raise RuntimeError(f"Unsafe relative path in game data: {rel_posix!r}")
    if any(ch in rel_posix for ch in ("\n", "\r", "\0", "\\", ":")):
        raise RuntimeError(f"Unsupported character in game data path: {rel_posix!r}")
    if name in (MANIFEST_NAME, STAMP_NAME, ".staging_stamp") or name.startswith(".imouto-"):
        return False
    if lower_name.endswith((".prev", ".tmp", ".lock")):
        return False
    if parts[0].lower() == "save":
        # Never bundle player progress; only keep the pristine retail System.sav template.
        return len(parts) == 2 and lower_name == "system.sav"
    if SAVEDATA_RE.match(name):
        return False
    if exclude_media:
        if len(parts) == 1 and lower_name == "media.pak":
            return False
        folded = rel_posix.casefold()
        if any(folded.startswith(prefix) for prefix in MEDIA_PREFIXES_LOWER):
            return False
    if exclude_fonts and len(parts) == 1 and name.casefold() in EXCLUDED_FONTS_LOWER:
        return False
    return True


def _stage_with_release_manifest(
    data_dir: Path,
    dest_dir: Path,
    manifest_path: Path,
    *,
    exclude_fonts: bool,
) -> list[tuple[str, Path]]:
    system_save = data_dir / "Save/System.sav"
    if not system_save.is_file() or system_save.is_symlink():
        raise RuntimeError(f"Missing or symlink retail System.sav: {system_save}")
    actual = sha256_file(system_save)
    if actual != RETAIL_SYSTEM_SAV_SHA256:
        raise RuntimeError(
            f"System.sav sha256 mismatch: {actual} != {RETAIL_SYSTEM_SAV_SHA256}"
        )

    if dest_dir.exists():
        shutil.rmtree(dest_dir)
    dest_dir.mkdir(parents=True, exist_ok=True)

    cmd = [
        sys.executable,
        "-I",
        "-B",
        "-X",
        "utf8",
        str(RELEASE_DATA_TOOL),
        "stage",
        "--root",
        str(data_dir),
        "--manifest",
        str(manifest_path),
        "--dest",
        str(dest_dir),
        "--system-save",
        str(system_save),
    ]
    for prefix in MEDIA_PREFIXES:
        cmd.extend(["--exclude-prefix", prefix])
    if exclude_fonts:
        for font in EXCLUDED_FONTS:
            cmd.extend(["--exclude-prefix", font])

    result = subprocess.run(cmd, cwd=ROOT, shell=False, check=False)
    if result.returncode != 0:
        raise RuntimeError(f"release_data.py stage failed with exit code {result.returncode}")

    staged_entries: list[tuple[str, Path]] = []
    for root_str, dirnames, filenames in os.walk(dest_dir):
        dirnames.sort()
        filenames.sort()
        current_root = Path(root_str)
        for dirname in dirnames:
            if (current_root / dirname).is_symlink():
                raise RuntimeError(f"Staged directory contains symlink: {current_root / dirname}")
        for filename in filenames:
            fpath = current_root / filename
            if fpath.is_symlink():
                raise RuntimeError(f"Staged file is a symlink: {fpath}")
            staged_entries.append((fpath.relative_to(dest_dir).as_posix(), fpath))
    return staged_entries


def stage_game_data(
    data_dir: Path,
    dest_dir: Path = RAWFILE_DATA_DIR,
    *,
    media_pak: Path | None = None,
    exclude_fonts: bool = False,
    manifest_path: Path | None = None,
) -> tuple[int, int, str]:
    if data_dir.is_symlink():
        raise RuntimeError(f"Refusing to stage symlink game data root: {data_dir}")
    if media_pak is not None:
        if media_pak.is_symlink() or not media_pak.is_file() or media_pak.stat().st_size <= 0:
            raise RuntimeError(f"Invalid media.pak source: {media_pak}")

    if manifest_path is not None and media_pak is not None:
        staged_entries = _stage_with_release_manifest(
            data_dir,
            dest_dir,
            manifest_path,
            exclude_fonts=exclude_fonts,
        )
        dst_pak = dest_dir / "media.pak"
        shutil.copy2(media_pak, dst_pak)
        staged_entries.append(("media.pak", dst_pak))
        staged_entries.sort(key=lambda item: item[0])

        digest = hashlib.sha256()
        total_bytes = 0
        manifest_lines: list[str] = []
        for rel_posix, fpath in staged_entries:
            total_bytes += fpath.stat().st_size
            digest.update(rel_posix.encode("utf-8"))
            digest.update(b"\0")
            with fpath.open("rb") as stream:
                for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                    digest.update(chunk)
            digest.update(b"\0")
            manifest_lines.append(rel_posix)

        stamp = digest.hexdigest()
        with (dest_dir / MANIFEST_NAME).open("w", encoding="utf-8", newline="\n") as handle:
            handle.write("\n".join(manifest_lines) + "\n")
        with (dest_dir / STAMP_NAME).open("w", encoding="utf-8", newline="\n") as handle:
            handle.write(stamp + "\n")
        return len(staged_entries), total_bytes, stamp

    if dest_dir.exists():
        shutil.rmtree(dest_dir)
    dest_dir.mkdir(parents=True, exist_ok=True)

    exclude_media = media_pak is not None
    rel_entries: list[tuple[str, Path]] = []
    for root_str, dirnames, filenames in os.walk(data_dir):
        dirnames.sort()
        filenames.sort()
        current_root = Path(root_str)
        for dirname in dirnames:
            dpath = current_root / dirname
            if dpath.is_symlink():
                raise RuntimeError(f"Refusing to stage symlink directory in game data: {dpath}")
        for filename in filenames:
            src = current_root / filename
            if src.is_symlink():
                raise RuntimeError(f"Refusing to stage symlink in game data: {src}")
            rel_posix = src.relative_to(data_dir).as_posix()
            if should_include_rel_path(
                rel_posix,
                exclude_media=exclude_media,
                exclude_fonts=exclude_fonts,
            ):
                rel_entries.append((rel_posix, src))

    if media_pak is not None:
        rel_entries.append(("media.pak", media_pak))

    rel_entries.sort(key=lambda item: item[0])
    if not rel_entries:
        raise RuntimeError(f"No stageable files found under {data_dir}")

    digest = hashlib.sha256()
    total_bytes = 0
    manifest_lines: list[str] = []

    for rel_posix, src in rel_entries:
        dst = dest_dir / rel_posix
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(src, dst)
        file_size = dst.stat().st_size
        total_bytes += file_size

        digest.update(rel_posix.encode("utf-8"))
        digest.update(b"\0")
        with dst.open("rb") as stream:
            for chunk in iter(lambda: stream.read(1024 * 1024), b""):
                digest.update(chunk)
        digest.update(b"\0")
        manifest_lines.append(rel_posix)

    stamp = digest.hexdigest()
    with (dest_dir / MANIFEST_NAME).open("w", encoding="utf-8", newline="\n") as handle:
        handle.write("\n".join(manifest_lines) + "\n")
    with (dest_dir / STAMP_NAME).open("w", encoding="utf-8", newline="\n") as handle:
        handle.write(stamp + "\n")

    return len(rel_entries), total_bytes, stamp


def clear_staged_rawfile(dest_dir: Path = RAWFILE_DATA_DIR) -> None:
    if dest_dir.exists():
        shutil.rmtree(dest_dir)
    rawfile_parent = dest_dir.parent
    if rawfile_parent.exists() and not any(rawfile_parent.iterdir()):
        rawfile_parent.rmdir()


def build_rust_so(cargo: str, sdk_root: Path, profile: str) -> Path:
    clang_name = "clang.exe" if os.name == "nt" else "clang"
    clang = sdk_root / "native/llvm/bin" / clang_name
    sysroot = sdk_root / "native/sysroot"
    env = os.environ.copy()
    env["CARGO_NET_OFFLINE"] = "true"
    env["RUSTUP_AUTO_INSTALL"] = "0"
    env["CARGO_TARGET_AARCH64_UNKNOWN_LINUX_OHOS_LINKER"] = str(clang)
    env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join([
        "-Clink-arg=--target=aarch64-linux-ohos",
        f"-Clink-arg=--sysroot={sysroot}",
        "-Clink-arg=-fuse-ld=lld",
    ])
    cmd = [
        cargo,
        "build",
        "--offline",
        "--frozen",
        "--target",
        TARGET,
        "-p",
        "wolf-shell",
        "--lib",
        "--message-format=json",
    ]
    if profile == "release":
        cmd.append("--release")
    elif profile == "release-dist":
        cmd.extend(["--profile", "release-dist"])
    elif profile != "debug":
        raise ValueError(f"Unsupported Rust profile: {profile!r}")

    print(f"==> Building wolf-shell ({profile}) for {TARGET}")
    result = subprocess.run(
        cmd,
        cwd=ROOT,
        env=env,
        stdout=subprocess.PIPE,
        stderr=sys.stderr,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=False,
    )
    if result.returncode != 0:
        raise RuntimeError(f"cargo build failed with exit code {result.returncode}")

    so_path: Path | None = None
    for line in result.stdout.splitlines():
        if not line.startswith("{"):
            continue
        try:
            msg = json.loads(line)
        except json.JSONDecodeError:
            continue
        if (
            msg.get("reason") == "compiler-artifact"
            and msg.get("target", {}).get("name") == "wolf_shell"
        ):
            for filename in msg.get("filenames", []):
                if filename.endswith("libwolf_shell.so"):
                    so_path = Path(filename)
    if so_path is None or not so_path.is_file():
        raise RuntimeError("cargo build succeeded but libwolf_shell.so was not emitted")
    return so_path


def find_bundled_node_and_hvigor_js(hvigorw: Path) -> tuple[Path, Path] | None:
    hvigorw_js = hvigorw.with_name("hvigorw.js")
    if not hvigorw_js.is_file():
        return None

    clt_root = hvigorw.parent.parent.parent
    node_dirs: list[Path] = [
        clt_root / "tool/node",
        clt_root / "tool/node/bin",
        clt_root / "tools/node",
        clt_root / "tools/node/bin",
    ]
    if os.environ.get("HVIGOR_HOME"):
        hv_parent = Path(os.environ["HVIGOR_HOME"]).parent
        node_dirs.extend((hv_parent / "tool/node", hv_parent / "tool/node/bin"))
    if os.environ.get("NODE_HOME"):
        nh = Path(os.environ["NODE_HOME"])
        node_dirs.extend((nh, nh / "bin"))

    node_exe = find_tool(node_dirs, ("node",))
    if node_exe is None or (os.name == "nt" and node_exe.suffix.lower() in (".bat", ".cmd")):
        return None
    return node_exe, hvigorw_js


def validate_no_cmd_metacharacters(values: list[str]) -> None:
    for value in values:
        if CMD_META_RE.search(value):
            raise RuntimeError(
                f"Refusing to invoke batch launcher with unsafe cmd.exe metacharacters: {value!r}"
            )


def run_hvigor_unsigned(hvigorw: Path, sdk_root: Path, profile: str = "release") -> Path:
    build_mode = hvigor_build_mode(profile)
    env = os.environ.copy()
    # HarmonyOS CLT expects DEVECO_SDK_HOME pointing at `<clt>/sdk` (parent of `default/openharmony`).
    deveco_sdk = (
        sdk_root.parent.parent
        if sdk_root.name == "openharmony" and sdk_root.parent.name == "default"
        else sdk_root
    )
    env.setdefault("DEVECO_SDK_HOME", str(deveco_sdk))
    if os.environ.get("HVIGOR_HOME"):
        node_dir = Path(os.environ["HVIGOR_HOME"]).parent / "tool/node"
        if node_dir.is_dir():
            env["PATH"] = str(node_dir) + os.pathsep + env.get("PATH", "")

    hvigor_args = [
        "assembleHap",
        "--mode",
        "module",
        "-p",
        "product=default",
        "-p",
        f"buildMode={build_mode}",
        "--no-daemon",
    ]
    direct = find_bundled_node_and_hvigor_js(hvigorw)
    if direct is not None:
        node_exe, hvigorw_js = direct
        if not env.get("JAVA_HOME") or not (Path(env["JAVA_HOME"]) / "bin").is_dir():
            jre_candidates = [hvigorw.parent.parent.parent / "tool/jre/bin"]
            if os.environ.get("HVIGOR_HOME"):
                jre_candidates.append(Path(os.environ["HVIGOR_HOME"]).parent / "tool/jre/bin")
            for jre_bin in jre_candidates:
                if jre_bin.is_dir():
                    env["PATH"] = str(jre_bin) + os.pathsep + env.get("PATH", "")
                    break
        cmd = [str(node_exe), "--", str(hvigorw_js), *hvigor_args]
        print(f"==> Packaging unsigned HAP via {node_exe.name} {hvigorw_js.name}")
    else:
        cmd = [str(hvigorw), *hvigor_args]
        if os.name == "nt" and hvigorw.suffix.lower() in (".bat", ".cmd"):
            validate_no_cmd_metacharacters([*cmd, str(HARMONY_DIR)])
        print(f"==> Packaging unsigned HAP via {hvigorw.name}")

    result = subprocess.run(cmd, cwd=HARMONY_DIR, env=env, shell=False, check=False)
    if result.returncode != 0:
        raise RuntimeError(f"hvigorw assembleHap failed with exit code {result.returncode}")

    candidates = sorted(
        (HARMONY_DIR / "entry/build").glob("**/entry-default-unsigned.hap")
    )
    if not candidates:
        candidates = sorted((HARMONY_DIR / "entry/build").glob("**/*unsigned*.hap"))
    if not candidates:
        raise RuntimeError("hvigorw finished but no unsigned .hap was found under entry/build/")
    return candidates[0]


def read_workspace_version(cargo_toml: Path = ROOT / "Cargo.toml") -> str:
    in_workspace_pkg = False
    for raw_line in cargo_toml.read_text(encoding="utf-8").splitlines():
        line = raw_line.strip()
        if line.startswith("[") and line.endswith("]"):
            in_workspace_pkg = line == "[workspace.package]"
            continue
        if in_workspace_pkg:
            match = re.match(r'^version\s*=\s*"([0-9A-Za-z][0-9A-Za-z._+-]*)"\s*$', line)
            if match:
                return match.group(1)
    raise RuntimeError(f"Could not locate [workspace.package].version in {cargo_toml}")


def publish_to_dist(
    hap_path: Path,
    *,
    is_full: bool,
    version: str | None = None,
    dist_root: Path = ROOT / "work/out/dist/shell-ohos",
) -> tuple[Path, Path, str]:
    ver = version if version is not None else read_workspace_version()
    if not re.fullmatch(r"[0-9A-Za-z][0-9A-Za-z._+-]*", ver):
        raise RuntimeError(f"Invalid package version: {ver!r}")
    suffix = "full-unsigned" if is_full else "unsigned"
    name = f"ImoutoLife-{ver}-shell-ohos-arm64-{suffix}.hap"
    out_dir = dist_root / ver
    out_dir.mkdir(parents=True, exist_ok=True)
    dst = out_dir / name
    shutil.copy2(hap_path, dst)
    digest = sha256_file(dst)
    sums_path = out_dir / "SHA256SUMS.txt"
    with sums_path.open("w", encoding="utf-8", newline="\n") as handle:
        handle.write(f"{digest}  {name}\n")
    return dst, sums_path, digest


def main() -> int:
    parser = argparse.ArgumentParser(description="Build unsigned OHOS HAP")
    parser.add_argument(
        "--profile",
        choices=SUPPORTED_PROFILES,
        default="release",
        help="Rust profile for libwolf_shell.so (debug, release, or release-dist; release-dist maps to hvigor buildMode=release)",
    )
    parser.add_argument("--game-data", default=None, help="Path to game Data directory to bundle under rawfile/wolf_data")
    parser.add_argument("--media-pak", default=None, help="Path to pruned media.pak to embed (default: work/out/android/media.pak when present)")
    parser.add_argument("--no-media-pak", action="store_true", help="Bundle loose media files instead of pruned media.pak")
    parser.add_argument("--keep-extra-fonts", action="store_true", help="Keep secondary bundled Japanese fonts instead of matching Android/iOS (Lolita.ttf only)")
    parser.add_argument("--allow-empty-data", action="store_true", help="Allow building a shell-only HAP when no game data is present")
    parser.add_argument("--keep-staged-rawfile", action="store_true", help="Leave staged rawfile/wolf_data in place after packaging")
    args = parser.parse_args()

    if probe.main() != 0:
        print("ERROR: OHOS preflight probe failed; aborting unsigned HAP build.", file=sys.stderr)
        return 1

    sdk_root = find_sdk_root()
    hvigorw = find_hvigorw()
    _, cargo = probe.rust_tools()
    if sdk_root is None or hvigorw is None or not cargo:
        print("ERROR: Missing OHOS SDK, hvigorw, or cargo after probe.", file=sys.stderr)
        return 1

    data_dir = resolve_game_data_dir(args.game_data, args.allow_empty_data)
    media_pak = (
        resolve_media_pak(args.media_pak, data_dir, no_media_pak=args.no_media_pak)
        if data_dir is not None
        else None
    )
    if args.media_pak is not None and data_dir is None:
        raise RuntimeError("Cannot pass --media-pak when no game data directory is staged.")
    staged = False
    try:
        if data_dir is not None:
            if media_pak is not None:
                print(
                    f"==> Using pruned media.pak: {media_pak} "
                    f"({media_pak.stat().st_size:,} bytes, sha256={sha256_file(media_pak)})"
                )
            else:
                print("WARN: No media.pak selected; staging loose media files.")
            exclude_fonts = media_pak is not None and not args.keep_extra_fonts
            manifest_path = (
                DEFAULT_RELEASE_MANIFEST
                if media_pak is not None and DEFAULT_RELEASE_MANIFEST.is_file() and RELEASE_DATA_TOOL.is_file()
                else None
            )
            if manifest_path is not None:
                print(f"==> Pruning non-media Data via {manifest_path.relative_to(ROOT)} (matches Android/iOS)")
            print(f"==> Staging game data from {data_dir}")
            count, total_bytes, stamp = stage_game_data(
                data_dir,
                media_pak=media_pak,
                exclude_fonts=exclude_fonts,
                manifest_path=manifest_path,
            )
            staged = True
            print(
                f"==> Staged {count} files ({total_bytes / (1024 * 1024):.2f} MiB, stamp={stamp[:12]}) "
                f"-> {RAWFILE_DATA_DIR.relative_to(ROOT)}"
            )

        so_path = build_rust_so(cargo, sdk_root, args.profile)
        dest_so = HARMONY_DIR / "entry/libs/arm64-v8a/libwolf_shell.so"
        dest_so.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(so_path, dest_so)
        print(
            f"==> Staged {dest_so.relative_to(ROOT)} ({dest_so.stat().st_size:,} bytes, "
            f"sha256={sha256_file(dest_so)})"
        )

        hap_path = run_hvigor_unsigned(hvigorw, sdk_root, profile=args.profile)
        if staged:
            import zipfile

            with zipfile.ZipFile(hap_path) as zf:
                names = set(zf.namelist())
                for req in (
                    f"resources/rawfile/wolf_data/{MANIFEST_NAME}",
                    f"resources/rawfile/wolf_data/{STAMP_NAME}",
                ):
                    if req not in names:
                        raise RuntimeError(f"Packaged HAP is missing required rawfile entry: {req}")
                if media_pak is not None:
                    req_pak = "resources/rawfile/wolf_data/media.pak"
                    if req_pak not in names:
                        raise RuntimeError(f"Packaged HAP is missing required rawfile entry: {req_pak}")
                    if zf.getinfo(req_pak).file_size != media_pak.stat().st_size:
                        raise RuntimeError(
                            f"Packaged media.pak size mismatch in HAP: {zf.getinfo(req_pak).file_size} "
                            f"!= {media_pak.stat().st_size}"
                        )
        print(f"==> Unsigned HAP: {hap_path}")
        print(f"==> Size: {hap_path.stat().st_size:,} bytes")
        print(f"==> SHA-256: {sha256_file(hap_path)}")
        dist_hap, sums_path, dist_sha = publish_to_dist(hap_path, is_full=staged)
        print(f"==> Dist HAP: {dist_hap}")
        print(f"==> SHA256SUMS: {sums_path} ({dist_sha})")
    finally:
        if staged and not args.keep_staged_rawfile:
            clear_staged_rawfile()
            print("==> Cleaned temporary rawfile/wolf_data staging directory")

    verify_save_dir_clean()
    print("==> work/Data/Save/System.sav verified unchanged")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
