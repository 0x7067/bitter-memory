"""Run with python3 -B tests/eval_search.py target/debug/bm. Uses a disposable home.

Synthetic retrieval only. No LLM and no transcript data. Each topic is scored
on a known symptom (best-case keyword lookup), a verification, a change with
both sessions required for full evidence, a natural-language follow-up and
a negative control. The questions describe user intent. The preselected search
strings are what goes over MCP. A hit counts by (session_id, seq) and is read
back verbatim to check its citation. Project isolation here tests filtering,
not authorization. Empty results measure search abstention, not agent behavior.
Hold out entire topics from tuning, not just variants of the same question.
"""

import argparse
import json
import subprocess
import tempfile
import urllib.request
from collections import Counter
from contextlib import contextmanager
from pathlib import Path

from eval_cases import cases


@contextmanager
def child(binary, env, *args):
    with subprocess.Popen(
        [binary, *args],
        env=env,
        cwd=env["HOME"],
        text=True,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    ) as process:
        try:
            yield process
        finally:
            process.kill()
            process.wait()


def run(binary, home, natural):
    env = {"HOME": home, "BM_HOST": "fixture", "BM_TOKEN": "test"}
    with child(binary, env, "serve", "--bind", "127.0.0.1:0") as server:
        line = server.stderr.readline()
        assert "addr=" in line, line
        url = env["BM_SERVER_URL"] = "http://" + line.split("addr=")[1].split()[0]
        sessions, events, truth = [], [], {}
        for _, rows, _ in cases():
            for session, texts in rows.items():
                for project in ["decoy", "actual"]:
                    sid = session if project == "actual" else session + "-decoy"
                    sessions.append(
                        {
                            "session_id": sid,
                            "project": project,
                            "agent": "codex",
                            "host": "host",
                        }
                    )
                    for seq, msg in enumerate(texts, 1):
                        truth[sid, seq] = msg
                        events.append(
                            {
                                "session_id": sid,
                                "seq": seq,
                                "content": msg,
                                "ts_ms": 1700000000000 + len(events),
                                "dedupe_key": f"{sid}:{seq}",
                                "event_type": "assistant_message",
                            }
                        )
        request = urllib.request.Request(
            url + "/v1/events/batch",
            json.dumps({"sessions": sessions, "events": events}).encode(),
            {"Content-Type": "application/json", "Authorization": "Bearer test"},
        )
        with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(
            request, timeout=10
        ) as response:
            assert response.status == 200

        with child(binary, env, "mcp") as mcp:

            def call(name, **arguments):
                params = {"name": name, "arguments": arguments}
                msg = {
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": params,
                }
                print(json.dumps(msg), file=mcp.stdin, flush=True)
                result = json.loads(mcp.stdout.readline())["result"]
                assert not result["isError"], result
                return json.loads(result["content"][0]["text"])

            scores = [Counter(), Counter()]
            for i, _, questions in cases():
                stats = scores[int(i in (1, 9, 12, 18, 23))]
                categories = (
                    "symptom",
                    "verification",
                    "change",
                    "follow_up",
                    "negative_control",
                )
                for category, (question, query, expected) in zip(
                    categories, questions, strict=True
                ):
                    hits = call(
                        "sessions_search",
                        query=question if natural else query,
                        project="actual",
                        limit=5,
                    )
                    assert len(hits) <= 5
                    refs = set()
                    for hit in hits:
                        assert hit["project"] == "actual"
                        sid, seq = hit["session_id"], hit["seq"]
                        (event,) = call(
                            "sessions_read", session_id=sid, from_seq=seq, to_seq=seq
                        )["events"]
                        assert (
                            event["session_id"],
                            event["seq"],
                            event["content"],
                        ) == (sid, seq, truth[sid, seq])
                        stats["verified_refs"] += 1
                        refs.add((sid, seq))
                    if expected:
                        stats["positive"] += 1
                        stats["all_sources_at_5"] += set(expected) <= refs
                        stats[category] += set(expected) <= refs
                        stats["found"] += len(set(expected) & refs)
                        stats["relevant"] += len(expected)
                    else:
                        stats["negative"] += 1
                        stats["empty"] += not hits
            for label, stats in zip(("development", "held_out"), scores):
                print(label, dict(stats))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("binary", type=Path)
    parser.add_argument(
        "--natural",
        action="store_true",
        help="Exploratory replay with raw user questions instead of preset queries",
    )
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        run(args.binary.resolve(), tmp, args.natural)
