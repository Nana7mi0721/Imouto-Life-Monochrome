#!/usr/bin/env python3
"""Release artifact specification and verification helpers for package_tui."""

from __future__ import annotations

import hashlib
import platform
import re
import shutil
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable, Iterable, Sequence

REPO_ROOT = Path(__file__).resolve().parent.parent.parent
MB = 1024.0 * 1024.0
CHECKSUM_RE = re.compile(r"^([0-9a-fA-F]{64}) (?: |\*)(.+)$")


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


def _default_rel(path: Path, repo_root: Path) -> str:
    try:
        return str(path.relative_to(repo_root))
    except ValueError:
        return str(path)


def archive_specs(
    profile_name: str,
    version: str,
    *,
    repo_root: Path | None = None,
) -> list[Artifact]:
    root = repo_root if repo_root is not None else REPO_ROOT
    dist = root / "work/out/dist"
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
    elif profile_name == "godot":
        base = dist / "godot" / version
        stem = f"ImoutoLife-{version}-windows-amd64"
        specs.extend(
            [
                Artifact(base / "Imouto Life.exe", "pe"),
                Artifact(base / "bin/wolf_gdext.dll", "pe"),
                Artifact(base / "Data/media.pak", "any"),
                Artifact(base / "README.txt", "text"),
                Artifact(base / "按键功能指引.txt", "text"),
                Artifact(base / "checksums.txt", "checksums"),
                Artifact(dist / "godot" / "SHA256SUMS.txt", "checksums"),
                Artifact(dist / "godot" / f"{stem}.zip", "zip", required=False),
                Artifact(
                    dist / "godot" / f"{stem}-setup.exe",
                    "pe",
                    required=False,
                ),
            ]
        )
    elif profile_name == "android":
        folders = ["android", "android-debug"]
        apk_name = f"ImoutoLife-{version}-android-arm64.apk"
        present = [
            folder
            for folder in folders
            if (dist / folder / version / apk_name).is_file()
        ]
        for folder in present or [folders[0]]:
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
    profile_names: Iterable[str],
    opts: Any,
    ios_output: Path | None = None,
    *,
    repo_root: Path | None = None,
    expected_ios_output_fn: Callable[..., Path] | None = None,
) -> list[Artifact]:
    root = repo_root if repo_root is not None else REPO_ROOT
    specs: list[Artifact] = []
    for name in profile_names:
        if name == "ios-inject":
            if ios_output is not None:
                target = ios_output
            elif expected_ios_output_fn is not None:
                target = expected_ios_output_fn(opts)
            else:
                raise ValueError("expected_ios_output_fn is required for ios-inject")
            specs.append(Artifact(target, "zip"))
        elif name == "ios" and opts.ios_out:
            if expected_ios_output_fn is None:
                raise ValueError("expected_ios_output_fn is required for custom ios_out")
            output = expected_ios_output_fn(opts, "ios")
            specs.append(Artifact(output, "zip"))
            specs.append(Artifact(output.parent / "SHA256SUMS.txt", "checksums"))
        else:
            specs.extend(archive_specs(name, opts.version, repo_root=root))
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


def check_low_integrity(path: Path) -> bool:
    if platform.system() != "Windows" or not path.is_file():
        return False
    icacls = shutil.which("icacls.exe") or shutil.which("icacls")
    if not icacls:
        return False
    try:
        proc = subprocess.run(
            [icacls, str(path)],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=5,
            check=False,
        )
        out = (proc.stdout or "") + "\n" + (proc.stderr or "")
        return bool(
            re.search(r"Low Mandatory Level|低强制级别|低完整性", out)
        )
    except Exception:
        return False


def verify_checksums(
    path: Path,
    summary: CheckSummary,
    *,
    repo_root: Path | None = None,
    rel_fn: Callable[[Path], str] | None = None,
) -> bool:
    root = repo_root if repo_root is not None else REPO_ROOT
    fmt_rel = rel_fn if rel_fn is not None else (lambda p: _default_rel(p, root))
    base = path.parent.resolve()
    ok = True
    try:
        lines = path.read_text(encoding="utf-8-sig", errors="replace").splitlines()
    except OSError as exc:
        print(f"  FAIL {fmt_rel(path)}: 无法读取校验和文件: {exc}")
        summary.failed += 1
        return False
    entries = 0
    for line_no, line in enumerate(lines, 1):
        line = line.rstrip()
        if not line or line.lstrip().startswith("#"):
            continue
        match = CHECKSUM_RE.match(line)
        if not match:
            print(f"  FAIL {fmt_rel(path)}:{line_no}: 无法解析校验和行")
            summary.failed += 1
            ok = False
            continue
        expected, name = match.groups()
        name = name.strip()
        if not name or Path(name).is_absolute() or ".." in Path(name).parts:
            print(f"  FAIL {fmt_rel(path)}:{line_no}: 非法路径 {name!r}")
            summary.failed += 1
            ok = False
            continue
        target = (base / name).resolve()
        if base != target and base not in target.parents:
            print(f"  FAIL {fmt_rel(path)}:{line_no}: 路径逃逸 {name!r}")
            summary.failed += 1
            ok = False
            continue
        if not target.is_file():
            print(f"  FAIL {fmt_rel(path)}:{line_no}: 缺少 {name}")
            summary.failed += 1
            ok = False
            continue
        try:
            actual = hash_file(target)
        except OSError as exc:
            print(f"  FAIL {fmt_rel(target)}: 无法读取: {exc}")
            summary.failed += 1
            ok = False
            continue
        summary.hashed += 1
        if actual.lower() != expected.lower():
            print(f"  FAIL {fmt_rel(target)}: SHA-256 不匹配")
            summary.failed += 1
            ok = False
        entries += 1
    if entries == 0:
        print(f"  WARN {fmt_rel(path)}: 没有校验和条目")
    else:
        print(f"  OK   {fmt_rel(path)} ({entries} 条)")
    return ok


def verify_specs(
    specs: Sequence[Artifact],
    strict: bool,
    *,
    repo_root: Path | None = None,
    rel_fn: Callable[[Path], str] | None = None,
) -> CheckSummary:
    root = repo_root if repo_root is not None else REPO_ROOT
    fmt_rel = rel_fn if rel_fn is not None else (lambda p: _default_rel(p, root))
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
            print(f"  {label} {fmt_rel(spec.path)}: 不存在")
            if spec.required and strict:
                summary.failed += 1
            continue
        if not spec.path.is_file():
            print(f"  FAIL {fmt_rel(spec.path)}: 不是普通文件")
            summary.failed += 1
            continue
        okay, detail = check_magic(spec.path, spec.kind)
        size_mib = spec.path.stat().st_size / MB
        if okay:
            il_note = ""
            if spec.kind == "pe" and spec.path.name.endswith("-setup.exe"):
                if check_low_integrity(spec.path):
                    il_note = " [WARN: Low IL]"
            print(f"  OK   {fmt_rel(spec.path)} ({size_mib:.1f} MiB){il_note}")
        else:
            print(f"  FAIL {fmt_rel(spec.path)} ({size_mib:.1f} MiB): {detail}")
            summary.failed += 1
    for path in checksum_files:
        if not path.exists():
            print(f"  MISS {fmt_rel(path)}: 校验和文件不存在")
            if strict:
                summary.failed += 1
            continue
        verify_checksums(path, summary, repo_root=root, rel_fn=fmt_rel)
    return summary


def run_release_audit_for_profiles(
    profile_names: Sequence[str],
    opts: Any,
    *,
    strict: bool,
    repo_root: Path | None = None,
    rel_fn: Callable[[Path], str] | None = None,
    expected_ios_output_fn: Callable[..., Path] | None = None,
) -> int:
    root = repo_root if repo_root is not None else REPO_ROOT
    fmt_rel = rel_fn if rel_fn is not None else (lambda p: _default_rel(p, root))
    audit_tool = root / "tools/release_audit.py"
    if not audit_tool.is_file():
        return 0
    dist = root / "work/out/dist"
    version = opts.version
    audit_jobs: list[tuple[str, list[str]]] = []

    if "godot" in profile_names:
        win_dir = dist / "godot" / version
        if win_dir.is_dir():
            audit_jobs.append(
                (f"windows ({fmt_rel(win_dir)})", ["--dist", str(win_dir), "--platform", "windows"])
            )
        stem = f"ImoutoLife-{version}-windows-amd64"
        win_archives = [
            dist / "godot" / f"{stem}.zip",
            dist / "godot" / f"{stem}-setup.exe",
            dist / "godot" / "SHA256SUMS.txt",
        ]
        existing_archives = [str(p) for p in win_archives if p.exists()]
        if existing_archives:
            args = ["--platform", "windows-archive"]
            for item in existing_archives:
                args.extend(["--dist", item])
            audit_jobs.append(("windows-archive", args))

    if "android" in profile_names:
        for folder in ("android", "android-debug"):
            and_dir = dist / folder / version
            if and_dir.is_dir():
                audit_jobs.append(
                    (f"android ({fmt_rel(and_dir)})", ["--dist", str(and_dir), "--platform", "android"])
                )

    if "ios" in profile_names:
        if opts.ios_out and expected_ios_output_fn is not None:
            ios_dir = expected_ios_output_fn(opts, "ios").parent
        else:
            ios_dir = dist / "ios" / version
        if ios_dir.is_dir():
            audit_jobs.append(
                (f"ios ({fmt_rel(ios_dir)})", ["--dist", str(ios_dir), "--platform", "ios"])
            )

    if "ios-inject" in profile_names and expected_ios_output_fn is not None:
        out_ipa = expected_ios_output_fn(opts)
        if out_ipa.is_file():
            audit_jobs.append(
                (f"ios-inject ({fmt_rel(out_ipa)})", ["--dist", str(out_ipa), "--platform", "generic"])
            )

    if not audit_jobs:
        return 0

    print()
    print("==> release_audit 载荷审计")
    failures = 0
    for label, job_args in audit_jobs:
        proc = subprocess.run(
            [sys.executable, str(audit_tool), *job_args],
            cwd=str(root),
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            check=False,
        )
        lines = [line.strip() for line in (proc.stdout or "").splitlines() if line.strip()]
        head = lines[0] if lines else f"exit={proc.returncode}"
        if proc.returncode == 0:
            print(f"  OK   {label}: {head}")
        else:
            print(f"  FAIL {label}: {head}")
            for extra in lines[1:]:
                print(f"       {extra}")
            if strict or proc.returncode != 0:
                failures += 1
    return failures


def verify_many(
    profile_names: Sequence[str],
    opts: Any,
    strict: bool,
    *,
    repo_root: Path | None = None,
    rel_fn: Callable[[Path], str] | None = None,
    expected_ios_output_fn: Callable[..., Path] | None = None,
    print_environment_fn: Callable[[Any], None] | None = None,
) -> int:
    root = repo_root if repo_root is not None else REPO_ROOT
    print()
    print("==> 产物校验")
    if print_environment_fn is not None:
        print_environment_fn(opts)
    specs = specs_for_profiles(
        profile_names,
        opts,
        repo_root=root,
        expected_ios_output_fn=expected_ios_output_fn,
    )
    summary = verify_specs(specs, strict=strict, repo_root=root, rel_fn=rel_fn)
    audit_failures = run_release_audit_for_profiles(
        profile_names,
        opts,
        strict=strict,
        repo_root=root,
        rel_fn=rel_fn,
        expected_ios_output_fn=expected_ios_output_fn,
    )
    print()
    print(
        f"校验汇总: checked={summary.checked} missing={summary.missing} "
        f"failed={summary.failed} hashed={summary.hashed} audit_failed={audit_failures}"
    )
    return 1 if (summary.failed or audit_failures) else 0


def run_verify_all(
    opts: Any,
    *,
    profile_names: Sequence[str],
    repo_root: Path | None = None,
    rel_fn: Callable[[Path], str] | None = None,
    expected_ios_output_fn: Callable[..., Path] | None = None,
    print_environment_fn: Callable[[Any], None] | None = None,
) -> int:
    root = repo_root if repo_root is not None else REPO_ROOT
    names = [name for name in profile_names if name not in {"ios-inject", "media-stage"}]
    if opts.ios_ipa or opts.ios_out:
        names.append("ios-inject")
    specs = specs_for_profiles(
        names,
        opts,
        repo_root=root,
        expected_ios_output_fn=expected_ios_output_fn,
    )
    print("==> 检查所有已知产物的结构、大小、SHA-256 与 release_audit")
    if print_environment_fn is not None:
        print_environment_fn(opts)
    existing = [spec for spec in specs if spec.path.exists()]
    if not existing:
        print("当前没有任何已构建产物；请先运行 --profile <name>。")
        return 0
    summary = verify_specs(specs, strict=False, repo_root=root, rel_fn=rel_fn)
    audit_failures = run_release_audit_for_profiles(
        names,
        opts,
        strict=False,
        repo_root=root,
        rel_fn=rel_fn,
        expected_ios_output_fn=expected_ios_output_fn,
    )
    print()
    print(
        f"校验汇总: checked={summary.checked} missing={summary.missing} "
        f"failed={summary.failed} hashed={summary.hashed} audit_failed={audit_failures}"
    )
    return 1 if (summary.failed or audit_failures) else 0
