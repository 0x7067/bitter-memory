# Browser page

The server's own page lists sessions, shows conversations, searches them and reports usage.

## Sub-features

- `browser-sessions` lists sessions and updates by itself.
- `browser-conversation` shows a session and expands its tool calls.
- `browser-search` finds events and marks the matching words.
- `browser-usage` shows reported tokens and cost.

## How to get to it (user POV)

- Open the server's address in a browser.

## Driving it with a browser

Preconditions: a fresh demo, and a browser on the same machine open at `http://127.0.0.1:18420/`.

- **Sign in.** The page asks for a token. Enter `demo-token`. The page then lists the samples by their prompts: `Prune the roses` and `Plan the tomato irrigation schedule`.
- **Conversation.** Open the tomato session. The prompt appears first. Expand `Working for …, 1 step`, then the Bash step: it shows `cat schedule` and `water at dawn`.
- **Search.** Press `/` and type `tomato`. The one hit is the tomato session, with the word marked.
- **Usage.** Open Usage. It says `No agent reported token use in this window.`, because the samples report none.
- **Update.** With the list open, record a prompt in a new session ([Capture](capture.md)). It appears within 10 seconds without a reload.

## Gotchas

- Browsers on a tailnet sign in by themselves. That needs a server listening on a tailnet address, and this demo listens only on loopback.
- An open conversation refreshes every 5 seconds and the list every 10, but only while the tab is visible.
- The page is compiled into the binary. After editing `ui/`, run `blood run tools/embed.blood` and rebuild.
