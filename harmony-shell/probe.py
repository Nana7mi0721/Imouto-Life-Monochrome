"""Offline development checks for the OHOS native host."""

import os
from pathlib import Path
import re
import shutil
import subprocess
import sys


ROOT = Path(__file__).resolve().parents[1]
TARGET = "aarch64-unknown-linux-ohos"
SDK_ENV = ("DEVECO_SDK_HOME", "OHOS_SDK_HOME", "OHOS_HOME", "OHOS_NDK_HOME",
           "OHOS_NATIVE_HOME", "HOS_SDK_HOME", "HARMONYOS_SDK_HOME")
HEADERS = ("napi/native_api.h", "ace/xcomponent/native_interface_xcomponent.h",
           "native_window/external_window.h", "ohaudio/native_audiostreambuilder.h",
           "native_vsync/native_vsync.h", "rawfile/raw_file_manager.h")
DESKTOP = {"rfd", "gilrs", "gilrs-core", "libudev-sys", "alsa", "alsa-sys",
           "x11-dl", "x11rb", "wayland-client", "wayland-sys"}
STACK = {"winit", "wgpu", "wgpu-hal", "raw-window-handle", "cpal"}


def run(*args):
    # Rust diagnostics and Cargo package IDs may include private paths.
    try:
        result = subprocess.run(
            args, cwd=ROOT, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL, timeout=45, check=True,
        )
    except subprocess.CalledProcessError as error:
        print("WARN", args[1], "exit", error.returncode)
        return ""
    except (OSError, subprocess.TimeoutExpired) as error:
        print("WARN", args[1], type(error).__name__)
        return ""
    return result.stdout.decode("utf-8", errors="replace").strip()


def rust_tools():
    if shutil.which("rustup"):
        return run("rustup", "which", "rustc"), run("rustup", "which", "cargo")
    return shutil.which("rustc"), shutil.which("cargo")


def check_rust(rustc, cargo):
    issues = []
    for name, exe in (("rustc", rustc), ("cargo", cargo)):
        match = exe and re.match(name + r" (\d+\.\d+\.\d+)\b", run(exe, "--version"))
        if match:
            print(name, match[1])
        else:
            issues.append(name + " unavailable or version unknown")
    if not rustc or TARGET not in run(rustc, "--print", "target-list").splitlines():
        return issues + ["rustc target unavailable"]
    cfg = run(rustc, "--target", TARGET, "--print", "cfg").splitlines()
    for item in ('target_arch="aarch64"', 'target_os="linux"', 'target_env="ohos"', 'unix'):
        if item in cfg:
            print("cfg", item)
        else:
            issues.append("missing cfg " + item)
    libdir = run(rustc, "--target", TARGET, "--print", "target-libdir")
    if not libdir:
        issues.append("unable to locate target library directory")
    elif any(p.is_file() for p in Path(libdir).glob("libstd-*.rlib")):
        print("rust-std present")
    else:
        issues.append("rust-std missing for " + TARGET)
    return issues


def local_roots():
    home = Path.home()
    studios = [Path(p) for p in (
        "C:/Program Files/Huawei/DevEco Studio", "D:/Program Files/Huawei/DevEco Studio",
        "D:/Program/DevEco Studio", "D:/Program/Huawei/DevEco Studio", "E:/Program/DevEco Studio",
        "/Applications/DevEco-Studio.app/Contents", "/opt/devecostudio",
    ) if Path(p).is_absolute()]
    studios.append(home / "AppData/Local/Programs/Huawei/DevEco Studio")
    if os.environ.get("DEVECO_HOME"):
        studios.append(Path(os.environ["DEVECO_HOME"]))
    sdks = [Path(os.environ[k]) for k in SDK_ENV if os.environ.get(k)]
    sdks.extend(home / p for p in ("AppData/Local/Huawei/Sdk", "AppData/Local/OpenHarmony/Sdk",
                                   "OpenHarmony/Sdk", "Library/OpenHarmony/Sdk"))
    sdks.extend(p / "sdk" for p in studios)
    return studios, sdks


def local_tool(directory, name):
    # On Windows shutil.which can implicitly prepend the current directory.
    suffixes = (".exe", ".cmd", ".bat") if os.name == "nt" else ("",)
    for suffix in suffixes:
        path = directory / (name + suffix)
        if path.is_file() and os.access(path, os.X_OK):
            return True
    return False


def has_tool(dirs, names):
    paths = [Path(p) for p in os.get_exec_path() if p and Path(p).is_absolute()]
    return any(local_tool(directory, name) for directory in [*dirs, *paths] for name in names)


def check_sdk():
    studios, sdks = local_roots()
    ide = has_tool([p / "bin" for p in studios] + [p / "MacOS" for p in studios],
                   ("devecostudio64", "devecostudio", "devecostudio.sh"))
    bins = [p / "tools/hvigor/bin" for p in studios]
    if os.environ.get("HVIGOR_HOME"):
        bins.append(Path(os.environ["HVIGOR_HOME"]) / "bin")
    hvigor = has_tool(bins, ("hvigor", "hvigorw"))
    roots = set()
    for sdk in sdks:
        if not sdk.is_dir():
            continue
        if sdk.name == "native":
            sdk = sdk.parent
        roots.update((sdk, sdk / "openharmony", sdk / "default/openharmony"))
        roots.update(p for p in sdk.glob("[0-9]*") if p.name.isdecimal())
    hdc = has_tool([p / "toolchains" for p in roots], ("hdc",))
    print("DevEco Studio launcher", "found" if ide else "not found")
    print("hdc", "found" if hdc else "not found")
    print("hvigor/hvigorw launcher", "found" if hvigor else "not found")
    issues = []
    # Only combine headers, toolchain and ArkTS from the same SDK installation.
    for root in roots:
        native = root / "native"
        usr = native / "sysroot/usr"
        if ((root / "ets").is_dir() and local_tool(native / "llvm/bin", "clang")
                and (usr / "lib/aarch64-linux-ohos").is_dir()
                and all((usr / "include" / header).is_file() for header in HEADERS)):
            print("OHOS SDK markers found (ArkTS, clang, arm64 sysroot, native headers)")
            break
    else:
        issues.append("OHOS SDK missing or incomplete (ArkTS, clang, arm64 sysroot, native headers)")
    if not hvigor:
        issues.append("hvigor/hvigorw launcher unavailable")
    return issues


def only_pulled_by_wgpu_hal(cargo, crate):
    """Return True iff every direct dependent of `crate` in the OHOS graph is `wgpu-hal`."""
    inv = cargo and run(
        cargo, "tree", "--offline", "--frozen", "--target", TARGET,
        "-p", "wolf-shell", "--edges", "normal", "-i", crate, "--color", "never",
    )
    if not inv:
        return False
    lines = inv.splitlines()
    if not lines or not lines[0].startswith(crate + " "):
        return False
    parents = set()
    for line in lines[1:]:
        if line.startswith(("├── ", "└── ")):
            match = re.match(r"^[├└]── ([a-zA-Z0-9_-]+) v", line)
            if match:
                parents.add(match[1])
    return parents == {"wgpu-hal"}


def check_tree(cargo):
    tree = cargo and run(cargo, "tree", "--offline", "--frozen", "--target", TARGET,
                         "-p", "wolf-shell", "--edges", "normal", "--prefix", "none",
                         "--color", "never")
    if not tree:
        return ["offline cargo tree unavailable or incomplete (check lockfile and local cache)"]
    packages = set()
    for index, line in enumerate(tree.splitlines()):
        match = re.match(r"^([a-zA-Z0-9_-]+) v(\d+\.\d+\.\d+)(?:[-+][\w.+-]+)?(?:\s|$)", line)
        if not match or (index == 0 and match[1] != "wolf-shell"):
            return ["unexpected offline cargo tree output"]
        packages.add(match.groups())
    if len(packages) < 2:
        return ["incomplete offline cargo tree"]
    issues = []
    for name, version in sorted(packages):
        if name in DESKTOP or name in STACK:
            print("dependency", name, version)
        if name == "wayland-sys" and only_pulled_by_wgpu_hal(cargo, name):
            print("note wayland-sys", version,
                  "pulled solely by wgpu-hal (cfg(unix) gles dlopen-only, matches Android)")
            continue
        if name in DESKTOP:
            issues.append("desktop dependency " + name)
        if name == "winit":
            issues.append("winit 0.30.13 lacks an OHOS event loop" if version == "0.30.13"
                          else "review new winit version for OHOS support")
        if name == "cpal":
            issues.append("cpal 0.18.2 lacks an OHAudio host" if version == "0.18.2"
                          else "review new cpal version for OHOS support")
    if not issues:
        has_wgpu_hal = any(name == "wgpu-hal" for name, _ in packages)
        suffix = "; wgpu-hal present for Phase 2 GLES host" if has_wgpu_hal else ""
        print("dependency check passed (no desktop/winit/cpal crates" + suffix + ")")
    return issues


def main():
    os.environ.update(RUSTUP_AUTO_INSTALL="0", CARGO_NET_OFFLINE="true",
                      WOLF_DATA_ROOT=str(ROOT / "work/out/no-data-for-tests"),
                      WOLF_GAME_DIR=str(ROOT / "work/out/no-such-game"))
    print("OHOS development probe", TARGET)
    rustc, cargo = rust_tools()
    if rustc:
        os.environ["RUSTC"] = rustc
    issues = check_rust(rustc, cargo) + check_sdk() + check_tree(cargo)
    for issue in issues:
        print("BLOCKED", issue)
    print("RESULT", "blocked" if issues else "checks passed", "(no build, HAP or device test)")
    return int(bool(issues))


if __name__ == "__main__":
    if len(sys.argv) != 1:
        print("Use tools/build-shell-ohos.sh for command-line options.", file=sys.stderr)
        raise SystemExit(2)
    raise SystemExit(main())
