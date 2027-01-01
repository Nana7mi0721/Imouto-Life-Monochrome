"""Tests for desktop artifact specifications and audit argument wiring."""

from __future__ import annotations

import contextlib
import hashlib
import io
import json
from pathlib import Path
import struct
import subprocess
import tempfile
import unittest
import zipfile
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
                f"dist/{VERSION}/linux/ImoutoLife-{VERSION}-shell-linux-x86_64.AppImage",
                f"dist/{VERSION}/linux/ImoutoLife-{VERSION}-shell-linux-x86_64.tar.gz",
                f"dist/{VERSION}/linux/package.json",
                f"dist/{VERSION}/linux/SHA256SUMS.txt",
            },
        )
        mac_specs = artifact_verify.archive_specs(
            "macos", VERSION, repo_root=self.root, macos_sign="ad-hoc", macos_build_number="202",
        )
        mac_paths = {spec.path.relative_to(self.root).as_posix() for spec in mac_specs}
        self.assertIn(f"dist/{VERSION}/macos/ImoutoLife.app", mac_paths)
        self.assertIn(
            f"dist/{VERSION}/macos/ImoutoLife-{VERSION}-shell-macos-arm64-ad-hoc.dmg",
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

    @staticmethod
    def _make_elf_aarch64() -> bytes:
        hdr = bytearray(64)
        hdr[0:4] = b"\x7fELF"
        hdr[4] = 2
        hdr[5] = 1
        hdr[6] = 1
        struct.pack_into("<H", hdr, 18, 183)
        return bytes(hdr)

    def _write_ohos_hap(
        self,
        hap_path: Path,
        *,
        orientation: str = "auto_rotation_landscape",
        main_element: str | None = "EntryAbility",
        extra_abilities: list[dict[str, str]] | None = None,
        system_sav: bytes = b"retail-system",
        stamp_override: bytes | None = None,
        extra_entries: dict[str, bytes] | None = None,
        omit: set[str] | None = None,
    ) -> None:
        omit = omit or set()
        data_files = {
            "BasicData/CommonEvent.dat": b"common",
            "Save/System.sav": system_sav,
            "media.pak": b"PAK",
        }
        sorted_rels = sorted(data_files)
        manifest = ("\n".join(sorted_rels) + "\n").encode("utf-8")
        digest = hashlib.sha256()
        for rel in sorted_rels:
            digest.update(rel.encode("utf-8"))
            digest.update(b"\0")
            digest.update(data_files[rel])
            digest.update(b"\0")
        stamp = stamp_override if stamp_override is not None else (digest.hexdigest() + "\n").encode("utf-8")
        abilities: list[dict[str, str]] = [{"name": "EntryAbility", "orientation": orientation}]
        if extra_abilities:
            abilities.extend(extra_abilities)
        module_body: dict[str, object] = {"abilities": abilities}
        if main_element is not None:
            module_body["mainElement"] = main_element
        module_json = json.dumps({"module": module_body}).encode("utf-8")
        entries = {
            "libs/arm64-v8a/libwolf_shell.so": self._make_elf_aarch64(),
            "module.json": module_json,
            "resources/rawfile/wolf_data/_wolf_manifest.txt": manifest,
            "resources/rawfile/wolf_data/_wolf_stamp.txt": stamp,
        }
        for rel, body in data_files.items():
            entries[f"resources/rawfile/wolf_data/{rel}"] = body
        if extra_entries:
            entries.update(extra_entries)
        with zipfile.ZipFile(hap_path, "w") as zf:
            for arcname, body in entries.items():
                if arcname not in omit:
                    zf.writestr(arcname, body)

    def test_ohos_shell_specs_hap_verification_and_audit_wiring(self) -> None:
        self.assertEqual(
            artifact_verify.RETAIL_SYSTEM_SAV_SHA256,
            "aaf62fc54c1df1ee63f3e5338b05ec349476346ec1a42b532c8cba0e3b3d888d",
        )
        for profile in ("ohos", "harmony"):
            specs = artifact_verify.archive_specs(profile, VERSION, repo_root=self.root)
            paths = {spec.path.relative_to(self.root).as_posix() for spec in specs}
            self.assertEqual(
                paths,
                {
                    f"dist/{VERSION}/ohos/ImoutoLife-{VERSION}-shell-ohos-arm64-full-unsigned.hap",
                    f"dist/{VERSION}/ohos/SHA256SUMS.txt",
                },
            )
            self.assertEqual({spec.kind for spec in specs}, {"hap", "checksums"})

        retail_sha = hashlib.sha256(b"retail-system").hexdigest()
        hap_path = (
            self.root
            / f"dist/{VERSION}/ohos/ImoutoLife-{VERSION}-shell-ohos-arm64-full-unsigned.hap"
        )
        hap_path.parent.mkdir(parents=True, exist_ok=True)
        self._write_ohos_hap(hap_path)
        self.assertEqual(artifact_verify.check_magic(hap_path, "hap"), (True, ""))
        with mock.patch.object(artifact_verify, "RETAIL_SYSTEM_SAV_SHA256", retail_sha):
            self.assertEqual(artifact_verify.verify_ohos_hap(hap_path), [])

            sums_path = hap_path.parent / "SHA256SUMS.txt"
            sums_path.write_text(
                f"{artifact_verify.hash_file(hap_path)}  {hap_path.name}\n",
                encoding="utf-8",
            )
            specs = artifact_verify.archive_specs("ohos", VERSION, repo_root=self.root)
            with contextlib.redirect_stdout(io.StringIO()):
                summary = artifact_verify.verify_specs(specs, strict=True, repo_root=self.root)
            self.assertEqual(summary.failed, 0)
            self.assertEqual(summary.hashed, 1)

            bad_stamp = self.root / "bad-stamp.hap"
            self._write_ohos_hap(bad_stamp, stamp_override=(b"f" * 64) + b"\n")
            self.assertTrue(any("digest mismatch" in e for e in artifact_verify.verify_ohos_hap(bad_stamp)))

            bad_orient = self.root / "bad-orient.hap"
            self._write_ohos_hap(bad_orient, orientation="portrait")
            self.assertTrue(any("auto_rotation_landscape" in e for e in artifact_verify.verify_ohos_hap(bad_orient)))

            bad_save = self.root / "bad-save.hap"
            self._write_ohos_hap(
                bad_save,
                extra_entries={"resources/rawfile/wolf_data/Save/SaveData01.sav": b"player"},
            )
            self.assertTrue(any("forbidden save artifact" in e for e in artifact_verify.verify_ohos_hap(bad_save)))

            bad_undeclared = self.root / "bad-undeclared.hap"
            self._write_ohos_hap(
                bad_undeclared,
                extra_entries={"resources/rawfile/wolf_data/extra.dat": b"extra"},
            )
            self.assertTrue(any("undeclared asset" in e for e in artifact_verify.verify_ohos_hap(bad_undeclared)))

        (self.root / "tools").mkdir()
        (self.root / "tools/release_audit.py").write_text("# synthetic\n", encoding="utf-8")
        opts = SimpleNamespace(version=VERSION)
        completed = subprocess.CompletedProcess([], 0, "RELEASE_AUDIT_OK files=2\n", "")
        with mock.patch.object(artifact_verify.subprocess, "run", return_value=completed) as run:
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(
                    artifact_verify.run_release_audit_for_profiles(
                        ("ohos",), opts, strict=True, repo_root=self.root,
                    ),
                    0,
                )
        cmd = run.call_args.args[0]
        self.assertIn("--platform", cmd)
        self.assertIn("ohos-shell", cmd)
        self.assertIn(str(hap_path.parent), cmd)

    def test_ohos_hap_rejects_non_retail_system_sav_and_invalid_main_element_or_portrait(self) -> None:
        retail_sha = hashlib.sha256(b"retail-system").hexdigest()
        with mock.patch.object(artifact_verify, "RETAIL_SYSTEM_SAV_SHA256", retail_sha):
            # a) non-retail System.sav SHA-256 mismatch
            bad_sys = self.root / "non-retail-sys.hap"
            self._write_ohos_hap(bad_sys, system_sav=b"player-modified-system")
            errs = artifact_verify.verify_ohos_hap(bad_sys)
            self.assertTrue(
                any("Save/System.sav" in e and "SHA-256 mismatch" in e for e in errs),
                errs,
            )

            # b1) missing module.mainElement
            missing_main = self.root / "missing-main.hap"
            self._write_ohos_hap(missing_main, main_element=None)
            errs = artifact_verify.verify_ohos_hap(missing_main)
            self.assertTrue(any("missing non-empty module.mainElement" in e for e in errs), errs)

            # b2) dangling module.mainElement
            dangling_main = self.root / "dangling-main.hap"
            self._write_ohos_hap(dangling_main, main_element="NonExistentAbility")
            errs = artifact_verify.verify_ohos_hap(dangling_main)
            self.assertTrue(
                any("mainElement 'NonExistentAbility' not found" in e for e in errs),
                errs,
            )

            # c) main ability not auto_rotation_landscape (even if a secondary ability is)
            bad_main_orient = self.root / "bad-main-orient.hap"
            self._write_ohos_hap(
                bad_main_orient,
                orientation="landscape",
                extra_abilities=[{"name": "AuxAbility", "orientation": "auto_rotation_landscape"}],
            )
            errs = artifact_verify.verify_ohos_hap(bad_main_orient)
            self.assertTrue(
                any("main ability 'EntryAbility' must set orientation='auto_rotation_landscape'" in e for e in errs),
                errs,
            )

            # d) secondary ability declaring portrait orientation
            for portrait_orient in ("portrait", "auto_rotation_portrait"):
                with self.subTest(portrait_orient=portrait_orient):
                    bad_secondary = self.root / f"secondary-{portrait_orient}.hap"
                    self._write_ohos_hap(
                        bad_secondary,
                        orientation="auto_rotation_landscape",
                        extra_abilities=[{"name": "SecondaryAbility", "orientation": portrait_orient}],
                    )
                    errs = artifact_verify.verify_ohos_hap(bad_secondary)
                    self.assertTrue(
                        any("forbidden portrait orientation" in e for e in errs),
                        errs,
                    )
