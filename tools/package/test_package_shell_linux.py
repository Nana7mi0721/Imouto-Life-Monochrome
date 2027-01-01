"""Offline tests with synthetic ELF, SquashFS streams and isolated Linux packaging tools."""

from __future__ import annotations

import contextlib
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import stat
import struct
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest import mock

if __package__:
    from . import linux_bundle as linux
else:
    import linux_bundle as linux


ROOT = Path(__file__).resolve().parents[2]
RENAME_LINUX = linux.rename_exclusive
REAL_RUN = subprocess.run
HEAD = "5" * 40
VERSION = "0.2.0-rc2"
BUILD = f"imouto/{HEAD}/{VERSION}/"
SEED = b"synthetic seed"
MARKER = "private-must-never-appear"
ENTRIES = ["BasicData/CommonEvent.dat", "Picture/中文 空格.png", "Test/empty-title.dat"]
STEM, IMAGE, ARCHIVE = linux.names(BUILD)
PREFIX = 'cd "$(git rev-parse --show-toplevel)" && source tools/env.sh >/dev/null 2>&1 && '
SYNTHETIC_NO_XATTRS = 0x0200
SYNTHETIC_NO_XATTR_TABLE = 0xffffffffffffffff


def elf(stamp=BUILD, runtime=False, versions=(b"GLIBC_2.9", b"GLIBC_2.34")):
    raw = bytearray(0x640)
    base = 0x400000

    def put(off, data):
        raw[off:off + len(data)] = data

    def segment(index, kind, flags, pos, size):
        put(64 + 56 * index, struct.pack("<II6Q", kind, flags, pos, base + pos, base + pos, size, size, 8))

    ident = b"\x7fELF\x02\x01\x01\0" + (b"AI\x02" if runtime else b"")
    put(0, struct.pack("<16sHHIQQQIHHHHHH", ident, 3, 62, 1, base + 0x370, 64, 0x500,
                       0, 64, 56, 1 if runtime else 3, 64, 5, 1))
    segment(0, 1, 5, 0, 0x400)
    names = b"\0.shstrtab\0.rodata\0.digest_md5\0.text\0"
    put(0x440, names)
    put(0x370, b"\x90\xc3")
    for index, (name, start, length) in enumerate(
            [(b".shstrtab", 0x440, len(names)), (b".rodata", 0x380, 128),
             (b".digest_md5", 0x400, 16), (b".text", 0x370, 2)], 1):
        put(0x500 + index * 64, struct.pack("<IIQQQQIIQQ", names.index(name), 3 if index == 1 else 1,
                                           6 if name == b".text" else 2, base + start, start, length, 0, 0, 1, 0))
    if not runtime:
        loader = b"/lib64/ld-linux-x86-64.so.2\0"
        put(0x110, loader)
        segment(1, 3, 4, 0x110, len(loader))
        table = b"\0libc.so.6\0libm.so.6\0" + b"\0".join(versions) + b"\0"
        put(0x240, table)
        dynamic = [(1, 1), (1, table.index(b"libm")), (5, base + 0x240), (10, len(table)),
                   (0x6ffffffe, base + 0x300), (0x6fffffff, 1), (0, 0)]
        segment(2, 2, 4, 0x180, len(dynamic) * 16)
        for idx, pair in enumerate(dynamic):
            put(0x180 + idx * 16, struct.pack("<qQ", *pair))
        put(0x300, struct.pack("<HHIII", 1, 2, 1, 16, 0))
        for idx, version in enumerate(versions):
            put(0x310 + idx * 16, struct.pack("<IHHII", 0, 0, idx + 1, table.index(version), 16 - idx * 16))
        put(0x380, stamp.encode())
    return bytes(raw)


def pseudo(app: Path):
    lines = ["/ D 1 755 0 0"]
    content = bytearray()
    for path in sorted(app.rglob("*")):
        name = path.relative_to(app).as_posix()
        escaped = name.replace(" ", "\\ ")
        if path.is_dir():
            lines.append(f"{escaped} D 1 755 0 0")
        else:
            mode = "755" if name in {"AppRun", "ImoutoLife.desktop", "usr/bin/wolf-shell"} else "644"
            if os.name != "nt":
                assert stat.S_IMODE(path.stat().st_mode) == int(mode, 8)
            body = path.read_bytes()
            lines.append(f"{escaped} R 1 {mode} 0 0 {len(body)} {len(content)} 0")
            content.extend(body)
    return ("\n".join(lines) + "\n#\n# START OF DATA - DO NOT MODIFY\n#\n").encode() + content


def synthetic_image(runtime: bytes, count: int, stream: bytes) -> bytes:
    header = struct.pack("<5I6H8Q", 0x73717368, count, 1, 131072, 0, 6, 17,
                         SYNTHETIC_NO_XATTRS, 1, 4, 0,
                         0, 96 + len(stream), 0, SYNTHETIC_NO_XATTR_TABLE, 97, 99, 0, 0)
    raw = bytearray(runtime + header + stream)
    raw[0x400:0x410] = hashlib.md5(raw, usedforsecurity=False).digest()
    return bytes(raw)


class LinuxTests(unittest.TestCase):
    def setUp(self):
        base = ROOT / "work/out/m15-checks/packaging"
        base.mkdir(parents=True, exist_ok=True)
        scratch = tempfile.TemporaryDirectory(dir=base, prefix="fixture 中文 ")
        self.addCleanup(scratch.cleanup)
        self.root = Path(scratch.name)
        self.work = self.root / "work/out"
        self.work.mkdir(parents=True)
        self.data = self.root / "work/Data"
        self.out = self.work / "result"
        self.tool = self.root / "fake-appimagetool"
        self.tool.write_bytes(b"synthetic local tool")
        self.tool.chmod(0o755)
        self.runtime = self.root / "local-runtime"
        self.runtime.write_bytes(elf(runtime=True))
        self.calls = []
        self.fault = ""
        self.fail_at = ""
        self.inject = lambda: None
        for name in ("Cargo.toml", "platforms/linux/AppRun", "platforms/linux/ImoutoLife.desktop",
                     "crates/wolf-shell/assets/icons/icon_taskbar_48.png"):
            dest = self.root / name
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(ROOT / name, dest)
        (self.root / ".git").mkdir()
        (self.root / ".git/HEAD").write_bytes(HEAD.encode())
        self.manifest = self.root / linux.MANIFEST
        self.manifest.parent.mkdir(parents=True)
        self.manifest.write_bytes(("\n".join(ENTRIES) + "\n").encode())
        for name in ENTRIES + ["not-included.dat", linux.SAVE]:
            path = self.data / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(SEED if name == linux.SAVE else name.encode())
        self.assertEqual(linux.RETAIL_SYSTEM, "aaf62fc54c1df1ee63f3e5338b05ec349476346ec1a42b532c8cba0e3b3d888d")
        env = mock.patch.dict(os.environ, {k: v for k, v in os.environ.items()
                                          if not k.startswith(("IMOUTO_", "APPIMAGETOOL"))}, clear=True)
        patches = [env, mock.patch.multiple(linux, ROOT=self.root, WORK=self.work,
                                            RETAIL_SYSTEM=linux.sha(SEED), native_host=lambda: "2.39"),
                   mock.patch.object(linux.subprocess, "run", side_effect=self.fake_run)]
        if sys.platform != "linux":
            patches.append(mock.patch.object(linux, "rename_exclusive", os.rename))
        for patch in patches:
            patch.start()
            self.addCleanup(patch.stop)
        self.binary = linux.default_binary(BUILD)
        self.options = ["--appimagetool", str(self.tool), "--runtime-file", str(self.runtime),
                        "--out-dir", str(self.out)]
        self.audit_args = dict(expected_build_id=BUILD, expected_version=VERSION, runtime_file=self.runtime)

    def fake_run(self, argv, *, cwd, env, **kwargs):
        args = [str(x) for x in argv]
        label = "appimagetool" if argv[0] == self.tool else args[0]
        if label in ("git", "cargo"):
            label += " " + args[1]
        self.calls.append(label)
        response = b""
        if self.fail_at == label:
            return subprocess.CompletedProcess(argv, 1, MARKER.encode(), MARKER.encode())
        if label == "git rev-parse":
            response = HEAD.encode()
        elif label == "git status":
            self.assertIn("crates", args)
            self.assertIn("platforms/linux", args)
            if self.fault == "dirty":
                response = MARKER.encode()
            self.inject()
        elif label in ("cargo build", "cargo check"):
            self.assertEqual(env["IMOUTO_BUILD_ID"], BUILD)
            self.assertEqual(args[args.index("--target") + 1], "x86_64-unknown-linux-gnu")
            self.assertIn("--locked", args)
            self.assertIn("--offline", args)
            if label == "cargo build":
                self.assertIn("release-dist", args)
                out = Path(env["CARGO_TARGET_DIR"]) / linux.TARGET / "release-dist/wolf-shell"
                (out.parent / "deps").mkdir(parents=True, exist_ok=True)
                out.write_bytes(elf())
                out.chmod(0o755)
                os.link(out, out.parent / "deps/wolf_shell-test")
        elif label == "readelf":
            self.assertIn("--dynamic", args)
            self.assertIn("--version-info", args)
            response = (b"(NEEDED) Shared library: [libc.so.6]\n(NEEDED) Shared library: [libm.so.6]\n"
                        b"Name: GLIBC_2.9\nName: GLIBC_2.34\n")
            if self.fault == "wrong-abi":
                response = response.replace(b"2.34", b"2.33")
        elif label == "desktop-file-validate":
            self.assertEqual(argv[1].name, linux.DESKTOP)
        elif label == "appimagetool":
            self.assertEqual(env["ARCH"], "x86_64")
            self.assertNotIn("VERSION", env)
            self.assertIn("--no-appstream", args)
            self.assertIn("--mksquashfs-opt=-no-xattrs", args)
            self.assertEqual(Path(args[args.index("--runtime-file") + 1]), self.runtime)
            app, out = argv[-2:]
            if self.fault == "empty":
                return subprocess.CompletedProcess(argv, 0, b"", b"")
            if self.fault == "extra":
                (out.parent / "extra").write_bytes(b"unknown")
            if self.fault == "scratch":
                (cwd / "unknown").write_bytes(b"retain on failure")
            if self.fault == "replace":
                cwd.rename(cwd.with_suffix(".replaced"))
                cwd.mkdir()
                (cwd / "unknown").write_bytes(b"retain on failure")
                return subprocess.CompletedProcess(argv, 0, b"", b"")
            stream = pseudo(app)
            if self.fault == "swap":
                stream = stream.replace(SEED, b"x" * len(SEED))
            if self.fault == "mode":
                stream = stream.replace(b"AppRun R 1 755", b"AppRun R 1 644")
            if self.fault == "link":
                stream = stream.replace(b"AppRun R ", b"AppRun L ")
            if self.fault == "stage":
                (app / "AppRun").write_bytes(b"other")
            runtime = self.runtime.read_bytes()
            if self.fault == "runtime":
                runtime = runtime[:0x401] + runtime[0x401:0x420] + b"other" + runtime[0x425:]
            image = synthetic_image(runtime, 1 + len(list(app.rglob("*"))), stream)
            if self.fault == "truncated":
                image = image[:-3]
            out.write_bytes(image)
            out.chmod(0o755)
        elif label == "unsquashfs":
            for option in ("-quiet", "-no-progress", "-strict-errors", "-offset", "-pf"):
                self.assertIn(option, args)
            self.assertEqual(args[args.index("-pf") + 1], "/dev/stdout")
            offset = int(args[args.index("-offset") + 1])
            self.assertEqual(offset, len(elf(runtime=True)))
            response = argv[-1].read_bytes()[offset + 96:]
            if self.fault == "post-check":
                argv[-1].write_bytes(b"substituted")
        else:
            self.fail("unexpected external process")
        return subprocess.CompletedProcess(argv, 0, response, MARKER.encode())

    def cli(self, action, *args, ok=True):
        output = io.StringIO()
        with contextlib.redirect_stdout(output), contextlib.redirect_stderr(output):
            result = linux.main([action, "--version", VERSION, *map(str, args)])
        text = output.getvalue()
        self.assertNotIn(MARKER, text)
        self.assertNotIn(str(self.root), text)
        self.assertEqual(result, 0 if ok else 1, text)
        return text

    def build(self):
        return self.cli("build")

    def package(self, *args, ok=True):
        return self.cli("package", *self.options, *args, ok=ok)

    def audit(self, **options):
        return linux.audit_package(self.out, **{**self.audit_args, **options})


    def test_dry_run_and_check_only(self):
        with mock.patch.object(linux, "native_host", side_effect=AssertionError):
            self.assertIn(BUILD, self.cli("build", "--dry-run"))
            plan = self.cli("package", "--dry-run")
            self.assertIn(IMAGE, plan)
            self.assertIn(ARCHIVE, plan)
            self.assertEqual(self.calls, [])
            self.cli("build", "--check-only")
            self.assertEqual(self.calls, ["cargo check"])
        self.assertFalse(list(self.work.iterdir()))

    def test_packed_ref_and_release_version(self):
        head = self.root / ".git/HEAD"
        head.write_bytes(b"ref: refs/heads/master\n")
        head.with_name("packed-refs").write_bytes((HEAD + " refs/heads/master\n").encode())
        self.assertEqual(linux.preview_head(), HEAD)
        self.assertTrue(linux.SOURCE.fullmatch(linux.identity("0.1.5", preview=True)))
        with mock.patch.dict(os.environ, IMOUTO_BUILD_ID=BUILD):
            self.assertEqual(linux.arguments(["package"]).version, VERSION)
            self.cli("build", "--dry-run", "--version", "0.1.5", ok=False)
        for version in ("0.2", "0.2.0-rc", "0.2.0-rc1/foo", MARKER):
            self.cli("package", "--version", version, "--dry-run", ok=False)

    def test_paths_rejected_before_normalization(self):
        for key in ("--data-root", "--out-dir", "--appimagetool", "--runtime-file", "--bin", "--system-save"):
            with self.subTest(key=key):
                self.cli("package", key, self.work / MARKER / "../clean", "--dry-run", ok=False)
        self.cli("package", "--out-dir", self.root / MARKER, "--dry-run", ok=False)
        self.assertFalse(self.calls)

    def test_elf_and_glibc(self):
        record = linux.inspect_elf(elf(), BUILD)
        self.assertEqual(record["dt_needed"], ["libc.so.6", "libm.so.6"])
        self.assertEqual(record["glibc_required"], "2.34")
        self.assertEqual(record["glibc_versions"], ["GLIBC_2.34", "GLIBC_2.9"])
        for pos, patch in [(4, b"\1"), (5, b"\2"), (7, b"\t"), (18, b"\xb7"),
                           (24, bytes(8)), (68, b"\4"), (0x110, b"/system/bin/linker64\0"),
                           (0x110, b"/lib/ld-musl-x86_64.so.1\0"), (0x180, bytes(8)),
                           (0x1a8, bytes(8)), (0x300, bytes(4)), (0x31c, bytes(4)),
                           (0x380, b"other"), (0x440 + 11, b".android")]:
            with self.subTest(pos=pos), self.assertRaises((linux.Invalid, struct.error)):
                linux.inspect_elf(elf()[:pos] + patch + elf()[pos + len(patch):], BUILD)
        for bad in (elf(BUILD.replace(HEAD, HEAD[:-1] + "4")), elf(BUILD.replace("rc2", "rc1")),
                    elf() + BUILD.encode(), elf()[:-1], elf(runtime=True)):
            with self.assertRaises(linux.Invalid):
                linux.inspect_elf(bad, BUILD)
        off = bytearray(elf(""))
        off[0x450:0x450 + len(BUILD)] = BUILD.encode()
        with self.assertRaises(linux.Invalid):
            linux.inspect_elf(bytes(off), BUILD)
        raw = bytearray(elf())
        struct.pack_into("<Q", raw, 64 + 56 * 2 + 32, 7 * 16 + 1)
        with self.assertRaises(linux.Invalid):
            linux.inspect_elf(bytes(raw), BUILD)

    def test_relr_sets_glibc_floor_in_receipt(self):
        for version, floor in (("2.34", "2.36"), ("2.38", "2.38")):
            raw = elf(versions=(f"GLIBC_{version}".encode(), b"GLIBC_ABI_DT_RELR"))
            record = linux.build_record(raw, BUILD, "2.39")
            self.assertIn("GLIBC_ABI_DT_RELR", record["glibc_versions"])
            self.assertEqual(record["glibc_required"], floor)
        with self.assertRaises(linux.Invalid):
            linux.inspect_elf(elf(versions=(b"GLIBC_2.34", b"GLIBC_ABI_UNKNOWN")), BUILD)

    def test_readonly_container_and_squashfs_45_stream(self):
        path = self.root / "Linux candidate.AppImage"
        data = b"/ D 0 755 0 0\nAppRun R 1 755 0 0 3 0\n#\n# START OF DATA - DO NOT MODIFY\n#\nabc"
        with mock.patch.dict(os.environ, IMOUTO_LINUX_AUDIT_IMAGE="local:checked"), \
                mock.patch.object(linux, "run", return_value=data) as run:
            linux.verify_pseudo(linux.squashfs_listing(path, 42), {"AppRun": b"abc"})
            argv = run.call_args.args
            for item in ("--pull=never", "--read-only", "--network=none", "--entrypoint=unsquashfs",
                         f"type=bind,src={path},dst=/input.AppImage,readonly", "local:checked", "/dev/stdout"):
                self.assertIn(item, argv)
            self.assertEqual(argv[argv.index("-offset") + 1], "42")
            os.environ["IMOUTO_LINUX_AUDIT_IMAGE"] = "--privileged"
            with self.assertRaises(linux.Invalid):
                linux.squashfs_listing(path, 42)
            run.assert_called_once()

    def test_runtime_must_be_static(self):
        for tag, data in [(3, b"/other/loader\0"), (3, b"/lib64/ld-linux-x86-64.so.2\0"),
                          (2, struct.pack("<4Q", 1, 1, 0, 0))]:
            raw = bytearray(elf(runtime=True))
            struct.pack_into("<H", raw, 56, 2)
            struct.pack_into("<II6Q", raw, 120, tag, 4, 0x110, 0x400110, 0, len(data), len(data), 8)
            raw[0x110:0x110 + len(data)] = data
            with self.subTest(tag=tag, data=data), self.assertRaises(linux.Invalid):
                linux.runtime_slot(bytes(raw))

    def test_entry_requires_mapped_code_outside_headers_and_stamp(self):
        for offset in (0, 64, 0x380, 0x390):
            raw = bytearray(elf())
            struct.pack_into("<Q", raw, 24, 0x400000 + offset)
            with self.subTest(offset=offset), self.assertRaises(linux.Invalid):
                linux.inspect_elf(bytes(raw), BUILD)
            struct.pack_into("<QQ", raw, 0x600 + 16, 0x400000 + offset, offset)
            with self.subTest(overlap=offset), self.assertRaises(linux.Invalid):
                linux.inspect_elf(bytes(raw), BUILD)
        for field, value in ((4, 7), (8, 2), (8, 4), (24, 0x371)):
            raw = bytearray(elf())
            struct.pack_into("<I", raw, 0x600 + field, value)
            with self.subTest(field=field, value=value), self.assertRaises(linux.Invalid):
                linux.inspect_elf(bytes(raw), BUILD)

    def test_load_page_congruence_and_address_wrap(self):
        for address, mem in [(0x401408, 16), (0xfffffffffffff400, 0xc00)]:
            raw = bytearray(elf(runtime=True))
            struct.pack_into("<H", raw, 56, 2)
            struct.pack_into("<II6Q", raw, 120, 1, 4, 0x400, address, 0, 16, mem, 8)
            with self.subTest(address=address), self.assertRaises(linux.Invalid):
                linux.runtime_slot(bytes(raw))

    def test_build_package_audit_and_tar(self):
        self.build()
        self.assertEqual(self.binary.stat().st_nlink, 1)
        self.package()
        self.assertEqual(self.audit(), [])
        self.assertFalse(list(self.work.glob("linux-stage-*")))
        receipt = (self.out / "package.json").read_text(encoding="utf-8")
        self.assertNotIn(MARKER, receipt)
        self.assertNotIn(self.root.name, receipt)
        record = json.loads(receipt)
        self.assertEqual(record["build"]["build_id"], BUILD)
        self.assertEqual(record["build"]["build_host_glibc"], "2.39")
        self.assertEqual(record["build"]["glibc_required"], "2.34")
        self.assertIsNone(record["build"]["minimum_tested_glibc"])
        self.assertEqual(record["launch"]["default_args"], [])
        for row in (self.out / "SHA256SUMS.txt").read_text().splitlines():
            digest, name = row.split("  ")
            self.assertEqual(linux.digest(self.out / name), digest)
        with tarfile.open(self.out / ARCHIVE, "r:gz") as tg:
            self.assertEqual(tg.extractfile(f"{STEM}/{linux.EXE}").read(), elf())
            self.assertEqual(tg.extractfile(f"{STEM}/{linux.DATA}/{linux.SAVE}").read(), SEED)
            self.assertFalse(any("not-included" in member.name for member in tg))
            for name in ("AppRun", linux.DESKTOP, linux.EXE):
                self.assertEqual(tg.getmember(f"{STEM}/{name}").mode, 0o755)
            self.assertEqual(tg.getmember(f"{STEM}/{linux.ICON}").mode, 0o644)
            self.assertTrue(all(m.isfile() or m.isdir() for m in tg))

    def test_cargo_build_dir_hard_link_accepted_and_stray_link_rejected(self):
        profile = self.work / "cargo-build-dir"
        exe = profile / "wolf-shell"
        internal = profile / "build/wolf-shell/0123456789abcdef/out/wolf_shell"
        internal.parent.mkdir(parents=True)
        exe.write_bytes(b"bin")
        os.link(exe, internal)
        self.assertEqual(linux.safe_stat(exe, cargo=True).st_nlink, 2)
        with self.assertRaises(linux.Invalid):
            linux.safe_stat(exe, cargo=False)

        stray_root = self.work / "cargo-stray-link"
        stray_exe = stray_root / "wolf-shell"
        stray_peer = stray_root / "unrelated"
        stray_root.mkdir(parents=True)
        stray_exe.write_bytes(b"bin")
        os.link(stray_exe, stray_peer)
        with self.assertRaises(linux.Invalid):
            linux.safe_stat(stray_exe, cargo=True)

    def test_dirty_sources_and_missing_tools(self):
        self.fault = "dirty"
        self.cli("build", ok=False)
        self.fault = ""
        self.build()
        for label in ("readelf", "desktop-file-validate", "appimagetool", "unsquashfs"):
            with self.subTest(label=label):
                self.fail_at = label
                self.package(ok=False)
        self.fail_at = ""
        self.cli("package", ok=False)
        self.cli("package", "--appimagetool", self.tool, ok=False)
        self.package("--appimagetool", self.root / MARKER, ok=False)
        self.assertFalse(self.out.exists())

    def test_identity_and_host_receipt_cannot_drift(self):
        self.build()
        self.binary.write_bytes(elf(BUILD.replace("rc2", "rc1")))
        self.package(ok=False)
        self.binary.write_bytes(elf())
        self.binary.with_name("build.json").write_bytes(b"{}")
        self.package(ok=False)
        self.assertNotIn("appimagetool", self.calls)

    def test_reject_player_saves_and_recovery(self):
        self.build()
        for name in ("Save/SaveData01.sav", "SAVE-BACKUP-1/notes", "Picture/.imouto-import-v1",
                     "Other/_bg_resume", "Picture/slot.prev", "System.sav.bak", "Save/file.txt",
                     "save-backup-2026", "old/recovery.dat", "other/slot.tmp", "other/slot.zip"):
            with self.subTest(name=name):
                path = self.data / name
                path.parent.mkdir(exist_ok=True, parents=True)
                path.write_bytes(MARKER.encode())
                self.package(ok=False)
                path.unlink()
                if path.parent != self.data and not list(path.parent.iterdir()):
                    path.parent.rmdir()
        seed = self.data / linux.SAVE
        clean = self.root / "System.sav"
        clean.write_bytes(SEED)
        seed.write_bytes(MARKER.encode())
        self.package("--system-save", clean, ok=False)
        seed.unlink()
        clean.write_bytes(b"wrong hash")
        self.package("--system-save", clean, ok=False)
        self.assertNotIn("appimagetool", self.calls)

    def test_bad_manifest_and_unsafe_sources(self):
        self.build()
        raw = self.manifest.read_bytes()
        for invalid in (b"../" + MARKER.encode(), b"Save/System.sav", b"Z/slot.prev", b"Z/missing"):
            self.manifest.write_bytes(raw + invalid + b"\n")
            self.package(ok=False)
        self.manifest.write_bytes(raw)
        for source in (self.binary, self.runtime, self.data / ENTRIES[1], self.data / linux.SAVE):
            link = self.root / "copy"
            os.link(source, link)
            self.package(ok=False)
            link.unlink()
        if hasattr(os, "mkfifo"):
            os.mkfifo(self.data / "named-pipe")
            self.package(ok=False)
        self.assertNotIn("appimagetool", self.calls)

    def test_links_reparse_and_special_files(self):
        for kind, attr in [(stat.S_IFLNK, 0), (stat.S_IFREG, 0x400), (stat.S_IFCHR, 0),
                           (stat.S_IFSOCK, 0), (stat.S_IFIFO, 0)]:
            link = mock.Mock()
            link.lstat.return_value = mock.Mock(st_mode=kind, st_nlink=1, st_file_attributes=attr)
            with self.assertRaises(linux.Invalid):
                linux.safe_stat(link)
        if os.name == "posix":
            (self.data / "linked").symlink_to(self.root, target_is_directory=True)
            with self.assertRaises(linux.Invalid):
                linux.inventory(self.data)

    def test_tool_faults_never_publish(self):
        self.build()
        for fault in ("empty", "wrong-abi", "extra", "scratch", "replace", "swap", "mode", "link",
                      "stage", "runtime", "truncated", "post-check"):
            with self.subTest(fault=fault):
                self.fault = fault
                self.package(ok=False)
                self.assertFalse(self.out.exists())
        self.assertGreaterEqual(len(list(self.work.glob("linux-stage-*/unknown"))), 2)

    def test_reject_tampered_audit_inputs(self):
        self.build()
        self.package()
        self.assertTrue(self.audit(expected_version="0.2.0"))
        self.assertTrue(self.audit(expected_build_id=BUILD.replace(HEAD, "a" * 40)))
        for name in ("package.json", "SHA256SUMS.txt", IMAGE, ARCHIVE):
            path = self.out / name
            raw = path.read_bytes()
            path.write_bytes(raw[:-1])
            self.assertTrue(self.audit())
            path.write_bytes(raw)
        self.assertEqual(self.audit(), [])
        (self.out / "extra").write_bytes(b"x")
        self.assertTrue(self.audit())

    def test_recomputed_receipts_do_not_hide_tar_substitution(self):
        self.build()
        self.package()
        archive = self.out / ARCHIVE
        with tarfile.open(archive, "r:gz") as source:
            members = [(m, source.extractfile(m).read() if m.isfile() else b"") for m in source]
        for change in ("mode", "payload", "link"):
            with archive.open("wb") as raw, gzip.GzipFile(
                filename="", mode="wb", fileobj=raw, mtime=0, compresslevel=9
            ) as gz:
                with tarfile.open(fileobj=gz, mode="w|", format=tarfile.PAX_FORMAT) as out:
                    for original, body in members:
                        item = tarfile.TarInfo(original.name)
                        item.type, item.size, item.mode = original.type, original.size, original.mode
                        if item.name == f"{STEM}/AppRun":
                            if change == "mode":
                                item.mode = 0o644
                            if change == "payload":
                                body = bytes(len(body))
                            if change == "link":
                                item.type, item.linkname, item.size = tarfile.SYMTYPE, "/other", 0
                        out.addfile(item, io.BytesIO(body))
            self.forge(self.out)
            self.assertTrue(self.audit())

    def test_recomputed_receipts_do_not_hide_noncanonical_gzip_header(self):
        self.build()
        self.package()
        archive = self.out / ARCHIVE
        raw = bytearray(archive.read_bytes())
        raw[8] = 0
        archive.write_bytes(raw)
        self.forge(self.out)
        self.assertTrue(self.audit())

    def test_rejects_squashfs_xattrs_even_with_recomputed_receipts(self):
        self.build()
        self.package()
        image = self.out / IMAGE
        raw = bytearray(image.read_bytes())
        struct.pack_into("<H", raw, len(self.runtime.read_bytes()) + 24, 0x0080)
        image.write_bytes(raw)
        self.forge(self.out)
        self.assertTrue(self.audit())

    def test_rejects_squashfs_xattr_table_even_with_recomputed_receipts(self):
        self.build()
        self.package()
        image = self.out / IMAGE
        raw = bytearray(image.read_bytes())
        struct.pack_into("<Q", raw, len(self.runtime.read_bytes()) + 56, 128)
        image.write_bytes(raw)
        self.forge(self.out)
        self.assertTrue(self.audit())

    def test_resealed_image_must_match_source_bytes_and_type2_offset(self):
        self.build()
        self.package()
        path = self.out / IMAGE
        raw = path.read_bytes()
        runtime = self.runtime.read_bytes()
        count = struct.unpack_from("<I", raw, len(runtime) + 4)[0]
        stream = raw[len(runtime) + 96:]
        for old, new in [(SEED, b"!" * len(SEED)), (b"AppRun R 1 755", b"AppRun R 1 644"),
                         (BUILD.encode(), BUILD.replace("rc2", "rc3").encode())]:
            path.write_bytes(synthetic_image(runtime, count, stream.replace(old, new)))
            self.forge(self.out)
            self.assertTrue(self.audit())
        for pos in (8, 18, 0x410, len(runtime), len(runtime) + 40):
            wrong = bytearray(raw)
            wrong[pos] ^= 1
            wrong[0x400:0x410] = bytes(16)
            wrong[0x400:0x410] = hashlib.md5(wrong, usedforsecurity=False).digest()
            path.write_bytes(wrong)
            self.forge(self.out)
            self.assertTrue(self.audit())

    def test_malformed_tar_and_receipt_diagnostics_are_redacted(self):
        self.build()
        self.package()
        for name, damaged in [(ARCHIVE, b"\x1f\x8b\x08" + bytes(7) + b"\xff" + MARKER.encode()),
                              ("package.json", MARKER.encode())]:
            original = (self.out / name).read_bytes()
            (self.out / name).write_bytes(damaged)
            errors = self.audit()
            self.assertTrue(errors)
            self.assertNotIn(MARKER, str(errors))
            self.assertNotIn(str(self.root), str(errors))
            (self.out / name).write_bytes(original)

    @staticmethod
    def forge(out):
        record = json.loads((out / "package.json").read_bytes())
        record.update(tar_gz_sha256=linux.digest(out / ARCHIVE), appimage_sha256=linux.digest(out / IMAGE))
        for name, data in linux.receipts(record).items():
            (out / name).write_bytes(data)

    def test_last_git_call_cannot_reseal_or_inject(self):
        self.build()
        for what in ("container", "receipt", "extra", "data", "executable"):
            def inject():
                for receipt in self.work.glob("linux-stage-*/output/package.json"):
                    if receipt.parent.joinpath("injected").exists():
                        continue
                    out = receipt.parent
                    if what == "container":
                        (out / IMAGE).write_bytes(b"substituted")
                        self.forge(out)
                    elif what == "receipt":
                        (out / "SHA256SUMS.txt").write_bytes(b"other")
                    elif what == "extra":
                        (out / "unexpected").write_bytes(b"other")
                    elif what == "data":
                        (self.data / ENTRIES[0]).write_bytes(b"other")
                    else:
                        self.binary.write_bytes(b"changed")

            self.inject = inject
            with self.subTest(what=what):
                self.package(ok=False)
                self.assertFalse(self.out.exists())
                for receipt in self.work.glob("linux-stage-*/output/package.json"):
                    (receipt.parent / "injected").touch()
                (self.data / ENTRIES[0]).write_bytes(ENTRIES[0].encode())

    def test_destination_taken_during_publish(self):
        self.build()
        self.out.mkdir()
        self.package(ok=False)
        self.out.rmdir()

        def claim():
            if list(self.work.glob("linux-stage-*/output/package.json")):
                self.out.mkdir()
                (self.out / "owner").write_bytes(b"preserve")

        self.inject = claim
        self.package(ok=False)
        self.assertEqual(list(self.out.iterdir()), [self.out / "owner"])

    def test_renameat2_does_not_replace_even_empty_directory(self):
        if sys.platform == "linux":
            source, target = self.work / "one", self.work / "two"
            source.mkdir()
            target.mkdir()
            with self.assertRaises(linux.Invalid):
                linux.rename_exclusive(source, target)
            self.assertTrue(source.exists() and target.exists())
        else:
            libc = mock.Mock()
            libc.renameat2.return_value = -1
            with mock.patch.object(linux.ctypes, "CDLL", return_value=libc), \
                 mock.patch.object(linux.os, "O_DIRECTORY", 0, create=True), \
                 mock.patch.object(linux.os, "O_NOFOLLOW", 0, create=True), \
                 mock.patch.object(linux.os, "open", return_value=42), \
                 mock.patch.object(linux.os, "close"), \
                 mock.patch.object(linux.os, "fstat", return_value=self.work.lstat()):
                with self.assertRaises(linux.Invalid):
                    RENAME_LINUX(self.work / "one", self.work / "two")
                libc.renameat2.assert_called_once_with(42, b"one", 42, b"two", 1)


    def test_launch_both_formats_from_unrelated_cwd(self):
        self.build()
        self.package()
        tar_files = {}
        with tarfile.open(self.out / ARCHIVE, "r:gz") as tg:
            for entry in tg:
                if entry.isfile():
                    tar_files[entry.name[len(STEM) + 1:]] = tg.extractfile(entry).read()
        image_files = {}
        stream = (self.out / IMAGE).read_bytes()[len(elf(runtime=True)) + 96:]
        headers, bodies = stream.split(b"#\n# START OF DATA - DO NOT MODIFY\n#\n", 1)
        for line in headers.decode().splitlines():
            if " R " in line:
                name, fields = line.split(" R ")
                size, offset = map(int, fields.split()[4:6])
                image_files[name.replace("\\ ", " ")] = bodies[offset:offset + size]
        self.assertEqual(image_files, tar_files)
        bash = shutil.which("bash")
        if os.name == "nt" and (git := shutil.which("git")):
            candidate = Path(git).parents[1] / "bin/bash.exe"
            if candidate.is_file():
                bash = candidate
        self.assertTrue(bash and Path(bash).is_file(), "Git Bash or Bash is required")
        cwd = self.root / "无关 工作目录"
        (cwd / "Data/BasicData").mkdir(parents=True)
        (cwd / "Data" / ENTRIES[0]).write_bytes(b"wrong")
        (cwd / "sentinel").write_bytes(b"cwd")
        arguments = ["--windowed", "--save-dir", "中文 空格", "", "*", "$HOME", "x;y", "a'b", '"q"']
        expected = (ENTRIES[0] + "\0cwd\0" + "\0".join(arguments) + "\0").encode()
        for label, files in (("tar", tar_files), ("AppImage", image_files)):
            bundle = self.root / f"{label} 应用 $arg"
            for name, body in files.items():
                target = bundle / name
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(body)
            (bundle / linux.EXE).write_bytes(
                b'#!/bin/sh\nset -eu\nbase=$(dirname -- "$0")\n'
                b'printf "%s\\0" "$(cat "$base/../share/ImoutoLifeMonochrome/Data/BasicData/CommonEvent.dat")" '
                b'"$(cat sentinel)" "$@"\n')
            for name in linux.EXECUTABLES:
                (bundle / name).chmod(0o755)
            desktop = files[linux.DESKTOP].decode()
            self.assertIn("Icon=ImoutoLife\n", desktop)
            command = re.search(r"^Exec=(.*)$", desktop, re.M)[1]
            # Desktop Entry unescapes string values first, then quotes and field codes.
            tokens = shlex.split(command.replace("\\\\", "\\").replace("\\$", "$"))
            self.assertEqual(tokens[-2:], ["%k", "%F"])
            for entry, cmd in (("AppRun", []), (linux.DESKTOP, tokens[:-2])):
                script = (PREFIX + 'entry="$PWD/$1"; cd "$2" && shift 2 && set -- "$@" '
                          + shlex.join(arguments) + ' && '
                          + ('exec "$entry" "$@"' if not cmd else 'exec "$1" "$2" "$3" "$entry" "${@:4}"'))
                result = REAL_RUN([bash, "-c", script, "linux-test",
                                   (bundle / entry).relative_to(ROOT).as_posix(), cwd.relative_to(ROOT).as_posix(),
                                   *cmd], cwd=ROOT, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                  env=dict(os.environ, MSYS2_ARG_CONV_EXCL="*", APPDIR="incorrect"))
                with self.subTest(label=label, entry=entry):
                    self.assertEqual(result.returncode, 0)
                    self.assertEqual(result.stdout, expected)
            self.assertEqual((bundle / linux.DATA / linux.SAVE).read_bytes(), SEED)
            self.assertEqual(set(linux.inventory(bundle)[0]), set(files))


if __name__ == "__main__":
    unittest.main()
