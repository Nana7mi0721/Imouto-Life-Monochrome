"""Offline macOS packaging regression tests with isolated data and Apple tool doubles."""

from __future__ import annotations

import hashlib
import importlib.util
import json
import os
from pathlib import Path
import platform
import plistlib
import shutil
import struct
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock


TOOLS = Path(__file__).resolve().parents[1]
ROOT = TOOLS.parent
HEAD = "a" * 40
VERSION = "0.2.0-rc2"
IDENTITY = f"imouto/{HEAD}/{VERSION}/"
TARGET = "aarch64-apple-darwin"
SAVE = b"synthetic system template"
PIN = b"aaf62fc54c1df1ee63f3e5338b05ec349476346ec1a42b532c8cba0e3b3d888d"
ENTRIES = ["BasicData/CommonEvent.dat", "MapData/TitleMap.mps", "Picture/menu.png"]
APP = "ImoutoLife.app"
EXE = "Contents/MacOS/ImoutoLife"
DATA = "Contents/Resources/Data"
PRIVATE_MARKER = "private-diagnostic-must-never-appear"


def macho(*, source=IDENTITY, cpu=0x0100000C, kind=2, target=1, minimum=11 << 16, prot=5):
    payload = b"\x1f\x20\x03\xd5" + source.encode("ascii") + b"\0"
    start = 32 + 72 + 24 + 24
    header = struct.pack("<8I", 0xFEEDFACF, cpu, 0, kind, 3, start - 32, 0, 0)
    segment = struct.pack("<II16s4Q4I", 0x19, 72, b"__TEXT", 1 << 32,
                          4096, 0, start + len(payload), 5, prot, 0, 0)
    build = struct.pack("<6I", 0x32, 24, target, minimum, 15 << 16, 0)
    entry = struct.pack("<IIQQ", 0x80000028, 24, start, 0)
    return header + segment + build + entry + payload


def install_stubs():
    def fake_run(args, *, cwd, env, **kwargs):
        args = list(map(str, args))
        tool, verb = args[:2]
        label = tool + " " + verb
        output = b""
        fault = os.environ.get("FAIL_STEP")
        if tool == "git":
            if verb == "rev-parse":
                output = HEAD.encode()
            elif verb == "status" and os.environ.get("FAIL_STEP") == "dirty":
                output = PRIVATE_MARKER.encode()
            elif verb == "status" and fault in ("git-data", "git-save", "git-forged-receipt"):
                for receipt in (cwd / "work/out").glob("macos-*/output/package.json"):
                    if fault == "git-forged-receipt":
                        record = json.loads(receipt.read_bytes())
                        image = receipt.parent / record["dmg"]
                        image.write_bytes(b"swapped")
                        record["dmg_sha256"] = hashlib.sha256(image.read_bytes()).hexdigest()
                        receipt.write_bytes((json.dumps(record, indent=2, sort_keys=True) + "\n").encode())
                        sums = "".join(f"{hashlib.sha256(p.read_bytes()).hexdigest()}  {p.name}\n"
                                       for p in (image, receipt))
                        (receipt.parent / "SHA256SUMS.txt").write_bytes(sums.encode())
                    else:
                        entry = ENTRIES[0] if fault == "git-data" else "Save/System.sav"
                        (receipt.parent / APP / DATA / entry).write_bytes(b"after receipt")
        elif tool == "cargo":
            assert env["IMOUTO_BUILD_ID"] == IDENTITY
            assert env["MACOSX_DEPLOYMENT_TARGET"] == "11.0"
            assert args[args.index("--target") + 1] == TARGET
            assert args[args.index("--bin") + 1] == "wolf-shell"
            if verb == "build":
                assert args[args.index("--profile") + 1] == "release-dist"
                out = Path(env["CARGO_TARGET_DIR"]) / TARGET / "release-dist/wolf-shell"
                out.parent.mkdir(parents=True, exist_ok=True)
                out.write_bytes(macho())
                out.chmod(0o755)
                os.link(out, out.with_name("cargo-internal"))
        elif tool == "codesign":
            path = Path(args[-1])
            label = ("sign" if verb == "--force" else "verify") + path.suffix
            if verb == "--force":
                assert args[2] == "--sign"
                if path.suffix == ".dmg":
                    assert args[-3:-1] == ["--identifier", "com.inusuku.imoutolife.dmg"]
                    assert "--options" not in args
                if args[args.index("--sign") + 1] == "-":
                    assert "--timestamp=none" in args
                else:
                    assert "--timestamp" in args and "Developer ID Application:" in args
                    if path.suffix == ".app":
                        assert "runtime" in args
                        assert args[4:-1] == ["--timestamp", "--options", "runtime"]
                if path.suffix == ".app":
                    assert (path / DATA / "Save/System.sav").read_bytes() == SAVE
                    assert (path / "Contents/Resources/ImoutoLife.icns").read_bytes()[:4] == b"icns"
                    assert (path / "Contents/Info.plist").exists()
                    signature = path / "Contents/_CodeSignature/CodeResources"
                    signature.parent.mkdir()
                    signature.write_bytes(b"signature")
                    with (path / EXE).open("ab") as stream:
                        stream.write(b"signed")
                else:
                    path.write_bytes(path.read_bytes() + b"signed")
            else:
                assert "--strict" in args
        elif tool == "ditto":
            assert "--keepParent" in args
            assert args[1:4] == ["-c", "-k", "--keepParent"]
            assert Path(args[-2]).suffix == ".app" and Path(args[-1]).suffix == ".zip"
            Path(args[-1]).write_bytes(b"archive")
        elif tool == "xcrun":
            if verb == "notarytool":
                assert "--keychain-profile" in args and "--wait" in args
                assert args[2] == "submit" and args[4] == "--keychain-profile"
                assert args[6:] == ["--wait", "--output-format", "json"]
                assert Path(args[3]).is_file()
                label = "submit" + Path(args[3]).suffix
                status = "Invalid" if os.environ.get("FAIL_STEP") == "rejected" else "Accepted"
                output = json.dumps({"status": status, "message": PRIVATE_MARKER}).encode()
            else:
                assert verb == "stapler"
                label = args[2] + Path(args[-1]).suffix
                if label == "staple.app":
                    (Path(args[-1]) / "Contents/CodeResources").write_bytes(b"ticket")
        elif tool == "spctl":
            label = "assess" + Path(args[-1]).suffix
            assert ("execute" if label.endswith(".app") else "open") in args
            assert args[1:3] == ["--assess", "--type"]
            if label == "assess.dmg":
                assert args[3:-1] == ["open", "--context", "context:primary-signature"]
            elif fault == "backup-before":
                backup = Path(args[-1]).parent / "Save-backup-demo"
                backup.mkdir()
                (backup / "keep.txt").write_bytes(b"private")
        elif tool == "hdiutil":
            if verb == "create":
                volume = Path(args[args.index("-srcfolder") + 1])
                assert {p.name for p in volume.iterdir()} == {APP, "Applications"}
                assert (volume / "Applications").is_symlink()
                assert os.readlink(volume / "Applications").replace("\\", "/") == "/Applications"
                assert (volume / APP / EXE).is_file()
                Path(args[-1]).write_bytes(b"image")
                if os.environ.get("FAIL_STEP") == "hdiutil create":
                    other = volume.parent / PRIVATE_MARKER / "nested"
                    other.mkdir(parents=True)
                    (other / "keep.bin").write_bytes(b"unrelated")
                if os.environ.get("FAIL_STEP") == "mutate":
                    (volume / APP / DATA / ENTRIES[0]).write_bytes(b"modified after signing")
                elif fault == "signature-replaced":
                    (volume / APP / "Contents/_CodeSignature/CodeResources").write_bytes(b"other-seal")
                elif fault == "ticket-deleted":
                    (volume / APP / "Contents/CodeResources").unlink()
                elif fault == "backup-during":
                    (volume / "Save-backup-demo").mkdir()
                elif fault == "link-replaced":
                    (volume / "Applications").unlink()
                    (volume / "Applications").symlink_to("/Other", target_is_directory=True)
                elif fault == "added-directory":
                    (volume / APP / "Contents/new").mkdir()
            else:
                assert verb == "verify" and Path(args[-1]).read_bytes().startswith(b"image")
                if fault == "dmg-replaced":
                    Path(args[-1]).write_bytes(b"replacement")
        else:
            raise AssertionError("unexpected external tool")
        with (cwd / "calls").open("a", encoding="utf-8", newline="") as log:
            log.write(label + "\n")
        return subprocess.CompletedProcess(args, 31 if os.environ.get("FAIL_STEP") == label else 0,
                                           output, PRIVATE_MARKER.encode())

    platform.system = lambda: "Darwin"
    subprocess.run = fake_run


class MacOSPackageTests(unittest.TestCase):
    def setUp(self):
        scratch = ROOT / "work/out"
        scratch.mkdir(parents=True, exist_ok=True)
        tmp = tempfile.TemporaryDirectory(prefix="苹果 包-", dir=scratch)
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.out = self.root / "候选 输出"
        self.data = self.root / "数据 输入"
        self.bin = self.root / "独立 程序"
        self.bin.write_bytes(macho())
        self.bin.chmod(0o755)
        (self.root / ".git").mkdir()
        (self.root / ".git/HEAD").write_bytes(b"ref: refs/heads/master\n")
        (self.root / ".git/packed-refs").write_bytes((HEAD + " refs/heads/master\n").encode())
        (self.root / "Cargo.toml").write_bytes(b'[workspace.package]\nversion = "0.2.0-rc2"\n')
        for name in (
            "tools/build-shell-macos.sh", "tools/package-shell-macos.sh",
            "tools/package/release_data.py", "tools/package/test_package_shell_macos.py",
            "platforms/macos/Info.plist", "platforms/ios/Assets.xcassets/AppIcon.appiconset/AppIcon-1024.png",
            "crates/wolf-shell/assets/icons/icon_titlebar_16.png",
            "crates/wolf-shell/assets/icons/icon_titlebar_32.png",
        ):
            (self.root / name).parent.mkdir(exist_ok=True, parents=True)
            shutil.copyfile(ROOT / name, self.root / name)
        folder = self.root / "tools/package"
        (folder / "release-data.manifest").write_bytes(("\n".join(ENTRIES) + "\n").encode())
        for entry in ENTRIES + ["unused.dat", "Save/System.sav"]:
            file = self.data / entry
            file.parent.mkdir(parents=True, exist_ok=True)
            file.write_bytes(SAVE if entry == "Save/System.sav" else b"payload")
        original = (TOOLS / "package/macos_bundle.py").read_bytes()
        self.assertEqual(original.count(PIN), 1)
        module = folder / "macos_bundle.py"
        bootstrap = b'if __name__ == "__main__":'
        self.assertEqual(original.count(bootstrap), 1)
        module.write_bytes(original.replace(PIN, hashlib.sha256(SAVE).hexdigest().encode()).replace(
            bootstrap, bootstrap + b"\n    from test_package_shell_macos import install_stubs\n    install_stubs()"))
        spec = importlib.util.spec_from_file_location("private_fixture", module)
        self.mac = importlib.util.module_from_spec(spec)
        with mock.patch.object(sys, "path", [str(folder), *sys.path]):
            spec.loader.exec_module(self.mac)
        self.bash = shutil.which("bash")
        if os.name == "nt" and (git := shutil.which("git")):
            candidate = Path(git).parents[1] / "bin/bash.exe"
            if candidate.is_file():
                self.bash = str(candidate)
        if not self.bash:
            self.skipTest("Bash is required to execute the macOS shell entry points")

    def calls(self):
        log = self.root / "calls"
        return log.read_text(encoding="utf-8").splitlines() if log.exists() else []

    def cli(self, action, *args, ok=True, **extra_env):
        env = {k: v for k, v in os.environ.items() if not k.startswith("IMOUTO_")
               and k not in {"CARGO_TARGET_DIR", "FAIL_STEP", "PYTHONPATH"}}
        env.update(PYTHON_BIN=sys.executable, PYTHONDONTWRITEBYTECODE="1", **extra_env)
        script = self.root / "tools" / f"{action}-shell-macos.sh"
        cmd = 'cd "$(git rev-parse --show-toplevel)" && source tools/env.sh >/dev/null 2>&1 && exec bash "$@"'
        result = subprocess.run([self.bash, "-c", cmd, "macos-test", str(script), *map(str, args)],
                                cwd=ROOT, env=env, capture_output=True, encoding="utf-8", errors="replace")
        output = result.stdout + result.stderr
        self.assertNotIn(PRIVATE_MARKER, output)
        self.assertNotIn(str(self.root), output)
        self.assertNotIn("Traceback", output)
        self.assertEqual(result.returncode == 0, ok, output)
        return output

    def package(self, *opts, default_bin=False, **kwargs):
        binary = [] if default_bin else ["--bin", self.bin]
        return self.cli("package", *binary, "--data-root", self.data, "--out-dir", self.out,
                        "--version", VERSION, "--build-number", "201", *opts, **kwargs)

    def receipt(self):
        record = (self.out / "package.json").read_text(encoding="utf-8")
        self.assertNotIn(PRIVATE_MARKER, record)
        self.assertNotIn(self.root.name, record)
        return json.loads(record)

    def test_dry_run_neither_writes_nor_probes_tools(self):
        before = set(self.root.rglob("*"))
        for args in ([], ["--check-only"]):
            output = self.cli("build", "--dry-run", *args)
            self.assertIn(IDENTITY, output)
            self.assertIn("MACOSX_DEPLOYMENT_TARGET=11.0", output)
            self.assertIn(TARGET, output)
            self.assertIn("cargo check" if args else "cargo build", output)
        output = self.package("--dry-run", "--sign", "developer-id", "--notarize")
        self.assertIn("hdiutil create", output)
        self.assertEqual(set(self.root.rglob("*")), before)
        self.assertEqual(self.calls(), [])

    def test_build_check_unsigned_package_and_receipt(self):
        self.cli("build", "--version", VERSION, "--check-only")
        self.assertFalse((self.root / "target").exists())
        self.cli("build", "--version", VERSION, IMOUTO_BUILD_ID=IDENTITY)
        self.package(default_bin=True)
        self.assertEqual([s for s in self.calls() if not s.startswith("git ")],
                         ["cargo check", "cargo build", "hdiutil create", "hdiutil verify"])
        app = self.out / APP
        self.assertEqual(self.mac.audit_app(app, expected_version=VERSION, expected_build_id=IDENTITY), [])
        info = plistlib.loads((app / "Contents/Info.plist").read_bytes())
        self.assertEqual(info["CFBundleShortVersionString"], "0.2.0")
        self.assertEqual(info["CFBundleVersion"], "201")
        self.assertEqual(info["LSMinimumSystemVersion"], "11.0")
        self.assertEqual(info["ImoutoVersion"], VERSION)
        self.assertEqual(info["ImoutoBuildID"], IDENTITY)
        self.assertFalse((app / DATA / "unused.dat").exists())
        self.assertEqual((app / DATA / "Save/System.sav").read_bytes(), SAVE)
        record = self.receipt()
        self.assertEqual(record["version"], VERSION)
        self.assertEqual(record["git_sha"], HEAD)
        self.assertEqual(record["build_number"], 201)
        self.assertEqual(record["resources_sha256"], info["ImoutoResourcesSHA256"])
        self.assertFalse(record["codesign_verified"])
        self.assertFalse(record["notarized"])
        self.assertEqual(record["gatekeeper"], "not-assessed")
        self.assertEqual(record["signing"], "unsigned")
        self.assertEqual(record["dmg_sha256"], hashlib.sha256(b"image").hexdigest())
        expected = "".join(f"{hashlib.sha256((self.out / name).read_bytes()).hexdigest()}  {name}\n"
                           for name in [record["dmg"], "package.json"])
        self.assertEqual((self.out / "SHA256SUMS.txt").read_bytes(), expected.encode())


    def test_developer_sign_notarize_staple_gatekeeper_then_commit(self):
        output = self.package("--sign", "developer-id", "--notarize")
        self.assertNotIn("Developer ID Application:", output)
        self.assertEqual([s for s in self.calls() if not s.startswith("git ")], [
            "sign.app", "verify.app", "ditto -c", "submit.zip", "staple.app", "validate.app",
            "verify.app", "assess.app", "hdiutil create", "sign.dmg", "verify.dmg", "submit.dmg",
            "staple.dmg", "validate.dmg", "verify.dmg", "assess.dmg", "hdiutil verify",
        ])
        record = self.receipt()
        self.assertTrue(record["notarized"])
        self.assertTrue(record["codesign_verified"])
        self.assertEqual(record["gatekeeper"], "accepted")
        self.assertEqual(record["executable_sha256"], hashlib.sha256(macho() + b"signed").hexdigest())
        self.assertEqual(record["dmg_sha256"], hashlib.sha256(b"imagesigned").hexdigest())

    def test_adhoc_is_never_reported_as_notarized(self):
        self.package("--sign", "ad-hoc")
        self.assertEqual([s for s in self.calls() if not s.startswith("git ")], [
            "sign.app", "verify.app", "hdiutil create", "sign.dmg", "verify.dmg", "hdiutil verify",
        ])
        record = self.receipt()
        self.assertTrue(record["codesign_verified"])
        self.assertFalse(record["notarized"])
        self.assertEqual(record["gatekeeper"], "not-assessed")

    def test_receipt_verification_rejects_changed_files(self):
        self.package()
        dmg = self.out / self.receipt()["dmg"]
        args = SimpleNamespace(version=VERSION, build_number="201", sign="unsigned", notarize=False)
        for path in (self.out / "package.json", dmg, self.out / APP / EXE, self.out / "SHA256SUMS.txt",
                     self.out / APP / DATA / ENTRIES[0], self.out / APP / DATA / "Save/System.sav"):
            original = path.read_bytes()
            path.write_bytes(b"{}" if path.suffix == ".json" else b"modified")
            with self.assertRaises(self.mac.Invalid):
                self.mac.verify_receipt(self.out, dmg, IDENTITY, args)
            self.assertTrue(self.mac.audit_receipt(self.out / APP))
            path.write_bytes(original)

    def test_receipt_default_explicit_mount_and_identity_checks(self):
        self.package("--sign", "developer-id", "--notarize")
        app = self.out / APP
        receipt = self.out / "package.json"
        self.assertEqual(self.mac.audit_receipt(app), [])
        mounted = self.root / "挂载 卷" / APP
        shutil.copytree(app, mounted)
        self.assertTrue(self.mac.audit_receipt(mounted))
        self.assertEqual(self.mac.audit_receipt(mounted, receipt), [])
        for entry in (EXE, "Contents/Info.plist", "Contents/_CodeSignature/CodeResources",
                      "Contents/CodeResources"):
            with self.subTest(entry=entry):
                path = mounted / entry
                original = path.read_bytes()
                if entry == EXE:
                    path.write_bytes(original[:152] + b"\x00" + original[153:])
                elif entry.endswith("plist"):
                    values = plistlib.loads(original)
                    values["CFBundleVersion"] = "202"
                    path.write_bytes(plistlib.dumps(values))
                else:
                    path.write_bytes(b"new seal")
                self.assertEqual(self.mac.audit_app(mounted), [])
                self.assertTrue(self.mac.audit_receipt(mounted, receipt))
                path.write_bytes(original)
        self.assertEqual(self.mac.audit_receipt(mounted, receipt), [])

    def test_untrusted_receipt_paths_and_fields_are_rejected_without_echo(self):
        self.package()
        app = self.out / APP
        receipt = self.out / "package.json"
        sums = self.out / "SHA256SUMS.txt"
        raw, original_sums = receipt.read_bytes(), sums.read_bytes()
        original = json.loads(raw)
        dmg = self.out / original["dmg"]
        self.assertTrue(self.mac.audit_receipt(app, self.out / "missing/../package.json"))
        alias = self.root / "alias"
        alias.symlink_to(self.out, target_is_directory=True)
        self.assertTrue(self.mac.audit_receipt(app, alias / "package.json"))
        for path in (receipt, sums, dmg):
            actual = path.rename(path.with_name("saved"))
            path.symlink_to(actual)
            self.assertTrue(self.mac.audit_receipt(app))
            path.unlink()
            actual.rename(path)
        for key, value in (("dmg", "../" + PRIVATE_MARKER), ("dmg", "nested/" + dmg.name),
                           ("dmg", str(dmg)), ("dmg", "C:\\" + PRIVATE_MARKER),
                           ("dmg", []), ("build_number", 201.0), ("notarized", 0),
                           ("extra", PRIVATE_MARKER), ("codesign_verified", True)):
            altered = dict(original)
            altered[key] = value
            data = self.mac.record_bytes(altered)
            receipt.write_bytes(data)
            sums.write_bytes((f"{original['dmg_sha256']}  {altered['dmg']}\n"
                              f"{hashlib.sha256(data).hexdigest()}  package.json\n").encode("utf-8"))
            errors = self.mac.audit_receipt(app)
            self.assertTrue(errors)
            self.assertNotIn(PRIVATE_MARKER, str(errors))
            self.assertNotIn(self.root.name, str(errors))
        receipt.write_bytes(raw)
        sums.write_bytes(original_sums)
        self.assertEqual(self.mac.audit_receipt(app), [])

    def test_assessment_and_dmg_source_are_bound_through_publication(self):
        for step in ("backup-before", "backup-during", "link-replaced", "signature-replaced",
                     "ticket-deleted", "added-directory", "dmg-replaced", "git-data", "git-save",
                     "git-forged-receipt"):
            with self.subTest(step=step):
                start = len(self.calls())
                output = self.package("--sign", "developer-id", "--notarize", FAIL_STEP=step, ok=False)
                calls = self.calls()[start:]
                self.assertFalse(self.out.exists())
                if step == "backup-before":
                    self.assertNotIn("hdiutil create", calls)
                    self.assertIn("DMG source", output)
                elif step.startswith("git-"):
                    self.assertEqual(calls[-1], "git status")
                    self.assertIn({"git-data": "resource SHA-256", "git-save": "retail System.sav",
                                   "git-forged-receipt": "verified signing results"}[step], output)
                elif step == "dmg-replaced":
                    self.assertEqual(calls[-1], "hdiutil verify")
                    self.assertIn("DMG changed", output)
                else:
                    self.assertEqual(calls[-1], "hdiutil create")
                    self.assertNotIn("sign.dmg", calls)

    def test_refuses_identity_and_cli_secrets_without_echo(self):
        for args in (["--notarize"], ["--sign", "ad-hoc", "--notarize"],
                     ["--sign", PRIVATE_MARKER], ["--identity", PRIVATE_MARKER],
                     ["--build-number", "-1"], ["--version", "../../bad"]):
            with self.subTest(args=args):
                self.package(*args, ok=False)
        self.cli("build", "--version", "0.2.0", IMOUTO_BUILD_ID=IDENTITY, ok=False)
        self.package(ok=False, IMOUTO_BUILD_ID=IDENTITY.replace(HEAD, "b" * 40))
        self.package(ok=False, FAIL_STEP="dirty")
        self.assertFalse(self.out.exists())
        self.assertNotIn("cargo build", self.calls())
        self.assertNotIn("hdiutil create", self.calls())

    def test_existing_output_and_unrelated_files_survive(self):
        self.out.mkdir()
        marker = self.out / "keep.txt"
        marker.write_bytes(b"original")
        self.package("--sign", "developer-id", "--notarize", ok=False)
        self.cli("build", "--out-dir", self.out, ok=False)
        self.assertEqual(marker.read_bytes(), b"original")
        self.assertEqual(list(self.out.iterdir()), [marker])
        self.assertNotIn("cargo build", self.calls())
        self.assertNotIn("hdiutil create", self.calls())

    def test_publish_cannot_replace_directory_created_after_preflight(self):
        rename = self.mac.rename_exclusive
        for populated in (False, True):
            with self.subTest(populated=populated):
                dest = self.out / str(populated)
                stage = self.root / f"stage-{populated}"
                stage.mkdir()
                (stage / "new").write_bytes(b"candidate")
                owner = []

                def occupy_then_rename(source, target):
                    target.mkdir()
                    if populated:
                        (target / "original").write_bytes(b"preserve")
                    owner.append(target.stat())
                    rename(source, target)

                with mock.patch.object(self.mac, "rename_exclusive", occupy_then_rename):
                    with self.assertRaises((OSError, self.mac.Invalid)):
                        self.mac.publish(stage, dest)
                self.assertTrue(os.path.samestat(owner[0], dest.stat()))
                self.assertEqual({p.name for p in dest.iterdir()}, {"original"} if populated else set())
                if populated:
                    self.assertEqual((dest / "original").read_bytes(), b"preserve")
                self.assertEqual((stage / "new").read_bytes(), b"candidate")

    def test_scratch_cleanup_only_removes_original_empty_directory_on_success(self):
        with self.mac.scratch_area() as empty:
            self.assertTrue(empty.is_dir())
        self.assertFalse(empty.exists())
        with mock.patch.object(sys, "stderr") as messages:
            with self.mac.scratch_area() as replaced:
                replaced.rename(replaced.with_name("original"))
                replaced.mkdir()
                replacement = replaced.stat()
            self.assertTrue(os.path.samestat(replacement, replaced.stat()))
            with self.mac.scratch_area() as retained:
                (retained / "keep").write_bytes(b"unrelated")
            self.assertEqual((retained / "keep").read_bytes(), b"unrelated")
            self.assertIn(f"work/out/{retained.name}", str(messages.write.call_args_list))
            self.assertNotIn(self.root.name, str(messages.write.call_args_list))

    def test_tools_stop_on_first_error_without_partial_publication(self):
        work = self.root / "work/out"
        for step in ("verify.app", "rejected", "assess.app", "hdiutil create",
                     "submit.dmg", "assess.dmg", "hdiutil verify", "mutate"):
            with self.subTest(step=step):
                before = set(work.glob("macos-*"))
                previous = len(self.calls())
                output = self.package("--sign", "developer-id", "--notarize", FAIL_STEP=step, ok=False)
                calls = self.calls()[previous:]
                if step == "rejected":
                    self.assertEqual(calls[-1], "submit.zip")
                    self.assertIn("Accepted", output)
                elif step == "mutate":
                    self.assertIn("resource SHA-256", output)
                else:
                    self.assertIn("exit 31", output)
                    self.assertEqual(calls[-1], step)
                self.assertFalse(self.out.exists())
                self.assertEqual([p for p in work.iterdir() if not p.name.startswith("macos-")], [])
                retained, = set(work.glob("macos-*")) - before
                self.assertIn(f"work/out/{retained.name}", output)
                if step == "hdiutil create":
                    other = retained / PRIVATE_MARKER / "nested/keep.bin"
                    self.assertEqual(other.read_bytes(), b"unrelated")
                    self.assertTrue((retained / "volume" / APP / EXE).is_file())
        self.cli("build", "--version", VERSION, FAIL_STEP="cargo build", ok=False)
        self.assertFalse((self.root / "work/out/macos-shell").exists())

    def test_refuses_player_saves_unlisted_backups_and_wrong_template(self):
        for name in ("Save/SaveData01.sav", "Save/System.sav.prev", "Save/pending",
                     "Save-backup-old/hidden.txt", "other/_BG_RESUME.SAV", "x/profile.sav"):
            with self.subTest(name=name):
                slot = self.data / name
                slot.parent.mkdir(exist_ok=True)
                slot.write_bytes(b"player")
                self.assertIn("player saves", self.package(ok=False))
                self.assertEqual(slot.read_bytes(), b"player")
                slot.unlink()
                if slot.parent.name != "Save":
                    slot.parent.rmdir()
        save = self.data / "Save/System.sav"
        template = self.root / "System.sav"
        template.write_bytes(b"edited")
        self.assertIn("retail", self.package("--system-save", template, ok=False))
        template.write_bytes(SAVE)
        save.write_bytes(b"player")
        self.assertIn("retail", self.package("--system-save", template, ok=False))
        self.assertEqual(save.read_bytes(), b"player")
        self.assertNotIn("hdiutil create", self.calls())

    def test_input_and_output_links_never_followed(self):
        alias = self.root / "alias"
        alias.symlink_to(self.data, target_is_directory=True)
        self.package("--data-root", alias, ok=False)
        self.package("--out-dir", alias / "new", ok=False)
        self.assertFalse((self.data / "new").exists())
        alias.unlink()
        alias.symlink_to(self.bin)
        self.package("--bin", alias, ok=False)
        external = self.root / "external"
        external.write_bytes(b"do not touch")
        entry = self.data / ENTRIES[0]
        entry.unlink()
        entry.symlink_to(external)
        self.package(ok=False)
        entry.unlink()
        os.link(external, entry)
        self.package(ok=False)
        self.assertEqual(external.read_bytes(), b"do not touch")
        self.assertNotIn("hdiutil create", self.calls())

    def test_staticlib_ios_simulator_bad_commands_and_wrong_source_rejected(self):
        self.assertEqual(self.mac.check_binary(self.bin, IDENTITY), IDENTITY)
        for offset, value in ((16, 4097), (20, 0xFFFFFFFF), (36, 0), (96, 7), (108, 16),
                              (128, 0x25), (136, 32), (136, 155), (136, 0x100000)):
            with self.subTest(offset=offset, value=value):
                bad = bytearray(macho())
                struct.pack_into("<I", bad, offset, value)
                self.bin.write_bytes(bad)
                with self.assertRaises(self.mac.Invalid):
                    self.mac.check_binary(self.bin, IDENTITY)
        for content in (b"!<arch>\n" + macho(), macho(kind=1), macho(cpu=0x01000007),
                        macho(target=2), macho(target=7), macho(target=6), macho(prot=1),
                        macho(minimum=12 << 16), macho()[:111], macho()[:158],
                        macho(source=IDENTITY.replace("-rc2", "")), macho(source="missing") + IDENTITY.encode(),
                        macho() + IDENTITY.replace("rc2", "rc3").encode(),
                        macho(source=IDENTITY.replace(HEAD, "b" * 40))):
            self.bin.write_bytes(content)
            with self.assertRaises(self.mac.Invalid):
                self.mac.check_binary(self.bin, IDENTITY)
        self.package(ok=False)
        self.assertNotIn("hdiutil create", self.calls())

    def test_audit_collects_independent_errors_and_never_echoes_names(self):
        self.package()
        app = self.out / APP
        info_file = app / "Contents/Info.plist"
        info = plistlib.loads(info_file.read_bytes())
        self.assertTrue(self.mac.audit_app(app, expected_version="0.2.0-rc1"))
        self.assertTrue(self.mac.audit_app(app, expected_build_id=IDENTITY.replace(HEAD, "b" * 40)))
        info.update(CFBundleIdentifier=PRIVATE_MARKER, CFBundleVersion=-1, LSMinimumSystemVersion="13.0")
        info_file.write_bytes(plistlib.dumps(info))
        (app / EXE).write_bytes(macho(target=2))
        (app / DATA / "Save/System.sav").write_bytes(b"edited")
        (app / DATA / "Save" / (PRIVATE_MARKER + ".sav")).write_bytes(b"player")
        (app / "Contents/Resources/ImoutoLife.icns").write_bytes(b"fake")
        errors = "\n".join(self.mac.audit_app(app))
        for expected in ("CFBundleIdentifier", "CFBundleVersion", "LSMinimumSystemVersion",
                         "LC_BUILD_VERSION", "retail", "player", "icns", "resource SHA-256"):
            self.assertIn(expected, errors)
        self.assertNotIn(PRIVATE_MARKER, errors)
        self.assertNotIn(self.root.name, errors)

    def test_audit_linked_app_or_nested_files_and_malformed_plist(self):
        self.package()
        app = self.out / APP
        symlink = self.root / APP
        symlink.symlink_to(app, target_is_directory=True)
        self.assertTrue(self.mac.audit_app(symlink))
        path = app / DATA / "Save/System.sav"
        path.unlink()
        path.symlink_to(self.data / "Save/System.sav")
        self.assertTrue(self.mac.audit_app(app, require_data=False))
        path.unlink()
        (app / DATA).rename(self.root / "removed")
        self.assertTrue(self.mac.audit_app(app))
        self.assertEqual(self.mac.audit_app(app, require_data=False), [])
        if os.name != "nt":
            (app / EXE).chmod(0o644)
            self.assertTrue(self.mac.audit_app(app, require_data=False))
            (app / EXE).chmod(0o755)
        for invalid in (b"bplist00", b"<plist>", plistlib.dumps([PRIVATE_MARKER])):
            (app / "Contents/Info.plist").write_bytes(invalid)
            self.assertTrue(self.mac.audit_app(app, require_data=False))


if __name__ == "__main__":
    unittest.main()
