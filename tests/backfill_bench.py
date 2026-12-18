"""Compare release binaries on synthetic Codex JSONL, including CLI startup.

Run python3 tests/backfill_bench.py OLD_BM NEW_BM on the same host.
Dry runs include parsing, event creation and hashing, excluding spool and DB writes.
"""
import json
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path


def measure(binary, home, records):
    start = time.perf_counter()
    output = subprocess.check_output(
        [binary, "backfill", "--source", "codex", "--dry-run"],
        env={"HOME": str(home)},
    )
    elapsed = time.perf_counter() - start
    if json.loads(output) != {"records": records, "dry_run": True}:
        raise RuntimeError(output)
    return elapsed


def compare(old, new, records=20000):
    with tempfile.TemporaryDirectory() as directory:
        home = Path(directory)
        path = home / ".codex/sessions/bench.jsonl"
        path.parent.mkdir(parents=True)
        with path.open("w") as stream:
            for i in range(records):
                payload = {"type": "message", "role": "user", "content": [
                    {"type": "input_text", "text": f"{i} " + "sample " * 128}
                ]}
                print(json.dumps({"type": "response_item", "payload": payload,
                                  "ts_ms": 1750000000000 + i}), file=stream)
        size = path.stat().st_size / (1024 * 1024)
        binaries = [old, new]
        samples = [[], []]
        for i in range(9):
            for index in (i % 2, 1 - i % 2):
                elapsed = measure(binaries[index], home, records)
                if i:  # Warm both binaries before sampling.
                    samples[index].append(elapsed)
        for binary, times in zip(binaries, samples):
            median = statistics.median(times)
            print(f"{binary}: median {median * 1000:.1f} ms, {size / median:.1f} MiB/s")


if __name__ == "__main__":
    compare(*sys.argv[1:])
