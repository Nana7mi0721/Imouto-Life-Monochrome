#!/usr/bin/env python3
"""Focused contract tests for WOLFDLT1 staging and reconstruction."""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from unittest import mock
from pathlib import Path

from PIL import Image

TOOLS_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(TOOLS_DIR))

import delta_media  # noqa: E402


def rgba_image(width: int, height: int, pixels: list[tuple[int, int, int, int]]) -> Image.Image:
    image = Image.new("RGBA", (width, height))
    image.putdata(pixels)
    return image


def body(image: Image.Image) -> bytes:
    return delta_media.webp_lossless(image)


def delta_body(
    mode: int,
    canvas: tuple[int, int],
    rect: tuple[int, int, int, int],
    base: str,
    patch: Image.Image,
) -> bytes:
    return delta_media.pack_delta(
        mode, canvas, rect, base, delta_media.webp_lossless(patch)
    )


class DeltaMediaTests(unittest.TestCase):
    def test_reused_non_image_media_must_match_source_bytes(self) -> None:
        scratch = TOOLS_DIR.parents[1] / "work/out"
        scratch.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch) as directory:
            root = Path(directory)
            rel = "SE/sample.ogg"
            source = root / "original"
            source.write_bytes(b"new")
            stage = root / "media-src"
            (stage / rel).parent.mkdir(parents=True)
            (stage / rel).write_bytes(b"old")
            with self.assertRaisesRegex(SystemExit, "non-image media bytes differ"):
                delta_media.verify_stage(stage, [rel], {rel: source}, {})
            (stage / rel).write_bytes(source.read_bytes())
            delta_media.verify_stage(stage, [rel], {rel: source}, {})

    def test_mode2_root_adds_one_delta_level(self) -> None:
        parent = {
            "Picture/a.png": "Picture/b.png",
            "Picture/b.png": "Picture/sparse.png",
        }
        local_delta = {"Picture/sparse.png"}
        self.assertEqual(
            delta_media.chain_depth(parent, local_delta, "Picture/sparse.png"), 1
        )
        self.assertEqual(
            delta_media.chain_depth(parent, local_delta, "Picture/b.png"), 2
        )
        self.assertEqual(
            delta_media.chain_depth(parent, local_delta, "Picture/a.png"), 3
        )
        self.assertEqual(delta_media.chain_depth({}, set(), "Picture/full.png"), 0)

    def test_jpeg_staging_requires_the_runtime_raw_decoder(self) -> None:
        with self.assertRaises(SystemExit) as raised:
            delta_media.prepare_canonical_pixels(
                Path("."), ["cg/photo.jpg"], None, Path("unused")
            )
        self.assertIn("--raw-decoder", str(raised.exception))

    def test_mode1_reconstructs_the_exact_rectangle(self) -> None:
        base = rgba_image(3, 3, [(index, index, index, 255) for index in range(9)])
        patch = rgba_image(
            2,
            2,
            [
                (10, 20, 30, 255),
                (40, 50, 60, 255),
                (70, 80, 90, 255),
                (100, 110, 120, 255),
            ],
        )
        bodies = {
            "Picture/base.png": body(base),
            "Picture/delta.png": delta_body(
                1, (3, 3), (1, 1, 2, 2), "Picture/base.png", patch
            ),
        }

        actual = delta_media.render_body("Picture/delta.png", bodies)

        expected = base.copy()
        expected.paste(patch, (1, 1))
        self.assertEqual(actual.tobytes(), expected.tobytes())

    def test_mode2_starts_from_a_transparent_canvas(self) -> None:
        patch = rgba_image(2, 2, [(255, 0, 0, 255)] * 4)
        bodies = {
            "Picture/sparse.png": delta_body(
                2, (4, 4), (1, 1, 2, 2), "", patch
            )
        }

        actual = delta_media.render_body("Picture/sparse.png", bodies)

        self.assertEqual(actual.getpixel((0, 0)), (0, 0, 0, 0))
        self.assertEqual(actual.getpixel((1, 1)), (255, 0, 0, 255))
        self.assertEqual(actual.getpixel((3, 3)), (0, 0, 0, 0))

    def test_mode3_copies_only_opaque_mask_pixels(self) -> None:
        base = rgba_image(3, 3, [(20, 30, 40, 255)] * 9)
        patch = rgba_image(
            2,
            2,
            [
                (0, 0, 0, 0),
                (200, 100, 50, 255),
                (0, 0, 0, 0),
                (0, 0, 0, 0),
            ],
        )
        bodies = {
            "Picture/base.png": body(base),
            "Picture/masked.png": delta_body(
                3, (3, 3), (0, 0, 2, 2), "Picture/base.png", patch
            ),
        }

        actual = delta_media.render_body("Picture/masked.png", bodies)

        self.assertEqual(actual.getpixel((0, 0)), (20, 30, 40, 255))
        self.assertEqual(actual.getpixel((1, 0)), (200, 100, 50, 255))
        self.assertEqual(actual.getpixel((2, 2)), (20, 30, 40, 255))

    def test_mode3_rejects_partial_alpha(self) -> None:
        base = rgba_image(2, 2, [(1, 2, 3, 255)] * 4)
        patch = rgba_image(2, 2, [(9, 8, 7, 128)] * 4)
        bodies = {
            "Picture/base.png": body(base),
            "Picture/bad.png": delta_body(
                3, (2, 2), (0, 0, 2, 2), "Picture/base.png", patch
            ),
        }

        with self.assertRaises(SystemExit):
            delta_media.render_body("Picture/bad.png", bodies)

    def test_depth_three_is_accepted_and_depth_four_is_rejected(self) -> None:
        base = rgba_image(2, 2, [(5, 6, 7, 255)] * 4)
        patch = rgba_image(1, 1, [(9, 9, 9, 255)])
        bodies = {"Picture/base.png": body(base)}
        previous = "Picture/base.png"
        for depth in range(1, 5):
            name = f"Picture/depth{depth}.png"
            bodies[name] = delta_body(
                1, (2, 2), (0, 0, 1, 1), previous, patch
            )
            previous = name

        actual = delta_media.render_body("Picture/depth3.png", bodies)
        self.assertEqual(actual.getpixel((0, 0)), (9, 9, 9, 255))
        with self.assertRaises(SystemExit):
            delta_media.render_body("Picture/depth4.png", bodies)

    def test_dependency_cycle_is_rejected(self) -> None:
        patch = rgba_image(1, 1, [(9, 9, 9, 255)])
        bodies = {
            "Picture/a.png": delta_body(
                1, (2, 2), (0, 0, 1, 1), "Picture/b.png", patch
            ),
            "Picture/b.png": delta_body(
                1, (2, 2), (0, 0, 1, 1), "Picture/a.png", patch
            ),
        }

        with self.assertRaises(SystemExit):
            delta_media.render_body("Picture/a.png", bodies)

    def test_pack_delta_rejects_unsafe_base_and_out_of_range_geometry(self) -> None:
        payload = body(rgba_image(1, 1, [(1, 2, 3, 255)]))
        cases = (
            (1, (2, 2), (0, 0, 1, 1), "../escape.png"),
            (1, (2, 2), (0, 0, 1, 1), "/absolute.png"),
            (1, (2, 2), (1, 1, 2, 2), "Picture/base.png"),
            (2, (2, 2), (0, 0, 1, 1), "Picture/base.png"),
            (1, (70_000, 2), (0, 0, 1, 1), "Picture/base.png"),
            (9, (2, 2), (0, 0, 1, 1), "Picture/base.png"),
        )
        for mode, canvas, rect, base in cases:
            with self.subTest(mode=mode, canvas=canvas, rect=rect, base=base):
                with self.assertRaises(SystemExit):
                    delta_media.pack_delta(mode, canvas, rect, base, payload)

    def test_16_bit_png_is_rejected_before_staging(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "deep.png"
            Image.new("I;16", (2, 2), 7).save(path, format="PNG")
            with self.assertRaises(SystemExit) as raised:
                delta_media.validate_media_inputs({"Picture/deep.png": path})
            self.assertIn("PNG mode", str(raised.exception))
            with self.assertRaises(SystemExit):
                delta_media.load_rgba(path)

    def test_write_report_uses_an_atomic_unique_temporary(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            report = root / "report.json"
            delta_media.write_report(report, {"schema": "wolf-lossless-media-v2"})
            self.assertEqual(
                json.loads(report.read_text(encoding="utf-8"))["schema"],
                "wolf-lossless-media-v2",
            )
            leftovers = sorted(path.name for path in root.iterdir() if path != report)
            self.assertEqual(leftovers, [])

    def test_failed_stage_verification_preserves_dest_and_skips_report(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            dest = root / "media-src"
            dest.mkdir()
            (dest / "old.txt").write_text("old", encoding="utf-8")
            report = root / "report.json"

            with mock.patch.object(
                delta_media,
                "verify_stage",
                side_effect=SystemExit("validation failed"),
            ):
                with self.assertRaises(SystemExit):
                    delta_media.publish_delta_stage(
                        dest=dest,
                        selected=["Picture/new.png"],
                        bodies={"Picture/new.png": b"new"},
                        sources={},
                        canonical={},
                        report_path=report,
                        report={"schema": "wolf-lossless-media-v2"},
                    )

            self.assertEqual(
                (dest / "old.txt").read_text(encoding="utf-8"),
                "old",
            )
            self.assertFalse(report.exists())
            self.assertEqual(
                [path.name for path in root.iterdir() if "staging" in path.name],
                [],
            )

    def test_verified_stage_replaces_dest_before_report_is_written(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            dest = root / "media-src"
            dest.mkdir()
            (dest / "old.txt").write_text("old", encoding="utf-8")
            report = root / "report.json"

            with mock.patch.object(delta_media, "verify_stage") as verify:
                delta_media.publish_delta_stage(
                    dest=dest,
                    selected=["Picture/new.png"],
                    bodies={"Picture/new.png": b"new"},
                    sources={},
                    canonical={},
                    report_path=report,
                    report={"schema": "wolf-lossless-media-v2"},
                )

            verify.assert_called_once()
            self.assertFalse((dest / "old.txt").exists())
            self.assertEqual(
                (dest / "Picture" / "new.png").read_bytes(),
                b"new",
            )
            self.assertEqual(
                json.loads(report.read_text(encoding="utf-8"))["schema"],
                "wolf-lossless-media-v2",
            )
            self.assertEqual(
                [
                    path.name
                    for path in root.iterdir()
                    if ".staging-" in path.name or ".backup-" in path.name
                ],
                [],
            )


if __name__ == "__main__":
    unittest.main()
