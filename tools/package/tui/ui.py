"""Terminal dashboard (rich or plain text), six-platform matrix, and prompts."""

from __future__ import annotations

import getpass
import os
import sys
from dataclasses import replace
from typing import Any, Sequence

import artifact_verify
import ios_actions
import linux_actions
import macos_actions

from . import host
from .matrix import PlatformStatus, detect_sha_mismatch, inspect_six_matrix
from .model import (
    DEFAULT_DATA_ROOT,
    MACROS,
    PROFILES,
    SIX_PLATFORMS,
    Options,
    fmt_mib,
)

try:
    from rich import box
    from rich.console import Console
    from rich.markup import escape as rich_escape
    from rich.panel import Panel
    from rich.rule import Rule
    from rich.table import Table

    HAS_RICH = True
except ImportError:  # pragma: no cover - graceful fallback without rich
    HAS_RICH = False
    Console = None  # type: ignore[assignment]
    box = None  # type: ignore[assignment]
    Panel = None  # type: ignore[assignment]
    Rule = None  # type: ignore[assignment]
    Table = None  # type: ignore[assignment]

    def rich_escape(text: str) -> str:  # type: ignore[misc]
        return text


class UI:
    """Thin wrapper over optional ``rich`` console with plain-text fallback."""

    def __init__(self) -> None:
        self.console = (
            Console() if HAS_RICH and sys.stdout.isatty() else None
        )

    def rule(self, title: str = "") -> None:
        if self.console:
            self.console.print(Rule(rich_escape(title)))
        elif title:
            print(f"\n---- {title} ----")
        else:
            print("-" * 72)

    def print(self, message: str = "", style: str = "") -> None:
        if self.console:
            text = rich_escape(message)
            self.console.print(f"[{style}]{text}[/{style}]" if style else text)
        else:
            print(message)


def _delta_summary_text(delta: dict[str, Any]) -> str:
    state = delta["state"]
    if state == "v2":
        src = int(delta["source_bytes"])
        staged = int(delta["staged_bytes"])
        pct = 0.0 if src == 0 else 100.0 * (1.0 - staged / src)
        modes = delta.get("modes") or {}
        return (
            f"v2 就绪 ({delta['entries']} 条, {fmt_mib(staged)} / {fmt_mib(src)}, "
            f"-{pct:.1f}%, full={modes.get('full', 0)} m1={modes.get('mode1', 0)} "
            f"m2={modes.get('mode2', 0)} m3={modes.get('mode3', 0)} depth<={delta['max_depth']})"
        )
    if state == "legacy":
        staged = int(delta.get("staged_bytes") or 0)
        extra = f", {fmt_mib(staged)}" if staged else ""
        return f"旧版缓存{extra}（不复用，构建时按 v2 重建）"
    return "未生成（构建 windows/android 时生成，或执行 media-stage）"


def _rayburst_summary_text(info: dict[str, Any]) -> str:
    if not info.get("enabled", True):
        return "已禁用（--no-rayburst / LWSMF_NO_RAYBURST）"
    if info.get("source") == "invalid":
        return f"配置无效（{info.get('detail') or 'unknown'}）→ 回退内置 HTTP"
    if not info.get("configured"):
        return (
            "未配置密钥（回退内置 HTTP；可设置 RAYBURST_SECRET 或 "
            "work/out/rayburst.json）"
        )
    if str(info.get("detail") or "").startswith("not probed"):
        return (
            f"已配置（source={info.get('source') or '-'}；dry-run 未探测，"
            "实际运行将优先使用）"
        )
    if info.get("reachable"):
        return (
            f"就绪 ({info.get('detail') or 'ok'}) | "
            f"source={info.get('source') or '-'} | "
            f"保存目录={info.get('download_dir') or '-'}"
        )
    return f"不可用（{info.get('detail') or 'unknown'}）→ 回退内置 HTTP"


def print_environment(opts: Options, env_info: dict[str, Any] | None = None) -> None:
    h = host()
    env = env_info or h.collect_environment(opts)
    delta = env["delta"]
    pak = env["pak"]
    github = env.get("github") or {}
    auth_sources = github.get("auth") or []
    github_text = "预览不探测凭据" if opts.dry_run else ("已配置" if auth_sources else "无凭据")
    docker = env.get("docker") if isinstance(env.get("docker"), dict) else {}
    ohos = env.get("ohos") if isinstance(env.get("ohos"), dict) else {}
    workflows = env.get("workflows") if isinstance(env.get("workflows"), dict) else {}

    print(f"版本      : {opts.version}")
    print(f"主机      : {h.platform.system()} {h.platform.machine()}")
    print(f"Python    : {h.platform.python_version()}")
    print(f"Pillow    : {env['pillow'] or '未安装（无损媒体打包必需）'}")
    for label, key in (
        ("Bash", "bash"), ("NSIS（可选）", "nsis_ok"),
        ("Android SDK", "android_sdk"), ("JDK", "jdk"), ("NDK", "ndk_dir"),
    ):
        print(f"{label}: {'OK' if env.get(key) else '未就绪'}")
    signing_text = "预览不读取凭据" if opts.dry_run else (
        "就绪" if env.get("android_release_signing") else "未就绪"
    )
    print(f"Android 签名: {signing_text}")
    print(
        "Rust 目标 : aarch64-linux-android="
        + (
            "OK" if env.get("rust_android_target") is True
            else "未安装" if env.get("rust_android_target") is False
            else "未知（rustc 未找到）"
        )
        + " | aarch64-unknown-linux-ohos="
        + (
            "OK" if ohos.get("rust_target") is True
            else "未安装" if ohos.get("rust_target") is False
            else "未知"
        )
    )
    print(f"OHOS CLT  : {'OK' if ohos.get('sdk_dir') else '未就绪'} | hvigor={'OK' if ohos.get('hvigor_ok') else '未就绪'}")
    print(f"Docker    : {docker.get('detail') or '未知'}")
    print(
        f"Actions   : ios={'OK' if workflows.get('ios') else '缺失'}"
        f" | linux={'OK' if workflows.get('linux') else '缺失'}"
        f" | macos={'OK' if workflows.get('macos') else '缺失'}"
        f" | 凭据={github_text}"
    )
    rayburst = env.get("rayburst")
    print(
        "RayBurst  : "
        + (_rayburst_summary_text(rayburst) if isinstance(rayburst, dict) else "未知")
    )
    print(f"iOS 字体  : {'已配置' if env.get('ios_font') else '系统字体'}")
    print(f"数据根    : [{'OK' if env['data_ok'] else '缺失 BasicData'}]")
    print(f"媒体 v2   : {_delta_summary_text(delta)}")
    if pak.get("windows_exists"):
        stale = " [警告: 早于当前 v2 staging]" if pak.get("windows_stale_vs_v2") else ""
        print(f"Win pak   : {h.rel(pak['windows_pak'])} ({fmt_mib(pak['windows_bytes'])}){stale}")
    if pak.get("android_exists"):
        stale = " [警告: 早于当前 v2 staging]" if pak.get("android_stale_vs_v2") else ""
        print(f"And pak   : {h.rel(pak['android_pak'])} ({fmt_mib(pak['android_bytes'])}){stale}")
    print(f"日志目录  : {h.rel(h.LOG_DIR)}")


def render_six_matrix(ui: UI, rows: Sequence[PlatformStatus]) -> None:
    mismatch = detect_sha_mismatch(rows)
    if not ui.console:
        print("  六端状态矩阵：")
        print(f"  {'平台':<10} {'渠道':<10} {'环境':<16} {'产物':<8} {'大小':>10}  {'SHA':<8} 说明")
        for r in rows:
            ready_tag = "OK" if r.ready else r.ready_detail
            size_tag = fmt_mib(r.size_bytes) if r.size_bytes else "-"
            sha_tag = r.git_sha[:7] if r.git_sha else "-"
            print(f"  {r.label:<10} {r.channel:<10} {ready_tag:<16} {r.state:<8} {size_tag:>10}  {sha_tag:<8} {r.kind_label}")
        if mismatch:
            print(f"  [WARN] 已有产物来自多个提交 SHA: {', '.join(mismatch)}")
        return

    table = Table(
        title="六端就绪度与产物矩阵",
        box=box.SIMPLE_HEAVY,
        expand=True,
        show_header=True,
        header_style="bold white",
    )
    table.add_column("平台", style="cyan", width=11)
    table.add_column("渠道", width=10)
    table.add_column("链路就绪", width=16)
    table.add_column("产物", width=9)
    table.add_column("大小", justify="right", width=12)
    table.add_column("SHA", width=9)
    table.add_column("类型 / 签名", overflow="fold")

    for r in rows:
        ready_cell = "[green]OK[/green]" if r.ready else f"[yellow]{rich_escape(r.ready_detail)}[/yellow]"
        if r.state == "OK":
            state_cell = "[bold green]OK[/bold green]"
        elif r.state == "BAD":
            state_cell = "[bold red]BAD[/bold red]"
        else:
            state_cell = "[dim]MISSING[/dim]"
        size_cell = fmt_mib(r.size_bytes) if r.size_bytes else "-"
        sha_cell = r.git_sha[:7] if r.git_sha else "-"
        table.add_row(r.label, r.channel, ready_cell, state_cell, size_cell, sha_cell, rich_escape(r.kind_label))
    ui.console.print(table)
    if mismatch:
        ui.print(f"提示：当前 dist 产物来自多个提交 SHA（{', '.join(mismatch)}），正式发布前请统一重打。", "yellow")


def render_dashboard(ui: UI, opts: Options, env: dict[str, Any]) -> None:
    git_info = env["git"]
    delta = env["delta"]
    pak = env["pak"]
    github = env.get("github") or {}
    auth_sources = github.get("auth") or []
    rayburst = env.get("rayburst") if isinstance(env.get("rayburst"), dict) else {}
    docker = env.get("docker") if isinstance(env.get("docker"), dict) else {}
    rb_tag = (
        "OFF" if not rayburst.get("enabled", True)
        else ("RayBurst" if rayburst.get("reachable") else "HTTP")
    )
    pak_tag = (
        f"Win={fmt_mib(pak['windows_bytes'])}" if pak.get("windows_exists")
        else (f"And={fmt_mib(pak['android_bytes'])}" if pak.get("android_exists") else "按需构建")
    )
    summary_line = (
        f"v{opts.version} | {git_info['branch']}@{git_info['commit']}"
        + (f" ({git_info['dirty']} 未提交)" if git_info["dirty"] else " (干净)")
        + f" | Data={'OK' if env['data_ok'] else '缺失'}"
        + f" | 媒体v2={'OK' if delta['state'] == 'v2' else '待生成'} ({pak_tag})"
        + f" | Actions={'OK' if (github.get('repo') and auth_sources) else '异常'}/{rb_tag}"
        + f" | Docker={'OK' if docker.get('daemon') else 'OFF'}"
    )
    rows = inspect_six_matrix(opts, env, verify_hashes=False)

    if not ui.console:
        print()
        print("=" * 76)
        print(" 妹！生活 ～単色～ · 纯 Rust 壳六端发包控制台")
        print(f"  {summary_line}")
        print("-" * 76)
        render_six_matrix(ui, rows)
        print("=" * 76)
        return

    ui.console.print(Panel(
        f"[bold cyan]妹！生活 ～単色～ · 纯 Rust 壳六端发包控制台[/bold cyan]\n{rich_escape(summary_line)}",
        box=box.ROUNDED,
    ))
    render_six_matrix(ui, rows)


def print_profile_table() -> None:
    print("可用的打包 profile：")
    print()
    for profile in PROFILES.values():
        flags = ["需要 Data"] if profile.needs_data else []
        suffix = f" [{', '.join(flags)}]" if flags else ""
        print(f"  {profile.name:<13} {profile.title}{suffix}")
        print(f"  {'':<13} {profile.summary}")
        print(f"  {'':<13} 脚本: {profile.script}")
        print()
    print("宏与检查：")
    print(f"  release-six   {' + '.join(SIX_PLATFORMS)}（Windows 一机六端，可配 --platforms / --reuse-latest）")
    print("  release       windows + android + ios（一键三端，自动复用 media.pak 并跑 release_audit）")
    print("  release-four  Windows 上核验并复用同提交 Linux 双包，再构建三端并严格校验四端（含 NSIS）")
    print("  release-all   Windows 上先校验并复用 macos + linux，再执行 release，最终严格校验五端")
    print("  harmony       ohos 别名（HarmonyOS NEXT arm64 未签名 HAP）")
    print("  all           cli + windows + android + ios")
    print("  --matrix      输出六端就绪度与产物矩阵")
    print("  --verify-only 仅严格校验所选 profile，不构建、不派发 Actions")
    print("  verify        检查已存在产物的结构、大小、SHA-256 与 release_audit")


def _print_menu_items(ui: UI, items: Sequence[tuple[str, str, str]]) -> None:
    if ui.console:
        table = Table(box=box.SIMPLE, show_header=False, pad_edge=False)
        table.add_column("Key", style="bold", width=5)
        table.add_column("Action")
        for key, desc, style in items:
            table.add_row(rich_escape(f"[{key}]"), f"[{style}]{rich_escape(desc)}[/{style}]")
        ui.console.print(table)
    else:
        for key, desc, _ in items:
            print(f"  {key}) {desc}")
        print("=" * 76)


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


def _read_masked_secret_win32(prompt_text: str) -> str:
    import msvcrt

    sys.stdout.write(f"{prompt_text}: ")
    sys.stdout.flush()
    buf: list[str] = []
    while True:
        ch = msvcrt.getwch()
        if ch in ("\r", "\n"):
            sys.stdout.write("\n")
            sys.stdout.flush()
            return "".join(buf).strip()
        if ch in ("\x08", "\x7f"):
            if buf:
                buf.pop()
                sys.stdout.write("\b \b")
                sys.stdout.flush()
            continue
        if ch == "\x03":
            sys.stdout.write("\n")
            sys.stdout.flush()
            raise KeyboardInterrupt
        if ch in ("\x04", "\x1a"):
            sys.stdout.write("\n")
            sys.stdout.flush()
            return ""
        if ch in ("\x00", "\xe0"):
            msvcrt.getwch()
            continue
        if ord(ch) < 0x20:
            continue
        buf.append(ch)
        sys.stdout.write("*")
        sys.stdout.flush()


def prompt_secret(text: str) -> str:
    try:
        if os.name == "nt" and sys.stdin.isatty() and sys.stdout.isatty():
            return _read_masked_secret_win32(text)
        return getpass.getpass(f"{text}: ").strip()
    except (EOFError, OSError):
        return ""


def configure_rayburst_interactive() -> None:
    h = host()
    try:
        cfg = ios_actions.resolve_rayburst_config(h.REPO_ROOT)
    except ios_actions.IosActionsError as exc:
        print(f"WARN: 当前 RayBurst 配置无效: {exc}")
        return
    print()
    print("--- RayBurst 本地下载加速 ---")
    print("提示：填写 29100 RPC 密钥即可静默下载到目标目录；仅填 29110 扩展密钥时每次下载会弹出桌面确认窗。")
    print(f"当前状态: {_rayburst_summary_text(ios_actions.inspect_rayburst(h.REPO_ROOT))}")
    enabled = h.prompt_yes("启用 RayBurst 优先下载 GitHub Actions 产物？", cfg.enabled)
    secret = ""
    rpc_secret = ""
    download_dir = cfg.download_dir
    if enabled:
        rpc_secret = h.prompt_secret("RayBurst/Aria2 RPC 密钥（端口 29100，静默无弹窗推荐，留空保持现有设置）")
        secret = h.prompt_secret("RayBurst 扩展 API 密钥（端口 29110，可选备用，会弹桌面确认窗，留空保持现有设置）")
        download_dir = h.prompt("RayBurst 默认保存目录（用于定位产物，留空自动识别）", download_dir)
    try:
        saved = ios_actions.save_local_rayburst_config(
            h.REPO_ROOT,
            enabled=enabled, port=cfg.port, rpc_port=cfg.rpc_port,
            secret=secret, rpc_secret=rpc_secret, download_dir=download_dir,
        )
    except ios_actions.IosActionsError as exc:
        print(f"WARN: 保存 RayBurst 配置失败: {exc}")
        return
    info = ios_actions.inspect_rayburst(h.REPO_ROOT)
    print(f"已保存 {h.rel(saved)}：{_rayburst_summary_text(info)}")


def _choose_ios_ipa_interactive(opts: Options) -> str:
    h = host()
    discovered = h.discover_ios_engine_ipas(opts.version)
    default_ipa = opts.ios_ipa or (h.rel(discovered[0]) if discovered else "")
    if discovered:
        print("本地发现的候选 IPA：")
        for idx, cand in enumerate(discovered[:5], 1):
            print(f"  {idx}) {h.rel(cand)} ({fmt_mib(cand.stat().st_size)})")
    raw = prompt("engine-only IPA 路径（可输入序号或路径）", default_ipa)
    if raw.isdigit():
        pick = int(raw)
        if 1 <= pick <= min(len(discovered), 5):
            return h.rel(discovered[pick - 1])
    return raw


def interactive_options(
    profile_name: str, base: Options, config: dict[str, object]
) -> Options | None:
    h = host()
    opts = replace(base)
    opts.version = h.prompt("版本号", opts.version) or opts.version
    if profile_name in MACROS or (profile_name in PROFILES and PROFILES[profile_name].needs_data):
        opts.data_root = h.prompt("数据根", opts.data_root or DEFAULT_DATA_ROOT) or opts.data_root
    if profile_name == "release-six":
        picked = h.prompt("目标平台（留空=全部 6 端，或逗号分隔如 linux-ci,macos-ci）", opts.platforms)
        opts.platforms = picked
    names = h.expand_profile(profile_name, opts.platforms)
    if any(name in artifact_verify.DESKTOP for name in names):
        opts.verify_only = h.prompt_yes("仅严格校验已有产物（--verify-only）？", opts.verify_only)
    if profile_name in PROFILES or profile_name in MACROS:
        if profile_name not in {"ios-inject", "linux-ci", "macos-ci", "ohos"} and not opts.verify_only:
            opts.skip_build = h.prompt_yes(
                "复用已有编译产物（--skip-build）？",
                bool(config.get("skip_build", False)),
            )
    if "linux-ci" in names or "macos-ci" in names:
        opts.reuse_latest = h.prompt_yes("优先复用同提交已有成功的 Actions 二进制（--reuse-latest）？", True)
    if "macos" in names:
        opts.macos_sign = h.prompt("macOS 签名模式 unsigned / ad-hoc / developer-id", opts.macos_sign)
        opts.macos_build_number = h.prompt("macOS 构建号（留空按脚本推导）", opts.macos_build_number)
        opts.macos_notarize = opts.macos_sign == "developer-id" and h.prompt_yes(
            "要求 Apple 公证（原生打包时将提交 app 和 DMG）？", opts.macos_notarize
        )
    if "linux" in names:
        opts.linux_runtime_file = h.prompt("可信 Linux runtime 路径（留空沿用参数或环境变量）") or opts.linux_runtime_file
        if profile_name == "linux" and not opts.verify_only:
            opts.linux_appimagetool = h.prompt("本地 appimagetool 路径（留空沿用参数或环境变量）") or opts.linux_appimagetool
        if "windows" in names or opts.skip_build or opts.verify_only:
            opts.linux_binary = h.prompt("可信 wolf-shell 路径（旁需 build.json，留空沿用默认）") or opts.linux_binary
    if opts.verify_only:
        return opts
    if profile_name == "ios":
        opts.ios_ref = h.prompt("iOS Actions 触发分支/标签（留空=当前分支）", opts.ios_ref)
        opts.ios_run_id = h.prompt("复用已有 Actions run id（留空=新触发构建）", opts.ios_run_id)
        opts.ios_font = h.prompt("可选 CJK 字体路径（留空=自动探测 work/out/ios-fonts）", opts.ios_font)
        opts.force = h.prompt_yes("覆盖已存在的输出 IPA（--force）？", False)
    elif profile_name == "ios-inject":
        opts.ios_ipa = _choose_ios_ipa_interactive(opts)
        if not opts.ios_ipa:
            print("未提供 IPA，返回菜单。")
            return None
        opts.ios_out = h.prompt("输出 IPA 路径（留空=<输入>-full.ipa）", opts.ios_out)
        opts.ios_font = h.prompt("可选 CJK 字体路径（留空=自动探测 work/out/ios-fonts）", opts.ios_font)
        opts.force = h.prompt_yes("覆盖已存在的输出 IPA（--force）？", False)
    elif profile_name == "linux-ci":
        opts.skip_docker = h.prompt_yes("仅下载校验二进制、跳过 Docker 封装（--skip-docker）？", False)
    elif profile_name == "macos-ci":
        opts.skip_pack = h.prompt_yes("仅下载校验 Mach-O、跳过 .app.zip 封装（--skip-pack）？", False)
    elif profile_name not in ("verify", *artifact_verify.DESKTOP):
        opts.force = h.prompt_yes("覆盖已存在的输出目录/缓存（--force）？", False)
    opts.dry_run = base.dry_run or h.prompt_yes("只做预检 / dry-run？", False)
    return opts


def edit_config_interactive(opts: Options) -> Options:
    h = host()
    updated = replace(opts)
    ver = prompt("默认版本号", updated.version)
    if h.is_valid_version(ver):
        updated.version = ver
    else:
        print(f"WARN: 忽略无效版本号 {ver!r}")
    updated.data_root = prompt("默认数据根", updated.data_root)
    updated.skip_build = prompt_yes("默认开启 --skip-build？", updated.skip_build)
    h.save_config(updated)
    print(f"配置已保存到 {h.rel(h.CONFIG_PATH)}")
    return updated
