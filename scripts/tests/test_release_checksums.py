import hashlib
import tempfile
import unittest
from pathlib import Path

from scripts.release_checksums import MANIFEST, ROOT, assemble, release_files, release_version


class ReleaseChecksumsTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.directory = Path(temp.name)
        self.manifest = self.directory / MANIFEST

    def fixtures(self, version):
        for source, names in release_files(version).items():
            rows = []
            for name in sorted(names, reverse=True):
                data = name.encode("ascii")
                (self.directory / name).write_bytes(data)
                rows.append(f"{hashlib.sha256(data).hexdigest()}  {name}\n")
            (self.directory / source).write_bytes("".join(rows).encode("ascii"))

    def test_project_versions_and_round_trip(self):
        version = release_version(ROOT)
        self.fixtures(version)
        count = assemble(self.directory, version)
        original = self.manifest.read_bytes()
        self.assertNotIn(b"\r", original)
        self.assertTrue(original.endswith(b"\n"))
        names = [line.split(b"  ")[1] for line in original.splitlines()]
        self.assertEqual(names, sorted(set(names)))
        self.assertEqual(len(names), count)
        self.assertEqual(assemble(self.directory, version, check=True), count)
        self.manifest.write_bytes(b"stale\n")
        with self.assertRaisesRegex(ValueError, "differs"):
            assemble(self.directory, version, check=True)
        self.assertEqual(self.manifest.read_bytes(), b"stale\n")

    def test_prerelease_has_no_msi(self):
        self.fixtures("1.0.0-beta.1")
        self.assertEqual(assemble(self.directory, "1.0.0-beta.1"), 12)
        self.assertNotIn(b".msi", self.manifest.read_bytes())
        with self.assertRaisesRegex(ValueError, "missing files"):
            assemble(self.directory, "1.0.0-beta.2")

    def test_stable_requires_msi_even_if_omitted_from_windows_list(self):
        self.fixtures("1.0.0")
        self.assertEqual(assemble(self.directory, "1.0.0"), 13)
        (self.directory / "Flock_1.0.0_x64_en-US.msi").unlink()
        with self.assertRaisesRegex(ValueError, "en-US.msi"):
            assemble(self.directory, "1.0.0")

    def test_tamper_does_not_overwrite_previous_manifest(self):
        self.fixtures("1.0.0")
        self.manifest.write_bytes(b"previous\n")
        (self.directory / "flock.exe").write_bytes(b"changed")
        with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
            assemble(self.directory, "1.0.0")
        self.assertEqual(self.manifest.read_bytes(), b"previous\n")

    def test_rejects_duplicate_missing_and_unsafe_rows(self):
        self.fixtures("1.0.0")
        source = self.directory / "SHA256SUMS-macos.txt"
        data = source.read_bytes()
        for invalid in (data + data, b"", data.replace(b"  Flock_", b"  ../Flock_")):
            with self.subTest(invalid=invalid):
                source.write_bytes(invalid)
                with self.assertRaises(ValueError):
                    assemble(self.directory, "1.0.0")
                self.assertFalse(self.manifest.exists())

    def test_unlisted_file_and_empty_archive(self):
        self.fixtures("1.0.0")
        extra = self.directory / "leftover.exe"
        extra.touch()
        with self.assertRaisesRegex(ValueError, "leftover.exe"):
            assemble(self.directory, "1.0.0")
        extra.unlink()
        next(self.directory.glob("*.zip")).write_bytes(b"")
        with self.assertRaisesRegex(ValueError, "Empty release artifact"):
            assemble(self.directory, "1.0.0")
