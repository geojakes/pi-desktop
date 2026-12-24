# Testing phase 0

Phase 0 gives you a Mac test app that chats with the Pi installed on your Mac, and an automated test suite that runs without Pi or a model.

## 1. The test app on your Mac

You need Pi installed and signed in to a model provider, as for terminal Pi. Check with `pi --version` (this release was built against Pi 1.10.0).

**Run from source** (needs Rust from <https://rustup.rs>; the right Rust version installs itself):

```sh
git clone https://github.com/geojakes/pi-desktop && cd pi-desktop
cargo run --release -p pi-desktop -- ~/some/project
```

The folder argument is where Pi runs. Without it, the app uses the current folder.

**Or build the app bundle:** `./scripts/macos-app.sh` makes `target/macos/Pi Desktop.app`. Every CI run on a pull request also uploads it as the `pi-desktop-macos` artifact (a zip). The app is signed ad hoc, not notarized, so macOS blocks it the first time. Open it once, then go to **System Settings > Privacy & Security** and choose **Open Anyway**. Started from Finder, it opens in your home folder; use **Change folder** to pick a project.

**What to check:**

1. The header shows the folder and **Ready** after a second or two.
2. Type `list the files here` and press Enter.
3. Your message appears on the right. Pi's reply streams in below it, a few words at a time. Pi's `ls` (or similar) shows as a tool card with its output and **done**.
4. While Pi works, the button reads **Stop**. Ask for something long and press Stop: Pi stops and the button returns to **Send**.
5. Check that the chat stayed out of terminal Pi: in a terminal, in the same folder, run `pi -r`. The test chat is not in the list. The app keeps its sessions in `~/Library/Application Support/Pi Desktop/sessions`.
6. Stop Pi behind the app's back, from another terminal: `pkill -KILL -P "$(pgrep -x pi-desktop)"` (this kills only the app's own Pi). The app says Pi was stopped and offers **Restart Pi**, which brings it back to **Ready**.

7. Quit the app and start `Pi Desktop.app` from Finder (not from a terminal). It must reach **Ready**. This checks that the app finds Pi and Node the way your terminal does, including when Node comes from nvm, fnm or asdf (set up in `~/.zshrc`).

If Pi is not found, the app says so. It looks at `PI_BIN`, then `pi` on the `PATH` your interactive login shell sets up (`$SHELL -i -l`), then `~/.pi/agent/bin/pi`.

What it does not do yet: keep sessions, show a sidebar, answer extension dialogs (it cancels them and says so), or keep running when the window closes. Those come later in L1, when the app moves to pi-host.

This is how the app looked in a Linux check (Xvfb) with real Pi 1.10.0 and a mock model, mid-reply and done. Steps 4 and 6 were checked the same way.

| Streaming | Done |
|---|---|
| ![streaming](docs/phase-0/streaming.png) | ![done](docs/phase-0/done.png) |

## 2. Automated tests

```sh
cargo test --workspace
```

This runs, in under a minute after the first build:

- the protocol schema checks and the generated Rust types;
- Fake Pi playing the seventeen recordings of real Pi sessions;
- `pi-rpc` and the app's chat model against Fake Pi: "list the files here" with its tool call, an extension dialog, a model error, a Pi crash, a Pi that ignores a closed stdin, and a U+2028 character inside a record;
- the host conformance suite (44 cases) against the reference host and against pi-host;
- what pi-host adds (`crates/host/tests/persistence.rs`): a host killed mid-reply and restarted, a dialog left open by a dead host, a journal restored from a backup, deltas deleted after a turn, clients that read slowly or not at all, a leftover Pi, a clean stop, a Pi that hangs, and the login-shell environment.

`cargo test -p <crate>` works on its own too: a test that needs Fake Pi builds it when it is missing.

To run the conformance suite against another host binary:

```sh
cargo build -p fake-pi -p host-conformance
./target/debug/host-conformance --fake-pi target/debug/fake-pi -- path/to/host
```

The host must accept `--socket PATH --pi-bin PI [--idle-timeout-ms N] [--max-restarts N]`.

## 3. Recording new Pi sessions

```sh
cd protocol/recorder && npm ci && node record.mjs          # all scenarios
node record.mjs tool-call                                   # one
```

The recorder runs the pinned Pi (`@earendil-works/pi-coding-agent` 1.10.0) for real, with its real tools, in a throwaway folder. Only the model is fake: a local OpenAI-compatible server that answers from a script. Set `PI_BIN` to record with another Pi.
