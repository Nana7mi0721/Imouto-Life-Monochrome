#!/usr/bin/env python3
"""Build exact WOLFDLT1 staging for the unified lossless media pack.

Every selected manifest path stays present in the output tree. Non-image media
is copied byte-for-byte. Images are emitted as either a pixel-identical full
body or a WOLFDLT1 body with a bounded base dependency.

The packer chooses between:

* a full lossless WebP body (or smaller metadata-stripped JPEG);
* mode 1, a dense RGBA rectangle over a same-size base;
* mode 2, a self-contained crop on a transparent canvas;
* mode 3, a sparse transparent-mask patch over an opaque base.

The resulting tree is consumed by ``media-pack`` without changing media.pak v2.
"""

from __future__ import annotations

import argparse
import atexit
import concurrent.futures
import io
import json
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import threading
from collections import Counter, OrderedDict, defaultdict
from dataclasses import dataclass, field
from pathlib import Path
from typing import NoReturn

from PIL import Image, ImageChops

import lossless_media
import release_data


DELTA_MAGIC = b"WOLFDLT1"
DELTA_HEADER_LEN = 24
MODE_RECT_PATCH = 1
MODE_SPARSE_CROP = 2
MODE_MASKED_PATCH = 3
MAX_DELTA_DEPTH = 3
MAX_BASE_PATH = 512
JPEG_EXTENSIONS = {".jpg", ".jpeg"}
IMAGE_EXTENSIONS = {".png"} | JPEG_EXTENSIONS
THUMBNAIL_SIZE = (9, 8)
CANDIDATE_BASES = 12
CANDIDATE_EDGES = 4
ENCODE_BASES = 4
IMAGE_CACHE_BYTES = 512 * 1024 * 1024
RAW_MAGIC = b"WOLFRAW1"
RAW_HEADER_LEN = 16


def fail(message: str) -> NoReturn:
    raise SystemExit(f"error: {message}")


def selected_media(entries: list[str], prefixes: list[str]) -> list[str]:
    selected = [rel for rel in entries if release_data.is_excluded(rel, prefixes)]
    if not selected:
        fail("no manifest entries matched the media prefixes")
    return selected


def ensure_safe_dest(dest: Path, *, replacing: bool = True) -> Path:
    if dest.is_symlink():
        fail(f"refusing to use a symbolic link as staging destination: {dest}")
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


def full_body(source: Path, image: Image.Image | None = None) -> tuple[bytes, str]:
    helper = getattr(lossless_media, "best_image_body", None)
    if helper is not None:
        return helper(source, image)
    if image is None:
        with Image.open(source) as opened:
            opened.load()
            image = opened.copy()
    body = webp_lossless(
        image.convert("RGBA") if "A" in image.getbands() else image.convert("RGB")
    )
    original = source.read_bytes()
    if len(body) < len(original):
        return body, "webp"
    return original, "copy"


def load_rgba(source: Path) -> Image.Image:
    with Image.open(source) as opened:
        if opened.format == "PNG" and opened.mode in lossless_media.PNG_MODES_UNSUPPORTED:
            fail(
                f"unsupported PNG mode {opened.mode!r} in {source.name}: "
                "16-bit/high-depth PNG cannot be staged with exact T=0"
            )
        opened.load()
        return opened.convert("RGBA")


def load_raw_rgba(path: Path) -> Image.Image:
    body = path.read_bytes()
    if len(body) < RAW_HEADER_LEN or body[:8] != RAW_MAGIC:
        fail(f"invalid raw decoder output: {path}")
    width, height = struct.unpack("<II", body[8:16])
    expected = width * height * 4
    if width == 0 or height == 0 or len(body) != RAW_HEADER_LEN + expected:
        fail(f"raw decoder output size mismatch: {path}")
    return Image.frombytes("RGBA", (width, height), body[RAW_HEADER_LEN:])


def load_entry_image(entry: "ImageEntry") -> Image.Image:
    if entry.pixels is not None:
        return load_raw_rgba(entry.pixels)
    return load_rgba(entry.source)


def is_opaque(image: Image.Image) -> bool:
    return image.getchannel("A").getextrema() == (255, 255)


def diff_mask(target: Image.Image, base: Image.Image) -> Image.Image:
    diff = ImageChops.difference(target, base)
    red, green, blue, alpha = diff.split()
    return ImageChops.lighter(
        ImageChops.lighter(ImageChops.lighter(red, green), blue), alpha
    )


def mask_rect(mask: Image.Image) -> tuple[int, int, int, int]:
    bbox = mask.getbbox()
    if bbox is None:
        return (0, 0, 1, 1)
    x0, y0, x1, y1 = bbox
    return (x0, y0, x1 - x0, y1 - y0)


def alpha_rect(image: Image.Image) -> tuple[int, int, int, int]:
    bbox = image.getchannel("A").getbbox()
    if bbox is None:
        return (0, 0, 1, 1)
    x0, y0, x1, y1 = bbox
    return (x0, y0, x1 - x0, y1 - y0)


def crop(image: Image.Image, rect: tuple[int, int, int, int]) -> Image.Image:
    x, y, width, height = rect
    return image.crop((x, y, x + width, y + height))


def pack_delta(
    mode: int,
    canvas: tuple[int, int],
    rect: tuple[int, int, int, int],
    base_path: str,
    payload: bytes,
) -> bytes:
    canvas_w, canvas_h = canvas
    x, y, width, height = rect
    if mode not in (MODE_RECT_PATCH, MODE_SPARSE_CROP, MODE_MASKED_PATCH):
        fail(f"unsupported delta mode {mode}")
    if not (0 < canvas_w <= 0xFFFF and 0 < canvas_h <= 0xFFFF):
        fail(f"delta canvas {canvas_w}x{canvas_h} is outside the WOLFDLT1 u16 range")
    if not (0 < width <= 0xFFFF and 0 < height <= 0xFFFF and x >= 0 and y >= 0):
        fail(f"delta rectangle {rect} is outside the WOLFDLT1 u16 range")
    if x + width > canvas_w or y + height > canvas_h:
        fail(f"delta rectangle {rect} exceeds canvas {canvas_w}x{canvas_h}")
    if mode == MODE_SPARSE_CROP:
        if base_path:
            fail("sparse crop must not carry a base path")
    elif not valid_base_path(base_path):
        fail(f"unsafe delta base path: {base_path!r}")
    base = base_path.encode("utf-8")
    header = struct.pack(
        "<8sBBHHHHHHH",
        DELTA_MAGIC,
        mode,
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


@dataclass(frozen=True)
class DeltaHeader:
    mode: int
    canvas: tuple[int, int]
    rect: tuple[int, int, int, int]
    base_path: str
    payload: bytes


def valid_base_path(path: str) -> bool:
    return (
        bool(path)
        and len(path.encode("utf-8")) <= MAX_BASE_PATH
        and not path.startswith("/")
        and "\\" not in path
        and ":" not in path
        and "\0" not in path
        and all(segment not in ("", ".", "..") for segment in path.split("/"))
    )


def parse_delta(rel: str, body: bytes) -> DeltaHeader | None:
    if not body.startswith(DELTA_MAGIC):
        return None
    if len(body) < DELTA_HEADER_LEN:
        fail(f"staged delta has a truncated header: {rel}")
    mode = body[8]
    flags = body[9]
    if flags != 0:
        fail(f"staged delta has unsupported flags 0x{flags:02X}: {rel}")
    canvas_w, canvas_h, x, y, width, height, base_len = struct.unpack(
        "<HHHHHHH", body[10:24]
    )
    if mode not in (MODE_RECT_PATCH, MODE_SPARSE_CROP, MODE_MASKED_PATCH):
        fail(f"staged delta has unsupported mode {mode}: {rel}")
    if canvas_w == 0 or canvas_h == 0 or width == 0 or height == 0:
        fail(f"staged delta has a zero dimension: {rel}")
    if x + width > canvas_w or y + height > canvas_h:
        fail(f"staged delta rectangle is outside the canvas: {rel}")
    if base_len > MAX_BASE_PATH:
        fail(f"staged delta base path is too long: {rel}")
    payload_start = DELTA_HEADER_LEN + base_len
    if payload_start > len(body):
        fail(f"staged delta base path is truncated: {rel}")
    try:
        base_path = body[DELTA_HEADER_LEN:payload_start].decode("utf-8")
    except UnicodeDecodeError:
        fail(f"staged delta base path is not UTF-8: {rel}")
    if mode in (MODE_RECT_PATCH, MODE_MASKED_PATCH):
        if not valid_base_path(base_path):
            fail(f"staged delta base path is unsafe: {rel}")
    elif base_path:
        fail(f"staged sparse crop must not carry a base path: {rel}")
    payload = body[payload_start:]
    if not payload:
        fail(f"staged delta has an empty WebP payload: {rel}")
    return DeltaHeader(
        mode=mode,
        canvas=(canvas_w, canvas_h),
        rect=(x, y, width, height),
        base_path=base_path,
        payload=payload,
    )


@dataclass(frozen=True)
class Candidate:
    mode: int
    body: bytes
    base: str | None
    rect: tuple[int, int, int, int]


@dataclass
class ImageEntry:
    rel: str
    source: Path
    width: int
    height: int
    source_bytes: int
    opaque: bool
    thumbnail_hash: int
    pixels: Path | None = None
    full_body: bytes = b""
    full_kind: str = ""
    candidates: list[Candidate] = field(default_factory=list)


@dataclass(frozen=True)
class BaseProbe:
    base: ImageEntry
    mask: Image.Image
    rect: tuple[int, int, int, int]
    changed_pixels: int
    rect_area: int


class ImageCache:
    def __init__(self, byte_limit: int) -> None:
        self.byte_limit = byte_limit
        self.bytes = 0
        self.items: OrderedDict[str, Image.Image] = OrderedDict()
        self.lock = threading.Lock()

    def get(self, entry: ImageEntry) -> Image.Image:
        with self.lock:
            hit = self.items.pop(entry.rel, None)
            if hit is not None:
                self.items[entry.rel] = hit
                return hit
            image = load_entry_image(entry)
            self.items[entry.rel] = image
            self.bytes += image.width * image.height * 4
            while self.bytes > self.byte_limit and len(self.items) > 1:
                _, evicted = self.items.popitem(last=False)
                self.bytes -= evicted.width * evicted.height * 4
            return image


def dhash(image: Image.Image) -> int:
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


def candidate_base_paths(target: ImageEntry, group: list[ImageEntry]) -> list[str]:
    ordered = sorted(group, key=lambda entry: entry.rel)
    index = ordered.index(target)
    picked: list[str] = []

    def add(path: str) -> None:
        if path != target.rel and path not in picked:
            picked.append(path)

    family = family_name(target.rel)
    for step in (-4, -3, -2, -1, 1, 2, 3, 4):
        candidate_index = index + step
        if 0 <= candidate_index < len(ordered):
            candidate = ordered[candidate_index]
            if family_name(candidate.rel) == family:
                add(candidate.rel)

    nearest = sorted(
        (entry for entry in group if entry.rel != target.rel),
        key=lambda entry: (
            hamming(target.thumbnail_hash, entry.thumbnail_hash),
            abs(target.source_bytes - entry.source_bytes),
            entry.rel,
        ),
    )
    for entry in nearest[: max(0, CANDIDATE_BASES - len(picked))]:
        add(entry.rel)
    return picked[:CANDIDATE_BASES]


def candidate_bodies(
    target: ImageEntry,
    target_image: Image.Image,
    bases: list[ImageEntry],
    cache: ImageCache,
) -> list[Candidate]:
    candidates: list[Candidate] = []
    full_size = len(target.full_body)
    canvas_area = target.width * target.height

    if not target.opaque:
        rect = alpha_rect(target_image)
        reconstructed = Image.new("RGBA", target_image.size, (0, 0, 0, 0))
        reconstructed.paste(crop(target_image, rect), (rect[0], rect[1]))
        if reconstructed.tobytes() == target_image.tobytes():
            payload = webp_lossless(crop(target_image, rect))
            body = pack_delta(
                MODE_SPARSE_CROP, (target.width, target.height), rect, "", payload
            )
            if len(body) < full_size:
                candidates.append(Candidate(MODE_SPARSE_CROP, body, None, rect))

    probes: list[BaseProbe] = []
    for base in bases:
        base_image = cache.get(base)
        mask = diff_mask(target_image, base_image)
        rect = mask_rect(mask)
        changed_pixels = sum(mask.histogram()[1:])
        probes.append(
            BaseProbe(
                base=base,
                mask=mask,
                rect=rect,
                changed_pixels=changed_pixels,
                rect_area=rect[2] * rect[3],
            )
        )

    selected: list[BaseProbe] = []
    for probe in sorted(
        probes, key=lambda item: (item.rect_area, item.changed_pixels, item.base.rel)
    )[:2]:
        if probe not in selected:
            selected.append(probe)
    for probe in sorted(
        (
            item
            for item in probes
            if target.opaque and item.base.opaque
        ),
        key=lambda item: (item.changed_pixels, item.rect_area, item.base.rel),
    )[:2]:
        if probe not in selected:
            selected.append(probe)
    selected = selected[:ENCODE_BASES]

    best_by_base: list[Candidate] = []
    for probe in selected:
        base = probe.base
        rect = probe.rect
        mask = probe.mask

        best: Candidate | None = None
        if probe.rect_area < canvas_area:
            dense_body = pack_delta(
                MODE_RECT_PATCH,
                (target.width, target.height),
                rect,
                base.rel,
                webp_lossless(crop(target_image, rect)),
            )
            best = Candidate(MODE_RECT_PATCH, dense_body, base.rel, rect)

        if (
            target.opaque
            and base.opaque
            and probe.changed_pixels < canvas_area
        ):
            x, y, width, height = rect
            patch = Image.new("RGBA", (width, height), (0, 0, 0, 0))
            clipped_mask = crop(mask, rect).point(
                lambda value: 255 if value else 0
            )
            patch = Image.composite(crop(target_image, rect), patch, clipped_mask)
            masked_body = pack_delta(
                MODE_MASKED_PATCH,
                (target.width, target.height),
                rect,
                base.rel,
                webp_lossless(patch),
            )
            if best is None or len(masked_body) < len(best.body):
                best = Candidate(MODE_MASKED_PATCH, masked_body, base.rel, rect)

        if best is not None and len(best.body) < full_size:
            best_by_base.append(best)

    best_by_base.sort(
        key=lambda candidate: (
            len(candidate.body),
            candidate.mode,
            candidate.base or "",
        )
    )
    candidates.extend(best_by_base[:CANDIDATE_EDGES])
    candidates.sort(
        key=lambda candidate: (
            len(candidate.body),
            candidate.mode,
            candidate.base or "",
        )
    )
    return candidates[:CANDIDATE_EDGES]


def chain_depth(
    parent: dict[str, str],
    local_delta: set[str],
    rel: str,
    limit: int = 64,
) -> int:
    """Count delta nodes from ``rel`` down to its full-image or sparse root."""
    seen: set[str] = set()
    depth = 0
    current = rel
    while current in parent:
        if current in seen or depth >= limit:
            fail(f"delta dependency cycle detected at {rel}")
        seen.add(current)
        current = parent[current]
        depth += 1
    if current in local_delta:
        depth += 1
    return depth


def would_cycle(parent: dict[str, str], target: str, base: str) -> bool:
    current = base
    while current in parent:
        if current == target:
            return True
        current = parent[current]
    return current == target


def max_depth(
    entries: dict[str, ImageEntry],
    parent: dict[str, str],
    local_delta: set[str],
) -> int:
    maximum = 0
    for rel in entries:
        if rel in parent or rel in local_delta:
            maximum = max(maximum, chain_depth(parent, local_delta, rel))
    return maximum


def assign_representations(
    entries: dict[str, ImageEntry],
    candidates_by_rel: dict[str, list[Candidate]],
) -> tuple[dict[str, str], dict[str, Candidate], set[str]]:
    parent: dict[str, str] = {}
    chosen: dict[str, Candidate] = {}
    local_delta: set[str] = set()

    order = sorted(
        entries,
        key=lambda rel: (
            len(entries[rel].full_body)
            - (
                len(candidates_by_rel[rel][0].body)
                if candidates_by_rel[rel]
                else len(entries[rel].full_body)
            ),
            rel,
        ),
        reverse=True,
    )
    for target in order:
        for candidate in candidates_by_rel[target]:
            if candidate.base is not None and would_cycle(
                parent, target, candidate.base
            ):
                continue
            previous_parent = parent.get(target)
            previous_choice = chosen.get(target)
            previous_local = target in local_delta
            if candidate.base is None:
                local_delta.add(target)
            else:
                parent[target] = candidate.base
                local_delta.discard(target)
            chosen[target] = candidate
            if max_depth(entries, parent, local_delta) <= MAX_DELTA_DEPTH:
                break
            if previous_parent is None:
                parent.pop(target, None)
            else:
                parent[target] = previous_parent
            if previous_choice is None:
                chosen.pop(target, None)
            else:
                chosen[target] = previous_choice
            if previous_local:
                local_delta.add(target)
            else:
                local_delta.discard(target)

    if max_depth(entries, parent, local_delta) > MAX_DELTA_DEPTH:
        fail("internal error: delta depth bound was not enforced")
    return parent, chosen, local_delta


def build_entries(
    selected: list[str],
    sources: dict[str, Path],
    canonical: dict[str, Path],
    jobs: int,
) -> tuple[dict[str, ImageEntry], list[str]]:
    entries: dict[str, ImageEntry] = {}
    non_images: list[str] = []
    for rel in selected:
        if Path(rel).suffix.lower() not in IMAGE_EXTENSIONS:
            non_images.append(rel)
    image_rels = [
        rel for rel in selected if Path(rel).suffix.lower() in IMAGE_EXTENSIONS
    ]

    def build_one(rel: str) -> ImageEntry:
        source = sources[rel]
        try:
            if rel in canonical:
                rgba = load_raw_rgba(canonical[rel])
            else:
                rgba = load_rgba(source)
        except OSError as error:
            fail(f"cannot read image {rel}: {error}")
        width, height = rgba.size
        opaque = is_opaque(rgba)
        thumbnail = dhash(rgba)
        body, kind = full_body(source, rgba)
        return ImageEntry(
            rel=rel,
            source=source,
            width=width,
            height=height,
            source_bytes=source.stat().st_size,
            opaque=opaque,
            thumbnail_hash=thumbnail,
            pixels=canonical.get(rel),
            full_body=body,
            full_kind=kind,
        )

    total = len(image_rels)
    with concurrent.futures.ThreadPoolExecutor(max_workers=jobs) as pool:
        futures = {pool.submit(build_one, rel): rel for rel in image_rels}
        for index, future in enumerate(
            concurrent.futures.as_completed(futures), 1
        ):
            entry = future.result()
            entries[entry.rel] = entry
            if index % 50 == 0 or index == total:
                print(
                    f"  full bodies: {index}/{total}",
                    file=sys.stderr,
                    flush=True,
                )
    return entries, non_images


def evaluate_candidates(
    entries: dict[str, ImageEntry],
    jobs: int,
) -> dict[str, list[Candidate]]:
    groups: defaultdict[tuple[int, int], list[ImageEntry]] = defaultdict(list)
    for entry in entries.values():
        groups[(entry.width, entry.height)].append(entry)

    candidates: dict[str, list[Candidate]] = {}
    cache = ImageCache(IMAGE_CACHE_BYTES)
    total = len(entries)

    def evaluate_one(target: ImageEntry) -> tuple[str, list[Candidate]]:
        group = groups[(target.width, target.height)]
        bases = [
            entries[base_rel]
            for base_rel in candidate_base_paths(target, group)
            if base_rel in entries
        ]
        target_image = cache.get(target)
        return target.rel, candidate_bodies(
            target, target_image, bases, cache
        )

    targets = sorted(entries.values(), key=lambda item: item.rel)
    with concurrent.futures.ThreadPoolExecutor(
        max_workers=min(jobs, 8)
    ) as pool:
        futures = {
            pool.submit(evaluate_one, target): target.rel for target in targets
        }
        for index, future in enumerate(
            concurrent.futures.as_completed(futures), 1
        ):
            rel, values = future.result()
            candidates[rel] = values
            if index % 25 == 0 or index == total:
                print(
                    f"  candidates: {index}/{total}",
                    file=sys.stderr,
                    flush=True,
                )
    return candidates


def prepare_canonical_pixels(
    root: Path,
    selected: list[str],
    raw_decoder: Path | None,
    raw_dir: Path,
) -> dict[str, Path]:
    image_entries = [
        rel for rel in selected if Path(rel).suffix.lower() in IMAGE_EXTENSIONS
    ]
    if raw_decoder is None:
        jpegs = [
            rel
            for rel in image_entries
            if Path(rel).suffix.lower() in JPEG_EXTENSIONS
        ]
        if jpegs:
            fail(
                "--raw-decoder is required when the media set contains JPEG: "
                "runtime T=0 cannot be guaranteed with Pillow's JPEG IDCT"
            )
        print(
            "WARN: --raw-decoder not supplied; PNG pixel verification uses Pillow decoders",
            file=sys.stderr,
        )
        return {}
    decoder = raw_decoder.resolve(strict=True)
    if not decoder.is_file():
        fail(f"raw decoder is not a file: {decoder}")
    raw_dir.mkdir(parents=True, exist_ok=True)
    listing = raw_dir / "inputs.txt"
    listing.write_text("\n".join(image_entries) + "\n", encoding="utf-8")
    command = [
        str(decoder),
        "--root",
        str(root),
        "--list",
        str(listing),
        "--out-dir",
        str(raw_dir / "rgba"),
    ]
    result = subprocess.run(
        command,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode != 0:
        fail(
            "raw decoder failed:\n"
            + (result.stderr.strip() or result.stdout.strip() or f"exit={result.returncode}")
        )
    mapping = {
        rel: raw_dir / "rgba" / (rel + ".rgba")
        for rel in image_entries
    }
    missing = [rel for rel, path in mapping.items() if not path.is_file()]
    if missing:
        fail("raw decoder output missing: " + ", ".join(missing[:8]))
    print(f"==> canonical RGBA: {len(mapping)} images via {decoder.name}", file=sys.stderr)
    return mapping


def final_bodies(
    entries: dict[str, ImageEntry],
    parent: dict[str, str],
    local_delta: set[str],
    chosen: dict[str, Candidate],
    non_images: list[str],
    sources: dict[str, Path],
) -> tuple[dict[str, bytes], Counter[str], dict[str, int]]:
    bodies: dict[str, bytes] = {}
    modes: Counter[str] = Counter()
    depths: dict[str, int] = {}
    for rel in non_images:
        bodies[rel] = sources[rel].read_bytes()
        modes["non_image"] += 1
        depths[rel] = 0
    for rel, entry in entries.items():
        if rel in chosen:
            candidate = chosen[rel]
            bodies[rel] = candidate.body
            modes[
                {
                    MODE_RECT_PATCH: "mode1",
                    MODE_SPARSE_CROP: "mode2",
                    MODE_MASKED_PATCH: "mode3",
                }[candidate.mode]
            ] += 1
            depths[rel] = chain_depth(parent, local_delta, rel)
        else:
            bodies[rel] = entry.full_body
            modes["full"] += 1
            depths[rel] = 0
    return bodies, modes, depths


def render_body(
    rel: str,
    bodies: dict[str, bytes],
    *,
    depth: int = 0,
    visiting: set[str] | None = None,
    cache: OrderedDict[str, Image.Image] | None = None,
) -> Image.Image:
    visiting = set() if visiting is None else visiting
    cache = OrderedDict() if cache is None else cache
    if rel in visiting:
        fail(f"staged delta dependency cycle detected at {rel}")
    if rel in cache:
        image = cache.pop(rel)
        cache[rel] = image
        return image
    if depth > MAX_DELTA_DEPTH:
        fail(f"staged delta depth exceeds {MAX_DELTA_DEPTH}: {rel}")
    body = bodies.get(rel)
    if body is None:
        fail(f"staged body is missing: {rel}")
    header = parse_delta(rel, body)
    if header is None:
        try:
            with Image.open(io.BytesIO(body)) as opened:
                opened.load()
                image = opened.convert("RGBA")
        except OSError as error:
            fail(f"cannot decode staged image {rel}: {error}")
    else:
        if depth >= MAX_DELTA_DEPTH:
            fail(f"staged delta depth exceeds {MAX_DELTA_DEPTH}: {rel}")
        visiting.add(rel)
        try:
            with Image.open(io.BytesIO(header.payload)) as opened:
                opened.load()
                patch = opened.convert("RGBA")
            x, y, width, height = header.rect
            if patch.size != (width, height):
                fail(
                    f"staged delta patch for {rel} is {patch.size[0]}x{patch.size[1]}, "
                    f"expected {width}x{height}"
                )
            canvas = header.canvas
            if header.mode == MODE_SPARSE_CROP:
                image = Image.new("RGBA", canvas, (0, 0, 0, 0))
                image.paste(patch, (x, y))
            else:
                base = render_body(
                    header.base_path,
                    bodies,
                    depth=depth + 1,
                    visiting=visiting,
                    cache=cache,
                )
                if base.size != canvas:
                    fail(
                        f"staged delta base for {rel} is "
                        f"{base.size[0]}x{base.size[1]}, expected "
                        f"{canvas[0]}x{canvas[1]}"
                    )
                image = base.copy()
                if header.mode == MODE_RECT_PATCH:
                    image.paste(patch, (x, y))
                else:
                    alpha = patch.getchannel("A")
                    histogram = alpha.histogram()
                    if any(histogram[1:255]):
                        fail(f"mode 3 patch for {rel} contains partial alpha")
                    image.paste(patch, (x, y), alpha)
        finally:
            visiting.discard(rel)
    cache[rel] = image
    while len(cache) > 32:
        cache.popitem(last=False)
    return image


def delta_parent_map(
    selected: list[str],
    bodies: dict[str, bytes],
) -> dict[str, str]:
    parents: dict[str, str] = {}
    for rel in selected:
        if Path(rel).suffix.lower() not in IMAGE_EXTENSIONS:
            continue
        header = parse_delta(rel, bodies[rel])
        if header is not None and header.base_path:
            parents[rel] = header.base_path
    return parents


def verify_bodies(
    bodies: dict[str, bytes],
    selected: list[str],
    sources: dict[str, Path],
    canonical: dict[str, Path],
) -> tuple[Counter[str], dict[str, int]]:
    parent_map = delta_parent_map(selected, bodies)
    local_delta = {
        rel
        for rel in selected
        if Path(rel).suffix.lower() in IMAGE_EXTENSIONS
        and (header := parse_delta(rel, bodies[rel])) is not None
        and header.mode == MODE_SPARSE_CROP
    }
    cache: OrderedDict[str, Image.Image] = OrderedDict()
    modes: Counter[str] = Counter()
    depths: dict[str, int] = {}
    for rel in selected:
        if Path(rel).suffix.lower() not in IMAGE_EXTENSIONS:
            if bodies[rel] != sources[rel].read_bytes():
                fail(f"non-image media bytes differ from source: {rel}")
            modes["non_image"] += 1
            depths[rel] = 0
            continue
        header = parse_delta(rel, bodies[rel])
        representation = "full"
        if header is None:
            modes["full"] += 1
            depths[rel] = 0
        else:
            representation = {
                MODE_RECT_PATCH: "mode1",
                MODE_SPARSE_CROP: "mode2",
                MODE_MASKED_PATCH: "mode3",
            }[header.mode]
            modes[
                representation
            ] += 1
            if header.base_path:
                representation += f" base={header.base_path}"
            depths[rel] = chain_depth(parent_map, local_delta, rel)
            if depths[rel] > MAX_DELTA_DEPTH:
                fail(
                    f"staged delta depth for {rel} is {depths[rel]}, "
                    f"maximum is {MAX_DELTA_DEPTH}"
                )
        actual = render_body(rel, bodies, cache=cache)
        expected = (
            load_raw_rgba(canonical[rel])
            if rel in canonical
            else load_rgba(sources[rel])
        )
        if actual.size != expected.size:
            fail(f"size mismatch for {rel}: {actual.size} != {expected.size}")
        if actual.tobytes() != expected.tobytes():
            difference = ImageChops.difference(actual, expected)
            maximum = max(channel[1] for channel in difference.getextrema())
            actual_bytes = actual.tobytes()
            expected_bytes = expected.tobytes()
            differing_pixels = sum(
                1
                for offset in range(0, len(actual_bytes), 4)
                if actual_bytes[offset : offset + 4]
                != expected_bytes[offset : offset + 4]
            )
            fail(
                f"pixel mismatch for {rel} ({representation}): "
                f"max_channel_diff={maximum} differing_pixels={differing_pixels} "
                f"(strict T=0 requires 0)"
            )
    return modes, depths


def verify_stage(
    dest: Path,
    selected: list[str],
    sources: dict[str, Path],
    canonical: dict[str, Path],
) -> None:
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
    bodies = {
        rel: dest.joinpath(*release_data.path_parts(rel)).read_bytes()
        for rel in selected
    }
    modes, depths = verify_bodies(bodies, selected, sources, canonical)
    staged_bytes = sum(len(body) for body in bodies.values())
    print(
        f"delta media verified: {len(selected)} files / {staged_bytes} staged bytes "
        f"(strict T=0), full={modes['full']} mode1={modes['mode1']} "
        f"mode2={modes['mode2']} mode3={modes['mode3']} "
        f"max_depth={max(depths.values(), default=0)}"
    )
    print(f"  staging destination: {dest}")


def write_report(path: Path | None, report: dict[str, object]) -> None:
    if path is None:
        return
    path = path.resolve()
    path.parent.mkdir(parents=True, exist_ok=True)
    descriptor, temporary_name = tempfile.mkstemp(
        prefix=f".{path.name}.", suffix=".tmp", dir=path.parent
    )
    temporary = Path(temporary_name)
    try:
        with os.fdopen(descriptor, "w", encoding="utf-8", newline="") as handle:
            handle.write(json.dumps(report, indent=2, ensure_ascii=False) + "\n")
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temporary, path)
    except BaseException:
        temporary.unlink(missing_ok=True)
        raise


def validate_media_inputs(sources: dict[str, Path]) -> None:
    for rel, source in sources.items():
        if source.suffix.lower() not in IMAGE_EXTENSIONS:
            continue
        try:
            with Image.open(source) as opened:
                if (
                    opened.format == "PNG"
                    and opened.mode in lossless_media.PNG_MODES_UNSUPPORTED
                ):
                    fail(
                        f"image {rel} uses unsupported PNG mode {opened.mode!r}: "
                        "16-bit/high-depth PNG cannot be staged with exact T=0"
                    )
                width, height = opened.size
        except OSError as error:
            fail(f"cannot read image header for {rel}: {error}")
        if width <= 0 or height <= 0 or width > 0xFFFF or height > 0xFFFF:
            fail(
                f"image {rel} size {width}x{height} cannot be represented in "
                "WOLFDLT1 (1..65535 per axis)"
            )


def _replace_stage_atomically(stage: Path, dest: Path) -> None:
    backup: Path | None = None
    if dest.exists():
        backup = Path(
            tempfile.mkdtemp(
                prefix=f".{dest.name}.backup-",
                dir=dest.parent,
            )
        )
        backup.rmdir()
        os.replace(dest, backup)
    try:
        os.replace(stage, dest)
    except BaseException:
        if backup is not None and backup.exists() and not dest.exists():
            os.replace(backup, dest)
        raise
    if backup is not None:
        shutil.rmtree(backup)


def publish_delta_stage(
    *,
    dest: Path,
    selected: list[str],
    bodies: dict[str, bytes],
    sources: dict[str, Path],
    canonical: dict[str, Path],
    report_path: Path | None,
    report: dict[str, object],
) -> None:
    dest.parent.mkdir(parents=True, exist_ok=True)
    stage = Path(
        tempfile.mkdtemp(
            prefix=f".{dest.name}.staging-",
            dir=dest.parent,
        )
    )
    try:
        for rel in selected:
            target = stage.joinpath(*release_data.path_parts(rel))
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(bodies[rel])
        verify_stage(stage, selected, sources, canonical)
        _replace_stage_atomically(stage, dest)
    except BaseException:
        shutil.rmtree(stage, ignore_errors=True)
        raise
    write_report(report_path, report)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", required=True, type=Path)
    parser.add_argument("--manifest", required=True, type=Path)
    parser.add_argument("--dest", required=True, type=Path)
    parser.add_argument("--report-json", type=Path)
    parser.add_argument("--include-prefix", action="append", default=[])
    parser.add_argument("--raw-decoder", type=Path)
    parser.add_argument(
        "--jobs",
        type=int,
        default=min(16, max(1, os.cpu_count() or 1)),
        help="parallel full-body encoders (default: up to 16)",
    )
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument(
        "--verify-only",
        action="store_true",
        help="verify an existing staging tree against the original source pixels",
    )
    args = parser.parse_args()
    if args.jobs < 1:
        fail("--jobs must be at least 1")

    root = args.root.resolve(strict=True)
    if not root.is_dir():
        fail(f"data root is not a directory: {root}")
    prefixes = release_data.normalize_prefixes(args.include_prefix)
    if not prefixes:
        fail("at least one --include-prefix is required")
    entries = release_data.read_manifest(args.manifest.resolve())
    selected = selected_media(entries, prefixes)
    sources = {rel: release_data.resolve_source(root, rel) for rel in selected}
    validate_media_inputs(sources)

    dest = ensure_safe_dest(args.dest, replacing=not args.verify_only)
    if args.dry_run:
        total = sum(path.stat().st_size for path in sources.values())
        print(f"dry-run: {len(selected)} media files ({total} bytes)")
        print(f"  staging destination: {dest}")
        return
    work_out = Path(__file__).resolve().parents[2] / "work" / "out"
    work_out.mkdir(parents=True, exist_ok=True)
    raw_temporary = tempfile.TemporaryDirectory(prefix="media-raw-", dir=work_out)
    atexit.register(raw_temporary.cleanup)
    canonical = prepare_canonical_pixels(
        root, selected, args.raw_decoder, Path(raw_temporary.name)
    )
    if args.verify_only:
        if args.report_json is not None:
            fail("--report-json cannot be combined with --verify-only")
        if not dest.is_dir():
            fail(f"delta media staging tree missing: {dest}")
        verify_stage(dest, selected, sources, canonical)
        return

    print(
        f"==> indexing {len(selected)} media entries",
        file=sys.stderr,
        flush=True,
    )
    image_entries, non_images = build_entries(
        selected, sources, canonical, args.jobs
    )
    candidates_by_rel = evaluate_candidates(image_entries, args.jobs)
    parent, chosen, local_delta = assign_representations(
        image_entries, candidates_by_rel
    )
    bodies, modes, depths = final_bodies(
        image_entries,
        parent,
        local_delta,
        chosen,
        non_images,
        sources,
    )
    verify_modes, verify_depths = verify_bodies(
        bodies, selected, sources, canonical
    )
    if modes != verify_modes:
        fail(
            f"internal mode accounting mismatch: built={modes} verified={verify_modes}"
        )
    if depths != verify_depths:
        fail("internal depth accounting mismatch")

    source_total = sum(sources[rel].stat().st_size for rel in selected)
    staged_total = sum(len(body) for body in bodies.values())
    full_bytes = sum(len(entry.full_body) for entry in image_entries.values())
    delta_bytes = sum(len(candidate.body) for candidate in chosen.values())
    full_kinds = Counter(entry.full_kind for entry in image_entries.values())
    mode_counts = Counter()
    depth_counts = Counter(depths.values())
    patch_rows: list[dict[str, object]] = []
    cross_directory = 0
    for rel, candidate in sorted(chosen.items()):
        mode_name = {
            MODE_RECT_PATCH: "mode1",
            MODE_SPARSE_CROP: "mode2",
            MODE_MASKED_PATCH: "mode3",
        }[candidate.mode]
        mode_counts[mode_name] += 1
        if (
            candidate.base is not None
            and Path(candidate.base).parent != Path(rel).parent
        ):
            cross_directory += 1
        patch_rows.append(
            {
                "path": rel,
                "mode": candidate.mode,
                "mode_name": mode_name,
                "base": candidate.base,
                "rect": list(candidate.rect),
                "depth": depths[rel],
                "source_bytes": image_entries[rel].source_bytes,
                "full_bytes": len(image_entries[rel].full_body),
                "body_bytes": len(candidate.body),
            }
        )

    mode_summary = {
        "full": modes["full"],
        "mode1": mode_counts["mode1"],
        "mode2": mode_counts["mode2"],
        "mode3": mode_counts["mode3"],
    }
    report = {
        "schema": "wolf-lossless-media-v2",
        "entries": len(selected),
        "images": len(image_entries),
        "non_images": len(non_images),
        "source_bytes": source_total,
        "staged_bytes": staged_total,
        "full_bytes": full_bytes,
        "delta_bytes": delta_bytes,
        "modes": mode_summary,
        "full_kinds": dict(sorted(full_kinds.items())),
        "depths": {str(depth): count for depth, count in sorted(depth_counts.items())},
        "cross_directory_patches": cross_directory,
        "max_depth": max(depths.values(), default=0),
        "patches": patch_rows,
    }
    if not args.dry_run:
        publish_delta_stage(
            dest=dest,
            selected=selected,
            bodies=bodies,
            sources=sources,
            canonical=canonical,
            report_path=args.report_json,
            report=report,
        )
    else:
        write_report(args.report_json, report)

    savings = 0.0 if source_total == 0 else 100.0 * (1.0 - staged_total / source_total)
    prefix = "dry-run: " if args.dry_run else ""
    print(
        f"delta media: {len(selected)} files / {source_total} bytes -> "
        f"{staged_total} bytes ({savings:.2f}% smaller raw)"
    )
    print(
        f"  images={len(image_entries)} full={modes['full']} "
        f"mode1={mode_counts['mode1']} mode2={mode_counts['mode2']} "
        f"mode3={mode_counts['mode3']} max_depth={report['max_depth']} "
        f"cross_dir={cross_directory}"
    )
    print(f"  {prefix}staging destination: {dest}")
    if args.report_json is not None:
        print(f"  report: {args.report_json}")


if __name__ == "__main__":
    main()
