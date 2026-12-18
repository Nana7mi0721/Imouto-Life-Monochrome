#!/usr/bin/env python3
"""Patch fields in one Godot export preset of godot/export_presets.cfg.

Godot has no command-line override for ``custom_template/release`` or version
metadata. Packaging scripts back up the preset file, patch the named preset in
place, and restore the original copy on exit. Only the selected preset's
``[preset.N.options]`` section is touched.
"""

from __future__ import annotations

import argparse
import os
import re
import sys
import tempfile
from pathlib import Path
from typing import NoReturn

_KEY_RE = re.compile(r"^[A-Za-z0-9_./-]+$")


def fail(message: str) -> "NoReturn":
    print(f"error: {message}", file=sys.stderr)
    raise SystemExit(1)


def preset_sections(lines: list[str]) -> list[tuple[int, int, str]]:
    sections: list[tuple[int, int, str]] = []
    current_start = -1
    current_name = ""
    for index, line in enumerate(lines):
        if line.startswith("[") and line.rstrip().endswith("]"):
            if current_start >= 0:
                sections.append((current_start, index, current_name))
            current_start = index
            current_name = line.strip()[1:-1]
    if current_start >= 0:
        sections.append((current_start, len(lines), current_name))
    return sections


def _find_options_range(
    lines: list[str], path: Path, preset_name: str
) -> tuple[int, int]:
    sections = preset_sections(lines)
    preset_index = ""
    for start, end, header in sections:
        if header.startswith("preset.") and not header.endswith(".options"):
            body = lines[start:end]
            if any(line.strip() == f'name="{preset_name}"' for line in body):
                preset_index = header
                break
    if not preset_index:
        fail(f"export preset not found in {path}: {preset_name}")
    options_header = f"{preset_index}.options"
    for start, end, header in sections:
        if header == options_header:
            return start, end
    fail(f"missing [{options_header}] for preset {preset_name}")
    raise AssertionError("unreachable")


def _read_lines(path: Path) -> tuple[list[str], str]:
    with path.open("r", encoding="utf-8", newline="") as handle:
        text = handle.read()
    newline = "\r\n" if "\r\n" in text else "\n"
    return text.splitlines(keepends=True), newline


def _write_lines_atomic(path: Path, lines: list[str]) -> None:
    fd, tmp_name = tempfile.mkstemp(
        prefix=f".{path.name}.", suffix=".tmp", dir=str(path.parent)
    )
    tmp = Path(tmp_name)
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline="") as handle:
            handle.write("".join(lines))
        os.replace(tmp, path)
    except BaseException:
        tmp.unlink(missing_ok=True)
        raise


def patch_option(
    path: Path, preset_name: str, key: str, value: str, *, raw: bool = False
) -> None:
    cleaned_key = key.strip()
    if not cleaned_key or not _KEY_RE.fullmatch(cleaned_key):
        fail(f"invalid preset option key: {key!r}")
    if "\n" in value or "\r" in value or "\x00" in value:
        fail(f"value for {cleaned_key} cannot contain line breaks or NUL")
    lines, newline = _read_lines(path)
    options_start, options_end = _find_options_range(lines, path, preset_name)
    if raw:
        replacement = f"{cleaned_key}={value}{newline}"
    else:
        escaped = value.replace("\\", "\\\\").replace('"', '\\"')
        replacement = f'{cleaned_key}="{escaped}"{newline}'
    for index in range(options_start + 1, options_end):
        if lines[index].lstrip().startswith(f"{cleaned_key}="):
            lines[index] = replacement
            break
    else:
        lines.insert(options_end, replacement)
    _write_lines_atomic(path, lines)


def patch_preset(
    path: Path,
    preset_name: str,
    template: Path,
    key: str = "custom_template/release",
) -> None:
    if not template.is_file():
        fail(f"custom template does not exist: {template}")
    patch_option(path, preset_name, key, template.as_posix())


def _apply_assignments(
    path: Path, preset_name: str, items: list[str], *, raw: bool
) -> None:
    for item in items:
        if "=" not in item:
            fail(f"expected KEY=VALUE, got: {item}")
        key, value = item.split("=", 1)
        patch_option(path, preset_name, key, value, raw=raw)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--preset-file", required=True, type=Path)
    parser.add_argument("--preset", required=True)
    parser.add_argument(
        "--template",
        type=Path,
        help="write --template-key (default: custom_template/release)",
    )
    parser.add_argument(
        "--template-key",
        default="custom_template/release",
        help="preset option written by --template",
    )
    parser.add_argument(
        "--set",
        dest="assignments",
        action="append",
        default=[],
        metavar="KEY=VALUE",
    )
    parser.add_argument(
        "--set-raw",
        dest="raw_assignments",
        action="append",
        default=[],
        metavar="KEY=VALUE",
    )
    args = parser.parse_args(argv)
    if not args.template and not args.assignments and not args.raw_assignments:
        fail("at least one --template, --set, or --set-raw operation is required")
    target = args.preset_file.resolve()
    if args.template is not None:
        patch_preset(target, args.preset, args.template, args.template_key)
    _apply_assignments(target, args.preset, args.assignments, raw=False)
    _apply_assignments(target, args.preset, args.raw_assignments, raw=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
