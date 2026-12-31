#!/usr/bin/env python3
"""Automated tests for tools/package-shell.sh."""

from __future__ import annotations

import hashlib
import io
import json
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path

from PIL import Image

PACKAGE_DIR = Path(__file__).resolve().parent
REPO_ROOT = PACKAGE_DIR.parents[1]
SCRIPT_PATH = REPO_ROOT / "tools" / "package-shell.sh"
MANIFEST_PATH = PACKAGE_DIR / "release-data.manifest"

sys.path.insert(0, str(PACKAGE_DIR))
import build_manifest  # noqa: E402
import release_data  # noqa: E402


def _tiny_image_bytes(fmt: str) -> bytes:
    buf = io.BytesIO()
    mode = "RGBA" if fmt == "PNG" else "RGB"
    color = (12, 34, 56, 255) if fmt == "PNG" else (12, 34, 56)
    Image.new(mode, (1, 1), color).save(buf, format=fmt)
    return buf.getvalue()


TEST_SYSTEM = b"CLEAN-RETAIL-SYSTEM-SAVE-TEMPLATE"
TINY_PNG_BYTES = _tiny_image_bytes("PNG")
TINY_JPEG_BYTES = _tiny_image_bytes("JPEG")


def _make_pe_amd64(payload: bytes = b"mock-wolf-shell-binary-payload") -> bytes:
    pe_offset = 0x80
    header = bytearray(pe_offset + 24)
    header[0:2] = b"MZ"
    struct.pack_into("<I", header, 0x3C, pe_offset)
    header[pe_offset : pe_offset + 4] = b"PE\x00\x00"
    struct.pack_into("<H", header, pe_offset + 4, 0x8664)
    return bytes(header) + payload


def _require_bash() -> str:
    bash = shutil.which("bash")
    if bash is None:
        raise unittest.SkipTest("bash is required to test tools/package-shell.sh")
    return bash


class PackageShellTests(unittest.TestCase):
    def setUp(self) -> None:
        scratch_root = REPO_ROOT / "work" / "out"
        scratch_root.mkdir(parents=True, exist_ok=True)
        self._temporary = tempfile.TemporaryDirectory(
            prefix="test-package-shell-", dir=scratch_root
        )
        # Keep template lookup, generated installers and delta output inside this fixture.
        self.repo = Path(self._temporary.name)
        self.root = self.repo / "work/out"
        self.root.mkdir(parents=True)
        package = self.repo / "tools/package"
        package.mkdir(parents=True)
        self.script = Path(shutil.copy(SCRIPT_PATH, package.parent))
        self.manifest = Path(shutil.copy(MANIFEST_PATH, package))
        for name in ("Cargo.toml", "README.md", "PLAYER_GUIDE.md", "LICENSE", "tools/release_audit.py"):
            if (REPO_ROOT / name).is_file():
                shutil.copy(REPO_ROOT / name, self.repo / name)
        shutil.copy(PACKAGE_DIR / "icon_windows.ico", package)
        for helper in PACKAGE_DIR.glob("*.py"):
            if not helper.name.startswith("test_"):
                shutil.copy(helper, package)
        manifest = package / "build_manifest.py"
        source = manifest.read_text(encoding="utf-8")
        self.assertEqual(source.count(build_manifest.RETAIL_SYSTEM), 1)
        manifest.write_text(
            source.replace(build_manifest.RETAIL_SYSTEM, hashlib.sha256(TEST_SYSTEM).hexdigest()),
            encoding="utf-8",
            newline="",
        )

    def tearDown(self) -> None:
        self._temporary.cleanup()

    def _create_mock_media_pak_data(self) -> tuple[Path, Path, Path]:
        mock_exe = self.root / "mock-wolf-shell.exe"
        mock_exe.write_bytes(_make_pe_amd64())

        mock_data = self.root / "mock_data"
        entries = release_data.read_manifest(MANIFEST_PATH)
        non_media = release_data.filter_entries(
            entries, list(release_data.MEDIA_PREFIXES)
        )
        for rel in non_media:
            target = mock_data.joinpath(*Path(rel).parts)
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(f"mock:{rel}".encode("utf-8"))

        (mock_data / "media.pak").write_bytes(b"WOLFPAK-mock-media-archive")
        save_dir = mock_data / "Save"
        save_dir.mkdir(parents=True, exist_ok=True)
        (save_dir / "System.sav").write_bytes(b"DIRTY-LOCAL-SYSTEM-SAVE")
        (save_dir / "SaveData01.sav").write_bytes(b"DIRTY-PLAYER-SAVE-SLOT-01")

        clean_sys = self.root / "clean_saves" / "System.sav"
        clean_sys.parent.mkdir(parents=True, exist_ok=True)
        clean_sys.write_bytes(TEST_SYSTEM)
        return mock_exe, mock_data, clean_sys

    def _create_mock_unpacked_data(self) -> tuple[Path, Path, Path]:
        mock_exe = self.root / "mock-wolf-shell-unpacked.exe"
        mock_exe.write_bytes(_make_pe_amd64())

        mock_data = self.root / "mock_unpacked_data"
        for rel in release_data.read_manifest(MANIFEST_PATH):
            target = mock_data.joinpath(*Path(rel).parts)
            target.parent.mkdir(parents=True, exist_ok=True)
            suffix = target.suffix.lower()
            if suffix == ".png":
                target.write_bytes(TINY_PNG_BYTES)
            elif suffix in (".jpg", ".jpeg"):
                target.write_bytes(TINY_JPEG_BYTES)
            else:
                target.write_bytes(f"mock:{rel}".encode("utf-8"))

        save_dir = mock_data / "Save"
        save_dir.mkdir(parents=True, exist_ok=True)
        (save_dir / "System.sav").write_bytes(b"DIRTY-LOCAL-SYSTEM-SAVE")
        (save_dir / "SaveData01.sav").write_bytes(b"DIRTY-PLAYER-SAVE-SLOT-01")

        clean_sys = self.root / "clean_saves_unpacked" / "System.sav"
        clean_sys.parent.mkdir(parents=True, exist_ok=True)
        clean_sys.write_bytes(TEST_SYSTEM)
        return mock_exe, mock_data, clean_sys

    def _create_stub_media_pack(self, record_path: Path | None = None) -> Path:
        stub = self.root / "stub-media-pack.sh"
        record_block = ""
        if record_path is not None:
            record_block = (
                f"printf '%s\\n' \"$ROOT\" > \"{record_path.as_posix()}\"\n"
            )
        stub.write_text(
            "#!/usr/bin/env bash\n"
            "set -euo pipefail\n"
            "OUT=''\n"
            "ROOT=''\n"
            "PREFIXES=()\n"
            "while [ \"$#\" -gt 0 ]; do\n"
            "  case \"$1\" in\n"
            "    --root) ROOT=\"$2\"; shift 2 ;;\n"
            "    --output) OUT=\"$2\"; shift 2 ;;\n"
            "    --include-prefix) PREFIXES+=(\"$2\"); shift 2 ;;\n"
            "    --manifest|--compression|--zstd-level) shift 2 ;;\n"
            "    *) echo \"unexpected arg: $1\" >&2; exit 2 ;;\n"
            "  esac\n"
            "done\n"
            "[ -n \"$OUT\" ] || { echo 'missing --output' >&2; exit 2; }\n"
            + record_block
            + "printf 'WOLFPAK-stub:%s\\n' \"${PREFIXES[*]}\" > \"$OUT\"\n",
            encoding="utf-8",
            newline="\n",
        )
        stub.chmod(0o755)
        return stub

    def _create_stub_media_raw(self, path: Path | None = None) -> Path:
        stub = path or (self.root / "stub-media-raw.sh")
        stub.parent.mkdir(parents=True, exist_ok=True)
        stub.write_text(
            "#!/usr/bin/env bash\n"
            "set -euo pipefail\n"
            "exit 0\n",
            encoding="utf-8",
            newline="\n",
        )
        stub.chmod(0o755)
        return stub

    def _create_stub_delta_media(self, record_path: Path) -> Path:
        stub = self.root / "stub_delta_media.py"
        stub.write_text(
            "#!/usr/bin/env python3\n"
            "import argparse\n"
            "import json\n"
            "import sys\n"
            "from pathlib import Path\n"
            "\n"
            "parser = argparse.ArgumentParser()\n"
            "parser.add_argument('--root', required=True)\n"
            "parser.add_argument('--manifest', required=True)\n"
            "parser.add_argument('--dest', required=True)\n"
            "parser.add_argument('--report-json')\n"
            "parser.add_argument('--raw-decoder')\n"
            "parser.add_argument('--include-prefix', action='append', default=[])\n"
            "parser.add_argument('--verify-only', action='store_true')\n"
            "parser.add_argument('--dry-run', action='store_true')\n"
            "args = parser.parse_args()\n"
            "record = {\n"
            "    'root': str(Path(args.root).resolve()),\n"
            "    'manifest': str(Path(args.manifest).resolve()),\n"
            "    'dest': str(Path(args.dest).resolve()),\n"
            "    'report_json': str(Path(args.report_json).resolve()) if args.report_json else None,\n"
            "    'raw_decoder': str(Path(args.raw_decoder).resolve()) if args.raw_decoder else None,\n"
            "    'include_prefix': args.include_prefix,\n"
            "    'verify_only': args.verify_only,\n"
            "    'dry_run': args.dry_run,\n"
            "}\n"
            f"Path({str(record_path)!r}).write_text(json.dumps(record), encoding='utf-8')\n"
            "dest = Path(args.dest)\n"
            "if args.verify_only:\n"
            "    if not dest.is_dir():\n"
            "        raise SystemExit(f'error: missing delta dest: {dest}')\n"
            "else:\n"
            "    dest.mkdir(parents=True, exist_ok=True)\n"
            "    (dest / '.delta_stub_marker').write_text('ok', encoding='utf-8')\n"
            "    if args.report_json:\n"
            "        rp = Path(args.report_json)\n"
            "        rp.parent.mkdir(parents=True, exist_ok=True)\n"
            "        rp.write_text(json.dumps({'schema': 'stub'}), encoding='utf-8')\n",
            encoding="utf-8",
            newline="\n",
        )
        return stub

    def test_help_exits_zero(self) -> None:
        bash = _require_bash()
        result = subprocess.run(
            [bash, str(self.script), "--help"],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(result.returncode, 0, msg=result.stderr)
        for flag in (
            "--version",
            "--data-root",
            "--out-dir",
            "--system-save",
            "--exe",
            "--pack-media",
            "--delta-src",
            "--media-raw",
            "--no-delta",
            "--media-pack",
            "--nsis",
            "--force",
            "--skip-build",
            "--dry-run",
        ):
            self.assertIn(flag, result.stdout)

    def test_cargo_build_requires_win32_resource_embedding(self) -> None:
        script_text = SCRIPT_PATH.read_text(encoding="utf-8")
        self.assertIn(
            'WOLF_REQUIRE_WIN32_RES=1 IMOUTO_PE_VERSION="$VERSION" cargo "${CARGO_BUILD_ARGS[@]}"',
            script_text,
        )
        self.assertNotIn(
            '\n    IMOUTO_PE_VERSION="$VERSION" cargo "${CARGO_BUILD_ARGS[@]}"',
            script_text,
        )
        self.assertIn(
            "would run: WOLF_REQUIRE_WIN32_RES=1 IMOUTO_PE_VERSION=$VERSION cargo",
            script_text,
        )

    def test_dry_run_and_nsis_dry_run_succeed(self) -> None:
        bash = _require_bash()
        _, dry_data, dry_sys = self._create_mock_unpacked_data()
        extra_args = ["--data-root", str(dry_data), "--system-save", str(dry_sys)]

        portable = subprocess.run(
            [bash, str(self.script), "--dry-run", *extra_args],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(portable.returncode, 0, msg=portable.stderr)
        self.assertIn("[dry-run]", portable.stdout)
        self.assertIn("-shell-windows-amd64.zip", portable.stdout)
        if sys.platform in ("win32", "cygwin", "msys"):
            self.assertIn(
                "cargo build --profile release-dist -p wolf-shell --bin wolf-shell --features windows-subsystem",
                portable.stdout,
            )
        else:
            self.assertNotIn("--features windows-subsystem", portable.stdout)

        nsis = subprocess.run(
            [bash, str(self.script), "--nsis", "--dry-run", *extra_args],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(nsis.returncode, 0, msg=nsis.stderr)
        self.assertIn("[dry-run]", nsis.stdout)
        self.assertIn("-shell-windows-amd64-setup.exe", nsis.stdout)
        self.assertIn("NSIS", nsis.stdout)

    def test_dirty_system_save_fails_before_staging_for_all_sources(self) -> None:
        exe, data, _ = self._create_mock_media_pak_data()
        dirty = data / "Save/System.sav"
        default = self.repo / "work/out/retail_saves/System.sav"
        out = self.root / "dist"
        for source in ("fallback", "explicit", "default"):
            with self.subTest(source=source):
                if source == "default":
                    default.parent.mkdir(parents=True)
                    shutil.copy(dirty, default)
                args = ["--system-save", str(dirty)] if source == "explicit" else []
                result = subprocess.run(
                    [_require_bash(), self.script, "--version", "9.9.9", "--exe", exe,
                     "--data-root", data, "--out-dir", out, *args],
                    cwd=self.repo,
                    env=dict(os.environ, RETAIL_SYSTEM=hashlib.sha256(dirty.read_bytes()).hexdigest()),
                    capture_output=True, text=True,
                )
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn("System.sav", result.stderr)
                self.assertIn("SHA-256", result.stderr)
                self.assertFalse(out.exists())

    def test_staged_system_save_is_rechecked_before_zip(self) -> None:
        exe, data, clean = self._create_mock_media_pak_data()
        out = self.root / "dist"
        helper = self.repo / "tools/package/release_data.py"
        with helper.open("a", encoding="utf-8", newline="") as stream:
            stream.write(
                '\nif __name__ == "__main__" and "--dest" in sys.argv:\n'
                '    dest = Path(sys.argv[sys.argv.index("--dest") + 1])\n'
                '    (dest / "Save/System.sav").write_bytes(b"changed after preflight")\n'
            )
        result = subprocess.run(
            [_require_bash(), self.script, "--version", "9.9.9", "--exe", exe,
             "--data-root", data, "--system-save", clean, "--out-dir", out],
            cwd=self.repo,
            capture_output=True, text=True,
        )
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("SHA-256", result.stderr)
        self.assertFalse(list(out.glob("*.zip")))
        self.assertFalse((out / "SHA256SUMS.txt").exists())

    def test_mock_end_to_end_portable_zip_and_sha256(self) -> None:
        bash = _require_bash()
        mock_exe, mock_data, clean_sys = self._create_mock_media_pak_data()
        out_dir = self.root / "dist"
        version = "9.9.9-test"
        package_name = f"ImoutoLife-{version}-shell-windows-amd64"

        result = subprocess.run(
            [
                bash,
                str(self.script),
                "--version",
                version,
                "--skip-build",
                "--exe",
                str(mock_exe),
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
                "--out-dir",
                str(out_dir),
            ],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(
            result.returncode,
            0,
            msg=f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}",
        )

        zip_path = out_dir / f"{package_name}.zip"
        self.assertTrue(zip_path.is_file(), msg=f"missing zip: {zip_path}")

        with zipfile.ZipFile(zip_path, "r") as zf:
            self.assertIsNone(zf.testzip())
            names = set(zf.namelist())
            exe_entry = f"{package_name}/Imouto Life.exe"
            sys_entry = f"{package_name}/Data/Save/System.sav"
            pak_entry = f"{package_name}/Data/media.pak"
            game_entry = f"{package_name}/Data/BasicData/Game.dat"

            self.assertIn(exe_entry, names)
            self.assertIn(sys_entry, names)
            self.assertIn(pak_entry, names)
            self.assertIn(game_entry, names)

            self.assertEqual(zf.read(exe_entry), mock_exe.read_bytes())
            self.assertEqual(zf.read(sys_entry), clean_sys.read_bytes())
            self.assertEqual(zf.read(pak_entry), (mock_data / "media.pak").read_bytes())
            self.assertEqual(zf.getinfo(pak_entry).compress_type, zipfile.ZIP_STORED)
            self.assertEqual(zf.getinfo(game_entry).compress_type, zipfile.ZIP_DEFLATED)

            for name in names:
                lowered = name.lower()
                self.assertNotIn("savedata01.sav", lowered)
                self.assertNotIn("wolf-launcher", lowered)

        sums_path = out_dir / "SHA256SUMS.txt"
        self.assertTrue(sums_path.is_file(), msg="missing SHA256SUMS.txt")
        raw_sums = sums_path.read_bytes()
        self.assertNotIn(b"\r", raw_sums, msg="SHA256SUMS.txt must use LF endings")
        self.assertTrue(raw_sums.endswith(b"\n"))

        expected_hash = hashlib.sha256(zip_path.read_bytes()).hexdigest()
        expected_line = f"{expected_hash}  {zip_path.name}\n"
        self.assertEqual(raw_sums.decode("utf-8"), expected_line)

    def test_portable_zip_rejects_package_id_for_another_version(self) -> None:
        mock_exe, mock_data, clean_sys = self._create_mock_media_pak_data()
        identity = build_manifest.Identity("0.1.5", "a" * 40, {"windows": 201})
        out_dir = self.root / "dist"
        result = subprocess.run(
            [
                _require_bash(), str(self.script), "--version", "0.2.0",
                "--skip-build", "--exe", str(mock_exe), "--data-root", str(mock_data),
                "--system-save", str(clean_sys), "--out-dir", str(out_dir),
            ],
            cwd=REPO_ROOT,
            env=dict(os.environ, IMOUTO_PACKAGE_ID=identity.package_id("windows")),
            capture_output=True,
            check=False,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(b"invalid IMOUTO_PACKAGE_ID", result.stderr)
        self.assertFalse(out_dir.exists())

    def test_nsis_fails_clearly_when_makensis_missing(self) -> None:
        bash = _require_bash()
        mock_exe, mock_data, clean_sys = self._create_mock_media_pak_data()
        out_dir = self.root / "dist-missing-nsis"
        missing_makensis = self.root / "no-such-makensis.exe"

        result = subprocess.run(
            [
                bash,
                str(self.script),
                "--version",
                "9.9.9-test",
                "--skip-build",
                "--exe",
                str(mock_exe),
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
                "--out-dir",
                str(out_dir),
                "--nsis",
                "--makensis",
                str(missing_makensis),
            ],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("makensis", result.stderr.lower())

    def test_mock_end_to_end_nsis_installer_and_sha256(self) -> None:
        bash = _require_bash()
        bundled = sorted(
            (REPO_ROOT / "work" / "out" / "tools").glob("nsis-*/nsis-*/makensis.exe")
        )
        makensis = (
            str(bundled[-1])
            if bundled
            else (shutil.which("makensis.exe") or shutil.which("makensis"))
        )
        if makensis is None:
            self.skipTest("makensis is not installed on this host")

        mock_exe, mock_data, clean_sys = self._create_mock_media_pak_data()
        out_dir = self.root / "dist-nsis"
        version = "9.9.9-nsis"
        identity = build_manifest.Identity(version, "b" * 40, {"windows": 201})
        package_id = identity.package_id("windows")
        package_name = f"ImoutoLife-{version}-shell-windows-amd64"
        nsi_artifact = (
            self.repo / "work" / "out" / "nsis" / f"ImoutoLife-{version}-shell.nsi"
        )
        try:
            result = subprocess.run(
                [
                    bash,
                    str(self.script),
                    "--version",
                    version,
                    "--skip-build",
                    "--exe",
                    str(mock_exe),
                    "--data-root",
                    str(mock_data),
                    "--system-save",
                    str(clean_sys),
                    "--out-dir",
                    str(out_dir),
                    "--nsis",
                    "--makensis",
                    makensis,
                ],
                cwd=REPO_ROOT,
                env=dict(os.environ, IMOUTO_PACKAGE_ID=package_id),
                capture_output=True,
                text=True,
                check=False,
            )
        finally:
            if nsi_artifact.exists():
                nsi_artifact.unlink()

        self.assertEqual(
            result.returncode,
            0,
            msg=f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}",
        )
        zip_path = out_dir / f"{package_name}.zip"
        setup_path = out_dir / f"{package_name}-setup.exe"
        self.assertTrue(zip_path.is_file(), msg=f"missing zip: {zip_path}")
        self.assertTrue(setup_path.is_file(), msg=f"missing setup: {setup_path}")
        self.assertGreater(setup_path.stat().st_size, 0)
        self.assertEqual(setup_path.read_bytes()[:2], b"MZ")

        sums_path = out_dir / "SHA256SUMS.txt"
        raw_sums = sums_path.read_bytes()
        self.assertNotIn(b"\r", raw_sums)
        zip_hash = hashlib.sha256(zip_path.read_bytes()).hexdigest()
        setup_hash = hashlib.sha256(setup_path.read_bytes()).hexdigest()
        with zipfile.ZipFile(zip_path) as archive:
            self.assertEqual(archive.comment, package_id.encode("ascii"))
            self.assertNotIn(f"{package_name}/.imouto-installed", archive.namelist())
        _, version_block = build_manifest._pe_version(
            setup_path.read_bytes(), version, installer=True
        )
        self.assertIn(f"{package_id} {zip_hash}\0".encode("utf-16le"), version_block)
        expected = (
            f"{zip_hash}  {zip_path.name}\n"
            f"{setup_hash}  {setup_path.name}\n"
        )
        self.assertEqual(raw_sums.decode("utf-8"), expected)

    def test_pack_media_dry_run_does_not_write_files(self) -> None:
        bash = _require_bash()
        mock_exe, mock_data, clean_sys = self._create_mock_unpacked_data()
        out_dir = self.root / "dist-pack-dry"
        version = "9.9.9-packdry"
        delta_dir = self.repo / "work" / "out" / "delta" / f"shell-{version}"

        result = subprocess.run(
            [
                bash,
                str(self.script),
                "--version",
                version,
                "--dry-run",
                "--pack-media",
                "--exe",
                str(mock_exe),
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
                "--out-dir",
                str(out_dir),
            ],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(
            result.returncode,
            0,
            msg=f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}",
        )
        self.assertIn("[dry-run]", result.stdout)
        self.assertIn("pack-media", result.stdout)
        self.assertIn("delta-media : enabled", result.stdout)
        self.assertIn("delta_media.py", result.stdout)
        self.assertIn(f"work/out/delta/shell-{version}/media-src", result.stdout)
        self.assertIn(f"work/out/delta/shell-{version}/delta-report.json", result.stdout)
        self.assertIn("media-raw", result.stdout)
        self.assertIn("temporary media.pak", result.stdout)
        self.assertFalse(out_dir.exists(), msg="dry-run must not create out_dir")
        self.assertFalse(delta_dir.exists(), msg="dry-run must not create delta dir")
        self.assertFalse(
            (mock_data / "media.pak").exists(),
            msg="dry-run must not create media.pak in data_root",
        )

        # --no-delta dry-run
        no_delta_res = subprocess.run(
            [
                bash,
                str(self.script),
                "--version",
                version,
                "--dry-run",
                "--pack-media",
                "--no-delta",
                "--exe",
                str(mock_exe),
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
                "--out-dir",
                str(out_dir),
            ],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(
            no_delta_res.returncode,
            0,
            msg=f"stdout:\n{no_delta_res.stdout}\nstderr:\n{no_delta_res.stderr}",
        )
        self.assertIn("disabled (--no-delta)", no_delta_res.stdout)
        self.assertNotIn("delta_media.py", no_delta_res.stdout)

        # --delta-src dry-run
        reuse_dir = self.root / "dry_reuse" / "media-src"
        reuse_dir.mkdir(parents=True, exist_ok=True)
        delta_src_res = subprocess.run(
            [
                bash,
                str(self.script),
                "--version",
                version,
                "--dry-run",
                "--pack-media",
                "--delta-src",
                str(reuse_dir),
                "--exe",
                str(mock_exe),
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
                "--out-dir",
                str(out_dir),
            ],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(
            delta_src_res.returncode,
            0,
            msg=f"stdout:\n{delta_src_res.stdout}\nstderr:\n{delta_src_res.stderr}",
        )
        self.assertIn("verify-only", delta_src_res.stdout)
        self.assertIn("--verify-only", delta_src_res.stdout)

    def test_pack_media_end_to_end_packs_temporary_media_pak_and_excludes_loose_media(
        self,
    ) -> None:
        bash = _require_bash()
        mock_exe, mock_data, clean_sys = self._create_mock_unpacked_data()
        media_pack_root_log = self.root / "media-pack-root.txt"
        stub_media_pack = self._create_stub_media_pack(record_path=media_pack_root_log)
        out_dir = self.root / "dist-pack-media"
        version = "9.9.9-pack"
        package_name = f"ImoutoLife-{version}-shell-windows-amd64"

        failing_delta = self.root / "fail_delta_media.py"
        failing_delta.write_text(
            "raise SystemExit('delta_media.py must not run with --no-delta')\n",
            encoding="utf-8",
        )
        env = os.environ.copy()
        env["DELTA_MEDIA_TOOL"] = str(failing_delta)

        before_tmp = set((self.repo / "work" / "out").glob("package-shell-media.*"))
        result = subprocess.run(
            [
                bash,
                str(self.script),
                "--version",
                version,
                "--skip-build",
                "--exe",
                str(mock_exe),
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
                "--out-dir",
                str(out_dir),
                "--pack-media",
                "--no-delta",
                "--media-pack",
                str(stub_media_pack),
            ],
            cwd=REPO_ROOT,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(
            result.returncode,
            0,
            msg=f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}",
        )
        recorded_root = Path(media_pack_root_log.read_text(encoding="utf-8").strip()).resolve()
        self.assertEqual(recorded_root, mock_data.resolve())

        # Source data_root must stay untouched and temporary media dir must be cleaned up.
        self.assertFalse((mock_data / "media.pak").exists())
        after_tmp = set((self.repo / "work" / "out").glob("package-shell-media.*"))
        self.assertEqual(
            after_tmp - before_tmp,
            set(),
            msg=f"temporary media-pack dir leaked: {after_tmp - before_tmp}",
        )

        zip_path = out_dir / f"{package_name}.zip"
        self.assertTrue(zip_path.is_file(), msg=f"missing zip: {zip_path}")
        with zipfile.ZipFile(zip_path, "r") as zf:
            self.assertIsNone(zf.testzip())
            names = set(zf.namelist())
            pak_entry = f"{package_name}/Data/media.pak"
            self.assertIn(pak_entry, names)
            self.assertEqual(zf.getinfo(pak_entry).compress_type, zipfile.ZIP_STORED)
            pak_bytes = zf.read(pak_entry)
            self.assertTrue(pak_bytes.startswith(b"WOLFPAK-stub:"))
            self.assertIn(b"Picture", pak_bytes)
            self.assertIn(f"{package_name}/Data/BasicData/Game.dat", names)
            self.assertIn(f"{package_name}/Data/Save/System.sav", names)
            self.assertEqual(
                zf.read(f"{package_name}/Data/Save/System.sav"),
                clean_sys.read_bytes(),
            )

            for prefix in release_data.MEDIA_PREFIXES:
                loose_prefix = f"{package_name}/Data/{prefix}/"
                loose = [n for n in names if n.startswith(loose_prefix)]
                self.assertEqual(
                    loose,
                    [],
                    msg=f"loose media files under {prefix}/ must be excluded when --pack-media is used",
                )

    def test_nsis_script_has_shell_metadata_and_uninstalls_packaged_docs(self) -> None:
        bash = _require_bash()
        mock_exe, mock_data, clean_sys = self._create_mock_media_pak_data()
        out_dir = self.root / "dist-nsis-stub"
        version = "9.9.9-nsistest"
        package_name = f"ImoutoLife-{version}-shell-windows-amd64"
        nsi_artifact = (
            self.repo / "work" / "out" / "nsis" / f"ImoutoLife-{version}-shell.nsi"
        )
        captured_nsi = self.root / "captured.nsi"
        setup_path = out_dir / f"{package_name}-setup.exe"

        stub_makensis = self.root / "stub-makensis.sh"
        stub_makensis.write_text(
            "#!/usr/bin/env bash\n"
            "set -euo pipefail\n"
            "if [ \"${1:-}\" = \"-VERSION\" ]; then\n"
            "  echo 'v3.10-stub'\n"
            "  exit 0\n"
            "fi\n"
            "NSI_ARG=\"${@: -1}\"\n"
            "if command -v cygpath >/dev/null 2>&1; then\n"
            "  NSI_POSIX=\"$(cygpath -u \"$NSI_ARG\")\"\n"
            "else\n"
            "  NSI_POSIX=\"$NSI_ARG\"\n"
            "fi\n"
            f"cp -- \"$NSI_POSIX\" \"{captured_nsi.as_posix()}\"\n"
            f"mkdir -p \"{out_dir.as_posix()}\"\n"
            f"printf 'MZstub-nsis-setup-exe' > \"{setup_path.as_posix()}\"\n",
            encoding="utf-8",
            newline="\n",
        )
        stub_makensis.chmod(0o755)

        try:
            result = subprocess.run(
                [
                    bash,
                    str(self.script),
                    "--version",
                    version,
                    "--skip-build",
                    "--exe",
                    str(mock_exe),
                    "--data-root",
                    str(mock_data),
                    "--system-save",
                    str(clean_sys),
                    "--out-dir",
                    str(out_dir),
                    "--nsis",
                    "--makensis",
                    str(stub_makensis),
                ],
                cwd=REPO_ROOT,
                capture_output=True,
                text=True,
                check=False,
            )
        finally:
            if nsi_artifact.exists():
                nsi_artifact.unlink()

        self.assertEqual(
            result.returncode,
            0,
            msg=f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}",
        )
        self.assertTrue(captured_nsi.is_file(), msg="stub makensis did not capture rendered .nsi")
        nsi_text = captured_nsi.read_text(encoding="utf-8-sig")

        # Old product references are limited to discovery and matching registration retirement.
        legacy = [line.strip() for line in nsi_text.splitlines() if "godot" in line.lower()]
        self.assertEqual(legacy, [
            r'StrCmp $1 "${APP_NAME} Godot" identified',
            r'ReadRegStr $0 HKCU "Software\Imouto Life\Godot" "InstallDir"',
            r'DeleteRegKey HKCU "Software\Imouto Life\Godot"',
            r'ReadRegStr $0 HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Imouto Life Godot" "InstallLocation"',
            r'DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Imouto Life Godot"',
            r'ReadRegStr $0 HKCU "Software\Imouto Life\Godot" "InstallDir"',
            r'ReadRegStr $0 HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Imouto Life Godot" "InstallLocation"',
            r'StrCpy $0 "$LOCALAPPDATA\Programs\${APP_NAME} Godot"',
        ])
        self.assertNotRegex(nsi_text, r"(?im)^\s*(?:Exec|ExecWait|ExecShell)\b.*uninstall")
        self.assertIn('ReadRegStr $INSTDIR HKCU "${APP_REG_KEY}" "InstallDir"', nsi_text)
        self.assertIn('WriteRegStr HKCU "${APP_REG_KEY}" "InstallDir" "$INSTDIR"', nsi_text)
        self.assertNotIn("gdextension", nsi_text.lower())
        self.assertIn(r'Software\Imouto Life\Shell', nsi_text)
        self.assertIn(r'Uninstall\Imouto Life', nsi_text)

        # Uninstaller must remove top-level docs packaged by package-shell.sh while preserving Save/.
        self.assertIn(r'Delete "$INSTDIR\Imouto Life.exe"', nsi_text)
        self.assertIn(r'Delete "$INSTDIR\PLAYER_GUIDE.md"', nsi_text)
        self.assertIn(r'Delete "$INSTDIR\README.md"', nsi_text)
        self.assertEqual(
            r'Delete "$INSTDIR\LICENSE"' in nsi_text, (REPO_ROOT / "LICENSE").is_file()
        )
        self.assertIn(r'FileOpen $0 "$INSTDIR\.imouto-installed" w', nsi_text)
        self.assertNotIn("File /r", nsi_text)
        self.assertIn(r'File "${SOURCE_DIR}\Data\BasicData\Game.dat"', nsi_text)
        self.assertIn(r'IfFileExists "$INSTDIR\Data\Save\System.sav" system_ready', nsi_text)
        self.assertIn(r'Rename "$1" "$INSTDIR\Data\Save\System.sav"', nsi_text)
        self.assertNotIn(r'Rename "$INSTDIR', nsi_text)
        self.assertNotIn("RMDir /r", nsi_text)
        uninstall = nsi_text.split('Section "Uninstall"', 1)[1]
        self.assertNotIn(r"$INSTDIR\Data\Save", uninstall)
        self.assertNotIn(r"$INSTDIR\.save-keep", uninstall)
        self.assertIn(r'Delete "$INSTDIR\Data\media.pak"', uninstall)
        self.assertIn(r'Delete "$INSTDIR\Data\BasicData\Game.dat"', uninstall)
        self.assertNotRegex(uninstall, r'(?im)^\s*Delete .*[?*]')

    def test_media_pack_bin_env_override_with_spaces_and_invalid_error(self) -> None:
        bash = _require_bash()
        mock_exe, mock_data, clean_sys = self._create_mock_unpacked_data()
        stub_src = self._create_stub_media_pack()
        spaced_stub = self.root / "media tools space" / "stub media-pack.sh"
        spaced_stub.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(stub_src, spaced_stub)
        spaced_stub.chmod(0o755)

        out_dir = self.root / "dist-env-media-pack"
        version = "9.9.9-envmp"
        package_name = f"ImoutoLife-{version}-shell-windows-amd64"

        env_ok = os.environ.copy()
        env_ok["MEDIA_PACK_BIN"] = str(spaced_stub)
        res_ok = subprocess.run(
            [
                bash,
                str(self.script),
                "--version",
                version,
                "--skip-build",
                "--exe",
                str(mock_exe),
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
                "--out-dir",
                str(out_dir),
                "--pack-media",
                "--no-delta",
            ],
            cwd=REPO_ROOT,
            env=env_ok,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(
            res_ok.returncode,
            0,
            msg=f"stdout:\n{res_ok.stdout}\nstderr:\n{res_ok.stderr}",
        )
        zip_path = out_dir / f"{package_name}.zip"
        with zipfile.ZipFile(zip_path, "r") as zf:
            pak_bytes = zf.read(f"{package_name}/Data/media.pak")
            self.assertTrue(pak_bytes.startswith(b"WOLFPAK-stub:"))

        # Invalid MEDIA_PACK_BIN must fail fast with a clear message instead of building.
        env_bad = os.environ.copy()
        env_bad["MEDIA_PACK_BIN"] = str(self.root / "missing-media-pack")
        res_bad = subprocess.run(
            [
                bash,
                str(self.script),
                "--version",
                version,
                "--skip-build",
                "--exe",
                str(mock_exe),
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
                "--out-dir",
                str(self.root / "dist-env-media-pack-bad"),
                "--pack-media",
                "--no-delta",
            ],
            cwd=REPO_ROOT,
            env=env_bad,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertNotEqual(res_bad.returncode, 0)
        self.assertIn("MEDIA_PACK_BIN", res_bad.stderr)

    def test_portable_save_check_without_gnu_find_printf_and_env_stderr_preserved(
        self,
    ) -> None:
        bash = _require_bash()
        script_text = SCRIPT_PATH.read_text(encoding="utf-8")
        self.assertNotIn("-printf", script_text)
        self.assertNotIn("env.sh >/dev/null 2>&1", script_text)
        self.assertNotIn('with_suffix(".zip.tmp")', script_text)
        self.assertNotIn('with_suffix(".txt.tmp")', script_text)
        self.assertNotIn(".nsi.in.$$", script_text)
        self.assertIn("tempfile.mkstemp", script_text)
        self.assertIn("shutil.copyfileobj", script_text)
        self.assertIn("ZIP_STORED", script_text)

        mock_exe, mock_data, clean_sys = self._create_mock_media_pak_data()
        (mock_data / "Save" / "extra.tmp").write_bytes(b"EXTRA-TEMP-JUNK")
        (mock_data / "Save" / "System.sav.prev").write_bytes(b"PREV-JUNK")

        spaced_root = self.root / "portable path with spaces"
        spaced_root.mkdir(parents=True, exist_ok=True)
        spaced_exe = spaced_root / "mock wolf-shell.exe"
        spaced_data = spaced_root / "mock data"
        spaced_sys = spaced_root / "clean saves" / "System.sav"
        spaced_out = spaced_root / "dist out"
        shutil.copy2(mock_exe, spaced_exe)
        shutil.move(str(mock_data), str(spaced_data))
        spaced_sys.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(clean_sys, spaced_sys)

        version = "9.9.9-portable"
        package_name = f"ImoutoLife-{version}-shell-windows-amd64"
        res = subprocess.run(
            [
                bash,
                str(self.script),
                "--version",
                version,
                "--skip-build",
                "--exe",
                str(spaced_exe),
                "--data-root",
                str(spaced_data),
                "--system-save",
                str(spaced_sys),
                "--out-dir",
                str(spaced_out),
            ],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(
            res.returncode,
            0,
            msg=f"stdout:\n{res.stdout}\nstderr:\n{res.stderr}",
        )
        zip_path = spaced_out / f"{package_name}.zip"
        with zipfile.ZipFile(zip_path, "r") as zf:
            save_entries = sorted(
                n
                for n in zf.namelist()
                if n.lower().startswith(f"{package_name.lower()}/data/save/")
            )
            self.assertEqual(save_entries, [f"{package_name}/Data/Save/System.sav"])
            self.assertEqual(
                zf.read(f"{package_name}/Data/Save/System.sav"),
                spaced_sys.read_bytes(),
            )

    def test_delta_src_and_no_delta_conflict_and_invalid_delta_src_fail(self) -> None:
        bash = _require_bash()
        mock_exe, mock_data, clean_sys = self._create_mock_unpacked_data()
        reuse_dir = self.root / "conflict" / "media-src"
        reuse_dir.mkdir(parents=True, exist_ok=True)

        conflict = subprocess.run(
            [
                bash,
                str(self.script),
                "--version",
                "9.9.9-conflict",
                "--dry-run",
                "--pack-media",
                "--delta-src",
                str(reuse_dir),
                "--no-delta",
                "--exe",
                str(mock_exe),
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
            ],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertNotEqual(conflict.returncode, 0)
        self.assertIn("--delta-src", conflict.stderr)
        self.assertIn("--no-delta", conflict.stderr)

        # Missing --delta-src directory fails clearly.
        missing = subprocess.run(
            [
                bash,
                str(self.script),
                "--version",
                "9.9.9-conflict",
                "--dry-run",
                "--pack-media",
                "--delta-src",
                str(self.root / "nope" / "media-src"),
                "--exe",
                str(mock_exe),
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
            ],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertNotEqual(missing.returncode, 0)
        self.assertIn("missing", missing.stderr.lower())

        # Wrong basename for --delta-src fails clearly.
        bad_name = self.root / "wrong-name"
        bad_name.mkdir(parents=True, exist_ok=True)
        wrong = subprocess.run(
            [
                bash,
                str(self.script),
                "--version",
                "9.9.9-conflict",
                "--dry-run",
                "--pack-media",
                "--delta-src",
                str(bad_name),
                "--exe",
                str(mock_exe),
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
            ],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertNotEqual(wrong.returncode, 0)
        self.assertIn("media-src", wrong.stderr)

    def test_media_raw_flag_and_env_override_and_invalid_errors(self) -> None:
        bash = _require_bash()
        mock_exe, mock_data, clean_sys = self._create_mock_unpacked_data()
        stub_media_pack = self._create_stub_media_pack()
        delta_log = self.root / "delta-args-raw.json"
        stub_delta = self._create_stub_delta_media(delta_log)
        reuse_dir = self.root / "raw_reuse" / "media-src"
        reuse_dir.mkdir(parents=True, exist_ok=True)

        # 1) MEDIA_RAW_BIN with spaces in path works end-to-end.
        spaced_raw = self._create_stub_media_raw(
            self.root / "raw tools space" / "stub media-raw.sh"
        )
        env_ok = os.environ.copy()
        env_ok["MEDIA_RAW_BIN"] = str(spaced_raw)
        env_ok["DELTA_MEDIA_TOOL"] = str(stub_delta)
        res_env = subprocess.run(
            [
                bash,
                str(self.script),
                "--version",
                "9.9.9-rawenv",
                "--skip-build",
                "--exe",
                str(mock_exe),
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
                "--out-dir",
                str(self.root / "dist-raw-env"),
                "--pack-media",
                "--delta-src",
                str(reuse_dir),
                "--media-pack",
                str(stub_media_pack),
            ],
            cwd=REPO_ROOT,
            env=env_ok,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(
            res_env.returncode,
            0,
            msg=f"stdout:\n{res_env.stdout}\nstderr:\n{res_env.stderr}",
        )
        recorded = json.loads(delta_log.read_text(encoding="utf-8"))
        self.assertEqual(Path(recorded["raw_decoder"]).resolve(), spaced_raw.resolve())

        # 2) --media-raw takes precedence over MEDIA_RAW_BIN.
        flag_raw = self._create_stub_media_raw(self.root / "flag-media-raw.sh")
        env_override = os.environ.copy()
        env_override["MEDIA_RAW_BIN"] = str(self.root / "nonexistent-env-raw")
        env_override["DELTA_MEDIA_TOOL"] = str(stub_delta)
        res_flag = subprocess.run(
            [
                bash,
                str(self.script),
                "--version",
                "9.9.9-rawflag",
                "--skip-build",
                "--exe",
                str(mock_exe),
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
                "--out-dir",
                str(self.root / "dist-raw-flag"),
                "--pack-media",
                "--delta-src",
                str(reuse_dir),
                "--media-raw",
                str(flag_raw),
                "--media-pack",
                str(stub_media_pack),
            ],
            cwd=REPO_ROOT,
            env=env_override,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(
            res_flag.returncode,
            0,
            msg=f"stdout:\n{res_flag.stdout}\nstderr:\n{res_flag.stderr}",
        )
        recorded_flag = json.loads(delta_log.read_text(encoding="utf-8"))
        self.assertEqual(
            Path(recorded_flag["raw_decoder"]).resolve(), flag_raw.resolve()
        )

        # 3) Non-executable --media-raw fails fast in real run and warns in dry-run.
        non_exec = self.root / "not-executable.txt"
        non_exec.write_bytes(b"plain text without shebang")
        non_exec.chmod(0o644)

        res_bad_flag = subprocess.run(
            [
                bash,
                str(self.script),
                "--version",
                "9.9.9-rawbad",
                "--skip-build",
                "--exe",
                str(mock_exe),
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
                "--out-dir",
                str(self.root / "dist-raw-bad-flag"),
                "--pack-media",
                "--delta-src",
                str(reuse_dir),
                "--media-raw",
                str(non_exec),
                "--media-pack",
                str(stub_media_pack),
            ],
            cwd=REPO_ROOT,
            env={"PATH": os.environ["PATH"], "DELTA_MEDIA_TOOL": str(stub_delta)},
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertNotEqual(res_bad_flag.returncode, 0)
        self.assertIn("--media-raw", res_bad_flag.stderr)

        res_bad_flag_dry = subprocess.run(
            [
                bash,
                str(self.script),
                "--version",
                "9.9.9-rawbad",
                "--dry-run",
                "--pack-media",
                "--delta-src",
                str(reuse_dir),
                "--media-raw",
                str(non_exec),
                "--exe",
                str(mock_exe),
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
            ],
            cwd=REPO_ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(res_bad_flag_dry.returncode, 0, msg=res_bad_flag_dry.stderr)
        self.assertIn("--media-raw", res_bad_flag_dry.stderr)

        # 4) Missing MEDIA_RAW_BIN fails fast in real run and warns in dry-run.
        env_bad_raw = os.environ.copy()
        env_bad_raw["MEDIA_RAW_BIN"] = str(self.root / "missing-media-raw")
        env_bad_raw["DELTA_MEDIA_TOOL"] = str(stub_delta)
        res_bad_env = subprocess.run(
            [
                bash,
                str(self.script),
                "--version",
                "9.9.9-rawbadenv",
                "--skip-build",
                "--exe",
                str(mock_exe),
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
                "--out-dir",
                str(self.root / "dist-raw-bad-env"),
                "--pack-media",
                "--delta-src",
                str(reuse_dir),
                "--media-pack",
                str(stub_media_pack),
            ],
            cwd=REPO_ROOT,
            env=env_bad_raw,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertNotEqual(res_bad_env.returncode, 0)
        self.assertIn("MEDIA_RAW_BIN", res_bad_env.stderr)

        res_bad_env_dry = subprocess.run(
            [
                bash,
                str(self.script),
                "--version",
                "9.9.9-rawbadenv",
                "--dry-run",
                "--pack-media",
                "--delta-src",
                str(reuse_dir),
                "--exe",
                str(mock_exe),
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
            ],
            cwd=REPO_ROOT,
            env=env_bad_raw,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(res_bad_env_dry.returncode, 0, msg=res_bad_env_dry.stderr)
        self.assertIn("MEDIA_RAW_BIN", res_bad_env_dry.stderr)

    def test_pack_media_default_delta_routes_media_pack_to_delta_dir_and_stage_ios_to_data_root(
        self,
    ) -> None:
        bash = _require_bash()
        mock_exe, mock_data, clean_sys = self._create_mock_unpacked_data()
        media_pack_root_log = self.root / "media-pack-delta-root.txt"
        stub_media_pack = self._create_stub_media_pack(record_path=media_pack_root_log)
        stub_media_raw = self._create_stub_media_raw()
        delta_log = self.root / "delta-args-default.json"
        stub_delta = self._create_stub_delta_media(delta_log)
        out_dir = self.root / "dist-delta-default"
        version = "9.9.9-deltae2e"
        package_name = f"ImoutoLife-{version}-shell-windows-amd64"
        expected_delta_parent = self.repo / "work" / "out" / "delta" / f"shell-{version}"
        expected_delta_dest = expected_delta_parent / "media-src"
        expected_delta_report = expected_delta_parent / "delta-report.json"

        env = os.environ.copy()
        env["DELTA_MEDIA_TOOL"] = str(stub_delta)
        try:
            result = subprocess.run(
                [
                    bash,
                    str(self.script),
                    "--version",
                    version,
                    "--skip-build",
                    "--exe",
                    str(mock_exe),
                    "--data-root",
                    str(mock_data),
                    "--system-save",
                    str(clean_sys),
                    "--out-dir",
                    str(out_dir),
                    "--pack-media",
                    "--media-raw",
                    str(stub_media_raw),
                    "--media-pack",
                    str(stub_media_pack),
                ],
                cwd=REPO_ROOT,
                env=env,
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(
                result.returncode,
                0,
                msg=f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}",
            )

            recorded = json.loads(delta_log.read_text(encoding="utf-8"))
            self.assertEqual(Path(recorded["root"]).resolve(), mock_data.resolve())
            self.assertEqual(Path(recorded["manifest"]).resolve(), self.manifest.resolve())
            self.assertEqual(Path(recorded["dest"]).resolve(), expected_delta_dest.resolve())
            self.assertEqual(
                Path(recorded["report_json"]).resolve(),
                expected_delta_report.resolve(),
            )
            self.assertEqual(
                Path(recorded["raw_decoder"]).resolve(), stub_media_raw.resolve()
            )
            self.assertFalse(recorded["verify_only"])
            self.assertEqual(recorded["include_prefix"], list(release_data.MEDIA_PREFIXES))
            self.assertTrue(expected_delta_report.is_file())

            # media-pack must read from the delta staging dir, NOT DATA_ROOT.
            mp_root = Path(media_pack_root_log.read_text(encoding="utf-8").strip()).resolve()
            self.assertEqual(mp_root, expected_delta_dest.resolve())
            self.assertNotEqual(mp_root, mock_data.resolve())

            # stage-ios must still read non-media data from original DATA_ROOT.
            zip_path = out_dir / f"{package_name}.zip"
            with zipfile.ZipFile(zip_path, "r") as zf:
                names = set(zf.namelist())
                self.assertIn(f"{package_name}/Data/media.pak", names)
                self.assertIn(f"{package_name}/Data/BasicData/Game.dat", names)
                self.assertEqual(
                    zf.read(f"{package_name}/Data/BasicData/Game.dat"),
                    (mock_data / "BasicData" / "Game.dat").read_bytes(),
                )
                self.assertEqual(
                    zf.read(f"{package_name}/Data/Save/System.sav"),
                    clean_sys.read_bytes(),
                )
        finally:
            if expected_delta_parent.exists():
                shutil.rmtree(expected_delta_parent, ignore_errors=True)

    def test_pack_media_delta_src_verify_only_end_to_end(self) -> None:
        bash = _require_bash()
        mock_exe, mock_data, clean_sys = self._create_mock_unpacked_data()
        media_pack_root_log = self.root / "media-pack-verify-root.txt"
        stub_media_pack = self._create_stub_media_pack(record_path=media_pack_root_log)
        stub_media_raw = self._create_stub_media_raw()
        delta_log = self.root / "delta-args-verify.json"
        stub_delta = self._create_stub_delta_media(delta_log)
        reuse_dir = self.root / "prebuilt_delta" / "media-src"
        reuse_dir.mkdir(parents=True, exist_ok=True)
        out_dir = self.root / "dist-delta-verify"
        version = "9.9.9-deltaverify"
        package_name = f"ImoutoLife-{version}-shell-windows-amd64"
        unused_default_delta = self.repo / "work" / "out" / "delta" / f"shell-{version}"

        env = os.environ.copy()
        env["DELTA_MEDIA_TOOL"] = str(stub_delta)
        result = subprocess.run(
            [
                bash,
                str(self.script),
                "--version",
                version,
                "--skip-build",
                "--exe",
                str(mock_exe),
                "--data-root",
                str(mock_data),
                "--system-save",
                str(clean_sys),
                "--out-dir",
                str(out_dir),
                "--pack-media",
                "--delta-src",
                str(reuse_dir),
                "--media-raw",
                str(stub_media_raw),
                "--media-pack",
                str(stub_media_pack),
            ],
            cwd=REPO_ROOT,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(
            result.returncode,
            0,
            msg=f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}",
        )

        recorded = json.loads(delta_log.read_text(encoding="utf-8"))
        self.assertTrue(recorded["verify_only"])
        self.assertIsNone(recorded["report_json"])
        self.assertEqual(Path(recorded["dest"]).resolve(), reuse_dir.resolve())
        self.assertEqual(Path(recorded["root"]).resolve(), mock_data.resolve())
        self.assertEqual(
            Path(recorded["raw_decoder"]).resolve(), stub_media_raw.resolve()
        )
        self.assertFalse(unused_default_delta.exists())

        mp_root = Path(media_pack_root_log.read_text(encoding="utf-8").strip()).resolve()
        self.assertEqual(mp_root, reuse_dir.resolve())

        zip_path = out_dir / f"{package_name}.zip"
        with zipfile.ZipFile(zip_path, "r") as zf:
            self.assertEqual(
                zf.read(f"{package_name}/Data/BasicData/Game.dat"),
                (mock_data / "BasicData" / "Game.dat").read_bytes(),
            )

    def test_existing_output_requires_force_and_never_deletes_player_saves(self) -> None:
        bash = _require_bash()
        mock_exe, mock_data, clean_sys = self._create_mock_media_pak_data()
        version = "9.9.9-overwrite"
        package_name = f"ImoutoLife-{version}-shell-windows-amd64"
        out_dir = self.root / "dist-overwrite"
        stage = out_dir / package_name
        (stage / "Data" / "Save").mkdir(parents=True)
        player_save = stage / "Data" / "Save" / "SaveData01.sav"
        player_save.write_bytes(b"PLAYER-SAVE")

        def run(*extra: str) -> subprocess.CompletedProcess[str]:
            return subprocess.run(
                [
                    bash, str(self.script), "--version", version, "--skip-build",
                    "--exe", str(mock_exe), "--data-root", str(mock_data),
                    "--system-save", str(clean_sys), "--out-dir", str(out_dir), *extra,
                ],
                cwd=REPO_ROOT,
                capture_output=True,
                text=True,
                check=False,
            )

        refused = run("--force")
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("player saves", refused.stderr)
        self.assertTrue(player_save.is_file())

        player_save.unlink()
        (stage / "Data" / "Save" / "System.sav").write_bytes(TEST_SYSTEM)
        blocked = run()
        self.assertNotEqual(blocked.returncode, 0)
        self.assertIn("--force", blocked.stderr)
        self.assertTrue(stage.is_dir())

        replaced = run("--force")
        self.assertEqual(replaced.returncode, 0, msg=replaced.stderr)
        self.assertTrue((out_dir / f"{package_name}.zip").is_file())


if __name__ == "__main__":
    unittest.main()
