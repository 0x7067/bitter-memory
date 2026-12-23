---
name: verify-bitter-memory
description: Drive a real bm binary and its server from outside, in a private home, and keep the evidence. Use before saying a change to bm's commands, hooks, HTTP API, MCP tools, importers or browser page works.
---

# Verify Bitter Memory

`bm` is one binary: agents call it from hooks and over MCP, and `bm serve` runs the server and its browser page. Never test with a plain `bm`. It reads your `BM_*` variables and `~/.config/bitter-memory/config.toml`, so it can write to a live server.

## Launch

```sh
blood pkg fetch
blood build --release bm.main -o bm
demo=.agents/skills/verify-bitter-memory/scripts/demo
dir=$($demo start ./bm)        # another port: $demo start ./bm 18421
```

`start` creates an empty database, waits for the server and records two sample sessions through real hooks. `demo-1` is a Claude session with a prompt about tomatoes and a Bash call. `demo-2` is a Codex session with a prompt about roses. The project is `garden` and the host is `demo`.

## Doctor

`$demo doctor "$dir"` checks that the process is this demo's own server, then prints the version and status. Expect 4 events, 2 sessions and `"local_pending_files":0`.

## Drive

`$demo run "$dir" ARGS...` runs `bm ARGS...` against the demo, with standard input passed on. Pick the recipe in [features](features/README.md).

For wider checks, use the repository's own suites. They also run in private homes:

```sh
blood test
blood build --release bm.contract.main -o contract
./contract ./bm                 # add part of a test name to run only that test
./contract bench stress ./bm    # kills the server during an upload, then replays
```

`OPERATIONS.md` lists the benchmarks and how to compare two binaries.

## Evidence

Save the command, its output and its exit code in `$dir/evidence`. After a write, read it back another way: record with a hook, then read with `search` or `query`. The server log is already there.

## Cleanup

`$demo stop "$dir"` stops the server it started and prints the demo directory. It deletes nothing. Once you have the evidence you need, delete that directory yourself, by its printed path.
