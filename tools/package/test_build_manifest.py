import hashlib
import io
import json
import os
import plistlib
import struct
import sys
import tarfile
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
                self.assertTrue((root / "dist/.lock").is_file())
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
            history = root / "dist/0.1.5/manifests"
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
                root / "dist/0.2.0-rc2/manifests/batch.json",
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

    def test_plan_accepts_all_six_platforms_and_rejects_unknown_platform(self) -> None:
        with scratch() as directory, mock.patch.object(
            build_manifest, "git_sha", return_value="e" * 40
        ), mock.patch.object(os, "environ", {}):
            root = Path(directory)
            six = ("windows", "android", "ios", "macos", "linux", "ohos")
            identity = build_manifest.plan(root, "0.2.0", six, dry_run=True)
            self.assertEqual(set(identity.numbers), set(six))
            self.assertEqual(
                build_manifest.manifests_dir(root, "0.2.0"),
                root / "dist/0.2.0/manifests",
            )
            with self.assertRaises(build_manifest.ManifestError):
                build_manifest.plan(root, "0.2.0", ["freebsd"], dry_run=True)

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
            path = root / "dist/0.2.0/android" / identity.filename("android")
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
            self.assertEqual(batch.path.parent, root / "dist/0.2.0/manifests")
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

    def test_macos_app_zip_and_dmg_manifest_roundtrip_and_tamper_detection(self) -> None:
        digest = lambda value: hashlib.sha256(value).hexdigest()
        identity = build_manifest.Identity("0.2.0", "a" * 40, {"macos": 201})
        sources = build_manifest.Sources(
            "b" * 64,
            "c" * 64,
            {"BasicData/Game.dat": digest(b"db"), "Save/System.sav": digest(b"sys")},
            {"macos": {"ui.ttf": digest(b"font")}},
            None,
            {"Picture/bg.png": digest(b"png")},
        )
        macho = struct.pack("<II24x", 0xFEEDFACF, 0x0100000C) + identity.source_id.encode("ascii")
        plist_bytes = plistlib.dumps({
            "CFBundleIdentifier": "com.inusuku.imoutolife",
            "CFBundleExecutable": "ImoutoLife",
            "CFBundleShortVersionString": "0.2.0",
            "CFBundleVersion": "201",
            "ImoutoVersion": "0.2.0",
            "ImoutoBuildID": identity.source_id,
        })

        # 1) Unsigned .app.zip + build-info.json
        with (
            scratch() as directory,
            mock.patch.object(build_manifest, "git_sha", return_value=identity.git_sha),
            mock.patch.object(build_manifest.Sources, "read", return_value=sources),
        ):
            root = Path(directory)
            mac_dir = root / "dist/0.2.0/macos"
            mac_dir.mkdir(parents=True)
            app_zip = mac_dir / identity.filename("macos")
            with zipfile.ZipFile(app_zip, "w") as zf:
                zf.writestr("ImoutoLife.app/Contents/Info.plist", plist_bytes)
                zf.writestr("ImoutoLife.app/Contents/MacOS/ImoutoLife", macho)
                zf.writestr("ImoutoLife.app/Contents/Resources/Data/BasicData/Game.dat", b"db")
                zf.writestr("ImoutoLife.app/Contents/Resources/Data/Save/System.sav", b"sys")
                zf.writestr("ImoutoLife.app/Contents/Resources/Data/ui.ttf", b"font")
                zf.writestr("ImoutoLife.app/Contents/Resources/Data/Picture/bg.png", b"png")
            build_info = {
                "git_sha": identity.git_sha,
                "version": "0.2.0",
                "build_number": 201,
                "executable_sha256": digest(macho),
                "archive": app_zip.name,
                "archive_sha256": build_manifest.hash_file(app_zip),
            }
            (mac_dir / "build-info.json").write_text(json.dumps(build_info), encoding="utf-8")

            batch = build_manifest.Batch(root, identity, root, None)
            self.assertEqual(batch.path.parent, root / "dist/0.2.0/manifests")
            batch.record("macos", app_zip)
            self.assertTrue(batch.path.is_file())
            self.assertEqual(
                build_manifest.verify(root, "0.2.0", {"macos": app_zip}, root, None, strict=True),
                1,
            )

            # Tampered build-info.json git_sha is rejected.
            (mac_dir / "build-info.json").write_text(
                json.dumps({**build_info, "git_sha": "f" * 40}), encoding="utf-8"
            )
            with self.assertRaisesRegex(build_manifest.ManifestError, "Git 提交"):
                build_manifest.verify(root, "0.2.0", {"macos": app_zip}, root, None, strict=True)
            (mac_dir / "build-info.json").write_text(json.dumps(build_info), encoding="utf-8")

            # Extra mixed package in dist/0.2.0/macos/ is rejected.
            extra_dmg = mac_dir / "ImoutoLife-0.2.0-shell-macos-arm64-unsigned.dmg"
            extra_dmg.write_bytes(b"extra")
            with self.assertRaisesRegex(build_manifest.ManifestError, "混入"):
                build_manifest.verify(root, "0.2.0", {"macos": app_zip}, root, None, strict=True)
            extra_dmg.unlink()

        # 2) Native .dmg + sibling ImoutoLife.app + package.json
        with (
            scratch() as directory,
            mock.patch.object(build_manifest, "git_sha", return_value=identity.git_sha),
            mock.patch.object(build_manifest.Sources, "read", return_value=sources),
        ):
            root = Path(directory)
            mac_dir = root / "dist/0.2.0/macos"
            app_dir = mac_dir / "ImoutoLife.app"
            (app_dir / "Contents/MacOS").mkdir(parents=True)
            (app_dir / "Contents/Resources/Data/BasicData").mkdir(parents=True)
            (app_dir / "Contents/Resources/Data/Save").mkdir(parents=True)
            (app_dir / "Contents/Resources/Data/Picture").mkdir(parents=True)
            (app_dir / "Contents/Info.plist").write_bytes(plist_bytes)
            (app_dir / "Contents/MacOS/ImoutoLife").write_bytes(macho)
            (app_dir / "Contents/Resources/Data/BasicData/Game.dat").write_bytes(b"db")
            (app_dir / "Contents/Resources/Data/Save/System.sav").write_bytes(b"sys")
            (app_dir / "Contents/Resources/Data/ui.ttf").write_bytes(b"font")
            (app_dir / "Contents/Resources/Data/Picture/bg.png").write_bytes(b"png")

            dmg = mac_dir / "ImoutoLife-0.2.0-shell-macos-arm64-ad-hoc.dmg"
            dmg.write_bytes(b"synthetic-dmg-image")
            pkg_json = {
                "git_sha": identity.git_sha,
                "version": "0.2.0",
                "build_number": 201,
                "executable_sha256": digest(macho),
                "dmg": dmg.name,
                "dmg_sha256": build_manifest.hash_file(dmg),
            }
            (mac_dir / "package.json").write_text(json.dumps(pkg_json), encoding="utf-8")

            batch = build_manifest.Batch(root, identity, root, None)
            self.assertEqual(batch.path.parent, root / "dist/0.2.0/manifests")
            batch.record("macos", dmg)
            self.assertEqual(
                build_manifest.verify(root, "0.2.0", {"macos": dmg}, root, None, strict=True),
                1,
            )

            # Tampered DMG is rejected.
            dmg.write_bytes(b"tampered-dmg-image")
            with self.assertRaisesRegex(build_manifest.ManifestError, "DMG 摘要"):
                build_manifest.verify(root, "0.2.0", {"macos": dmg}, root, None, strict=True)

    def test_linux_tar_appimage_and_package_json_manifest_roundtrip(self) -> None:
        digest = lambda value: hashlib.sha256(value).hexdigest()
        identity = build_manifest.Identity("0.2.0", "a" * 40, {"linux": 201})
        sources = build_manifest.Sources(
            "b" * 64,
            "c" * 64,
            {"BasicData/Game.dat": digest(b"db"), "Save/System.sav": digest(b"sys")},
            {"linux": {"ui.ttf": digest(b"font")}},
            None,
            {"Picture/bg.png": digest(b"png")},
        )
        elf_x64 = struct.pack("<6s12xH", b"\x7fELF\x02\x01", 62) + identity.source_id.encode("ascii")

        def add_bytes(tf: tarfile.TarFile, name: str, payload: bytes) -> None:
            info = tarfile.TarInfo(name)
            info.size = len(payload)
            tf.addfile(info, io.BytesIO(payload))

        with (
            scratch() as directory,
            mock.patch.object(build_manifest, "git_sha", return_value=identity.git_sha),
            mock.patch.object(build_manifest.Sources, "read", return_value=sources),
        ):
            root = Path(directory)
            lin_dir = root / "dist/0.2.0/linux"
            lin_dir.mkdir(parents=True)
            tar_path = lin_dir / identity.filename("linux")
            appimage = lin_dir / "ImoutoLife-0.2.0-shell-linux-x86_64.AppImage"
            stem = "ImoutoLife-0.2.0-shell-linux-x86_64/"
            with tarfile.open(tar_path, "w:gz") as tf:
                add_bytes(tf, stem + "usr/bin/wolf-shell", elf_x64)
                add_bytes(tf, stem + "usr/share/ImoutoLifeMonochrome/Data/BasicData/Game.dat", b"db")
                add_bytes(tf, stem + "usr/share/ImoutoLifeMonochrome/Data/Save/System.sav", b"sys")
                add_bytes(tf, stem + "usr/share/ImoutoLifeMonochrome/Data/ui.ttf", b"font")
                add_bytes(tf, stem + "usr/share/ImoutoLifeMonochrome/Data/Picture/bg.png", b"png")
            appimage.write_bytes(b"\x7fELF-synthetic-appimage")
            pkg_meta = {
                "build": {
                    "git_sha": identity.git_sha,
                    "version": "0.2.0",
                    "executable_sha256": digest(elf_x64),
                },
                "tar_gz_sha256": build_manifest.hash_file(tar_path),
                "appimage_sha256": build_manifest.hash_file(appimage),
            }
            (lin_dir / "package.json").write_text(json.dumps(pkg_meta), encoding="utf-8")

            batch = build_manifest.Batch(root, identity, root, None)
            self.assertEqual(batch.path.parent, root / "dist/0.2.0/manifests")
            batch.record("linux", tar_path)
            saved_record = json.loads(batch.path.read_text(encoding="utf-8"))["platforms"]["linux"]
            self.assertEqual(set(saved_record["packages"]), {tar_path.name, appimage.name})
            self.assertEqual(
                build_manifest.verify(root, "0.2.0", {"linux": tar_path}, root, None, strict=True),
                1,
            )

            # Tampered AppImage fails verification.
            appimage.write_bytes(b"\x7fELF-corrupted")
            with self.assertRaisesRegex(build_manifest.ManifestError, "AppImage 摘要"):
                build_manifest.verify(root, "0.2.0", {"linux": tar_path}, root, None, strict=True)

            # Missing AppImage when listed in package.json fails verification.
            appimage.unlink()
            with self.assertRaisesRegex(build_manifest.ManifestError, "AppImage"):
                build_manifest.verify(root, "0.2.0", {"linux": tar_path}, root, None, strict=True)
            appimage.write_bytes(b"\x7fELF-synthetic-appimage")

            # Mismatched package.json git_sha fails verification.
            bad_meta = {**pkg_meta, "build": {**pkg_meta["build"], "git_sha": "f" * 40}}
            (lin_dir / "package.json").write_text(json.dumps(bad_meta), encoding="utf-8")
            with self.assertRaisesRegex(build_manifest.ManifestError, "Git 提交"):
                build_manifest.verify(root, "0.2.0", {"linux": tar_path}, root, None, strict=True)
            (lin_dir / "package.json").write_text(json.dumps(pkg_meta), encoding="utf-8")

            # Mixed extra package in dist/0.2.0/linux/ is rejected.
            extra = lin_dir / "stray.zip"
            extra.write_bytes(b"stray")
            with self.assertRaisesRegex(build_manifest.ManifestError, "混入"):
                build_manifest.verify(root, "0.2.0", {"linux": tar_path}, root, None, strict=True)
            extra.unlink()

    def test_ohos_hap_manifest_roundtrip_and_orientation_guard(self) -> None:
        digest = lambda value: hashlib.sha256(value).hexdigest()
        identity = build_manifest.Identity("0.2.0", "a" * 40, {"ohos": 201})
        sources = build_manifest.Sources(
            "b" * 64,
            "c" * 64,
            {"BasicData/Game.dat": digest(b"db"), "Save/System.sav": digest(b"sys")},
            {"ohos": {"Lolita.ttf": digest(b"font")}},
            None,
            {"Picture/bg.png": digest(b"png")},
        )

        def write_hap(
            hap_path: Path,
            *,
            machine: int = 183,
            abilities: list[dict[str, str]] | None = None,
            main_element: str = "EntryAbility",
            media_bytes: bytes | None = None,
        ) -> None:
            so_bytes = struct.pack("<6s12xH", b"\x7fELF\x02\x01", machine) + identity.source_id.encode("ascii")
            mod_abilities = abilities or [
                {"name": "EntryAbility", "orientation": "auto_rotation_landscape"}
            ]
            mod_json = json.dumps(
                {"module": {"mainElement": main_element, "abilities": mod_abilities}}
            )
            with zipfile.ZipFile(hap_path, "w") as zf:
                zf.writestr("libs/arm64-v8a/libwolf_shell.so", so_bytes)
                zf.writestr("module.json", mod_json)
                zf.writestr("resources/rawfile/wolf_data/_wolf_manifest.txt", "BasicData/Game.dat\n")
                zf.writestr("resources/rawfile/wolf_data/_wolf_stamp.txt", "0" * 64 + "\n")
                zf.writestr("resources/rawfile/wolf_data/BasicData/Game.dat", b"db")
                zf.writestr("resources/rawfile/wolf_data/Save/System.sav", b"sys")
                zf.writestr("resources/rawfile/wolf_data/Lolita.ttf", b"font")
                if media_bytes is not None:
                    zf.writestr("resources/rawfile/wolf_data/media.pak", media_bytes)
                else:
                    zf.writestr("resources/rawfile/wolf_data/Picture/bg.png", b"png")

        # 1) OHOS HAP with media.pak
        with (
            scratch() as directory,
            mock.patch.object(build_manifest, "git_sha", return_value=identity.git_sha),
            mock.patch.object(build_manifest.Sources, "read", return_value=sources),
        ):
            root = Path(directory)
            ohos_dir = root / "dist/0.2.0/ohos"
            ohos_dir.mkdir(parents=True)
            hap = ohos_dir / identity.filename("ohos")
            media = root / "media.pak"
            media.write_bytes(b"ohos-pak")
            write_hap(hap, media_bytes=b"ohos-pak")

            batch = build_manifest.Batch(root, identity, root, None)
            self.assertEqual(batch.path.parent, root / "dist/0.2.0/manifests")
            batch.record("ohos", hap, media)
            self.assertEqual(
                build_manifest.verify(root, "0.2.0", {"ohos": hap}, root, None, strict=True),
                1,
            )

            # Secondary portrait ability rejected.
            write_hap(
                hap,
                media_bytes=b"ohos-pak",
                abilities=[
                    {"name": "EntryAbility", "orientation": "auto_rotation_landscape"},
                    {"name": "AuxAbility", "orientation": "portrait"},
                ],
            )
            with self.assertRaisesRegex(build_manifest.ManifestError, "竖屏"):
                build_manifest.verify(root, "0.2.0", {"ohos": hap}, root, None, strict=True)

            # Main ability not auto_rotation_landscape rejected.
            write_hap(
                hap,
                media_bytes=b"ohos-pak",
                abilities=[
                    {"name": "EntryAbility", "orientation": "landscape"},
                    {"name": "AuxAbility", "orientation": "auto_rotation_landscape"},
                ],
            )
            with self.assertRaisesRegex(build_manifest.ManifestError, "auto_rotation_landscape"):
                build_manifest.verify(root, "0.2.0", {"ohos": hap}, root, None, strict=True)

            # Non-AArch64 ELF rejected.
            write_hap(hap, media_bytes=b"ohos-pak", machine=62)
            with self.assertRaises(build_manifest.ManifestError):
                build_manifest.verify(root, "0.2.0", {"ohos": hap}, root, None, strict=True)

        # 2) OHOS HAP with loose media (no media.pak)
        with (
            scratch() as directory,
            mock.patch.object(build_manifest, "git_sha", return_value=identity.git_sha),
            mock.patch.object(build_manifest.Sources, "read", return_value=sources),
        ):
            root = Path(directory)
            ohos_dir = root / "dist/0.2.0/ohos"
            ohos_dir.mkdir(parents=True)
            hap = ohos_dir / identity.filename("ohos")
            write_hap(hap, media_bytes=None)

            batch = build_manifest.Batch(root, identity, root, None)
            batch.record("ohos", hap)
            self.assertEqual(
                build_manifest.verify(root, "0.2.0", {"ohos": hap}, root, None, strict=True),
                1,
            )


if __name__ == "__main__":
    unittest.main()
