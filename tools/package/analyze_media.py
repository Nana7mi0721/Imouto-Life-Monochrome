#!/usr/bin/env python3
"""Read-only baseline analysis for the lossless media v2 work order.

The script reads the release manifest, selects the media prefixes used by the
game package, and reports exact byte/pixel statistics.  It never writes to the
data root: the only output is the requested JSON report.

The current-stage model is the pre-JPG-integration baseline requested by the
work order: PNG files use the smaller of the original body and a
pixel-identical lossless WebP body; JPEG and audio files are still copied
byte-for-byte.  JPG -> VP8L is measured separately, including a Pillow RGBA
equality check for every conversion.
"""

from __future__ import annotations

import argparse
import gc
import hashlib
import io
import json
import os
import re
import struct
import sys
import time
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor, as_completed
from dataclasses import dataclass
from pathlib import Path, PurePosixPath
from typing import Any, NoReturn

from PIL import Image, ImageChops

import release_data


SCHEMA = "media-v2-baseline/1"
MEDIA_PREFIXES = [
    "Picture",
    "cg",
    "BGM",
    "SE",
    "CharaChip",
    "SystemFile",
    "BalloonBase_CafeLatte",
]
IMAGE_EXTENSIONS = {".png", ".jpg", ".jpeg"}
PNG_MODES_UNSUPPORTED = {"I", "I;16", "I;16B", "I;16L", "F"}
JPEG_METADATA_MARKERS = {0xE1: "APP1", 0xED: "APP13", 0xFE: "COM"}

DELTA_MAGIC = b"WOLFDLT1"
DELTA_HEADER_LEN = 24
MODE_MASKED_PATCH = 3
MAX_DELTA_DEPTH = 3

MAX_CANDIDATE_BASES = 12
FAMILY_NEIGHBOR_STEPS = (-4, -3, -2, -1, 1, 2, 3, 4)
ENCODE_CANDIDATES = 2
STAR_SAMPLE_LIMIT = 24
THUMBNAIL_SIZE = (9, 8)


class AnalysisError(RuntimeError):
    pass


def fail(message: str) -> NoReturn:
    raise AnalysisError(message)


def ratio(numerator: int, denominator: int) -> float:
    return round(numerator / denominator, 9) if denominator else 0.0


def percent(numerator: int, denominator: int) -> float:
    return round(100.0 * numerator / denominator, 6) if denominator else 0.0


def top_directory(rel: str) -> str:
    return rel.split("/", 1)[0] if "/" in rel else "(root)"


def format_from_extension(rel: str) -> str:
    suffix = PurePosixPath(rel).suffix.lower()
    return {
        ".png": "PNG",
        ".jpg": "JPEG",
        ".jpeg": "JPEG",
        ".ogg": "OGG",
        ".mp3": "MP3",
        ".wav": "WAV",
        ".dat": "DAT",
        ".project": "PROJECT",
        ".mps": "MPS",
        ".ttf": "TTF",
    }.get(suffix, suffix.lstrip(".").upper() or "(none)")


def family_name(rel: str) -> str:
    return re.sub(r"[_-]?[A-Za-z]*\d+$", "", PurePosixPath(rel).stem)


def family_key(rel: str) -> tuple[str, str]:
    return (PurePosixPath(rel).parent.as_posix(), family_name(rel))


def pair_key(left: str, right: str) -> tuple[str, str]:
    return (left, right) if left < right else (right, left)


def webp_lossless(image: Image.Image) -> bytes:
    output = io.BytesIO()
    image.save(
        output,
        format="WEBP",
        lossless=True,
        quality=100,
        method=6,
        exact=True,
    )
    return output.getvalue()


def png_webp_baseline(image: Image.Image) -> bytes | None:
    """Return the current lossless_media PNG WebP body, or None."""
    if image.format != "PNG" or image.mode in PNG_MODES_UNSUPPORTED:
        return None
    if image.mode == "P":
        converted = image.convert(
            "RGBA" if "transparency" in image.info else "RGB"
        )
    elif image.mode in ("RGBA", "LA"):
        converted = image.convert("RGBA")
    elif image.mode != "RGB":
        converted = image.convert("RGB")
    else:
        converted = image
    return webp_lossless(converted)


def load_rgba(source: Path) -> Image.Image:
    with Image.open(source) as opened:
        opened.load()
        if opened.format == "JPEG":
            return opened.convert("RGB").convert("RGBA")
        return opened.convert("RGBA")


def dhash_rgba(image: Image.Image) -> int:
    gray = image.convert("L").resize(THUMBNAIL_SIZE, Image.Resampling.LANCZOS)
    pixels = gray.tobytes()
    value = 0
    for row in range(8):
        offset = row * 9
        for column in range(8):
            value = (value << 1) | (
                pixels[offset + column] > pixels[offset + column + 1]
            )
    return value


def hamming(left: int, right: int) -> int:
    return (left ^ right).bit_count()


def is_strict_gray(rgb: Image.Image) -> bool:
    red, green, blue = rgb.split()
    return red.tobytes() == green.tobytes() == blue.tobytes()


def decode_rgba(body: bytes, what: str) -> bytes:
    try:
        with Image.open(io.BytesIO(body)) as decoded:
            decoded.load()
            return decoded.convert("RGBA").tobytes()
    except OSError as error:
        fail(f"cannot decode {what}: {error}")


def verify_rgba_equal(
    rel: str,
    kind: str,
    expected: bytes,
    actual: bytes,
    size: tuple[int, int],
) -> None:
    if expected == actual:
        return
    try:
        left = Image.frombytes("RGBA", size, expected)
        right = Image.frombytes("RGBA", size, actual)
        difference = ImageChops.difference(left, right)
        max_diff = max(band[1] for band in difference.getextrema())
    except Exception:
        max_diff = "unknown"
    fail(f"{rel}: {kind} pixel mismatch (max channel diff {max_diff})")


@dataclass
class JpegInfo:
    metadata: dict[str, dict[str, int]]
    stripped_body: bytes


def parse_jpeg(data: bytes) -> JpegInfo:
    if len(data) < 4 or data[:2] != b"\xff\xd8":
        fail("not a JPEG stream")

    metadata = {
        name: {"count": 0, "payload_bytes": 0, "segment_bytes": 0}
        for name in ("APP1", "APP13", "COM")
    }
    output = bytearray(data[:2])
    offset = 2
    in_scan = False
    saw_scan = False

    while offset < len(data):
        if in_scan:
            scan_start = offset
            while offset < len(data):
                if data[offset] != 0xFF:
                    offset += 1
                    continue
                if offset + 1 >= len(data):
                    fail("truncated JPEG scan")
                marker = data[offset + 1]
                if marker == 0x00 or 0xD0 <= marker <= 0xD7:
                    offset += 2
                    continue
                if marker == 0xFF:
                    offset += 1
                    continue
                break
            if offset >= len(data):
                fail("truncated JPEG scan")
            output.extend(data[scan_start:offset])
            in_scan = False

        marker_start = offset
        if data[offset] != 0xFF:
            fail(f"invalid JPEG marker at offset {offset}")
        offset += 1
        while offset < len(data) and data[offset] == 0xFF:
            offset += 1
        if offset >= len(data):
            fail("truncated JPEG marker")
        marker = data[offset]
        offset += 1

        if marker == 0xD9:
            output.extend(data[marker_start:])
            return JpegInfo(metadata=metadata, stripped_body=bytes(output))
        if marker == 0xD8:
            fail("unexpected nested JPEG SOI")
        if marker == 0x01 or 0xD0 <= marker <= 0xD7:
            output.extend(data[marker_start:offset])
            continue

        if offset + 2 > len(data):
            fail("truncated JPEG segment length")
        length = int.from_bytes(data[offset : offset + 2], "big")
        if length < 2:
            fail("invalid JPEG segment length")
        segment_end = offset + length
        if segment_end > len(data):
            fail("JPEG segment exceeds file")

        name = JPEG_METADATA_MARKERS.get(marker)
        if name is None:
            output.extend(data[marker_start:segment_end])
        else:
            metadata[name]["count"] += 1
            metadata[name]["payload_bytes"] += length - 2
            metadata[name]["segment_bytes"] += segment_end - marker_start

        offset = segment_end
        if marker == 0xDA:
            in_scan = True
            saw_scan = True
        elif marker == 0xDC and saw_scan:
            in_scan = True

    fail("JPEG stream has no EOI marker")


@dataclass
class ImageRecord:
    rel: str
    source: Path
    directory: str
    format: str
    width: int
    height: int
    mode: str
    original_bytes: int
    file_sha256: str
    pixel_sha256: str
    opaque: bool
    dhash: int
    current_stage_kind: str
    current_stage_bytes: int
    best_full_kind: str
    best_full_bytes: int
    webp_bytes: int | None
    webp_hit: bool
    webp_saved_bytes: int
    webp_verified: bool
    jpg_webp_bytes: int | None = None
    jpg_webp_verified: bool = False
    jpg_strict_gray: bool | None = None
    jpg_stripped_bytes: int | None = None
    jpg_stripped_verified: bool = False
    jpg_metadata: dict[str, dict[str, int]] | None = None

    def to_report(self) -> dict[str, Any]:
        result: dict[str, Any] = {
            "path": self.rel,
            "directory": self.directory,
            "format": self.format,
            "width": self.width,
            "height": self.height,
            "mode": self.mode,
            "original_bytes": self.original_bytes,
            "current_stage_kind": self.current_stage_kind,
            "current_stage_bytes": self.current_stage_bytes,
            "best_full_kind": self.best_full_kind,
            "best_full_bytes": self.best_full_bytes,
            "opaque": self.opaque,
            "pixel_sha256": self.pixel_sha256,
            "file_sha256": self.file_sha256,
        }
        if self.format == "PNG":
            result["png_webp"] = {
                "bytes": self.webp_bytes,
                "hit": self.webp_hit,
                "saved_bytes": self.webp_saved_bytes,
                "verified": self.webp_verified,
            }
        if self.format == "JPEG" and self.jpg_webp_bytes is not None:
            result["jpg"] = {
                "strict_gray": self.jpg_strict_gray,
                "metadata": self.jpg_metadata,
                "stripped_bytes": self.jpg_stripped_bytes,
                "stripped_verified": self.jpg_stripped_verified,
                "webp_bytes": self.jpg_webp_bytes,
                "webp_hit": self.webp_hit,
                "webp_saved_bytes": self.webp_saved_bytes,
                "webp_verified": self.jpg_webp_verified,
            }
        return result


@dataclass
class NonImageRecord:
    rel: str
    directory: str
    format: str
    original_bytes: int

    def to_report(self) -> dict[str, Any]:
        return {
            "path": self.rel,
            "directory": self.directory,
            "format": self.format,
            "original_bytes": self.original_bytes,
        }


def analyze_image(source: Path, rel: str) -> ImageRecord:
    try:
        data = source.read_bytes()
        with Image.open(io.BytesIO(data)) as opened:
            opened.load()
            image_format = opened.format
            if image_format not in ("PNG", "JPEG"):
                fail(f"{rel}: unsupported image format {image_format!r}")
            width, height = opened.size
            mode = opened.mode

            if image_format == "JPEG":
                rgb = opened.convert("RGB")
                rgba = rgb.convert("RGBA")
            else:
                rgba = opened.convert("RGBA")
            rgba_bytes = rgba.tobytes()
            opaque = rgba.getchannel("A").getextrema() == (255, 255)
            thumbnail_hash = dhash_rgba(rgba)
            pixel_sha256 = hashlib.sha256(
                struct.pack("<II", width, height) + rgba_bytes
            ).hexdigest()
            file_sha256 = hashlib.sha256(data).hexdigest()

            if image_format == "PNG":
                webp = png_webp_baseline(opened)
                webp_verified = False
                if webp is not None:
                    actual = decode_rgba(webp, f"{rel} PNG VP8L")
                    verify_rgba_equal(
                        rel, "PNG VP8L", rgba_bytes, actual, (width, height)
                    )
                    webp_verified = True
                webp_bytes = len(webp) if webp is not None else None
                webp_hit = webp_bytes is not None and webp_bytes < len(data)
                webp_saved = (
                    len(data) - webp_bytes
                    if webp_hit and webp_bytes is not None
                    else 0
                )
                if webp_hit and webp_bytes is not None:
                    current_kind = "reencoded"
                    current_bytes = webp_bytes
                else:
                    current_kind = "copied"
                    current_bytes = len(data)
                return ImageRecord(
                    rel=rel,
                    source=source,
                    directory=top_directory(rel),
                    format=image_format,
                    width=width,
                    height=height,
                    mode=mode,
                    original_bytes=len(data),
                    file_sha256=file_sha256,
                    pixel_sha256=pixel_sha256,
                    opaque=opaque,
                    dhash=thumbnail_hash,
                    current_stage_kind=current_kind,
                    current_stage_bytes=current_bytes,
                    best_full_kind=current_kind,
                    best_full_bytes=current_bytes,
                    webp_bytes=webp_bytes,
                    webp_hit=webp_hit,
                    webp_saved_bytes=webp_saved,
                    webp_verified=webp_verified,
                )

            jpeg_info = parse_jpeg(data)
            stripped_actual = decode_rgba(
                jpeg_info.stripped_body, f"{rel} metadata-stripped JPEG"
            )
            verify_rgba_equal(
                rel,
                "metadata-stripped JPEG",
                rgba_bytes,
                stripped_actual,
                (width, height),
            )
            webp = webp_lossless(rgb)
            webp_actual = decode_rgba(webp, f"{rel} JPG VP8L")
            verify_rgba_equal(
                rel, "JPG VP8L", rgba_bytes, webp_actual, (width, height)
            )

            stripped_bytes = len(jpeg_info.stripped_body)
            best_bytes = len(data)
            best_kind = "copied"
            if stripped_bytes < best_bytes:
                best_bytes = stripped_bytes
                best_kind = "stripped"
            if len(webp) < best_bytes:
                best_bytes = len(webp)
                best_kind = "reencoded"

            return ImageRecord(
                rel=rel,
                source=source,
                directory=top_directory(rel),
                format=image_format,
                width=width,
                height=height,
                mode=mode,
                original_bytes=len(data),
                file_sha256=file_sha256,
                pixel_sha256=pixel_sha256,
                opaque=opaque,
                dhash=thumbnail_hash,
                current_stage_kind="copied",
                current_stage_bytes=len(data),
                best_full_kind=best_kind,
                best_full_bytes=best_bytes,
                webp_bytes=None,
                webp_hit=len(webp) < len(data),
                webp_saved_bytes=max(0, len(data) - len(webp)),
                webp_verified=False,
                jpg_webp_bytes=len(webp),
                jpg_webp_verified=True,
                jpg_strict_gray=is_strict_gray(rgb),
                jpg_stripped_bytes=stripped_bytes,
                jpg_stripped_verified=True,
                jpg_metadata=jpeg_info.metadata,
            )
    except OSError as error:
        fail(f"{rel}: cannot decode image: {error}")


def analyze_non_image(source: Path, rel: str) -> NonImageRecord:
    return NonImageRecord(
        rel=rel,
        directory=top_directory(rel),
        format=format_from_extension(rel),
        original_bytes=source.stat().st_size,
    )


@dataclass(frozen=True)
class EdgeMetrics:
    rect: tuple[int, int, int, int]
    changed_pixels: int
    rect_area_ratio: float
    changed_pixel_ratio: float

    @property
    def rect_area(self) -> int:
        return self.rect[2] * self.rect[3]

    @property
    def proxy(self) -> int:
        return self.changed_pixels * 4 + self.rect_area


@dataclass(frozen=True)
class PatchResult:
    base: str
    target: str
    rect: tuple[int, int, int, int]
    changed_pixels: int
    payload_bytes: int
    blob_bytes: int
    verified: bool

    def to_report(self, full_bytes: int, size: tuple[int, int]) -> dict[str, Any]:
        pixels = size[0] * size[1]
        return {
            "base": self.base,
            "rect": list(self.rect),
            "rect_area_ratio": ratio(self.rect[2] * self.rect[3], pixels),
            "changed_pixels": self.changed_pixels,
            "changed_pixel_ratio": ratio(self.changed_pixels, pixels),
            "payload_bytes": self.payload_bytes,
            "blob_bytes": self.blob_bytes,
            "full_bytes": full_bytes,
            "saving_bytes": full_bytes - self.blob_bytes,
            "selected": self.blob_bytes < full_bytes,
            "verified": self.verified,
        }


def diff_metrics(target: Image.Image, base: Image.Image) -> EdgeMetrics:
    difference = ImageChops.difference(target, base)
    red, green, blue, alpha = difference.split()
    mask = ImageChops.lighter(
        ImageChops.lighter(ImageChops.lighter(red, green), blue), alpha
    )
    bbox = mask.getbbox()
    pixels = mask.width * mask.height
    if bbox is None:
        return EdgeMetrics(
            rect=(0, 0, 1, 1),
            changed_pixels=0,
            rect_area_ratio=ratio(1, pixels),
            changed_pixel_ratio=0.0,
        )
    x0, y0, x1, y1 = bbox
    rect = (x0, y0, x1 - x0, y1 - y0)
    histogram = mask.histogram()
    changed = pixels - histogram[0]
    return EdgeMetrics(
        rect=rect,
        changed_pixels=changed,
        rect_area_ratio=ratio(rect[2] * rect[3], pixels),
        changed_pixel_ratio=ratio(changed, pixels),
    )


def build_mode3_patch(
    target: Image.Image,
    base: Image.Image,
    rect: tuple[int, int, int, int],
) -> Image.Image:
    x, y, width, height = rect
    target_crop = target.crop((x, y, x + width, y + height))
    base_crop = base.crop((x, y, x + width, y + height))
    difference = ImageChops.difference(target_crop, base_crop)
    red, green, blue, alpha = difference.split()
    mask = ImageChops.lighter(
        ImageChops.lighter(ImageChops.lighter(red, green), blue), alpha
    ).point(lambda value: 255 if value else 0)
    patch = Image.new("RGBA", (width, height), (0, 0, 0, 0))
    patch.paste(target_crop, (0, 0), mask)
    return patch


def verify_mode3_patch(
    rel: str,
    target: Image.Image,
    base: Image.Image,
    rect: tuple[int, int, int, int],
    payload: bytes,
) -> None:
    x, y, width, height = rect
    try:
        with Image.open(io.BytesIO(payload)) as decoded:
            decoded.load()
            patch = decoded.convert("RGBA")
    except OSError as error:
        fail(f"{rel}: cannot decode Mode 3 patch: {error}")
    if patch.size != (width, height):
        fail(
            f"{rel}: Mode 3 patch size {patch.size} != rect {(width, height)}"
        )
    alpha_histogram = patch.getchannel("A").histogram()
    if any(alpha_histogram[1:255]) or any(alpha_histogram[256:]):
        fail(f"{rel}: Mode 3 patch contains alpha values other than 0/255")
    composed = base.copy()
    region = composed.crop((x, y, x + width, y + height))
    region.paste(patch, (0, 0), patch.getchannel("A"))
    composed.paste(region, (x, y))
    if composed.tobytes() != target.tobytes():
        fail(f"{rel}: Mode 3 patch does not reconstruct the target exactly")


def encode_mode3(
    target: Image.Image,
    base: Image.Image,
    rect: tuple[int, int, int, int],
    base_rel: str,
    target_rel: str,
    changed_pixels: int,
) -> PatchResult:
    patch = build_mode3_patch(target, base, rect)
    alpha_histogram = patch.getchannel("A").histogram()
    if any(alpha_histogram[1:255]) or any(alpha_histogram[256:]):
        fail(f"{target_rel}: Mode 3 patch mask has invalid alpha")
    encoded_changed = sum(alpha_histogram[1:])
    if encoded_changed != changed_pixels:
        fail(
            f"{target_rel}: Mode 3 mask changed pixels {encoded_changed} "
            f"!= diff pixels {changed_pixels}"
        )
    payload = webp_lossless(patch)
    blob_bytes = (
        DELTA_HEADER_LEN + len(base_rel.encode("utf-8")) + len(payload)
    )
    verify_mode3_patch(target_rel, target, base, rect, payload)
    return PatchResult(
        base=base_rel,
        target=target_rel,
        rect=rect,
        changed_pixels=changed_pixels,
        payload_bytes=len(payload),
        blob_bytes=blob_bytes,
        verified=True,
    )


def candidate_base_paths(
    target: ImageRecord,
    bucket: list[ImageRecord],
) -> list[str]:
    ordered = sorted(bucket, key=lambda record: record.rel)
    index = ordered.index(target)
    target_family = family_name(target.rel)
    picked: list[str] = []

    def add(path: str) -> None:
        if path != target.rel and path not in picked:
            picked.append(path)

    for step in FAMILY_NEIGHBOR_STEPS:
        candidate_index = index + step
        if 0 <= candidate_index < len(ordered):
            candidate = ordered[candidate_index]
            if family_name(candidate.rel) == target_family:
                add(candidate.rel)

    nearest = sorted(
        (record for record in bucket if record.rel != target.rel),
        key=lambda record: (
            hamming(target.dhash, record.dhash),
            abs(target.original_bytes - record.original_bytes),
            record.rel,
        ),
    )
    for record in nearest:
        if len(picked) >= MAX_CANDIDATE_BASES:
            break
        add(record.rel)
    return picked[:MAX_CANDIDATE_BASES]


def scan_bucket(
    sources: dict[str, Path],
    records: list[ImageRecord],
    jobs: int,
) -> tuple[dict[str, list[str]], dict[tuple[str, str], EdgeMetrics], dict[str, Image.Image]]:
    ordered = sorted(records, key=lambda record: record.rel)
    bases = {
        record.rel: candidate_base_paths(record, ordered) for record in ordered
    }
    pairs: set[tuple[str, str]] = set()
    for rel, candidates in bases.items():
        for base in candidates:
            pairs.add(pair_key(rel, base))

    images = {
        record.rel: load_rgba(sources[record.rel]) for record in ordered
    }

    def work(pair: tuple[str, str]) -> tuple[tuple[str, str], EdgeMetrics]:
        left, right = pair
        return pair, diff_metrics(images[left], images[right])

    metrics: dict[tuple[str, str], EdgeMetrics] = {}
    with ThreadPoolExecutor(max_workers=jobs) as pool:
        for pair, result in pool.map(work, sorted(pairs)):
            metrics[pair] = result
    return bases, metrics, images


def encode_batch(
    tasks: list[tuple[str, str, tuple[int, int, int, int]]],
    images: dict[str, Image.Image],
    records_by_rel: dict[str, ImageRecord],
    cache: dict[tuple[str, str], PatchResult],
    jobs: int,
) -> None:
    pending: dict[tuple[str, str], tuple[str, str, tuple[int, int, int, int]]] = {}
    for base, target, rect in tasks:
        key = (base, target)
        if key in cache or key in pending:
            continue
        if not (records_by_rel[target].opaque and records_by_rel[base].opaque):
            continue
        pending[key] = (base, target, rect)
    if not pending:
        return

    def work(
        item: tuple[tuple[str, str], tuple[str, str, tuple[int, int, int, int]]]
    ) -> tuple[tuple[str, str], PatchResult]:
        key, (base, target, rect) = item
        metrics = diff_metrics(images[target], images[base])
        if metrics.rect != rect:
            fail(f"{target}: patch rect changed during encoding")
        return key, encode_mode3(
            images[target],
            images[base],
            rect,
            base,
            target,
            metrics.changed_pixels,
        )

    with ThreadPoolExecutor(max_workers=jobs) as pool:
        futures = {
            pool.submit(work, (key, item)): key
            for key, item in pending.items()
        }
        for future in as_completed(futures):
            key, result = future.result()
            cache[key] = result


def star_family_edges(records: list[ImageRecord]) -> list[tuple[str, str]]:
    families: defaultdict[tuple[str, str], list[ImageRecord]] = defaultdict(list)
    for record in records:
        families[family_key(record.rel)].append(record)
    edges: list[tuple[str, str]] = []
    for key in sorted(families):
        opaque = sorted(
            (record for record in families[key] if record.opaque),
            key=lambda record: record.rel,
        )
        if len(opaque) < 2:
            continue
        root = opaque[0]
        for target in opaque[1:]:
            edges.append((root.rel, target.rel))
    return edges


def star_bucket_edges(records: list[ImageRecord]) -> list[tuple[str, str]]:
    opaque = sorted(
        (record for record in records if record.opaque),
        key=lambda record: record.rel,
    )
    if len(opaque) < 2:
        return []
    root = min(
        opaque,
        key=lambda record: (
            sum(hamming(record.dhash, other.dhash) for other in opaque),
            record.rel,
        ),
    )
    return [(root.rel, target.rel) for target in opaque if target.rel != root.rel]


def sample_edges(
    edges: list[tuple[str, str]],
    limit: int,
) -> list[tuple[str, str]]:
    ordered = sorted(edges)
    if len(ordered) <= limit:
        return ordered
    if limit <= 1:
        return ordered[:1]
    indices = sorted(
        {
            round(index * (len(ordered) - 1) / (limit - 1))
            for index in range(limit)
        }
    )
    return [ordered[index] for index in indices]


def star_estimate(
    records: list[ImageRecord],
    edges: list[tuple[str, str]],
    sampled_edges: list[tuple[str, str]],
    cache: dict[tuple[str, str], PatchResult],
    full_bytes: dict[str, int],
) -> dict[str, Any]:
    full_total = sum(full_bytes.values())
    by_rel = {record.rel: record for record in records}
    sampled_details: list[dict[str, Any]] = []
    selected_samples = 0
    sample_savings = 0
    for base_rel, target_rel in sampled_edges:
        patch = cache.get((base_rel, target_rel))
        if patch is None:
            continue
        full = full_bytes[target_rel]
        saving = max(0, full - patch.blob_bytes)
        if saving:
            selected_samples += 1
        sample_savings += saving
        target = by_rel[target_rel]
        detail = patch.to_report(full, (target.width, target.height))
        detail["depth"] = 1
        detail["sampled"] = True
        detail["saving_bytes"] = saving
        sampled_details.append(detail)

    sampled_count = len(sampled_details)
    if sampled_count == 0:
        return {
            "staged_bytes": full_total,
            "savings_bytes": 0,
            "savings_pct": 0.0,
            "delta_count": 0,
            "root_count": len(records),
            "depth_histogram": {},
            "attempted_edge_count": len(edges),
            "sampling": {
                "edge_count": len(edges),
                "sampled_edge_count": 0,
                "sample_limit": STAR_SAMPLE_LIMIT,
                "extrapolated": False,
            },
            "edges": [],
        }

    scale = len(edges) / sampled_count if sampled_count else 0.0
    estimated_savings = round(sample_savings * scale)
    estimated_delta_count = round(selected_samples * scale)
    staged = max(0, full_total - estimated_savings)
    savings = full_total - staged
    for detail in sampled_details:
        detail["weight"] = round(scale, 6)
    return {
        "staged_bytes": staged,
        "savings_bytes": savings,
        "savings_pct": percent(savings, full_total),
        "delta_count": estimated_delta_count,
        "root_count": len(records) - estimated_delta_count,
        "depth_histogram": (
            {"1": estimated_delta_count} if estimated_delta_count else {}
        ),
        "attempted_edge_count": len(edges),
        "sampling": {
            "edge_count": len(edges),
            "sampled_edge_count": sampled_count,
            "sample_limit": STAR_SAMPLE_LIMIT,
            "extrapolated": sampled_count < len(edges),
        },
        "edges": sampled_details,
    }


def would_cycle(
    parent: dict[str, str],
    target: str,
    base: str,
) -> bool:
    current = base
    seen: set[str] = set()
    while current in parent:
        if current in seen:
            fail(f"delta dependency cycle at {target}")
        if current == target:
            return True
        seen.add(current)
        current = parent[current]
    return current == target


def depth_of(parent: dict[str, str], rel: str) -> int:
    depth = 0
    current = rel
    seen: set[str] = set()
    while current in parent:
        if current in seen:
            fail(f"delta dependency cycle at {rel}")
        seen.add(current)
        current = parent[current]
        depth += 1
    return depth


def max_depth(parent: dict[str, str]) -> int:
    maximum = 0
    for rel in parent:
        maximum = max(maximum, depth_of(parent, rel))
    return maximum


def greedy_depth3_tree(
    records: list[ImageRecord],
    candidates: dict[str, list[PatchResult]],
    full_bytes: dict[str, int],
) -> dict[str, Any]:
    candidates_by_target: dict[str, list[PatchResult]] = {}
    for record in records:
        possible = [
            patch
            for patch in candidates.get(record.rel, [])
            if patch.blob_bytes < full_bytes[record.rel]
        ]
        possible.sort(key=lambda patch: (patch.blob_bytes, patch.base))
        candidates_by_target[record.rel] = possible

    def potential(record: ImageRecord) -> int:
        possible = candidates_by_target[record.rel]
        if not possible:
            return 0
        return full_bytes[record.rel] - possible[0].blob_bytes

    order = sorted(
        records,
        key=lambda record: (-potential(record), record.rel),
    )
    parent: dict[str, str] = {}
    chosen: dict[str, PatchResult] = {}

    for target in order:
        if not target.opaque:
            continue
        for patch in candidates_by_target[target.rel]:
            base = patch.base
            if would_cycle(parent, target.rel, base):
                continue
            parent[target.rel] = base
            if max_depth(parent) <= MAX_DELTA_DEPTH:
                chosen[target.rel] = patch
                break
            del parent[target.rel]

    depths = {
        record.rel: depth_of(parent, record.rel) for record in records
    }
    if depths and max(depths.values()) > MAX_DELTA_DEPTH:
        fail("greedy tree exceeded the depth bound")

    staged = 0
    edges: list[dict[str, Any]] = []
    for record in sorted(records, key=lambda item: item.rel):
        patch = chosen.get(record.rel)
        if patch is None:
            staged += full_bytes[record.rel]
            continue
        staged += patch.blob_bytes
        edge = patch.to_report(
            full_bytes[record.rel], (record.width, record.height)
        )
        edge["depth"] = depths[record.rel]
        edges.append(edge)

    full_total = sum(full_bytes.values())
    savings = full_total - staged
    depth_counts = Counter(
        depth for depth in depths.values() if depth > 0
    )
    return {
        "staged_bytes": staged,
        "savings_bytes": savings,
        "savings_pct": percent(savings, full_total),
        "delta_count": len(chosen),
        "root_count": len(records) - len(chosen),
        "depth_histogram": {
            str(depth): depth_counts[depth]
            for depth in sorted(depth_counts)
        },
        "candidate_edge_count": sum(
            len(value) for value in candidates_by_target.values()
        ),
        "edges": edges,
    }


def analyze_bucket(
    sources: dict[str, Path],
    records: list[ImageRecord],
    jobs: int,
    cache: dict[tuple[str, str], PatchResult],
) -> tuple[
    list[dict[str, Any]],
    dict[str, Any],
    dict[str, Any],
    dict[str, Any],
    int,
]:
    records_by_rel = {record.rel: record for record in records}
    bases, metrics, images = scan_bucket(sources, records, jobs)

    choices: dict[str, tuple[list[tuple[str, EdgeMetrics]], list[tuple[str, EdgeMetrics]]]] = {}
    tasks: list[tuple[str, str, tuple[int, int, int, int]]] = []
    for target in sorted(records, key=lambda record: record.rel):
        evaluated: list[tuple[str, EdgeMetrics]] = []
        for base_rel in bases[target.rel]:
            evaluated.append(
                (base_rel, metrics[pair_key(target.rel, base_rel)])
            )
        evaluated.sort(key=lambda item: (item[1].proxy, item[0]))

        encoded: list[tuple[str, EdgeMetrics]] = []
        if target.opaque:
            for base_rel, edge_metrics in evaluated:
                if not records_by_rel[base_rel].opaque:
                    continue
                encoded.append((base_rel, edge_metrics))
                if len(encoded) >= ENCODE_CANDIDATES:
                    break
        choices[target.rel] = (evaluated, encoded)
        for base_rel, edge_metrics in encoded:
            tasks.append((base_rel, target.rel, edge_metrics.rect))

    encode_batch(tasks, images, records_by_rel, cache, jobs)

    candidates: list[dict[str, Any]] = []
    for target in sorted(records, key=lambda record: record.rel):
        evaluated, encoded = choices[target.rel]
        encoded_results = [
            cache[(base_rel, target.rel)]
            for base_rel, _ in encoded
            if (base_rel, target.rel) in cache
        ]
        encoded_results.sort(key=lambda patch: (patch.blob_bytes, patch.base))

        if encoded_results:
            best_patch = encoded_results[0]
            best_base = best_patch.base
            best_metrics = dict(evaluated)[best_base]
        elif evaluated:
            best_patch = None
            best_base, best_metrics = evaluated[0]
        else:
            best_patch = None
            best_base = None
            best_metrics = None

        row: dict[str, Any] = {
            "path": target.rel,
            "width": target.width,
            "height": target.height,
            "mode3_eligible": target.opaque,
            "edges_scanned": len(evaluated),
            "encoded_bases": len(encoded_results),
            "best_base": best_base,
            "rect": list(best_metrics.rect) if best_metrics else None,
            "rect_area_ratio": (
                best_metrics.rect_area_ratio if best_metrics else None
            ),
            "changed_pixels": (
                best_metrics.changed_pixels if best_metrics else None
            ),
            "changed_pixel_ratio": (
                best_metrics.changed_pixel_ratio if best_metrics else None
            ),
            "patch": (
                best_patch.to_report(
                    target.best_full_bytes, (target.width, target.height)
                )
                if best_patch is not None
                else None
            ),
            "alternatives": [
                patch.to_report(
                    target.best_full_bytes, (target.width, target.height)
                )
                for patch in encoded_results
            ],
        }
        candidates.append(row)

    family_edges = star_family_edges(records)
    bucket_edges = star_bucket_edges(records)
    sampled_family_edges = sample_edges(family_edges, STAR_SAMPLE_LIMIT)
    sampled_bucket_edges = sample_edges(bucket_edges, STAR_SAMPLE_LIMIT)
    full_bytes = {
        record.rel: record.best_full_bytes for record in records
    }
    star_tasks: list[tuple[str, str, tuple[int, int, int, int]]] = []
    for base_rel, target_rel in sorted(
        set(sampled_family_edges + sampled_bucket_edges)
    ):
        key = (base_rel, target_rel)
        if key in cache:
            continue
        edge_metrics = metrics.get(pair_key(base_rel, target_rel))
        if edge_metrics is None:
            edge_metrics = diff_metrics(
                images[target_rel], images[base_rel]
            )
        star_tasks.append((base_rel, target_rel, edge_metrics.rect))
    encode_batch(star_tasks, images, records_by_rel, cache, jobs)

    star_family = star_estimate(
        records,
        family_edges,
        sampled_family_edges,
        cache,
        full_bytes,
    )
    star_bucket = star_estimate(
        records,
        bucket_edges,
        sampled_bucket_edges,
        cache,
        full_bytes,
    )
    tree_candidates = {
        target: [
            cache[(base_rel, target)]
            for base_rel, _ in choices[target][1]
            if (base_rel, target) in cache
        ]
        for target in choices
    }
    tree = greedy_depth3_tree(
        records, tree_candidates, full_bytes
    )

    del images
    gc.collect()
    return candidates, star_family, star_bucket, tree, len(metrics)


def aggregate_estimate(
    bucket_estimates: list[dict[str, Any]],
    key: str,
    full_total: int,
) -> dict[str, Any]:
    staged = sum(estimate[key]["staged_bytes"] for estimate in bucket_estimates)
    delta_count = sum(
        estimate[key]["delta_count"] for estimate in bucket_estimates
    )
    root_count = sum(
        estimate[key]["root_count"] for estimate in bucket_estimates
    )
    depth_counts: Counter[str] = Counter()
    edges: list[dict[str, Any]] = []
    for estimate in bucket_estimates:
        depth_counts.update(estimate[key]["depth_histogram"])
        edges.extend(estimate[key]["edges"])
    savings = full_total - staged
    result = {
        "staged_bytes": staged,
        "savings_bytes": savings,
        "savings_pct": percent(savings, full_total),
        "delta_count": delta_count,
        "root_count": root_count,
        "depth_histogram": {
            depth: depth_counts[depth] for depth in sorted(depth_counts)
        },
        "edges": edges,
    }
    if bucket_estimates and "sampling" in bucket_estimates[0][key]:
        result["attempted_edge_count"] = sum(
            estimate[key]["attempted_edge_count"]
            for estimate in bucket_estimates
        )
        result["sampling"] = {
            "edge_count": sum(
                estimate[key]["sampling"]["edge_count"]
                for estimate in bucket_estimates
            ),
            "sampled_edge_count": sum(
                estimate[key]["sampling"]["sampled_edge_count"]
                for estimate in bucket_estimates
            ),
            "sample_limit": STAR_SAMPLE_LIMIT,
            "extrapolated_bucket_count": sum(
                int(estimate[key]["sampling"]["extrapolated"])
                for estimate in bucket_estimates
            ),
        }
    if bucket_estimates and "candidate_edge_count" in bucket_estimates[0][key]:
        result["candidate_edge_count"] = sum(
            estimate[key]["candidate_edge_count"]
            for estimate in bucket_estimates
        )
    return result


def group_records(
    records: list[ImageRecord | NonImageRecord],
) -> tuple[
    list[dict[str, Any]],
    list[dict[str, Any]],
    list[dict[str, Any]],
    dict[str, Any],
]:
    total_original = sum(record.original_bytes for record in records)
    total_current = sum(
        record.current_stage_bytes
        if isinstance(record, ImageRecord)
        else record.original_bytes
        for record in records
    )
    total_projected = sum(
        (
            min(record.original_bytes, record.jpg_webp_bytes)
            if isinstance(record, ImageRecord)
            and record.format == "JPEG"
            and record.jpg_webp_bytes is not None
            else (
                record.current_stage_bytes
                if isinstance(record, ImageRecord)
                else record.original_bytes
            )
        )
        for record in records
    )
    total_future = sum(
        record.best_full_bytes
        if isinstance(record, ImageRecord)
        else record.original_bytes
        for record in records
    )

    group_stats: defaultdict[tuple[str, str], dict[str, Any]] = defaultdict(
        lambda: {
            "count": 0,
            "image_count": 0,
            "non_image_count": 0,
            "png_count": 0,
            "jpg_count": 0,
            "original_bytes": 0,
            "current_stage_bytes": 0,
            "jpg_webp_projected_bytes": 0,
            "future_full_bytes": 0,
            "webp_hit_count": 0,
            "webp_saved_bytes": 0,
            "copied_count": 0,
            "reencoded_count": 0,
            "stripped_count": 0,
        }
    )
    for record in records:
        stats = group_stats[(record.directory, record.format)]
        stats["count"] += 1
        stats["original_bytes"] += record.original_bytes
        if isinstance(record, ImageRecord):
            stats["image_count"] += 1
            stats["current_stage_bytes"] += record.current_stage_bytes
            stats["future_full_bytes"] += record.best_full_bytes
            stats["webp_hit_count"] += int(record.webp_hit)
            stats["webp_saved_bytes"] += record.webp_saved_bytes
            if record.format == "PNG":
                stats["png_count"] += 1
                stats["jpg_webp_projected_bytes"] += record.current_stage_bytes
            else:
                stats["jpg_count"] += 1
                assert record.jpg_webp_bytes is not None
                stats["jpg_webp_projected_bytes"] += min(
                    record.original_bytes, record.jpg_webp_bytes
                )
            stats[record.current_stage_kind + "_count"] += 1
            if record.best_full_kind == "stripped":
                stats["stripped_count"] += 1
        else:
            stats["non_image_count"] += 1
            stats["current_stage_bytes"] += record.original_bytes
            stats["jpg_webp_projected_bytes"] += record.original_bytes
            stats["future_full_bytes"] += record.original_bytes
            stats["copied_count"] += 1

    by_directory_format: list[dict[str, Any]] = []
    for (directory, file_format), stats in sorted(group_stats.items()):
        item = dict(stats)
        item["directory"] = directory
        item["format"] = file_format
        item["original_pct"] = percent(
            stats["original_bytes"], total_original
        )
        item["current_stage_pct"] = percent(
            stats["current_stage_bytes"], total_current
        )
        item["future_full_pct"] = percent(
            stats["future_full_bytes"], total_future
        )
        by_directory_format.append(item)

    directory_stats: defaultdict[str, dict[str, Any]] = defaultdict(
        lambda: {
            "count": 0,
            "original_bytes": 0,
            "current_stage_bytes": 0,
            "jpg_webp_projected_bytes": 0,
            "future_full_bytes": 0,
            "webp_hit_count": 0,
            "webp_saved_bytes": 0,
            "formats": Counter(),
        }
    )
    for record in records:
        stats = directory_stats[record.directory]
        stats["count"] += 1
        stats["original_bytes"] += record.original_bytes
        stats["current_stage_bytes"] += (
            record.current_stage_bytes
            if isinstance(record, ImageRecord)
            else record.original_bytes
        )
        if isinstance(record, ImageRecord):
            stats["future_full_bytes"] += record.best_full_bytes
            stats["webp_hit_count"] += int(record.webp_hit)
            stats["webp_saved_bytes"] += record.webp_saved_bytes
            if record.format == "JPEG" and record.jpg_webp_bytes is not None:
                stats["jpg_webp_projected_bytes"] += min(
                    record.original_bytes, record.jpg_webp_bytes
                )
            else:
                stats["jpg_webp_projected_bytes"] += record.current_stage_bytes
        else:
            stats["future_full_bytes"] += record.original_bytes
            stats["jpg_webp_projected_bytes"] += record.original_bytes
        stats["formats"][record.format] += 1

    by_directory: list[dict[str, Any]] = []
    for directory, stats in sorted(directory_stats.items()):
        item = dict(stats)
        item["directory"] = directory
        item["formats"] = {
            key: stats["formats"][key] for key in sorted(stats["formats"])
        }
        item["original_pct"] = percent(
            stats["original_bytes"], total_original
        )
        item["current_stage_pct"] = percent(
            stats["current_stage_bytes"], total_current
        )
        item["future_full_pct"] = percent(
            stats["future_full_bytes"], total_future
        )
        by_directory.append(item)

    format_stats: defaultdict[str, dict[str, Any]] = defaultdict(
        lambda: {
            "count": 0,
            "original_bytes": 0,
            "current_stage_bytes": 0,
            "jpg_webp_projected_bytes": 0,
            "future_full_bytes": 0,
            "webp_hit_count": 0,
            "webp_saved_bytes": 0,
        }
    )
    for record in records:
        stats = format_stats[record.format]
        stats["count"] += 1
        stats["original_bytes"] += record.original_bytes
        stats["current_stage_bytes"] += (
            record.current_stage_bytes
            if isinstance(record, ImageRecord)
            else record.original_bytes
        )
        stats["future_full_bytes"] += (
            record.best_full_bytes
            if isinstance(record, ImageRecord)
            else record.original_bytes
        )
        if isinstance(record, ImageRecord):
            stats["webp_hit_count"] += int(record.webp_hit)
            stats["webp_saved_bytes"] += record.webp_saved_bytes
            if record.format == "JPEG" and record.jpg_webp_bytes is not None:
                stats["jpg_webp_projected_bytes"] += min(
                    record.original_bytes, record.jpg_webp_bytes
                )
            else:
                stats["jpg_webp_projected_bytes"] += record.current_stage_bytes
        else:
            stats["jpg_webp_projected_bytes"] += record.original_bytes

    by_format: list[dict[str, Any]] = []
    for file_format, stats in sorted(format_stats.items()):
        item = dict(stats)
        item["format"] = file_format
        item["original_pct"] = percent(
            stats["original_bytes"], total_original
        )
        item["current_stage_pct"] = percent(
            stats["current_stage_bytes"], total_current
        )
        item["future_full_pct"] = percent(
            stats["future_full_bytes"], total_future
        )
        by_format.append(item)

    totals = {
        "original_bytes": total_original,
        "current_stage_bytes": total_current,
        "current_stage_savings_bytes": total_original - total_current,
        "current_stage_savings_pct": percent(
            total_original - total_current, total_original
        ),
        "jpg_webp_projected_bytes": total_projected,
        "jpg_webp_projected_savings_bytes": total_original - total_projected,
        "jpg_webp_projected_savings_pct": percent(
            total_original - total_projected, total_original
        ),
        "future_full_bytes": total_future,
        "future_full_savings_bytes": total_original - total_future,
        "future_full_savings_pct": percent(
            total_original - total_future, total_original
        ),
    }
    return by_directory_format, by_directory, by_format, totals


def jpg_summary(records: list[ImageRecord]) -> dict[str, Any]:
    jpg_records = sorted(
        (record for record in records if record.format == "JPEG"),
        key=lambda record: record.rel,
    )
    metadata_totals = {
        name: {"count": 0, "payload_bytes": 0, "segment_bytes": 0}
        for name in ("APP1", "APP13", "COM")
    }
    images: list[dict[str, Any]] = []
    strict_gray_count = 0
    for record in jpg_records:
        assert record.jpg_metadata is not None
        for name in metadata_totals:
            for field_name in ("count", "payload_bytes", "segment_bytes"):
                metadata_totals[name][field_name] += record.jpg_metadata[name][
                    field_name
                ]
        strict_gray_count += int(bool(record.jpg_strict_gray))
        images.append(
            {
                "path": record.rel,
                "width": record.width,
                "height": record.height,
                "original_bytes": record.original_bytes,
                "webp_bytes": record.jpg_webp_bytes,
                "webp_hit": record.webp_hit,
                "webp_saved_bytes": record.webp_saved_bytes,
                "webp_verified": record.jpg_webp_verified,
                "strict_gray": record.jpg_strict_gray,
                "metadata": record.jpg_metadata,
                "stripped_bytes": record.jpg_stripped_bytes,
                "stripped_verified": record.jpg_stripped_verified,
            }
        )

    original_bytes = sum(record.original_bytes for record in jpg_records)
    webp_bytes = sum(
        record.jpg_webp_bytes or 0 for record in jpg_records
    )
    staged_bytes = sum(
        min(record.original_bytes, record.jpg_webp_bytes or record.original_bytes)
        for record in jpg_records
    )
    net_saved = original_bytes - staged_bytes
    stripped_bytes = sum(
        record.jpg_stripped_bytes or record.original_bytes
        for record in jpg_records
    )
    best_full_bytes = sum(record.best_full_bytes for record in jpg_records)
    return {
        "count": len(jpg_records),
        "strict_grayscale_count": strict_gray_count,
        "strict_grayscale_pct": percent(strict_gray_count, len(jpg_records)),
        "metadata": metadata_totals,
        "metadata_total_payload_bytes": sum(
            stats["payload_bytes"] for stats in metadata_totals.values()
        ),
        "metadata_total_segment_bytes": sum(
            stats["segment_bytes"] for stats in metadata_totals.values()
        ),
        "webp": {
            "encoded_count": len(jpg_records),
            "verified_count": sum(
                int(record.jpg_webp_verified) for record in jpg_records
            ),
            "hit_count": sum(int(record.webp_hit) for record in jpg_records),
            "miss_count": sum(
                int(not record.webp_hit) for record in jpg_records
            ),
            "original_bytes": original_bytes,
            "webp_bytes": webp_bytes,
            "staged_bytes": staged_bytes,
            "net_saved_bytes": net_saved,
            "net_saved_pct": percent(net_saved, original_bytes),
        },
        "metadata_stripping": {
            "stripped_bytes": stripped_bytes,
            "saved_bytes": original_bytes - stripped_bytes,
            "saved_pct": percent(original_bytes - stripped_bytes, original_bytes),
            "verified_count": sum(
                int(record.jpg_stripped_verified) for record in jpg_records
            ),
        },
        "best_full": {
            "bytes": best_full_bytes,
            "saved_bytes": original_bytes - best_full_bytes,
            "saved_pct": percent(original_bytes - best_full_bytes, original_bytes),
            "kinds": dict(
                sorted(
                    Counter(
                        record.best_full_kind for record in jpg_records
                    ).items()
                )
            ),
        },
        "images": images,
    }


def png_summary(records: list[ImageRecord]) -> dict[str, Any]:
    png_records = sorted(
        (record for record in records if record.format == "PNG"),
        key=lambda record: record.rel,
    )
    original_bytes = sum(record.original_bytes for record in png_records)
    webp_bytes = sum(record.webp_bytes or 0 for record in png_records)
    staged_bytes = sum(record.current_stage_bytes for record in png_records)
    net_saved = original_bytes - staged_bytes
    unsupported = [
        record.rel for record in png_records if record.webp_bytes is None
    ]
    return {
        "count": len(png_records),
        "supported_count": len(png_records) - len(unsupported),
        "unsupported_count": len(unsupported),
        "unsupported_paths": unsupported,
        "hit_count": sum(int(record.webp_hit) for record in png_records),
        "miss_count": sum(int(not record.webp_hit) for record in png_records),
        "verified_count": sum(
            int(record.webp_verified) for record in png_records
        ),
        "original_bytes": original_bytes,
        "webp_bytes": webp_bytes,
        "staged_bytes": staged_bytes,
        "net_saved_bytes": net_saved,
        "net_saved_pct": percent(net_saved, original_bytes),
        "by_mode": dict(
            sorted(Counter(record.mode for record in png_records).items())
        ),
    }


def duplicate_reports(
    records: list[ImageRecord],
    sources: dict[str, Path],
) -> tuple[dict[str, Any], dict[str, Any]]:
    pixel_groups: defaultdict[
        tuple[int, int, str], list[ImageRecord]
    ] = defaultdict(list)
    for record in records:
        pixel_groups[(record.width, record.height, record.pixel_sha256)].append(
            record
        )

    zero_patch = webp_lossless(Image.new("RGBA", (1, 1), (0, 0, 0, 0)))
    pixel_details: list[dict[str, Any]] = []
    for key in sorted(pixel_groups):
        members = sorted(pixel_groups[key], key=lambda record: record.rel)
        if len(members) < 2:
            continue
        canonical = min(
            members,
            key=lambda record: (record.best_full_bytes, record.rel),
        )
        canonical_pixels = load_rgba(sources[canonical.rel]).tobytes()
        for member in members:
            if member is canonical:
                continue
            member_pixels = load_rgba(sources[member.rel]).tobytes()
            if member_pixels != canonical_pixels:
                fail(
                    f"{member.rel}: pixel hash collision with {canonical.rel}"
                )
        total_current = sum(
            member.current_stage_bytes for member in members
        )
        total_full = sum(member.best_full_bytes for member in members)
        theoretical = total_full - canonical.best_full_bytes
        current_savings = total_current - canonical.current_stage_bytes
        overhead = 0
        opaque_duplicates = 0
        transparent_duplicates = 0
        opaque_net_savings = 0
        for member in members:
            if member is canonical:
                continue
            if member.opaque:
                opaque_duplicates += 1
                member_overhead = (
                    DELTA_HEADER_LEN
                    + len(canonical.rel.encode("utf-8"))
                    + len(zero_patch)
                )
                overhead += member_overhead
                opaque_net_savings += max(
                    0, member.best_full_bytes - member_overhead
                )
            else:
                transparent_duplicates += 1
        pixel_details.append(
            {
                "width": key[0],
                "height": key[1],
                "count": len(members),
                "paths": [member.rel for member in members],
                "canonical": canonical.rel,
                "opaque_count": sum(int(member.opaque) for member in members),
                "transparent_count": sum(
                    int(not member.opaque) for member in members
                ),
                "current_stage_bytes": total_current,
                "best_full_bytes": total_full,
                "theoretical_savings_bytes": theoretical,
                "current_stage_savings_bytes": current_savings,
                "zero_patch_overhead_bytes": overhead,
                "opaque_zero_patch_net_savings_bytes": opaque_net_savings,
                "transparent_unestimated_files": transparent_duplicates,
                "opaque_duplicate_files": opaque_duplicates,
            }
        )

    pixel_details.sort(
        key=lambda item: (
            -item["count"],
            item["width"],
            item["height"],
            item["canonical"],
        )
    )
    pixel_summary = {
        "group_count": len(pixel_details),
        "duplicate_file_count": sum(
            item["count"] - 1 for item in pixel_details
        ),
        "theoretical_savings_bytes": sum(
            item["theoretical_savings_bytes"] for item in pixel_details
        ),
        "current_stage_savings_bytes": sum(
            item["current_stage_savings_bytes"] for item in pixel_details
        ),
        "opaque_zero_patch_net_savings_bytes": sum(
            item["opaque_zero_patch_net_savings_bytes"]
            for item in pixel_details
        ),
        "transparent_unestimated_files": sum(
            item["transparent_unestimated_files"] for item in pixel_details
        ),
    }

    byte_groups: defaultdict[tuple[int, str], list[ImageRecord]] = defaultdict(
        list
    )
    for record in records:
        byte_groups[(record.original_bytes, record.file_sha256)].append(record)
    byte_details: list[dict[str, Any]] = []
    for key in sorted(byte_groups):
        members = sorted(byte_groups[key], key=lambda record: record.rel)
        if len(members) < 2:
            continue
        canonical = members[0]
        canonical_body = sources[canonical.rel].read_bytes()
        for member in members[1:]:
            if sources[member.rel].read_bytes() != canonical_body:
                fail(
                    f"{member.rel}: byte hash collision with {canonical.rel}"
                )
        total = sum(member.original_bytes for member in members)
        byte_details.append(
            {
                "bytes": key[0],
                "count": len(members),
                "paths": [member.rel for member in members],
                "canonical": canonical.rel,
                "savings_bytes": total - canonical.original_bytes,
            }
        )
    byte_details.sort(
        key=lambda item: (-item["count"], -item["bytes"], item["canonical"])
    )
    byte_summary = {
        "group_count": len(byte_details),
        "duplicate_file_count": sum(
            item["count"] - 1 for item in byte_details
        ),
        "savings_bytes": sum(
            item["savings_bytes"] for item in byte_details
        ),
    }
    return (
        {"summary": pixel_summary, "groups": pixel_details},
        {"summary": byte_summary, "groups": byte_details},
    )


def build_report(
    root: Path,
    manifest: Path,
    entries: list[str],
    selected: list[str],
    image_records: list[ImageRecord],
    non_image_records: list[NonImageRecord],
    sources: dict[str, Path],
    jobs: int,
) -> dict[str, Any]:
    all_records: list[ImageRecord | NonImageRecord] = sorted(
        image_records + non_image_records,
        key=lambda record: record.rel,
    )
    by_directory_format, by_directory, by_format, totals = group_records(
        all_records
    )

    buckets: defaultdict[tuple[int, int], list[ImageRecord]] = defaultdict(list)
    for record in image_records:
        buckets[(record.width, record.height)].append(record)
    bucket_sizes = sorted(
        buckets.items(), key=lambda item: (-len(item[1]), item[0])
    )

    bucket_reports: list[dict[str, Any]] = []
    bucket_estimates: list[dict[str, Any]] = []
    candidates: list[dict[str, Any]] = []
    pair_counts: list[dict[str, Any]] = []
    patch_cache: dict[tuple[str, str], PatchResult] = {}

    print(
        f"[analyze] differential scan: {len(bucket_sizes)} size buckets",
        file=sys.stderr,
        flush=True,
    )
    for index, ((width, height), records) in enumerate(bucket_sizes, 1):
        ordered = sorted(records, key=lambda record: record.rel)
        candidate_edges = sum(
            len(candidate_base_paths(record, ordered)) for record in ordered
        )
        print(
            f"[analyze] bucket {index}/{len(bucket_sizes)} "
            f"{width}x{height}: {len(ordered)} images",
            file=sys.stderr,
            flush=True,
        )
        (
            bucket_candidates,
            star_family,
            star_bucket,
            tree,
            unique_pairs,
        ) = analyze_bucket(sources, ordered, jobs, patch_cache)
        candidates.extend(bucket_candidates)
        pair_counts.append(
            {
                "width": width,
                "height": height,
                "count": len(ordered),
                "candidate_edges": candidate_edges,
                "unique_pairs": unique_pairs,
            }
        )

        current_bytes = sum(
            record.current_stage_bytes for record in ordered
        )
        full_bytes = sum(record.best_full_bytes for record in ordered)
        bucket_report = {
            "width": width,
            "height": height,
            "count": len(ordered),
            "multi_image": len(ordered) > 1,
            "directories": dict(
                sorted(
                    Counter(record.directory for record in ordered).items()
                )
            ),
            "formats": dict(
                sorted(Counter(record.format for record in ordered).items())
            ),
            "families": len({family_key(record.rel) for record in ordered}),
            "opaque_count": sum(int(record.opaque) for record in ordered),
            "transparent_count": sum(
                int(not record.opaque) for record in ordered
            ),
            "original_bytes": sum(
                record.original_bytes for record in ordered
            ),
            "current_stage_bytes": current_bytes,
            "best_full_bytes": full_bytes,
            "differential": {
                "candidate_edges": candidate_edges,
                "unique_pairs": unique_pairs,
            },
        }
        bucket_reports.append(bucket_report)
        bucket_estimates.append(
            {
                "width": width,
                "height": height,
                "count": len(ordered),
                "full_bytes": full_bytes,
                "current_stage_bytes": current_bytes,
                "star_per_family": star_family,
                "star_per_bucket": star_bucket,
                "greedy_depth3": tree,
            }
        )

    full_total = sum(record.best_full_bytes for record in image_records)
    current_image_total = sum(
        record.current_stage_bytes for record in image_records
    )
    non_image_bytes = sum(
        record.original_bytes for record in non_image_records
    )

    star_family_total = aggregate_estimate(
        bucket_estimates, "star_per_family", full_total
    )
    star_bucket_total = aggregate_estimate(
        bucket_estimates, "star_per_bucket", full_total
    )
    tree_total = aggregate_estimate(
        bucket_estimates, "greedy_depth3", full_total
    )

    pixel_duplicates, byte_duplicates = duplicate_reports(
        image_records, sources
    )
    jpg = jpg_summary(image_records)
    png = png_summary(image_records)

    multi_image_buckets = sum(
        1 for item in bucket_reports if item["multi_image"]
    )
    singleton_buckets = len(bucket_reports) - multi_image_buckets
    images_in_multi = sum(
        item["count"] for item in bucket_reports if item["multi_image"]
    )

    report: dict[str, Any] = {
        "schema": SCHEMA,
        "inputs": {
            "root": root.as_posix(),
            "manifest": manifest.as_posix(),
            "manifest_sha256": hashlib.sha256(
                manifest.read_bytes()
            ).hexdigest(),
            "manifest_entries": len(entries),
            "media_prefixes": MEDIA_PREFIXES,
            "media_entries": len(selected),
            "image_entries": len(image_records),
            "non_image_entries": len(non_image_records),
            "current_stage_model": (
                "lossless_media.stage_one baseline: PNG -> smaller lossless "
                "WebP, JPG/audio copied byte-for-byte"
            ),
            "jobs": jobs,
        },
        "totals": {
            **totals,
            "media_entries": len(selected),
            "image_entries": len(image_records),
            "non_image_entries": len(non_image_records),
            "non_image_bytes": non_image_bytes,
            "image_original_bytes": sum(
                record.original_bytes for record in image_records
            ),
            "image_current_stage_bytes": current_image_total,
            "image_best_full_bytes": full_total,
            "image_stage_savings_bytes": (
                sum(record.original_bytes for record in image_records)
                - current_image_total
            ),
        },
        "by_directory_format": by_directory_format,
        "by_directory": by_directory,
        "by_format": by_format,
        "jpg": jpg,
        "png": png,
        "size_buckets": {
            "bucket_count": len(bucket_reports),
            "multi_image_bucket_count": multi_image_buckets,
            "singleton_bucket_count": singleton_buckets,
            "images_in_multi_image_buckets": images_in_multi,
            "buckets": bucket_reports,
        },
        "differential_scan": {
            "strategy": {
                "candidate_bases": (
                    "up to 12 per image: up to 8 same-family path neighbours "
                    "(steps -4..-1,+1..+4), then nearest dHash thumbnails; "
                    "mirrors the bounded candidate strategy used by "
                    "tools/package/delta_media.py"
                ),
                "encoded_candidates": (
                    "up to 2 smallest-proxy base candidates per opaque target "
                    "are encoded as Mode 3 patches and verified exactly"
                ),
                "star_sampling": (
                    "1-layer star edges are sampled to at most 24 per bucket; "
                    "sampled savings are extrapolated over all star edges"
                ),
                "diff_metrics": (
                    "exact RGBA ImageChops diff; rect is the raw changed-pixel "
                    "bounding box; changed pixels count any RGBA channel "
                    "difference"
                ),
                "mode3_scope": (
                    "Mode 3 patches are evaluated only when both target and "
                    "base are fully opaque, matching the current packer"
                ),
                "sampling": (
                    "same-size buckets only; final packer must still run the "
                    "exact full comparison and reconstruct every output image"
                ),
            },
            "pair_count": sum(item["unique_pairs"] for item in pair_counts),
            "pairs_by_bucket": pair_counts,
            "candidates": candidates,
        },
        "tree_estimates": {
            "baseline": {
                "image_count": len(image_records),
                "full_image_bytes": full_total,
                "current_stage_image_bytes": current_image_total,
                "mode3_eligible_images": sum(
                    int(record.opaque) for record in image_records
                ),
                "mode3_ineligible_images": sum(
                    int(not record.opaque) for record in image_records
                ),
            },
            "star_per_family": star_family_total,
            "star_per_bucket": star_bucket_total,
            "greedy_depth3": tree_total,
            "comparison": {
                "tree_minus_star_family_bytes": (
                    star_family_total["staged_bytes"]
                    - tree_total["staged_bytes"]
                ),
                "tree_minus_star_bucket_bytes": (
                    star_bucket_total["staged_bytes"]
                    - tree_total["staged_bytes"]
                ),
            },
            "buckets": bucket_estimates,
        },
        "duplicates": {
            "pixel": pixel_duplicates,
            "byte": byte_duplicates,
        },
    }

    report["media_stage_estimates"] = {
        "non_image_bytes": non_image_bytes,
        "current_stage_bytes": current_image_total + non_image_bytes,
        "future_full_bytes": full_total + non_image_bytes,
        "star_per_family_bytes": (
            star_family_total["staged_bytes"] + non_image_bytes
        ),
        "star_per_bucket_bytes": (
            star_bucket_total["staged_bytes"] + non_image_bytes
        ),
        "greedy_depth3_bytes": tree_total["staged_bytes"] + non_image_bytes,
    }
    return report


def write_json(path: Path, report: dict[str, Any]) -> None:
    target = path.resolve()
    target.parent.mkdir(parents=True, exist_ok=True)
    temporary = target.with_name(target.name + ".new")
    text = json.dumps(
        report,
        indent=2,
        ensure_ascii=False,
        sort_keys=True,
    )
    with temporary.open("w", encoding="utf-8", newline="") as handle:
        handle.write(text)
        handle.write("\n")
    os.replace(temporary, target)


def print_summary(report: dict[str, Any], output: Path, elapsed: float) -> None:
    totals = report["totals"]
    jpg = report["jpg"]
    png = report["png"]
    buckets = report["size_buckets"]
    duplicates = report["duplicates"]["pixel"]["summary"]
    tree = report["tree_estimates"]
    print("media v2 baseline")
    print(
        f"  manifest: {report['inputs']['manifest_entries']} entries; "
        f"media {report['inputs']['media_entries']} "
        f"({report['inputs']['image_entries']} images, "
        f"{report['inputs']['non_image_entries']} non-images)"
    )
    print(
        f"  raw media: {totals['original_bytes']} bytes; "
        f"current stage: {totals['current_stage_bytes']} bytes "
        f"({totals['current_stage_savings_bytes']} saved)"
    )
    print(
        f"  JPG VP8L: hits {jpg['webp']['hit_count']}/{jpg['count']}, "
        f"net {jpg['webp']['net_saved_bytes']} bytes, "
        f"verified {jpg['webp']['verified_count']}/{jpg['count']}; "
        f"strict gray {jpg['strict_grayscale_count']}/{jpg['count']}"
    )
    print(
        f"  PNG VP8L: hits {png['hit_count']}/{png['count']}, "
        f"net {png['net_saved_bytes']} bytes, "
        f"verified {png['verified_count']}/{png['count']}"
    )
    print(
        f"  size buckets: {buckets['bucket_count']} total / "
        f"{buckets['multi_image_bucket_count']} multi-image"
    )
    print(
        f"  duplicates: {duplicates['group_count']} pixel groups, "
        f"{duplicates['duplicate_file_count']} duplicate files, "
        f"{duplicates['theoretical_savings_bytes']} theoretical bytes"
    )
    print(
        f"  delta estimates (images only): full "
        f"{tree['baseline']['full_image_bytes']} -> "
        f"star/family {tree['star_per_family']['staged_bytes']} -> "
        f"greedy depth<=3 {tree['greedy_depth3']['staged_bytes']} bytes"
    )
    print(f"  output: {output.resolve()} ({elapsed:.1f}s)")


def run(args: argparse.Namespace) -> dict[str, Any]:
    root = args.root.resolve(strict=True)
    if not root.is_dir():
        fail(f"data root is not a directory: {root}")
    manifest = args.manifest.resolve(strict=True)
    entries = release_data.read_manifest(manifest)
    selected = [
        rel
        for rel in entries
        if release_data.is_excluded(rel, MEDIA_PREFIXES)
    ]
    if not selected:
        fail("no manifest entries matched the media prefixes")

    sources = {
        rel: release_data.resolve_source(root, rel) for rel in selected
    }
    image_rels = [
        rel for rel in selected if PurePosixPath(rel).suffix.lower() in IMAGE_EXTENSIONS
    ]
    non_image_rels = [
        rel for rel in selected if rel not in set(image_rels)
    ]

    print(
        f"[analyze] {len(entries)} manifest entries, "
        f"{len(selected)} media files, {len(image_rels)} images",
        file=sys.stderr,
        flush=True,
    )
    image_records: list[ImageRecord] = []
    with ThreadPoolExecutor(max_workers=args.jobs) as pool:
        futures = {
            pool.submit(analyze_image, sources[rel], rel): rel
            for rel in image_rels
        }
        for index, future in enumerate(as_completed(futures), 1):
            image_records.append(future.result())
            if index % 50 == 0 or index == len(futures):
                print(
                    f"[analyze] image metadata/WebP: "
                    f"{index}/{len(futures)}",
                    file=sys.stderr,
                    flush=True,
                )
    non_image_records = [
        analyze_non_image(sources[rel], rel) for rel in non_image_rels
    ]
    image_records.sort(key=lambda record: record.rel)
    non_image_records.sort(key=lambda record: record.rel)
    return build_report(
        root,
        manifest,
        entries,
        selected,
        image_records,
        non_image_records,
        sources,
        args.jobs,
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", required=True, type=Path)
    parser.add_argument("--manifest", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument(
        "--jobs",
        type=int,
        default=min(16, max(1, os.cpu_count() or 1)),
        help="worker threads for image decoding/WebP encoding (default: 16 max)",
    )
    args = parser.parse_args(argv)
    if args.jobs < 1:
        print("error: --jobs must be at least 1", file=sys.stderr)
        return 1

    started = time.perf_counter()
    try:
        report = run(args)
        write_json(args.output, report)
    except AnalysisError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    except OSError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1

    print_summary(report, args.output, time.perf_counter() - started)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
