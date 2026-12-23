# Capture

An agent's hooks record what happened in its session. A hook never fails the agent: if the server is unreachable, the event waits in a local spool.

## Sub-features

- `capture-hook` records prompts, tool calls and results.
- `capture-once` records a repeated event once.
- `capture-offline` keeps events while the server is down and sends them later.
- `capture-context` prints context for the agent when a session starts.

## How to get to it (user POV)

- Work in an agent whose hooks call `bm hook <agent> <event>`.
- Run `bm ingest` from a script or plugin.

## Driving it with demo

Preconditions: a fresh demo.

- **Record.** `echo '{"session_id":"new","event_id":"1","prompt":"Water the ferns"}' | $demo run "$dir" hook claude user-prompt`, then `$demo run "$dir" flush`. `$demo run "$dir" search ferns` finds session `new`.
- **Repeat.** Run the same two commands again. `$demo run "$dir" query "SELECT count(*) FROM events WHERE session_id='new'"` still gives 1.
- **Offline.** `echo '{"session_id":"off","event_id":"1","prompt":"Mulch the beds"}' | DEMO_URL=http://127.0.0.1:9 $demo run "$dir" hook claude user-prompt` exits 0, and `$demo run "$dir" status` counts 1 in `local_pending_files`. `$demo run "$dir" flush` then sends it, and `search mulch` finds it.
- **Context.** `echo '{"session_id":"ctx","cwd":"'"$dir"'/home/garden"}' | $demo run "$dir" hook claude session-start` prints JSON with `additionalContext`.

## Gotchas

- Hooks start a flush in the background, so `flush` can answer `{"flushed":0}` for an event that has already arrived. Check with `search` or `query`.
- Without an `event_id`, two identical prompts are two events.
