"""Verify Flock build outputs before assembling SHA256SUMS.txt."""

import argparse
import hashlib
import json
import re
import sys
import tempfile
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MANIFEST = "SHA256SUMS.txt"


def release_version(root: Path) -> str:
    desktop = root / "apps/flock-desktop/src-tauri"
    with (root / "Cargo.toml").open("rb") as stream:
        version = tomllib.load(stream)["workspace"]["package"]["version"]
    with (desktop / "Cargo.toml").open("rb") as stream:
        desktop_version = tomllib.load(stream)["package"]["version"]
    tauri = json.loads((desktop / "tauri.conf.json").read_text(encoding="utf-8"))
    if not version == desktop_version == tauri["version"]:
        raise ValueError("Workspace, desktop Cargo and Tauri versions must match")
    return version


def release_files(version: str, *, skip_macos: bool = False) -> dict[str, set[str]]:
    darwin = {"aarch64-apple-darwin", "x86_64-apple-darwin"}
    unix = {"x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"}
    if not skip_macos:
        unix |= darwin
    windows = {
        "flock.exe",
        "flock-iroh-gateway-x86_64-pc-windows-msvc.exe",
        f"Flock_{version}_x64-setup.exe",
    }
    if "-" not in version.partition("+")[0]:
        windows.add(f"Flock_{version}_x64_en-US.msi")
    groups = {
        "SHA256SUMS-windows.txt": windows,
        "SHA256SUMS-cli.txt": {f"flock-v{version}-{target}.tar.gz" for target in unix}
        | {f"flock-v{version}-x86_64-pc-windows-msvc.zip"},
    }
    if not skip_macos:
        groups["SHA256SUMS-macos.txt"] = {
            f"Flock_{version}_arm64.dmg",
            f"Flock_{version}_x86_64.dmg",
        } | {f"flock-iroh-gateway-{target}" for target in darwin}
    return groups


def check_names(source: str, actual: set[str], expected: set[str]) -> None:
    if actual != expected:
        raise ValueError(
            f"{source} has missing files {sorted(expected - actual)} "
            f"and unexpected files {sorted(actual - expected)}"
        )


def read_manifest(path: Path, expected: set[str]) -> dict[str, str]:
    rows = {}
    for number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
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
    parser.add_argument("directory", type=Path, help="Flat directory with the release build outputs")
    parser.add_argument("--check", action="store_true", help="Verify the combined file without writing")
    parser.add_argument("--skip-macos", action="store_true", help="Exclude macOS outputs and manifests")
    args = parser.parse_args()
    try:
        version = release_version(ROOT)
        count = assemble(
            args.directory, version, check=args.check, skip_macos=args.skip_macos
        )
    except (OSError, ValueError, KeyError) as error:
        print(f"Release validation failed: {error}", file=sys.stderr)
        return 1
    action = "Verified" if args.check else "Wrote"
    print(f"{action} {args.directory / MANIFEST} for Flock {version} ({count} files)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
