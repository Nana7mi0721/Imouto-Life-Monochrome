"""Synthetic Linux package audit coverage without AppImage or Linux tools."""

from __future__ import annotations

import contextlib
import io
import os
from pathlib import Path
import stat
import tempfile
import unittest
from unittest import mock

TOOLS_DIR = Path(__file__).resolve().parent
REPO_ROOT = TOOLS_DIR.parent
import sys

sys.path.insert(0, str(TOOLS_DIR))

import release_audit  # noqa: E402
from package import linux_bundle as linux  # noqa: E402
from package import test_package_shell_linux as linux_fixture  # noqa: E402

BUILD = linux_fixture.BUILD
IMAGE = linux_fixture.IMAGE
MARKER = linux_fixture.MARKER
SEED = linux_fixture.SEED
VERSION = linux_fixture.VERSION


class _PosixOSProxy:
    name = "posix"

    def __getattr__(self, name: str):
        import os as real_os

        return getattr(real_os, name)


class ReleaseAuditLinuxTests(unittest.TestCase):
    def setUp(self) -> None:
        task_root = REPO_ROOT / "work/out/m16-checks/audit-verify"
        task_root.mkdir(parents=True, exist_ok=True)
        self.fixture = linux_fixture.LinuxTests()
        self.fixture.setUp()
        self.addCleanup(self.fixture.doCleanups)
        safe_entries = [
            "BasicData/CommonEvent.dat",
            "Picture/中文 空格.png",
            "Config/empty-title.dat",
        ]
        self.fixture.manifest.write_bytes(("\n".join(sorted(safe_entries, key=lambda value: value.encode())) + "\n").encode())
        old = self.fixture.data / "Test/empty-title.dat"
        old.unlink()
        old.parent.rmdir()
        for name in ("Config/empty-title.dat",):
            path = self.fixture.data / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(name.encode())
        self.fixture.build()
        self.fixture.package()
        self.seed = self.fixture.root / "trusted-retail/System.sav"
        self.seed.parent.mkdir(parents=True, exist_ok=True)
        self.seed.write_bytes(SEED)

    def audit(self, *extra: object) -> tuple[int, str]:
        args = [
            "--platform", "linux-shell",
            "--dist", str(self.fixture.out),
            "--expected-build-id", BUILD,
            "--expected-version", VERSION,
            "--runtime-file", str(self.fixture.runtime),
            "--linux-binary", str(self.fixture.binary),
            "--data-root", str(self.fixture.data),
            "--system-save", str(self.seed),
            "--check-source",
            *(str(value) for value in extra),
        ]
        output = io.StringIO()
        with contextlib.redirect_stdout(output), contextlib.redirect_stderr(output):
            code = release_audit.main(args)
        return code, output.getvalue()

    def assert_redacted_failure(self, *extra: object) -> None:
        code, output = self.audit(*extra)
        self.assertNotEqual(code, 0, output)
        self.assertNotIn(MARKER, output)
        self.assertNotIn(str(self.fixture.root), output)

    def test_valid_package_pins_all_trusted_inputs_and_full_source_sha(self) -> None:
        code, output = self.audit()
        self.assertEqual(code, 0, output)
        self.assertIn("RELEASE_AUDIT_OK", output)
        self.assertNotIn(str(self.fixture.root), output)

    def test_two_containers_receipt_and_checksum_fail_closed(self) -> None:
        for name in (IMAGE, linux.ARCHIVE if hasattr(linux, "ARCHIVE") else None,
                     "package.json", "SHA256SUMS.txt"):
            if name is None:
                name = next(path.name for path in self.fixture.out.glob("*.tar.gz"))
            path = self.fixture.out / name
            original = path.read_bytes()
            path.write_bytes(original + b"\n" + MARKER.encode())
            try:
                self.assert_redacted_failure()
            finally:
                path.write_bytes(original)

    def test_missing_fake_and_mismatched_trusted_inputs_fail_without_echo(self) -> None:
        missing = self.fixture.root / "missing-input"
        self.assert_redacted_failure("--runtime-file", str(missing))
        self.assert_redacted_failure("--linux-binary", str(missing))
        self.assert_redacted_failure("--data-root", str(missing))
        self.assert_redacted_failure("--system-save", str(missing))

        fake_runtime = self.fixture.root / "fake-runtime"
        fake_runtime.write_bytes(b"fake runtime " + MARKER.encode())
        self.assert_redacted_failure("--runtime-file", str(fake_runtime))

        wrong_seed = self.fixture.root / "wrong-seed/System.sav"
        wrong_seed.parent.mkdir(parents=True, exist_ok=True)
        wrong_seed.write_bytes(b"wrong seed " + MARKER.encode())
        self.assert_redacted_failure("--system-save", str(wrong_seed))

        self.assert_redacted_failure("--expected-version", "0.2.0")
        self.assert_redacted_failure("--expected-build-id", "imouto/" + "a" * 40 + "/" + VERSION + "/")

    def test_directory_boundaries_and_redacted_payload_text(self) -> None:
        self.assert_redacted_failure("--data-root", str(self.fixture.root / ".." / "escape"))
        self.assert_redacted_failure("--runtime-file", str(self.fixture.root / ".." / "escape"))
        self.assert_redacted_failure("--system-save", str(self.fixture.root / ".." / "escape"))

        text_file = self.fixture.data / "Config/empty-title.dat"
        original = text_file.read_bytes()
        text_file.write_bytes(("C:\\Users\\private\\" + MARKER).encode())
        try:
            self.assert_redacted_failure()
        finally:
            text_file.write_bytes(original)

    def test_loose_permissions_are_checked_when_linux_mode_is_active(self) -> None:
        image = self.fixture.out / IMAGE
        original_mode = stat.S_IMODE(image.stat().st_mode)
        if original_mode != 0o755:
            self.skipTest("Windows filesystem does not preserve the Linux executable mode")
        image.chmod(0o644)
        try:
            with mock.patch.object(linux, "os", _PosixOSProxy()):
                self.assert_redacted_failure()
        finally:
            image.chmod(original_mode)
