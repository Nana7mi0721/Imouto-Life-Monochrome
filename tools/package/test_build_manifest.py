import hashlib
import json
import os
import plistlib
import struct
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest import mock

PACKAGE_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(PACKAGE_DIR))
import build_manifest


def scratch():
    root = PACKAGE_DIR.parents[1] / "work/out"
    root.mkdir(exist_ok=True, parents=True)
    return tempfile.TemporaryDirectory(dir=root)


class BuildManifestTests(unittest.TestCase):
    @staticmethod
    def pe_fixture():
        binary = bytearray(1024)
        binary[:2] = b"MZ"
        struct.pack_into("<I", binary, 0x3C, 0x40)
        struct.pack_into("<4sHH12xH2xH", binary, 0x40, b"PE\0\0", 0x8664, 1, 240, 0x20B)
        struct.pack_into("<II", binary, 0x58 + 112 + 16, 0x1000, 512)
        struct.pack_into("<IIII", binary, 0x58 + 240 + 8, 512, 0x1000, 512, 512)
        for offset, name, target in [(0, 16, 0x80000018), (24, 1, 0x80000030), (48, 2052, 72)]:
            struct.pack_into("<HII", binary, 512 + offset + 14, 1, name, target)
        struct.pack_into("<II", binary, 512 + 72, 0x1080, 100)
        binary[646:678] = "VS_VERSION_INFO\0".encode("utf-16le")
        struct.pack_into("<6I", binary, 680, 0xFEEF04BD, 0, 2, 0, 2, 0)
        return binary

    def test_pe_version_requires_matching_version_resource_and_machine(self):
        binary = self.pe_fixture()
        self.assertEqual(build_manifest._pe_version(bytes(binary), "0.2.0")[0], "x86_64")
        with self.assertRaisesRegex(build_manifest.ManifestError, "版本不匹配"):
            build_manifest._pe_version(bytes(binary), "0.1.5")
        struct.pack_into("<H", binary, 0x44, 0x14C)
        with self.assertRaisesRegex(build_manifest.ManifestError, "架构"):
            build_manifest._pe_version(bytes(binary), "0.2.0")
        with self.assertRaisesRegex(build_manifest.ManifestError, "架构"):
            build_manifest._pe_version(bytes(binary), "0.2.0", installer=True)

    def test_identity_uses_stable_source_and_package_names(self) -> None:
        identity = build_manifest.Identity(
            "0.2.0", "a" * 40, {"windows": 201, "android": 202, "ios": 203}
        )
        self.assertEqual(identity.source_id, f"imouto/{'a' * 40}/0.2.0/")
        self.assertEqual(identity.package_id("android"), identity.source_id + "202/")
        self.assertEqual(
            identity.filename("ios"), "ImoutoLife-0.2.0-shell-ios-arm64-full.ipa"
        )

    def test_only_one_batch_can_allocate_build_numbers(self):
        with scratch() as directory:
            root = Path(directory)
            with build_manifest.package_lock(root):
                with self.assertRaises(build_manifest.ManifestError), build_manifest.package_lock(root):
                    self.fail("second batch acquired the workspace lock")
            with build_manifest.package_lock(root):
                pass

    def test_windows_zip_and_full_ipa_share_media_but_keep_their_own_identity(self):
        identity = build_manifest.Identity("0.2.0", "a" * 40, {"windows": 201, "ios": 202})
        sources = build_manifest.Sources("b" * 64, "c" * 64, {}, {"windows": {}, "ios": {}}, None)
        macho = struct.pack("<II24x", 0xFEEDFACF, 0x0100000C) + identity.source_id.encode("ascii")
        receipt = {
            "executable_sha256": hashlib.sha256(macho).hexdigest(),
            "run_id": 345, "request_id": "request-1",
            "artifact_digest": "sha256:" + "d" * 64, "engine_sha256": "e" * 64,
        }
        with (
            scratch() as directory,
            mock.patch.object(build_manifest, "git_sha", return_value=identity.git_sha),
            mock.patch.object(build_manifest.Sources, "read", return_value=sources),
        ):
            root = Path(directory)
            media = root / "media.pak"
            media.write_bytes(b"shared")
            paths = {p: root / identity.filename(p) for p in identity.numbers}
            batch = build_manifest.Batch(root, identity, root, None)
            win_prefix = paths["windows"].stem + "/"
            with zipfile.ZipFile(paths["windows"], "w") as archive:
                archive.comment = identity.package_id("windows").encode("ascii")
                archive.writestr(win_prefix + "Imouto Life.exe", self.pe_fixture() + identity.source_id.encode("ascii"))
                archive.write(media, win_prefix + "Data/media.pak")
            batch.record("windows", paths["windows"], media)
            app = "Payload/ImoutoLife.app/"
            with zipfile.ZipFile(paths["ios"], "w") as archive:
                archive.writestr(app + "Info.plist", plistlib.dumps({
                    "CFBundleIdentifier": "com.inusuku.imoutolife",
                    "CFBundleExecutable": "ImoutoLife", "CFBundleVersion": "202",
                    "CFBundleShortVersionString": "0.2.0",
                }))
                archive.writestr(app + "ImoutoLife", macho)
                archive.write(media, app + "Data/media.pak")
            with self.assertRaisesRegex(build_manifest.ManifestError, "工作流"):
                batch.record("ios", paths["ios"], media, receipt={**receipt, "executable_sha256": "0" * 64})
            media.write_bytes(b"different")
            with self.assertRaisesRegex(build_manifest.ManifestError, "media.pak"):
                batch.record("ios", paths["ios"], media, receipt=receipt)
            self.assertEqual(set(json.loads(batch.path.read_text())["platforms"]), {"windows"})
            media.write_bytes(b"shared")
            batch.record("ios", paths["ios"], media, receipt=receipt)
            self.assertEqual(build_manifest.verify(root, "0.2.0", paths, root, None, strict=True), 2)
            with zipfile.ZipFile(paths["windows"], "a") as archive:
                archive.comment = identity.package_id("ios").encode("ascii")
            with self.assertRaisesRegex(build_manifest.ManifestError, "构建号"):
                build_manifest.verify(root, "0.2.0", paths, root, None, strict=True)

    def test_plan_advances_from_history_and_honours_android_override(self) -> None:
        with scratch() as directory:
            root = Path(directory)
            history = root / "work/out/build-manifests/0.1.5"
            history.mkdir(parents=True)
            (history / "old.json").write_text(
                json.dumps(
                    {
                        "schema": build_manifest.SCHEMA,
                        "version": "0.1.5",
                        "git_sha": "a" * 40,
                        "platforms": {
                            "android": {"build_number": 120},
                            "ios": {"build_number": 110},
                        },
                    }
                ),
                encoding="utf-8",
            )
            with mock.patch.object(build_manifest, "git_sha", return_value="b" * 40), mock.patch.object(
                os, "environ", {"IMOUTO_VERSION_CODE": "123", "IMOUTO_IOS_BUILD_NUMBER": ""}
            ):
                identity = build_manifest.plan(root, "0.2.0", ["android", "ios"], dry_run=True)
        self.assertEqual(identity.git_sha, "b" * 40)
        self.assertEqual(identity.numbers, {"android": 123, "ios": 200})

    def test_release_advances_each_platform_from_its_rc2_build(self) -> None:
        with (
            scratch() as directory,
            mock.patch.object(build_manifest, "git_sha", return_value="b" * 40),
            mock.patch.object(os, "environ", {}),
        ):
            root = Path(directory)
            previous = {"windows": 201, "android": 201, "ios": 200}
            build_manifest._write_atomic(
                root / "work/out/build-manifests/0.2.0-rc2/batch.json",
                {
                    "schema": build_manifest.SCHEMA,
                    "version": "0.2.0-rc2",
                    "git_sha": "a" * 40,
                    "platforms": {p: {"build_number": n} for p, n in previous.items()},
                },
            )
            plan = build_manifest.plan(root, "0.2.0", previous, dry_run=True)
            self.assertEqual(plan.numbers, {"windows": 202, "android": 202, "ios": 201})
            for platform, key in (("android", "IMOUTO_VERSION_CODE"), ("ios", "IMOUTO_IOS_BUILD_NUMBER")):
                with self.subTest(platform=platform), mock.patch.dict(os.environ, {key: str(previous[platform])}):
                    with self.assertRaisesRegex(build_manifest.ManifestError, "必须大于"):
                        build_manifest.plan(root, "0.2.0", [platform], dry_run=True)

    def test_plan_rejects_non_incrementing_override(self) -> None:
        with scratch() as directory:
            root = Path(directory)
            with mock.patch.object(build_manifest, "git_sha", return_value="c" * 40), mock.patch.object(
                os, "environ", {"IMOUTO_VERSION_CODE": "105"}
            ):
                with self.assertRaises(build_manifest.ManifestError):
                    build_manifest.plan(root, "0.2.0", ["android"], dry_run=True)

    def test_plan_rejects_unknown_platform(self) -> None:
        with scratch() as directory, mock.patch.object(
            build_manifest, "git_sha", return_value="e" * 40
        ):
            with self.assertRaises(build_manifest.ManifestError):
                build_manifest.plan(Path(directory), "0.2.0", ["linux"], dry_run=True)

    def test_android_version_distinguishes_the_retail_baseline_from_a_debug_build(self):
        with (
            mock.patch.object(build_manifest.env_probe, "find_android_sdk", return_value=None),
            mock.patch.object(build_manifest.shutil, "which", return_value="aapt2"),
            mock.patch.object(build_manifest.subprocess, "check_output") as badging,
        ):
            package = "package: name='com.inusuku.imoutolife' versionCode='105' versionName='0.1.5'\n"
            badging.return_value = package
            self.assertEqual(build_manifest._android_version(Path("old.apk")), ("0.1.5", 105))
            badging.return_value = package.replace("105", "106") + "application-debuggable\n"
            with self.assertRaisesRegex(build_manifest.ManifestError, "调试"):
                build_manifest._android_version(Path("dev.apk"))

    def test_android_data_hashes_are_relative_to_data_root(self) -> None:
        with scratch() as directory:
            path = Path(directory) / "candidate.apk"
            with zipfile.ZipFile(path, "w") as archive:
                archive.writestr("assets/Data/BasicData/DataBase.dat", b"db")
                archive.writestr("assets/Data/Save/System.sav", b"save")
                archive.writestr("assets/Data/staging_manifest.txt", b"ignored")
            with zipfile.ZipFile(path) as archive:
                hashes = build_manifest._data_hashes(archive, "assets/Data/", "android")
        self.assertEqual(set(hashes), {"BasicData/DataBase.dat", "Save/System.sav"})

    def test_sources_read_converts_missing_input_to_manifest_error(self) -> None:
        with scratch() as directory:
            root = Path(directory)
            manifest = root / "tools/package/release-data.manifest"
            manifest.parent.mkdir(parents=True)
            manifest.write_text("BasicData/Missing.dat\n", encoding="utf-8")
            data = root / "Data"
            data.mkdir()
            with mock.patch.object(
                build_manifest.release_data, "read_manifest", return_value=["BasicData/Missing.dat"]
            ), mock.patch.object(
                build_manifest.release_data, "top_level", return_value="BasicData"
            ), mock.patch.object(
                build_manifest.release_data,
                "resolve_source",
                side_effect=FileNotFoundError("missing"),
            ), mock.patch.object(build_manifest, "hash_file", return_value=build_manifest.RETAIL_SYSTEM):
                with self.assertRaises(build_manifest.ManifestError):
                    build_manifest.Sources.read(root, data, ["windows"], None)

    def test_write_atomic_replaces_target_with_complete_json(self) -> None:
        with scratch() as directory:
            target = Path(directory) / "nested" / "manifest.json"
            build_manifest._write_atomic(target, {"schema": build_manifest.SCHEMA, "ok": True})
            self.assertEqual(json.loads(target.read_text(encoding="utf-8")), {"schema": build_manifest.SCHEMA, "ok": True})
            self.assertFalse(list(target.parent.glob("*.new")))

    def test_inspect_package_reports_missing_archive(self) -> None:
        identity = build_manifest.Identity("0.2.0", "d" * 40, {"windows": 201})
        sources = build_manifest.Sources("m" * 64, "i" * 64, {}, {"windows": {}}, None)
        with self.assertRaises(build_manifest.ManifestError):
            build_manifest.inspect_package(
                identity,
                sources,
                "windows",
                Path(identity.filename("windows")),
                "p" * 64,
            )

    def test_candidate_inspection_and_reverification(self) -> None:
        digest = lambda value: hashlib.sha256(value).hexdigest()
        identity = build_manifest.Identity("0.2.0", "a" * 40, {"android": 200})
        sources = build_manifest.Sources("b" * 64, "c" * 64, {"BasicData/Game.dat": digest(b"db")},
                                         {"android": {"ui.ttf": digest(b"font")}}, None)
        with (
            scratch() as directory,
            mock.patch.object(build_manifest, "git_sha", return_value=identity.git_sha),
            mock.patch.object(build_manifest.Sources, "read", return_value=sources) as read,
            mock.patch.object(build_manifest, "_android_version", return_value=("0.2.0", 200)) as version,
            # Restoring os.environ in place on Windows drops empty Git config values.
            mock.patch.object(os, "environ", {"IMOUTO_VERSION_CODE": ""}),
        ):
            root = Path(directory)
            path = root / "work/out/dist/shell-android/0.2.0" / identity.filename("android")
            path.parent.mkdir(parents=True)
            media = root / "media.pak"
            media.write_bytes(b"pak")

            def write(*, machine=183, data=b"db", source=identity.source_id, pak=b"pak"):
                binary = struct.pack("<6s12xH", b"\x7fELF\x02\x01", machine) + source.encode("ascii")
                with zipfile.ZipFile(path, "w") as apk:
                    apk.writestr("lib/arm64-v8a/libwolf_shell.so", binary)
                    apk.writestr("assets/Data/BasicData/Game.dat", data)
                    apk.writestr("assets/Data/ui.ttf", b"font")
                    apk.writestr("assets/Data/media.pak", pak)

            def verify():
                return build_manifest.verify(root, "0.2.0", {"android": path}, root, None, strict=True)

            batch = build_manifest.Batch(root, identity, root, None)
            self.assertFalse(batch.permits_cached_media(media))
            write()
            with self.assertRaises(build_manifest.ManifestError):
                verify()
            batch.record("android", path, media)
            self.assertTrue(batch.permits_cached_media(media))
            self.assertEqual(verify(), 1)
            self.assertEqual(build_manifest.plan(root, "0.2.0", ["android"]).numbers["android"], 201)
            saved = batch.path.read_bytes()
            with zipfile.ZipFile(path, "a") as apk:
                apk.comment = b"tampered"
            with self.assertRaisesRegex(build_manifest.ManifestError, "SHA-256"):
                verify()
            write()
            for metadata in [("0.1.5", 200), ("0.2.0", 199)]:
                version.return_value = metadata
                with self.assertRaisesRegex(build_manifest.ManifestError, "versionName"):
                    verify()
            version.return_value = ("0.2.0", 200)
            old = path.parent / "older.apk"
            old.touch()
            with self.assertRaisesRegex(build_manifest.ManifestError, "混入"):
                verify()
            old.unlink()
            for change in [{"machine": 62}, {"data": b"old"}, {"source": "old"}, {"pak": b"old"}]:
                write(**change)
                with self.subTest(change=change), self.assertRaises(build_manifest.ManifestError):
                    verify()
            read.return_value = build_manifest.Sources("f" * 64, sources.media_input_sha256,
                                                       sources.common, sources.fonts, None)
            with self.assertRaisesRegex(build_manifest.ManifestError, "输入资源"):
                verify()
            self.assertEqual(saved, batch.path.read_bytes())

    def test_source_digest_distinguishes_shared_media_from_fonts(self):
        with scratch() as directory, mock.patch.object(build_manifest, "RETAIL_SYSTEM",
                                                        hashlib.sha256(b"save").hexdigest()):
            root = Path(directory)
            manifest = root / "tools/package/release-data.manifest"
            manifest.parent.mkdir(parents=True)
            files = {"BasicData/Game.dat": b"data", "Picture/example.png": b"image",
                     "desktop.ttf": b"font", "Save/System.sav": b"save"}
            for name, content in files.items():
                (root / name).parent.mkdir(exist_ok=True, parents=True)
                (root / name).write_bytes(content)
            manifest.write_text("BasicData/Game.dat\nPicture/example.png\ndesktop.ttf\n", encoding="utf-8")
            with mock.patch.object(build_manifest.android_data, "is_android_excluded_font", return_value=True):
                src = build_manifest.Sources.read(root, root, build_manifest.ARCH, root / "desktop.ttf")
                self.assertEqual(set(src.fonts["windows"]), {"desktop.ttf"})
                self.assertEqual(src.fonts["android"], {})
                self.assertEqual(set(src.fonts["ios"]), {build_manifest.FONT})
                (root / "Picture/example.png").write_bytes(b"changed")
                changed = build_manifest.Sources.read(root, root, build_manifest.ARCH, root / "desktop.ttf")
            self.assertEqual(src.common, changed.common)
            self.assertEqual(src.fonts, changed.fonts)
            self.assertNotEqual(src.media_input_sha256, changed.media_input_sha256)


if __name__ == "__main__":
    unittest.main()
