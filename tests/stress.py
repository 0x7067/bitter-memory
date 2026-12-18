"""Run with python3 tests/stress.py target/release/bm on a POSIX host.

Uses only ephemeral homes, synthetic spool records, and an isolated local server.
Latency includes process startup, stdin, durable append and dispatch, excluding
the detached uploader. Compare releases on the same host and filesystem.
"""
import http.client
import json
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager
from pathlib import Path


def spool(home):
    return home / ".local/share/bitter-memory/spool"


def seed(home, lane):
    folder = spool(home)
    folder.mkdir(parents=True, exist_ok=True)
    session = dict(session_id=f"lane-{lane}", agent="codex", host=f"host-{lane}")
    for start in range(0, 2500, 100):
        with (folder / f"{start:04}.jsonl").open("x") as f:
            print(json.dumps(dict(session=session)), file=f)
            for i in range(start, start + 100):
                key = f"{lane}-{i}"
                event = dict(session_id=session["session_id"], event_type="user_message",
                             role="user", dedupe_key=key, content=f"résumé 🧪 {key}",
                             ts_ms=1750000000000 + i)
                print(json.dumps(dict(event=event)), file=f)


@contextmanager
def server(binary, address, env):
    proc = subprocess.Popen([binary, "serve", "--bind", address], env=env)
    try:
        for _ in range(500):
            if proc.poll() is not None:
                raise RuntimeError("server exited during startup")
            try:
                with socket.create_connection(address.rsplit(":", 1), timeout=1):
                    break
            except OSError:
                time.sleep(.01)
        else:
            raise TimeoutError("server did not start")
        yield proc
    finally:
        proc.kill()
        proc.wait(timeout=10)


def verify_auth(address):
    for method, route in [
        ("GET", "stats"), ("GET", "l0/context"), ("POST", "sessions/upsert"),
        ("POST", "events/batch"), ("POST", "tools/sessions_query"), ("POST", "consolidate"),
    ]:
        for headers in [{}, {"Authorization": "Bearer invalid"}]:
            with closing(http.client.HTTPConnection(address, timeout=5)) as conn:
                conn.request(method, "/v1/" + route, headers=headers)
                response = conn.getresponse()
                assert response.status == 401 and not response.read(), route
    print("verified 12 denials across 6 protected HTTP routes")


def run(binary, root):
    db = root / "memory.db"
    homes = [root / str(i) for i in range(4)]
    hooks = root / "hooks"
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        address = "127.0.0.1:%d" % sock.getsockname()[1]
        env = dict(HOME=str(root), BM_DB_PATH=str(db), BM_HOST="stress", BM_TOKEN="fixture",
                   BM_SERVER_URL="http://" + address)
        timings = []
        for i in range(200):
            data = json.dumps(dict(session_id="hooks", prompt=str(i), event_id=str(i))).encode()
            start = time.perf_counter_ns()
            subprocess.run([binary, "hook", "codex", "user-prompt"], input=data,
                           env=dict(env, HOME=str(hooks)), check=True)
            timings.append((time.perf_counter_ns() - start) / 1e6)
        timings.sort()
        print("offline hook ms, n=200", {f"p{p}": round(timings[p * 2 - 1], 3)
                                        for p in (50, 95, 99)})

    def flush(home):
        return subprocess.run([binary, "flush"], env=dict(env, HOME=str(home)),
                              capture_output=True, timeout=60)

    def drain(pool):
        for result in pool.map(flush, homes + [hooks]):
            if result.returncode:
                raise RuntimeError(result.stderr.decode())

    with ThreadPoolExecutor(4) as pool:
        for lane, home in enumerate(homes):
            seed(home, lane)
        with server(binary, address, env) as proc, closing(sqlite3.connect(db)) as conn:
            jobs = [pool.submit(flush, home) for home in homes]
            deadline = time.monotonic() + 30
            while time.monotonic() < deadline:
                n = conn.execute("SELECT count(*) FROM events WHERE session_id!='hooks'").fetchone()[0]
                if n:
                    proc.kill()
                    proc.wait(timeout=10)
                    break
                time.sleep(.002)
            else:
                raise TimeoutError("no committed transaction before crash")
            interrupted = sum(job.result().returncode != 0 for job in jobs)
            if n >= 10000 or not interrupted:
                raise RuntimeError("missed crash window")
            print("observed before SIGKILL", n, "interrupted uploaders", interrupted)

        with server(binary, address, env):
            drain(pool)
            verify_auth(address)
            # Simulate complete loss of acknowledgements from every client.
            for lane, home in enumerate(homes):
                seed(home, lane)
            drain(pool)

    with closing(sqlite3.connect(db)) as conn:
        assert conn.execute("PRAGMA integrity_check").fetchall() == [("ok",)]
        assert not conn.execute("PRAGMA foreign_key_check").fetchall()
        for lane in range(4):
            session = f"lane-{lane}"
            rows = conn.execute("SELECT dedupe_key,content,ts_ms FROM events WHERE session_id=?",
                                (session,)).fetchall()
            assert len(rows) == 2500
            assert set(rows) == {(f"{lane}-{i}", f"résumé 🧪 {lane}-{i}", 1750000000000 + i)
                                 for i in range(2500)}
            assert conn.execute("SELECT event_count FROM sessions WHERE session_id=?",
                                (session,)).fetchone() == (2500,)
        prompts = conn.execute("SELECT content FROM events WHERE session_id='hooks'").fetchall()
        assert sorted(prompts) == sorted((str(i),) for i in range(200))
        assert conn.execute("SELECT count(*) FROM events").fetchone() == (10200,)
    print("verified 10000 distinct replayed events and 200 offline hooks")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("run without -O to enable integrity assertions")
    with tempfile.TemporaryDirectory() as directory:
        run(Path(sys.argv[1]).resolve(strict=True), Path(directory))
