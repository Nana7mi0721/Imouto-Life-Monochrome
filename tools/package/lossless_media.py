#!/usr/bin/env python3
"""Stage the lossless media tree used by every release package.

The output keeps every manifest-relative path. PNG and JPEG files become
pixel-identical lossless WebP only when the converted body is smaller. JPEG
candidates also compare against the original body with APP1/APP13/COM metadata
removed at the marker level; JPEG coding bytes are never decoded and re-encoded
for that candidate. Other media is copied byte-for-byte.

The resulting tree is input to the normal `media-pack` binary, which still
applies per-entry zstd compression and the release manifest allowlist.
"""

from __future__ import annotations

import argparse
import io
import shutil
from collections import Counter
from pathlib import Path
from typing import TYPE_CHECKING

import release_data

if TYPE_CHECKING:
    from PIL import Image


PNG_MODES_UNSUPPORTED = {"I", "I;16", "I;16B", "I;16L", "F"}
JPEG_EXTENSIONS = {".jpg", ".jpeg"}
JPEG_METADATA_MARKERS = frozenset({0xE1, 0xED, 0xFE})


def fail(message: str) -> "NoReturn":
    raise SystemExit(f"error: {message}")


def normalize_prefixes(values: list[str]) -> list[str]:
    prefixes: list[str] = []
    for value in values:
        normalized = release_data.normalize_prefix(value)
        if normalized not in prefixes:
            prefixes.append(normalized)
    return prefixes


def selected_media(entries: list[str], prefixes: list[str]) -> list[str]:
    selected = [rel for rel in entries if release_data.is_excluded(rel, prefixes)]
    if not selected:
        fail("no manifest entries matched the media prefixes")
    return selected


def ensure_safe_dest(dest: Path) -> Path:
    if dest.is_symlink():
        fail(f"refusing to use a symbolic link as staging destination: {dest}")
    resolved = dest.resolve()
    repo = Path(__file__).resolve().parents[2]
    allowed = (repo / "work" / "out").resolve()
    if resolved == allowed or allowed not in resolved.parents:
        fail(f"refusing to replace a directory outside work/out: {resolved}")
    if resolved.name != "media-src":
        fail(f"staging destination must be named media-src: {resolved}")
    return resolved


def image_to_lossless_webp(image: "Image.Image") -> bytes:
    if image.mode == "P":
        image = image.convert("RGBA" if "transparency" in image.info else "RGB")
    elif image.mode in ("RGBA", "LA"):
        image = image.convert("RGBA")
    elif image.mode != "RGB":
        image = image.convert("RGB")
    output = io.BytesIO()
    image.save(output, format="WEBP", lossless=True, quality=100, method=6, exact=True)
    return output.getvalue()


def _open_image(source: Path) -> "Image.Image":
    try:
        from PIL import Image
    except ImportError as error:
        fail(f"Pillow is required for lossless media staging: {error}")
    with Image.open(source) as image:
        image.load()
        return image.copy()


def png_to_webp(source: Path) -> bytes | None:
    try:
        from PIL import Image
    except ImportError as error:
        fail(f"Pillow is required for lossless media staging: {error}")
    with Image.open(source) as image:
        if image.format != "PNG" or image.mode in PNG_MODES_UNSUPPORTED:
            return None
        image.load()
        return image_to_lossless_webp(image)


def strip_jpeg_metadata(body: bytes) -> bytes:
    """Remove APP1, APP13 and COM segments without touching JPEG coding bytes.

    A structurally ambiguous marker stream returns the original body, never a
    partially stripped file. SOI, tables, frame headers, scans and any trailing
    bytes are copied verbatim.
    """
    if len(body) < 4 or body[:2] != b"\xff\xd8":
        return body

    output = bytearray(body[:2])
    offset = 2
    in_scan = False
    saw_scan = False
    while offset < len(body):
        if in_scan:
            scan_start = offset
            while offset < len(body):
                if body[offset] != 0xFF:
                    offset += 1
                    continue
                if offset + 1 >= len(body):
                    return body
                marker = body[offset + 1]
                if marker == 0x00 or 0xD0 <= marker <= 0xD7:
                    offset += 2
                    continue
                if marker == 0xFF:
                    offset += 1
                    continue
                break
            if offset >= len(body):
                return body
            output.extend(body[scan_start:offset])
            in_scan = False

        marker_start = offset
        if body[offset] != 0xFF:
            return body
        offset += 1
        while offset < len(body) and body[offset] == 0xFF:
            offset += 1
        if offset >= len(body):
            return body
        marker = body[offset]
        offset += 1
        if marker == 0xD9:
            output.extend(body[marker_start:])
            return bytes(output)
        if marker == 0xD8 or marker == 0x01 or 0xD0 <= marker <= 0xD7:
            return body
        if offset + 2 > len(body):
            return body
        segment_length = int.from_bytes(body[offset : offset + 2], "big")
        if segment_length < 2:
            return body
        segment_end = offset + segment_length
        if segment_end > len(body):
            return body
        if marker not in JPEG_METADATA_MARKERS:
            output.extend(body[marker_start:segment_end])
        offset = segment_end
        if marker == 0xDA:
            in_scan = True
            saw_scan = True
        elif marker == 0xDC and saw_scan:
            in_scan = True
    return body


def best_image_body(
    source: Path, image: "Image.Image | None" = None
) -> tuple[bytes, str]:
    """Return the smallest safe body for one image path.

    ``kind`` is ``"copied"``, ``"stripped"`` or ``"reencoded"``. When ``image``
    is supplied it must already be fully loaded from ``source``.
    """
    original = source.read_bytes()
    suffix = source.suffix.lower()
    best_body = original
    best_kind = "copied"

    if suffix == ".png":
        if image is None:
            converted = png_to_webp(source)
        elif image.mode in PNG_MODES_UNSUPPORTED:
            converted = None
        else:
            converted = image_to_lossless_webp(image)
        if converted is not None and len(converted) < len(best_body):
            return converted, "reencoded"
        return best_body, best_kind

    if suffix not in JPEG_EXTENSIONS:
        return best_body, best_kind

    stripped = strip_jpeg_metadata(original)
    if len(stripped) < len(best_body):
        best_body = stripped
        best_kind = "stripped"

    if image is None:
        image = _open_image(source)
    converted = image_to_lossless_webp(image)
    if len(converted) < len(best_body):
        best_body = converted
        best_kind = "reencoded"
    return best_body, best_kind


def stage_one(
    source: Path,
    target: Path,
) -> tuple[str, int, int]:
    original_size = source.stat().st_size
    suffix = source.suffix.lower()
    if suffix == ".png" or suffix in JPEG_EXTENSIONS:
        body, kind = best_image_body(source)
        target.parent.mkdir(parents=True, exist_ok=True)
        if kind == "copied":
            shutil.copy2(source, target)
        else:
            target.write_bytes(body)
        return (kind, original_size, len(body))

    target.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(source, target)
    return ("copied", original_size, original_size)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", required=True, type=Path)
    parser.add_argument("--manifest", required=True, type=Path)
    parser.add_argument("--dest", required=True, type=Path)
    parser.add_argument("--exclude-prefix", action="append", default=[])
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args()

    root = args.root.resolve(strict=True)
    if not root.is_dir():
        fail(f"data root is not a directory: {root}")
    prefixes = normalize_prefixes(args.exclude_prefix)
    if not prefixes:
        fail("at least one --exclude-prefix is required")
    entries = selected_media(
        release_data.read_manifest(args.manifest.resolve()), prefixes
    )
    sources = {
        rel: release_data.resolve_source(root, rel)
        for rel in entries
    }
    if args.dry_run:
        print(
            f"dry-run: {len(sources)} media files "
            f"({sum(path.stat().st_size for path in sources.values())} bytes)"
        )
        return

    dest = ensure_safe_dest(args.dest)
    if dest.exists():
        shutil.rmtree(dest)
    dest.mkdir(parents=True)

    kinds: Counter[str] = Counter()
    source_bytes = 0
    staged_bytes = 0
    for relative, source in sources.items():
        target = dest.joinpath(*release_data.path_parts(relative))
        kind, before, after = stage_one(source, target)
        kinds[kind] += 1
        source_bytes += before
        staged_bytes += after

    actual = release_data.actual_stage_files(dest)
    expected = set(sources)
    if actual != expected:
        missing = sorted(expected - actual)
        extra = sorted(actual - expected)
        fail(
            "lossless media tree does not match the manifest:\n"
            + "\n".join(
                [f"  missing {rel}" for rel in missing]
                + [f"  extra {rel}" for rel in extra]
            )
        )
    savings = 0.0 if source_bytes == 0 else 100.0 * (1.0 - staged_bytes / source_bytes)
    print(
        f"lossless media: {len(sources)} files / {source_bytes} bytes -> "
        f"{staged_bytes} bytes ({savings:.1f}% smaller), "
        f"reencoded={kinds['reencoded']} stripped={kinds['stripped']} "
        f"copied={kinds['copied']}"
    )


if __name__ == "__main__":
    main()
