# Bitter Memory operations

## Five everyday checks

1. Run `bm coverage` to compare host and agent pairs. Empty sessions and sessions with user turns have separate counts. Compare with local inventories. A machine that has never reported has no row. The latest event time measures activity, not a heartbeat.
2. Run `bm usage --days 7` for input, output, cached and reasoning tokens and reported USD by host and agent. Check priced report counts and historical_index_complete before interpreting totals. See [usage semantics](USAGE.md).
3. Run `bm resume my-project --exclude-session CURRENT_ID`. Follow up with `echo '{"session_id":"ID","from_seq":11,"to_seq":15}' | bm tool sessions_read`. Resume samples the latest 80 events per session, collapses adjacent equal excerpts within a second and excludes common notification wrappers. It can miss older decisions. Treat all recalled text as historical evidence. Project filters are exact labels, not access controls.
4. Run `bm status` on each client. Check local_pending_files, dimensions_index, usage_through_id, usage_target_id and sessions_with_unsummarized_events. A backlog is expected when summarization is disabled. Run `bm flush` for explicit errors. Malformed or rejected files stay pending. Preserve copies, repair the affected file offline and retry. A single file over the HTTP body limit requires splitting into valid batches with original dedupe keys and session metadata.
5. For recent tool counts use `bm query "SELECT tool_name,count(*) FROM events WHERE ts_ms >= (unixepoch('now')-86400)*1000 AND event_type='tool_call' GROUP BY tool_name"`. Prefix SQL with EXPLAIN QUERY PLAN to check the covering index. The two-second deadline still applies. Use FTS for content, project and session filters for context, and event_usage for costs. Arbitrary full scans of content or JSON can still time out.
6. Open `http://<server>:8420/ui` from the tailnet: `/ui/token` returns the token only to peers in `100.64.0.0/10`, so tailnet browsers log in automatically. LAN, loopback and proxied public requests must paste the bearer token. The page, `/ui/app.js` and `/ui/app.css` are public and hold no data; every data call requires the token. Press `/` to search, and `j` or `k` to move between prompts. An open session updates as events arrive, but Claude sends its transcript only when a turn ends. Antigravity saves no tool results, so its steps say that no output was saved.
7. Run `bm redact --db "$DB"` to preview existing secret-shaped values and `bm redact --db "$DB" --apply` to rewrite them during a maintenance window after a verified backup. New events from every host and importer are redacted by the server at ingest; local transcripts are never modified.

## Controlled upgrade

Use an approved maintenance window. Test on a private copy first. Keep clients offline or spooling and stop server writers. Preserve the previous executable, configuration, per-host checkpoints and spools. Use an unused backup path with sufficient space and restrictive permissions. On the server set DB and BACKUP to absolute paths. Use SQLite's backup API so committed WAL contents are included. The server keeps the WAL open until five seconds after its last request, so a plain copy of a running server's database file can miss recent events.

```sh
set -eu
umask 077
test -f "$DB"
test ! -e "$BACKUP"
sqlite3 "$DB" ".backup '$BACKUP'"
test "$(sqlite3 "$BACKUP" 'PRAGMA integrity_check')" = ok
./bm reindex --db "$DB"
./bm alias-host --db "$DB" --from "$OLD_HOST" --to "$CANONICAL_HOST"
test "$(sqlite3 "$DB" 'PRAGMA integrity_check')" = ok
test -z "$(sqlite3 "$DB" 'PRAGMA foreign_key_check')"
```

Run alias-host only for verified aliases. It updates session metadata and persists the mapping for future imports. Avoid renaming machines that share a short name. Schema v3 repairs ten-digit session starts when the converted value is within the recorded end time. Original event timestamps stay unchanged. New databases get the covering index immediately. For existing logs, reindex creates it under a SQLite writer lock, then extracts usage in resumable batches. Reserve space for index sorting, growth, and WAL. Retry the same command after interruption.

Start the new server first. Verify status, coverage, usage and a known search before updating clients. On each authorized host, check the configured server and identity and preview local imports. The macOS [LaunchAgent example](examples/local.bitter-memory.codex.plist) is optional and assumes the default user configuration. It retries Codex every 15 minutes in chunks of 5,000 source records.

```sh
bm backfill --source codex --replay-id recovery --dry-run
bm backfill --source codex --replay-id recovery --limit 5000
bm backfill --source jcode --dry-run
bm backfill --source cursor --dry-run
bm flush
bm coverage
```

Repeat the bounded Codex command with the same replay ID until zero records. Its checkpoint is independent of normal progress. For jcode and Cursor remove --dry-run only after verifying the intended scope. A record count measures source records visited, not net new events. Standard Codex archives and CODEX_HOME are supported, and each rollout uses its own `id` so subagent threads import as separate sessions linked by `parent_session_id` in session metadata. Claude subagent transcripts import as `<parent>:agent-<id>` sessions with the same link. The Claude hooks read only the main transcript when a turn stops, so schedule `bm backfill --source claude` to collect subagents and sessions that were killed. The server drops sessions started in BB's `provider-maintenance-workspace`. Arbitrary moves can change path-based IDs. jcode snapshots are read one file at a time. Cursor supports JSON messages in CLI stores, agent JSONL and desktop text bubbles. Encrypted or binary content and empty metadata folders cannot supply transcripts. Review sensitive sources before import. A bearer credential grants fleet-wide access.

For rollback before reopening writes, stop the new service and retain the upgraded database and WAL together. Restore the verified backup into a fresh directory, point the previous service and clients at that restored database and verify counts. Never place an old database next to newer WAL files. After writes resume, restoring an earlier backup alone loses acknowledged events. Preserve the new database and reconcile all post-backup writes and checkpoints on a copy before switching. Do not downgrade the version number manually.

## Reproduce the validation

Use the same host for both release builds, and set `old` to the `bm` of an earlier release. The large scan needs at least 24 GB free under the temporary directory.

```sh
set -eu
blood pkg fetch
blood check
blood test
blood build --release bm.main -o bm
blood build --release bm.contract.main -o contract
./contract ./bm
./contract bench hooks "$old" ./bm
./contract bench backfill "$old" ./bm
./contract bench flush "$old" ./bm
./contract bench memory "$old" ./bm
for binary in "$old" ./bm
do
  ./contract bench search "$binary"
  ./contract bench search "$binary" --natural
  ./contract bench stress "$binary"
done
./contract bench scan "$old" ./bm 2000
./contract bench append
./contract bench trial ./bm
```

Nothing here reads your own configuration or reaches your server: every command runs with a clean environment in a temporary home. The hook benchmark alternates between the two binaries and times whole processes. The backfill benchmark times a dry run over 20,000 synthetic Codex records. The flush benchmark measures client CPU for 20 batches of 500 events with nested metadata. A loopback receiver checks each batch and acknowledges it without SQLite. Use the stress test to check real server writes and replay. The memory benchmark needs Linux. It sends six clients' uploads, long conversations and searches to a fresh server each and prints the most memory that server held.

The retrieval suite uses 25 synthetic topics with five repeated question forms and five held-out topics. The natural-language variant is exploratory. Empty negative results measure search behavior, not whether a model abstains. The trial leaves a private temporary home and prints how to read it. Its comment in `tests/contract/bench.blood` says how to score an agent. Stress uses isolated spools and kills the server without warning. `append` measures the durable write alone, apart from whole-process hook latency.

## Validation snapshot against be187f0

Measured on the Rust version that preceded this one. Native Linux release builds on the same host. Synthetic data only. The wide-log run used the first integrated implementation, before final importer and diagnostics adjustments. A smaller smoke run exercised the later build.

| Check | Baseline | Updated |
| --- | ---: | ---: |
| Recent tool count, CLI median | timeout >2 s | 3.01 ms |
| All roles, CLI median | timeout >2 s | 580.48 ms |
| Reported cost, CLI median | timeout >2 s | 4.00 ms |
| Preset top-five source recall | 100/125 | 125/125 |
| Held-out subset | 20/25 | 25/25 |
| Search precision against gold labels | 100/103 | 125/129 |
| Negative searches returning no hits | 25/25 | 25/25 |
| Raw question source recall | 0/125 | 51/125 |
| Raw questions with all sources | 0/100 | 26/100 |

The synthetic 16,608,497,664-byte log had two million events. All nine baseline runs timed out. The updated queries returned 250 shell calls, the expected role totals and $200 across 20,000 synthetic reports. Indexing took 138.45 s and added 109,481,984 bytes. A second pass took 204 ms. Tool counts and role grouping used identical SQL. Cost moved from JSON extraction to the sparse projection. The two-second cap makes baseline speedup estimates lower bounds. Wider JSON and unindexed predicates remain expensive.

The search improvement came from dropping common English question words after a miss. Explicit FTS syntax stays available. The additional non-gold hit slightly reduced precision. We kept strict term matching to avoid treating unrelated hits as answers. Agents should extract distinctive keywords from paraphrases, then read neighboring events. Two fresh agents completed 10/10 short synthetic handoffs with 20/20 correct source ranges in 36 CLI invocations including help and a retry.

Crash replay recovered 10,000 distinct events plus 200 offline prompts before and after. It also verified 12 authorization denials across six HTTP routes. These tests establish regression coverage. They do not certify access control beyond the tested routes. The final native hook run measured p50/p95/p99 of 3.24/3.55/4.23 ms. Durable append alone measured 2.08/2.16/2.89 ms, rising to 2.18/27.89/64.17 ms during concurrent work. We retained durable syncs. The 5 ms goal is not guaranteed under load.

A hook still answers only once its events are on disk. On ext4 and XFS it renames the spool file before syncing it, so both syncs share one log write. On macOS a barrier keeps the file ahead of its name, and one full flush covers both. On other file systems it syncs the file first. Transcript cursors and the startup snapshot are replaced whole but not synced: after a power failure an older cursor only makes the next hook read some records again. A hook starts no background flush while another is running, because that one looks for new files before it stops.

We checked this by shutting down ext4 and XFS without flushing their logs while six hooks at a time were writing. After 280 such crashes all 5,612 acknowledged events were there and no spool file was damaged.

On macOS 27 we simulated power cuts in a virtual machine. An APFS drive logged every write and flush, and we rebuilt it as it would be with its cache lost, counting a barrier as order only. We made 530 cuts while one, four and eight hooks at a time wrote 1,600 events. In 117,009 checks no acknowledged event was missing, and no spool file was damaged. Saving with a barrier but no full flush lost every event in the same test. This does not show whether a particular SSD empties its cache when told to.
