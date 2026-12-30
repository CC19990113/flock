"""Stage Flock desktop resources and verify final release checksums."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import stat
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MANIFEST = "SHA256SUMS.txt"
WAKE_PATH = Path("antigravity-flock/sidecars/flock-wake")
WAKE_SCRIPT = "flock-sidecar.mjs"
MODULES = ("flock-iroh-gateway", "flock-worktree", "flock-memory")


def require_directory(path: Path) -> None:
    # A Windows junction can redirect the staging tree without being a symlink.
    info = path.lstat()
    if not stat.S_ISDIR(info.st_mode) or (
        os.name == "nt" and info.st_file_attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT
    ):
        raise ValueError(f"Expected a real directory: {path}")


def stage_wake(adapters: Path) -> None:
    """Install only the Node sidecar payload. Its enclosing installer/DMG is hashed."""
    source = ROOT / "adapters"
    target = adapters
    require_directory(source)
    require_directory(target)
    for part in WAKE_PATH.parts:
        source /= part
        target /= part
        require_directory(source)
        target.mkdir(exist_ok=True)
        require_directory(target)

    payload = {}
    for name in ("sidecar.json", WAKE_SCRIPT):
        path = source / name
        if path.is_symlink() or not path.is_file() or not path.stat().st_size:
            raise ValueError(f"Missing, linked or empty flock-wake resource: {path}")
        payload[name] = path.read_bytes()
    manifest = json.loads(payload["sidecar.json"])
    if (
        not isinstance(manifest, dict)
        or manifest.get("command") != "node"
        or manifest.get("args") != [WAKE_SCRIPT]
    ):
        raise ValueError("Expected flock-wake to launch node flock-sidecar.mjs")

    for name, data in payload.items():
        path = target / name
        # Never follow or overwrite an existing file in the staging tree.
        if not path.exists() and not path.is_symlink():
            with path.open("xb") as stream:
                stream.write(data)
            if name == WAKE_SCRIPT and os.name != "nt":
                path.chmod(0o755)
        if path.is_symlink() or not path.is_file() or path.read_bytes() != data:
            raise ValueError(f"Invalid staged flock-wake resource: {path}")
    check_names(str(target), {p.name for p in target.iterdir()}, set(payload))
    if os.name != "nt" and not os.access(target / WAKE_SCRIPT, os.X_OK):
        raise ValueError("Staged flock-wake script is not executable")


def release_version(root: Path) -> str:
    # Only release assembly needs Python 3.11. Staging also runs on macOS.
    import tomllib

    desktop = root / "apps/flock-desktop/src-tauri"
    with (root / "Cargo.toml").open("rb") as stream:
        version = tomllib.load(stream)["workspace"]["package"]["version"]
    with (desktop / "Cargo.toml").open("rb") as stream:
        desktop_version = tomllib.load(stream)["package"]["version"]
    tauri = json.loads((desktop / "tauri.conf.json").read_text(encoding="utf-8"))
    if not version == desktop_version == tauri["version"]:
        raise ValueError("Workspace, desktop Cargo and Tauri versions must match")
    for module in MODULES:
        package = root / "packages" / module / "package.json"
        if json.loads(package.read_text(encoding="utf-8"))["version"] != version:
            raise ValueError(f"{module} npm version must match workspace version {version}")
    return version


def release_files(version: str, *, skip_macos: bool = False) -> dict[str, set[str]]:
    if not isinstance(version, str) or not re.fullmatch(r"[0-9][a-zA-Z0-9.+-]*", version):
        raise ValueError("Invalid release version")
    darwin = {"aarch64-apple-darwin", "x86_64-apple-darwin"}
    linux = {"x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"}
    unix = linux if skip_macos else linux | darwin
    windows = {
        "flock.exe",
        "flock-iroh-gateway-x86_64-pc-windows-msvc.exe",
        "flock-worktree-x86_64-pc-windows-msvc.exe",
        "flock-memory-x86_64-pc-windows-msvc.exe",
        f"Flock_{version}_x64-setup.exe",
    }
    if "-" not in version.partition("+")[0]:
        windows.add(f"Flock_{version}_x64_en-US.msi")
    groups = {
        "SHA256SUMS-windows.txt": windows,
        "SHA256SUMS-linux.txt": {
            f"{binary}-{target}" for binary in MODULES for target in linux
        },
        "SHA256SUMS-cli.txt": {f"flock-v{version}-{target}.tar.gz" for target in unix}
        | {f"flock-v{version}-x86_64-pc-windows-msvc.zip"},
    }
    if not skip_macos:
        groups["SHA256SUMS-macos.txt"] = {
            f"Flock_{version}_arm64.dmg",
            f"Flock_{version}_x86_64.dmg",
        } | {
            f"{binary}-{target}"
            for binary in MODULES
            for target in darwin
        }
    return groups


def check_names(source: str, actual: set[str], expected: set[str]) -> None:
    if actual != expected:
        raise ValueError(
            f"{source} has missing files {sorted(expected - actual)} "
            f"and unexpected files {sorted(actual - expected)}"
        )


def read_manifest(path: Path, expected: set[str]) -> dict[str, str]:
    rows = {}
    # Keep record boundaries identical to the published, LF-only checksum file.
    records = path.read_bytes().decode("ascii").removesuffix("\n").split("\n")
    for number, line in enumerate(records, 1):
        match = re.fullmatch(r"([0-9a-fA-F]{64}) [ *]([a-zA-Z0-9_.+-]+)", line)
        if not match:
            raise ValueError(f"{path.name} line {number} is malformed")
        digest, name = match.groups()
        if name in rows:
            raise ValueError(f"Duplicate entry for {name} in {path.name}")
        rows[name] = digest.lower()
    check_names(path.name, set(rows), expected)
    return rows


def assemble(
    directory: Path, version: str, *, check: bool = False, skip_macos: bool = False
) -> int:
    require_directory(directory)
    groups = release_files(version, skip_macos=skip_macos)
    artifacts = set().union(*groups.values())
    expected = artifacts | set(groups)
    output = directory / MANIFEST
    if check or output.exists():
        expected.add(MANIFEST)
    present = set()
    for entry in directory.iterdir():
        if entry.is_symlink() or not entry.is_file():
            raise ValueError(f"Expected a regular file: {entry.name}")
        present.add(entry.name)
    check_names(str(directory), present, expected)

    rows = {}
    for source, names in groups.items():
        rows.update(read_manifest(directory / source, names))
    for name, expected_hash in sorted(rows.items()):
        path = directory / name
        if not path.stat().st_size:
            raise ValueError(f"Empty release artifact: {name}")
        with path.open("rb") as stream:
            actual = hashlib.file_digest(stream, "sha256").hexdigest()
        if actual != expected_hash:
            raise ValueError(f"SHA-256 mismatch for {name}")

    content = "".join(f"{rows[name]}  {name}\n" for name in sorted(rows)).encode("ascii")
    if check:
        if output.read_bytes() != content:
            raise ValueError(f"{MANIFEST} differs from the verified build outputs")
    else:
        # Leave the last good manifest intact on failed verification or I/O.
        with tempfile.TemporaryDirectory(dir=directory) as temp:
            staged = Path(temp) / MANIFEST
            staged.write_bytes(content)
            staged.replace(output)
    return len(rows)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path, help="Release directory or staged adapters directory")
    parser.add_argument("--stage-wake", action="store_true", help="Copy and verify the Node sidecar")
    parser.add_argument("--check", action="store_true", help="Verify the combined file without writing")
    parser.add_argument("--skip-macos", action="store_true", help="Exclude macOS outputs and manifests")
    args = parser.parse_args()
    try:
        if args.stage_wake:
            if args.check or args.skip_macos:
                parser.error("--stage-wake cannot be combined with release verification options")
            stage_wake(args.directory)
            print(f"Verified flock-wake resources in {args.directory / WAKE_PATH}")
            return 0
        version = release_version(ROOT)
        count = assemble(
            args.directory, version, check=args.check, skip_macos=args.skip_macos
        )
    except (OSError, ValueError, KeyError, TypeError) as error:
        print(f"Release validation failed: {error}", file=sys.stderr)
        return 1
    action = "Verified" if args.check else "Wrote"
    print(f"{action} {args.directory / MANIFEST} for Flock {version} ({count} files)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
