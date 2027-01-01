#!/usr/bin/env python3
"""Unit tests for the end-to-end Linux Actions -> Docker packager orchestrator."""

from __future__ import annotations

import hashlib
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

PACKAGE_DIR = Path(__file__).resolve().parent
if str(PACKAGE_DIR) not in sys.path:
    sys.path.insert(0, str(PACKAGE_DIR))

import linux_actions  # noqa: E402
import linux_bundle  # noqa: E402


SHA = "a" * 40
VER = "0.2.0"


def _sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


class LinuxActionsTests(unittest.TestCase):
    def test_build_request_validates_matching_run(self) -> None:
        req = linux_actions.LinuxBuildRequest(
            ref="master", request_id="linux-test-1", version=VER, git_sha=SHA
        )
        run = {
            "id": 99,
            "path": ".github/workflows/linux-shell-build.yml",
            "event": "workflow_dispatch",
            "display_title": f"linux-shell-build linux-test-1 {VER}",
            "head_branch": "master",
            "head_sha": SHA,
        }
        req.validate_run(run, 99)

        for field, bad_value in (
            ("head_sha", "b" * 40),
            ("head_branch", "other"),
            ("display_title", "linux-shell-build wrong 0.2.0"),
            ("path", ".github/workflows/other.yml"),
            ("event", "push"),
        ):
            bad = dict(run, **{field: bad_value})
            with self.assertRaises(linux_actions.LinuxActionsError, msg=field):
                req.validate_run(bad, 99)

    def test_verify_extracted_binary_accepts_valid_and_rejects_tampering(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            exe = b"fake-elf-binary"
            record = {
                "schema": "imouto-linux-build-v1",
                "target": linux_bundle.TARGET,
                "git_sha": SHA,
                "version": VER,
                "build_id": f"imouto/{SHA}/{VER}/",
                "executable_sha256": _sha256(exe),
                "build_host_glibc": "2.35",
                "glibc_required": "2.35",
            }
            meta = (json.dumps(record) + "\n").encode("utf-8")
            (root / "wolf-shell").write_bytes(exe)
            (root / "build.json").write_bytes(meta)
            (root / "SHA256SUMS.txt").write_text(
                f"{_sha256(exe)}  wolf-shell\n{_sha256(meta)}  build.json\n",
                encoding="utf-8",
            )
            verified = linux_actions.verify_extracted_binary(root, SHA, VER)
            self.assertEqual(verified["git_sha"], SHA)

            # Wrong version rejected.
            with self.assertRaises(linux_actions.LinuxActionsError):
                linux_actions.verify_extracted_binary(root, SHA, "0.2.1")

            # Tampered binary rejected via SHA256SUMS.txt.
            (root / "wolf-shell").write_bytes(b"tampered")
            with self.assertRaises(linux_actions.LinuxActionsError):
                linux_actions.verify_extracted_binary(root, SHA, VER)

    def test_verify_final_dist_checks_all_four_files(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            stem = f"ImoutoLife-{VER}-shell-linux-x86_64"
            files = {
                f"{stem}.AppImage": b"appimage-bytes",
                f"{stem}.tar.gz": b"tarball-bytes",
                "package.json": b'{"ok":true}\n',
            }
            sums = []
            for name, data in files.items():
                (root / name).write_bytes(data)
                sums.append(f"{_sha256(data)}  {name}\n")
            (root / "SHA256SUMS.txt").write_text("".join(sums), encoding="utf-8")
            linux_actions.verify_final_dist(root, VER)

            (root / f"{stem}.AppImage").write_bytes(b"corrupt")
            with self.assertRaises(linux_actions.LinuxActionsError):
                linux_actions.verify_final_dist(root, VER)

    def test_find_reusable_run_matches_sha_and_unexpired_artifact(self) -> None:
        client = mock.Mock()
        good_run = {
            "id": 202,
            "head_sha": SHA,
            "status": "completed",
            "conclusion": "success",
        }
        old_run = {
            "id": 101,
            "head_sha": "c" * 40,
            "status": "completed",
            "conclusion": "success",
        }
        artifact_name = linux_actions.binary_artifact_name(VER)
        with (
            mock.patch.object(
                linux_actions.ios_actions, "_workflow_runs", return_value=[old_run, good_run]
            ),
            mock.patch.object(
                linux_actions,
                "find_artifact",
                side_effect=lambda _c, _r, rid, nm: {"id": 5, "name": nm} if rid == 202 and nm == artifact_name else None,
            ),
        ):
            found = linux_actions.find_reusable_run(client, "owner/repo", SHA, VER)
        self.assertEqual(found, good_run)

    def test_dry_run_skips_github_and_docker(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            data = Path(tmp) / "Data"
            (data / "BasicData").mkdir(parents=True)
            (data / "BasicData" / "CommonEvent.dat").write_bytes(b"event")
            with (
                mock.patch.object(linux_actions, "check_data_root"),
                mock.patch.object(linux_actions, "head_sha", return_value=SHA),
                mock.patch.object(linux_actions.ios_actions, "parse_repo_slug", return_value="owner/repo"),
                mock.patch.object(linux_actions, "ensure_docker_daemon") as docker_mock,
                mock.patch.object(linux_actions, "fetch_binary_from_actions") as fetch_mock,
            ):
                rc = linux_actions.main([
                    "--dry-run", "--version", VER, "--reuse-latest", "--data-root", str(data),
                ])
        self.assertEqual(rc, 0)
        docker_mock.assert_not_called()
        fetch_mock.assert_not_called()

    def test_end_to_end_orchestration_sequence(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bin_dir = root / "bin"
            out_root = root / "out"
            data_root = root / "Data"
            bin_dir.mkdir()
            data_root.mkdir()
            calls: list[str] = []

            def fake_fetch(**kwargs):
                calls.append("fetch")
                return kwargs["bin_dir"]

            def fake_verify_bin(_b, _s, _v):
                calls.append("verify_bin")
                return {}

            def fake_ensure_image(image, **_kwargs):
                calls.append(f"image:{image}")

            def fake_run_container(image, **_kwargs):
                calls.append(f"container:{image}")

            def fake_verify_dist(_d, _v):
                calls.append("verify_dist")

            with (
                mock.patch.object(linux_actions, "head_sha", return_value=SHA),
                mock.patch.object(linux_actions, "check_clean_inputs", side_effect=lambda: calls.append("clean")),
                mock.patch.object(linux_actions, "check_data_root", side_effect=lambda _d: calls.append("data")),
                mock.patch.object(linux_actions, "ensure_docker_daemon", return_value="27.0.0"),
                mock.patch.object(linux_actions.ios_actions, "parse_repo_slug", return_value="owner/repo"),
                mock.patch.object(linux_actions, "fetch_binary_from_actions", side_effect=fake_fetch),
                mock.patch.object(linux_actions, "verify_extracted_binary", side_effect=fake_verify_bin),
                mock.patch.object(linux_actions, "ensure_packager_image", side_effect=fake_ensure_image),
                mock.patch.object(linux_actions, "run_packager_container", side_effect=fake_run_container),
                mock.patch.object(linux_actions, "verify_final_dist", side_effect=fake_verify_dist),
            ):
                rc = linux_actions.main([
                    "--version", VER,
                    "--data-root", str(data_root),
                    "--out-root", str(out_root),
                ])

            self.assertEqual(rc, 0)
            self.assertEqual(
                calls,
                [
                    "clean",
                    "data",
                    "fetch",
                    "verify_bin",
                    "image:imouto-linux-packager",
                    "container:imouto-linux-packager",
                    "verify_dist",
                ],
            )


if __name__ == "__main__":
    unittest.main()
