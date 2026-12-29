"""Exercise the Windows installer with an isolated payload and no system integration."""

from __future__ import annotations

import configparser
import hashlib
import os
import re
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
APP_NAME = "妹！生活 ～单色～"
GAME_DIR = Path("中文 路径/Programs") / APP_NAME
OLD_NAME = f"{APP_NAME} Godot"
OLD_KEY = r"Software\Imouto Life\Godot"
OLD_UNINSTALL = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Imouto Life Godot"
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
        line = line.replace("$LOCALAPPDATA", r"$EXEDIR\中文 路径")
        read = re.fullmatch(r'\s*ReadRegStr (\$\w+) HKCU "([^"]+)" "([^"]+)"', line)
        if read:
            dest, key, name = read.groups()
            line = fr'    ReadINIStr {dest} "$EXEDIR\registry.ini" "{key}" "{name}"'
        write = re.fullmatch(r'\s*WriteRegStr HKCU "([^"]+)" "([^"]+)" (.*)', line)
        if write:
            key, name, value = write.groups()
            line = fr'    WriteINIStr "$EXEDIR\registry.ini" "{key}" "{name}" {value}'
        delete = re.fullmatch(r'\s*DeleteRegKey HKCU "([^"]+)"', line)
        if delete:
            key = delete.group(1)
            line = fr'    DeleteINISec "$EXEDIR\registry.ini" "{key}"'
            if key in (OLD_KEY, OLD_UNINSTALL):
                target = "install" if key == OLD_KEY else "uninstall"
                lines.extend([
                    fr'    IfFileExists "$EXEDIR\fail-retire-{target}" 0 +3',
                    "    SetErrors",
                    f"    Goto retire_{target}_done",
                    line,
                    f"    retire_{target}_done:",
                ])
                continue
        if any(token in line for token in ("HKCU", "$SMPROGRAMS", "$DESKTOP")):
            continue
        if line.strip() == "Function .onInit":
            # Exercise the volume guard without ever assigning the root to $INSTDIR.
            lines.extend([
                line,
                r'    IfFileExists "$EXEDIR\probe-volume" 0 probe_done',
                r'    ${GetRoot} "$EXEDIR" $0',
                r'    StrCpy $0 "$0\"',
                r'    !insertmacro CheckInstallPath "$0" probe_rejected',
                '    SetErrorLevel 0',
                '    Quit',
                '    probe_rejected:',
                '    SetErrorLevel 42',
                '    Quit',
                '    probe_done:',
            ])
            continue
        if line.strip() == "SectionIn RO":
            lines.extend([
                line,
                r'    IfFileExists "$EXEDIR\change-directory" 0 +2',
                r'    StrCpy $INSTDIR "$EXEDIR\改选目录"',
                r'    IfFileExists "$EXEDIR\directory-page" 0 +2',
                "    Call EnsureGameFolder",
            ])
            continue
        if line.strip().startswith("CreateShortCut") and not line.strip().startswith(
            ('CreateShortCut "$EXEDIR\\menu\\', 'CreateShortCut "$EXEDIR\\desktop\\')
        ):
            raise AssertionError("shortcut path must stay inside the fixture")
        lines.append(line)
    isolated = "\n".join(lines)
    if (
        "RequestExecutionLevel user" not in isolated
        or r'$EXEDIR\中文 路径\Programs\${APP_NAME}' not in isolated
        or any(
            token in isolated
            for token in (
                "RegKey",
                "ReadReg",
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
            APP_NAME,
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
        self._registry()

    def _run(
        self, *, uninstall: bool = False, success: bool = True, directory: Path | None = None
    ) -> None:
        command = f'"{self.setup}" /S'
        if directory is not None:
            self.assertTrue(directory.resolve().is_relative_to(self.root.resolve()))
            command += f" /D={directory}"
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

    def _legacy(self, path: Path) -> dict[Path, str]:
        self.game = path
        hashes = self._player_files()
        (path / "Imouto Life.exe").write_bytes(b"old executable")
        (path / "uninstall.exe").write_bytes(b"never execute this")
        (path / "bin").mkdir()
        (path / "bin/wolf_gdext.dll").write_bytes(b"old binary")
        return hashes

    def _registry(self, *values: tuple[str, str, Path]) -> None:
        for _, _, path in values:
            self.assertTrue(path.resolve().is_relative_to(self.root.resolve()))
        (self.root / "registry.ini").write_text(
            "".join(f"[{key}]\n{name}={path}\n" for key, name, path in values),
            encoding="utf-16",
        )

    def _assert_legacy_upgrade(self, new: Path, hashes: dict[Path, str]) -> None:
        self._run()
        self.assertFalse(new.exists())
        self.assertTrue((self.game / ".imouto-installed").is_file())
        self.assertEqual((self.game / "Imouto Life.exe").read_bytes(), b"test executable")
        self.assertEqual((self.game / "bin/wolf_gdext.dll").read_bytes(), b"old binary")
        replacement = (self.game / "uninstall.exe").read_bytes()
        self.assertTrue(replacement.startswith(b"MZ"))
        self.assertNotEqual(replacement, b"never execute this")
        self._assert_unchanged(hashes)
        self._run(uninstall=True)
        self._assert_unchanged(hashes)
        self._run(directory=self.game)
        self.assertEqual((self.game / "Imouto Life.exe").read_bytes(), b"test executable")
        self._assert_unchanged(hashes)

    def test_old_default_without_registration_survives_directory_page(self) -> None:
        new = self.game
        hashes = self._legacy(new.with_name(OLD_NAME))
        (self.root / "directory-page").touch()
        self._assert_legacy_upgrade(new, hashes)

    def test_old_install_dir_finds_a_custom_path(self) -> None:
        new = self.game
        hashes = self._legacy(self.root / "自定义 位置" / OLD_NAME)
        self._registry((OLD_KEY, "InstallDir", self.game))
        self._assert_legacy_upgrade(new, hashes)

    def test_old_uninstall_location_after_stale_install_dir(self) -> None:
        new = self.game
        hashes = self._legacy(self.root / "另一处 安装")
        self._registry(
            (OLD_KEY, "InstallDir", self.root / "removed"),
            (OLD_UNINSTALL, "InstallLocation", self.game),
        )
        self._assert_legacy_upgrade(new, hashes)

    def test_upgrade_retires_only_registration_for_the_upgraded_directory(self) -> None:
        new = self.game
        hashes = self._legacy(self.root / "自定义旧目录")
        unrelated = self.root / "其他安装位置"
        self._registry(
            (OLD_KEY, "InstallDir", unrelated),
            (OLD_UNINSTALL, "InstallLocation", self.game),
        )
        self._assert_legacy_upgrade(new, hashes)
        registry = configparser.ConfigParser(interpolation=None)
        registry.read(self.root / "registry.ini", encoding="utf-16")
        self.assertEqual(registry.get(OLD_KEY, "InstallDir"), str(unrelated))
        self.assertFalse(registry.has_section(OLD_UNINSTALL))

    def _failed_retirement(self, target: str) -> None:
        hashes = self._legacy(self.root / "自定义升级目录")
        self._registry(
            (OLD_KEY, "InstallDir", self.game),
            (OLD_UNINSTALL, "InstallLocation", self.game),
        )
        failure = self.root / f"fail-retire-{target}"
        failure.touch()
        self._run(success=False)
        self._assert_unchanged(hashes)
        registry = configparser.ConfigParser(interpolation=None)
        registry.read(self.root / "registry.ini", encoding="utf-16")
        self.assertEqual(registry.has_section(OLD_KEY), target == "install")
        self.assertEqual(registry.get(OLD_UNINSTALL, "InstallLocation"), str(self.game))
        failure.unlink()
        self._run()
        self._assert_unchanged(hashes)
        registry.clear()
        registry.read(self.root / "registry.ini", encoding="utf-16")
        self.assertFalse(registry.has_section(OLD_KEY))
        self.assertFalse(registry.has_section(OLD_UNINSTALL))
        self._run(uninstall=True)
        self._run(directory=self.game)
        self._assert_unchanged(hashes)

    def test_failed_old_install_record_retirement_reports_failure_and_can_retry(self) -> None:
        self._failed_retirement("install")

    def test_failed_old_uninstall_record_retirement_reports_failure_and_can_retry(self) -> None:
        self._failed_retirement("uninstall")

    def test_redirected_upgrade_stops_before_either_directory_changes(self) -> None:
        new = self.game
        hashes = self._legacy(self.root / "旧版")
        self._registry((OLD_KEY, "InstallDir", self.game))
        self._run(directory=new, success=False)
        self.assertFalse(new.exists())
        self._assert_unchanged(hashes)
        self.assertEqual((self.game / "Imouto Life.exe").read_bytes(), b"old executable")
        self.assertEqual((self.game / "uninstall.exe").read_bytes(), b"never execute this")
        self.assertFalse((self.game / ".imouto-installed").exists())

    def test_directory_page_cannot_redirect_a_registered_upgrade(self) -> None:
        default = self.game
        hashes = self._legacy(self.root / "自选位置")
        self._registry((OLD_UNINSTALL, "InstallLocation", self.game))
        (self.root / "change-directory").touch()
        (self.root / "directory-page").touch()
        self._run(success=False)
        self.assertFalse((self.root / "改选目录").exists())
        self.assertFalse(default.exists())
        self.assertFalse((self.game / ".imouto-installed").exists())
        self.assertEqual((self.game / "Imouto Life.exe").read_bytes(), b"old executable")
        self.assertEqual((self.game / "uninstall.exe").read_bytes(), b"never execute this")
        self._assert_unchanged(hashes)

    def test_uninstall_location_with_only_recovery_material_blocks_seeding(self) -> None:
        old = self.root / "未完成的升级"
        recovery = old / "Data/Save/System.sav.prev"
        recovery.parent.mkdir(parents=True)
        recovery.write_bytes(b"only copy")
        self._registry((OLD_UNINSTALL, "InstallLocation", old))
        self._run(success=False)
        self.assertFalse(self.game.exists())
        self.assertEqual([p for p in old.rglob("*") if p.is_file()], [recovery])
        self.assertEqual(recovery.read_bytes(), b"only copy")

    def test_locked_old_uninstaller_stops_before_replacing_the_game(self) -> None:
        new = self.game
        hashes = self._legacy(self.root / "升级目录")
        self._registry((OLD_UNINSTALL, "InstallLocation", self.game))
        with (self.game / "uninstall.exe").open("rb"):
            self._run(success=False)
        self.assertFalse(new.exists())
        self.assertEqual((self.game / "uninstall.exe").read_bytes(), b"never execute this")
        self.assertEqual((self.game / "Imouto Life.exe").read_bytes(), b"old executable")
        self.assertFalse((self.game / ".imouto-installed").exists())
        self.assertFalse((self.game / "Data/media.pak").exists())
        self._assert_unchanged(hashes)

    def test_volume_root_is_rejected_before_any_payload(self) -> None:
        (self.root / "probe-volume").touch()
        result = subprocess.run(
            [self.setup, "/S"],
            cwd=self.root,
            timeout=20,
            creationflags=subprocess.CREATE_NO_WINDOW,
            env=dict(os.environ, TEMP=str(self.root), TMP=str(self.root)),
        )
        self.assertEqual(result.returncode, 42)
        self.assertFalse(self.game.exists())

    def test_parent_junction_cannot_redirect_the_registered_installation(self) -> None:
        import _winapi

        new = self.game
        backup = self.root / "backup"
        hashes = self._legacy(backup / OLD_NAME)
        alias = self.root / "old-parent"
        _winapi.CreateJunction(str(backup), str(alias))
        try:
            self._registry((OLD_KEY, "InstallDir", alias / OLD_NAME))
            self._run(success=False)
            self.assertFalse(new.exists())
            self.assertEqual((self.game / "Imouto Life.exe").read_bytes(), b"old executable")
            self.assertFalse((self.game / ".imouto-installed").exists())
            self._assert_unchanged(hashes)
        finally:
            alias.rmdir()

    def test_old_default_with_only_backup_stops_before_seeding(self) -> None:
        old = self.game.with_name(OLD_NAME)
        backup = old / "Data/Save-backup-1/System.sav"
        backup.parent.mkdir(parents=True)
        backup.write_bytes(b"last copy")
        self._run(success=False)
        self.assertEqual(backup.read_bytes(), b"last copy")
        self.assertFalse(self.game.exists())
        self.assertFalse((old / "Data/Save").exists())
        self.assertFalse((old / ".imouto-installed").exists())

    def test_stale_legacy_path_does_not_replace_current_shell_location(self) -> None:
        unrelated = self.root / "其他目录"
        unrelated.mkdir()
        shell = self.root / "自定义" / APP_NAME
        self._registry(
            (OLD_KEY, "InstallDir", unrelated),
            (r"Software\Imouto Life\Shell", "InstallDir", shell),
        )
        (self.root / "directory-page").touch()
        self._run()
        self.assertEqual(list(unrelated.iterdir()), [])
        self.assertFalse(self.game.exists())
        self.assertEqual((shell / "Data/Save/System.sav").read_bytes(), SEED)

    def test_interrupted_custom_uninstall_stops_without_seeding_a_new_folder(self) -> None:
        legacy = self.root / "旧版"
        saved = legacy / ".save-keep/System.sav"
        saved.parent.mkdir(parents=True)
        saved.write_bytes(b"interrupted")
        self._registry((OLD_KEY, "InstallDir", legacy))
        self._run(success=False)
        self.assertEqual(saved.read_bytes(), b"interrupted")
        self.assertFalse((legacy / "Data").exists())
        self.assertFalse(self.game.exists())

    def test_old_install_root_junction_cannot_redirect_upgrade(self) -> None:
        import _winapi

        new = self.game
        hashes = self._legacy(self.root / "backup")
        alias = self.root / "旧安装位置"
        _winapi.CreateJunction(str(self.game), str(alias))
        try:
            self._registry((OLD_KEY, "InstallDir", alias))
            self._run(success=False)
            self._assert_unchanged(hashes)
            self.assertEqual((self.game / "Imouto Life.exe").read_bytes(), b"old executable")
            self.assertFalse((self.game / ".imouto-installed").exists())
            self.assertFalse(new.exists())
        finally:
            alias.rmdir()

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
