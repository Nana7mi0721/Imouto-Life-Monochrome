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
RETAIL_SYSTEM_SAV_SHA256 = "aaf62fc54c1df1ee63f3e5338b05ec349476346ec1a42b532c8cba0e3b3d888d"
SAVEDATA_RE = re.compile(r"^savedata.*\.sav$", re.IGNORECASE)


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


def should_include_rel_path(rel_posix: str) -> bool:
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
    return True


def stage_game_data(data_dir: Path, dest_dir: Path = RAWFILE_DATA_DIR) -> tuple[int, int, str]:
    if dest_dir.exists():
        shutil.rmtree(dest_dir)
    dest_dir.mkdir(parents=True, exist_ok=True)

    rel_entries: list[tuple[str, Path]] = []
    for root_str, dirnames, filenames in os.walk(data_dir):
        dirnames.sort()
        filenames.sort()
        current_root = Path(root_str)
        for filename in filenames:
            src = current_root / filename
            if src.is_symlink():
                raise RuntimeError(f"Refusing to stage symlink in game data: {src}")
            rel_posix = src.relative_to(data_dir).as_posix()
            if should_include_rel_path(rel_posix):
                rel_entries.append((rel_posix, src))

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


def run_hvigor_unsigned(hvigorw: Path, sdk_root: Path) -> Path:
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

    cmd = [
        str(hvigorw),
        "assembleHap",
        "--mode",
        "module",
        "-p",
        "product=default",
        "-p",
        "buildMode=debug",
        "--no-daemon",
    ]
    print(f"==> Packaging unsigned HAP via {hvigorw.name}")
    use_shell = os.name == "nt" and hvigorw.suffix.lower() in (".bat", ".cmd")
    result = subprocess.run(cmd, cwd=HARMONY_DIR, env=env, shell=use_shell, check=False)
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


def main() -> int:
    parser = argparse.ArgumentParser(description="Build unsigned OHOS HAP")
    parser.add_argument("--profile", choices=("debug", "release"), default="release")
    parser.add_argument("--game-data", default=None, help="Path to game Data directory to bundle under rawfile/wolf_data")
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
    staged = False
    try:
        if data_dir is not None:
            print(f"==> Staging game data from {data_dir}")
            count, total_bytes, stamp = stage_game_data(data_dir)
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

        hap_path = run_hvigor_unsigned(hvigorw, sdk_root)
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
        print(f"==> Unsigned HAP: {hap_path}")
        print(f"==> Size: {hap_path.stat().st_size:,} bytes")
        print(f"==> SHA-256: {sha256_file(hap_path)}")
    finally:
        if staged and not args.keep_staged_rawfile:
            clear_staged_rawfile()
            print("==> Cleaned temporary rawfile/wolf_data staging directory")

    verify_save_dir_clean()
    print("==> work/Data/Save/System.sav verified unchanged")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
