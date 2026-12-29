"""Exercise the Windows installer with an isolated payload and no system integration."""

from __future__ import annotations

import hashlib
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


PACKAGE = Path(__file__).resolve().parent
REPO = PACKAGE.parents[1]
SCRATCH = REPO / "work/out/m13-checks/windows"
GAME_DIR = "中文 路径"
SEED = b"retail system template"


def _compile_fixture(root: Path, stage: Path | None = None) -> Path:
    bundled = sorted((REPO / "work/out/tools").glob("nsis-*/nsis-*/makensis.exe"))
    makensis = os.environ.get("MAKENSIS_BIN") or (
        str(bundled[-1]) if bundled else shutil.which("makensis")
    )
    bash = shutil.which("bash")
    if not makensis or not bash:
        raise unittest.SkipTest("requires Git Bash and makensis")

    redirect_links = stage is not None
    if stage is None:
        stage = root / "payload"
        for rel, data in {
            "Imouto Life.exe": b"test executable",
            "Data/Save/System.sav": SEED,
            "Data/BasicData/Game.dat": b"new game",
            "Data/media.pak": b"new media",
            "README.md": b"test documentation",
        }.items():
            path = stage / rel
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
    elif root.resolve().is_relative_to(stage.resolve()):
        raise ValueError("fixture output must be outside the input stage")

    script = (REPO / "tools/package-shell.sh").read_text(encoding="utf-8")
    function = script[script.index("write_shell_nsis_template() {") : script.index("need_arg() {")]
    template = root / "isolated.nsi.in"
    subprocess.run(
        [bash, "-s", "--", sys.executable, stage, PACKAGE / "release-data.manifest", template],
        input=(
            'cd "$(git rev-parse --show-toplevel)" && source tools/env.sh >/dev/null 2>&1 || exit 1\n'
            'set -eu\npy_path() { printf "%s" "$1"; }\n'
            + function
            + 'PYTHON_BIN="$1"; STAGE_DIR="$2"; MANIFEST="$3"; write_shell_nsis_template "$4"\n'
        ).encode("utf-8"),
        cwd=REPO,
        check=True,
    )

    # Never consult the real install location or the user's Start Menu / Desktop.
    lines = []
    for line in template.read_text(encoding="utf-8").splitlines():
        if redirect_links:
            line = line.replace("$SMPROGRAMS", r"$EXEDIR\menu").replace("$DESKTOP", r"$EXEDIR\desktop")
        if any(token in line for token in ("HKCU", "$SMPROGRAMS", "$DESKTOP")):
            continue
        if line.startswith("InstallDir "):
            line = f'InstallDir "$EXEDIR\\{GAME_DIR}"'
        if line.strip().startswith("CreateShortCut") and not line.strip().startswith(
            ('CreateShortCut "$EXEDIR\\menu\\', 'CreateShortCut "$EXEDIR\\desktop\\')
        ):
            raise AssertionError("shortcut path must stay inside the fixture")
        lines.append(line)
    isolated = "\n".join(lines)
    if (
        "RequestExecutionLevel user" not in isolated
        or f'InstallDir "$EXEDIR\\{GAME_DIR}"' not in isolated
        or any(
            token in isolated
            for token in (
                "RegKey",
                "WriteReg",
                "$LOCALAPPDATA",
                "HKLM",
                "RMDir /r",
            )
        )
    ):
        raise AssertionError("refusing to run an installer outside the fixture")
    template.write_text(isolated, encoding="utf-8", newline="")
    nsi = root / "isolated.nsi"
    setup = root / "fixture.exe"
    subprocess.run(
        [
            sys.executable,
            PACKAGE / "render_nsis.py",
            "--template",
            template,
            "--output",
            nsi,
            "--source-dir",
            stage,
            "--output-file",
            setup,
            "--version",
            "9.9.9",
            "--setup-icon",
            PACKAGE / "icon_windows.ico",
            "--app-name",
            "Test",
            "--publisher",
            "Test",
            "--copyright",
            "Test",
        ],
        check=True,
        stdout=subprocess.PIPE,
    )
    subprocess.run(
        [makensis, "/V2", nsi],
        cwd=root,
        check=True,
        env=dict(os.environ, TEMP=str(root), TMP=str(root)),
    )
    return setup


@unittest.skipUnless(os.name == "nt", "requires Windows")
class NsisPreservationTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        SCRATCH.mkdir(parents=True, exist_ok=True)
        scratch = tempfile.TemporaryDirectory(dir=SCRATCH)
        cls.addClassCleanup(scratch.cleanup)
        cls.setup_exe = _compile_fixture(Path(scratch.name))

    def setUp(self) -> None:
        scratch = tempfile.TemporaryDirectory(dir=SCRATCH)
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.game = self.root / GAME_DIR
        self.setup = Path(shutil.copy(self.setup_exe, self.root))

    def _run(self, *, uninstall: bool = False, success: bool = True) -> None:
        command = f'"{self.setup}" /S'
        if uninstall:
            # _?= must be last and unquoted. Run a separate copy so we can wait for the exit code.
            uninstaller = shutil.copy(self.game / "uninstall.exe", self.root)
            command = f'"{uninstaller}" /S _?={self.game}'
        result = subprocess.run(
            command,
            cwd=self.root,
            timeout=20,
            creationflags=subprocess.CREATE_NO_WINDOW,
            env=dict(os.environ, TEMP=str(self.root), TMP=str(self.root)),
        )
        if success:
            self.assertEqual(result.returncode, 0)
        else:
            self.assertNotEqual(result.returncode, 0)

    def _player_files(self) -> dict[Path, str]:
        files = [
            "Data/Save/System.sav",
            "Data/Save/System.sav.bak",
            "Data/Save/System.sav.prev",
            *(f"Data/Save/SaveData{i:02}.sav" for i in range(1, 5)),
            "Data/Save/.imouto-import-v1",
            "Data/Save/.imouto-migration-pending",
            "Data/Save/.imouto-import-committed-v1",
            "Data/Save/_bg_resume.sav.prev",
            "Data/Save/SaveData02.sav.tmp",
            "Data/Save-backup-20261229-123456-1/.imouto-import-v1",
            "Data/Save-backup-20261229-123456-1/嵌套 恢复/System.sav",
            "LICENSE",
            "Data/Save-backup-1/System.sav",
            "Data/Save-backup-2/SaveData01.sav",
            "Data/Save-backup-2/nested/restore.tmp",
            ".save-keep/System.sav",
            "Data/BasicData/unrelated.txt",
            "Data/personal.txt",
        ]
        paths = [self.game / rel for rel in files]
        for path in paths:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(path.name.encode() + os.urandom(32))
        return {path: hashlib.sha256(path.read_bytes()).hexdigest() for path in paths}

    def _assert_unchanged(self, hashes: dict[Path, str]) -> None:
        for path, expected in hashes.items():
            self.assertEqual(hashlib.sha256(path.read_bytes()).hexdigest(), expected, path)

    def test_install_upgrade_uninstall_reinstall(self) -> None:
        self._run()
        marker = self.game / ".imouto-installed"
        self.assertTrue(marker.is_file())
        self.assertEqual((self.game / "Data/Save/System.sav").read_bytes(), SEED)
        hashes = self._player_files()
        media = self.game / "Data/media.pak"
        media.write_bytes(b"old media")
        marker.unlink()
        self._run()
        self.assertTrue(marker.is_file())
        self.assertEqual(media.read_bytes(), b"new media")
        self._assert_unchanged(hashes)
        self._run(uninstall=True)
        self.assertEqual({p for p in self.game.rglob("*") if p.is_file()}, set(hashes))
        self._assert_unchanged(hashes)
        self._run()
        self.assertTrue(marker.is_file())
        self._assert_unchanged(hashes)

    def test_missing_system_with_recovery_files_stops_before_install(self) -> None:
        for rel in (
            ".save-keep/System.sav",
            "Data/Save/System.sav.bak",
            "Data/Save/.imouto-import-v1",
            "Data/Save/.imouto-import-committed-v1",
            "Data/Save/.imouto-migration-pending",
            "Data/Save/System.sav.prev",
        ):
            with self.subTest(rel=rel):
                orphan = self.game / rel
                orphan.parent.mkdir(parents=True, exist_ok=True)
                orphan.write_bytes(b"only copy")
                self._run(success=False)
                self.assertEqual(orphan.read_bytes(), b"only copy")
                self.assertFalse((self.game / "Data/Save/System.sav").exists())
                self.assertFalse((self.game / ".imouto-installed").exists())
                self.assertFalse((self.game / "Imouto Life.exe").exists())
                orphan.unlink()
                orphan.parent.rmdir()

    def test_open_save_does_not_block_upgrade_or_uninstall(self) -> None:
        hashes = self._player_files()
        with (self.game / "Data/Save/System.sav").open("rb"):
            self._run()
            self._run(uninstall=True)
        self._assert_unchanged(hashes)

    def test_backup_survives_uninstall_without_save_directory(self) -> None:
        self._run()
        backup = self.game / "Data/Save-backup-only"
        (self.game / "Data/Save").rename(backup)
        self._run(uninstall=True)
        self.assertEqual((backup / "System.sav").read_bytes(), SEED)
        self.assertFalse((self.game / "Data/media.pak").exists())

    def test_data_junction_cannot_redirect_writes_or_removals_into_backup(self) -> None:
        import _winapi

        self._run()
        hashes = self._player_files()
        data = self.game / "Data"
        backup = self.root / "retained-data"
        data.rename(backup)
        original = {p.relative_to(backup): p.read_bytes() for p in backup.rglob("*") if p.is_file()}
        _winapi.CreateJunction(str(backup), str(data))
        try:
            self._run(success=False)
            self._run(uninstall=True, success=False)
            self._assert_unchanged(hashes)
            self.assertEqual(
                {p.relative_to(backup): p.read_bytes() for p in backup.rglob("*") if p.is_file()},
                original,
            )
            self.assertTrue((self.game / "uninstall.exe").is_file())
        finally:
            data.rmdir()
            backup.rename(data)

    def test_failed_resource_write_or_delete_preserves_files_and_can_retry(self) -> None:
        self._run()
        hashes = self._player_files()
        media = self.game / "Data/media.pak"
        media.write_bytes(b"previous release")
        later = self.game / "Data/BasicData/Game.dat"
        later.write_bytes(b"unchanged until retry")
        media.chmod(stat.S_IREAD)
        try:
            self._run(success=False)
            self.assertEqual(media.read_bytes(), b"previous release")
            self.assertEqual(later.read_bytes(), b"unchanged until retry")
            self._assert_unchanged(hashes)
        finally:
            media.chmod(stat.S_IWRITE)
        with media.open("rb"):
            self._run(uninstall=True, success=False)
            self.assertTrue((self.game / "uninstall.exe").is_file())
            self.assertEqual(later.read_bytes(), b"unchanged until retry")
            self.assertTrue((self.game / ".imouto-installed").is_file())
            self._assert_unchanged(hashes)
        self._run(uninstall=True)
        self._assert_unchanged(hashes)

    def test_read_only_marker_aborts_upgrade_before_payload_write(self) -> None:
        self._run()
        hashes = self._player_files()
        exe = self.game / "Imouto Life.exe"
        exe.write_bytes(b"old executable")
        marker = self.game / ".imouto-installed"
        marker.chmod(stat.S_IREAD)
        try:
            self._run(success=False)
        finally:
            marker.chmod(stat.S_IWRITE)
        self.assertEqual(exe.read_bytes(), b"old executable")
        self._assert_unchanged(hashes)

    def test_locked_executable_stops_uninstall_and_allows_retry(self) -> None:
        self._run()
        hashes = self._player_files()
        with (self.game / "Imouto Life.exe").open("rb"):
            self._run(uninstall=True, success=False)
        self.assertTrue((self.game / ".imouto-installed").is_file())
        self.assertTrue((self.game / "Data/media.pak").is_file())
        self._assert_unchanged(hashes)
        self._run(uninstall=True)
        self._assert_unchanged(hashes)
