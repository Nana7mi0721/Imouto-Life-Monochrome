#!/usr/bin/env python3
"""Audit release payloads and repository hygiene before upload.

The payload audit is intentionally conservative: it checks the files a release
actually ships, the names inside ZIP/APK/IPA archives, checksum manifests, and
the text files users can open. It never extracts an archive or starts a game.
"""

from __future__ import annotations

import argparse
import hashlib
import os
import re
import subprocess
import sys
import zipfile
from pathlib import Path, PurePosixPath


TEXT_SUFFIXES = {
    ".bat",
    ".cfg",
    ".checksums",
    ".cmd",
    ".gd",
    ".gdextension",
    ".gdshader",
    ".godot",
    ".import",
    ".ini",
    ".json",
    ".md",
    ".mm",
    ".ps1",
    ".py",
    ".rs",
    ".sha256",
    ".sh",
    ".toml",
    ".tscn",
    ".tsv",
    ".txt",
    ".yaml",
    ".yml",
}
ARCHIVE_SUFFIXES = {".apk", ".ipa", ".zip"}
FORBIDDEN_SEGMENTS = {
    "tests",
    "addons/godot_ai",
}
FORBIDDEN_PATTERNS = (
    ("slim package name", re.compile(r"(?:^|[-_/])slim(?:[-_/.]|$)", re.IGNORECASE)),
    ("debug symbols", re.compile(r"\.pdb$", re.IGNORECASE)),
    ("development addon", re.compile(r"addons/godot_ai", re.IGNORECASE)),
    ("test payload", re.compile(r"(?:^|/)tests?/|(?:^|/)test_[^/]*$", re.IGNORECASE)),
    (
        "engine-only IPA",
        re.compile(r"(?:^|[-_])engine(?:-only)?[^/]*\.ipa$", re.IGNORECASE),
    ),
)
RELEASE_PATH_PATTERNS = (
    ("absolute Windows path", re.compile(r"(?<![A-Za-z0-9_])[A-Za-z]:[/\\][^\r\n\t\"']+")),
    (
        "absolute POSIX home path",
        re.compile(r"(?:^|[\s\"'=(])/(?:Users|home)/(?!runner\b)[^/\s]+/"),
    ),
    (
        "personal email",
        re.compile(
            r"\b(?!inusuku@)[A-Za-z0-9._%+-]{1,64}@"
            r"(?!example\.(?:com|org|net)\b|users\.noreply\.github\.com\b|github\.com\b)"
            r"(?:[A-Za-z0-9-]{1,63}\.){1,10}"
            r"(?!png\b|jpg\b|jpeg\b|webp\b|gif\b|svg\b|tres\b|tscn\b|mps\b)[A-Za-z]{2,}\b",
            re.IGNORECASE,
        ),
    ),
)
REPO_PATH_PATTERNS = (
    (
        "absolute Windows user path",
        re.compile(
            r"(?<![A-Za-z0-9_])[A-Za-z]:[/\\]Users[/\\]"
            r"(?!(?:Public|Default|Default User|All Users|runner)\b)[^/\\\s]+",
            re.IGNORECASE,
        ),
    ),
    (
        "absolute POSIX home path",
        re.compile(r"(?:^|[\s\"'=(])/(?:Users|home)/(?!runner\b)[^/\s]+/"),
    ),
    RELEASE_PATH_PATTERNS[2],
)
CHECKSUM_RE = re.compile(r"^([0-9a-fA-F]{64})\s+\*?(.+)$")


def _posix(path: Path, root: Path) -> str:
    try:
        return path.relative_to(root).as_posix()
    except ValueError:
        return path.as_posix()


def _scan_name(relative: str, errors: list[str], label: str) -> None:
    normalized = relative.replace("\\", "/")
    for pattern_label, pattern in FORBIDDEN_PATTERNS:
        if pattern.search(normalized):
            errors.append(f"{label}: forbidden {pattern_label}: {relative}")
    parts = PurePosixPath(normalized).parts
    for index, part in enumerate(parts):
        joined = "/".join(parts[index:])
        if part in FORBIDDEN_SEGMENTS or joined in FORBIDDEN_SEGMENTS:
            errors.append(f"{label}: forbidden development path: {relative}")
            break


def _scan_text(text: str, relative: str, errors: list[str], *, repo: bool) -> None:
    patterns = REPO_PATH_PATTERNS if repo else RELEASE_PATH_PATTERNS
    for lineno, line in enumerate(text.splitlines(), 1):
        for label, pattern in patterns:
            if pattern.search(line):
                errors.append(f"{relative}:{lineno}: {label}: {line.strip()[:160]}")


def _scan_text_file(path: Path, relative: str, errors: list[str], *, repo: bool) -> None:
    try:
        text = path.read_text(encoding="utf-8", errors="ignore")
    except OSError as error:
        errors.append(f"{relative}: cannot read text file: {error}")
        return
    _scan_text(text, relative, errors, repo=repo)


def _sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _verify_checksums(
    manifest: Path,
    errors: list[str],
    stats: dict[str, int],
) -> None:
    base = manifest.parent
    resolved_base = base.resolve()
    for lineno, raw_line in enumerate(
        manifest.read_text(encoding="utf-8", errors="replace").splitlines(), 1
    ):
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        match = CHECKSUM_RE.match(line)
        if match is None:
            errors.append(
                f"{manifest.name}:{lineno}: malformed checksum line"
            )
            continue
        expected, relative = match.groups()
        rel_posix = PurePosixPath(relative.replace("\\", "/"))
        if (
            Path(relative).is_absolute()
            or rel_posix.is_absolute()
            or re.match(r"^[A-Za-z]:", relative)
            or ".." in rel_posix.parts
        ):
            errors.append(
                f"{manifest.name}:{lineno}: invalid checksum path: {relative}"
            )
            continue
        target = base / relative
        try:
            resolved_target = target.resolve()
        except OSError:
            errors.append(
                f"{manifest.name}:{lineno}: invalid checksum path: {relative}"
            )
            continue
        if not resolved_target.is_relative_to(resolved_base):
            errors.append(
                f"{manifest.name}:{lineno}: checksum path escapes directory: {relative}"
            )
            continue
        if not target.is_file():
            errors.append(
                f"{manifest.name}:{lineno}: checksum target missing: {relative}"
            )
            continue
        actual = _sha256(target)
        if actual.lower() != expected.lower():
            errors.append(
                f"{manifest.name}:{lineno}: checksum mismatch: {relative}"
            )
            continue
        stats["hashed"] += 1


def _audit_archive(
    path: Path,
    relative: str,
    errors: list[str],
    stats: dict[str, int],
) -> None:
    try:
        with zipfile.ZipFile(path) as archive:
            bad = archive.testzip()
            if bad is not None:
                errors.append(f"{relative}: corrupt ZIP entry: {bad}")
            for info in archive.infolist():
                name = info.filename.replace("\\", "/")
                _scan_name(name, errors, f"{relative}!")
                suffix = PurePosixPath(name).suffix.lower()
                if suffix not in TEXT_SUFFIXES or info.file_size > 2 * 1024 * 1024:
                    continue
                try:
                    data = archive.read(info)
                except (KeyError, OSError, RuntimeError) as error:
                    errors.append(f"{relative}: cannot read text entry {name}: {error}")
                    continue
                _scan_text(
                    data.decode("utf-8", errors="ignore"),
                    f"{relative}!{name}",
                    errors,
                    repo=False,
                )
            stats["archives"] += 1
    except (OSError, zipfile.BadZipFile) as error:
        errors.append(f"{relative}: invalid archive: {error}")


def _audit_path(
    path: Path,
    platform: str,
    errors: list[str],
    stats: dict[str, int],
) -> None:
    root = path.parent
    if path.is_file():
        relative = path.name
        stats["files"] += 1
        stats["bytes"] += path.stat().st_size
        _scan_name(relative, errors, "payload")
        suffix = path.suffix.lower()
        if suffix in ARCHIVE_SUFFIXES:
            _audit_archive(path, relative, errors, stats)
        elif suffix in TEXT_SUFFIXES or path.name.endswith((".sha256", "checksums.txt")):
            _scan_text_file(path, relative, errors, repo=False)
            if path.name in ("checksums.txt", "SHA256SUMS.txt"):
                _verify_checksums(path, errors, stats)
        return
    if not path.is_dir():
        errors.append(f"payload path missing: {path}")
        return

    if platform == "windows":
        for required in (
            "Imouto Life.exe",
            "bin/wolf_gdext.dll",
            "Data/media.pak",
            "README.txt",
            "按键功能指引.txt",
            "checksums.txt",
        ):
            if not (path / required).is_file():
                errors.append(f"Windows release missing: {required}")
    elif platform == "android":
        if not any(path.glob("ImoutoLife-*-android-arm64*.apk")):
            errors.append("Android release has no arm64 APK")
        for required in ("README_ANDROID.txt", "checksums.txt", "SHA256SUMS.txt"):
            if not (path / required).is_file():
                errors.append(f"Android release missing: {required}")
    elif platform == "ios":
        if not any(path.glob("ImoutoLife-*-ios-arm64-unsigned*.ipa")):
            errors.append("iOS release has no unsigned IPA")
        if not (path / "SHA256SUMS.txt").is_file():
            errors.append("iOS release missing: SHA256SUMS.txt")
    elif platform == "windows-archive":
        if not (path / "SHA256SUMS.txt").is_file():
            errors.append("Windows archive directory missing: SHA256SUMS.txt")

    for item in sorted(path.rglob("*")):
        if not item.is_file():
            continue
        relative = _posix(item, root)
        stats["files"] += 1
        stats["bytes"] += item.stat().st_size
        _scan_name(relative, errors, "payload")
        suffix = item.suffix.lower()
        if suffix in ARCHIVE_SUFFIXES:
            _audit_archive(item, relative, errors, stats)
        elif suffix in TEXT_SUFFIXES or item.name in ("checksums.txt", "SHA256SUMS.txt"):
            _scan_text_file(item, relative, errors, repo=False)
            if item.name in ("checksums.txt", "SHA256SUMS.txt"):
                _verify_checksums(item, errors, stats)


REPO_WALK_SKIP_DIRS = frozenset({".git", "target", "work", "__pycache__"})


def _walk_repo_files(repo: Path) -> list[str]:
    files: list[str] = []
    for directory, dirnames, filenames in os.walk(repo, followlinks=False):
        dirnames[:] = sorted(
            name for name in dirnames if name not in REPO_WALK_SKIP_DIRS
        )
        root = Path(directory)
        for name in sorted(filenames):
            path = root / name
            if path.is_symlink():
                continue
            files.append(path.relative_to(repo).as_posix())
    return files


def _repo_files(repo: Path) -> list[str]:
    git_dir = repo / ".git"
    is_git_root = git_dir.is_file() or (git_dir / "HEAD").is_file()
    if is_git_root:
        try:
            result = subprocess.run(
                ["git", "-C", str(repo), "ls-files"],
                capture_output=True,
                text=True,
                check=False,
            )
        except OSError:
            result = None
        if result is not None and result.returncode == 0:
            return [line.strip() for line in result.stdout.splitlines() if line.strip()]
    return _walk_repo_files(repo)


def _repo_scan(repo: Path) -> list[str]:
    errors: list[str] = []
    for relative in _repo_files(repo):
        if relative.replace("\\", "/").startswith("godot/addons/"):
            continue
        path = repo / relative
        if not path.is_file() or path.suffix.lower() not in TEXT_SUFFIXES:
            continue
        if path.stat().st_size > 4 * 1024 * 1024:
            continue
        _scan_text_file(path, relative, errors, repo=True)
    return errors


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--dist",
        action="append",
        default=[],
        help="release file or directory to audit (repeatable)",
    )
    parser.add_argument(
        "--platform",
        choices=("windows", "windows-archive", "android", "ios", "generic"),
        default="generic",
    )
    parser.add_argument("--repo-scan", action="store_true")
    args = parser.parse_args(argv)

    errors: list[str] = []
    stats = {"files": 0, "bytes": 0, "archives": 0, "hashed": 0}
    for raw_path in args.dist:
        _audit_path(Path(raw_path).resolve(), args.platform, errors, stats)
    if args.repo_scan:
        errors.extend(_repo_scan(Path(__file__).resolve().parent.parent))

    if errors:
        print("RELEASE_AUDIT_FAIL" if args.dist else "REPO_AUDIT_FAIL")
        for error in errors:
            print(f"- {error}")
        return 1
    if args.repo_scan and not args.dist:
        print("REPO_AUDIT_OK leaks=0")
        return 0
    print(
        "RELEASE_AUDIT_OK "
        f"files={stats['files']} bytes={stats['bytes']} "
        f"archives={stats['archives']} hashed={stats['hashed']}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
