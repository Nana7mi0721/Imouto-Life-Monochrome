"""Offline --stage-out tests using only a disposable packager and synthetic data."""

from __future__ import annotations

import hashlib
import os
import shutil
import unittest

if __package__:
    from .test_package_shell_android import AndroidPackageFixture, PACKAGE_DIR, SCRIPT_PATH
else:
    from test_package_shell_android import AndroidPackageFixture, PACKAGE_DIR, SCRIPT_PATH


class AndroidStageExportTests(AndroidPackageFixture):
    def setUp(self):
        super().setUp()
        self.source, self.system, self.media, _ = self._create_synthetic_inputs()
        self.output = self.root / "中文 导出"
        self.output.mkdir()
        self.backup = self.output / "备份.prev"
        self.backup.write_bytes(b"keep\x00backup")
        self.args = [
            "--version", "0.2.0-offline", "--skip-build", "--skip-gradle",
            "--data-root", str(self.source), "--media-pak", str(self.media),
        ]

    def _export(self, dest=None, *args, env=None):
        result = self._run_script([
            *self.args, "--system-save", str(self.system),
            "--stage-out", str(dest or self.output), *args,
        ], env=env)
        self.assertEqual(self.backup.read_bytes(), b"keep\x00backup")
        self.assertFalse(self.assets_data.exists())
        return result

    def _inject(self, code):
        # The script copy runs the hook only inside its embedded Python processes.
        script = SCRIPT_PATH.read_text(encoding="utf-8")
        hook = f"exec({code!r})\n"
        self.script.write_bytes(script.replace("<<'PY'\n", "<<'PY'\n" + hook).encode("utf-8"))

    def test_existing_parent_keeps_siblings_and_publishes_complete_data(self):
        result = self._export()
        self.assertEqual(result.returncode, 0, result.stderr)
        data = self.output / "Data"
        self.assertEqual((data / "Save/System.sav").read_bytes(), self.system.read_bytes())
        self.assertEqual((data / "media.pak").read_bytes(), self.media.read_bytes())
        self.assertTrue((data / "staging_manifest.txt").is_file())
        self.assertTrue((data / ".staging_stamp").is_file())
        self.assertEqual(set(self.output.iterdir()), {data, self.backup})

    def test_existing_data_is_rejected_before_staging_or_removal(self):
        data = self.output / "Data"
        (data / "Save").mkdir(parents=True)
        originals = {
            "unrelated": b"\x00other",
            "Save/System.sav": b"local settings",
            "Save/SaveData03.sav": b"slot",
            "Save/System.sav.prev": b"old settings",
        }
        for name, payload in originals.items():
            (data / name).write_bytes(payload)
        self._inject("""
import shutil
def forbid_removal(*args, **kwargs):
    raise AssertionError("blocked removal attempt")
shutil.rmtree = forbid_removal
""")
        result = self._export()
        for name, payload in originals.items():
            self.assertEqual((data / name).read_bytes(), payload)
        self.assertNotIn("blocked removal attempt", result.stderr)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("--stage-out", result.stderr)
        self.assertNotIn("Step 3/5", result.stdout)

    def test_empty_data_is_also_reserved(self):
        data = self.output / "Data"
        data.mkdir()
        result = self._export(self.output, "--dry-run")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("--stage-out", result.stderr)
        self.assertEqual(list(data.iterdir()), [])

    def _check_redirect(self, junction):
        target = self.root / "外部 目录"
        target.mkdir()
        (target / "keep").write_bytes(b"outside")
        for name in ("self", "ancestor", "Data"):
            with self.subTest(name=name):
                link = self.output / name
                if junction:
                    import _winapi
                    _winapi.CreateJunction(str(target), str(link))
                else:
                    try:
                        link.symlink_to(target, target_is_directory=True)
                    except OSError as error:
                        if getattr(error, "winerror", None) == 1314:
                            self.skipTest("Windows symlink privilege unavailable")
                        raise
                try:
                    dest = {"self": link, "ancestor": link / "子目录", "Data": self.output}[name]
                    result = self._export(dest)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("--stage-out", result.stderr)
                    self.assertEqual(list(target.iterdir()), [target / "keep"])
                    self.assertEqual((target / "keep").read_bytes(), b"outside")
                finally:
                    if junction:
                        link.rmdir()
                    else:
                        link.unlink()

    def test_rejects_symlinks_including_ancestors(self):
        self._check_redirect(False)

    @unittest.skipUnless(os.name == "nt", "requires NTFS junctions")
    def test_rejects_junctions_including_ancestors(self):
        self._check_redirect(True)

    def _copy_hook(self, action):
        self._inject(f"""
import shutil
from pathlib import Path
original = shutil.copytree
def intercept(src, dst, *args, **kwargs):
    shutil.copytree = original
    target = Path({str(self.output / "Data")!r})
    copy = Path(dst)
    {action}
    return dst
shutil.copytree = intercept
""")

    def _retained_scratch(self, result, *, with_data=False):
        self.assertIn("retained", result.stderr)
        paths = list(self.output.glob(".android-stage-*"))
        self.assertEqual(len(paths), 1)
        expected = {self.backup, paths[0]}
        if with_data:
            expected.add(self.output / "Data")
        self.assertEqual(set(self.output.iterdir()), expected)
        return paths[0]

    def test_interrupted_copy_never_exposes_partial_data(self):
        self._copy_hook("""copy.mkdir(exist_ok=True)
    (copy / "partial").write_bytes(b"partial")
    raise OSError("simulated copy interruption")""")
        result = self._export()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("simulated copy interruption", result.stderr)
        scratch = self._retained_scratch(result)
        self.assertEqual((scratch / "Data/partial").read_bytes(), b"partial")

    def test_same_size_copy_corruption_is_not_published(self):
        self._copy_hook("""original(src, dst, *args, **kwargs)
    media = copy / "media.pak"
    media.write_bytes(b"x" * media.stat().st_size)""")
        result = self._export()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("--stage-out", result.stderr)
        scratch = self._retained_scratch(result)
        self.assertEqual((scratch / "Data/media.pak").read_bytes(), b"x" * self.media.stat().st_size)

    def test_destination_created_during_copy_is_untouched(self):
        self._copy_hook("""original(src, dst, *args, **kwargs)
    (target / "Save").mkdir(parents=True, exist_ok=True)
    (target / "Save/SaveData03.sav").write_bytes(b"other slot")
    (target / "Save/System.sav.prev").write_bytes(b"other backup")""")
        result = self._export()
        data = self.output / "Data"
        self.assertEqual((data / "Save/SaveData03.sav").read_bytes(), b"other slot")
        self.assertEqual((data / "Save/System.sav.prev").read_bytes(), b"other backup")
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(list(data.iterdir()), [data / "Save"])
        scratch = self._retained_scratch(result, with_data=True)
        self.assertEqual((scratch / "Data/media.pak").read_bytes(), self.media.read_bytes())

    def test_replaced_candidate_survives_failed_validation(self):
        self._copy_hook("""original(src, dst, *args, **kwargs)
    copy.rename(copy.parent / "copied")
    (copy / "Save").mkdir(parents=True)
    (copy / "Save/System.sav.prev").write_bytes(b"foreign backup")""")
        result = self._export()
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse((self.output / "Data").exists())
        scratch = self._retained_scratch(result)
        self.assertEqual((scratch / "Data/Save/System.sav.prev").read_bytes(), b"foreign backup")
        self.assertEqual((scratch / "copied/media.pak").read_bytes(), self.media.read_bytes())

    def _replace_export_line(self, line, replacement):
        script = self.script.read_text(encoding="utf-8")
        self.assertEqual(script.count(line), 1)
        self.script.write_bytes(script.replace(line, replacement).encode("utf-8"))

    def test_candidate_replaced_after_digest_is_not_published(self):
        self._replace_export_line("if snapshot(candidate) != expected:", """digest = snapshot(candidate)
        candidate.rename(scratch / "verified")
        candidate.mkdir()
        (candidate / "foreign").write_bytes(b"keep")
        if digest != expected:""")
        result = self._export()
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse((self.output / "Data").exists())
        scratch = self._retained_scratch(result)
        self.assertEqual((scratch / "Data/foreign").read_bytes(), b"keep")
        self.assertEqual((scratch / "verified/media.pak").read_bytes(), self.media.read_bytes())

    def test_new_file_after_publication_is_not_removed(self):
        self._replace_export_line("        publish_new(candidate)\n", """        publish_new(candidate)
        (scratch / "foreign.prev").write_bytes(b"late arrival")
""")
        result = self._export()
        self.assertEqual(result.returncode, 0, result.stderr)
        scratch = self._retained_scratch(result, with_data=True)
        self.assertEqual((scratch / "foreign.prev").read_bytes(), b"late arrival")
        self.assertEqual((self.output / "Data/media.pak").read_bytes(), self.media.read_bytes())

    def test_replaced_scratch_is_never_cleaned_as_ours(self):
        self._copy_hook("""original(src, dst, *args, **kwargs)
    scratch = copy.parent
    scratch.rename("original-scratch")
    (copy / "Save").mkdir(parents=True)
    (copy / "Save/System.sav.prev").write_bytes(b"foreign backup")""")
        result = self._export()
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse((self.output / "Data").exists())
        backups = list(self.output.glob("*/Data/Save/System.sav.prev"))
        self.assertEqual([p.read_bytes() for p in backups], [b"foreign backup"])

    def test_empty_data_created_at_rename_is_not_replaced(self):
        self._inject(f"""
import os
import sys
from pathlib import Path
def race(event, args):
    if ((event == "os.rename" and os.fsdecode(args[1]) == "Data") or
            (event == "ctypes.dlsym" and args[1] in ("renameat2", "renamex_np"))):
        Path({str(self.output / "Data")!r}).mkdir()
sys.addaudithook(race)
""")
        result = self._export()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("--stage-out", result.stderr)
        self.assertEqual(list((self.output / "Data").iterdir()), [])

    def test_staged_system_rechecked_after_template_validation(self):
        command = b'"$PYTHON_BIN" "${STAGE_ARGS[@]}"'
        original = self.script.read_bytes()
        self.assertIn(command, original)
        self.script.write_bytes(original.replace(
            command, command + b'\nprintf changed > "$STAGE_DATA_DIR/Save/System.sav"'
        ))
        result = self._export()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("System.sav SHA-256", result.stderr)
        self.assertEqual(list(self.output.iterdir()), [self.backup])

    def test_dirty_fallback_and_explicit_system_rejected_before_copy(self):
        for origin in ("fallback", "explicit", "default"):
            with self.subTest(origin=origin):
                args = list(self.args)
                dirty = self.source / "Save/System.sav"
                if origin == "explicit":
                    args += ["--system-save", str(dirty)]
                if origin == "default":
                    template = self.repo / "work/out/retail_saves/System.sav"
                    template.parent.mkdir(parents=True, exist_ok=True)
                    shutil.copy2(dirty, template)
                result = self._run_script(args)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("System.sav", result.stderr)
                self.assertIn("SHA-256", result.stderr)
                self.assertNotIn("Step 3/5", result.stdout)
                self.assertFalse(self.assets_data.exists())

    def test_unmodified_manifest_rejects_synthetic_template_even_in_dry_run(self):
        shutil.copy2(PACKAGE_DIR / "build_manifest.py", self.package)
        digest = hashlib.sha256(self.system.read_bytes()).hexdigest()
        injected = self.root / "injected"
        injected.mkdir()
        marker = injected / "executed"
        (injected / "sitecustomize.py").write_bytes((
            "import sys, types\n"
            "from pathlib import Path\n"
            f"Path({str(marker)!r}).touch()\n"
            "sys.modules['build_manifest'] = types.SimpleNamespace("
            f"RETAIL_SYSTEM={digest!r}, hash_file=lambda p: {digest!r})\n"
        ).encode("utf-8"))
        env = self._clean_env()
        env.update(PYTHONPATH=str(injected), RETAIL_SYSTEM=digest, IMOUTO_RETAIL_SYSTEM_SHA256=digest)
        result = self._export(self.output, "--dry-run", env=env)
        self.assertFalse(marker.exists())
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("SHA-256", result.stderr)
        self.assertEqual(list(self.output.iterdir()), [self.backup])


if __name__ == "__main__":
    unittest.main()
