# Recall

Users and agents find earlier sessions and read them word for word.

## Sub-features

- `recall-search` finds events and marks the matching words.
- `recall-read` returns a session's events in order.
- `recall-query` runs read-only SQL.
- `recall-auth` refuses requests without the token.

## How to get to it (user POV)

- `bm search`, `bm query` and `bm tool <name>` in a terminal.
- The MCP server, `bm mcp`, in an agent.
- The HTTP API.

## Driving it with demo

Preconditions: a fresh demo on the default port.

- **Search.** `$demo run "$dir" search tomato` returns one hit in `demo-1`, with `[tomato]` in its snippet. `search volcano` returns `[]`.
- **Read.** `echo '{"session_id":"demo-1"}' | $demo run "$dir" tool sessions_read` returns events 1 to 3: the prompt, the Bash call and its result.
- **Query.** `$demo run "$dir" query "SELECT count(*) FROM events"` returns 4. `query "DELETE FROM events"` fails, and the count stays 4.
- **MCP.** `echo '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"sessions_search","arguments":{"query":"tomato"}}}' | $demo run "$dir" mcp` returns the same hit with `"isError":false`.
- **HTTP.** `curl -s -H 'Authorization: Bearer demo-token' http://127.0.0.1:18420/v1/stats` returns the counts. Without the header the status is 401.

## Gotchas

- `curl` may use a proxy from your environment. Add `--noproxy '*'` if the demo seems unreachable.
