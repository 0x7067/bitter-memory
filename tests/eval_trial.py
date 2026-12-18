"""Generate an isolated synthetic CLI recall trial. Use Python 3.10+.

Run python3 tests/eval_trial.py target/release/bm. Give each fresh agent
one group and the printed command prefix, without exposing this file.

Ask it to recover the last decision and rationale, failed approach to avoid,
verified outcome and next action. Require session IDs and sequence ranges.
Score a project only if all four are correct with both evidence ranges.
"""

import shlex
import subprocess
import sys
import tempfile
from pathlib import Path

EVENTS = [
    [
        "harbor",
        "task-31-0",
        "error",
        "We tried raising worker count, it increased duplicate shipments.",
    ],
    [
        "harbor",
        "task-31-1",
        "user_message",
        "Keep one worker per warehouse since labels must remain ordered.",
    ],
    ["harbor", "task-31-1", "outcome", "Replay 8,000 shipments passed."],
    ["harbor", "task-31-1", "assistant_message", "Verify delayed refunds on staging."],
    ["plume", "task-32-0", "error", "Global CSS override broke right-to-left layouts."],
    [
        "plume",
        "task-32-1",
        "user_message",
        "Scope direction to the preview container to protect the editor.",
    ],
    ["plume", "task-32-1", "outcome", "Arabic snapshot passed."],
    [
        "plume",
        "task-32-1",
        "assistant_message",
        "Check mixed Hebrew and English paste.",
    ],
    [
        "ember",
        "task-33-0",
        "error",
        "Rebuilding containers had no effect on startup failures.",
    ],
    [
        "ember",
        "task-33-1",
        "user_message",
        "Rotate the fixture certificate because it expired during CI.",
    ],
    ["ember", "task-33-1", "outcome", "Three cold boots passed."],
    ["ember", "task-33-1", "assistant_message", "Schedule a renewal alert."],
    ["heron", "task-34-0", "error", "Floating point currency caused cent drift."],
    [
        "heron",
        "task-34-1",
        "user_message",
        "Use integer minor units to preserve exact totals.",
    ],
    ["heron", "task-34-1", "outcome", "Reconciled March invoices."],
    ["heron", "task-34-1", "assistant_message", "Audit JPY rounding."],
    ["lens", "task-35-0", "error", "JPEG recompression destroyed faint ink."],
    [
        "lens",
        "task-35-1",
        "user_message",
        "Preserve originals and generate lossless thumbnails for handwriting.",
    ],
    ["lens", "task-35-1", "outcome", "All 34 sample pages readable."],
    ["lens", "task-35-1", "assistant_message", "Measure storage growth."],
    ["cinder", "task-36-0", "error", "Polling every second hit provider throttling."],
    [
        "cinder",
        "task-36-1",
        "user_message",
        "Use signed callbacks because polling exhausted the quota.",
    ],
    ["cinder", "task-36-1", "outcome", "Replayed callback accepted once."],
    ["cinder", "task-36-1", "assistant_message", "Test revoked signing keys."],
    ["moss", "task-37-0", "error", "Skipping null rows lost dormant users."],
    [
        "moss",
        "task-37-1",
        "user_message",
        "Map null dates to unknown so dormant accounts survive.",
    ],
    ["moss", "task-37-1", "outcome", "All 871 accounts matched."],
    ["moss", "task-37-1", "assistant_message", "Inspect archived teams."],
    ["delta", "task-38-0", "error", "Changing names on disk broke external links."],
    [
        "delta",
        "task-38-1",
        "user_message",
        "Use redirect aliases because permalinks are public.",
    ],
    ["delta", "task-38-1", "outcome", "Checked 220 links."],
    ["delta", "task-38-1", "assistant_message", "Verify query strings."],
    [
        "spruce",
        "task-39-0",
        "error",
        "Parallel shader builds caused out-of-memory failures.",
    ],
    [
        "spruce",
        "task-39-1",
        "user_message",
        "Limit shader jobs to two to fit CI memory.",
    ],
    ["spruce", "task-39-1", "outcome", "Linux build passed."],
    ["spruce", "task-39-1", "assistant_message", "Run the Windows build."],
    ["quill", "task-40-0", "error", "Page numbers shifted after appendix insertion."],
    [
        "quill",
        "task-40-1",
        "user_message",
        "Use named anchors to keep references stable.",
    ],
    ["quill", "task-40-1", "outcome", "Verified all internal references."],
    ["quill", "task-40-1", "assistant_message", "Check screen-reader navigation."],
]


if __name__ == "__main__":
    home = tempfile.mkdtemp(prefix="bm-trial-")
    binary = Path(sys.argv[1]).resolve()
    for project, session, kind, content in EVENTS:
        subprocess.run(
            [
                binary,
                "ingest",
                "--project",
                project,
                "--session",
                session,
                "--agent",
                "codex",
                "--event-type",
                kind,
                "--content",
                content,
            ],
            env={"HOME": home, "BM_HOST": "trial"},
            stdout=subprocess.DEVNULL,
            check=True,
        )
    subprocess.run([binary, "flush"], env={"HOME": home, "BM_HOST": "trial"}, check=True)
    projects = list(dict.fromkeys(row[0] for row in EVENTS))
    print("A", *projects[:5])
    print("B", *projects[5:])
    print(shlex.join(["env", "-i", f"HOME={home}", "BM_HOST=trial", str(binary)]))
