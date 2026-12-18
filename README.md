# Pi Desktop

A native desktop app for the [Pi](https://pi.dev) coding agent, written in Rust with GPUI. Mac first, Windows later. The design is on the [Pi Desktop design page](https://claude.ai/artifact/WJBAxkScNkQtNd4J3dzQKV).

This is **phase 0**: the session protocol, the shared test tools, and a small test app that chats with your installed Pi. To try it, see [TESTING.md](TESTING.md).

## Layout

| Path | What it is |
|---|---|
| `protocol/schema/` | The session protocol as JSON Schema. The source of truth for every client and host. |
| `protocol/rust/` | `pi-session-protocol`: Rust types generated from the schema at build time. |
| `protocol/ts/` | `@pi-desktop/protocol`: TypeScript types generated from the schema. |
| `protocol/recordings/` | Real Pi 1.10.0 sessions saved as JSONL: chat, tool call, error, abort, retry, compaction, dialog (allowed, denied, cancelled, select), steer. |
| `protocol/recorder/` | Records those sessions with real Pi against a local mock model (no model key needed). |
| `protocol/fake-pi/` | `fake-pi`: plays a recording back as `pi --mode rpc`, with crashes, bad lines and a slow exit on request. It checks every dialog answer against the recording and exits with code 3 on a wrong id or answer. |
| `protocol/reference-host/` | The smallest session host: one Pi, an in-memory journal, any number of clients over a Unix socket. |
| `protocol/conformance/` | The host conformance suite: drives any host as a black box. |
| `crates/pi-rpc/` | Starts Pi, JSONL framing, typed records, the transcript model. |
| `crates/app/` | The GPUI test app. |

## Checks

```sh
cargo test --workspace          # unit tests, Fake Pi replays, conformance against the reference host
cargo clippy --workspace --all-targets -- -D warnings
cd protocol/ts && npm ci && npm run check   # TypeScript types match the schema
```

No test calls a real model or a real cloud. On Linux, building the app needs `libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev`.

## The session protocol in one screen

A client and a host exchange one JSON object per LF-ended line.

```text
client -> host  {"hello":{"protocol":[1,1],"client":"mac-7f3a"}}
host -> client  {"welcome":{"protocol":1,"host":"reference-host 0.1.0","journal":"j-5c1e…","pi":"1.10.0","epoch":1,"seq":2,"status":"idle","openDialogs":[]}}
client -> host  {"resumeFrom":{"journal":"j-5c1e…","epoch":0,"seq":0}}
host -> client  {"replay":{"from":1,"reset":false}}
host -> client  {"epoch":1,"seq":1,"status":"starting"}
host -> client  {"epoch":1,"seq":2,"status":"idle"}
host -> client  {"caughtUp":{"epoch":1,"seq":2}}
client -> host  {"command":{"type":"prompt","message":"list the files here"},"key":"k-1"}
host -> client  {"ack":{"key":"k-1","id":"h-1"}}
host -> client  {"epoch":1,"seq":3,"record":{"id":"h-1","type":"response","command":"prompt","success":true,...}}
host -> client  {"epoch":1,"seq":4,"status":"working"}
host -> client  {"epoch":1,"seq":5,"record":{"type":"agent_start"}}
...
host -> client  {"epoch":1,"seq":40,"dialog":{"id":"d-1","method":"confirm","title":"Run this command?"}}
client -> host  {"answer":{"dialog":"d-1","confirmed":true}}
host -> client  {"epoch":1,"seq":41,"dialogClosed":{"id":"d-1","reason":"answered"}}
```

A client that resumes with another journal's id (a new host, a lost journal) gets `"reset":true` and the whole journal again. A refused command's ack carries `error` and a `code`; only `unavailable` is worth retrying, with the same key.

The rules (numbering, journal ids, replay, command keys, dialogs, restarts, idle stop) are written in `protocol/schema/session-protocol.schema.json` and checked by the conformance suite in `protocol/conformance/src/cases.rs`.
