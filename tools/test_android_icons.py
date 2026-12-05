#!/usr/bin/env python3
"""Verify the Android adaptive icon safe-zone and light background."""

from __future__ import annotations

import sys
import tempfile
import unittest
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parent
REPO_ROOT = TOOLS_DIR.parent
sys.path.insert(0, str(TOOLS_DIR / "package"))

import android_data  # noqa: E402

try:
    from PIL import Image
except ImportError:
    Image = None


@unittest.skipIf(Image is None, "Pillow is required for Android icon tests")
class AndroidIconTests(unittest.TestCase):
    def test_adaptive_foreground_uses_72_percent_safe_zone_and_light_background(self) -> None:
        scratch_root = REPO_ROOT / "work" / "out"
        scratch_root.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(
            prefix="test-android-icons-", dir=scratch_root
        ) as temporary:
            root = Path(temporary)
            source = root / "source.png"
            Image.new("RGBA", (128, 128), (10, 20, 30, 255)).save(source)
            destination = root / "icons"

            android_data.stage_android_icons(source, destination)

            with Image.open(destination / "~icon_android.png") as legacy:
                self.assertEqual(legacy.size, (192, 192))
            with Image.open(destination / "~icon_android_fg.png") as foreground:
                self.assertEqual(foreground.size, (432, 432))
                bounds = foreground.getchannel("A").getbbox()
                self.assertIsNotNone(bounds)
                left, top, right, bottom = bounds
                self.assertEqual((left, top, right, bottom), (60, 60, 372, 372))
                self.assertEqual(right - left, 312)
                self.assertEqual(bottom - top, 312)
            with Image.open(destination / "~icon_android_bg.png") as background:
                self.assertEqual(background.size, (432, 432))
                self.assertEqual(
                    background.convert("RGBA").getextrema(),
                    ((220, 220), (220, 220), (220, 220), (255, 255)),
                )


if __name__ == "__main__":
    unittest.main()
