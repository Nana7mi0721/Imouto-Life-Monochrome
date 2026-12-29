"""Tests for desktop artifact specifications and audit argument wiring."""

from __future__ import annotations

import contextlib
import io
from pathlib import Path
import subprocess
import tempfile
import unittest
from types import SimpleNamespace
from unittest import mock
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
if __package__:
    from . import artifact_verify
else:
    import artifact_verify


ROOT = Path(__file__).resolve().parents[2]
SHA = "a" * 40
VERSION = "0.2.0-rc2"


class ArtifactVerifyTests(unittest.TestCase):
    def setUp(self) -> None:
        base = ROOT / "work/out/m16-checks/audit-verify"
        base.mkdir(parents=True, exist_ok=True)
        self.temp = tempfile.TemporaryDirectory(dir=base, prefix="artifact-verify-")
        self.root = Path(self.temp.name) / "repo"
        self.root.mkdir()
        self.addCleanup(self.temp.cleanup)

    def test_archive_specs_accept_explicit_linux_and_macos_identity_kwargs(self) -> None:
        linux_specs = artifact_verify.archive_specs(
            "linux", VERSION, repo_root=self.root, source_sha=SHA,
        )
        paths = {spec.path.relative_to(self.root).as_posix() for spec in linux_specs}
        self.assertEqual(
            paths,
            {
                f"work/out/dist/linux-shell/{SHA}/{VERSION}/ImoutoLife-{VERSION}-shell-linux-x86_64.AppImage",
                f"work/out/dist/linux-shell/{SHA}/{VERSION}/ImoutoLife-{VERSION}-shell-linux-x86_64.tar.gz",
                f"work/out/dist/linux-shell/{SHA}/{VERSION}/package.json",
                f"work/out/dist/linux-shell/{SHA}/{VERSION}/SHA256SUMS.txt",
            },
        )
        mac_specs = artifact_verify.archive_specs(
            "macos", VERSION, repo_root=self.root, macos_sign="ad-hoc", macos_build_number="202",
        )
        mac_paths = {spec.path.relative_to(self.root).as_posix() for spec in mac_specs}
        self.assertIn(f"work/out/dist/macos-shell/{VERSION}/202-ad-hoc/ImoutoLife.app", mac_paths)
        self.assertIn(
            f"work/out/dist/macos-shell/{VERSION}/202-ad-hoc/ImoutoLife-{VERSION}-shell-macos-arm64-ad-hoc.dmg",
            mac_paths,
        )

    def test_linux_audit_args_pin_runtime_binary_data_and_retail_seed(self) -> None:
        data = self.root / "fixture/Data"
        (data / "Save").mkdir(parents=True)
        (data / "Save/System.sav").write_bytes(b"seed")
        for name in ("runtime", "wolf-shell"):
            path = self.root / "fixture" / name
            path.write_bytes(b"input")
        opts = SimpleNamespace(
            version=VERSION,
            source_sha=SHA,
            data_root="fixture/Data",
            linux_runtime_file="fixture/runtime",
            linux_binary="fixture/wolf-shell",
            linux_system_save=None,
        )
        args = artifact_verify.desktop_audit_args("linux", opts, self.root)
        self.assertIn("--runtime-file", args)
        self.assertIn("--linux-binary", args)
        self.assertIn("--system-save", args)
        self.assertIn(str(data / "Save/System.sav"), args)
        self.assertIn("--check-source", args)

        (data / "Save/System.sav").unlink()
        with self.assertRaises(ValueError):
            artifact_verify.desktop_audit_args("linux", opts, self.root)

    def test_linux_input_rejects_parent_traversal_and_control_paths(self) -> None:
        opts = SimpleNamespace(linux_runtime_file="../escape")
        with self.assertRaises(ValueError):
            artifact_verify.linux_input(opts, "runtime_file", self.root)
        opts.linux_runtime_file = "fixture\ninvalid"
        with self.assertRaises(ValueError):
            artifact_verify.linux_input(opts, "runtime_file", self.root)

    def test_checksum_verification_requires_complete_unique_entries(self) -> None:
        payload = self.root / "payload.bin"
        receipt = self.root / "package.json"
        payload.write_bytes(b"payload")
        receipt.write_bytes(b"receipt")
        manifest = self.root / "SHA256SUMS.txt"
        manifest.write_text(
            f"{artifact_verify.hash_file(payload)}  payload.bin\n",
            encoding="utf-8",
        )
        summary = artifact_verify.CheckSummary()
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertFalse(
                artifact_verify.verify_checksums(
                    manifest, summary, repo_root=self.root, required=("payload.bin", "package.json"),
                )
            )
        self.assertGreater(summary.failed, 0)

        manifest.write_text(
            f"{artifact_verify.hash_file(payload)}  payload.bin\n"
            f"{artifact_verify.hash_file(payload)}  payload.bin\n",
            encoding="utf-8",
        )
        summary = artifact_verify.CheckSummary()
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertFalse(artifact_verify.verify_checksums(manifest, summary, repo_root=self.root))

    def test_release_audit_job_forwards_linux_trusted_inputs_and_failures(self) -> None:
        (self.root / "tools").mkdir()
        (self.root / "tools/release_audit.py").write_text("# synthetic\n", encoding="utf-8")
        fixture = self.root / "fixture"
        fixture.mkdir()
        for name in ("runtime", "wolf-shell", "System.sav"):
            (fixture / name).write_bytes(b"input")
        opts = SimpleNamespace(
            version=VERSION,
            source_sha=SHA,
            data_root="fixture",
            linux_runtime_file="fixture/runtime",
            linux_binary="fixture/wolf-shell",
            linux_system_save="fixture/System.sav",
            macos_sign="unsigned",
            macos_build_number="",
            macos_notarize=False,
        )
        completed = subprocess.CompletedProcess([], 0, "RELEASE_AUDIT_OK files=4\n", "")
        with mock.patch.object(artifact_verify.subprocess, "run", return_value=completed) as run:
            with contextlib.redirect_stdout(io.StringIO()):
                result = artifact_verify.run_release_audit_for_profiles(
                    ("linux",), opts, strict=True, repo_root=self.root,
                )
        self.assertEqual(result, 0)
        command = run.call_args.args[0]
        for option in ("--platform", "linux-shell", "--runtime-file", "--linux-binary", "--system-save", "--check-source"):
            self.assertIn(option, command)

        missing = self.root / "missing-tools"
        missing.mkdir()
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(
                artifact_verify.run_release_audit_for_profiles(
                    ("linux",), opts, strict=True, repo_root=missing,
                ),
                1,
            )
