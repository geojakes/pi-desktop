# Pi Desktop

A native desktop app for the [Pi](https://pi.dev) coding agent, written in Rust with GPUI. For Mac and Windows. The design is on the [Pi Desktop design page](https://claude.ai/artifact/WJBAxkScNkQtNd4J3dzQKV).

It is made by its own authors, not by those of Pi. **There is no release yet.** [TESTING.md](TESTING.md) says how to try it now, on a Mac and on Windows.

| Light | Dark |
|---|---|
| ![The steps of a session, in light](docs/look/light.png) | ![Pi at work, in dark](docs/look/dark.png) |

## For users

**You need** a Mac with Apple silicon and macOS 15 or newer, or a PC with 64-bit Windows 10 (version 1809) or newer, and [Pi](https://pi.dev) 1.10 for the terminal, which the app runs. On Windows, Pi itself needs [Git for Windows](https://git-scm.com/download/win), for its Bash. The app says so if Pi is missing or does not fit.

**Install:** on a Mac, open the disk image and drag Pi Desktop to Applications. On Windows, start the installer. It is for you alone and asks for no administrator.

**Start:**

1. If Pi has no model yet, the app shows "Connect a model to start". Use an API key or an account. "Model providers" at the bottom left has them later. Pi in the terminal uses the same sign-ins.
2. Choose "Add folder" and pick a project. Write to Pi in the box at the bottom.
3. You can quit the app while Pi works. Pi carries on, and the app shows the rest when you come back.

**What it does:** many sessions side by side, listed by folder. Messages while Pi works, pictures, slash commands, and file names after `@`. The changes of each step, and under "Changes" all that is different in the folder since the session started. "Fork" makes a new session that goes on from an earlier message or from the end; the files stay as they are. If an extension asks something while nobody is there, it is declined after 30 minutes. "MCP servers" gives Pi more tools.

**Notifications:** while Pi Desktop is open and another app is in front, the system tells you when Pi has a question, is done, or stopped before it was done. A click opens the session. They show the title of the session, and nothing else that was written. Each kind can be turned off under "Settings…". macOS asks for its permission when the first one comes.

**Updates** (Mac only for now; on Windows, install the new version over the old one): the app looks for a new version when it starts, and then once a day, or again after an hour if that fails. It says so in the window, and installs nothing before you agree. Restarting the app for an update does not stop your sessions. "Settings…" turns this off, and "Check for Updates…" does it at once.

**What is stored where**

| On a Mac | On Windows | What |
|---|---|---|
| `~/Library/Application Support/Pi Desktop` | `%LOCALAPPDATA%\Pi Desktop` | Your sessions, drafts, settings and logs. Only you can read them. |
| The Keychain | Pi's own files, in the last row | API keys and MCP keys that you gave to the app. |
| `~/.pi/agent` | `%USERPROFILE%\.pi\agent` | Pi's own settings, sign-ins and MCP servers, shared with Pi in the terminal. |

Nothing about you is sent to the makers of the app. The look for updates is an ordinary download from GitHub, without any identifier. What you write goes to the model provider that you chose.

**Remove it:** drag the app to the Trash, or on Windows, remove it under Settings > Apps. Its background process ends within two minutes, once no session works, and does not come back. Pi in the terminal keeps working, also with the keys that you gave to the app. To delete your sessions too, delete the first folder in the table. On a Mac, the keys are named "Pi Desktop" in the Keychain. Pi in the terminal reads them there, so delete them only if you don't use it with these keys any more. It is easiest before you remove the app: sign out under "Model providers", and remove the servers that have a key under "MCP servers".

**If something is wrong:** Help > Copy Diagnostics puts versions and recent errors on the clipboard, without keys, prompts, replies or file contents. Help > Report a Problem opens the [issues](https://github.com/geojakes/pi-desktop/issues).

## Layout

| Path | What it is |
|---|---|
| `protocol/schema/` | The session protocol as JSON Schema. The source of truth for every client and host. |
| `protocol/rust/` | `pi-session-protocol`: Rust types generated from the schema at build time. |
| `protocol/ts/` | `@pi-desktop/protocol`: TypeScript types generated from the schema. |
| `protocol/recordings/` | Real Pi 1.10.0 sessions saved as JSONL: chat, tool call, changes to files, error, abort, retry, compaction, dialog (allowed, denied, cancelled, select, timed out, withdrawn, two at once, aborted, from a slash command), a client's bash command, steer, a queue with a message taken out or given back on Stop, two messages written together, a Stop that comes before Pi has begun, and choosing a model. |
| `protocol/recorder/` | Records those sessions with real Pi against a local mock model (no model key needed). |
| `protocol/fake-pi/` | `fake-pi`: plays a recording back as `pi --mode rpc`, with crashes, bad lines and a slow exit on request. It checks every dialog answer against the recording and exits with code 3 on a wrong id or answer. |
| `protocol/reference-host/` | The smallest session host: one Pi, an in-memory journal, any number of clients over a Unix socket. |
| `protocol/conformance/` | The host conformance suite: drives any host as a black box. |
| `crates/platform/` | `pi-platform`: what is different on Windows for the crates below: local sockets, private folders, names of paths, and programs without a console window. |
| `crates/wire/` | `pi-session-wire`: the session API's HTTP and WebSocket over a Unix socket, for both sides. |
| `crates/host/` | `pi-host`: runs the Pi sessions of this device. Each session is saved in a SQLite journal, so it outlives the app and the host. |
| `crates/session/` | `pi-session`: the app's side of a session. `Host` is the session API, `ListClient` the list of sessions, `SessionClient` a connection that mends itself, `Chat` what a window shows. No UI code. |
| `crates/update/` | `pi-update`: finds, checks and installs new versions of the app. `scripts/update-note.mjs` makes the key for them, and signs. |
| `crates/app/` | The GPUI app. |
| `assets/`, `scripts/` | The icon, and what makes the Mac app with its disk image, and the Windows app with its installer. |

## Checks

```sh
(cd protocol/recorder && npm ci)   # the pinned real Pi, for the tests of the model providers
cargo test --workspace          # unit tests, Fake Pi replays, conformance against the reference host and pi-host
cargo clippy --workspace --all-targets -- -D warnings
cd protocol/ts && npm ci && npm run check   # TypeScript types match the schema
protocol/ts/node_modules/.bin/tsc -p protocol/recorder   # the Pi extensions of pi-host compile against Pi
```

No test calls a real model or a real cloud. On Linux, building the app needs `libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev`.

## Releases

`./scripts/macos-app.sh` and `./scripts/macos-dmg.sh` make the app and its disk image. CI does so for every pull request, signed ad hoc, and installs the image on macOS 15, the oldest that the app runs on. `./scripts/windows-app.sh` makes the installer for Windows. CI does so too, installs it, starts the app and removes it again. It is not signed, and `release.yml` does not make it yet.

The workflow "Release draft" signs and notarizes the Mac app and its disk image, and puts them in a draft of a release. It runs only when started by hand on `main`, and stops without the certificate and the notary key; `.github/workflows/release.yml` names the secrets, and the rules that their environment needs first. The code of the dependencies runs on another machine than the one that gets the keys. A draft is not public. Somebody has to publish it by hand.

**Updates.** A release also has the app as an archive, and `update.json`: the version, a few lines on what is new, the oldest macOS, and the address, size and SHA-256 of the archive for each kind of processor. It is signed with an Ed25519 key, whose public half is built into the app (`PI_DESKTOP_UPDATE_KEY`). A build without that key does not update itself. The app reads the note from the latest release that is published. It refuses a note with another signature and an older version, and an app that macOS finds changed, that has another identifier or version, or that another Apple team signed. The new app then takes the place of the old one in one step, so an update that is cut off leaves the old one. A busy pi-host goes on in its old version until no session works; CI runs each version with the pi-host of the release before. pi-host copies its list of sessions to `host.db.before-update` before it changes its format.

`node scripts/update-note.mjs key` makes the key pair. Keep a copy of the private key in a safe place: without it, the apps that are installed can never be updated by themselves again.

## pi-host

```sh
pi-host start --home DIR [--launch-agent LABEL] [--any-build] [-- SERVE_OPTIONS...]   # what the app runs
pi-host serve --home DIR [--pi-bin PI] [--login-env] [-- PI_ARGS...]                   # all sessions, with the session API
pi-host session --journal FILE --socket PATH [--pi-bin PI] [--cwd DIR] [--session-dir DIR] [--login-env] [-- PI_ARGS...]
pi-host check [--login-env]     # which Pi would run, and whether this release supports it, as JSON
```

- **In the background.** `start` makes sure that `serve` runs, and prints where it listens. It runs a copy in the home folder, so the app can be moved or replaced. On macOS that is a launch agent, which `launchd` starts again after a crash or a login. A new version of the app replaces an older host once no session is busy.
- **Home folder.** `host.db` (the list of sessions, and which folders you trust), `sessions/` (for each session its journal and Pi's own session file), `host.sock`, `pi-host.log`. The app uses `~/Library/Application Support/Pi Desktop`.
- **Trust.** Pi's RPC mode cannot ask whether to trust a project with its own Pi settings. pi-host finds those files, and refuses to make a session until the client says whether to use them. An answer already given in terminal Pi counts. A changed answer does not interrupt Pi, but Pi stops as soon as it is done, and the next one starts with it.
- **Titles.** A session is called what the user named it, else what an extension named it, else the first line of its first prompt. A name also goes to Pi, now or when it starts next.
- **Typed answers.** The journal keeps what was chosen in a question, but never text that was typed into one: it can be a password.
- **Lazy.** Opening a session does not start Pi. The first command does.
- **Journal.** Everything a client is told is written to the journal first. A restarted host continues it in a new epoch: same journal id, same numbering, and recent command keys are still recognised. One host at a time can use a journal.
- **Power cuts.** The start of an epoch is synced to disk before any client hears of it, and epochs are numbered by the clock. So a journal that lost its tail, or was restored from a backup, never passes for the one a client knew. Later records may be lost in a power cut; the next epoch replaces them.
- **Retention.** When a turn has settled and every connected client has read it, its streaming deltas (`message_update`, `tool_execution_update`) are deleted. The finished messages stay. Of Pi's answers about itself (its state, models, thinking levels and commands), only the newest is kept. Sequence numbers never change, so a replay can have gaps.
- **Conversation.** pi-host starts Pi with a fixed `--session-id`, so Pi continues its own conversation after a restart. With `--session-dir`, the session stays out of the terminal's `pi -r` list.
- **Guard.** A small Pi extension (`crates/host/assets/guard.ts`) stops other extensions from switching or forking the session under the app. It also reports dialogs that Pi closed by itself, which Pi's RPC mode does not. And it adds to the result of a `write` what that changed, because Pi says so only for an `edit`. A file that is not text, or has over 2,000 lines together with the new text, is shown without a comparison.
- **One message at a time.** Pi works on what it reads side by side, so the next message, `clear_queue` or `abort` waits until Pi has answered the message before, for at most two seconds. A message after an `abort` waits until Pi has stopped, for at most 30 seconds. Otherwise Pi could leave it in its queue.
- **Stop.** An `abort` takes back the messages that still wait in pi-host. Until Pi has answered it, pi-host cancels every open or new dialog, so a waiting question cannot keep the turn alive. If Pi begins a message only after the abort, for example because an extension held it up, pi-host stops it again.
- **Nobody there.** A question of an extension waits for as long as any client is connected, also one that only watches the list. After 30 minutes without one (`--unattended-timeout-ms`), pi-host declines it, and never approves it. The session stays marked as needing the user until a client opens it. Time asleep does not count.
- **Idle stop.** With `--idle-timeout-ms`, pi-host stops an idle Pi. A command that Pi has not answered yet, such as a long `bash`, counts as activity.
- **Leftovers.** pi-host stops a Pi left behind by a dead host. When it has to kill Pi, it also kills the commands of Pi's tools. If something else kills Pi, a running tool command can live on, because nothing links it to the session any more.
- **Environment.** With `--login-env`, Pi gets the environment of your interactive login shell, so tools and keys set up in `~/.zshrc` work when macOS starts the host.
- **Model providers.** While the app shows them (`GET /providers/live`), pi-host runs one more Pi, without a session, with the extension `crates/host/assets/providers.ts`. It lists the providers that the installed Pi knows, and saves and removes keys with Pi's own code, so that Pi in the terminal has the same sign-ins. Before a key is saved, a model of the provider has to say something short. Only a key that the provider calls wrong is not saved. For an account, Pi does the sign-in, and the app opens the browser and shows Pi's questions and codes. A Pi that rests is started again after a change; one that works goes on. The extension also keeps when each saved sign-in last changed (`providers/changes.json`, with a short hash and no key), so that a window that opens later can tell whether an error in a chat is about the sign-in of now.
- **MCP servers.** For its list (`GET /mcp/live`), pi-host runs Pi's own `pi mcp list`, which connects to each server that is on: when the screen opens, after a change, and when the user asks. A server can take minutes to answer, so a change starts a new list at once and ends the one that is being made. pi-host never kills Pi while it renews a sign-in or saves one, which it sees by Pi's lock files: many servers take the old sign-in back when they give a new one. Signing in and out is `pi mcp login` and `pi mcp logout`. Removing a server also deletes its sign-ins from Pi's `mcp-auth.json`, under the lock that Pi uses for it, because `pi mcp logout` works only for the present address of a server that is there. Adding, removing and switching are edits of Pi's `mcp.json` that leave everything else in it as it is, so Pi in the terminal has the same servers. A project's own servers are listed only if the project is trusted, and cannot be changed here. While the screen is open, sessions that rest also get a new Pi after a change made in the terminal; otherwise they have it from Pi's next start. On macOS, tokens and the values of headers and variables go to the Keychain like the API keys below, and `mcp.json` has the command that reads them. A key is deleted with its server, also if Pi in the terminal has removed that: then the next time the screen opens. If you move a server by hand to the `.pi/mcp.json` of a project, its key stays as long as the project's folder is in the app's list. Elsewhere than on macOS the keys are in `mcp.json`, and from then on only you can read that file. The command of a server itself is plain text.
- **API keys.** On macOS the key is in the Keychain, and Pi's `auth.json` has the command that reads it with `/usr/bin/security`. So Pi in the terminal works without the app, also after the app is removed. This keeps the key out of files and backups of them. It does not keep it from programs that run as you: they can run the same command. While the Keychain is locked, for example over SSH, Pi has no key. An old key that could not be deleted is noted by the name of its item, and deleted the next time. Elsewhere than on macOS, the key is in `auth.json`, which only you can read. A key is never in a log, a journal or the arguments of a program.
- **Access.** The socket and the journal are readable only by your user, and pi-host refuses connections from other users.

## The session API

`pi-host serve` speaks HTTP on its Unix socket:

| Request | What it does |
|---|---|
| `GET /sessions` | All sessions, the last changed first, and the listed folders. |
| `GET /sessions/live` | A WebSocket that sends the same list now and after changes, at most once a second. |
| `POST /sessions` `{key, workspace: {folder}, trust?}` | Makes a session. The same key gives the same session. Status 409 with the code `trustNeeded` and the files in question if the user must decide first. |
| `GET /sessions/{id}/live` | A WebSocket that speaks the session protocol below, one message per frame. |
| `POST /sessions/{id}/files` `{text}` | Finds files in the session's folder by a part of their path, without what Git ignores. |
| `GET /sessions/{id}/changes` | What is different in the session's folder since it started, or since the last commit. |
| `POST /sessions/{id}/fork` `{key, before?}` | Makes a session that goes on from this one: from its end, or from before the message of the user at this position. |
| `POST /sessions/{id}/stop` | Stops the session's Pi. |
| `PATCH /sessions/{id}` `{title?, archived?, trust?}` | Renames, archives or restores a session. An archived one can be read, but takes no commands. |
| `GET`, `POST`, `PATCH`, `DELETE /folders` `{path, trust?}` | The folders in the sidebar: list them, add one, change the trust answer, take one off the list, which archives its sessions. |
| `DELETE /sessions/{id}` | Deletes the session and its files, never the project. |
| `GET /host`, `GET /host/pi`, `POST /host/retire` | The host's build, which Pi it runs, and making way for a newer host. |

An error is `{"error": {"code", "message"}}`. `pi-host session` serves one session without this API: JSON lines on a plain Unix socket.

## The session protocol in one screen

A client and a host exchange JSON objects, one per WebSocket message, or per LF-ended line on a plain socket.

```text
client -> host  {"hello":{"protocol":[1,1],"client":"mac-7f3a"}}
host -> client  {"welcome":{"protocol":1,"host":"reference-host 0.1.0","journal":"j-5c1e…","pi":"1.10.0","epoch":1,"seq":2,"status":"idle","openDialogs":[]}}
client -> host  {"resumeFrom":{"journal":"j-5c1e…","epoch":0,"seq":0}}
host -> client  {"replay":{"from":1,"reset":false}}
host -> client  {"epoch":1,"seq":1,"status":"starting"}
host -> client  {"epoch":1,"seq":2,"status":"idle"}
host -> client  {"caughtUp":{"epoch":1,"seq":2}}
client -> host  {"command":{"type":"prompt","message":"list the files here"},"key":"k-1"}
host -> client  {"ack":{"key":"k-1","id":"h-1","epoch":1,"seq":2}}
host -> client  {"epoch":1,"seq":3,"record":{"id":"h-1","type":"response","command":"prompt","success":true,...}}
host -> client  {"epoch":1,"seq":4,"status":"working"}
host -> client  {"epoch":1,"seq":5,"record":{"type":"agent_start"}}
...
host -> client  {"epoch":1,"seq":40,"dialog":{"id":"d-1","method":"confirm","title":"Run this command?"}}
client -> host  {"answer":{"dialog":"d-1","confirmed":true}}
host -> client  {"epoch":1,"seq":41,"dialogClosed":{"id":"d-1","reason":"answered","answer":{"confirmed":true}}}
```

A client that resumes with another journal's id (a new host, a lost journal) gets `"reset":true` and the whole journal again. A refused command's ack carries `error` and a `code`; only `unavailable` is worth retrying, with the same key.

The rules (numbering, journal ids, replay, command keys, dialogs, restarts, idle stop) are written in `protocol/schema/session-protocol.schema.json` and checked by the conformance suite in `protocol/conformance/src/cases.rs`.
