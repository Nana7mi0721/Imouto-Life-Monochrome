#!/usr/bin/env python3
"""Focused tests for the Godot headless wrapper."""

from __future__ import annotations

import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

TOOLS_DIR = Path(__file__).resolve().parent
REPO_ROOT = TOOLS_DIR.parent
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

        scratch_root = REPO_ROOT / "work" / "out"
        scratch_root.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(
            prefix="test-godot-headless-", dir=scratch_root
        ) as temporary:
            root = Path(temporary)
            empty_file = root / "empty.bin"
            empty_file.write_bytes(b"")
            nonempty_file = root / "ok.bin"
            nonempty_file.write_bytes(b"ok")

            with self.subTest("0-byte file is not ready"):
                self.assertFalse(wrapper._expected_outputs_ready([empty_file]))
            with self.subTest("non-empty file is ready"):
                self.assertTrue(wrapper._expected_outputs_ready([nonempty_file]))

    def test_fatal_export_lines_are_detected(self) -> None:
        fatal = wrapper._fatal_line(["normal", "SCRIPT ERROR: parse failed"])
        self.assertEqual(fatal, "SCRIPT ERROR: parse failed")
        self.assertIsNone(wrapper._fatal_line(["normal"]))

    def test_kill_process_tree_uses_killpg_on_posix(self) -> None:
        process = mock.Mock()
        process.pid = 4321
        process.poll.return_value = None
        with (
            mock.patch.object(wrapper.os, "name", "posix"),
            mock.patch.object(wrapper.os, "killpg", create=True) as killpg,
        ):
            wrapper._kill_process_tree(process)
        expected_signal = getattr(
            wrapper.signal, "SIGKILL", wrapper.signal.SIGTERM
        )
        killpg.assert_called_once_with(4321, expected_signal)
        process.kill.assert_not_called()

        with (
            mock.patch.object(wrapper.os, "name", "posix"),
            mock.patch.object(
                wrapper.os, "killpg", side_effect=ProcessLookupError, create=True
            ),
        ):
            wrapper._kill_process_tree(process)
        process.kill.assert_called_once()


if __name__ == "__main__":
    unittest.main()
