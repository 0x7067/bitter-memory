# bitter-memory (`bm`)

A fleet-wide agent memory system implementing the architecture from [*The bitter lesson for agent memory*](https://hatchery.build/blog/the-bitter-lesson-for-agent-memory): **a hierarchy of derived views over an immutable, lossless event log**, queried by agents via closed-loop FTS5 and read-only SQL.

## Design Principles

1. **Defer compression until query time**: Raw experience (user turns, assistant responses, tool calls, tool results, outcomes) is stored verbatim in an append-only event log (**L2**). Nothing is discarded at ingest time except secret-shaped values, which the server redacts before storage (tokens, private keys, JWTs; see `bm redact`).
2. **Maximize the epistemic value of search**:
   - **L0 (Hot Cache)**: Zero-hop materialized views of frequently accessed facts/preferences/conventions, injected at session start within a bounded character budget. Every entry carries explicit L2 event citations (`refs`) and supports TTL expiration, contradiction invalidation, and agent-driven pin/update/invalidate.
   - **L1 (Index)**: One-hop high-scent pointers into L2 — deterministic session metadata (`host`, `agent`, `project`, `cwd`, `branch`, timestamps, turn/event counts) + FTS5 full-text indexes + asynchronous episode/session summaries with exact `(session_id, from_seq, to_seq)` ranges.
   - **L2 (Event Log)**: Lossless, append-only SQLite + FTS5 source of truth subject to local disk and SQLite limits, idempotent ingestion (`dedupe_key`), and read-only SQL + FTS5 retrieval.
3. **Central server + local write-spool**:
   - One canonical `bm serve` HTTP server holds the fleet-wide SQLite+FTS5 database (WAL mode).
   - Every machine runs the single `bm` binary, written in [Blood](https://github.com/anomalyco/blood), for hooks, MCP server, CLI, and backfill.
   - Hooks append to a local JSONL spool (`~/.local/share/bitter-memory/spool/`) in <5ms (never blocking the agent or losing events offline), then flush asynchronously/bounded to the central server.
   - SessionStart hooks fetch L0 context with a short timeout and cache it locally (`~/.cache/bitter-memory/l0-<scope>.txt`) as an offline fallback.

## Single Binary CLI (`bm`)

- `bm serve [--bind 0.0.0.0:8420] [--db PATH] [--token TOKEN]`
  - Runs the central HTTP/JSON API server + background idle consolidator (L1 summaries + L0 cache maintenance).
  - Serves the built-in web trace browser at `/ui`, a page with no build step or external assets (`ui/index.html`, `ui/app.js`, `ui/app.css`, embedded in the binary).
    - The home page is one list of sessions: those working now, then each day. Runs under 2 minutes, mostly tests and app-generated requests, fold into one line per day.
    - A session reads as a conversation: each prompt, one line for the work it caused, then the reply. The line opens to the commentary, thoughts and calls, each call paired with its result. Search results open the exact event.
    - The usage page lists tokens by model and when each agent on each machine was last heard from.
    - The browser reads view models from `GET /v1/ui/{sessions,session,usage,find}` (`src/ui.blood`), which are read-only and need the bearer token. They exist for this page and can change with it; other clients should use the tools API.
    - Tailnet clients (`100.64.0.0/10`) fetch the token automatically from `/ui/token`; other clients enter it in the page or pass `?token=` once, stored in browser local storage.
- `bm mcp`
  - Runs the stdio JSON-RPC 2.0 MCP server exposing the 9 closed-loop memory tools.
- `bm hook <agent> <event>`
  - Ultra-fast hook handler for coding agents (`claude`, `codex`, `antigravity`, `grok`, `cursor`, `devin`).
  - Events: `session-start`, `user-prompt`, `stop`, `post-tool`.
  - `session-start`: flushes pending spool (bounded), fetches L0 hot cache for current project + global scope, outputs the agent's expected hook JSON / additionalContext.
  - `user-prompt` / `stop` / `post-tool`: parses hook stdin JSON (and/or incremental transcript tail), appends lossless L2 events to local spool, triggers non-blocking flush.
- `bm ingest --session ID --agent AGENT ...` / `bm flush`
  - Explicit event ingestion and spool flushing.
- `bm backfill [--source claude|codex|pi|opencode|antigravity|jcode|cursor|all] [--replay-id NAME] [--dry-run] [--limit N]`
  - Resumable, idempotent backfill of existing local transcripts into the central server (via batch API). OpenCode's legacy and v2 SQLite tables are imported independently, including databases that contain both schemas. If a later source fails, already-spooled records are still flushed before reporting the failure.
- `bm consolidate [--session ID] [--limit N]`
  - Manually trigger L1 episode summarization & L0 hot-cache consolidation.
- `bm coverage` / `bm usage [--days N]` / `bm resume <project>` / `bm redact [--db PATH] [--apply]`
  - Fleet coverage, reported token usage, project memory recall, and secret redaction. `bm redact` reports secret-shaped rows unless `--apply` is passed; ingest redaction covers every new event.
- `bm status` / `bm query <sql>` / `bm search <query>` / `bm l0 [--project NAME] [--audit [--db PATH]]`
  - Operator CLI for inspecting fleet memory, running queries, and verifying health.

See [Operations](OPERATIONS.md) for coverage, host reconciliation, reindexing and recovery. See [Usage](USAGE.md) for the event_usage projection.

## Building

Blood is pre-alpha and changes without notice, so `package.lock` and the `Dockerfile` fix version 0.0.21. It needs Clang 18 or later and runs on Linux with glibc (x86-64 processors from about 2013 on, or arm64) and on macOS 15 or later on Apple silicon. `bm` also builds for 64-bit Windows 10 or 11, as a client: hooks, MCP, search and backfill. The Windows build needs Clang, `lld-link` and the Visual Studio C++ tools, and running it needs the Microsoft Visual C++ runtime. GitHub Actions builds and tests it for every pull request and keeps `bm.exe` as an artifact.

```sh
blood pkg fetch
blood check
blood test
blood build --release bm.main -o bm
blood run --release bm.contract.main -- ./bm
```

- `vendor/sqlite` holds the unmodified SQLite 3.54.1 source, called directly from `src/sqlite.blood`. `build.c` only turns off a floating-point shortcut, so that search scores are the same on every processor.
- `blood test` runs the unit tests in `tests/`. `bm.contract.main` tests a finished binary from outside: its commands, HTTP API, MCP replies, spool files and database.
- `.agents/skills/verify-bitter-memory` starts a private demo server and lists what to try on it by hand.
- After editing `ui/`, run `blood run tools/embed.blood`. A test fails while `src/assets.blood` is out of date.
- Blood's own TLS has not been audited, so requests to `https://` addresses or through an `http_proxy` go through the `curl` program, which must be installed for them. The token and the API key reach it on standard input, never as arguments.

## SQLite Schema (L2 + L1 + L0)

### L2: Immutable Event Log
- `sessions`:
  - `session_id TEXT PRIMARY KEY`
  - `host TEXT NOT NULL`
  - `agent TEXT NOT NULL`
  - `project TEXT NOT NULL DEFAULT ''`
  - `cwd TEXT NOT NULL DEFAULT ''`
  - `branch TEXT NOT NULL DEFAULT ''`
  - `title TEXT NOT NULL DEFAULT ''`
  - `started_at INTEGER NOT NULL` (epoch ms)
  - `last_event_at INTEGER NOT NULL` (epoch ms)
  - `event_count INTEGER NOT NULL DEFAULT 0`
  - `turn_count INTEGER NOT NULL DEFAULT 0`
  - `tags_json TEXT NOT NULL DEFAULT '[]'`
  - `summary TEXT NOT NULL DEFAULT ''`
  - `summary_through_seq INTEGER NOT NULL DEFAULT 0`
  - `metadata_json TEXT NOT NULL DEFAULT '{}'`
  - `updated_at INTEGER NOT NULL`
- `events`:
  - `id INTEGER PRIMARY KEY AUTOINCREMENT` (global monotonic event ID)
  - `session_id TEXT NOT NULL REFERENCES sessions(session_id)`
  - `seq INTEGER NOT NULL` (per-session monotonic sequence number)
  - `dedupe_key TEXT UNIQUE` (idempotent ingest key)
  - `ts_ms INTEGER NOT NULL`
  - `event_type TEXT NOT NULL` (`user_message`, `assistant_message`, `tool_call`, `tool_result`, `system_note`, `compaction`, `outcome`, `error`)
  - `role TEXT NOT NULL DEFAULT ''` (`user`, `assistant`, `tool`, `system`)
  - `tool_name TEXT NOT NULL DEFAULT ''`
  - `content TEXT NOT NULL` (verbatim text)
  - `metadata_json TEXT NOT NULL DEFAULT '{}'`
  - `UNIQUE(session_id, seq)`
- `events_fts` (FTS5 virtual table on `content`, `tool_name`, `event_type`, `session_id`, content-synced via triggers with `porter unicode61` tokenizer).

### L1: High-Scent Index
- `sessions_fts` (FTS5 over `title`, `project`, `tags_json`, `summary`, `cwd`, `agent`, `host`).
- `episodes`:
  - `id INTEGER PRIMARY KEY AUTOINCREMENT`
  - `session_id TEXT NOT NULL REFERENCES sessions(session_id)`
  - `from_seq INTEGER NOT NULL`
  - `to_seq INTEGER NOT NULL`
  - `topic TEXT NOT NULL`
  - `summary TEXT NOT NULL`
  - `entities_json TEXT NOT NULL DEFAULT '[]'`
  - `files_json TEXT NOT NULL DEFAULT '[]'`
  - `decisions_json TEXT NOT NULL DEFAULT '[]'`
  - `created_at INTEGER NOT NULL`
- `episodes_fts` (FTS5 over `topic`, `summary`, `entities_json`, `files_json`, `decisions_json`).

### L0: Hot Cache (Materialized Views)
- `hot_cache`:
  - `id INTEGER PRIMARY KEY AUTOINCREMENT`
  - `scope TEXT NOT NULL` (`global` or `project:<name>`)
  - `key TEXT NOT NULL` (stable slug, e.g. `user.timezone`, `deploy.default_cluster`)
  - `value TEXT NOT NULL` (concise materialized fact/rule)
  - `refs_json TEXT NOT NULL` (JSON array of L2 citations: `[{"session_id":"...","from_seq":12,"to_seq":15}]`)
  - `access_count INTEGER NOT NULL DEFAULT 1`
  - `last_accessed_at INTEGER NOT NULL`
  - `created_at INTEGER NOT NULL`
  - `updated_at INTEGER NOT NULL`
  - `evidence_at INTEGER NOT NULL DEFAULT 0` (epoch ms of the newest cited L2 event; used for recency ordering and L0 display)
  - `expires_at INTEGER` (nullable epoch ms for TTL invalidation)
  - `invalidated_at INTEGER` (nullable epoch ms)
  - `invalidated_by_event_id INTEGER` (nullable FK to `events(id)`)
  - `invalidation_reason TEXT NOT NULL DEFAULT ''`
  - `source TEXT NOT NULL DEFAULT 'agent'` (`agent` | `consolidator`)
  - Partial unique index on `(scope, key) WHERE invalidated_at IS NULL`.
  - `active_hot_cache` SQL view exposing only live (non-invalidated, non-expired) rows.

## MCP Tools (Closed-Loop Retrieval + Cache)

1. `memory_describe`: Schema, tables, event types, counts, agents, hosts, projects, L0/L1 coverage, sample records.
2. `sessions_list`: Filterable list of sessions (`agent`, `host`, `project`, `from_ts`, `to_ts`, `limit`, `offset`) with titles, summaries, turn/event counts.
3. `sessions_search`: FTS5 full-text search across L2 events (and optionally L1 episodes/sessions), returning BM25-ranked snippets with `session_id`, `seq`, `event_type`, `role`, `ts_ms`, `agent`, `project`, `host`.
4. `sessions_read`: Read verbatim L2 events for `session_id` in `[from_seq, to_seq]` (with safe default window and max char cap).
5. `sessions_query`: Execute read-only SQL (`SELECT`/`WITH`/`EXPLAIN`) against the fleet SQLite DB via a strictly read-only connection + SQLite authorizer + row/output caps + query timeout.
6. `cache_get`: Look up active L0 entries by exact `key` or literal `prefix`. Default scope is `global`; `project` or `scope: "project:<name>"` includes global entries. The result is `{entries, truncated, next_cursor, skipped_oversized}`, not a bare array. Pages default to 10 matches (limit clamped to 1–50) and are capped at 8 KiB of compact UTF-8 JSON. Follow `next_cursor` with the same filters; oversized legacy rows are omitted and counted. Pins come first, then newest `evidence_at` (then `id`) within each tier. Only delivered entries get an access-count bump. Pagination is live, not a snapshot.
7. `cache_set`: Pin or update an L0 hot cache entry with mandatory L2 citations (`refs`) and optional `ttl_seconds`.
8. `cache_invalidate`: Mark an active L0 hot cache entry as invalidated with optional `event_id` and `reason`.
9. `sessions_resume` takes a project, an optional session to exclude, and a limit. It returns recent excerpts and episode pointers for further verification.

## L0 promotion and rollout

The consolidator reads up to 32 events per window and handles at most `consolidate_batch` windows per interval (`BM_CONSOLIDATE_BATCH`, default 8), one model call each, main sessions before subagents and newest first. It skips Claude and Codex `system_note` rows, which are transcript bookkeeping, and marks stretches holding nothing else as done without a model call.

The consolidator writes L1 summaries even when none of its proposed L0 facts qualify. Automatic L0 promotion is project-only: cite an explicit standing user rule, a local file read, or an observed outcome that establishes durable repo state. Transient work and generic documentation belong in L1/L2. Use explicit cache_set for fleet-wide facts. The consolidator cannot retire or replace a pin, adds at most two facts per window, retains at most eight active automatic facts per project (newest first), and expires each 90 days after its cited evidence. Session-start rendering fits whole cited lines into l0_max_chars, prioritizing pins over automatic facts and project over global within each tier.

Existing remote bm clients receive bounded responses immediately after the server upgrade. Upgrade clients and reload their MCP servers or Pi extensions to advertise the new schema and filters or to bound local databases. Scripts that parse the old array must read the entries field instead. Cached session-start text can remain stale until a refresh succeeds.

## Configuration

`~/.config/bitter-memory/config.toml` (with env var overrides `BM_SERVER_URL`, `BM_TOKEN`, `BM_DB_PATH`, `BM_HOST`, `BM_LLM_URL`, `BM_LLM_API_KEY`, `BM_LLM_MODEL`):

```toml
server_url = "https://bitter-memory.denguinho.org"
token = "..."
host = "denguinho-server"
spool_dir = "~/.local/share/bitter-memory/spool"
cache_dir = "~/.cache/bitter-memory"
l0_max_chars = 6000
hook_timeout_ms = 1500
```

## Fleet Agent Plugins

- **MCP + Hooks**: Claude Code, Codex, Grok, Cursor, Devin, Antigravity (Gemini), jcode.
- **Native thin plugins** (calling `bm` binary):
  - `plugins/pi/bitter-memory.ts` — Pi extension (injects L0 at session start, logs turns/tools to `bm`, registers the 8 memory tools).
  - `plugins/opencode/index.js` — OpenCode plugin (injects L0, logs session messages to `bm`).
  - `plugins/dsh/index.js` — DSH plugin (if used alongside MCP).
