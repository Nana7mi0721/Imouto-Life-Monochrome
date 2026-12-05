#!/usr/bin/env python3
"""Focused tests for the Godot headless wrapper."""

from __future__ import annotations

import sys
import unittest
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(TOOLS_DIR))

import run_godot_headless as wrapper  # noqa: E402


class RunGodotHeadlessTests(unittest.TestCase):
    def test_editor_settings_override_host_network_and_adb_keys(self) -> None:
        source = "\n".join(
            [
                '[gd_resource type="EditorSettings" format=3]',
                "",
                "[resource]",
                "network/connection/network_mode = 2",
                "network/connection/check_for_updates = 1",
                "export/android/shutdown_adb_on_exit = true",
                "export/android/android_sdk_path = \"C:/android\"",
            ]
        )

        result = wrapper._sanitize_editor_settings(source)

        self.assertIn("network/connection/network_mode = 0", result)
        self.assertIn("network/connection/check_for_updates = 0", result)
        self.assertIn("export/android/shutdown_adb_on_exit = false", result)
        self.assertIn('export/android/android_sdk_path = "C:/android"', result)
        self.assertNotIn("network_mode = 2", result)

    def test_expected_outputs_require_nonempty_files(self) -> None:
        with self.subTest("empty list is not a completed output"):
            self.assertFalse(wrapper._expected_outputs_ready([]))

    def test_fatal_export_lines_are_detected(self) -> None:
        fatal = wrapper._fatal_line(["normal", "SCRIPT ERROR: parse failed"])
        self.assertEqual(fatal, "SCRIPT ERROR: parse failed")
        self.assertIsNone(wrapper._fatal_line(["normal"]))


if __name__ == "__main__":
    unittest.main()
