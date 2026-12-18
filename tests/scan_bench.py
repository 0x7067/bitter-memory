"""Run python3 tests/scan_bench.py OLD_BM NEW_BM --sessions 2000 for ~16 GB.

The smaller default is for smoke checks. Wall clocks include CLI startup. Each
session has 1,000 events with 7 KiB of JSON metadata, a cost sample every
100 events, and one event per second. No system cache flushes or private data.
"""
import argparse
import json
import shutil
import sqlite3
import statistics
import subprocess
import tempfile
import time
from contextlib import closing
from pathlib import Path

START = 1750000000000


def run(binary, root, *args):
    start = time.monotonic()
    p = subprocess.run([binary, *args], capture_output=True, text=True, check=False,
                       env={"HOME": str(root), "BM_DB_PATH": str(root / "bench.db")})
    elapsed = time.monotonic() - start
    if p.returncode:
        if args[0] == "query" and "interrupt" in p.stderr.lower():
            return elapsed, None
        raise RuntimeError(p.stderr)
    return elapsed, json.loads(p.stdout)


def seed(binary, root, sessions):
    if sessions < 1 or shutil.disk_usage(root).free < sessions * 12_000_000:
        raise ValueError("Choose a positive size with at least 12 MB free per session")
    run(binary, root, "status")
    with closing(sqlite3.connect(root / "bench.db")) as c:
        c.execute("PRAGMA synchronous=OFF")  # Disposable fixture generation only.
        c.execute("""CREATE TEMP TABLE samples AS
                 WITH RECURSIVE nums(n) AS (
                     SELECT 1 UNION ALL SELECT n+1 FROM nums WHERE n<1000
                 ) SELECT n, CASE WHEN n%100=0 THEN
                 '{"usage":{"input_tokens":40,"output_tokens":10,"cost_usd":0.01},"raw":"'
                 ELSE '{"raw":"' END || ? || '"}' AS metadata FROM nums""", ("x"*7168,))
        for i in range(sessions):
            sid, start = f"session-{i}", START + i * 1000000
            c.execute("""INSERT INTO sessions(session_id,agent,host,started_at,
                      last_event_at,updated_at,event_count,turn_count)
                      VALUES(?, 'codex', ?, ?, ?, ?, 1000, 250)""",
                      (sid, f"host-{i%4}", start, start+999000, start+999000))
            c.execute("""INSERT INTO events(session_id,seq,dedupe_key,ts_ms,
                      event_type,role,tool_name,content,metadata_json)
                      SELECT ?1,n,?1||'-'||n,?2+(n-1)*1000,
                      CASE n%4 WHEN 0 THEN 'assistant_message' WHEN 1 THEN 'user_message'
                      WHEN 2 THEN 'tool_call' ELSE 'tool_result' END,
                      CASE n%4 WHEN 0 THEN 'assistant' WHEN 1 THEN 'user' ELSE 'tool' END,
                      CASE WHEN n%4>=2 THEN 'shell' ELSE '' END,
                      'check build result '||n,metadata FROM samples""", (sid, start))
            if i % 10 == 9:
                c.commit()
        c.commit()


def measure(binary, root, sessions, repeats, final=False):
    cutoff = START + (sessions-1)*1000000
    queries = [
        ("recent", f"SELECT tool_name,count(*) FROM events WHERE ts_ms>={cutoff} "
         "AND event_type='tool_call' GROUP BY tool_name", [["shell", 250]]),
        ("history", "SELECT role,count(*) FROM events GROUP BY role ORDER BY role",
         [["assistant", sessions*250], ["tool", sessions*500], ["user", sessions*250]]),
        ("cost", "SELECT round(sum(cost_usd),2) FROM event_usage" if final else
         "SELECT round(sum(json_extract(metadata_json,'$.usage.cost_usd')),2) FROM events",
         [[sessions/10]]),
    ]
    for name, sql, expected in queries:
        _, plan = run(binary, root, "query", "EXPLAIN QUERY PLAN "+sql)
        print(name, plan["rows"], flush=True)
        timings, interrupted = [], 0
        for _ in range(repeats):
            duration, result = run(binary, root, "query", sql)
            if result is None:
                interrupted += 1
            elif result["rows"] != expected or result["truncated"]:
                raise AssertionError((sql, expected, result))
            timings.append(round(duration*1000, 2))
        print(name, "ms", timings, "median", statistics.median(timings),
              "interrupted", interrupted, flush=True)
        if final and interrupted:
            raise TimeoutError(sql)


def upgrade(binary, root):
    db = root / "bench.db"
    size = db.stat().st_size
    elapsed, _ = run(binary, root, "reindex", "--db", str(db))
    print("initial bytes", size, "growth bytes", db.stat().st_size-size,
          "reindex seconds", round(elapsed, 3), flush=True)
    with closing(sqlite3.connect(db)) as c:
        print("index sizes", c.execute("""SELECT name, sum(pgsize) FROM dbstat
              WHERE name IN (SELECT name FROM sqlite_master WHERE type='index'
              AND tbl_name IN ('events','event_usage')) GROUP BY name""").fetchall())


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("old")
    parser.add_argument("new")
    parser.add_argument("--sessions", type=int, default=10)
    parser.add_argument("--repeats", type=int, default=3)
    args = parser.parse_args()
    if args.repeats < 1:
        parser.error("provide at least one repeat")
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        seed(args.old, root, args.sessions)
        measure(args.old, root, args.sessions, args.repeats)
        upgrade(args.new, root)
        measure(args.new, root, args.sessions, args.repeats, final=True)
