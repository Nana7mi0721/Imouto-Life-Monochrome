#!/usr/bin/env python3
"""Build exact WOLFDLT1 mode-1 staging for the standard Android media pack.

The input is the path-only release manifest.  Every selected media path is
present in the output tree:

* non-image media is copied byte-for-byte;
* an image that is not a useful patch is copied byte-for-byte;
* a patched image is replaced by a WOLFDLT1 mode-1 body whose payload is
  lossless WebP and whose base is another full image from the same selection.

The staging tree is consumed by the normal ``media-pack`` binary and keeps the
manifest-relative logical path, so ``media.pak`` remains v2 and its reader does
not need to know about WOLFDLT1.
"""

from __future__ import annotations

import argparse
import io
import json
import re
import shutil
import struct
import sys
from collections import Counter, defaultdict
from pathlib import Path
from typing import NoReturn

from PIL import Image, ImageChops

import release_data


DELTA_MAGIC = b"WOLFDLT1"
MODE_RECT_PATCH = 1
PAD_PX = 4
MIN_SAVE_BYTES = 2048
MAX_PATCH_AREA_RATIO = 0.72
MAX_PATCH_SIZE_RATIO = 0.88
JPEG_DIFF_THRESHOLD = 0
IMAGE_EXTENSIONS = {".png", ".jpg", ".jpeg"}


def fail(message: str) -> NoReturn:
    raise SystemExit(f"error: {message}")


def selected_media(entries: list[str], prefixes: list[str]) -> list[str]:
    selected = [rel for rel in entries if release_data.is_excluded(rel, prefixes)]
    if not selected:
        fail("no manifest entries matched the media prefixes")
    return selected


def ensure_safe_dest(dest: Path, *, replacing: bool = True) -> Path:
    resolved = dest.resolve()
    repo = Path(__file__).resolve().parents[2]
    allowed = (repo / "work" / "out").resolve()
    if resolved == allowed or allowed not in resolved.parents:
        fail(f"refusing to replace a directory outside work/out: {resolved}")
    if replacing and resolved.name != "media-src":
        fail(f"staging destination must be named media-src: {resolved}")
    return resolved


def family_name(path: str) -> str:
    return re.sub(r"[_-]?[A-Za-z]*\d+$", "", Path(path).stem)


def has_alpha(image: Image.Image) -> bool:
    return "A" in image.getbands() or "transparency" in image.info


def as_rgba(image: Image.Image) -> Image.Image:
    return image.convert("RGBA")


def as_rgb(image: Image.Image) -> Image.Image:
    return image.convert("RGB")


def webp_lossless(image: Image.Image) -> bytes:
    output = io.BytesIO()
    image.save(output, format="WEBP", lossless=True, quality=100, method=6, exact=True)
    return output.getvalue()


def pack_delta(
    canvas: tuple[int, int],
    rect: tuple[int, int, int, int],
    base_path: str,
    payload: bytes,
) -> bytes:
    canvas_w, canvas_h = canvas
    x, y, width, height = rect
    base = base_path.encode("utf-8")
    header = struct.pack(
        "<8sBBHHHHHHH",
        DELTA_MAGIC,
        MODE_RECT_PATCH,
        0,
        canvas_w,
        canvas_h,
        x,
        y,
        width,
        height,
        len(base),
    )
    return header + base + payload


def valid_base_path(path: str) -> bool:
    return (
        bool(path)
        and not path.startswith("/")
        and "\\" not in path
        and ":" not in path
        and "\0" not in path
        and all(
            segment not in ("", ".", "..")
            for segment in path.split("/")
        )
    )


def inspect_delta(path: Path, rel: str) -> str | None:
    """Return a mode-1 base path, or ``None`` for a non-delta body."""
    with path.open("rb") as source:
        header = source.read(24)
        if len(header) < len(DELTA_MAGIC) or not header.startswith(DELTA_MAGIC):
            return None
        if len(header) < 24:
            fail(f"staged delta has a truncated header: {rel}")
        mode = header[8]
        flags = header[9]
        if mode != MODE_RECT_PATCH:
            fail(f"staged delta is not mode 1: {rel}")
        if flags != 0:
            fail(f"staged delta has unsupported flags 0x{flags:02X}: {rel}")
        fields = struct.unpack("<HHHHHH", header[10:22])
        canvas_w, canvas_h, x, y, width, height = fields
        base_len = struct.unpack("<H", header[22:24])[0]
        if canvas_w == 0 or canvas_h == 0 or width == 0 or height == 0:
            fail(f"staged delta has a zero dimension: {rel}")
        if x + width > canvas_w or y + height > canvas_h:
            fail(f"staged delta rectangle is outside the canvas: {rel}")
        base_bytes = source.read(base_len)
        if len(base_bytes) != base_len:
            fail(f"staged delta has a truncated base path: {rel}")
        if source.read(1) == b"":
            fail(f"staged delta has an empty payload: {rel}")
    try:
        base = base_bytes.decode("utf-8")
    except UnicodeDecodeError:
        fail(f"staged delta base path is not UTF-8: {rel}")
    if not valid_base_path(base):
        fail(f"staged delta base path is unsafe: {rel}")
    return base


def verify_stage(dest: Path, selected: list[str], sources: dict[str, Path]) -> None:
    actual = release_data.actual_stage_files(dest)
    expected = set(selected)
    if actual != expected:
        missing = sorted(expected - actual)
        extra = sorted(actual - expected)
        fail(
            "delta media tree does not match the manifest selection:\n"
            + "\n".join(
                [f"  missing {rel}" for rel in missing]
                + [f"  extra {rel}" for rel in extra]
            )
        )

    deltas: dict[str, str] = {}
    for rel in selected:
        base = inspect_delta(dest.joinpath(*release_data.path_parts(rel)), rel)
        if base is not None:
            deltas[rel] = base

    selected_set = set(selected)
    missing_bases = sorted(
        {base for base in deltas.values() if base not in selected_set}
    )
    if missing_bases:
        fail("delta base is outside the selected media set: " + ", ".join(missing_bases))
    bad_bases = sorted(
        {
            base
            for base in deltas.values()
            if Path(base).suffix.lower() not in IMAGE_EXTENSIONS
        }
    )
    if bad_bases:
        fail("delta base is not a supported image: " + ", ".join(bad_bases))
    nested = sorted(set(deltas.values()) & set(deltas))
    if nested:
        fail("delta base must be a full image: " + ", ".join(nested))

    staged_total = sum(
        dest.joinpath(*release_data.path_parts(rel)).stat().st_size
        for rel in selected
    )
    source_total = sum(sources[rel].stat().st_size for rel in selected)
    savings = 0.0 if source_total == 0 else 100.0 * (1.0 - staged_total / source_total)
    print(
        f"delta media verified: {len(selected)} files / {staged_total} staged bytes "
        f"({savings:.2f}% smaller raw), patches={len(deltas)}, "
        f"bases={len(set(deltas.values()))}"
    )
    print(f"  staging destination: {dest}")


def diff_rect(
    image: Image.Image,
    base: Image.Image,
    *,
    jpeg: bool,
    threshold: int,
) -> tuple[int, int, int, int]:
    if jpeg:
        diff = ImageChops.difference(as_rgb(image), as_rgb(base))
        red, green, blue = diff.split()
        max_channel = ImageChops.lighter(ImageChops.lighter(red, green), blue)
        if threshold:
            max_channel = max_channel.point(lambda value: 255 if value > threshold else 0)
        bbox = max_channel.getbbox()
    else:
        diff = ImageChops.difference(as_rgba(image), as_rgba(base))
        red, green, blue, alpha = diff.split()
        max_channel = ImageChops.lighter(
            ImageChops.lighter(ImageChops.lighter(red, green), blue), alpha
        )
        if threshold:
            max_channel = max_channel.point(lambda value: 255 if value > threshold else 0)
        bbox = max_channel.getbbox()
    if bbox is None:
        return (0, 0, 1, 1)
    x0, y0, x1, y1 = bbox
    canvas_w, canvas_h = image.size
    if jpeg:
        x0 = max(0, (x0 - PAD_PX) & ~7)
        y0 = max(0, (y0 - PAD_PX) & ~7)
        x1 = min(canvas_w, (x1 + PAD_PX + 7) & ~7)
        y1 = min(canvas_h, (y1 + PAD_PX + 7) & ~7)
    return (x0, y0, x1 - x0, y1 - y0)


def rect_area(rect: tuple[int, int, int, int]) -> int:
    return rect[2] * rect[3]


def encode_patch(image: Image.Image, rect: tuple[int, int, int, int]) -> bytes:
    x, y, width, height = rect
    return webp_lossless(as_rgba(image.crop((x, y, x + width, y + height))))


def write_report(path: Path | None, report: dict[str, object]) -> None:
    if path is None:
        return
    path = path.resolve()
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_name(path.name + ".new")
    temporary.write_text(
        json.dumps(report, indent=2, ensure_ascii=False) + "\n",
        encoding="utf-8",
    )
    temporary.replace(path)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", required=True, type=Path)
    parser.add_argument("--manifest", required=True, type=Path)
    parser.add_argument("--dest", required=True, type=Path)
    parser.add_argument("--report-json", type=Path)
    parser.add_argument("--include-prefix", action="append", default=[])
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument(
        "--verify-only",
        action="store_true",
        help="verify an existing staging tree without reading source pixels or writing files",
    )
    args = parser.parse_args()

    root = args.root.resolve(strict=True)
    if not root.is_dir():
        fail(f"data root is not a directory: {root}")
    prefixes = release_data.normalize_prefixes(args.include_prefix)
    if not prefixes:
        fail("at least one --include-prefix is required")
    entries = release_data.read_manifest(args.manifest.resolve())
    selected = selected_media(entries, prefixes)
    sources = {rel: release_data.resolve_source(root, rel) for rel in selected}

    dest = ensure_safe_dest(args.dest, replacing=not args.verify_only)
    if args.verify_only:
        if args.report_json is not None:
            fail("--report-json cannot be combined with --verify-only")
        if not dest.is_dir():
            fail(f"delta media staging tree missing: {dest}")
        verify_stage(dest, selected, sources)
        return

    image_entries = [
        rel for rel in selected if Path(rel).suffix.lower() in IMAGE_EXTENSIONS
    ]
    image_entry_set = set(image_entries)
    non_images = [rel for rel in selected if rel not in image_entry_set]

    delta_blobs: dict[str, bytes] = {}
    patches: list[dict[str, object]] = []
    kinds: Counter[str] = Counter()
    kind_bytes: defaultdict[str, int] = defaultdict(int)
    by_dir: defaultdict[str, Counter[str]] = defaultdict(Counter)
    groups: defaultdict[tuple[str, str, int, int, bool, bool], list[str]] = defaultdict(list)

    for rel in image_entries:
        source = sources[rel]
        try:
            with Image.open(source) as opened:
                opened.load()
                groups[
                    (
                        str(Path(rel).parent),
                        family_name(rel),
                        opened.width,
                        opened.height,
                        has_alpha(opened),
                        Path(rel).suffix.lower() in {".jpg", ".jpeg"},
                    )
                ].append(rel)
        except OSError as error:
            fail(f"cannot read image {rel}: {error}")

    for group_key, group_entries in sorted(groups.items(), key=lambda item: item[0]):
        group_entries.sort()
        bases: list[tuple[str, Image.Image]] = []
        jpeg = group_key[5]
        for rel in group_entries:
            source = sources[rel]
            source_size = source.stat().st_size
            try:
                with Image.open(source) as opened:
                    opened.load()
                    if not bases:
                        bases.append((rel, opened.copy()))
                        kinds["full"] += 1
                        kind_bytes["full"] += source_size
                        continue

                    best: tuple[float, tuple[int, int, int, int], str] | None = None
                    for base_rel, base_image in bases:
                        rect = diff_rect(
                            opened,
                            base_image,
                            jpeg=jpeg,
                            threshold=JPEG_DIFF_THRESHOLD,
                        )
                        ratio = rect_area(rect) / (opened.width * opened.height)
                        if ratio > MAX_PATCH_AREA_RATIO:
                            continue
                        if best is None or ratio < best[0]:
                            best = (ratio, rect, base_rel)

                    if best is not None:
                        _, rect, base_rel = best
                        payload = encode_patch(opened, rect)
                        blob = pack_delta(opened.size, rect, base_rel, payload)
                        if (
                            len(blob) <= int(source_size * MAX_PATCH_SIZE_RATIO)
                            and source_size - len(blob) >= MIN_SAVE_BYTES
                        ):
                            delta_blobs[rel] = blob
                            kinds["rect_patch"] += 1
                            kind_bytes["rect_patch"] += source_size
                            patches.append(
                                {
                                    "path": rel,
                                    "mode": MODE_RECT_PATCH,
                                    "base": base_rel,
                                    "rect": list(rect),
                                    "source_bytes": source_size,
                                    "delta_bytes": len(blob),
                                }
                            )
                            continue

                    bases.append((rel, opened.copy()))
                    kinds["full"] += 1
                    kind_bytes["full"] += source_size
            except OSError as error:
                fail(f"cannot read image {rel}: {error}")

    delta_paths = set(delta_blobs)
    base_paths = {str(patch["base"]) for patch in patches}
    missing_bases = sorted(base_paths - set(selected))
    delta_bases = sorted(base_paths & delta_paths)
    if missing_bases:
        fail("delta base is outside the selected media set: " + ", ".join(missing_bases))
    if delta_bases:
        fail("delta base must not itself be a delta: " + ", ".join(delta_bases))

    source_total = sum(sources[rel].stat().st_size for rel in selected)
    staged_total = sum(
        len(delta_blobs[rel]) if rel in delta_blobs else sources[rel].stat().st_size
        for rel in selected
    )
    if not args.dry_run:
        if dest.exists():
            shutil.rmtree(dest)
        dest.mkdir(parents=True)
        for rel in selected:
            target = dest.joinpath(*release_data.path_parts(rel))
            target.parent.mkdir(parents=True, exist_ok=True)
            if rel in delta_blobs:
                target.write_bytes(delta_blobs[rel])
            else:
                shutil.copy2(sources[rel], target)
        actual = release_data.actual_stage_files(dest)
        expected = set(selected)
        if actual != expected:
            missing = sorted(expected - actual)
            extra = sorted(actual - expected)
            fail(
                "delta media tree does not match the manifest selection:\n"
                + "\n".join(
                    [f"  missing {rel}" for rel in missing]
                    + [f"  extra {rel}" for rel in extra]
                )
            )
        staged_total = sum(
            dest.joinpath(*release_data.path_parts(rel)).stat().st_size
            for rel in selected
        )

    for rel in selected:
        top = rel.split("/", 1)[0]
        by_dir[top][
            "rect_patch" if rel in delta_paths else "full"
        ] += 1

    dependency_check = {
        "ok": True,
        "base_count": len(base_paths),
        "bases": sorted(base_paths),
        "missing_bases": missing_bases,
        "delta_bases": delta_bases,
        "max_depth": 1 if base_paths else 0,
    }
    report = {
        "entries": len(selected),
        "images": len(image_entries),
        "non_images": len(non_images),
        "full": kinds["full"],
        "patch": kinds["rect_patch"],
        "source_bytes": source_total,
        "staged_bytes": staged_total,
        "delta_bytes": sum(len(blob) for blob in delta_blobs.values()),
        "kinds": dict(kinds),
        "kind_source_bytes": dict(kind_bytes),
        "by_dir": {key: dict(value) for key, value in sorted(by_dir.items())},
        "patches": patches,
        "dependency_check": dependency_check,
    }
    write_report(args.report_json, report)

    savings = 0.0 if source_total == 0 else 100.0 * (1.0 - staged_total / source_total)
    prefix = "dry-run: " if args.dry_run else ""
    print(
        f"delta media: {len(selected)} files / {source_total} bytes -> "
        f"{staged_total} bytes ({savings:.2f}% smaller raw)"
    )
    print(
        f"  images={len(image_entries)} full={kinds['full']} "
        f"rect_patch={kinds['rect_patch']} non_images={len(non_images)}"
    )
    print(f"  {prefix}staging destination: {dest}")
    if args.report_json is not None:
        print(f"  report: {args.report_json}")


if __name__ == "__main__":
    main()
