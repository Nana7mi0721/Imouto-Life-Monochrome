#!/usr/bin/env python3
"""Focused tests for pack_review_bundle safe tar extraction."""

from __future__ import annotations

import io
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path

TOOLS_DIR = Path(__file__).resolve().parent
REPO_ROOT = TOOLS_DIR.parent
sys.path.insert(0, str(TOOLS_DIR))

import pack_review_bundle  # noqa: E402


def _build_tar(builder) -> io.BytesIO:
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:") as tf:
        builder(tf)
    buf.seek(0)
    return buf


class SafeExtractTarTests(unittest.TestCase):
    def setUp(self) -> None:
        scratch_root = REPO_ROOT / "work" / "out"
        scratch_root.mkdir(parents=True, exist_ok=True)
        self._temporary = tempfile.TemporaryDirectory(
            prefix="test-pack-bundle-", dir=scratch_root
        )
        self.root = Path(self._temporary.name)

    def tearDown(self) -> None:
        self._temporary.cleanup()

    def test_allows_regular_files(self) -> None:
        data = b"hello world\n"

        def build(tf: tarfile.TarFile) -> None:
            info = tarfile.TarInfo("dir/file.txt")
            info.size = len(data)
            tf.addfile(info, io.BytesIO(data))

        dest = self.root / "ok"
        dest.mkdir()
        with tarfile.open(fileobj=_build_tar(build), mode="r:") as tf:
            pack_review_bundle._safe_extract_tar(tf, str(dest))
        self.assertEqual((dest / "dir/file.txt").read_bytes(), data)

    def test_rejects_symlinks_hardlinks_and_traversal(self) -> None:
        def sym(tf: tarfile.TarFile) -> None:
            info = tarfile.TarInfo("evil_sym")
            info.type = tarfile.SYMTYPE
            info.linkname = "/etc/passwd"
            tf.addfile(info)

        def hard(tf: tarfile.TarFile) -> None:
            info = tarfile.TarInfo("evil_lnk")
            info.type = tarfile.LNKTYPE
            info.linkname = "target"
            tf.addfile(info)

        def trav(tf: tarfile.TarFile) -> None:
            payload = b"escape"
            info = tarfile.TarInfo("../escape.txt")
            info.size = len(payload)
            tf.addfile(info, io.BytesIO(payload))

        def absolute(tf: tarfile.TarFile) -> None:
            payload = b"abs"
            info = tarfile.TarInfo("/abs.txt")
            info.size = len(payload)
            tf.addfile(info, io.BytesIO(payload))

        for label, builder in (
            ("symlink", sym),
            ("hardlink", hard),
            ("traversal", trav),
            ("absolute", absolute),
        ):
            dest = self.root / f"bad-{label}"
            dest.mkdir()
            with self.subTest(case=label):
                with tarfile.open(fileobj=_build_tar(builder), mode="r:") as tf:
                    with self.assertRaises(
                        (SystemExit, getattr(tarfile, "FilterError", tarfile.TarError))
                    ):
                        pack_review_bundle._safe_extract_tar(tf, str(dest))


if __name__ == "__main__":
    unittest.main()
