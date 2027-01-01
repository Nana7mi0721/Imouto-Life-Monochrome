"""Artifact verification wrappers and six-platform dist matrix audit."""

from __future__ import annotations

import os
from dataclasses import replace
from pathlib import Path
from typing import Iterable, Sequence

import artifact_verify
import build_manifest

from . import host
from .matrix import detect_sha_mismatch, inspect_six_matrix
from .model import (
    MACROS,
    PROFILES,
    Artifact,
    CheckSummary,
    Options,
    _safe_message,
    fmt_mib,
    manifest_platform,
)


def archive_specs(profile_name: str, version: str) -> list[Artifact]:
    return artifact_verify.archive_specs(profile_name, version, repo_root=host().REPO_ROOT)


def specs_for_profiles(
    profile_names: Iterable[str], opts: Options, ios_output: Path | None = None
) -> list[Artifact]:
    h = host()
    names = tuple(profile_names)
    specs = artifact_verify.specs_for_profiles(
        names,
        opts,
        ios_output=ios_output,
        repo_root=h.REPO_ROOT,
        expected_ios_output_fn=h.expected_ios_output,
    )
    if names == MACROS["release-four"]:
        return [
            replace(spec, required=True) if spec.path.name.endswith("-setup.exe") else spec
            for spec in specs
        ]
    return specs


def verify_checksums(path: Path, summary: CheckSummary) -> bool:
    h = host()
    return artifact_verify.verify_checksums(
        path, summary, repo_root=h.REPO_ROOT, rel_fn=h.rel
    )


def verify_specs(specs: Sequence[Artifact], strict: bool) -> CheckSummary:
    h = host()
    return artifact_verify.verify_specs(
        specs, strict, repo_root=h.REPO_ROOT, rel_fn=h.rel
    )


def run_release_audit_for_profiles(
    profile_names: Sequence[str], opts: Options, *, strict: bool
) -> int:
    h = host()
    names = list(profile_names)
    if not names:
        return 0
    return artifact_verify.run_release_audit_for_profiles(
        names, opts, strict=strict, repo_root=h.REPO_ROOT, rel_fn=h.rel,
        expected_ios_output_fn=h.expected_ios_output,
    )


def _verify_manifest(profiles: Sequence[str], opts: Options, strict: bool) -> int:
    h = host()
    paths: dict[str, Path] = {}
    for p in profiles:
        platform_name = manifest_platform(p)
        if platform_name and platform_name in build_manifest.ARCH:
            paths[platform_name] = h._candidate_path(p, opts)
    if not paths:
        return 0
    try:
        count = build_manifest.verify(
            h.REPO_ROOT, opts.version, paths,
            h.resolve_data_root(opts.data_root), h.find_ios_font(opts), strict=strict,
        )
        print(f"构建清单已核对 {count} 个平台")
        return 0
    except (build_manifest.ManifestError, OSError) as exc:
        print(f"ERROR: 构建清单校验失败，{_safe_message(str(exc))}")
        return 1


def verify_many(profile_names: Sequence[str], opts: Options, strict: bool) -> int:
    h = host()
    print()
    print("==> 产物校验")
    specs = h.specs_for_profiles(profile_names, opts)
    summary = h.verify_specs(specs, strict=strict)
    summary.failed += _verify_manifest(profile_names, opts, strict)
    audit_failures = h.run_release_audit_for_profiles(profile_names, opts, strict=strict)
    print()
    print(
        f"校验汇总: checked={summary.checked} missing={summary.missing} "
        f"failed={summary.failed} hashed={summary.hashed} audit_failed={audit_failures}"
    )
    return 1 if (summary.failed or audit_failures) else 0


def run_six_matrix_audit(opts: Options, *, only: Sequence[str] | None = None) -> int:
    """Verify ``SHA256SUMS.txt`` and report status across all six platforms."""
    rows = inspect_six_matrix(opts, verify_hashes=True)
    if only:
        allowed = set(only)
        rows = [row for row in rows if row.key in allowed]
    print()
    print(f"==> 六端产物校验 (v{opts.version})")
    failures = 0
    for row in rows:
        sha_tag = row.git_sha[:7] if row.git_sha else "-"
        size_tag = fmt_mib(row.size_bytes) if row.size_bytes else "-"
        sums_tag = "SHA=OK" if row.sums_ok is True else ("SHA=FAIL" if row.sums_ok is False else "SHA=-")
        print(f"  [{row.state:<7}] {row.label:<10} {row.artifact_name:<20} {size_tag:>10}  {sha_tag:<8} {sums_tag}  ({row.kind_label})")
        if row.state == "BAD" or (only and row.state != "OK"):
            failures += 1
    mismatch = detect_sha_mismatch(rows)
    if mismatch:
        print(f"  WARN: 已有产物来自多个提交 SHA: {', '.join(mismatch)}")
    return 1 if failures else 0


def run_verify_all(opts: Options) -> int:
    h = host()
    names = [
        name for name in PROFILES
        if name not in {"ios-inject", "media-stage", "linux-ci", "macos-ci", *artifact_verify.DESKTOP}
    ]
    ver_dist = h.REPO_ROOT / "dist" / opts.version
    desktop = []
    macos_dir = ver_dist / "macos"
    macos_ci_only = (
        macos_dir.is_dir()
        and (macos_dir / "build-info.json").is_file()
        and not os.path.lexists(macos_dir / "ImoutoLife.app")
    )
    if os.path.lexists(macos_dir) and not macos_ci_only:
        desktop.append("macos")
    if os.path.lexists(ver_dist / "linux"):
        desktop.append("linux")
    h._check_desktop_options(desktop, replace(opts, verify_only=True))
    if opts.dry_run:
        h._print_candidate_plan([*names, *desktop], opts, reuse=[*names, *desktop])
        print("dry-run 仅列出校验计划，未执行审计。")
        return 0
    failures = h.verify_many(names, opts, strict=False)
    if desktop:
        failures |= h.verify_many(desktop, opts, strict=True)
    failures |= h.run_six_matrix_audit(opts, only=["linux-ci", "macos-ci"])
    ci_targets = [
        ci_name
        for ci_name, plat in (("linux-ci", "linux"), ("macos-ci", "macos"))
        if plat not in desktop
    ]
    if ci_targets:
        failures |= _verify_manifest(ci_targets, opts, strict=False)
    return failures
