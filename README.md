# bitter-memory (`bm`)

Fleet-wide, evidence-backed memory for coding agents. It implements the architecture from [*The bitter lesson for agent memory*](https://hatchery.build/blog/the-bitter-lesson-for-agent-memory): **a hierarchy of derived views over an immutable, lossless event log**, queried by agents through closed-loop FTS5 search and read-only SQL.

Raw experience is stored verbatim and never compressed at ingest time. Agents search the log, read the exact events behind a result, and keep a small cited hot cache of durable facts. Any recalled fact can be traced back to the L2 event that produced it.

## How it works

| Layer | Role | Storage |
| --- | --- | --- |
| **L2 — event log** | Lossless append-only source of truth: user turns, assistant messages, tool calls and results, outcomes, errors. Secret-shaped values are redacted at ingest. | `events` + `events_fts`, `sessions` |
| **L1 — index** | Session metadata, FTS5 indexes, and asynchronous episode summaries with exact `(session_id, from_seq, to_seq)` ranges. | `episodes` + `episodes_fts`, `sessions_fts` |
| **L0 — hot cache** | Small materialized facts and conventions injected at session start within a character budget. Entries carry L2 citations, TTLs and invalidation. | `hot_cache` + `active_hot_cache` view |

- **Central server:** one `bm serve` process owns the fleet-wide SQLite database (WAL mode), exposes the HTTP/JSON API, runs the idle consolidator that builds L1 summaries and L0 facts, and serves a built-in web trace browser at `/ui`.
- **Local clients:** every machine runs the same single `bm` binary for CLI, MCP, hooks and backfill. Hooks append to a local JSONL spool in milliseconds (never blocking the agent or losing events offline), and flush asynchronously to the server. Session-start hooks fetch L0 with a short timeout and cache it locally as an offline fallback.
- **Closed loop:** agents use MCP tools to search, read verbatim events, run read-only SQL, and pin or invalidate L0 entries with citations.

## Quick start

Requirements: [Blood](https://github.com/anomalyco/blood) 0.0.21 (pinned in `package.lock`; needs Clang 18+). Builds on Linux (glibc) and macOS 15+ on Apple silicon.

```sh
blood pkg fetch
blood check
blood test
blood build --release bm.main -o bm
blood run --release bm.contract.main -- ./bm
```

Run a server with a fresh database:

```sh
./bm serve --bind 127.0.0.1:8420 --db ./memory.db
```

Configure clients in `~/.config/bitter-memory/config.toml` (see [DESIGN.md](DESIGN.md#configuration) for all keys and environment overrides):

```toml
server_url = "http://127.0.0.1:8420"
token = "..."
host = "my-host"
l0_max_chars = 6000
hook_timeout_ms = 1500
```

Then wire up a client. `bm mcp` runs the stdio MCP server; `bm hook <agent> <event>` handles `session-start`, `user-prompt`, `stop` and `post-tool` for `claude`, `codex`, `antigravity`, `grok`, `cursor` and `devin`. Native plugins live in `plugins/pi` and `plugins/opencode`.

## CLI

| Command | Purpose |
| --- | --- |
| `bm serve` | Central HTTP/JSON API, consolidator and `/ui` browser |
| `bm mcp` | stdio MCP server exposing the memory tools |
| `bm hook <agent> <event>` | Fast hook handler; spools events and injects L0 |
| `bm ingest` / `bm flush` | Explicit event ingestion and spool flushing |
| `bm backfill` | Resumable, idempotent import of local transcripts (Claude, Codex, Pi, OpenCode, Antigravity, jcode, Cursor) |
| `bm consolidate` | Manually trigger L1 summarization and L0 consolidation |
| `bm status` / `bm coverage` | Health and fleet coverage |
| `bm usage [--days N]` | Reported token usage by host, agent and model |
| `bm search <query>` / `bm query <sql>` / `bm l0 [--audit]` | Search, read-only SQL and hot-cache inspection; `--audit` flags pins that newer facts mark as outdated |
| `bm resume <project>` | Recent recall for a project |
| `bm why <file>:<line|range|symbol>` | Trace a line or symbol to Git history and ranked Bitter Memory evidence (`--deep`, `--json`, `--budget`) |
| `bm record-intent` / `bm git-stamp` / `bm git-index` | Git hook helpers: capture a request, add a `Conversation-Id` trailer, record the commit timestamp marker |
| `bm redact` | Preview or apply secret redaction to existing rows |
| `bm reindex` / `bm alias-host` | Index maintenance and host reconciliation |

## MCP tools

`memory_describe`, `sessions_list`, `sessions_search`, `sessions_read`, `sessions_query`, `cache_get`, `cache_set`, `cache_invalidate`, `sessions_resume`.

Search results return BM25-ranked snippets with `session_id`, `seq`, event metadata and timestamps; `sessions_read` fetches the verbatim events for verification. `cache_get` and `cache_set` manage L0 entries and require L2 citations.

## Web UI

`bm serve` embeds a no-build trace browser at `/ui`:

- one list of sessions — active first, then grouped by day;
- each session rendered as a conversation: prompt, a line for the work, then the reply, expandable into thoughts and paired tool calls/results;
- a usage page with tokens by model and last activity per agent and host;
- search that opens the exact event.

Tailnet clients (`100.64.0.0/10`) fetch the token automatically from `/ui/token`; other clients paste the bearer token or pass `?token=` once. The page, JS and CSS are public and contain no data.

## Git history (`git why`)

Bitter Memory provides a private "why is this line here?" lookup in the same single `bm` binary:

- `bm record-intent` reads the original prompt (with EOF/timeout guarding) and ingests it as the current agent session's user message. DSH, jcode and Mainplane call this before committing; other agents capture prompts through hooks.
- `bm git-stamp <message-file>` is a commit-msg / prepare-commit-msg hook: it resolves the current agent session from process environment and adds a `Conversation-Id` trailer. Existing distinct trailers survive amends and squashes.
- `bm git-index` is a post-commit hook: when `HEAD` carries the current session's trailer, it records a `git-why <tree> <commit-time> <sha>` system note so a later squash can recover the original commit cutoff.
- `bm why <file>:<line|range|symbol>` (with optional separate `selector`, `--deep`, `--json`, `--budget`) blames the selection, resolves each `Conversation-Id` against Bitter Memory up to the commit timestamp (or recovered squash cutoff), and prints ranked, cited user/assistant evidence for why the change was written. `--deep` follows earlier changes through `HEAD`, and `--budget` (default 6000 characters, minimum 256) shrinks evidence before dropping older commits.

The commands are invoked by the Git aliases `git why` / `git why-line` and `git record-intent`, and by commit-msg/post-commit hooks configured in `~/.config/git/config`. The exit status is 0 when any session was matched and 1 when no conversation evidence was found; invalid input fails before reading Bitter Memory. Everything comes back as private historical evidence with `session_id:seq` citations, so the caller can verify it with `sessions_read` before relying on it.

## Repository layout

```
src/        Blood implementation: server, MCP, hooks, ingest/backfill, DB, UI views
ui/         Embedded web trace browser (no build step)
plugins/    Pi and OpenCode plugins
tests/      Unit tests and external contract/benchmark tests
tools/      embed.blood — regenerates src/assets.blood after ui/ changes
vendor/     Unmodified SQLite 3.54.1 source
examples/   Sample LaunchAgent
```

After editing anything in `ui/`, run `blood run tools/embed.blood`.

## Documentation

- [DESIGN.md](DESIGN.md) — architecture, schema, MCP tools, L0 promotion rules, configuration
- [OPERATIONS.md](OPERATIONS.md) — everyday checks, upgrades, rollback, validation
- [USAGE.md](USAGE.md) — `event_usage` semantics and query examples
- `.agents/skills/verify-bitter-memory` — run a private demo server and verify a build end to end
- `.agents/skills/why-line` — trace surprising code back to the conversation that requested it
