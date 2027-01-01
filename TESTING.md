# Testing Pi Desktop

The app chats with the Pi installed on your Mac or PC. The automated tests run without Pi or a model.

## 1. The app on your Mac

You need Pi installed and signed in to a model provider, as for terminal Pi. Check with `pi --version` (this release was built against Pi 1.10.0).

**Run from source** (needs Rust from <https://rustup.rs>; the right Rust version installs itself):

```sh
git clone https://github.com/geojakes/pi-desktop && cd pi-desktop
cargo build --release -p pi-desktop -p pi-host
./target/release/pi-desktop ~/some/project
```

**Or have GitHub build it from `main`:** open [Build the Mac app](https://github.com/geojakes/pi-desktop/actions/workflows/build.yml), choose **Run workflow**, and wait for the run to end. The app is then on the page of the run, under Artifacts, as `pi-desktop-macos`, a zip with a disk image. You have to be signed in to GitHub. macOS blocks it the first time, as said below.

**Or build the app bundle yourself:** `./scripts/macos-app.sh` makes `target/macos/Pi Desktop.app`. Every CI run on a pull request also uploads it as the `pi-desktop-macos` artifact, a disk image. The app is signed ad hoc, not notarized, so macOS blocks it the first time. Open it once, then go to **System Settings > Privacy & Security** and choose **Open Anyway**.

With a folder, the app opens the latest session in it, or makes one. Without, it opens the latest session of all, or asks for a folder.

**On Windows,** you also need [Git for Windows](https://git-scm.com/download/win), because Pi runs its commands in Bash. Open [Build the Windows app](https://github.com/geojakes/pi-desktop/actions/workflows/build-windows.yml) and choose **Run workflow**, as above. The installer is on the page of the run as `pi-desktop-windows`, a zip. It is not signed, so Windows says "Windows protected your PC": choose **More info > Run anyway**. Some PCs have Smart App Control, which has no such button and has to be off for this. To build it yourself, run `./scripts/windows-app.sh` in Git Bash, with Rust, Node and [Inno Setup 6](https://jrsoftware.org/isdl.php) installed. Or run it from source as above, with `./target/release/pi-desktop.exe`.

**What to try:**

1. Choose a folder, type `list the files here` and press Enter. Pi's reply streams in, and its tools show as cards. Ask for a change to a file: its card shows the lines that went and came. If an extension asks before an edit, the card shows what Pi means to do.
2. Ask for something that takes a minute, quit the app, and open it again. Pi has carried on.
3. In a project with its own `.pi` folder, the app asks whether to use its settings. If terminal Pi has your answer already, the app uses that.
4. If an extension asks a question, it appears above the prompt box. It waits for you, also while the app is closed, but then for 30 minutes at most. After that it is declined, and the sidebar says that the session needs you. On a Mac, the app's icon in the Dock counts such sessions.
5. Make a second session with the plus beside a folder, and switch between the two while one works. The sidebar shows which one works and which one needs your answer.
6. Rename, archive, restore and delete a session with the three dots beside it. Deleting never touches the project.
7. While Pi works, type a message and press Enter: Pi reads it after the current tool. With Option+Enter (Alt+Enter on Windows) it waits until Pi is done. Both show above the prompt box, and the cross takes one back.
8. Press Esc, or Stop. Pi stops, and what it had not read is in the box again, as you wrote it.
9. Paste a screenshot, or drop files on the window. Pictures go along with the message. Of other files, the path goes into the text.
10. Type `/` for your skills, prompt templates and extension commands, and `@` for the files of the folder. Choose the model and the thinking level below the box.
11. Leave a half-written message, switch sessions or quit, and come back. It is still there.
12. Without any sign-in for Pi, the app opens with "Connect a model to start". Otherwise, choose "Model providers" at the bottom left, connect one with an API key, and send a message. The check of the key is one small paid request. In a terminal, `pi` uses the same key. Then replace the key, and sign out, also while Pi works. The session says why it stopped, and goes on after you sign in again.
    With a ChatGPT or GitHub Copilot plan, or another account, use the button that names it. The browser opens for ChatGPT and comes back by itself. For GitHub Copilot, the app shows a code to enter there.
13. Choose "MCP servers" at the bottom left and add one, by its address or by the command that starts it. The app shows the command and asks before Pi runs it. If the server needs a sign-in, the browser opens. Then ask Pi for something that needs the server's tool. `pi mcp list` in a terminal shows the same servers.
14. `pi -r` in a terminal does not list the app's sessions.

If Pi is missing, too old, or has no model, the app says so. It looks for Pi at `PI_BIN`, then for `pi` on the `PATH` that your login shell sets up (on Windows, the one of new terminals), then at `~/.pi/agent/bin/pi`.

**The background process.** On macOS, `pi-host` is the launch agent `dev.pi-desktop.host`, and stays when you quit the app. On Windows, it also stays when you quit the app, until you sign out. That interrupts what still works. If you delete the app, it ends within two minutes, once no session works, and does not come back.

**The logs** are `app.log` and `pi-host.log` in `~/Library/Application Support/Pi Desktop`, on Windows in `%LOCALAPPDATA%\Pi Desktop`. They hold no prompts, replies or keys: Pi's own words are left out, and so are the messages of crashes that could quote something. Nothing is sent anywhere. After a crash, the next start offers to show the log. "Copy Diagnostics" in the Help menu puts versions and recent errors on the clipboard.

**Questions from macOS.** If a project is in Documents, Desktop or Downloads, macOS asks once whether `pi-host` may read that folder, because it is a program of its own. macOS cannot tell that two ad hoc signed versions are the same program, so it may ask again after each update ([Apple's explanation](https://developer.apple.com/forums/thread/678819)). A signed release will fix that. This follows from Apple's description and has not been tried on a Mac.

**What "Changes" compares.** In a Git folder, your files as they are now with the commit that was checked out when the session started. Pi Desktop asks your Git, and has it run no other program: no hook, no external diff, and no filter, also not those of your own settings. So the lines of a changed file under a filter are not shown. Files of Git LFS are listed only if they changed, because Pi Desktop compares them with what LFS committed; a file under another filter that was only written again can be listed as changed. Ignored files are not listed.

**What a fork takes along.** The conversation and its model. The files in the folder stay as they are now, also when you fork from an earlier message. "Fork" shows next to a message of yours when the mouse is over it, also while Pi works. To fork the whole conversation, use the menu of the session in the sidebar when Pi has finished.

**Signing in to Anthropic.** Anthropic takes an API key only: it does not allow other apps to offer the sign-in with a Claude plan.

These pictures are from a Linux check (Xvfb) with real Pi 1.10.0 and a scripted model. The app was quit while the question was open, and again while the command ran. They are from before the app got its present look, which is in the [README](README.md).

| A project with its own settings | A question, after reopening | Done while the app was closed |
|---|---|---|
| ![trust](docs/l1/trust.png) | ![question](docs/l1/question.png) | ![reopened](docs/l1/reopened.png) |

| What an edit changed | What Pi means to change, while an extension asks |
|---|---|
| ![diff](docs/l3/diff.png) | ![approve](docs/l3/approve.png) |

![All changes in the folder since the session started](docs/l3/changes.png)

![Forking from an earlier message](docs/l3/fork.png)

![The sidebar with a session at work and one that needs an answer](docs/l1/sidebar.png)

![The prompt box while Pi works, with two messages in the queue and a picture](docs/l1/prompt.png)

![Signing out of a provider that a session at work uses](docs/l2/providers.png)

![After signing out during a run](docs/l2/signed-out.png)

![Signing in to GitHub Copilot with a code](docs/l2/code.png)

![Finding a file in a folder of 50,000](docs/l2/files.png)

![Signing in to an MCP server](docs/l2/mcp.png)

![Adding an MCP server with a token](docs/l2/mcp-keys.png)

## 2. Automated tests

```sh
(cd protocol/recorder && npm ci)   # once: real Pi, which needs Node 22.19 or newer
cargo test --workspace
```

This runs, in under a minute after the first build:

- the protocol schema checks and the generated Rust types;
- Fake Pi playing the twenty-two recordings of real Pi sessions;
- the host conformance suite (46 cases) against the reference host, one pi-host session, and a session behind pi-host's session API;
- what pi-host adds (`crates/host/tests/persistence.rs`): a host killed mid-reply and restarted, a dialog left open by a dead host, a journal restored from a backup, deltas deleted after a turn, clients that read slowly or not at all, a leftover Pi, a clean stop, a Pi that hangs, and the login-shell environment;
- `SessionClient` against a scripted host (`crates/session/src/client_tests.rs`): what is sent again after a lost connection, and what is not;
- the whole path from the app's chat model to Fake Pi (`crates/host/tests/sessions.rs`): two sessions at once, a prompt sent while the host is away, a host killed mid-reply, a question answered from a second window, trust, Pi's queue (a message taken out of it, Stop, a Pi that dies), the model, thinking level, commands and pictures, a session whose Pi is missing, stop and delete, the live list, names, archiving, folders, a Pi that outlives its host, the umask, an app update that waits for a question or a command, and on macOS the launch agent;
- connecting model providers with real Pi (`crates/host/tests/providers.rs`), against a stand-in for Anthropic and for the `security` tool of macOS: a key that is right, wrong, out of credit or cannot be checked, cancelling, a locked Keychain, sign-ins from the terminal and the environment, no key in any other file, a chat with the new key, a run that loses its key halfway and goes on with the next, a window that opens later or a sign-in in the terminal after a key was refused, and the sign-ins with a browser (as for ChatGPT) and with a code (as for GitHub Copilot) against stand-ins for their servers: finished, refused, cancelled, closed halfway, with the port in use, and in place of a key.
- forks with real Pi (`crates/host/tests/fork.rs`): from the end, from the first and a later message, of a fork, while the original works, after a restart, and what the model then reads;
- MCP servers with real Pi (`crates/host/tests/mcp.rs`), against a stand-in server with a command and one on the web that needs a sign-in: adding, switching off and on and removing, the sign-in finished, refused, cancelled and closed halfway, a tool used in a chat by a session that ran before, a project's own servers, changes made in the terminal, a server that never answers, a change, a cancel and a host that stops while Pi renews a sign-in, a host that stops during a sign-in, a server removed after its address or kind has changed, a broken `mcp.json`, and keys for headers and variables in a stand-in for the Keychain, also while it is locked.

Another test uses the real Keychain of a Mac. It makes a Keychain of its own the default one while it runs, so it only runs when asked for:

```sh
cargo test -p pi-host --test providers -- --ignored
```

And one has a real launch agent of its own for a moment, to see that the host does not come back after the app is deleted: `cargo test -p pi-host --test sessions -- --ignored`.

`crates/update/tests/update.rs` goes from the signed note to the installed app with a web server on this computer: downloads that are changed, cut off or missing, other signatures, older versions, "Later", and updates turned off. On a Mac the apps in it are signed ad hoc. That an app of another Apple team is refused is not tested, because that takes certificates.

`scripts/update-smoke.sh` has the real app update itself from a web server on this computer and start again, on Linux and on a Mac in CI.

`scripts/test-previous-host.sh` builds the pi-host of the release before, and has this version of the app use it while a session works, and replace it afterwards.

`scripts/app-smoke.sh` starts the real app with Fake Pi, has a prompt answered, quits it and starts it again, and checks that its session and pi-host outlive it, and that a crash is noted. CI runs it on Linux, with the bundled app on macOS, and with the installed app on Windows (`scripts/windows-install-smoke.sh`), and keeps pictures of the windows as the `app-on-macos` and `app-on-windows` artifacts.

`cargo test -p <crate>` works on its own too: a test that needs Fake Pi builds it when it is missing.

To run the conformance suite against another host binary:

```sh
cargo build -p fake-pi -p host-conformance
./target/debug/host-conformance --fake-pi target/debug/fake-pi [--api] -- path/to/host
```

With `--api`, the suite talks to the session API instead of a plain socket.

The host must accept `--socket PATH --pi-bin PI [--idle-timeout-ms N] [--max-restarts N]`.

## 3. Recording new Pi sessions

```sh
cd protocol/recorder && npm ci && node record.mjs          # all scenarios
node record.mjs tool-call                                   # one
```

The recorder runs the pinned Pi (`@earendil-works/pi-coding-agent` 1.10.0) for real, with its real tools, in a throwaway folder. Only the model is fake: a local OpenAI-compatible server that answers from a script. Set `PI_BIN` to record with another Pi.
