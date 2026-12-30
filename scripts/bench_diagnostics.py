"""Local storage comparison. Uses only generated metadata in temporary directories."""
import json
import multiprocessing as mp
import os
from pathlib import Path
import sqlite3
from statistics import median
import tempfile
from time import perf_counter as clock

SOURCES = ("daemon", "process", "native", "frontend")
BATCH, BATCHES, KEEP = 50, 60, 30


def db(root):
    conn = sqlite3.connect(root / "events.db", timeout=5)
    conn.execute("PRAGMA journal_mode=WAL")
    conn.execute("PRAGMA synchronous=NORMAL")
    conn.execute("CREATE TABLE IF NOT EXISTS events(src, n INTEGER, level, body, PRIMARY KEY(src,n))")
    conn.execute("CREATE INDEX IF NOT EXISTS recent ON events(level,n DESC)")
    return conn


def insert(conn, rows):
    with conn:
        conn.executemany("INSERT INTO events VALUES (?,?,?,?)", rows)
        source, last, *_ = rows[-1]
        conn.execute("DELETE FROM events WHERE src=? AND n<=?", (source, last - BATCH * KEEP))


def write(root, mode, src, start, result):
    conn = db(root) if mode != "jsonl" else None
    samples = [[(src, n, "error" if n % 7 == 0 else "info", f"checkpoint {n} " + "x" * 192)
                for n in range(i * BATCH, (i + 1) * BATCH)] for i in range(BATCHES)]
    start.wait()
    begin = clock()
    for i, batch in enumerate(samples):
        if mode != "sqlite":
            path = root / f"{src}.{i // 10}.jsonl"
            with path.open("a") as file:
                file.writelines(json.dumps(row) + "\n" for row in batch)
            if i >= KEEP and i % 10 == 0:
                (root / f"{src}.{(i - KEEP) // 10}.jsonl").unlink()
        if conn:
            insert(conn, batch)
    result.put(clock() - begin)
    if conn:
        conn.close()


def crash(root, mode):
    if mode != "sqlite":
        path = root / f"daemon.{(BATCHES - 1) // 10}.jsonl"
        with path.open("ab", buffering=0) as file:
            file.write(b'["daemon",')
    if mode != "jsonl":
        conn = db(root)
        conn.execute("INSERT INTO events VALUES ('daemon',-1,'error','unfinished')")
    os._exit(17)


def scan(root):
    for file in root.glob("*.jsonl"):
        with file.open() as lines:
            for line in lines:
                if line.endswith("\n"):
                    yield json.loads(line)


def run(mode):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        if mode != "jsonl":
            db(root).close()
        start = mp.Barrier(len(SOURCES), timeout=30)
        result = mp.Queue()
        workers = [mp.Process(target=write, args=(root, mode, s, start, result)) for s in SOURCES]
        for p in workers:
            p.start()
        for p in workers:
            p.join()
            assert p.exitcode == 0
        seconds = max(result.get() for _ in workers)
        size = sum(f.stat().st_size for f in root.iterdir())
        p = mp.Process(target=crash, args=(root, mode))
        p.start()
        p.join()
        assert p.exitcode == 17
        begin = clock()
        if mode == "hybrid":
            for path in root.glob("events.db*"):
                path.unlink()  # Force index rebuild from the retained segments.
            conn = db(root)
            with conn:
                conn.executemany("INSERT INTO events VALUES (?,?,?,?)", scan(root))
        elif mode == "sqlite":
            conn = db(root)
        else:
            conn = None
        count = conn.execute("SELECT count(*) FROM events").fetchone()[0] if conn else sum(1 for _ in scan(root))
        assert count == KEEP * BATCH * len(SOURCES)
        recovery = clock() - begin
        times = []
        for _ in range(20):
            begin = clock()
            if conn:
                rows = conn.execute("SELECT * FROM events WHERE level='error' AND body LIKE '%checkpoint%' ORDER BY n DESC LIMIT 100").fetchall()
            else:
                rows = sorted((row for row in scan(root) if row[2] == "error" and "checkpoint" in row[3]),
                              key=lambda row: -row[1])[:100]
            times.append(clock() - begin)
            assert len(rows) == 100 and rows[0][1] == 2996
        begin = clock()
        if conn:
            with conn:
                conn.execute("DELETE FROM events")
            conn.close()
        for path in root.glob("*.jsonl"):
            path.unlink()
        cleanup = clock() - begin
        print(f"{mode}: {len(SOURCES)*BATCH*BATCHES/seconds:.0f} rows/s, {size/1024:.0f} KiB, "
              f"median query {median(times)*1000:.3f} ms, recovery {recovery*1000:.3f} ms, "
              f"clear {cleanup*1000:.3f} ms, {count} retained")


if __name__ == "__main__":
    for kind in ("jsonl", "sqlite", "hybrid"):
        run(kind)
