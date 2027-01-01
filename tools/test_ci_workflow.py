#!/usr/bin/env python3
"""Tests for CI workflow engine redline checks (stdlib only)."""

from __future__ import annotations

import re
import shutil
import subprocess
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
CI_WORKFLOW_PATH = REPO_ROOT / ".github" / "workflows" / "ci.yml"
LINUX_DOCKERFILE = REPO_ROOT / "tools" / "package" / "linux-packager" / "Dockerfile"
DISPATCH_WORKFLOWS = (
    REPO_ROOT / ".github" / "workflows" / "ios-shell-unsigned.yml",
    REPO_ROOT / ".github" / "workflows" / "linux-shell-build.yml",
    REPO_ROOT / ".github" / "workflows" / "macos-shell-build.yml",
)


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
        self.assertIn("platforms/android/app/src/main/AndroidManifest.xml", script)
        self.assertIn("sensorLandscape", script)
        self.assertIn("platforms/ios/Info.plist", script)
        self.assertIn("UIInterfaceOrientationLandscapeLeft", script)
        self.assertIn("UIInterfaceOrientationLandscapeRight", script)
        self.assertIn("CADisableMinimumFrameDurationOnPhone", script)
        self.assertIn("UIInterfaceOrientationPortrait", script)
        self.assertIn("platforms/harmony/entry/src/main/module.json5", script)
        self.assertIn("auto_rotation_landscape", script)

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

    def test_linux_packager_dockerfile_pins_immutable_versions_and_digests(self) -> None:
        text = LINUX_DOCKERFILE.read_text(encoding="utf-8")
        from_lines = [line.strip() for line in text.splitlines() if line.strip().startswith("FROM ")]
        self.assertGreaterEqual(len(from_lines), 2)
        for line in from_lines:
            self.assertRegex(
                line,
                r"@sha256:[0-9a-f]{64}\b",
                msg=f"Dockerfile FROM must pin immutable digest: {line}",
            )
        for arg_name in ("APPIMAGETOOL_URL", "RUNTIME_URL"):
            match = re.search(rf'^ARG\s+{arg_name}="([^"]+)"', text, re.MULTILINE)
            self.assertIsNotNone(match, msg=f"missing {arg_name} in Dockerfile")
            url = match.group(1)  # type: ignore[union-attr]
            self.assertNotIn("/continuous/", url)
            self.assertNotIn("/latest/", url)
        for sha_name in ("APPIMAGETOOL_SHA256", "RUNTIME_SHA256"):
            match = re.search(rf'^ARG\s+{sha_name}="([0-9a-f]{{64}})"', text, re.MULTILINE)
            self.assertIsNotNone(match, msg=f"{sha_name} must pin a 64-hex SHA-256")
        self.assertIn("sha256sum -c -", text)

    def test_dispatch_workflows_keep_expressions_out_of_run_blocks(self) -> None:
        for wf_path in DISPATCH_WORKFLOWS:
            with self.subTest(workflow=wf_path.name):
                lines = wf_path.read_text(encoding="utf-8").splitlines()
                idx = 0
                while idx < len(lines):
                    line = lines[idx]
                    m = re.match(r"^(\s*)run:\s*(.*)$", line)
                    if m:
                        indent = len(m.group(1))
                        tail = m.group(2).strip()
                        if tail and tail != "|":
                            self.assertNotIn(
                                "${{",
                                tail,
                                msg=f"{wf_path.name}:{idx + 1} inline run: contains GitHub expression",
                            )
                        else:
                            idx += 1
                            while idx < len(lines):
                                body = lines[idx]
                                if body.strip() and (len(body) - len(body.lstrip())) <= indent:
                                    idx -= 1
                                    break
                                self.assertNotIn(
                                    "${{",
                                    body,
                                    msg=f"{wf_path.name}:{idx + 1} run: block contains GitHub expression",
                                )
                                idx += 1
                    idx += 1

    def test_desktop_build_workflows_align_version_regex(self) -> None:
        expected = r"^(0|[1-9][0-9]{0,4})(\.(0|[1-9][0-9]{0,4})){2}(-rc[1-9][0-9]{0,4})?$"
        for name in ("linux-shell-build.yml", "macos-shell-build.yml"):
            text = (REPO_ROOT / ".github" / "workflows" / name).read_text(encoding="utf-8")
            self.assertIn(expected, text, msg=f"{name} must align Linux/macOS version regex")


if __name__ == "__main__":
    unittest.main()
