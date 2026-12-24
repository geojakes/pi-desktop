# Pi Desktop

A native desktop app for the [Pi](https://pi.dev) coding agent, written in Rust with GPUI. Mac first, Windows later. The design is on the [Pi Desktop design page](https://claude.ai/artifact/WJBAxkScNkQtNd4J3dzQKV).

Phase 0 is done: the session protocol, the shared test tools, and a small test app that chats with your installed Pi. To try it, see [TESTING.md](TESTING.md). Phase **L1**, the local chat app, is in progress. Its first part is `pi-host`, the process that keeps a session alive. The app does not use it yet.

## Layout

| Path | What it is |
|---|---|
| `protocol/schema/` | The session protocol as JSON Schema. The source of truth for every client and host. |
| `protocol/rust/` | `pi-session-protocol`: Rust types generated from the schema at build time. |
| `protocol/ts/` | `@pi-desktop/protocol`: TypeScript types generated from the schema. |
| `protocol/recordings/` | Real Pi 1.10.0 sessions saved as JSONL: chat, tool call, error, abort, retry, compaction, dialog (allowed, denied, cancelled, select, timed out, withdrawn, two at once, aborted, from a slash command), a client's bash command, steer. |
| `protocol/recorder/` | Records those sessions with real Pi against a local mock model (no model key needed). |
| `protocol/fake-pi/` | `fake-pi`: plays a recording back as `pi --mode rpc`, with crashes, bad lines and a slow exit on request. It checks every dialog answer against the recording and exits with code 3 on a wrong id or answer. |
| `protocol/reference-host/` | The smallest session host: one Pi, an in-memory journal, any number of clients over a Unix socket. |
| `protocol/conformance/` | The host conformance suite: drives any host as a black box. |
| `crates/pi-rpc/` | Starts Pi, JSONL framing, typed records, the transcript model. |
| `crates/host/` | `pi-host`: runs one Pi session and serves it on a Unix socket. The session is saved in a SQLite journal, so it outlives the app and the host. |
| `crates/app/` | The GPUI test app. |

## Checks

```sh
cargo test --workspace          # unit tests, Fake Pi replays, conformance against the reference host and pi-host
cargo clippy --workspace --all-targets -- -D warnings
cd protocol/ts && npm ci && npm run check   # TypeScript types match the schema
```

No test calls a real model or a real cloud. On Linux, building the app needs `libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev`.

## pi-host

```sh
pi-host session --journal FILE --socket PATH [--pi-bin PI] [--cwd DIR] [--session-dir DIR] [--login-env] [-- PI_ARGS...]
pi-host check [--login-env]     # which Pi would run, and whether this release supports it, as JSON
```

- **Journal.** Everything a client is told is written to the journal first. A restarted host continues it in a new epoch: same journal id, same numbering, and recent command keys are still recognised. One host at a time can use a journal.
- **Power cuts.** The start of an epoch is synced to disk before any client hears of it, and epochs are numbered by the clock. So a journal that lost its tail, or was restored from a backup, never passes for the one a client knew. Later records may be lost in a power cut; the next epoch replaces them.
- **Retention.** When a turn has settled and every connected client has read it, its streaming deltas (`message_update`, `tool_execution_update`) are deleted. The finished messages stay. Sequence numbers never change, so a replay can have gaps.
- **Conversation.** pi-host starts Pi with a fixed `--session-id`, so Pi continues its own conversation after a restart. With `--session-dir`, the session stays out of the terminal's `pi -r` list.
- **Guard.** A small Pi extension (`crates/host/assets/guard.ts`) stops other extensions from switching or forking the session under the app. It also reports dialogs that Pi closed by itself, which Pi's RPC mode does not.
- **Stop.** From an `abort` until Pi has answered it, pi-host cancels every open or new dialog, so a waiting question cannot keep the turn alive.
- **Idle stop.** With `--idle-timeout-ms`, pi-host stops an idle Pi. A command that Pi has not answered yet, such as a long `bash`, counts as activity.
- **Leftovers.** pi-host stops a Pi left behind by a dead host. When it has to kill Pi, it also kills the commands of Pi's tools. If something else kills Pi, a running tool command can live on, because nothing links it to the session any more.
- **Environment.** With `--login-env`, Pi gets the environment of your interactive login shell, so tools and keys set up in `~/.zshrc` work when macOS starts the host.
- **Access.** The socket and the journal are readable only by your user, and pi-host refuses connections from other users.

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
