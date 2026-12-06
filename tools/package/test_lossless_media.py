#!/usr/bin/env python3
"""Focused contract tests for the lossless release media stage."""

from __future__ import annotations

import io
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

TOOLS_DIR = Path(__file__).resolve().parent
REPO_ROOT = TOOLS_DIR.parents[1]
sys.path.insert(0, str(TOOLS_DIR))

import lossless_media  # noqa: E402

try:
    from PIL import Image
except ImportError:
    Image = None


def jpeg_segment(marker: int, payload: bytes) -> bytes:
    return b"\xff" + bytes([marker]) + (len(payload) + 2).to_bytes(2, "big") + payload


@unittest.skipIf(Image is None, "Pillow is required for lossless media tests")
class LosslessMediaTests(unittest.TestCase):
    def setUp(self) -> None:
        scratch_root = REPO_ROOT / "work" / "out"
        scratch_root.mkdir(parents=True, exist_ok=True)
        self._temporary = tempfile.TemporaryDirectory(
            prefix="test-lossless-media-", dir=scratch_root
        )
        self.scratch = Path(self._temporary.name)

    def tearDown(self) -> None:
        self._temporary.cleanup()

    def test_png_webp_body_is_pixel_identical(self) -> None:
        source = self.scratch / "pixels.png"
        image = Image.new("RGBA", (32, 32))
        pixels = image.load()
        for y in range(image.height):
            for x in range(image.width):
                pixels[x, y] = (
                    (x * 17 + y * 3) & 0xFF,
                    (x * 5 + y * 29) & 0xFF,
                    (x * 11 + y * 13) & 0xFF,
                    (x * 7 + y * 19) & 0xFF,
                )
        image.save(source, format="PNG")

        body = lossless_media.png_to_webp(source)

        self.assertIsNotNone(body)
        self.assertTrue(body.startswith(b"RIFF"))
        self.assertEqual(body[8:12], b"WEBP")
        with Image.open(io.BytesIO(body)) as decoded:
            decoded.load()
            self.assertEqual(decoded.convert("RGBA").tobytes(), image.tobytes())

    def test_jpeg_to_webp_is_pixel_identical(self) -> None:
        source = self.scratch / "photo.jpg"
        image = Image.new("RGB", (64, 64))
        pixels = image.load()
        for y in range(image.height):
            for x in range(image.width):
                pixels[x, y] = (
                    (x * 4) & 0xFF,
                    (x * 2) & 0xFF,
                    max(0, 255 - x * 3),
                )
        image.save(source, format="JPEG", quality=95)
        original = source.read_bytes()
        target = self.scratch / "staged" / "photo.jpg"

        kind, before, after = lossless_media.stage_one(source, target)

        body = target.read_bytes()
        self.assertEqual(kind, "reencoded")
        self.assertEqual(before, len(original))
        self.assertLess(after, before)
        self.assertTrue(body.startswith(b"RIFF"))
        self.assertEqual(body[8:12], b"WEBP")
        with Image.open(source) as decoded_source:
            decoded_source.load()
            expected = decoded_source.convert("RGBA").tobytes()
        with Image.open(io.BytesIO(body)) as decoded:
            decoded.load()
            self.assertEqual(decoded.convert("RGBA").tobytes(), expected)

    def test_jpeg_metadata_is_stripped_without_reencoding(self) -> None:
        source = self.scratch / "metadata.jpg"
        Image.new("RGB", (48, 32), (41, 93, 157)).save(
            source, format="JPEG", quality=91
        )
        original = source.read_bytes()
        metadata = [
            jpeg_segment(0xE1, b"Exif\x00\x00exif-payload"),
            jpeg_segment(0xE1, b"http://ns.adobe.com/xap/1.0/\x00xmp-payload"),
            jpeg_segment(0xED, b"Photoshop 3.0\x00app13-payload"),
            jpeg_segment(0xFE, b"comment-payload"),
        ]
        with_metadata = original[:2] + b"".join(metadata) + original[2:]
        source.write_bytes(with_metadata)

        stripped = lossless_media.strip_jpeg_metadata(with_metadata)

        self.assertEqual(stripped, original)
        for marker_payload in (
            b"exif-payload",
            b"xmp-payload",
            b"app13-payload",
            b"comment-payload",
        ):
            self.assertNotIn(marker_payload, stripped)
        with Image.open(io.BytesIO(with_metadata)) as before:
            before.load()
            expected = before.convert("RGBA").tobytes()
        with Image.open(io.BytesIO(stripped)) as after:
            after.load()
            self.assertEqual(after.convert("RGBA").tobytes(), expected)

    def test_malformed_jpeg_metadata_lengths_fall_back_to_original(self) -> None:
        source = self.scratch / "malformed.jpg"
        Image.new("RGB", (16, 16), (41, 93, 157)).save(
            source, format="JPEG", quality=91
        )
        original = source.read_bytes()
        for marker in (0xE1, 0xED, 0xFE):
            for segment in (
                b"\xff" + bytes([marker]) + b"\x00\x01",
                b"\xff" + bytes([marker]) + b"\xff\xffshort",
            ):
                broken = original[:2] + segment + original[2:]
                with self.subTest(marker=marker, segment=segment[:4]):
                    self.assertEqual(
                        lossless_media.strip_jpeg_metadata(broken), broken
                    )

    def test_jpeg_prefers_smaller_original_or_stripped_body_over_webp(self) -> None:
        source = self.scratch / "plain.jpg"
        Image.new("RGB", (16, 16), (41, 93, 157)).save(
            source, format="JPEG", quality=91
        )
        original = source.read_bytes()
        target = self.scratch / "staged" / "plain.jpg"

        with mock.patch.object(
            lossless_media,
            "image_to_lossless_webp",
            return_value=original + b"larger-webp",
        ):
            kind, before, after = lossless_media.stage_one(source, target)

        self.assertEqual(kind, "copied")
        self.assertEqual((before, after), (len(original), len(original)))
        self.assertEqual(target.read_bytes(), original)

        with_metadata = (
            original[:2]
            + jpeg_segment(0xFE, b"removable-comment" * 32)
            + original[2:]
        )
        source.write_bytes(with_metadata)
        stripped = lossless_media.strip_jpeg_metadata(with_metadata)
        target = self.scratch / "staged" / "stripped.jpg"
        with mock.patch.object(
            lossless_media,
            "image_to_lossless_webp",
            return_value=with_metadata + b"larger-webp",
        ):
            kind, before, after = lossless_media.stage_one(source, target)

        self.assertEqual(kind, "stripped")
        self.assertEqual(before, len(with_metadata))
        self.assertEqual(after, len(stripped))
        self.assertLess(after, before)
        self.assertEqual(target.read_bytes(), stripped)

    def test_png_is_kept_when_lossless_webp_is_not_smaller(self) -> None:
        source = self.scratch / "tiny.png"
        Image.new("RGBA", (1, 1), (1, 2, 3, 4)).save(source, format="PNG")
        original = source.read_bytes()
        target = self.scratch / "staged" / "tiny.png"

        with mock.patch.object(
            lossless_media, "png_to_webp", return_value=original + b"extra"
        ):
            kind, before, after = lossless_media.stage_one(source, target)

        self.assertEqual(kind, "copied")
        self.assertEqual((before, after), (len(original), len(original)))
        self.assertEqual(target.read_bytes(), original)

    def test_non_image_media_is_copied_verbatim(self) -> None:
        source = self.scratch / "voice.ogg"
        original = b"OggS" + bytes(range(256)) * 8
        source.write_bytes(original)
        target = self.scratch / "staged" / "voice.ogg"

        kind, before, after = lossless_media.stage_one(source, target)

        self.assertEqual(kind, "copied")
        self.assertEqual((before, after), (len(original), len(original)))
        self.assertEqual(target.read_bytes(), original)


if __name__ == "__main__":
    unittest.main()
