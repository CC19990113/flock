import hashlib
import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from scripts.release_checksums import (
    MANIFEST,
    ROOT,
    WAKE_PATH,
    WAKE_SCRIPT,
    assemble,
    main,
    release_files,
    release_version,
    stage_wake,
)


class ReleaseChecksumsTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.directory = Path(temp.name)
        self.manifest = self.directory / MANIFEST

    def fixtures(self, version, *, skip_macos=False):
        for source, names in release_files(version, skip_macos=skip_macos).items():
            rows = []
            for name in sorted(names, reverse=True):
                data = name.encode("ascii")
                (self.directory / name).write_bytes(data)
                rows.append(f"{hashlib.sha256(data).hexdigest()}  {name}\n")
            (self.directory / source).write_bytes("".join(rows).encode("ascii"))

    def test_stage_wake_from_checkout(self):
        with mock.patch("sys.argv", ["release_checksums.py", "--stage-wake", str(self.directory)]):
            self.assertEqual(main(), 0)
        wake = self.directory / WAKE_PATH
        self.assertEqual({p.name for p in wake.iterdir()}, {"sidecar.json", "flock-sidecar.mjs"})
        for path in wake.iterdir():
            self.assertEqual(path.read_bytes(), (ROOT / "adapters" / WAKE_PATH / path.name).read_bytes())
        if os.name != "nt":
            self.assertTrue(os.access(wake / WAKE_SCRIPT, os.X_OK))
        stage_wake(self.directory)
        (wake / WAKE_SCRIPT).write_text("changed", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, "Invalid staged"):
            stage_wake(self.directory)

    def test_rejects_missing_empty_or_redirected_wake(self):
        source = self.directory / "adapters" / WAKE_PATH
        source.mkdir(parents=True)
        staged = self.directory / "staged"
        staged.mkdir()
        manifest = source / "sidecar.json"
        script = source / WAKE_SCRIPT
        with mock.patch("scripts.release_checksums.ROOT", self.directory):
            with self.assertRaisesRegex(ValueError, "sidecar.json"):
                stage_wake(staged)
            manifest.write_text("{}", encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "flock-sidecar.mjs"):
                stage_wake(staged)
            script.touch()
            with self.assertRaisesRegex(ValueError, "empty"):
                stage_wake(staged)
            script.write_text("export {}", encoding="utf-8")
            for data in ("{", "[]", "{}", json.dumps({"command": "node", "args": ["../other.mjs"]})):
                with self.subTest(data=data), self.assertRaises(ValueError):
                    manifest.write_text(data, encoding="utf-8")
                    stage_wake(staged)
            self.assertFalse((staged / WAKE_PATH / WAKE_SCRIPT).exists())

    def test_rejects_non_directory_and_non_file_wake_paths(self):
        wrong_root = self.directory / "file"
        wrong_root.touch()
        with self.assertRaisesRegex(ValueError, "real directory"):
            stage_wake(wrong_root)
        (self.directory / WAKE_PATH / WAKE_SCRIPT).mkdir(parents=True)
        with self.assertRaisesRegex(ValueError, "Invalid staged"):
            stage_wake(self.directory)
        with self.assertRaisesRegex(ValueError, "regular file"):
            assemble(self.directory, "1.0.0")

    def test_rejects_unexpected_wake_resources_and_standalone_artifacts(self):
        stage_wake(self.directory)
        (self.directory / WAKE_PATH / "flock-sidecar.test.mjs").touch()
        with self.assertRaisesRegex(ValueError, "unexpected"):
            stage_wake(self.directory)
        release = self.directory / "release"
        release.mkdir()
        (release / "flock-wake.exe").touch()
        with self.assertRaisesRegex(ValueError, "flock-wake.exe"):
            assemble(release, "1.0.0")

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

    def test_exact_release_names_and_binary_rows(self):
        version = "1.0.0"
        darwin = {"aarch64-apple-darwin", "x86_64-apple-darwin"}
        unix = darwin | {"aarch64-unknown-linux-gnu", "x86_64-unknown-linux-gnu"}
        self.assertEqual(release_files(version), {
            "SHA256SUMS-cli.txt": {f"flock-v1.0.0-{t}.tar.gz" for t in unix}
            | {"flock-v1.0.0-x86_64-pc-windows-msvc.zip"},
            "SHA256SUMS-linux.txt": {
                f"{binary}-{t}"
                for binary in ("flock-iroh-gateway", "flock-worktree", "flock-memory")
                for t in ("aarch64-unknown-linux-gnu", "x86_64-unknown-linux-gnu")
            },
            "SHA256SUMS-macos.txt": {"Flock_1.0.0_arm64.dmg", "Flock_1.0.0_x86_64.dmg"}
            | {
                f"{binary}-{t}"
                for binary in ("flock-iroh-gateway", "flock-worktree", "flock-memory")
                for t in darwin
            },
            "SHA256SUMS-windows.txt": {
                "flock.exe",
                "flock-iroh-gateway-x86_64-pc-windows-msvc.exe",
                "flock-worktree-x86_64-pc-windows-msvc.exe",
                "flock-memory-x86_64-pc-windows-msvc.exe",
                "Flock_1.0.0_x64-setup.exe",
                "Flock_1.0.0_x64_en-US.msi",
            },
        })
        self.fixtures(version)
        assemble(self.directory, version)
        original = self.manifest.read_bytes()
        source = self.directory / "SHA256SUMS-cli.txt"
        rows = [line.split(b"  ") for line in source.read_bytes().splitlines()]
        source.write_bytes(b"\n".join(d.upper() + b" *" + n for d, n in rows))
        assemble(self.directory, version)
        self.assertEqual(self.manifest.read_bytes(), original)

    def test_module_matrix(self):
        for version in ("1.0.0", "1.0.0-beta.1"):
            for skip in (True, False):
                with self.subTest(version=version, skip=skip):
                    groups = release_files(version, skip_macos=skip)
                    names = set().union(*groups.values())
                    for binary in ("flock-worktree", "flock-memory", "flock-iroh-gateway"):
                        expected = {f"{binary}-x86_64-pc-windows-msvc.exe"}
                        for arch in ("x86_64", "aarch64"):
                            expected.add(f"{binary}-{arch}-unknown-linux-gnu")
                            if not skip:
                                expected.add(f"{binary}-{arch}-apple-darwin")
                        self.assertEqual({n for n in names if n.startswith(binary)}, expected)

    def test_linux_manifest_and_binaries_are_required_without_macos(self):
        self.fixtures("1.0.0", skip_macos=True)
        source = self.directory / "SHA256SUMS-linux.txt"
        lines = source.read_bytes().splitlines(keepends=True)
        source.write_bytes(b"".join(lines[1:]))
        with self.assertRaisesRegex(ValueError, "missing files"):
            assemble(self.directory, "1.0.0", skip_macos=True)
        source.write_bytes(b"".join(lines))
        (self.directory / "flock-memory-aarch64-unknown-linux-gnu").write_bytes(b"changed")
        with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
            assemble(self.directory, "1.0.0", skip_macos=True)

    def test_rejects_mismatched_npm_version(self):
        real_read = Path.read_text
        for module in ("flock-worktree", "flock-memory", "flock-iroh-gateway"):
            def read_text(path, **kwargs):
                if path == ROOT / "packages" / module / "package.json":
                    return '{"version":"0.0.0"}'
                return real_read(path, **kwargs)

            with self.subTest(module=module), mock.patch.object(Path, "read_text", read_text):
                with self.assertRaisesRegex(ValueError, module):
                    release_version(ROOT)

    def test_rejects_invalid_version(self):
        for version in (None, 1, [], "", "1.0/2", "1.0.0\n", "1.0 *"):
            with self.subTest(version=version), self.assertRaisesRegex(ValueError, "version"):
                release_files(version)

    def test_rejects_linked_or_missing_files(self):
        self.fixtures("1.0.0")
        assemble(self.directory, "1.0.0")
        for name in ("flock.exe", "SHA256SUMS-cli.txt", MANIFEST):
            with self.subTest(name=name):
                path = self.directory / name
                original = path.read_bytes()
                path.unlink()
                with self.assertRaisesRegex(ValueError, "missing"):
                    assemble(self.directory, "1.0.0", check=True)
                if os.name != "nt":
                    path.symlink_to("SHA256SUMS-windows.txt")
                    with self.assertRaisesRegex(ValueError, "regular file"):
                        assemble(self.directory, "1.0.0", check=True)
                    path.unlink()
                path.write_bytes(original)

    def test_failed_replace_preserves_previous_manifest(self):
        self.fixtures("1.0.0")
        self.manifest.write_bytes(b"previous\n")
        with mock.patch.object(Path, "replace", side_effect=OSError("replace failed")):
            with self.assertRaises(OSError):
                assemble(self.directory, "1.0.0")
        self.assertEqual(self.manifest.read_bytes(), b"previous\n")

    def test_invalid_metadata_returns_failure(self):
        with mock.patch("sys.argv", ["release_checksums.py", "--check", str(self.directory)]), \
                mock.patch("scripts.release_checksums.release_version", return_value=42), \
                mock.patch("sys.stderr") as stderr:
            self.assertEqual(main(), 1)
            self.assertTrue(stderr.write.called)

    def test_prerelease_has_no_msi(self):
        self.fixtures("1.0.0-beta.1")
        self.assertEqual(assemble(self.directory, "1.0.0-beta.1"), 24)
        self.assertNotIn(b".msi", self.manifest.read_bytes())
        with self.assertRaisesRegex(ValueError, "missing files"):
            assemble(self.directory, "1.0.0-beta.2")

    def test_skip_macos_excludes_macos_assets_and_darwin_cli(self):
        version = "1.0.0-beta.1"
        groups = release_files(version, skip_macos=True)
        self.assertEqual(set(groups), {"SHA256SUMS-windows.txt", "SHA256SUMS-linux.txt", "SHA256SUMS-cli.txt"})
        self.assertEqual(
            set().union(*groups.values()),
            {
                "flock.exe",
                "flock-iroh-gateway-x86_64-pc-windows-msvc.exe",
                "flock-worktree-x86_64-pc-windows-msvc.exe",
                "flock-memory-x86_64-pc-windows-msvc.exe",
                f"Flock_{version}_x64-setup.exe",
                f"flock-v{version}-aarch64-unknown-linux-gnu.tar.gz",
                f"flock-v{version}-x86_64-unknown-linux-gnu.tar.gz",
                f"flock-v{version}-x86_64-pc-windows-msvc.zip",
            } | release_files(version)["SHA256SUMS-linux.txt"],
        )
        self.fixtures(version, skip_macos=True)
        count = assemble(self.directory, version, skip_macos=True)
        self.assertEqual(count, 14)
        content = self.manifest.read_bytes()
        self.assertNotIn(b"darwin", content)
        self.assertNotIn(b".dmg", content)
        self.assertEqual(assemble(self.directory, version, check=True, skip_macos=True), count)
        with self.assertRaisesRegex(ValueError, "missing files"):
            assemble(self.directory, version)

    def test_skip_macos_cli_flag(self):
        version = release_version(ROOT)
        self.fixtures(version, skip_macos=True)
        expected = sum(len(names) for names in release_files(version, skip_macos=True).values())
        with mock.patch("sys.argv", ["release_checksums.py", "--skip-macos", str(self.directory)]):
            self.assertEqual(main(), 0)
        self.assertEqual(assemble(self.directory, version, check=True, skip_macos=True), expected)

    def test_stable_requires_msi_even_if_omitted_from_windows_list(self):
        self.fixtures("1.0.0")
        self.assertEqual(assemble(self.directory, "1.0.0"), 25)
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
        for invalid in (
            data + data, b"", data.replace(b"  Flock_", b"  ../Flock_"),
            data.replace(b"  Flock_", b"  ..\\Flock_"), data.replace(b"  Flock_", b"  /Flock_"),
        ):
            with self.subTest(invalid=invalid):
                source.write_bytes(invalid)
                with self.assertRaises(ValueError):
                    assemble(self.directory, "1.0.0")
                self.assertFalse(self.manifest.exists())

    def test_rejects_non_lf_separators_and_invalid_encoding(self):
        self.fixtures("1.0.0")
        source = self.directory / "SHA256SUMS-macos.txt"
        original = source.read_bytes()
        for sep in (b"\r\n", b"\r", b"\v", b"\f", b"\xc2\x85", b"\xe2\x80\xa8", b"\xff"):
            with self.subTest(sep=sep):
                source.write_bytes(original.replace(b"\n", sep))
                with self.assertRaises(ValueError):
                    assemble(self.directory, "1.0.0")

    def test_skip_macos_still_checks_installer_and_rejects_extra_assets(self):
        version = "1.0.0+build-1"
        self.fixtures(version, skip_macos=True)
        self.assertEqual(assemble(self.directory, version, skip_macos=True), 15)
        extra = self.directory / "SHA256SUMS-macos.txt"
        extra.touch()
        with self.assertRaisesRegex(ValueError, "unexpected"):
            assemble(self.directory, version, skip_macos=True)
        extra.unlink()
        next(self.directory.glob("*setup.exe")).write_bytes(b"changed")
        with self.assertRaisesRegex(ValueError, "SHA-256 mismatch"):
            assemble(self.directory, version, check=True, skip_macos=True)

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
