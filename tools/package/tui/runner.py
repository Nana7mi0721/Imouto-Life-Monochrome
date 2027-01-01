"""Command execution, failure diagnostics, profile orchestration and maintenance."""

from __future__ import annotations

import contextlib
import json
import os
import re
import signal
import subprocess
import uuid
from dataclasses import replace
from pathlib import Path
from typing import Any, Sequence

import artifact_verify
import build_manifest
import ios_actions
import linux_bundle
import macos_bundle

from . import host
from .model import CANCELLED, Command, Options, _safe_message, manifest_platform


def _kill_process_tree(proc: subprocess.Popen[str]) -> None:
    if proc.poll() is not None:
        return
    if host().platform.system() == "Windows":
        subprocess.run(
            ["taskkill", "/F", "/T", "/PID", str(proc.pid)],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            check=False,
        )
    else:
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except (ProcessLookupError, PermissionError):
            proc.kill()


def extract_failure_diagnostics(log_text: str, max_lines: int = 12) -> list[str]:
    """Extract the most actionable root-cause lines from a failed build log."""
    raw_lines = [line.rstrip() for line in log_text.splitlines()]
    non_empty = [line for line in raw_lines if line.strip()]
    if not non_empty:
        return []

    for idx, line in enumerate(raw_lines):
        if "FAILURE: Build failed with an exception." in line or "* What went wrong:" in line:
            block = [ln for ln in raw_lines[idx : idx + 12] if ln.strip()]
            return block[:max_lines]

    patterns = (
        r"\bError:\s",
        r"\berror:\s",
        r"\berror\[E\d+\]",
        r"\bERROR:\s",
        r"Can't read",
        r"Access (?:is )?denied",
        r"PermissionError",
        r"Android NDK was not found",
        r"not found",
        r"Keystore was tampered with",
        r"\b(?:apksigner|jarsigner|zipalign|aapt2)\b.*(?:error|fail|exception|invalid|unable)",
        r"Traceback \(most recent call last\):",
        r"\bFAILED\b",
        r"FAIL\b",
    )
    compiled = re.compile("|".join(patterns), re.IGNORECASE)
    matched = [line for line in non_empty if compiled.search(line)]
    if matched:
        return matched[-max_lines:]
    return non_empty[-max_lines:]


def _pending_ios_run_path(version: str) -> Path:
    return host().WORK_OUT / "ios-actions" / f"pending-run-{version}-{uuid.uuid4().hex}.json"


def _build_ios_dispatch_command(opts: Options, run_id_out: Path) -> Command:
    h = host()
    args = [
        h.sys.executable,
        str(h.REPO_ROOT / "tools/package/ios_actions.py"),
        "--version", opts.version,
        "--dispatch-only",
        "--run-id-out", str(run_id_out),
        *h._ios_identity_args(opts),
    ]
    if opts.ios_ref:
        args.extend(["--ref", opts.ios_ref])
    if opts.dry_run:
        args.append("--dry-run")
    return Command(
        "ios-actions-dispatch",
        "提前并行触发 GitHub Actions iOS shell 构建",
        args,
        native_dry_run=bool(opts.dry_run),
    )


def run_command(command: Command, session: str) -> int:
    h = host()
    h.LOG_DIR.mkdir(parents=True, exist_ok=True)
    log_path = h.LOG_DIR / f"{session}-{command.profile}.log"
    print()
    print(f"==> [{command.profile}] {command.label}")
    print(f"    $ {h.format_command(command.argv)}")
    print(f"    日志: {h.rel(log_path)}")
    env = os.environ.copy()
    env.setdefault("PYTHONUTF8", "1")
    env.setdefault("PYTHONIOENCODING", "utf-8")
    python_bin = h.to_posix_path(h.sys.executable)
    env["PYTHON_BIN"] = python_bin
    env["PYTHON"] = python_bin
    if command.source_id:
        env["IMOUTO_BUILD_ID"] = command.source_id
        env.pop("IMOUTO_PACKAGE_ID", None)
    if command.identity:
        env["IMOUTO_BUILD_ID"] = command.identity.source_id
        env["IMOUTO_PACKAGE_ID"] = command.identity.package_id(command.profile)
    if command.profile == "windows":
        makensis = h.find_makensis()
        if makensis:
            env.setdefault("MAKENSIS_BIN", makensis)
    if command.profile == "android":
        ndk_dir, _ = h.find_android_ndk()
        if ndk_dir:
            env.setdefault("ANDROID_NDK_HOME", str(ndk_dir))
        signing = h.load_android_release_signing()
        if signing is not None:
            env.setdefault("IMOUTO_KEYSTORE_FILE", signing["path"])
            env.setdefault("IMOUTO_KEY_ALIAS", signing["user"])
            env.setdefault("IMOUTO_KEYSTORE_PASSWORD", signing["password"])
            env.setdefault(
                "IMOUTO_KEY_PASSWORD",
                signing.get("key_password") or signing["password"],
            )

    sensitive = {
        env.get(key)
        for key in (
            "IMOUTO_KEYSTORE_FILE", "IMOUTO_KEY_ALIAS", "IMOUTO_KEYSTORE_PASSWORD",
            "IMOUTO_KEY_PASSWORD", "GITHUB_TOKEN", "GH_TOKEN", "RAYBURST_SECRET",
            "LWSMF_RAYBURST_SECRET", "LWSMF_RAYBURST_RPC_SECRET", "RAYBURST_RPC_SECRET",
        )
    }
    sensitive.update(
        value
        for flag, value in zip(command.argv, command.argv[1:])
        if flag in ("--appimagetool", "--runtime-file", "--bin", "--data-root", "--request-id")
    )
    sensitive.discard(None)
    sensitive.discard("")
    popen_kwargs: dict[str, Any] = {}
    if h.platform.system() != "Windows":
        popen_kwargs["start_new_session"] = True

    process: subprocess.Popen[str] | None = None
    captured_lines: list[str] = []
    try:
        with log_path.open("w", encoding="utf-8", errors="replace") as log:
            log.write(f"$ {h.format_command(command.argv)}\n")
            log.flush()
            process = h.subprocess.Popen(
                command.argv,
                cwd=str(h.REPO_ROOT),
                env=env,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                text=True,
                encoding="utf-8",
                errors="replace",
                bufsize=1,
                **popen_kwargs,
            )
            assert process.stdout is not None
            for line in process.stdout:
                line = _safe_message(line)
                for value in sensitive:
                    line = line.replace(value, "<已隐藏>")
                print(line, end="")
                log.write(line)
                captured_lines.append(line)
            code = process.wait()
    except FileNotFoundError:
        print("ERROR: 找不到打包命令或工作目录")
        return 127
    except KeyboardInterrupt:
        if process is not None and process.poll() is None:
            process.terminate()
            try:
                process.wait(timeout=3.0)
            except subprocess.TimeoutExpired:
                _kill_process_tree(process)
        print("\n已中断。")
        return 130
    if code == 0:
        print(f"==> [{command.profile}] 完成")
    else:
        print(f"==> [{command.profile}] 失败，退出码 {code}")
        diag = extract_failure_diagnostics("".join(captured_lines))
        if diag:
            print("---- 失败摘要 ----")
            for line in diag:
                print(f"  {line}")
            print("------------------")
        print(f"    日志: {h.rel(log_path)}")
    return code


def _check_desktop_options(names: Sequence[str], opts: Options) -> None:
    h = host()
    if not h.is_valid_version(opts.version):
        raise ValueError("无效版本号")
    if "macos" in names:
        if (
            opts.macos_sign not in ("unsigned", "ad-hoc", "developer-id")
            or opts.macos_notarize
            and opts.macos_sign != "developer-id"
        ):
            raise ValueError("--macos-notarize 需要 --macos-sign developer-id")
        if opts.macos_build_number and not macos_bundle.valid_number(str(opts.macos_build_number)):
            raise ValueError("--macos-build-number 必须是 1 到 2100000000 的整数")
        artifact_verify.macos_options(opts)
    if "linux" in names:
        linux_bundle.audit_image()
        if not re.fullmatch(linux_bundle.VERSION, opts.version):
            raise ValueError("Linux 版本须为 X.Y.Z 或 X.Y.Z-rcN")
        artifact_verify.linux_input(opts, "runtime_file", h.REPO_ROOT)
        if "windows" not in names and not opts.verify_only:
            artifact_verify.linux_input(opts, "appimagetool", h.REPO_ROOT)
        if opts.linux_binary is not None:
            h._desktop_binary("linux", opts)


def run_profile(name: str, opts: Options) -> int:
    h = host()
    try:
        names = h.expand_profile(name, opts.platforms)
    except ValueError as exc:
        print(f"ERROR: {_safe_message(str(exc))}")
        return 2
    reuse = h.reused_desktops(names)
    build_targets = [p for p in names if p not in reuse]
    platforms: list[str] = []
    for p in build_targets:
        if (p == "linux-ci" and opts.skip_docker) or (p == "macos-ci" and opts.skip_pack):
            continue
        mp = manifest_platform(p)
        if mp and mp in build_manifest.ARCH and mp not in platforms:
            platforms.append(mp)
    try:
        if opts.verify_only and (name in {"verify", "media-stage"} or opts.dry_run):
            print("ERROR: --verify-only 需要具体产物或宏，不能与 --dry-run 同用")
            return 2
        _check_desktop_options(names, opts)
        if name == "verify":
            return h.run_verify_all(opts)
        if opts.verify_only:
            strict_names = [p for p in names if p not in {"linux-ci", "macos-ci"}]
            code = h.verify_many(strict_names, opts, strict=True) if strict_names else 0
            ci_names = [p for p in names if p in {"linux-ci", "macos-ci"}]
            if ci_names:
                code |= h.run_six_matrix_audit(opts, only=ci_names)
                code |= h._verify_manifest(ci_names, opts, strict=True)
            return code
        if not platforms:
            if name in artifact_verify.DESKTOP:
                opts = replace(opts, source_sha=build_manifest.git_sha(h.REPO_ROOT, clean=False))
            return _run_profile(name, opts)
        lock = contextlib.nullcontext() if opts.dry_run else build_manifest.package_lock(h.REPO_ROOT)
        with lock:
            plan_kwargs: dict[str, Any] = {"dry_run": opts.dry_run}
            if "macos" in platforms and opts.macos_build_number:
                plan_kwargs["overrides"] = {"macos": int(opts.macos_build_number)}
            identity = build_manifest.plan(h.REPO_ROOT, opts.version, platforms, **plan_kwargs)
            if "ios" in platforms and opts.ios_out and h.user_path(opts.ios_out).name != identity.filename("ios"):
                raise build_manifest.ManifestError(f"iOS 输出文件名应为 {identity.filename('ios')}")
            request_id = opts.ios_request_id
            if "ios" in platforms and not opts.ios_run_id and name != "ios-inject":
                request_id = request_id or uuid.uuid4().hex
            print(f"候选包 {identity.version} | Git {identity.git_sha} | 构建号 {identity.numbers}")
            return _run_profile(
                name,
                replace(opts, identity=identity, source_sha=identity.git_sha, ios_request_id=request_id),
            )
    except (ValueError, ios_actions.IosActionsError) as exc:
        print(f"ERROR: 构建身份或输入校验失败，{_safe_message(str(exc))}")
        return 2
    except OSError:
        print("ERROR: 无法读取或写入打包文件，请检查路径和权限。")
        return 2


def _run_profile(name: str, opts: Options) -> int:
    h = host()
    selected = h.expand_profile(name, opts.platforms)
    reuse = h.reused_desktops(selected)
    profile_names = [p for p in selected if p not in reuse]
    if not profile_names:
        print(f"unknown profile: {name}")
        return 2
    bash = h.find_bash()
    if bash is None:
        print("ERROR: 未找到 bash。")
        return 2

    commands: list[Command] = []
    for profile_name in profile_names:
        built = h.build_commands(profile_name, opts, bash)
        if built is None:
            return 2
        commands.extend(built)
    if not commands:
        return 2

    if name in artifact_verify.DESKTOP or reuse:
        print(f"候选来源 {artifact_verify.source_sha(opts, h.REPO_ROOT)} | 版本 {opts.version}")
    else:
        h.print_environment(opts)
    if name != "media-stage":
        h._print_candidate_plan(selected, opts, reuse=reuse)
    will_reuse_later = (
        len(profile_names) > 1
        and "windows" in profile_names
        and ("android" in profile_names or "ios" in profile_names or "ohos" in profile_names)
        and h.find_reusable_media_pak(opts.version, opts) is None
    )
    h.print_plan(commands, dynamic_media_hint=will_reuse_later)
    errors, _ = h.preflight(selected, opts, for_dry_run=opts.dry_run)
    if errors and not opts.dry_run:
        print()
        print("预检失败，未执行打包。")
        return 2

    if opts.dry_run:
        print("dry-run 仅预览计划和依赖，未执行脚本、远程构建或产物审计。")
        return 0

    if reuse and h.verify_many(reuse, opts, strict=True):
        print(f"{' / '.join(reuse)} 复用校验失败，未触发 Actions 或构建。")
        return 1

    if not opts.yes:
        if not h.sys.stdin.isatty():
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
            return CANCELLED

    h.save_config(opts)
    session = h.time.strftime("%Y%m%d-%H%M%S")
    run_opts = replace(opts)
    if opts.identity:
        run_opts.batch = build_manifest.Batch(
            h.REPO_ROOT, opts.identity, h.resolve_data_root(opts.data_root), h.find_ios_font(opts)
        )
    if (
        len(profile_names) > 1
        and "ios" in profile_names
        and not run_opts.ios_run_id
    ):
        run_id_out = _pending_ios_run_path(run_opts.version)
        run_id_out.unlink(missing_ok=True)
        dispatch_cmd = _build_ios_dispatch_command(run_opts, run_id_out)
        code = h.run_command(dispatch_cmd, session)
        if code != 0:
            return code
        try:
            payload = json.loads(run_id_out.read_text(encoding="utf-8"))
            if (
                not isinstance(payload, dict)
                or type(payload.get("run_id")) is not int
                or payload["run_id"] <= 0
                or payload.get("request_id") != run_opts.ios_request_id
                or payload.get("version") != run_opts.version
                or payload.get("head_sha") != run_opts.identity.git_sha
                or payload.get("build_number") != run_opts.identity.numbers["ios"]
            ):
                raise ValueError
        except (OSError, ValueError):
            print("ERROR: 未得到与本次请求匹配的 iOS 运行记录，停止打包。")
            return 2
        run_opts.ios_run_id = str(payload["run_id"])
        print(f"==> 已并行触发 iOS Actions run_id={run_opts.ios_run_id}，继续本地构建。")

    failed_profiles: list[tuple[str, int]] = []
    succeeded_profiles: list[str] = []
    interactive_batch = len(profile_names) > 1 and not opts.yes and h.sys.stdin.isatty()
    for idx, profile_name in enumerate(profile_names):
        step_commands = h.build_commands(profile_name, run_opts, bash)
        step_failed_code: int | None = None
        receipt = None
        if step_commands is None:
            step_failed_code = 2
        else:
            for command in step_commands:
                if command.engine is not None and run_opts.batch:
                    if not command.media or not run_opts.batch.permits_cached_media(command.media):
                        raise build_manifest.ManifestError("iOS 媒体与当前源数据不符，请重新暂存 Windows 数据")
                    receipt = ios_actions.verify_receipt(
                        command.engine, run_opts.identity,
                        run_id=run_opts.ios_run_id, request_id=run_opts.ios_request_id,
                        ref=run_opts.ios_ref,
                    )
                code = h.run_command(command, session)
                if code != 0:
                    step_failed_code = code
                    break
        if step_failed_code is not None:
            if (
                step_failed_code != 130
                and interactive_batch
                and idx < len(profile_names) - 1
            ):
                print(f"==> [{profile_name}] 失败（exit={step_failed_code}）。")
                if h.prompt_yes(
                    f"[{profile_name}] 失败（exit={step_failed_code}），是否继续执行剩余平台？",
                    default=False,
                ):
                    failed_profiles.append((profile_name, step_failed_code))
                    continue
            return step_failed_code
        platform_name = manifest_platform(profile_name)
        skip_record = (
            (profile_name == "linux-ci" and run_opts.skip_docker)
            or (profile_name == "macos-ci" and run_opts.skip_pack)
        )
        if run_opts.batch and platform_name and platform_name in build_manifest.ARCH and not skip_record:
            output = h._candidate_path(profile_name, run_opts)
            command = step_commands[-1]
            if platform_name in build_manifest.MEDIA_PAK_PLATFORMS and not command.media:
                raise build_manifest.ManifestError(f"{platform_name} 缺少媒体来源")
            run_opts.batch.record(
                platform_name, output, command.media,
                installer="--nsis" in command.argv, receipt=receipt,
            )
            print(f"==> [{platform_name}] 构建清单 {h.rel(run_opts.batch.path)}")
            if platform_name == "ios":
                sums = h.write_ios_checksums(output)
                print(f"==> [ios] 校验和已更新: {h.rel(sums)}")
        succeeded_profiles.append(profile_name)

    verify_failures = 0
    if (run_opts.verify or name in {"release", "release-six"} or reuse or name in artifact_verify.DESKTOP) and succeeded_profiles:
        strict_list = [p for p in [*succeeded_profiles, *reuse] if p not in {"linux-ci", "macos-ci"}]
        if strict_list:
            verify_failures |= h.verify_many(strict_list, run_opts, strict=True)
        ci_list = [
            p for p in succeeded_profiles
            if (p == "linux-ci" and not run_opts.skip_docker)
            or (p == "macos-ci" and not run_opts.skip_pack)
        ]
        if ci_list:
            verify_failures |= h.run_six_matrix_audit(run_opts, only=ci_list)
            verify_failures |= h._verify_manifest(ci_list, run_opts, strict=True)
    if failed_profiles:
        summary = ", ".join(f"{pname}(exit={code})" for pname, code in failed_profiles)
        print(f"==> 以下平台构建失败: {summary}")
        return failed_profiles[0][1]
    if verify_failures:
        return 1
    return 0


def run_deep_diagnostics(opts: Options) -> int:
    h = host()
    print()
    print("==> 环境与仓库深度体检")
    h.print_environment(opts)
    audit_tool = h.REPO_ROOT / "tools/release_audit.py"
    if not audit_tool.is_file():
        print("WARN: tools/release_audit.py 不存在，跳过 --repo-scan")
        return 0
    print()
    print("==> 仓库隐私与路径审计 (release_audit --repo-scan)")
    proc = h.subprocess.run(
        [h.sys.executable, str(audit_tool), "--repo-scan"],
        cwd=str(h.REPO_ROOT),
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=False,
    )
    output = (proc.stdout or "") + (proc.stderr or "")
    for line in output.splitlines():
        if line.strip():
            print(f"  {line}")
    return proc.returncode


def run_integrity_repair(opts: Options) -> int:
    h = host()
    if h.platform.system() != "Windows":
        print("NTFS Low Integrity 修复仅适用于 Windows。")
        return 0
    bash = h.find_bash()
    fixer = h.REPO_ROOT / "tools/package/normalize_windows_integrity.sh"
    if not bash or not fixer.is_file():
        print("ERROR: 缺少 Git Bash 或 tools/package/normalize_windows_integrity.sh")
        return 2
    dist_root = h.REPO_ROOT / "dist"
    targets: list[Path] = []
    if dist_root.is_dir():
        targets.extend(sorted(dist_root.rglob("*.exe")))
    if not targets:
        print("dist 下没有找到 .exe 文件。")
        return 0
    low_targets = [p for p in targets if h.check_low_integrity(p)]
    if not low_targets:
        print(f"已检查 {len(targets)} 个 .exe，均已是 Medium/非 Low 完整性标签，无需修复。")
        return 0
    print(f"发现 {len(low_targets)} 个 Low IL 可执行文件：")
    for p in low_targets:
        print(f"  - {h.rel(p)}")
    cmd = Command(
        "integrity",
        "修复 Windows Low 完整性标签",
        [bash, h.to_posix_path(fixer), *(h.to_posix_path(p) for p in low_targets)],
        native_dry_run=False,
    )
    return h.run_command(cmd, h.time.strftime("%Y%m%d-%H%M%S"))
