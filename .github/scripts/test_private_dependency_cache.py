import importlib.util
import io
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("private_cache", Path(__file__).with_name("check-private-dependencies.py"))
cache = importlib.util.module_from_spec(spec)
spec.loader.exec_module(cache)


class ArchiveBoundary(unittest.TestCase):
    def archive(self, root, members):
        path = root / "source.tar.gz"
        with tarfile.open(path, "w:gz") as tar:
            for name, kind in members:
                entry = tarfile.TarInfo(name)
                entry.type = kind
                if kind == tarfile.REGTYPE:
                    entry.size = 4
                    tar.addfile(entry, io.BytesIO(b"data"))
                else:
                    entry.linkname = "/outside"
                    tar.addfile(entry)
        return path

    def test_regular_file_is_extracted_within_owned_root(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            cache.extract(self.archive(root, [("adam.git/objects/pack/source", tarfile.REGTYPE)]), root / "unpack")
            output = root / "unpack/adam.git/objects/pack/source"
            self.assertEqual(output.read_bytes(), b"data")
            self.assertEqual(output.stat().st_mode & 0o777, 0o600)

    def test_traversal_links_devices_and_duplicate_entries_are_rejected(self):
        cases = [[(name, kind)] for name, kind in [
            ("../outside", tarfile.REGTYPE), ("/outside", tarfile.REGTYPE),
            ("other/file", tarfile.REGTYPE), ("adam.git/link", tarfile.SYMTYPE),
            ("adam.git/link", tarfile.LNKTYPE), ("adam.git/device", tarfile.CHRTYPE),
        ]]
        cases.append([("adam.git/file", tarfile.REGTYPE)] * 2)
        for members in cases:
            with self.subTest(members=members), tempfile.TemporaryDirectory() as temporary:
                root = Path(temporary)
                with self.assertRaises(ValueError):
                    cache.extract(self.archive(root, members), root / "unpack")

    def test_wrong_checksum_fails_before_any_git_or_cargo_execution(self):
        with tempfile.TemporaryDirectory() as temporary:
            archive = Path(temporary) / "wrong.tar.gz"
            archive.write_bytes(b"untrusted")
            with patch.object(cache.subprocess, "run") as run:
                with self.assertRaisesRegex(ValueError, "checksum"):
                    cache.check(archive)
                run.assert_not_called()


if __name__ == "__main__":
    unittest.main()
