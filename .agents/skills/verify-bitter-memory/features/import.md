# Import

`bm backfill` reads transcripts that agents left on disk and adds what the hooks missed.

## Sub-features

- `import-source` imports one agent's transcripts, or all of them.
- `import-again` adds nothing the second time.
- `import-dry-run` reads without sending.

## How to get to it (user POV)

- Run `bm backfill --source <agent>` by hand or on a schedule (`examples/`).

## Driving it with demo

Preconditions: a fresh demo, plus one Codex transcript:

```sh
mkdir -p "$dir/home/.codex/sessions"
cat > "$dir/home/.codex/sessions/rollout-demo.jsonl" <<'JSON'
{"timestamp":"2026-01-01T00:00:00Z","type":"session_meta","payload":{"id":"imported","cwd":"/garden"}}
{"timestamp":"2026-01-01T00:00:01Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Trim the hedge"}]}}
JSON
```

- **Dry run.** `$demo run "$dir" backfill --source codex --dry-run` reports what it read. `search hedge` returns `[]`.
- **Import.** `$demo run "$dir" backfill --source codex`, then `$demo run "$dir" flush`. `search hedge` finds session `imported`.
- **Again.** Repeat the import. `query "SELECT count(*) FROM events WHERE session_id='imported'"` gives the same number as before.

## Gotchas

- Importers read from the home directory, so always run them through `$demo run`.
