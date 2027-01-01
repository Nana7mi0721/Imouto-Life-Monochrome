"""Command planning and preflight validation for all packaging profiles."""

from __future__ import annotations

import os
import re
import shutil
import tempfile
from pathlib import Path
from typing import Sequence

import artifact_verify
import build_manifest
import ios_actions
import linux_actions
import linux_bundle
import macos_actions

from . import host
from .model import (
    DELTA_REPORT_SCHEMA,
    MACROS,
    MEDIA_PREFIXES,
    PROFILES,
    SIX_PLATFORMS,
    Command,
    Options,
)


def expand_profile(name: str, platforms_csv: str = "") -> list[str]:
    if name == "release-six" and platforms_csv.strip():
        requested = [item.strip() for item in platforms_csv.split(",") if item.strip()]
        invalid = [item for item in requested if item not in SIX_PLATFORMS]
        if invalid:
            raise ValueError(
                f"--platforms 含无效平台: {', '.join(invalid)}（可选: {', '.join(SIX_PLATFORMS)}）"
            )
        return [p for p in SIX_PLATFORMS if p in requested]
    if name in MACROS:
        return list(MACROS[name])
    if name == "verify":
        return []
    return [name]


def reused_desktops(names: Sequence[str]) -> tuple[str, ...]:
    if "windows" not in names:
        return ()
    return tuple(name for name in names if name in artifact_verify.DESKTOP)


def _scan_player_saves(root: Path) -> list[str]:
    """Return player save/backup files under root that packaging must not delete."""
    if not root.is_dir():
        return []
    found: list[str] = []
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames.sort()
        for name in sorted(filenames):
            path = Path(dirpath) / name
            lower = name.casefold()
            reason = None
            if lower.startswith("savedata") and ".sav" in lower:
                reason = "player save slot"
            elif lower == "_bg_resume.sav":
                reason = "background resume save"
            elif lower.endswith(".sav.prev") or ".sav." in lower:
                reason = "save backup"
            elif lower.endswith(".sav"):
                if lower == "system.sav":
                    try:
                        if build_manifest.hash_file(path) != build_manifest.RETAIL_SYSTEM:
                            reason = "non-retail System.sav"
                    except OSError:
                        reason = "unreadable System.sav"
                else:
                    reason = "player save"
            if reason:
                found.append(f"{path.relative_to(root).as_posix()} ({reason})")
    return found


def append_option(args: list[str], flag: str, value: str | None = None) -> None:
    args.append(flag)
    if value is not None:
        args.append(value)


def expected_ios_output(opts: Options, profile_name: str = "ios-inject") -> Path:
    h = host()
    if opts.ios_out:
        return h.user_path(opts.ios_out)
    return (
        h.REPO_ROOT
        / "dist"
        / opts.version
        / "ios"
        / f"ImoutoLife-{opts.version}-shell-ios-arm64-full.ipa"
    )


def expected_ios_engine_ipa(opts: Options) -> Path:
    return (
        host().WORK_OUT
        / "ios-actions"
        / f"ImoutoLife-{opts.version}-shell-ios-arm64-unsigned.ipa"
    )


def write_ios_checksums(output: Path) -> Path:
    h = host()
    sums = output.parent / "SHA256SUMS.txt"
    sums.parent.mkdir(parents=True, exist_ok=True)
    fd, temp_name = tempfile.mkstemp(
        prefix=f".{sums.name}.",
        suffix=".tmp",
        dir=str(sums.parent),
    )
    temp = Path(temp_name)
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline="\n") as handle:
            fd = -1
            handle.write(f"{h.hash_file(output)}  {output.name}\n")
        os.replace(temp, sums)
    finally:
        if fd >= 0:
            try:
                os.close(fd)
            except OSError:
                pass
        if temp.exists():
            temp.unlink(missing_ok=True)
    return sums


def _ios_identity_args(opts: Options) -> list[str]:
    args = []
    if opts.identity:
        args.extend([
            "--expected-sha", opts.identity.git_sha,
            "--build-number", str(opts.identity.numbers["ios"]),
        ])
    if opts.ios_request_id:
        args.extend(["--request-id", opts.ios_request_id])
    return args


def _candidate_path(platform_name: str, opts: Options) -> Path:
    h = host()
    if platform_name in ("ios", "ios-inject"):
        return h.expected_ios_output(opts, platform_name)
    if platform_name == "windows":
        return next(
            spec.path
            for spec in h.archive_specs("windows", opts.version)
            if spec.path.suffix == ".zip"
        )
    if platform_name == "android":
        return next(
            spec.path
            for spec in h.archive_specs("android", opts.version)
            if spec.path.suffix == ".apk"
        )
    if platform_name in ("ohos", "harmony"):
        return next(
            spec.path
            for spec in h.archive_specs("ohos", opts.version)
            if spec.path.suffix == ".hap"
        )
    if platform_name in ("linux", "linux-ci"):
        return (
            h.REPO_ROOT
            / "dist"
            / opts.version
            / "linux"
            / f"ImoutoLife-{opts.version}-shell-linux-x86_64.tar.gz"
        )
    if platform_name == "macos-ci":
        return (
            h.REPO_ROOT
            / "dist"
            / opts.version
            / "macos"
            / f"ImoutoLife-{opts.version}-shell-macos-arm64-unsigned.app.zip"
        )
    if platform_name == "macos":
        mac_dir = h.REPO_ROOT / "dist" / opts.version / "macos"
        mac = artifact_verify.macos_options(opts)
        mode = mac.sign + ("-notarized" if mac.notarize else "")
        dmg = mac_dir / f"ImoutoLife-{opts.version}-shell-macos-arm64-{mode}.dmg"
        app_zip = mac_dir / f"ImoutoLife-{opts.version}-shell-macos-arm64-unsigned.app.zip"
        if dmg.is_file() or not app_zip.is_file():
            return dmg
        return app_zip
    raise ValueError(f"不支持的候选平台: {platform_name}")


def _desktop_binary(name: str, opts: Options) -> Path:
    h = host()
    if name == "linux":
        binary = artifact_verify.linux_input(opts, "binary", h.REPO_ROOT)
        if binary is not None:
            return binary
    sha = artifact_verify.source_sha(opts, h.REPO_ROOT)
    return h.REPO_ROOT / f"work/out/{name}-shell" / sha / opts.version / "wolf-shell"


def _reuse_binary(name: str, opts: Options) -> bool:
    h = host()
    return opts.skip_build or (
        name == "linux"
        and artifact_verify.linux_input(opts, "binary", h.REPO_ROOT) is not None
    )


def _desktop_commands(name: str, opts: Options, bash: str) -> list[Command]:
    h = host()
    profile = PROFILES[name]
    source_id = f"imouto/{artifact_verify.source_sha(opts, h.REPO_ROOT)}/{opts.version}/"
    common = ["--version", opts.version]
    if opts.dry_run:
        common.append("--dry-run")
    commands = []
    if not _reuse_binary(name, opts):
        commands.append(Command(
            f"{name}-build", f"原生编译 {name} wolf-shell",
            [bash, f"tools/build-shell-{name}.sh", *common], True, source_id=source_id,
        ))
    args = [
        bash, profile.script, *common,
        "--data-root", h.shell_path(h.resolve_data_root(opts.data_root)),
        "--bin", h.shell_path(_desktop_binary(name, opts)),
    ]
    if name == "macos":
        mac = artifact_verify.macos_options(opts)
        args.extend(["--build-number", mac.build_number, "--sign", mac.sign])
        if mac.notarize:
            args.append("--notarize")
    else:
        for key in ("appimagetool", "runtime_file"):
            value = artifact_verify.linux_input(opts, key, h.REPO_ROOT)
            if value is not None:
                args.extend(["--" + key.replace("_", "-"), h.shell_path(value)])
    commands.append(Command(name, profile.title, args, True, source_id=source_id))
    return commands


def build_commands(profile_name: str, opts: Options, bash: str) -> list[Command] | None:
    h = host()
    if profile_name in artifact_verify.DESKTOP:
        return _desktop_commands(profile_name, opts, bash)
    profile = PROFILES[profile_name]
    version = opts.version
    data_root = h.shell_path(opts.data_root)
    commands: list[Command] = []

    if profile_name == "linux-ci":
        script = str(h.REPO_ROOT / "tools/package/linux_actions.py")
        args = [
            h.sys.executable, "-B", "-X", "utf8", script,
            "--version", version,
            "--data-root", str(h.resolve_data_root(opts.data_root)),
        ]
        if opts.reuse_latest:
            args.append("--reuse-latest")
        if opts.no_rayburst:
            args.append("--no-rayburst")
        if opts.skip_docker:
            args.append("--skip-docker")
        if opts.dry_run:
            args.append("--dry-run")
        commands.append(Command("linux-ci", profile.title, args, native_dry_run=True))
        return commands

    if profile_name == "macos-ci":
        script = str(h.REPO_ROOT / "tools/package/macos_actions.py")
        args = [
            h.sys.executable, "-B", "-X", "utf8", script,
            "--version", version,
            "--data-root", str(h.resolve_data_root(opts.data_root)),
        ]
        if opts.macos_build_number:
            args.extend(["--build-number", str(opts.macos_build_number)])
        if opts.reuse_latest:
            args.append("--reuse-latest")
        if opts.no_rayburst:
            args.append("--no-rayburst")
        if opts.skip_pack:
            args.append("--skip-pack")
        if opts.dry_run:
            args.append("--dry-run")
        commands.append(Command("macos-ci", profile.title, args, native_dry_run=True))
        return commands

    if profile_name == "media-stage":
        delta_root = h.REPO_ROOT / "work/out/delta" / f"shell-{version}"
        delta_dest = delta_root / "media-src"
        delta_report = delta_root / "delta-report.json"
        delta_script = str(h.REPO_ROOT / "tools/package/delta_media.py")
        data_abs = str(h.resolve_data_root(opts.data_root))
        manifest_abs = str(h.REPO_ROOT / "tools/package/release-data.manifest")

        if opts.dry_run:
            args = [
                h.sys.executable, delta_script,
                "--root", data_abs, "--manifest", manifest_abs,
                "--dest", str(delta_dest), "--dry-run",
            ]
            for prefix in MEDIA_PREFIXES:
                args.extend(["--include-prefix", prefix])
            commands.append(Command("media-stage", profile.title, args, native_dry_run=True))
            return commands

        media_raw = h.find_media_raw()
        if not (opts.skip_build and media_raw is not None):
            commands.append(Command(
                "media-stage-build",
                "构建 canonical RGBA 解码器 (media-raw)",
                [
                    bash, "-c",
                    "source tools/env.sh >/dev/null 2>&1 && "
                    "cargo build -q -p wolf-game --bin media-raw",
                ],
                native_dry_run=False,
            ))
        raw_exe = (
            str(media_raw)
            if media_raw is not None
            else str(
                h.REPO_ROOT
                / "target/debug"
                / ("media-raw.exe" if h.platform.system() == "Windows" else "media-raw")
            )
        )
        delta_status = h.inspect_delta_status(version)
        verify_existing = delta_status["state"] == "v2" and not opts.force
        args = [
            h.sys.executable, delta_script,
            "--root", data_abs, "--manifest", manifest_abs,
            "--raw-decoder", raw_exe, "--dest", str(delta_dest),
        ]
        for prefix in MEDIA_PREFIXES:
            args.extend(["--include-prefix", prefix])
        if verify_existing:
            args.append("--verify-only")
            label = "核验现有 WOLFDLT1 v2 媒体 staging"
        else:
            args.extend(["--report-json", str(delta_report)])
            label = "生成 WOLFDLT1 v2 无损媒体 staging"
        commands.append(Command("media-stage", label, args, native_dry_run=True))
        return commands

    if profile_name == "windows":
        script_path = h.to_posix_path(h.REPO_ROOT / profile.script)
        args = [bash, script_path, "--version", version, "--data-root", data_root]
        if not (h.resolve_data_root(opts.data_root) / "media.pak").is_file():
            args.append("--pack-media")
            delta_source = h.find_delta_source(version)
            if delta_source is not None:
                args.extend(["--delta-src", h.shell_path(delta_source)])
        makensis = h.find_makensis()
        if makensis and h.check_nsis_health(makensis)[0]:
            args.append("--nsis")
        if opts.skip_build:
            args.append("--skip-build")
        if opts.force:
            args.append("--force")
        if opts.dry_run:
            args.append("--dry-run")
        commands.append(Command(
            "windows", profile.title, args,
            native_dry_run=profile.native_dry_run,
            identity=opts.identity,
            media=_candidate_path("windows", opts).with_suffix("") / "Data/media.pak",
        ))
        return commands

    if profile_name == "android":
        script_path = h.to_posix_path(h.REPO_ROOT / profile.script)
        release_out = f"dist/{version}/android"
        args = [
            bash, script_path,
            "--version", version, "--data-root", data_root,
            "--release", "--out-dir", release_out,
        ]
        if opts.identity:
            args.extend(["--version-code", str(opts.identity.numbers["android"])])
        reusable_pak = None if opts.force else h.find_reusable_media_pak(version, opts)
        if reusable_pak is not None:
            args.extend(["--media-pak", h.shell_path(reusable_pak)])
        else:
            if opts.batch and opts.skip_build and (h.WORK_OUT / "android/media.pak").exists():
                raise build_manifest.ManifestError("无法确认 Android 缓存媒体来源，请取消 --skip-build")
            delta_source = h.find_delta_source(version)
            if delta_source is not None:
                args.extend(["--delta-src", h.shell_path(delta_source)])
        if opts.skip_build:
            args.append("--skip-build")
        if opts.dry_run:
            args.append("--dry-run")
        commands.append(Command(
            "android", profile.title, args,
            native_dry_run=profile.native_dry_run,
            identity=opts.identity,
            media=reusable_pak or h.WORK_OUT / "android/media.pak",
        ))
        return commands

    if profile_name == "ohos":
        script_path = h.to_posix_path(h.REPO_ROOT / profile.script)
        args = [
            bash, script_path,
            "--build-unsigned-hap",
            "--profile", "release-dist",
            "--game-data", data_root,
        ]
        reusable_pak = None if opts.force else h.find_reusable_media_pak(version, opts)
        if reusable_pak is not None:
            args.extend(["--media-pak", h.shell_path(reusable_pak)])
        if opts.dry_run:
            args.append("--dry-run")
        default_ohos_pak = h.WORK_OUT / "android/media.pak"
        ohos_media = reusable_pak or (default_ohos_pak if default_ohos_pak.is_file() else None)
        commands.append(Command(
            "ohos", profile.title, args,
            native_dry_run=profile.native_dry_run,
            identity=opts.identity,
            media=ohos_media,
        ))
        return commands

    if profile_name == "ios":
        engine_out = h.expected_ios_engine_ipa(opts)
        actions_args = [
            h.sys.executable,
            str(h.REPO_ROOT / "tools/package/ios_actions.py"),
            "--version", version,
            "--engine-out", str(engine_out),
            *_ios_identity_args(opts),
        ]
        if opts.ios_ref:
            actions_args.extend(["--ref", opts.ios_ref])
        if opts.ios_run_id:
            actions_args.extend(["--run-id", opts.ios_run_id])
        if opts.dry_run:
            actions_args.append("--dry-run")
        if opts.no_rayburst:
            actions_args.append("--no-rayburst")
        commands.append(Command(
            "ios-actions",
            "GitHub Actions 构建纯 Rust iOS shell engine-only IPA",
            actions_args,
            native_dry_run=bool(opts.dry_run),
        ))

        output = h.expected_ios_output(opts, "ios")
        data = h.injection_data_root(opts)
        inject_args = [
            h.sys.executable,
            str(h.REPO_ROOT / "tools/package/ios_inject_data.py"),
            str(engine_out), str(data), "--out", str(output),
        ]
        font = h.find_ios_font(opts)
        if font is not None:
            inject_args.extend(["--font", str(font)])
        if opts.force:
            inject_args.append("--force")
        commands.append(Command(
            "ios-inject",
            "本地注入 Data 与 media.pak 生成可重签完整 iOS IPA",
            inject_args,
            native_dry_run=False,
            media=data / "media.pak",
            engine=engine_out,
        ))
        return commands

    if profile_name == "ios-inject":
        if not opts.ios_ipa:
            return None
        output = h.expected_ios_output(opts, "ios-inject")
        data = h.injection_data_root(opts)
        engine = h.user_path(opts.ios_ipa)
        inject_args = [
            h.sys.executable,
            str(h.REPO_ROOT / "tools/package/ios_inject_data.py"),
            str(engine), str(data), "--out", str(output),
        ]
        font = h.find_ios_font(opts)
        if font is not None:
            inject_args.extend(["--font", str(font)])
        if opts.force:
            inject_args.append("--force")
        commands.append(Command(
            "ios-inject", profile.title, inject_args,
            native_dry_run=False, media=data / "media.pak", engine=engine,
        ))
        return commands

    if profile_name == "cli":
        script_path = h.to_posix_path(h.REPO_ROOT / profile.script)
        args = [bash, script_path, "--version", version]
        if opts.skip_build:
            args.append("--skip-build")
        if opts.verify:
            args.extend(["--verify", "--data-root", data_root])
        commands.append(Command("cli", profile.title, args, native_dry_run=False))
        return commands

    return None


def print_plan(commands: Sequence[Command], *, dynamic_media_hint: bool = False) -> None:
    h = host()
    print("将要执行：")
    for command in commands:
        print(f"  [{command.profile}] {command.label}")
        print(f"    $ {h.format_command(command.argv)}")
    if dynamic_media_hint:
        print(
            "  提示: 前序步骤生成无损 media-src / media.pak 后，"
            "后续平台会自动复用 --media-pak / --delta-src。"
        )


def _desktop_preflight(name: str, opts: Options, *, reuse: bool) -> list[str]:
    h = host()
    problems: list[str] = []
    specs = artifact_verify.desktop_specs(name, opts, h.REPO_ROOT)
    folder = specs[0].path.parent
    binary = _desktop_binary(name, opts)
    required = {"git"}
    if not (h.REPO_ROOT / "tools/release_audit.py").is_file():
        problems.append("缺少 tools/release_audit.py")
    if reuse:
        for spec in specs:
            exists = spec.path.is_dir() if spec.kind == "app" else spec.path.is_file()
            if not exists or spec.path.is_symlink():
                problems.append(f"{name} 缺少可复用的 {spec.path.name}，请先在原生主机构建并同步完整目录")
    else:
        if os.path.lexists(folder):
            problems.append(f"{name} 输出目录已存在，原生脚本不支持覆盖，请先核对或移走旧产物")
        if not (h.REPO_ROOT / PROFILES[name].script).is_file():
            problems.append(f"缺少 {PROFILES[name].script}")
        if not _reuse_binary(name, opts):
            required.add("cargo")
            if not (h.REPO_ROOT / f"tools/build-shell-{name}.sh").is_file():
                problems.append(f"缺少 tools/build-shell-{name}.sh")
            if os.path.lexists(binary.parent):
                problems.append(f"{name} 编译目录已存在，核对来源后可用 --skip-build")
        if name == "macos":
            if h.platform.system() != "Darwin" or h.platform.machine().lower() not in {"arm64", "aarch64"}:
                problems.append("macos 需在 Apple Silicon macOS 主机上打包")
            required.add("hdiutil")
            if opts.macos_sign != "unsigned":
                required.add("codesign")
            if opts.macos_sign == "developer-id":
                required.add("spctl")
                print("macOS 需在钥匙串中配置唯一的 Developer ID Application 身份")
            if opts.macos_notarize:
                required.update(("ditto", "xcrun"))
                print("公证将提交 app 和 DMG 给 Apple，需配置 imouto-macos-notary 钥匙串配置")
        else:
            try:
                linux_bundle.native_host()
            except (ValueError, OSError, AttributeError):
                problems.append("linux 需在 x86_64 Linux (glibc) 主机上打包")
            required.update(("readelf", "desktop-file-validate"))
            tool = artifact_verify.linux_input(opts, "appimagetool", h.REPO_ROOT)
            if not tool or not tool.is_file() or tool.is_symlink() or not os.access(tool, os.X_OK):
                problems.append("缺少可执行的 --linux-appimagetool 或 APPIMAGETOOL")
            elif tool in (binary, artifact_verify.linux_input(opts, "runtime_file", h.REPO_ROOT)):
                problems.append("appimagetool、runtime 与 wolf-shell 必须使用不同文件")
    if name == "linux":
        required.add("docker" if linux_bundle.audit_image() else "unsquashfs")
        runtime = artifact_verify.linux_input(opts, "runtime_file", h.REPO_ROOT)
        if not runtime or not runtime.is_file() or runtime.is_symlink():
            problems.append("缺少可信 --linux-runtime-file 或 APPIMAGETOOL_RUNTIME_FILE")
        elif runtime == binary:
            problems.append("runtime 和 wolf-shell 必须使用不同文件")
    if (reuse and name == "linux") or (not reuse and _reuse_binary(name, opts)):
        if not binary.is_file() or binary.is_symlink():
            problems.append(f"{name} 缺少可信 wolf-shell" + ("，可指定 --linux-binary" if name == "linux" else ""))
        if name == "linux" and not binary.with_name("build.json").is_file():
            problems.append("linux 缺少可信 wolf-shell 同目录的 build.json")
    missing = [tool for tool in sorted(required) if not h.shutil.which(tool)]
    if missing:
        problems.append(f"{name} 缺少工具 {', '.join(missing)}")
    return problems


def _print_candidate_plan(names: Sequence[str], opts: Options, *, reuse: Sequence[str]) -> None:
    h = host()
    print("候选产物（存在性检查，完整校验另行执行）")
    required = {spec.path for spec in h.specs_for_profiles(names, opts) if spec.required}
    for name in names:
        if name in {"linux-ci", "macos-ci"}:
            mode = "复用已有 run" if opts.reuse_latest else "触发 Actions"
            target_desc = "AppImage + tar.gz (Docker)" if name == "linux-ci" else "unsigned .app.zip (本地离线)"
            print(f"  [{name}] {mode} -> {target_desc}")
            continue
        for spec in h.specs_for_profiles([name], opts):
            state = "拟复用" if name in reuse else "拟构建"
            if spec.path.is_symlink():
                state = "校验失败，链接"
            elif not spec.path.exists():
                state += "，缺失" if spec.path in required else "，可选未生成"
            elif spec.path.is_dir() != (spec.kind == "app"):
                state = "校验失败，类型错误"
            else:
                state += "，已存在待核验" if name in reuse else "，已有旧产物"
            print(f"  [{name}] {state}  {h.rel(spec.path)}")
        if name in artifact_verify.DESKTOP and name not in reuse:
            print(f"  [{name}] {'复用' if _reuse_binary(name, opts) else '拟原生编译'} wolf-shell")
        if name == "ios" and name not in reuse and opts.ios_run_id:
            print("  [ios] 拟复用已记录的 Actions run，注入后只交付 full IPA")


def preflight(
    profile_names: Sequence[str], opts: Options, for_dry_run: bool
) -> tuple[list[str], list[str]]:
    h = host()
    errors: list[str] = []
    warnings: list[str] = []
    if not h.is_valid_version(opts.version):
        errors.append(
            f"版本号格式无效: {opts.version!r}（仅允许数字点分段与可选 -suffix，如 0.1.6）"
        )

    bash = h.find_bash()
    if not bash:
        errors.append("未找到 bash（已排除 WSL system32 shim）。Windows 请安装 Git for Windows。")
    else:
        print("Bash: OK")

    profiles = [PROFILES[name] for name in profile_names if name in PROFILES]
    desktop = [p.name for p in profiles if p.name in artifact_verify.DESKTOP]
    reuse = bool(reused_desktops(profile_names))
    if desktop and reuse and h.platform.system() != "Windows":
        (warnings if for_dry_run else errors).append(
            f"组合构建须在 Windows 执行，先在原生环境生成 {' / '.join(desktop)} 产物"
        )
    for name in desktop:
        try:
            problems = _desktop_preflight(name, opts, reuse=reuse)
        except (ValueError, OSError):
            errors.append(f"{name} 版本、来源或输入参数无效，请核对 --list 及 --help")
        else:
            (warnings if for_dry_run else errors).extend(problems)

    needs_data_profiles = [profile for profile in profiles if profile.needs_data]
    if needs_data_profiles:
        only_injection = all(
            profile.name in {"ios", "ios-inject"} for profile in needs_data_profiles
        )
        data = (
            h.injection_data_root(opts)
            if only_injection
            else h.resolve_data_root(opts.data_root)
        )
        if not (data / "BasicData").is_dir():
            errors.append("数据根缺少 BasicData，请检查 --data-root")
        else:
            print("数据根: [OK]")

    if any(profile.name in {"windows", "android", "media-stage"} for profile in profiles):
        if not h.pillow_version():
            errors.append(
                "Pillow 未安装；无损媒体打包需要 Pillow。"
                " 请运行 python -m pip install Pillow"
            )

    if any(profile.name in {"windows", "android"} for profile in profiles):
        delta_status = h.inspect_delta_status(opts.version)
        if delta_status["state"] == "legacy":
            warnings.append(
                f"work/out/delta/shell-{opts.version} 为旧版缓存（缺少 schema={DELTA_REPORT_SCHEMA}），"
                "将被忽略并按 v2 重建。"
            )
        elif delta_status["state"] == "v2":
            print(f"媒体 v2 缓存: {h._delta_summary_text(delta_status)}")

    if "windows" in profile_names:
        makensis = h.find_makensis()
        if makensis and h.check_nsis_health(makensis)[0]:
            print("NSIS: OK")
        elif tuple(profile_names) == MACROS["release-four"]:
            errors.append("四端候选需要 NSIS 安装器，请检查 makensis 和插件")
        elif makensis:
            warnings.append("NSIS 环境异常（将跳过安装包）")
        else:
            warnings.append("未找到 makensis.exe；windows 将只生成便携目录和 zip。")
        if not (h.WORK_OUT / "retail_saves/System.sav").is_file() and not (
            h.resolve_data_root(opts.data_root) / "Save/System.sav"
        ).is_file():
            warnings.append("未找到干净 System.sav；打包脚本会失败或回退到本地模板。")
        win_zip = next(
            (spec.path for spec in h.specs_for_profiles(["windows"], opts) if spec.path.suffix == ".zip"),
            None,
        )
        if win_zip is not None:
            win_base = win_zip.parent
            win_stage = win_base / f"ImoutoLife-{opts.version}-shell-windows-amd64"
            existing = [
                path for path in (
                    win_stage,
                    win_zip,
                    win_base / f"{win_stage.name}-setup.exe",
                    win_base / "SHA256SUMS.txt",
                )
                if path.exists()
            ]
            if existing and not opts.force:
                errors.append(f"Windows 输出已存在且未加 --force: {h.rel(existing[0])}")
            saves = _scan_player_saves(win_base)
            if saves:
                errors.append(
                    "Windows 输出目录含玩家存档或备份，拒绝覆盖: " + ", ".join(saves[:5])
                )

    if "android" in profile_names:
        jdk = h.find_jdk()
        ndk_dir, _ndk_rev = h.find_android_ndk()
        if jdk:
            print("JDK: OK")
        else:
            warnings.append("未探测到 JDK/keytool；Android 签名构建需要 JDK 17-24。")
        if ndk_dir:
            print("NDK: OK")
        elif not opts.skip_build:
            warnings.append("未探测到 Android NDK；非 --skip-build 需要 ANDROID_NDK_HOME。")
        sdk_dir = h.find_android_sdk()
        if sdk_dir:
            print("Android SDK: OK")
        else:
            warnings.append(
                "未探测到 Android SDK（platform-tools/build-tools）；"
                "请设置 ANDROID_HOME / ANDROID_SDK_ROOT。"
            )
        rust_target = h.rust_target_installed("aarch64-linux-android")
        if rust_target is True:
            print("Rust 目标: aarch64-linux-android [OK]")
        elif rust_target is False and not opts.skip_build:
            warnings.append(
                "未安装 Rust 目标 aarch64-linux-android；非 --skip-build 需要执行 "
                "rustup target add aarch64-linux-android。"
            )
        if for_dry_run:
            print("Android 签名: 预览不读取凭据，执行时必须提供正式签名")
        elif h.load_android_release_signing() is not None:
            print("Android 签名: release 就绪")
        else:
            errors.append(
                "未找到完整的 Android release 签名材料；需要 "
                "work/out/android/private/*.keystore + release-keystore.txt，"
                "或设置 IMOUTO_KEYSTORE_FILE / IMOUTO_KEY_ALIAS / IMOUTO_KEYSTORE_PASSWORD。"
            )
        android_dir = h.REPO_ROOT / "dist" / opts.version / "android"
        android_apk = android_dir / f"ImoutoLife-{opts.version}-shell-android-arm64.apk"
        if android_apk.exists() and not opts.force:
            errors.append(f"Android 输出已存在且未加 --force: {h.rel(android_apk)}")
        saves = _scan_player_saves(android_dir)
        if saves:
            errors.append(
                "Android 输出目录含玩家存档或备份，拒绝覆盖: " + ", ".join(saves[:5])
            )

    if "ohos" in profile_names:
        ohos_rust_target = h.rust_target_installed("aarch64-unknown-linux-ohos")
        if ohos_rust_target is True:
            print("Rust 目标: aarch64-unknown-linux-ohos [OK]")
        elif ohos_rust_target is False:
            warnings.append(
                "未安装 Rust 目标 aarch64-unknown-linux-ohos；需要执行 "
                "rustup target add aarch64-unknown-linux-ohos。"
            )
        ohos_dir = h.REPO_ROOT / "dist" / opts.version / "ohos"
        ohos_hap = ohos_dir / f"ImoutoLife-{opts.version}-shell-ohos-arm64-full-unsigned.hap"
        if ohos_hap.exists() and not opts.force:
            errors.append(f"OHOS 输出已存在且未加 --force: {h.rel(ohos_hap)}")
        saves = _scan_player_saves(ohos_dir)
        if saves:
            errors.append(
                "OHOS 输出目录含玩家存档或备份，拒绝覆盖: " + ", ".join(saves[:5])
            )

    if "linux-ci" in profile_names:
        wf = h.REPO_ROOT / ".github/workflows" / linux_actions.WORKFLOW_FILE
        if not wf.is_file():
            errors.append(f"缺少 Linux Actions workflow: {linux_actions.WORKFLOW_FILE}")
        if not for_dry_run and not opts.skip_docker:
            if not h.shutil.which("docker"):
                errors.append("linux-ci 需要 Docker Desktop（或加 --skip-docker 仅下载二进制）")
            else:
                print("Docker: 已检测到 CLI")

    if "macos-ci" in profile_names:
        wf = h.REPO_ROOT / ".github/workflows" / macos_actions.WORKFLOW_FILE
        if not wf.is_file():
            errors.append(f"缺少 macOS Actions workflow: {macos_actions.WORKFLOW_FILE}")

    if ("linux-ci" in profile_names or "macos-ci" in profile_names) and not for_dry_run:
        github = h.inspect_github_env()
        if not github.get("repo"):
            errors.append("未解析到 GitHub 仓库，无法触发 Actions")
        elif not github.get("auth"):
            errors.append("未找到 GitHub 凭据，请设置 GITHUB_TOKEN/GH_TOKEN 或配置本地凭据管理器")

    def check_injection_data(data: Path, label: str, *, windows_will_build: bool) -> None:
        media = data / "media.pak"
        if not media.is_file():
            if windows_will_build:
                print(
                    f"{label}: Data/media.pak 将由前序 windows 步骤生成 "
                    f"({h.rel(h.REPO_ROOT / 'dist' / opts.version / 'windows' / f'ImoutoLife-{opts.version}-shell-windows-amd64' / 'Data')})"
                )
            elif for_dry_run:
                warnings.append(
                    f"{label} 需要已打包的 Data/media.pak"
                    "（可由 windows 生成，或用 --data-root 指定含 media.pak 的 Data）"
                )
            else:
                errors.append(
                    f"{label} 需要已打包的 Data/media.pak；请先运行 windows "
                    "生成标准 Data，或用 --data-root 指定对应 Data。"
                )
        else:
            delta_status = h.inspect_delta_status(opts.version)
            if (
                delta_status["state"] == "v2"
                and media.stat().st_mtime < float(delta_status["mtime"] or 0.0)
            ):
                warnings.append(
                    f"{h.rel(media)} 早于当前 v2 delta 报告；建议先重跑 windows 刷新 media.pak。"
                )
            elif delta_status["state"] == "legacy":
                warnings.append(
                    f"当前仅发现旧版 delta 缓存，请确认 {h.rel(media)} 已由新版 v2 流程产出。"
                )
        if not (data / "Save/System.sav").is_file():
            if windows_will_build:
                warnings.append(
                    f"{label}: 当前 Data 缺少 Save/System.sav，将使用前序 windows 步骤生成的 packaged Data。"
                )
            elif for_dry_run:
                warnings.append(f"{label} 的 Data 缺少 Save/System.sav")
            else:
                errors.append(f"{label} 的 Data 缺少 Save/System.sav")

    if "ios" in profile_names:
        workflow_path = h.REPO_ROOT / ".github/workflows" / ios_actions.WORKFLOW_FILE
        if not workflow_path.is_file():
            errors.append(f"缺少 iOS shell Actions workflow: {ios_actions.WORKFLOW_FILE}")
        if for_dry_run:
            print("iOS Actions: 预览不探测凭据或派发任务")
        else:
            github = h.inspect_github_env()
            if not github.get("repo"):
                errors.append("未解析到 GitHub 仓库，无法触发 iOS Actions")
            elif not github.get("auth"):
                errors.append("未找到 GitHub 凭据，请设置 GITHUB_TOKEN/GH_TOKEN 或配置本地凭据管理器")
            else:
                print("GitHub Actions: 凭据已配置")
        if opts.ios_ref:
            try:
                ios_actions.resolve_ref(opts.ios_ref)
            except ios_actions.IosActionsError:
                errors.append("--ios-ref 无效")
        if opts.ios_run_id:
            raw_run_id = str(opts.ios_run_id).strip()
            if not raw_run_id.isdigit() or int(raw_run_id) <= 0:
                errors.append("--ios-run-id 必须是正整数")
            else:
                print(f"iOS Actions 复用 run: #{int(raw_run_id)}")
        check_injection_data(
            h.injection_data_root(opts), "ios",
            windows_will_build="windows" in profile_names,
        )
        if opts.ios_font and not h.user_path(opts.ios_font).is_file():
            errors.append("--ios-font 指定的字体不存在")
        elif not h.find_ios_font(opts):
            warnings.append(
                "未找到 work/out/ios-fonts/NotoSansCJKsc-Bold.otf；iOS 将回退到系统字体。"
            )
        output = h.expected_ios_output(opts, "ios")
        if output.exists() and not opts.force:
            errors.append("iOS 输出已存在且未加 --force")

    if "ios-inject" in profile_names:
        if not opts.ios_ipa:
            errors.append("ios-inject 需要 --ios-ipa 指定 engine-only IPA。")
        elif not h.user_path(opts.ios_ipa).is_file():
            errors.append("iOS 输入 IPA 不存在")
        check_injection_data(
            h.injection_data_root(opts), "ios-inject", windows_will_build=False
        )
        if opts.ios_font and not h.user_path(opts.ios_font).is_file():
            errors.append("--ios-font 指定的字体不存在")
        elif not h.find_ios_font(opts):
            warnings.append(
                "未找到 work/out/ios-fonts/NotoSansCJKsc-Bold.otf；iOS 将回退到系统字体。"
            )
        output = h.expected_ios_output(opts, "ios-inject")
        if output.exists() and not opts.force:
            errors.append("iOS 输出已存在且未加 --force")

    if opts.skip_build:
        exe_ext = ".exe" if h.platform.system() == "Windows" else ""
        if "cli" in profile_names and not (h.REPO_ROOT / f"target/release/wolf-cli{exe_ext}").is_file():
            errors.append(f"--skip-build 但 target/release/wolf-cli{exe_ext} 不存在。")
        if "windows" in profile_names and not (
            h.REPO_ROOT / f"target/release-dist/wolf-shell{exe_ext}"
        ).is_file():
            errors.append(f"--skip-build 但 target/release-dist/wolf-shell{exe_ext} 不存在。")
        if "android" in profile_names and not (
            h.REPO_ROOT / "platforms/android/app/src/main/jniLibs/arm64-v8a/libwolf_shell.so"
        ).is_file():
            errors.append(
                "--skip-build 但 platforms/android/app/src/main/jniLibs/arm64-v8a/libwolf_shell.so 不存在。"
            )
        if "media-stage" in profile_names and h.find_media_raw() is None and not for_dry_run:
            warnings.append("--skip-build 但 media-raw 不存在，将自动编译 media-raw。")

    for message in warnings:
        print(f"WARN: {message}")
    for message in errors:
        print(f"ERROR: {message}")
    return errors, warnings
