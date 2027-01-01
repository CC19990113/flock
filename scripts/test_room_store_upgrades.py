"""Run with python scripts/test_room_store_upgrades.py from a full, offline checkout.

Use each pinned revision's own FlockStore to create a real database. Only the
current checkout opens those fixtures for upgrade. No user database or worktree
is modified. Cargo's build cache stays in target/room-upgrades.
"""

import io
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import tempfile
import zipfile
from contextlib import closing


ROOT = Path(__file__).resolve().parents[1]
SOURCES = ROOT / "scripts" / "room_store_upgrades"
BUILD = ROOT / "target" / "room-upgrades"
REVISIONS = {
    "master": "f97516ef9906ec848cef44a4586498b8bfd6ee63",
    "pr71": "e22198963cfb96d518f60fa1cd43a6a8a22649fe",
    "pr72": "878abadb628963966653555475477551d8a4f4a6",
}


def materialize(revision, path):
    archive = subprocess.check_output(
        ["git", "archive", "--format=zip", revision, "Cargo.toml", "Cargo.lock",
         "LICENSE", "crates/flock-core", "crates/flock-store"],
        cwd=ROOT,
    )
    with zipfile.ZipFile(io.BytesIO(archive)) as files:
        files.extractall(path)


def run(work, name, source):
    # Distinct path dependencies prevent Cargo from reusing a different
    # snapshot's flock-store even though the package versions are identical.
    runner = work / f"runner-{name}"
    (runner / "src").mkdir(parents=True)
    program = "verify.rs" if name == "integrated" else "seed.rs"
    shutil.copyfile(SOURCES / program, runner / "src" / "main.rs")
    shutil.copyfile(source / "Cargo.lock", runner / "Cargo.lock")
    crates = source / "crates"
    (runner / "Cargo.toml").write_text(
        f"""[workspace]
[package]
name = "room-upgrades-{name}"
version = "0.0.0"
edition = "2024"

[dependencies]
flock-core = {{ path = {json.dumps((crates / "flock-core").as_posix())} }}
flock-store = {{ path = {json.dumps((crates / "flock-store").as_posix())} }}

[features]
default = ["{name}"]
master = []
pr71 = []
pr72 = []
integrated = []
""", encoding="utf-8",
    )
    env = dict(os.environ, CARGO_TARGET_DIR=str(BUILD), TMP=str(work), TEMP=str(work))
    env.setdefault("CARGO_PROFILE_DEV_DEBUG", "0")
    env.setdefault("CARGO_INCREMENTAL", "0")
    env.setdefault("CARGO_BUILD_JOBS", "4")
    subprocess.run(
        ["cargo", "run", "--offline", "--quiet", "--", work / "db"],
        cwd=runner, env=env, check=True,
    )


def inspect(path):
    with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True)) as db:
        if db.execute("PRAGMA integrity_check").fetchall() != [("ok",)]:
            raise RuntimeError(f"integrity error in {path}")
        if db.execute("PRAGMA foreign_key_check").fetchall():
            raise RuntimeError(f"foreign key error in {path}")
        return (
            db.execute("SELECT id, content, reply_to FROM messages ORDER BY id").fetchall(),
            db.execute("SELECT id, message_id, status, attempts FROM deliveries ORDER BY id").fetchall(),
        )


def main():
    BUILD.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=BUILD) as directory:
        work = Path(directory)
        before = {}
        for name, revision in REVISIONS.items():
            print(f"Creating {name} with {revision}", flush=True)
            source = work / name
            materialize(revision, source)
            run(work, name, source)
            before[name] = inspect(work / "db" / name / "flock.db")
        run(work, "integrated", ROOT)
        for name, original in before.items():
            if inspect(work / "db" / name / "flock.db") != original:
                raise RuntimeError(f"message or delivery data changed in {name}")
            print(f"{name}: {len(original[0])} messages, {len(original[1])} deliveries, "
                  "integrity and foreign keys OK")


if __name__ == "__main__":
    main()
