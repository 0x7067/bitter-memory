# Querying reported usage

New events populate the sparse `event_usage` table in the ingest transaction.
For existing databases run `bm reindex --db PATH` against the server database after a
backup. Allow one sequential metadata pass. The process commits every 512
events or about 4 MiB of metadata, whichever comes first. Rerun after an
interruption. `SELECT through_id,target_id FROM usage_progress` shows the last
completed event ID and the historical target. Rows are partial until these
match. Newly ingested events are queryable immediately, even during indexing.

Use `sessions_query` to compare hosts over the past week.

```sql
SELECT s.host,s.agent,count(*) AS usage_reports,
       sum(u.input_tokens) AS input_tokens,sum(u.output_tokens) AS output_tokens,
       sum(u.cache_read_tokens) AS cache_read_tokens,
       count(u.cost_usd) AS priced_reports,sum(u.cost_usd) AS reported_usd
FROM event_usage u JOIN sessions s USING(session_id)
WHERE u.ts_ms >= (unixepoch('now') - 7*86400)*1000
GROUP BY s.host,s.agent
ORDER BY reported_usd DESC
```

For source evidence, join `events.id = event_usage.event_id` and read the
session and sequence. Filter by session ID or timestamp to use the indexes.
No transcript scan or JSON extraction is required for the totals.

- Codex uses last-token usage, coalescing repeated cumulative token totals
  within a session and keeping the earliest event ID. Cursor store and jcode
  snapshot revisions preserve the latest ingested usage per message. Claude messages with the same message ID retain the
  last ingested usage report. These heuristics can undercount if totals reset
  or IDs are reused. Events without these keys rely on ingestion deduplication.
- Pi and Prime message usage, jcode token_usage, OpenCode message tokens,
  and top-level usage objects are recognized when present. OpenCode step
  parts marked step-finish are skipped to avoid counting message totals twice.
- Missing fields are NULL. The table records reported numbers, including
  provider estimates and zero costs, without applying a price list. Reports
  with no token or cost data produce no row. Unrecognized data remains in L2.
- Codex counts cached tokens inside input_tokens; Claude does not. `bm usage`
  adds uncached_input_tokens, which is comparable across agents. Messages with
  the `<synthetic>` model are generated locally and are not counted.
- Input, cache, and reasoning fields may overlap depending on provider.
  Only explicit totals populate total_tokens. Do not add every column
  together or treat the reported cost as an invoice.
