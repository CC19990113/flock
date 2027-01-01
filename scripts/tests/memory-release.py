#!/usr/bin/env python3
"""Check the single executable that Hub and npm install, away from Cargo's libraries."""
import json
import os
from pathlib import Path
import platform
import secrets
import shutil
import subprocess
import sys
import tempfile


def check_dependencies(source: Path) -> None:
    if os.name == "nt":
        # System32 can contain onnxruntime.dll, masking a missing release dependency.
        vswhere = Path(os.environ["ProgramFiles(x86)"]) / "Microsoft Visual Studio/Installer/vswhere.exe"
        matches = subprocess.check_output([
            vswhere, "-utf8", "-latest", "-products", "*",
            "-requires", "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
            "-find", "VC/Tools/MSVC/**/bin/Hostx64/x64/dumpbin.exe",
        ], encoding="utf-8").splitlines()
        if not matches:
            raise RuntimeError("Cannot inspect Memory imports without MSVC dumpbin.exe")
        tool = [matches[0], "/dependents"]
    else:
        tool = ["otool", "-L"] if sys.platform == "darwin" else ["readelf", "-d"]
    dependencies = subprocess.check_output([*tool, source])
    if b"onnxruntime" in dependencies.lower():
        raise RuntimeError(f"{source} requires an unshipped ONNX library\n{dependencies.decode(errors='replace')}")


def check_artifact(source: Path, version: str) -> None:
    check_dependencies(source)
    if sys.platform == "darwin":
        # Both architectures are built on one runner. Don't require Rosetta.
        arch = subprocess.check_output(["lipo", "-archs", source], text=True).strip()
        if arch != platform.machine():
            print(f"Checked dependencies only for {source} ({arch})")
            return

    with tempfile.TemporaryDirectory(prefix="flock-memory-release-") as tmp:
        binary = Path(tmp) / ("flock-memory.exe" if os.name == "nt" else "flock-memory")
        shutil.copy(source, binary)
        env = {"PATH": os.defpath, "FLOCK_HOME": tmp, "FLOCK_MODULE_TOKEN": secrets.token_hex(16)}
        if os.name == "nt":
            env["SystemRoot"] = os.environ["SystemRoot"]
        # Closed stdin makes the sidecar exit cleanly just after its ready event.
        output = subprocess.check_output(
            [binary, "serve", "--port", "0"], stdin=subprocess.DEVNULL,
            cwd=tmp, env=env, timeout=20,
        )
        ready = json.loads(output)
        if ready.get("type") != "ready" or ready.get("version") != version or not ready.get("port"):
            raise RuntimeError(f"Unexpected readiness event for {source}: {ready}")
        print(f"Verified standalone {source} {version}")


if __name__ == "__main__":
    package = Path(__file__).resolve().parents[2] / "packages/flock-memory/package.json"
    expected = json.loads(package.read_bytes())["version"]
    check_artifact(Path(sys.argv[1]), expected)
