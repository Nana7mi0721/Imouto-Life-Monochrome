#!/usr/bin/env python3
"""Tests for CI workflow engine redline checks (stdlib only)."""

from __future__ import annotations

import shutil
import subprocess
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
CI_WORKFLOW_PATH = REPO_ROOT / ".github" / "workflows" / "ci.yml"


def _redlines_step_script(text: str) -> str:
    marker = "      - name: Verify global engine redlines\n"
    start = text.index(marker)
    rest = text[start + len(marker) :]
    lines = rest.splitlines()
    run_index = next(i for i, line in enumerate(lines) if line.strip() == "run: |")
    body = []
    for line in lines[run_index + 1 :]:
        if line and not line.startswith("          "):
            break
        body.append(line[10:] if line.startswith("          ") else line)
    return "\n".join(body)


class CiWorkflowRedlineTests(unittest.TestCase):
    def test_ci_yml_has_no_godot_headless_job(self) -> None:
        text = CI_WORKFLOW_PATH.read_text(encoding="utf-8")
        self.assertNotIn("godot-headless:", text)
        self.assertNotIn("godot/export_presets.cfg", text)
        self.assertNotIn("godot/project.godot", text)
        self.assertNotIn("build-godot.sh", text)

    def test_ci_yml_verifies_mobile_landscape_and_promotion_redlines(self) -> None:
        text = CI_WORKFLOW_PATH.read_text(encoding="utf-8")
        script = _redlines_step_script(text)
        self.assertIn("android-shell/app/src/main/AndroidManifest.xml", script)
        self.assertIn("sensorLandscape", script)
        self.assertIn("ios-shell/Info.plist", script)
        self.assertIn("UIInterfaceOrientationLandscapeLeft", script)
        self.assertIn("UIInterfaceOrientationLandscapeRight", script)
        self.assertIn("CADisableMinimumFrameDurationOnPhone", script)
        self.assertIn("UIInterfaceOrientationPortrait", script)

        bash = shutil.which("bash")
        if bash is None:
            self.skipTest("bash is required to execute workflow shell snippet")

        result = subprocess.run(
            [bash, "-c", script],
            cwd=str(REPO_ROOT),
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(
            result.returncode,
            0,
            msg=f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}",
        )


if __name__ == "__main__":
    unittest.main()
