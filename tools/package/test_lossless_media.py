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

    def test_jpeg_is_copied_byte_for_byte(self) -> None:
        source = self.scratch / "photo.jpg"
        Image.new("RGB", (96, 64), (41, 93, 157)).save(
            source, format="JPEG", quality=91
        )
        original = source.read_bytes()
        target = self.scratch / "staged" / "photo.jpg"

        kind, before, after = lossless_media.stage_one(source, target)

        self.assertEqual(kind, "copied")
        self.assertEqual((before, after), (len(original), len(original)))
        self.assertEqual(target.read_bytes(), original)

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
