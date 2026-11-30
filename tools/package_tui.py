#!/usr/bin/env python3
"""Interactive TUI and command-line front-end for the release packagers.

The repository already has one shell script per release channel.  This tool
does not duplicate their staging logic; it adds a small, dependency-free
control surface:

* a numbered menu for double-click / terminal use;
* a non-interactive ``--profile`` entry point for CI and scripts;
* one log file per executed profile under ``work/out/package-logs/``;
* a post-build ``--verify`` pass over the expected artifacts and checksums.

It deliberately never stores passwords or signing secrets and never launches a
game window.  Windows executables are only opened for a PE/ZIP magic check.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import re
import shlex
import shutil
import subprocess
import sys
import time
from dataclasses import dataclass, replace
from importlib import metadata
from pathlib import Path
from typing import Iterable, Sequence


if sys.version_info < (3, 9):
    print("error: Python 3.9 or newer is required for tools/package_tui.py")
    raise SystemExit(2)


REPO_ROOT = Path(__file__).resolve().parent.parent
WORK_OUT = REPO_ROOT / "work" / "out"
LOG_DIR = WORK_OUT / "package-logs"
CONFIG_PATH = WORK_OUT / "package_tui_config.json"
DEFAULT_DATA_ROOT = "work/Data"
MB = 1024.0 * 1024.0
CHECKSUM_RE = re.compile(r"^([0-9a-fA-F]{64}) (?: |\*)(.+)$")


def _reconfigure_stdout() -> None:
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(
                encoding="utf-8", errors="replace", line_buffering=True
            )
        except (AttributeError, ValueError):
            pass


_reconfigure_stdout()


def pillow_version() -> str:
    try:
        return metadata.version("Pillow")
    except metadata.PackageNotFoundError:
        return ""


@dataclass(frozen=True)
class Profile:
    """One release channel implemented by an existing shell script."""

    name: str
    title: str
    summary: str
    script: str
    needs_data: bool = False
    macos_only: bool = False
    native_dry_run: bool = False


PROFILES: dict[str, Profile] = {
    "cli": Profile(
        "cli",
        "诊断 CLI 包",
        "wolf-cli.exe + README + Play-ImoutoLife.cmd，不含游戏数据",
        "tools/package.sh",
    ),
    "playable": Profile(
        "playable",
        "Windows 可双击完整包",
        "GUI 启动器 + 引擎 + 完整 Data，可 zip",
        "tools/package-playable.sh",
        needs_data=True,
        native_dry_run=True,
    ),
    "godot": Profile(
        "godot",
        "Godot Windows 标准版·精确差分/剪枝 + WOLFDLT1 + zstd 9",
        "标准版·精确差分/剪枝 + WOLFDLT1 + zstd 9：Godot release 导出 + GDExtension",
        "tools/package-godot.sh --delta",
        needs_data=True,
        native_dry_run=True,
    ),
    "godot-slim": Profile(
        "godot-slim",
        "Godot Windows 精简包",
        "同标准包，媒体在打包前转为 WebP",
        "tools/package-godot.sh --slim",
        needs_data=True,
        native_dry_run=True,
    ),
    "android": Profile(
        "android",
        "Android arm64 标准版·精确差分/剪枝 + WOLFDLT1 + zstd 9",
        "标准版·精确差分/剪枝 + WOLFDLT1 + zstd 9：Godot Android 导出，"
        "默认 debug 签名并隔离到 android-debug",
        "tools/package-android.sh --delta",
        needs_data=True,
        native_dry_run=True,
    ),
    "android-slim": Profile(
        "android-slim",
        "Android arm64 精简 APK",
        "同标准 APK，媒体使用 WebP 精简源；debug 产物隔离到 android-slim-debug",
        "tools/package-android.sh --slim",
        needs_data=True,
        native_dry_run=True,
    ),
    "ios": Profile(
        "ios",
        "iOS unsigned 引擎壳",
        "仅 macOS/Xcode；生成 engine-only IPA，随后用 ios-inject 注入 Data",
        "tools/package-ios.sh --unsigned",
        macos_only=True,
    ),
    "ios-inject": Profile(
        "ios-inject",
        "向 iOS IPA 注入 Data",
        "在 Windows/macOS 上把解包 Data 写入 engine-only IPA",
        "tools/inject-ios-data.sh",
        needs_data=True,
    ),
}

MACROS: dict[str, tuple[str, ...]] = {
    "windows-all": ("playable", "godot", "godot-slim"),
    "all": (
        "cli",
        "playable",
        "godot",
        "godot-slim",
        "android",
        "android-slim",
    ),
}

ALL_PROFILE_CHOICES = tuple(PROFILES) + tuple(MACROS) + ("verify",)


@dataclass
class Options:
    version: str
    data_root: str = DEFAULT_DATA_ROOT
    skip_build: bool = False
    force: bool = False
    dry_run: bool = False
    yes: bool = False
    verify: bool = False
    ios_ipa: str = ""
    ios_out: str = ""
    ios_font: str = ""
    no_clean_text: bool = False


@dataclass
class Command:
    profile: str
    label: str
    argv: list[str]
    native_dry_run: bool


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


def workspace_version() -> str:
    cargo = REPO_ROOT / "Cargo.toml"
    try:
        text = cargo.read_text(encoding="utf-8")
    except OSError as error:
        raise SystemExit(f"error: cannot read {cargo}: {error}") from error
    in_workspace_package = False
    for raw_line in text.splitlines():
        line = raw_line.strip()
        if line.startswith("["):
            in_workspace_package = line == "[workspace.package]"
            continue
        if not in_workspace_package or not line.startswith("version"):
            continue
        match = re.fullmatch(r'version\s*=\s*"([^"]+)"', line)
        if match:
            return match.group(1)
    raise SystemExit(f"error: [workspace.package].version is missing from {cargo}")


def load_config() -> dict[str, object]:
    try:
        raw = json.loads(CONFIG_PATH.read_text(encoding="utf-8"))
    except (OSError, ValueError, TypeError):
        return {}
    return raw if isinstance(raw, dict) else {}


def save_config(opts: Options) -> None:
    payload = {
        "version": opts.version,
        "data_root": opts.data_root,
        "skip_build": opts.skip_build,
    }
    try:
        CONFIG_PATH.parent.mkdir(parents=True, exist_ok=True)
        CONFIG_PATH.write_text(
            json.dumps(payload, ensure_ascii=False, indent=2) + "\n",
            encoding="utf-8",
        )
    except OSError:
        pass


def find_bash() -> str | None:
    env_bash = os.environ.get("BASH", "")
    candidates: list[str] = []
    if env_bash:
        candidates.append(env_bash)
    if platform.system() == "Windows":
        candidates.extend(
            [
                r"C:\Program Files\Git\bin\bash.exe",
                r"C:\Program Files\Git\usr\bin\bash.exe",
                r"C:\Program Files (x86)\Git\bin\bash.exe",
                str(Path.home() / "AppData/Local/Programs/Git/bin/bash.exe"),
            ]
        )
    for candidate in candidates:
        if candidate and Path(candidate).is_file():
            return candidate
    found = shutil.which("bash")
    if found:
        return found
    if platform.system() != "Windows":
        for candidate in ("/bin/bash", "/usr/bin/bash"):
            if Path(candidate).is_file():
                return candidate
    return None


def to_posix_path(value: str | Path) -> str:
    """Convert a Windows path to the Git-Bash spelling when needed.

    Git Bash invoked with a Windows ``cwd`` reports ``pwd`` as ``E:/...``.
    The shell helpers then mistake that for a relative path and prepend the
    repository root.  Passing an absolute POSIX script path and POSIX path
    arguments keeps their ``abs_path`` helper on the happy path.
    """

    text = str(value)
    if platform.system() != "Windows":
        return text
    match = re.match(r"^([A-Za-z]):([\\/])(.*)$", text)
    if match:
        drive, _, rest = match.groups()
        rest = rest.replace("\\", "/")
        return f"/{drive.lower()}/{rest}" if rest else f"/{drive.lower()}/"
    return text.replace("\\", "/")


def shell_path(value: str | Path) -> str:
    """Keep relative paths relative; normalise absolute ones for bash."""

    path = Path(value)
    if path.is_absolute():
        return to_posix_path(path)
    return str(value).replace("\\", "/")


def find_custom_template(kind: str) -> Path | None:
    roots = sorted(
        (REPO_ROOT / "work/out/godot-template/out").glob("*-aggressive"),
        reverse=True,
    )
    relative = {
        "windows": Path("windows/godot_windows_template_release_x86_64.exe"),
        "android": Path("android/android_release.apk"),
        "ios": Path("ios/ios.zip"),
    }[kind]
    for root in roots:
        candidate = root / relative
        if candidate.is_file():
            return candidate
    return None


def find_delta_source(version: str) -> Path | None:
    candidate = REPO_ROOT / "work/out/delta" / version / "media-src"
    return candidate if candidate.is_dir() else None


def find_godot() -> str | None:
    env_godot = os.environ.get("GODOT_BIN", "")
    if env_godot and Path(env_godot).is_file():
        return env_godot
    found = shutil.which("godot") or shutil.which("Godot")
    if found:
        return found
    guesses = [
        REPO_ROOT.parent
        / "Godot_v4.7.2-stable"
        / "Godot_v4.7.2-stable_win64.exe",
        REPO_ROOT.parent.parent
        / "tools"
        / "Godot_v4.7.2-stable"
        / "Godot_v4.7.2-stable_win64.exe",
    ]
    for guess in guesses:
        if guess.is_file():
            return str(guess)
    for parent in (REPO_ROOT.parent, Path.home() / "Downloads"):
        try:
            for candidate in parent.glob("Godot_v4.*"):
                for exe in candidate.glob("Godot*_win64.exe"):
                    return str(exe)
        except OSError:
            continue
    return None


def user_path(raw: str | Path) -> Path:
    path = Path(raw)
    return path if path.is_absolute() else (REPO_ROOT / path)


def resolve_data_root(raw: str) -> Path:
    return user_path(raw)


def packaged_data_root(version: str) -> Path | None:
    for channel in ("godot", "godot-slim"):
        data = REPO_ROOT / "work/out/dist" / channel / version / "Data"
        if (data / "BasicData").is_dir() and (data / "media.pak").is_file():
            return data
    return None


def data_root_ok(raw: str) -> bool:
    return (resolve_data_root(raw) / "BasicData").is_dir()


def rel(path: Path) -> str:
    try:
        return str(path.relative_to(REPO_ROOT))
    except ValueError:
        return str(path)


def format_command(argv: Sequence[str]) -> str:
    if platform.system() == "Windows":
        return subprocess.list2cmdline(list(argv))
    return shlex.join(argv)


def print_environment(opts: Options) -> None:
    bash = find_bash()
    godot = find_godot()
    data = resolve_data_root(opts.data_root)
    print(f"仓库      : {REPO_ROOT}")
    print(f"版本      : {opts.version}")
    print(f"主机      : {platform.system()} {platform.machine()}")
    print(f"Python    : {platform.python_version()} ({sys.executable})")
    pillow = pillow_version()
    print(f"Pillow    : {pillow or '未安装（Godot/Android 媒体打包必需）'}")
    print(f"Bash      : {bash or '未找到（Windows 需 Git Bash）'}")
    print(f"Godot     : {godot or '未找到（Godot/Android 打包需要）'}")
    print(
        f"数据根    : {data} "
        f"[{'OK' if (data / 'BasicData').is_dir() else '缺失 BasicData'}]"
    )
    print(f"日志目录  : {rel(LOG_DIR)}")


def print_profile_table() -> None:
    print("可用的打包 profile：")
    print()
    for profile in PROFILES.values():
        flags = []
        if profile.needs_data:
            flags.append("需要 Data")
        if profile.macos_only:
            flags.append("仅 macOS")
        suffix = f" [{', '.join(flags)}]" if flags else ""
        print(f"  {profile.name:<13} {profile.title}{suffix}")
        print(f"  {'':<13} {profile.summary}")
        print(f"  {'':<13} 脚本: {profile.script}")
        print()
    print("宏与检查：")
    print("  windows-all   playable + godot + godot-slim")
    on_macos = platform.system() == "Darwin"
    all_items = "cli + Windows 全套 + Android 标准/精简"
    if on_macos:
        all_items += " + iOS 引擎壳"
    print(f"  all           {all_items}")
    print("  verify        检查已存在产物的结构、大小与 SHA-256")


def profile_available(profile: Profile) -> tuple[bool, str]:
    if profile.macos_only and platform.system() != "Darwin":
        return False, "该 profile 需要 macOS + Xcode"
    return True, ""


def expand_profile(name: str) -> list[str]:
    if name in MACROS:
        items = list(MACROS[name])
        if name == "all" and platform.system() == "Darwin":
            items.append("ios")
        return items
    if name == "verify":
        return []
    return [name]


def append_option(args: list[str], flag: str, value: str | None = None) -> None:
    args.append(flag)
    if value is not None:
        args.append(value)


def expected_ios_output(opts: Options) -> Path:
    if opts.ios_out:
        return user_path(opts.ios_out)
    if not opts.ios_ipa:
        return REPO_ROOT / "work/out/dist/ios/ios-inject-output.ipa"
    path = user_path(opts.ios_ipa)
    return path.with_name(path.stem + "-full.ipa")


def build_commands(profile_name: str, opts: Options, bash: str) -> list[Command] | None:
    profile = PROFILES[profile_name]
    version = opts.version
    data_root = shell_path(opts.data_root)
    script = {
        "cli": "tools/package.sh",
        "playable": "tools/package-playable.sh",
        "godot": "tools/package-godot.sh",
        "godot-slim": "tools/package-godot.sh",
        "android": "tools/package-android.sh",
        "android-slim": "tools/package-android.sh",
        "ios": "tools/package-ios.sh",
        "ios-inject": "tools/inject-ios-data.sh",
    }[profile_name]
    script_path = to_posix_path(REPO_ROOT / script)
    commands: list[Command] = []

    def common(include_data: bool = True) -> list[str]:
        args: list[str] = []
        if profile_name != "ios-inject":
            append_option(args, "--version", version)
        if include_data and profile.needs_data:
            append_option(args, "--data-root", data_root)
        if opts.skip_build and profile_name in {
            "cli",
            "playable",
            "godot",
            "godot-slim",
            "android",
            "android-slim",
            "ios",
        }:
            args.append("--skip-build")
        if opts.force and profile_name in {
            "playable",
            "godot",
            "godot-slim",
            "android",
            "android-slim",
            "ios",
            "ios-inject",
        }:
            args.append("--force")
        return args

    if profile_name == "cli":
        args = [bash, script_path, "--version", version]
        if opts.skip_build:
            args.append("--skip-build")
        if opts.verify:
            args.extend(["--verify", "--data-root", data_root])
        commands.append(
            Command(
                "cli",
                "诊断 CLI 包",
                args,
                native_dry_run=False,
            )
        )
    elif profile_name == "playable":
        args = [bash, script_path, *common()]
        if opts.dry_run:
            args.append("--dry-run")
        commands.append(
            Command(
                "playable",
                "Windows 可双击完整包",
                args,
                native_dry_run=profile.native_dry_run,
            )
        )
    elif profile_name in ("godot", "godot-slim"):
        args = [bash, script_path, *common()]
        if profile_name == "godot-slim":
            args.append("--slim")
        else:
            args.append("--delta")
            delta_source = find_delta_source(version)
            if delta_source is not None:
                args.extend(["--delta-src", shell_path(delta_source)])
        template = find_custom_template("windows")
        if template is not None:
            args.extend(["--template", shell_path(template)])
        if opts.no_clean_text:
            args.append("--no-clean-text")
        if opts.dry_run:
            args.append("--dry-run")
        commands.append(
            Command(profile_name, profile.title, args, native_dry_run=profile.native_dry_run)
        )
    elif profile_name in ("android", "android-slim"):
        args = [bash, script_path, *common()]
        if profile_name == "android-slim":
            args.append("--slim")
            debug_out = f"work/out/dist/android-slim-debug/{version}"
        else:
            args.append("--delta")
            delta_source = find_delta_source(version)
            if delta_source is not None:
                args.extend(["--delta-src", shell_path(delta_source)])
            debug_out = f"work/out/dist/android-debug/{version}"
        template = find_custom_template("android")
        if template is not None:
            args.extend(["--template", shell_path(template)])
        if opts.no_clean_text:
            args.append("--no-clean-text")
        args.extend(["--debug", "--out-dir", debug_out])
        if opts.dry_run:
            args.append("--dry-run")
        commands.append(
            Command(profile_name, profile.title, args, native_dry_run=profile.native_dry_run)
        )
    elif profile_name == "ios":
        args = [bash, script_path, "--unsigned", *common()]
        template = find_custom_template("ios")
        if template is not None:
            args.extend(["--template", shell_path(template)])
        if opts.no_clean_text:
            args.append("--no-clean-text")
        commands.append(Command("ios", profile.title, args, native_dry_run=False))
    elif profile_name == "ios-inject":
        if not opts.ios_ipa:
            return None
        output = expected_ios_output(opts)
        args = [
            bash,
            script_path,
            shell_path(opts.ios_ipa),
            data_root,
            "--out",
            shell_path(output),
        ]
        if opts.ios_font:
            args.extend(["--font", shell_path(opts.ios_font)])
        if opts.no_clean_text:
            args.append("--no-clean-text")
        if opts.force:
            args.append("--force")
        commands.append(Command("ios-inject", profile.title, args, native_dry_run=False))
    return commands


def print_plan(commands: Sequence[Command]) -> None:
    print("将要执行：")
    for command in commands:
        print(f"  [{command.profile}] {command.label}")
        print(f"    $ {format_command(command.argv)}")


def preflight(
    profile_names: Sequence[str], opts: Options, for_dry_run: bool
) -> tuple[list[str], list[str]]:
    errors: list[str] = []
    warnings: list[str] = []
    bash = find_bash()
    if not bash:
        errors.append("未找到 bash。Windows 请安装 Git for Windows 并把 Git Bash 加入 PATH。")
    else:
        print(f"Bash: {bash}")

    profiles = [PROFILES[name] for name in profile_names if name in PROFILES]
    needs_data = any(profile.needs_data for profile in profiles)
    if needs_data:
        data = resolve_data_root(opts.data_root)
        if not (data / "BasicData").is_dir():
            errors.append(f"数据根缺少 BasicData: {data}")
        else:
            print(f"数据根: {data} [OK]")
        if not opts.no_clean_text:
            text_map = REPO_ROOT / "tools/package/text_cleanup_map.toml"
            if not text_map.is_file():
                errors.append(f"显示文本清洗映射缺失: {text_map}")
            else:
                print(f"Text cleanup: {text_map.name} [OK]")

    if any(profile.name in {"godot", "godot-slim", "android", "android-slim"} for profile in profiles):
        godot = find_godot()
        if godot:
            print(f"Godot: {godot}")
        elif for_dry_run:
            warnings.append("未找到 Godot；实际导出前请设置 GODOT_BIN 或加入 PATH。")
        else:
            errors.append("未找到 Godot；请设置 GODOT_BIN 或加入 PATH。")
        if not pillow_version():
            errors.append(
                "Pillow 未安装；Godot/Android 媒体打包需要 Pillow。"
                f' 请运行: "{sys.executable}" -m pip install Pillow'
            )

    if "ios" in profile_names and platform.system() != "Darwin":
        message = "iOS 引擎壳只能在 macOS 上构建；Windows 请用 ios-inject。"
        if for_dry_run:
            warnings.append(message)
        else:
            errors.append(message)

    if "ios-inject" in profile_names:
        if not opts.ios_ipa:
            errors.append("ios-inject 需要 --ios-ipa 指定 engine-only IPA。")
        elif not user_path(opts.ios_ipa).is_file():
            errors.append(f"iOS 输入 IPA 不存在: {opts.ios_ipa}")
        data = resolve_data_root(opts.data_root)
        if not (data / "media.pak").is_file():
            errors.append(
                "ios-inject 需要已打包的 Data/media.pak；请先构建 godot/android "
                "标准包，或用 --data-root 指定对应 Data。"
            )
        if not (data / "Save/System.sav").is_file():
            errors.append(f"ios-inject 的 Data 缺少 Save/System.sav: {data}")
        output = expected_ios_output(opts)
        if output.exists() and not opts.force:
            errors.append(f"iOS 输出已存在且未加 --force: {output}")

    if opts.skip_build:
        if "cli" in profile_names and not (REPO_ROOT / "target/release/wolf-cli.exe").is_file():
            errors.append("--skip-build 但 target/release/wolf-cli.exe 不存在。")
        if "playable" in profile_names:
            for binary in ("wolf-cli.exe", "imouto-life.exe"):
                if not (REPO_ROOT / "target/release" / binary).is_file():
                    errors.append(f"--skip-build 但 target/release/{binary} 不存在。")
        if any(name in profile_names for name in ("godot", "godot-slim")):
            if not (REPO_ROOT / "godot/bin/wolf_gdext.dll").is_file():
                errors.append("--skip-build 但 godot/bin/wolf_gdext.dll 不存在。")
        if any(name in profile_names for name in ("android", "android-slim")):
            if not (REPO_ROOT / "godot/bin/android/arm64-v8a/libwolf_gdext.so").is_file():
                errors.append(
                    "--skip-build 但 godot/bin/android/arm64-v8a/libwolf_gdext.so 不存在。"
                )
        if "ios" in profile_names:
            if not (REPO_ROOT / "godot/bin/ios/libwolf_gdext.a").is_file():
                errors.append("--skip-build 但 godot/bin/ios/libwolf_gdext.a 不存在。")

    if "playable" in profile_names or any(
        name in profile_names for name in ("godot", "godot-slim")
    ):
        if not (REPO_ROOT / "work/out/retail_saves/System.sav").is_file() and not (
            resolve_data_root(opts.data_root) / "Save/System.sav"
        ).is_file():
            warnings.append("未找到干净 System.sav；打包脚本会失败或回退到本地模板。")

    for message in warnings:
        print(f"WARN: {message}")
    for message in errors:
        print(f"ERROR: {message}")
    return errors, warnings


def run_command(command: Command, session: str) -> int:
    LOG_DIR.mkdir(parents=True, exist_ok=True)
    log_path = LOG_DIR / f"{session}-{command.profile}.log"
    print()
    print(f"==> [{command.profile}] {command.label}")
    print(f"    $ {format_command(command.argv)}")
    print(f"    日志: {rel(log_path)}")
    env = os.environ.copy()
    env.setdefault("PYTHONUTF8", "1")
    python_bin = to_posix_path(sys.executable)
    env["PYTHON_BIN"] = python_bin
    env["PYTHON"] = python_bin
    env.setdefault("PYTHONIOENCODING", "utf-8")
    godot = find_godot()
    if godot:
        env.setdefault("GODOT_BIN", godot)
    process: subprocess.Popen[str] | None = None
    try:
        with log_path.open("w", encoding="utf-8", errors="replace") as log:
            log.write(f"$ {format_command(command.argv)}\n")
            log.flush()
            process = subprocess.Popen(
                command.argv,
                cwd=str(REPO_ROOT),
                env=env,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                text=True,
                encoding="utf-8",
                errors="replace",
                bufsize=1,
            )
            assert process.stdout is not None
            for line in process.stdout:
                print(line, end="")
                log.write(line)
            code = process.wait()
    except FileNotFoundError as exc:
        print(f"ERROR: {exc}")
        return 127
    except KeyboardInterrupt:
        if process is not None and process.poll() is None:
            process.terminate()
        print("\n已中断。")
        return 130
    if code == 0:
        print(f"==> [{command.profile}] 完成")
    else:
        print(f"==> [{command.profile}] 失败，退出码 {code}")
        print(f"    日志: {rel(log_path)}")
    return code


def run_profile(name: str, opts: Options) -> int:
    profile_names = expand_profile(name)
    if name == "verify":
        return run_verify_all(opts)
    if not profile_names:
        print(f"unknown profile: {name}")
        return 2
    for profile_name in profile_names:
        available, reason = profile_available(PROFILES[profile_name])
        if not available and not opts.dry_run:
            print(f"ERROR: {reason}")
            return 2
    if "ios-inject" in profile_names and not (
        resolve_data_root(opts.data_root) / "media.pak"
    ).is_file():
        packaged = packaged_data_root(opts.version)
        if packaged is not None:
            opts.data_root = str(packaged)
    bash = find_bash()
    if bash is None:
        print("ERROR: 未找到 bash。")
        return 2

    commands: list[Command] = []
    for profile_name in profile_names:
        built = build_commands(profile_name, opts, bash)
        if built is None:
            return 2
        commands.extend(built)
    if not commands:
        return 2

    print_environment(opts)
    print_plan(commands)
    errors, _ = preflight(profile_names, opts, for_dry_run=opts.dry_run)
    if errors and not opts.dry_run:
        print()
        print("预检失败，未执行打包。")
        return 2

    if opts.dry_run:
        if name == "all":
            print()
            print("all 为计划模式：已列出全部命令；如需逐步预检，请单独运行各 profile。")
            return 0
        ran = False
        for command in commands:
            if command.native_dry_run:
                code = run_command(command, time.strftime("%Y%m%d-%H%M%S"))
                if code != 0:
                    return code
                ran = True
            else:
                print()
                print(f"[{command.profile}] 该脚本没有 --dry-run；实际执行时会运行上一条命令。")
        if not ran:
            print()
            print("dry-run 完成：未执行构建或复制。")
        return 0

    if not opts.yes:
        if not sys.stdin.isatty():
            print()
            print("非交互环境执行打包需要显式 --yes。")
            return 2
        try:
            answer = input("确认执行以上命令？[y/N]: ").strip().lower()
        except EOFError:
            print()
            print("没有收到确认输入；非交互执行请加 --yes。")
            return 2
        if answer not in ("y", "yes"):
            print("已取消。")
            return 0

    save_config(opts)
    session = time.strftime("%Y%m%d-%H%M%S")
    for command in commands:
        code = run_command(command, session)
        if code != 0:
            return code
    if opts.verify:
        failures = verify_many(profile_names, opts, strict=True)
        if failures:
            return 1
    return 0


def archive_specs(profile_name: str, version: str) -> list[Artifact]:
    dist = REPO_ROOT / "work/out/dist"
    specs: list[Artifact] = []
    if profile_name == "cli":
        base = dist / version
        specs.extend(
            [
                Artifact(base / "wolf-cli.exe", "pe"),
                Artifact(base / "README.txt", "text"),
                Artifact(base / "Play-ImoutoLife.cmd", "text"),
                Artifact(base / "checksums.txt", "checksums"),
            ]
        )
    elif profile_name == "playable":
        base = dist / f"{version}-playable"
        specs.extend(
            [
                Artifact(base / "Imouto Life.exe", "pe"),
                Artifact(base / "runtime/wolf-cli.exe", "pe"),
                Artifact(base / "README.txt", "text"),
                Artifact(base / "checksums.txt", "checksums"),
                Artifact(
                    dist / f"Imouto Life-{version}-playable.zip",
                    "zip",
                    required=False,
                ),
            ]
        )
    elif profile_name in ("godot", "godot-slim"):
        folder = "godot" if profile_name == "godot" else "godot-slim"
        base = dist / folder / version
        stem = f"ImoutoLife-{version}-windows-amd64"
        suffix = "" if profile_name == "godot" else "-slim"
        specs.extend(
            [
                Artifact(base / "Imouto Life.exe", "pe"),
                Artifact(base / "bin/wolf_gdext.dll", "pe"),
                Artifact(base / "Data/media.pak", "any"),
                Artifact(base / "README.txt", "text"),
                Artifact(base / "checksums.txt", "checksums"),
                Artifact(dist / "godot" / "SHA256SUMS.txt", "checksums"),
                Artifact(dist / "godot" / f"{stem}{suffix}.zip", "zip", required=False),
                Artifact(
                    dist / "godot" / f"{stem}-setup{suffix}.exe",
                    "pe",
                    required=False,
                ),
            ]
        )
    elif profile_name in ("android", "android-slim"):
        suffix = "" if profile_name == "android" else "-slim"
        folders = (
            ["android-debug", "android"]
            if profile_name == "android"
            else ["android-slim-debug", "android-slim"]
        )
        apk_name = f"ImoutoLife-{version}-android-arm64{suffix}.apk"
        present = [
            folder
            for folder in folders
            if (dist / folder / version / apk_name).is_file()
        ]
        for folder in present or [folders[1]]:
            base = dist / folder / version
            specs.extend(
                [
                    Artifact(base / apk_name, "zip"),
                    Artifact(base / "checksums.txt", "checksums"),
                    Artifact(base / "SHA256SUMS.txt", "checksums"),
                ]
            )
    elif profile_name == "ios":
        base = dist / "ios" / version
        specs.extend(
            [
                Artifact(
                    base / f"ImoutoLife-{version}-ios-arm64-unsigned.ipa",
                    "zip",
                ),
                Artifact(base / "SHA256SUMS.txt", "checksums"),
            ]
        )
    return specs


def specs_for_profiles(
    profile_names: Iterable[str], opts: Options, ios_output: Path | None = None
) -> list[Artifact]:
    specs: list[Artifact] = []
    for name in profile_names:
        if name == "ios-inject":
            specs.append(Artifact(ios_output or expected_ios_output(opts), "zip"))
        else:
            specs.extend(archive_specs(name, opts.version))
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
    elif kind in ("zip", "apk", "ipa"):
        if not head.startswith(b"PK"):
            return False, "不是 ZIP 容器（缺少 PK 头）"
    return True, ""


def hash_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def verify_checksums(path: Path, summary: CheckSummary) -> bool:
    base = path.parent.resolve()
    ok = True
    try:
        lines = path.read_text(encoding="utf-8-sig", errors="replace").splitlines()
    except OSError as exc:
        print(f"  FAIL {rel(path)}: 无法读取校验和文件: {exc}")
        summary.failed += 1
        return False
    entries = 0
    for line_no, line in enumerate(lines, 1):
        line = line.rstrip()
        if not line or line.lstrip().startswith("#"):
            continue
        match = CHECKSUM_RE.match(line)
        if not match:
            print(f"  FAIL {rel(path)}:{line_no}: 无法解析校验和行")
            summary.failed += 1
            ok = False
            continue
        expected, name = match.groups()
        name = name.strip()
        if not name or Path(name).is_absolute() or ".." in Path(name).parts:
            print(f"  FAIL {rel(path)}:{line_no}: 非法路径 {name!r}")
            summary.failed += 1
            ok = False
            continue
        target = (base / name).resolve()
        if base != target and base not in target.parents:
            print(f"  FAIL {rel(path)}:{line_no}: 路径逃逸 {name!r}")
            summary.failed += 1
            ok = False
            continue
        if not target.is_file():
            print(f"  FAIL {rel(path)}:{line_no}: 缺少 {name}")
            summary.failed += 1
            ok = False
            continue
        try:
            actual = hash_file(target)
        except OSError as exc:
            print(f"  FAIL {rel(target)}: 无法读取: {exc}")
            summary.failed += 1
            ok = False
            continue
        summary.hashed += 1
        if actual.lower() != expected.lower():
            print(f"  FAIL {rel(target)}: SHA-256 不匹配")
            summary.failed += 1
            ok = False
        entries += 1
    if entries == 0:
        print(f"  WARN {rel(path)}: 没有校验和条目")
    else:
        print(f"  OK   {rel(path)} ({entries} 条)")
    return ok


def verify_specs(specs: Sequence[Artifact], strict: bool) -> CheckSummary:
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
            print(f"  {label} {rel(spec.path)}: 不存在")
            if spec.required and strict:
                summary.failed += 1
            continue
        if not spec.path.is_file():
            print(f"  FAIL {rel(spec.path)}: 不是普通文件")
            summary.failed += 1
            continue
        okay, detail = check_magic(spec.path, spec.kind)
        size_mib = spec.path.stat().st_size / MB
        if okay:
            print(f"  OK   {rel(spec.path)} ({size_mib:.1f} MiB)")
        else:
            print(f"  FAIL {rel(spec.path)} ({size_mib:.1f} MiB): {detail}")
            summary.failed += 1
    for path in checksum_files:
        if not path.exists():
            print(f"  MISS {rel(path)}: 校验和文件不存在")
            if strict:
                summary.failed += 1
            continue
        verify_checksums(path, summary)
    return summary


def verify_many(profile_names: Sequence[str], opts: Options, strict: bool) -> int:
    print()
    print("==> 产物校验")
    print_environment(opts)
    specs = specs_for_profiles(profile_names, opts)
    summary = verify_specs(specs, strict=strict)
    print()
    print(
        f"校验汇总: checked={summary.checked} missing={summary.missing} "
        f"failed={summary.failed} hashed={summary.hashed}"
    )
    return 1 if summary.failed else 0


def run_verify_all(opts: Options) -> int:
    names = [name for name in PROFILES if name != "ios-inject"]
    if opts.ios_ipa or opts.ios_out:
        names.append("ios-inject")
    specs = specs_for_profiles(names, opts)
    print("==> 检查所有已知产物的结构、大小与 SHA-256")
    print_environment(opts)
    existing = [spec for spec in specs if spec.path.exists()]
    if not existing:
        print("当前没有任何已构建产物；请先运行 --profile <name>。")
        return 0
    summary = verify_specs(specs, strict=False)
    print()
    print(
        f"校验汇总: checked={summary.checked} missing={summary.missing} "
        f"failed={summary.failed} hashed={summary.hashed}"
    )
    return 1 if summary.failed else 0


def prompt(text: str, default: str = "") -> str:
    suffix = f" [{default}]" if default else ""
    try:
        value = input(f"{text}{suffix}: ").strip()
    except EOFError:
        return default
    return value or default


def prompt_yes(text: str, default: bool = False) -> bool:
    hint = "Y/n" if default else "y/N"
    try:
        value = input(f"{text} [{hint}]: ").strip().lower()
    except EOFError:
        return default
    if not value:
        return default
    return value in ("y", "yes")


def interactive_options(profile_name: str, base: Options, config: dict[str, object]) -> Options | None:
    opts = replace(base)
    default_version = opts.version
    default_data = opts.data_root
    opts.version = prompt("版本号", default_version) or default_version
    if profile_name in MACROS or (
        profile_name in PROFILES and PROFILES[profile_name].needs_data
    ):
        opts.data_root = prompt("数据根", default_data) or default_data
    if profile_name in PROFILES and PROFILES[profile_name].needs_data:
        opts.skip_build = prompt_yes(
            "复用已有 release 产物（--skip-build）？", bool(config.get("skip_build", False))
        )
    elif profile_name in MACROS:
        opts.skip_build = prompt_yes(
            "复用已有 release 产物（--skip-build）？", bool(config.get("skip_build", False))
        )
    if profile_name == "ios-inject":
        opts.ios_ipa = prompt("engine-only IPA 路径", opts.ios_ipa)
        if not opts.ios_ipa:
            print("未提供 IPA，返回菜单。")
            return None
        opts.ios_out = prompt(
            "输出 IPA 路径（留空=<输入>-full.ipa）", opts.ios_out
        )
        opts.ios_font = prompt("可选 CJK 字体路径（留空跳过）", opts.ios_font)
    if profile_name not in ("verify", "ios-inject"):
        opts.force = prompt_yes("覆盖已存在的输出目录（--force）？", False)
    if profile_name in {"godot", "godot-slim", "android", "android-slim", "ios", "ios-inject"}:
        opts.no_clean_text = prompt_yes(
            "跳过显示文本清洗（--no-clean-text）？", False
        )
    opts.dry_run = prompt_yes("只做预检 / dry-run？", base.dry_run)
    return opts


def print_menu(opts: Options) -> None:
    data_status = "OK" if data_root_ok(opts.data_root) else "缺失"
    godot = find_godot() or "未找到"
    print()
    print("=" * 72)
    print(" Imouto! Life ～単色～  打包控制台")
    print(f" 版本 {opts.version} | {platform.system()} | 数据根 {opts.data_root} [{data_status}]")
    print(f" Godot: {godot}")
    print("-" * 72)
    print("  1) cli           诊断 CLI 包（不含 Data）")
    print("  2) playable      Windows 可双击完整包（含 Data）")
    print("  3) godot         Godot Windows 标准版（精确差分/剪枝 + WOLFDLT1 + zstd 9）")
    print("  4) godot-slim    Godot Windows 精简包")
    print("  5) android       Android arm64 标准版（精确差分/剪枝 + WOLFDLT1 + zstd 9）")
    print("  6) android-slim  Android arm64 精简 APK")
    print("  7) ios           iOS engine-only IPA（仅 macOS）")
    print("  8) ios-inject    向 iOS IPA 注入 Data")
    print("  9) windows-all   playable + godot + godot-slim")
    print("  a) all           全部 Windows/Android（macOS 追加 iOS）")
    print("  v) verify        校验已构建产物")
    print("  l) list          查看 profile 详情")
    print("  q) 退出")
    print("=" * 72)


def interactive_loop(base: Options) -> int:
    config = load_config()
    menu_map = {
        "1": "cli",
        "2": "playable",
        "3": "godot",
        "4": "godot-slim",
        "5": "android",
        "6": "android-slim",
        "7": "ios",
        "8": "ios-inject",
        "9": "windows-all",
        "a": "all",
        "v": "verify",
    }
    opts = replace(base)
    while True:
        print_menu(opts)
        try:
            choice = input("选择> ").strip().lower()
        except EOFError:
            print()
            return 0
        except KeyboardInterrupt:
            print("\n已取消。")
            return 130
        if choice in ("q", "quit", "exit"):
            return 0
        if choice in ("l", "list"):
            print_profile_table()
            continue
        profile_name = menu_map.get(choice)
        if profile_name is None:
            print("无效选择，请输入 1-9、a、v、l 或 q。")
            continue
        if profile_name == "verify":
            code = run_verify_all(opts)
            print(f"校验退出码: {code}")
            continue
        local = interactive_options(profile_name, opts, config)
        if local is None:
            continue
        if profile_name in MACROS:
            print()
            print(f"{profile_name} 将依次执行: {', '.join(expand_profile(profile_name))}")
        code = run_profile(profile_name, local)
        if code == 0:
            print("完成。")
            config = {
                "version": local.version,
                "data_root": local.data_root,
                "skip_build": local.skip_build,
            }
            save_config(local)
            opts = replace(local)
        else:
            print(f"失败，退出码 {code}。日志在 {rel(LOG_DIR)}。")
        try:
            input("按 Enter 返回菜单（Ctrl+C 退出）...")
        except (EOFError, KeyboardInterrupt):
            return 0


def parse_args(argv: Sequence[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Imouto! Life ～単色～ 打包控制台（TUI + CLI）",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=(
            "无参数时进入交互菜单。\n"
            "示例:\n"
            "  python tools/package_tui.py --list\n"
            "  python tools/package_tui.py --profile cli --dry-run\n"
            "  python tools/package_tui.py --profile windows-all --yes\n"
            "  python tools/package_tui.py --profile android --verify --yes"
        ),
    )
    parser.add_argument("--list", action="store_true", help="列出 profile 并退出")
    parser.add_argument(
        "--profile",
        choices=ALL_PROFILE_CHOICES,
        help="要执行的 profile（不填则进入交互菜单）",
    )
    parser.add_argument("--version", default="", help="覆盖版本号")
    parser.add_argument("--data-root", default="", help=f"解包 Data 根（默认 {DEFAULT_DATA_ROOT}）")
    parser.add_argument("--skip-build", action="store_true", help="复用已有 release 产物")
    parser.add_argument("--force", action="store_true", help="替换已有输出目录/文件")
    parser.add_argument("--dry-run", action="store_true", help="只打印命令并做预检")
    parser.add_argument("--yes", action="store_true", help="跳过执行前确认")
    parser.add_argument("--verify", action="store_true", help="构建后校验产物")
    parser.add_argument("--no-pause", action="store_true", help="供 .bat 使用：结束后不暂停")
    parser.add_argument("--ios-ipa", default="", help="ios-inject 的 engine-only IPA")
    parser.add_argument("--ios-out", default="", help="ios-inject 的输出 IPA")
    parser.add_argument("--ios-font", default="", help="ios-inject 可选 CJK 字体")
    parser.add_argument(
        "--no-clean-text",
        action="store_true",
        help="跳过打包前的显示文本清洗（仅用于对照排查）",
    )
    return parser.parse_args(argv)


def main(argv: Sequence[str] | None = None) -> int:
    args = parse_args(argv)
    config = load_config()
    version = args.version or str(config.get("version") or workspace_version())
    data_root = args.data_root or str(config.get("data_root") or DEFAULT_DATA_ROOT)
    opts = Options(
        version=version,
        data_root=data_root,
        skip_build=bool(args.skip_build or config.get("skip_build", False)),
        force=bool(args.force),
        dry_run=bool(args.dry_run),
        yes=bool(args.yes),
        verify=bool(args.verify),
        ios_ipa=str(args.ios_ipa),
        ios_out=str(args.ios_out),
        ios_font=str(args.ios_font),
        no_clean_text=bool(args.no_clean_text),
    )

    if args.list:
        print_environment(opts)
        print()
        print_profile_table()
        return 0
    if args.profile is None:
        if args.verify:
            return run_verify_all(opts)
        return interactive_loop(opts)
    try:
        return run_profile(args.profile, opts)
    except KeyboardInterrupt:
        print("\n已中断。")
        return 130


if __name__ == "__main__":
    raise SystemExit(main())
