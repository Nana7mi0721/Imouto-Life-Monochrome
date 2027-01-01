"""CLI argument parser and ``main()`` entry point."""

from __future__ import annotations

import argparse
from dataclasses import replace
from typing import Sequence

from . import host
from .matrix import inspect_six_matrix
from .model import ALL_PROFILE_CHOICES, DEFAULT_DATA_ROOT, Options
from .ui import UI, print_profile_table, render_six_matrix


def parse_args(argv: Sequence[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Imouto! Life ～単色～ 纯 Rust 壳六端打包控制台（TUI + CLI）",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=(
            "无参数时进入交互菜单。\n"
            "示例:\n"
            "  python tools/package_tui.py --matrix\n"
            "  python tools/package_tui.py --list\n"
            "  python tools/package_tui.py --profile release-six --reuse-latest --dry-run\n"
            "  python tools/package_tui.py --profile release-six --platforms linux-ci,macos-ci --dry-run\n"
            "  python tools/package_tui.py --profile linux-ci --reuse-latest\n"
            "  python tools/package_tui.py --profile macos-ci --reuse-latest\n"
            "  python tools/package_tui.py --profile release --dry-run\n"
            "  python tools/package_tui.py --profile release-four --linux-runtime-file FILE --dry-run\n"
            "  python tools/package_tui.py --profile release-all --dry-run\n"
            "  python tools/package_tui.py --profile windows --skip-build --yes\n"
            "  python tools/package_tui.py --profile android --verify --yes\n"
            "  python tools/package_tui.py --profile ohos --dry-run\n"
            "  python tools/package_tui.py --profile ios --dry-run"
        ),
    )
    parser.add_argument("--list", action="store_true", help="列出 profile 并退出")
    parser.add_argument("--matrix", action="store_true", help="输出六端就绪度与产物矩阵并退出")
    parser.add_argument(
        "--profile",
        choices=ALL_PROFILE_CHOICES,
        help="要执行的 profile（不填则进入交互菜单）",
    )
    parser.add_argument("--version", default="", help="覆盖版本号")
    parser.add_argument("--data-root", default="", help=f"解包 Data 根（默认 {DEFAULT_DATA_ROOT}）")
    parser.add_argument("--platforms", default="", help="仅对 release-six 生效：逗号分隔的目标子集")
    parser.add_argument("--reuse-latest", action="store_true", help="linux-ci / macos-ci 优先复用同提交成功的 Actions run")
    parser.add_argument("--skip-docker", action="store_true", help="linux-ci 仅下载校验二进制，跳过 Docker 封装")
    parser.add_argument("--skip-pack", action="store_true", help="macos-ci 仅下载校验 Mach-O，跳过 .app.zip 封装")
    parser.add_argument("--skip-build", action="store_true", help="复用已有编译产物")
    parser.add_argument("--force", action="store_true", help="替换已有输出目录/文件")
    parser.add_argument("--dry-run", action="store_true", help="只打印命令并做预检")
    parser.add_argument("--yes", action="store_true", help="跳过执行前确认")
    parser.add_argument("--verify", action="store_true", help="构建后校验产物")
    parser.add_argument("--verify-only", action="store_true", help="仅严格校验所选平台及来源，不构建或派发")
    parser.add_argument("--macos-build-number", default="", help="CFBundleVersion，默认沿用原生脚本推导规则")
    parser.add_argument(
        "--macos-sign", choices=("unsigned", "ad-hoc", "developer-id"), default="unsigned",
        help="macOS 原生打包和校验使用同一签名模式",
    )
    parser.add_argument(
        "--macos-notarize", action="store_true",
        help="要求公证，原生打包时向 Apple 提交，需 --macos-sign developer-id",
    )
    parser.add_argument("--linux-appimagetool", "--appimagetool", help="原生 linux 本地工具路径，默认 APPIMAGETOOL")
    parser.add_argument("--linux-runtime-file", "--runtime-file", help="原生 linux 打包及审计用的可信 runtime")
    parser.add_argument("--linux-binary", "--linux-bin", help="原生 linux 复用可信 wolf-shell 和相邻 build.json")
    parser.add_argument("--no-pause", action="store_true", help="供 .bat 使用：结束后不暂停")
    parser.add_argument("--ios-ipa", default="", help="ios-inject 输入，须同时保留下载的 IPA 和对应的 .ipa.json")
    parser.add_argument("--ios-out", default="", help="iOS 输出路径，文件名须为 ImoutoLife-<version>-shell-ios-arm64-full.ipa")
    parser.add_argument(
        "--ios-font", default="",
        help="iOS 可选 CJK 字体（默认自动探测 work/out/ios-fonts/NotoSansCJKsc-Bold.otf）",
    )
    parser.add_argument(
        "--ios-ref", default="",
        help="ios profile 触发 GitHub Actions 的分支/标签（默认当前分支）",
    )
    parser.add_argument(
        "--ios-run-id", default="",
        help="复用本地记录中已核验的 iOS Actions run id，不触发新构建",
    )
    parser.add_argument(
        "--no-rayburst", action="store_true",
        help="Actions artifact 下载禁用 RayBurst，强制使用内置 HTTP",
    )
    return parser.parse_args(argv)


def main(argv: Sequence[str] | None = None) -> int:
    h = host()
    args = parse_args(argv)
    config = h.load_config()
    version = args.version or str(config.get("version") or h.workspace_version())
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
        ios_ref=str(args.ios_ref),
        ios_run_id=str(args.ios_run_id),
        no_rayburst=bool(args.no_rayburst),
        verify_only=args.verify_only,
        macos_build_number=args.macos_build_number,
        macos_sign=args.macos_sign,
        macos_notarize=args.macos_notarize,
        linux_appimagetool=args.linux_appimagetool,
        linux_runtime_file=args.linux_runtime_file,
        linux_binary=args.linux_binary,
        reuse_latest=bool(args.reuse_latest),
        skip_docker=bool(args.skip_docker),
        skip_pack=bool(args.skip_pack),
        platforms=str(args.platforms),
    )

    if args.matrix:
        env = h.collect_environment(replace(opts, dry_run=bool(args.dry_run)))
        render_six_matrix(UI(), inspect_six_matrix(opts, env, verify_hashes=bool(args.verify)))
        return 0
    if args.list:
        h.print_environment(replace(opts, dry_run=True))
        print()
        print_profile_table()
        return 0
    if args.profile is None:
        if args.verify_only:
            print("ERROR: --verify-only 必须指定 --profile")
            return 2
        if args.verify:
            return h.run_profile("verify", opts)
        return h.interactive_loop(opts)
    try:
        return h.run_profile(args.profile, opts)
    except KeyboardInterrupt:
        print("\n已中断。")
        return 130
