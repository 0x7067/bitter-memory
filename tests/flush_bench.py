"""Run python3 tests/flush_bench.py OLD_BM NEW_BM on Linux.

Time the spool reader and HTTP uploader against a local acknowledgement stub.
Compare client CPU time, excluding fixture setup, server CPU and SQLite.
"""
import json
import resource
import statistics
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path


class Receiver(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_POST(self):
        batch = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path != "/v1/events/batch" or batch != self.server.expected:
            self.send_error(400)
            return
        self.server.received += 1
        reply = json.dumps({"inserted": len(batch["events"])}).encode()
        self.send_response_only(200)
        self.send_header("Content-Length", str(len(reply)))
        self.end_headers()
        self.wfile.write(reply)


def cpu():
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    return usage.ru_utime + usage.ru_stime


def compare(old, new):
    events = [dict(session_id="test", event_type="user_message", role="user",
                   content="hello", metadata={"parts": [{"text": "abc"}] * 16},
                   tool_name="", seq=None, ts_ms=1750000000000, dedupe_key=str(i))
              for i in range(500)]
    data = "".join(json.dumps({"event": event}) + "\n" for event in events)
    with HTTPServer(("127.0.0.1", 0), Receiver) as server, tempfile.TemporaryDirectory() as home:
        server.expected = {"sessions": [], "events": events}
        threading.Thread(target=server.serve_forever, daemon=True).start()
        env = dict(HOME=home, BM_SERVER_URL=f"http://127.0.0.1:{server.server_port}")
        spool = Path(home) / ".local/share/bitter-memory/spool"
        spool.mkdir(parents=True)
        samples = {old: [], new: []}
        for binary in [old, new, new, old] * 3:
            server.received = 0
            for i in range(20):
                (spool / f"{i}.jsonl").write_text(data)
            start = cpu()
            subprocess.run([binary, "flush"], env=env, check=True, stdout=subprocess.DEVNULL,
                           timeout=30)
            samples[binary].append(cpu() - start)
            if server.received != 20:
                raise RuntimeError("missing batches")
        server.shutdown()
        for binary, times in samples.items():
            print(f"{binary}: median client CPU {statistics.median(times)*1000:.1f} ms")


if __name__ == "__main__":
    compare(*sys.argv[1:])
