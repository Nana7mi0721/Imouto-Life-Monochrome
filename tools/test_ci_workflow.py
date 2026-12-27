#!/usr/bin/env python3
"""Tests for CI workflow download integrity gates (stdlib only)."""

from __future__ import annotations

import hashlib
import os
import re
import shutil
import subprocess
import tempfile
import unittest
import zipfile
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
CI_WORKFLOW_PATH = REPO_ROOT / ".github" / "workflows" / "ci.yml"
EXPECTED_GODOT_WIN64_SHA256 = (
    "731980f9608d61333e5baf54a2ef17210acc7a538446c0cb9969f002aca1e953"
)


def _godot_headless_block(text: str) -> str:
    start = text.index("  godot-headless:\n")
    return text[start:]


def _download_step_block(job_text: str) -> str:
    marker = "      - name: Download Godot Windows editor\n"
    start = job_text.index(marker)
    rest = job_text[start + len(marker) :]
    match = re.search(r"\n      - name: ", rest)
    end = len(rest) if match is None else match.start()
    return job_text[start : start + len(marker) + end]


def _step_run_script(step_block: str) -> str:
    lines = step_block.splitlines()
    run_index = next(
        i for i, line in enumerate(lines) if line.strip() == "run: |"
    )
    body = lines[run_index + 1 :]
    return "\n".join(line[10:] if line.startswith("          ") else line for line in body)


class CiWorkflowGodotHashTests(unittest.TestCase):
    def test_ci_yml_pins_real_sha256_and_verifies_before_extract(self) -> None:
        text = CI_WORKFLOW_PATH.read_text(encoding="utf-8")
        job = _godot_headless_block(text)
        self.assertIn('GODOT_RELEASE: "4.7.2-stable"', job)

        match = re.search(
            r'GODOT_WIN64_SHA256:\s*["\']?([0-9a-fA-F]{64})["\']?', job
        )
        self.assertIsNotNone(match, msg="GODOT_WIN64_SHA256 missing or not 64 hex chars")
        pinned = match.group(1).lower()
        self.assertEqual(pinned, EXPECTED_GODOT_WIN64_SHA256)
        self.assertNotEqual(pinned, "0" * 64)
        self.assertNotRegex(job, r"(?i)TODO|PLACEHOLDER|REPLACE_ME")

        step = _download_step_block(job)
        self.assertIn("Godot_v${GODOT_RELEASE}_win64.exe.zip", step)
        self.assertIn("GODOT_WIN64_SHA256", step)
        self.assertIn("sha256sum -c", step)
        self.assertIn("exit 1", step)
        verify_pos = step.index("sha256sum -c")
        extract_pos = step.index("python -m zipfile -e")
        self.assertLess(verify_pos, extract_pos)

    def test_download_step_script_accepts_valid_and_rejects_tampered_archive(self) -> None:
        bash = shutil.which("bash")
        if bash is None:
            self.skipTest("bash is required to execute workflow shell snippet")

        text = CI_WORKFLOW_PATH.read_text(encoding="utf-8")
        script = _step_run_script(_download_step_block(_godot_headless_block(text)))

        with tempfile.TemporaryDirectory(prefix="ci-godot-hash-test-") as tmp:
            tmp_path = Path(tmp)
            good_zip = tmp_path / "good.zip"
            with zipfile.ZipFile(good_zip, "w") as zf:
                zf.writestr("Godot_v4.7.2-stable_win64.exe", b"MZ-good-editor")

            good_hash = hashlib.sha256(good_zip.read_bytes()).hexdigest()

            bad_zip = tmp_path / "bad.zip"
            bad_zip.write_bytes(good_zip.read_bytes() + b"tampered")

            stub_bin = tmp_path / "bin"
            stub_bin.mkdir()
            fake_curl = stub_bin / "curl"
            fake_curl.write_text(
                "#!/usr/bin/env bash\n"
                "set -euo pipefail\n"
                "out=''\n"
                'while [ "$#" -gt 0 ]; do\n'
                '    case "$1" in\n'
                '        -o) out="$2"; shift 2 ;;\n'
                "        *) shift ;;\n"
                "    esac\n"
                "done\n"
                '[ -n "$out" ] || exit 2\n'
                'cp -- "$FAKE_CURL_SOURCE" "$out"\n',
                encoding="utf-8",
                newline="\n",
            )
            fake_curl.chmod(0o755)

            for label, source, expected_hash, should_pass in (
                ("pinned-hash-valid-archive", good_zip, good_hash, True),
                ("tampered-archive-mismatch", bad_zip, good_hash, False),
                ("wrong-pinned-hash", good_zip, "0" * 64, False),
            ):
                with self.subTest(case=label):
                    work_dir = tmp_path / label
                    runner_temp = work_dir / "runner-temp"
                    work_dir.mkdir()
                    runner_temp.mkdir()
                    env = os.environ.copy()
                    env["PATH"] = str(stub_bin) + os.pathsep + env.get("PATH", "")
                    env["RUNNER_TEMP"] = str(runner_temp)
                    env["GODOT_RELEASE"] = "4.7.2-stable"
                    env["GODOT_WIN64_SHA256"] = expected_hash
                    env["FAKE_CURL_SOURCE"] = str(source)
                    result = subprocess.run(
                        [bash, "-c", script],
                        cwd=str(work_dir),
                        env=env,
                        capture_output=True,
                        text=True,
                        check=False,
                    )
                    extracted = (
                        work_dir
                        / "work"
                        / "out"
                        / "ci-godot"
                        / "Godot_v4.7.2-stable_win64.exe"
                    )
                    if should_pass:
                        self.assertEqual(
                            result.returncode,
                            0,
                            msg=f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}",
                        )
                        self.assertTrue(extracted.is_file())
                    else:
                        self.assertNotEqual(result.returncode, 0)
                        self.assertFalse(extracted.exists())
                        self.assertFalse((runner_temp / "godot-win64.zip").exists())


if __name__ == "__main__":
    unittest.main()
