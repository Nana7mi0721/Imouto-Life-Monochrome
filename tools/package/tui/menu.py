"""Interactive main menu, single-platform picker and advanced menu loops."""

from __future__ import annotations

import os
from dataclasses import replace
from typing import Any

from . import host
from .model import CANCELLED, MACROS, Options
from .ui import (
    UI,
    _print_menu_items,
    configure_rayburst_interactive,
    edit_config_interactive,
    print_profile_table,
    prompt,
    prompt_yes,
    render_dashboard,
)


def print_menu(ui: UI, opts: Options, env_info: dict[str, Any]) -> None:
    render_dashboard(ui, opts, env_info)
    items = [
        ("1", "六端构建/更新  Windows / Android / iOS / HarmonyOS / Linux-CI / macOS-CI（默认）", "bold green"),
        ("2", "单平台构建     选择 1 个平台快速执行", "green"),
        ("3", "六端产物校验   清点体积、SHA256SUMS.txt 与提交一致性", "cyan"),
        ("4", "修改版本号     更新并保存默认版本号", "yellow"),
        ("5", "高级菜单       三端/四端/五端旧宏、原生 macOS/Linux、注入、媒体缓存、RayBurst、体检", "white"),
        ("0", "退出", "dim"),
    ]
    _print_menu_items(ui, items)


def _print_single_platform_menu(ui: UI) -> None:
    print()
    print("---- 单平台快速构建 ----")
    items = [
        ("1", "windows   Windows x64 便携 ZIP + 可选 NSIS", "green"),
        ("2", "android   Android arm64 正式签名 release APK", "green"),
        ("3", "ios       iOS arm64 Actions + 本地注入 full IPA", "green"),
        ("4", "ohos      HarmonyOS NEXT arm64 未签名 HAP (release-dist)", "green"),
        ("5", "linux-ci  Linux x86_64 Actions -> Docker (AppImage + tar.gz)", "green"),
        ("6", "macos-ci  macOS arm64 Actions -> 本地离线 unsigned .app.zip", "green"),
        ("0", "返回主菜单", "dim"),
    ]
    _print_menu_items(ui, items)


def _print_advanced_menu(ui: UI) -> None:
    print()
    print("---- 高级菜单 ----")
    items = [
        ("1", "windows       Windows 纯 Rust 单文件版（wolf-shell）", "green"),
        ("2", "android       Android arm64 纯 Rust 正式签名版（release）", "green"),
        ("3", "ios           iOS 纯 Rust Metal 壳：Actions + 本地注入", "green"),
        ("4", "ios-inject    手动向 iOS shell IPA 注入 Data", "cyan"),
        ("5", "cli           诊断 CLI 包（不含 Data）", "cyan"),
        ("6", "macos         Apple Silicon .app + DMG（原生 macOS）", "green"),
        ("7", "linux         Linux / SteamOS AppImage + tar.gz（原生 Linux）", "green"),
        ("8", "release-all   Windows 上复用已核验 macos + linux，执行三端并严格校验五端", "bold green"),
        ("9", "release-four  Windows ZIP 与 NSIS、Android、iOS、Linux 双包", "bold green"),
        ("h", "ohos          HarmonyOS NEXT arm64 未签名 HAP (release-dist)", "green"),
        ("l", "linux-ci      Linux x86_64 Actions -> Docker 极简容器", "green"),
        ("x", "macos-ci      macOS arm64 Actions -> 本地离线 .app.zip", "green"),
        ("s", "release-six   Windows 一机六端（支持子集与 --reuse-latest）", "bold green"),
        ("t", "release       旧三端宏（windows + android + ios）", "bold cyan"),
        ("a", "all           cli + windows + android + ios", "bold cyan"),
        ("m", "media-stage   预生成 / 核验 WOLFDLT1 v2 无损媒体 staging", "magenta"),
        ("d", "diagnose      环境体检与仓库隐私路径审计（release_audit --repo-scan）", "white"),
        ("n", "integrity     检测并修复 Windows Low Integrity 可执行文件", "dim"),
        ("r", "rayburst      配置/检测本地 RayBurst 下载加速", "cyan"),
        ("c", "config        修改并保存默认版本 / 数据根 / skip-build", "yellow"),
        ("p", "list          查看 profile 详情", "dim"),
        ("0", "返回主菜单", "dim"),
    ]
    _print_menu_items(ui, items)


def _pause_return() -> bool:
    try:
        input("按 Enter 返回菜单（Ctrl+C 退出）...")
        return True
    except (EOFError, KeyboardInterrupt):
        return False


def _finish_run(
    base: Options, opts: Options, config: dict[str, object], local: Options, code: int
) -> tuple[Options, dict[str, object]]:
    h = host()
    if code == CANCELLED:
        print("已取消，未保存配置。")
    elif code == 0 and (local.dry_run or local.verify_only):
        print("预览完成。" if local.dry_run else "校验通过。")
    elif code == 0:
        print("完成。")
        config = {
            "version": local.version,
            "data_root": local.data_root,
            "skip_build": local.skip_build,
        }
        h.save_config(local)
        opts = replace(
            base,
            version=local.version,
            data_root=local.data_root,
            skip_build=local.skip_build,
            ios_ipa=local.ios_ipa,
            ios_out=local.ios_out,
            ios_font=local.ios_font,
            ios_ref=local.ios_ref,
        )
    else:
        print(f"失败，退出码 {code}。日志在 {h.rel(h.LOG_DIR)}。")
    return opts, config


def _single_platform_loop(
    ui: UI, base: Options, opts: Options, config: dict[str, object]
) -> tuple[Options, dict[str, object]]:
    h = host()
    pick_map = {
        "1": "windows",
        "2": "android",
        "3": "ios",
        "4": "ohos",
        "5": "linux-ci",
        "6": "macos-ci",
    }
    while True:
        _print_single_platform_menu(ui)
        try:
            choice = input("平台> ").strip().lower()
        except (EOFError, KeyboardInterrupt):
            return opts, config
        if choice in ("0", "b", "back", "q", "quit", "exit"):
            return opts, config
        profile_name = pick_map.get(choice)
        if profile_name is None:
            print("无效选择，请输入 1-6 或 0。")
            continue
        local = h.interactive_options(profile_name, opts, config)
        if local is None:
            continue
        code = h.run_profile(profile_name, local)
        opts, config = _finish_run(base, opts, config, local, code)
        if not _pause_return():
            return opts, config


def _advanced_menu_loop(
    ui: UI, base: Options, opts: Options, config: dict[str, object]
) -> tuple[Options, dict[str, object]]:
    h = host()
    menu_map = {
        "1": "windows",
        "2": "android",
        "3": "ios",
        "4": "ios-inject",
        "5": "cli",
        "6": "macos",
        "7": "linux",
        "8": "release-all",
        "9": "release-four",
        "h": "ohos",
        "l": "linux-ci",
        "x": "macos-ci",
        "s": "release-six",
        "t": "release",
        "a": "all",
        "m": "media-stage",
    }
    while True:
        _print_advanced_menu(ui)
        try:
            choice = input("高级> ").strip().lower()
        except (EOFError, KeyboardInterrupt):
            return opts, config
        if choice in ("0", "b", "back", "q", "quit", "exit"):
            return opts, config
        if choice in ("p", "list"):
            print_profile_table()
            continue
        if choice in ("c", "config"):
            opts = edit_config_interactive(opts)
            config = h.load_config()
            continue
        if choice in ("d", "diagnose"):
            code = h.run_deep_diagnostics(opts)
            print(f"体检退出码: {code}")
            if not _pause_return():
                return opts, config
            continue
        if choice in ("n", "integrity"):
            code = h.run_integrity_repair(opts)
            print(f"修复退出码: {code}")
            if not _pause_return():
                return opts, config
            continue
        if choice in ("r", "rayburst"):
            configure_rayburst_interactive()
            continue
        profile_name = menu_map.get(choice)
        if profile_name is None:
            print("无效选择，请输入菜单按键或 0 返回。")
            continue
        local = h.interactive_options(profile_name, opts, config)
        if local is None:
            continue
        if profile_name in MACROS:
            print()
            print(f"{profile_name} 选择平台: {', '.join(h.expand_profile(profile_name, local.platforms))}")
        code = h.run_profile(profile_name, local)
        opts, config = _finish_run(base, opts, config, local, code)
        if not _pause_return():
            return opts, config


def interactive_loop(base: Options) -> int:
    h = host()
    ui = UI()
    config = h.load_config()
    opts = replace(base)
    while True:
        env_info = h.collect_environment(opts)
        h.print_menu(ui, opts, env_info)
        try:
            choice = input("选择 [1]> ").strip().lower()
        except EOFError:
            print()
            return 0
        except KeyboardInterrupt:
            print("\n已取消。")
            return 130
        if choice == "":
            choice = "1"
        if choice in ("0", "q", "quit", "exit"):
            return 0
        if choice == "2":
            opts, config = _single_platform_loop(ui, base, opts, config)
            continue
        if choice == "3":
            code = h.run_six_matrix_audit(opts)
            print(f"校验退出码: {code}")
            if (
                not opts.dry_run
                and h.platform.system() == "Windows"
                and (h.WORK_OUT / "dist").is_dir()
                and prompt_yes("是否在资源管理器中打开 work/out/dist？", False)
            ):
                os.startfile(str(h.WORK_OUT / "dist"))  # type: ignore[attr-defined]
            continue
        if choice == "4":
            ver = prompt("新版本号", opts.version)
            if h.is_valid_version(ver):
                opts = replace(opts, version=ver)
                h.save_config(opts)
                config = h.load_config()
                print(f"版本号已更新并保存: {ver}")
            else:
                print(f"WARN: 忽略无效版本号 {ver!r}")
            continue
        if choice == "5":
            opts, config = _advanced_menu_loop(ui, base, opts, config)
            continue
        if choice != "1":
            print("无效选择，请输入 1（默认）、2、3、4、5 或 0。")
            continue
        local = replace(opts, force=True, verify=True, reuse_latest=True, yes=False)
        selected = h.expand_profile("release-six", local.platforms)
        print()
        print(f"release-six v{local.version}  {' / '.join(selected)}")
        code = h.run_profile("release-six", local)
        opts, config = _finish_run(base, opts, config, local, code)
        if not _pause_return():
            return 0
