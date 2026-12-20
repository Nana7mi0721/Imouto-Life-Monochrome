#!/usr/bin/env python3
"""Render the NSIS installer template with release paths and version metadata."""

from __future__ import annotations

import argparse
import re
from pathlib import Path


VERSION_RE = re.compile(r"^[0-9A-Za-z][0-9A-Za-z._+-]*$")
MARKER_RE = re.compile(r"@[A-Z][A-Z0-9_]*@")


def validate_version(version: str) -> str:
    if ".." in version or not VERSION_RE.fullmatch(version):
        raise SystemExit(
            f"error: invalid version: {version!r} "
            "(expected ^[0-9A-Za-z][0-9A-Za-z._+-]*$)"
        )
    return version


def version4(version: str) -> str:
    base = version.split("-", 1)[0]
    parts = base.split(".")
    if len(parts) > 4 or not parts or any(not part.isdigit() for part in parts):
        raise SystemExit(f"error: version must contain 1-4 numeric components: {version!r}")
    return ".".join(parts + ["0"] * (4 - len(parts)))


def field(value: str, label: str) -> str:
    if not value:
        raise SystemExit(f"error: invalid {label}: {value!r}")
    if '"' in value:
        raise SystemExit(f"error: invalid {label}: {value!r}")
    if any(ord(char) < 0x20 or ord(char) == 0x7F for char in value):
        raise SystemExit(f"error: invalid {label} (control character): {value!r}")
    for token in ("${", "$(", "$!"):
        if token in value:
            raise SystemExit(f"error: invalid {label}: {value!r}")
    if value.endswith("\\"):
        raise SystemExit(f"error: invalid {label} (trailing backslash): {value!r}")
    return value.replace("$", "$$")


def validate_app_name(value: str) -> str:
    if "/" in value or "\\" in value or ":" in value or ".." in value:
        raise SystemExit(
            f"error: invalid app name (path characters forbidden): {value!r}"
        )
    return field(value, "app name")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--template", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--source-dir", required=True, type=Path)
    parser.add_argument("--output-file", required=True, type=Path)
    parser.add_argument("--setup-icon", required=True, type=Path)
    parser.add_argument("--version", required=True)
    parser.add_argument("--app-name", required=True)
    parser.add_argument("--publisher", required=True)
    parser.add_argument("--copyright", required=True)

    args = parser.parse_args()
    validate_version(args.version)
    replacements = {
        "@APP_NAME@": validate_app_name(args.app_name),
        "@APP_VERSION@": field(args.version, "version"),
        "@APP_VERSION4@": field(version4(args.version), "version (4-part)"),
        "@SOURCE_DIR@": field(str(args.source_dir.resolve()), "source directory"),
        "@OUTPUT_FILE@": field(str(args.output_file.resolve()), "output file"),
        "@SETUP_ICON@": field(str(args.setup_icon.resolve()), "setup icon"),
        "@PUBLISHER@": field(args.publisher, "publisher"),
        "@COPYRIGHT@": field(args.copyright, "copyright"),
    }
    template = args.template.read_text(encoding="utf-8")
    unknown = sorted(set(MARKER_RE.findall(template)) - set(replacements))
    if unknown:
        raise SystemExit(f"error: unresolved template marker: {unknown[0]}")
    pattern = re.compile("|".join(re.escape(marker) for marker in replacements))
    template = pattern.sub(lambda match: replacements[match.group(0)], template)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(template, encoding="utf-8-sig", newline="\n")
    print(f"rendered: {args.output}")


if __name__ == "__main__":
    main()
