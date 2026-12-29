"""macOS audit entry, payload privacy and failed-validation boundaries."""

from __future__ import annotations

import contextlib
import io
import os
import plistlib
import shutil
import subprocess
import sys
import tempfile
import types
import unittest
from pathlib import Path
from unittest import mock

TOOLS = Path(__file__).resolve().parent
if str(TOOLS) not in sys.path:
    sys.path.insert(0, str(TOOLS))

import release_audit


class MacosAuditEntryTests(unittest.TestCase):
    def setUp(self) -> None:
        scratch = TOOLS.parent / "work/out"
        scratch.mkdir(parents=True, exist_ok=True)
        temp = tempfile.TemporaryDirectory(prefix="macos-audit-entry-", dir=scratch)
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.app = self.root / "中文 空格.app"
        (self.app / "Contents/Resources").mkdir(parents=True)
        self.plist = self.app / "Contents/Info.plist"
        self.plist.write_bytes(plistlib.dumps({"CFBundleName": "ImoutoLife"}))
        self.validator = mock.Mock(return_value=[])
        self.receipt_validator = mock.Mock(return_value=[])
        module = types.ModuleType("package.macos_bundle")
        module.audit_app = self.validator
        module.audit_receipt = self.receipt_validator
        patcher = mock.patch.dict(sys.modules, {"package.macos_bundle": module})
        patcher.start()
        self.addCleanup(patcher.stop)

    def audit(self, path: Path | None = None) -> tuple[list[str], dict[str, int]]:
        errors: list[str] = []
        stats = {"files": 0, "bytes": 0, "archives": 0, "hashed": 0}
        release_audit._audit_path(path or self.app, "macos-shell", errors, stats)
        return errors, stats

    def test_validated_bundle_is_scanned_without_mounting_or_running_programs(self) -> None:
        readme = self.app / "Contents/Resources/README.txt"
        readme.write_text("Local candidate instructions.\n", encoding="utf-8")
        with mock.patch.object(release_audit.subprocess, "run", side_effect=AssertionError):
            errors, stats = self.audit()
        self.assertEqual(errors, [])
        self.assertEqual(stats["files"], 2)
        self.validator.assert_called_once_with(self.app)

    def test_dmg_requires_separate_mounted_payload_inspection(self) -> None:
        image = self.root / "candidate.dmg"
        image.write_bytes(b"synthetic-dmg")
        errors, stats = self.audit(image)
        self.assertTrue(any(".app directory" in error for error in errors))
        self.assertEqual(stats["files"], 0)
        self.validator.assert_not_called()

    def test_failed_bundle_validation_stops_payload_traversal(self) -> None:
        self.validator.return_value = ["redirected bundle path"]
        with mock.patch.object(Path, "rglob", side_effect=AssertionError):
            errors, stats = self.audit()
        self.assertEqual(errors, ["redirected bundle path"])
        self.assertEqual(stats["bytes"], 0)

    def test_payload_private_paths_are_reported_without_copying_values_to_log(self) -> None:
        private = "E:\\private-player-data\\save"
        (self.app / "Contents/Resources/README.txt").write_text(private, encoding="utf-8")
        errors, _ = self.audit()
        self.assertTrue(any("redacted" in error for error in errors))
        self.assertNotIn("private-player-data", "\n".join(errors))

    def test_binary_property_list_nested_values_receive_privacy_checks(self) -> None:
        self.plist.write_bytes(plistlib.dumps(
            {"Nested": ["/home/" + "private-player" + "/workspace/"]},
            fmt=plistlib.FMT_BINARY,
        ))
        errors, _ = self.audit()
        self.assertTrue(any("Info.plist" in error and "redacted" in error for error in errors))
        self.assertNotIn("private-player", "\n".join(errors))

    def test_signing_material_is_rejected_by_existing_payload_rules(self) -> None:
        (self.app / "Contents/Resources/signing.jks").write_bytes(b"synthetic")
        errors, _ = self.audit()
        self.assertTrue(any("signing keystore" in error for error in errors))

    def test_player_progress_is_rejected_by_existing_payload_rules(self) -> None:
        save = self.app / "Contents/Resources/Data/Save/SaveData01.sav"
        save.parent.mkdir(parents=True)
        save.write_bytes(b"synthetic-progress")
        errors, _ = self.audit()
        self.assertTrue(any("save" in error.casefold() for error in errors))

    def test_cli_preserves_paths_for_bundle_link_validation(self) -> None:
        with mock.patch.object(Path, "resolve", side_effect=AssertionError), contextlib.redirect_stdout(io.StringIO()) as output:
            result = release_audit.main(["--dist", str(self.app), "--platform", "macos-shell"])
        self.assertEqual(result, 0)
        self.assertIn("RELEASE_AUDIT_OK", output.getvalue())
        self.validator.assert_called_once_with(Path(os.path.abspath(self.app)))

    def test_existing_sibling_receipt_is_checked_before_payload_scan(self) -> None:
        (self.root / "package.json").write_text("{}", encoding="utf-8")
        self.receipt_validator.return_value = ["package.json does not match the app and DMG"]
        with mock.patch.object(Path, "rglob", side_effect=AssertionError):
            errors, stats = self.audit()
        self.assertEqual(errors, self.receipt_validator.return_value)
        self.assertEqual(stats["files"], 0)
        self.receipt_validator.assert_called_once_with(self.app, self.root / "package.json")

    def test_sibling_receipt_probe_errors_fail_closed_instead_of_skipping_receipt(self) -> None:
        receipt = self.root / "package.json"
        receipt.write_text("{}", encoding="utf-8")
        original_lstat = Path.lstat
        for fault in (OSError(5, "I/O error", "private-receipt-path"),
                      PermissionError(13, "denied", "private-receipt-path")):
            def probe(path, *args, **kwargs):
                if path == receipt:
                    raise fault
                return original_lstat(path, *args, **kwargs)

            with self.subTest(fault=type(fault).__name__), mock.patch.object(Path, "lstat", probe), \
                    contextlib.redirect_stdout(io.StringIO()) as output:
                result = release_audit.main(["--dist", str(self.app), "--platform", "macos-shell"])
            self.assertEqual(result, 1)
            self.assertIn("RELEASE_AUDIT_FAIL", output.getvalue())
            self.assertIn("redacted", output.getvalue())
            self.assertNotIn("private-receipt-path", output.getvalue())
        self.receipt_validator.assert_not_called()

    def test_raw_parent_traversal_in_app_and_receipt_paths_is_rejected(self) -> None:
        alias = self.root / "alias"
        alias.symlink_to(self.root, target_is_directory=True)
        paths = [self.root / "missing/.." / self.app.name, alias / ".." / self.app.name]
        arguments = [
            ["--dist", str(path), "--platform", "macos-shell"] for path in paths
        ]
        arguments.append([
            "--dist", str(self.app), "--platform", "macos-shell",
            "--macos-receipt", str(self.root / "missing/../package.json"),
        ])
        for args in arguments:
            with self.subTest(args=args), contextlib.redirect_stdout(io.StringIO()) as output:
                result = release_audit.main(args)
            self.assertEqual(result, 1)
            self.assertIn("parent traversal", output.getvalue())
        self.validator.assert_not_called()
        self.receipt_validator.assert_not_called()

    def test_filesystem_errors_are_reported_without_private_paths(self) -> None:
        marker = "private-audit-location"
        for method, error in (
            ("is_dir", PermissionError(13, "denied", marker)),
            ("rglob", OSError(36, "path too long", marker)),
            ("stat", PermissionError(13, "denied", marker)),
            ("cwd", OSError(36, "path too long", marker)),
        ):
            with self.subTest(method=method), mock.patch.object(Path, method, side_effect=error), \
                    contextlib.redirect_stdout(io.StringIO()) as output:
                result = release_audit.main(["--dist", "relative.app", "--platform", "macos-shell"])
            self.assertEqual(result, 1)
            self.assertIn("RELEASE_AUDIT_FAIL", output.getvalue())
            self.assertNotIn(marker, output.getvalue())
            self.assertNotIn("Traceback", output.getvalue())


class MacosAuditBundleIntegrationTests(unittest.TestCase):
    def setUp(self) -> None:
        from package.test_package_shell_macos import MacOSPackageTests

        self.fixture = MacOSPackageTests()
        self.addCleanup(self.fixture.doCleanups)
        self.fixture.setUp()
        shutil.copyfile(TOOLS / "release_audit.py", self.fixture.root / "tools/release_audit.py")
        self.fixture.package()
        self.app = self.fixture.out / "ImoutoLife.app"

    def cli(self, *extra: str, app: Path | None = None) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [sys.executable, "-B", str(self.fixture.root / "tools/release_audit.py"),
             "--dist", str(app or self.app), "--platform", "macos-shell", *extra],
            cwd=TOOLS.parent, capture_output=True, text=True, encoding="utf-8",
            env={**os.environ, "PYTHONUTF8": "1", "PYTHONDONTWRITEBYTECODE": "1"},
            check=False,
        )

    def test_cli_accepts_bundle_from_the_packaging_entry(self) -> None:
        result = self.cli()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("RELEASE_AUDIT_OK", result.stdout)
        self.assertNotIn(str(self.fixture.root), result.stdout + result.stderr)

    def test_cli_rejects_post_package_resource_change(self) -> None:
        asset = self.app / "Contents/Resources/Data/MapData/TitleMap.mps"
        asset.write_bytes(b"changed after packaging")
        result = self.cli()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("resource SHA-256 mismatch", result.stdout)
        self.assertNotIn(str(self.fixture.root), result.stdout + result.stderr)
        self.assertNotIn("Traceback", result.stderr)

    def test_cli_rejects_executable_and_build_number_that_disagree_with_receipt(self) -> None:
        executable = self.app / "Contents/MacOS/ImoutoLife"
        original = executable.read_bytes()
        executable.write_bytes(original[:152] + b"\x00" + original[153:])
        result = self.cli()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("package.json does not match", result.stdout)
        executable.write_bytes(original)
        info_path = self.app / "Contents/Info.plist"
        info = plistlib.loads(info_path.read_bytes())
        info["CFBundleVersion"] = "202"
        info_path.write_bytes(plistlib.dumps(info))
        result = self.cli()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("package.json does not match", result.stdout)

    def test_cli_accepts_structure_only_and_explicit_original_receipt_for_mounted_app(self) -> None:
        mounted = self.fixture.root / "挂载 卷/ImoutoLife.app"
        shutil.copytree(self.app, mounted)
        for extra in ((), ("--macos-receipt", str(self.fixture.out / "package.json"))):
            with self.subTest(extra=extra):
                result = self.cli(*extra, app=mounted)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn("RELEASE_AUDIT_OK", result.stdout)
        result = self.cli("--macos-receipt", str(self.fixture.root / "missing/package.json"), app=mounted)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertNotIn(str(self.fixture.root), result.stdout + result.stderr)


if __name__ == "__main__":
    unittest.main()
