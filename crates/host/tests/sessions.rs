//! The app's way to its sessions: pi-host started in the background, many
//! sessions behind the session API, and `SessionClient` on the other end.

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use host_conformance::{scratch_dir, write_program};
use pi_platform::files::canonical;
use pi_platform::program;
use pi_platform::socket;
use pi_session::{
    ApiFailure, AssistantBlock, Chat, Connection, Controls, Host, Left, ListClient, ListUpdate,
    Message, Notice, Notices, Picture, Reply, Room, SessionClient, Starter, ToolStatus,
    TranscriptItem, Update, When,
};
use pi_session_protocol::{
    ChangeSession, ChangesSince, CreateSession, SessionInfo, SessionList, Status,
};
use serde_json::json;

#[path = "common/os.rs"]
mod os;

use os::{alive, kill};

const PATIENCE: Duration = Duration::from_secs(20);

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A folder with everything one user has: a home for pi-host, projects, and
/// a `pi` that plays recordings.
struct Desk {
    dir: PathBuf,
    /// Checked with `Desk::host_pid`, and stopped in the end.
    starter: Starter,
}

/// A `pi` that plays what the file `recording` of its folder says. It writes
/// its arguments and process id beside the project.
#[cfg(unix)]
fn make_pi(dir: &Path) -> PathBuf {
    let fake = fake_pi::binary_path().unwrap();
    let script = format!(
        "#!/bin/sh\n\
         [ \"$1\" = --version ] && {{ echo 1.10.0; exit; }}\n\
         umask > \"$PWD.umask\"\n\
         echo \"$$ $*\" >> \"$PWD.log\"\n\
         read -r FAKE_PI_RECORDING FAKE_PI_SPEED FAKE_PI_EXIT_DELAY_MS < recording\n\
         export FAKE_PI_RECORDING FAKE_PI_SPEED FAKE_PI_EXIT_DELAY_MS FAKE_PI_LOOP=1\n\
         exec '{}' \"$@\"\n",
        fake.display()
    );
    let pi = dir.join("pi");
    write_program(&pi, script);
    pi
}

/// The same, which Fake Pi does itself where a script would be a process of
/// its own.
#[cfg(windows)]
fn make_pi(_: &Path) -> PathBuf {
    // SAFETY: always safe on Windows.
    unsafe { std::env::set_var("FAKE_PI_OF_FOLDER", "1") };
    fake_pi::binary_path().unwrap()
}

impl Desk {
    /// Has the next host run a script as Pi, and returns its file, to put
    /// another one in its place.
    fn with_script(&mut self) -> PathBuf {
        #[cfg(windows)]
        {
            let fake = json!(fake_pi::binary_path().unwrap());
            let code = format!(
                "import {{ spawnSync }} from 'node:child_process';\n\
                 const fake = spawnSync({fake}, process.argv.slice(2), {{ stdio: 'inherit' }});\n\
                 process.exit(fake.status ?? 1);\n"
            );
            let pi = os::npm_program(&self.dir, "pi", &code);
            self.starter.serve_args = vec!["--pi-bin".into(), pi.display().to_string()];
            self.dir.join("node_modules/pi/cli.mjs")
        }
        #[cfg(unix)]
        self.dir.join("pi")
    }

    /// `play` is the recording that each project's Pi plays, by the
    /// project's name, with its speed and how slowly Pi exits.
    fn new(play: &[(&str, &str)]) -> Self {
        let dir = canonical(&scratch_dir()).unwrap();
        for (project, recording) in play {
            std::fs::create_dir(dir.join(project)).unwrap();
            std::fs::write(dir.join(project).join("recording"), recording).unwrap();
        }
        let pi = make_pi(&dir);
        let starter = Starter {
            pi_host: env!("CARGO_BIN_EXE_pi-host").into(),
            home: dir.join("home"),
            launch_agent: None,
            serve_args: vec!["--pi-bin".into(), pi.display().to_string()],
        };
        Self { dir, starter }
    }

    fn host(&self) -> Host {
        Host::start(self.starter.clone()).unwrap()
    }

    fn host_pid(&self) -> String {
        os::host_pid(&self.starter.home).unwrap()
    }

    fn kill_host(&self) -> String {
        let pid = self.host_pid();
        kill(&pid);
        // Its main thread can be gone before the others, which keep the socket.
        let socket = self.starter.home.join("host.sock");
        wait_until("the host is gone", || {
            !alive(&pid) && socket::connect(&socket).is_err()
        });
        pid
    }

    /// The arguments of every Pi started in a project, with its process id
    /// first.
    fn pis(&self, project: &str) -> Vec<String> {
        let log = self.dir.join(format!("{project}.log"));
        let text = std::fs::read_to_string(log).unwrap_or_default();
        text.lines().map(str::to_owned).collect()
    }

    /// The host has noted every Pi that it started, and each has begun.
    fn wait_until_idle(&self, host: &Host) {
        wait_until("every Pi is idle", || {
            let sessions = host.sessions().unwrap();
            let mut folders = sessions.iter().map(|s| s.workspace.folder.as_str());
            sessions.iter().all(|s| s.status == Status::Idle)
                && folders.all(|f| Path::new(&format!("{f}.log")).exists())
        });
    }

    fn pi_pid(&self, project: &str, start: usize) -> String {
        self.pis(project)[start]
            .split(' ')
            .next()
            .unwrap()
            .to_owned()
    }

    fn request(&self, project: &str, key: &str, trust: Option<bool>) -> CreateSession {
        let folder = self.dir.join(project);
        CreateSession {
            trust,
            ..serde_json::from_value(json!({"key": key, "workspace": {"folder": folder}})).unwrap()
        }
    }

    fn create(&self, host: &Host, project: &str) -> SessionInfo {
        host.create(&self.request(project, project, None)).unwrap()
    }
}

impl Drop for Desk {
    fn drop(&mut self) {
        if let Some(pid) = os::host_pid(&self.starter.home) {
            os::ask_to_stop(&self.starter.home);
            let deadline = Instant::now() + PATIENCE;
            while alive(&pid) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        if std::thread::panicking() {
            let log = std::fs::read_to_string(self.starter.log());
            eprintln!("--- pi-host.log\n{}", log.unwrap_or_default());
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(unix)]
fn signal(signal: &str, pid: &str) {
    let _ = Command::new("kill").args([signal, pid]).status();
}

/// A window on a session, as the app has one.
struct Window {
    room: Room,
    updates: Receiver<Update>,
    /// The numbered messages since the last reset, as JSON.
    seen: Vec<serde_json::Value>,
    /// What the user got back.
    back: Message,
    /// The draft that the app has on disk, with `back` in the box.
    saved: Message,
}

impl AsRef<Room> for Window {
    fn as_ref(&self) -> &Room {
        &self.room
    }
}

impl Window {
    fn open(host: &Host, session: &SessionInfo) -> Self {
        let (tx, updates) = channel();
        let client = SessionClient::connect(host.clone(), &session.id, "window", move |u| {
            let _ = tx.send(u);
        });
        Self {
            room: Room::new(session.id.to_string(), client),
            updates,
            seen: Vec::new(),
            back: Message::default(),
            saved: Message::default(),
        }
    }

    fn until(&mut self, what: &str, done: impl Fn(&Chat) -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !done(&self.room.chat) {
            self.read_one(what, deadline);
        }
    }

    /// Reads on up to the last message that `other` has seen.
    fn catch_up_with(&mut self, other: &Window) {
        let last = |w: &Window| w.seen.last().and_then(|m| m["seq"].as_u64());
        let deadline = Instant::now() + PATIENCE;
        while last(self) < last(other) {
            self.read_one("the other window has seen more", deadline);
        }
    }

    fn read_one(&mut self, what: &str, deadline: Instant) {
        let left = deadline.saturating_duration_since(Instant::now());
        let update = self
            .updates
            .recv_timeout(left)
            .unwrap_or_else(|_| panic!("timed out waiting: {what}\n{:#?}", self.room.chat));
        match &update {
            Update::Reset => self.seen.clear(),
            Update::Message(m) => self.seen.push(serde_json::to_value(m).unwrap()),
            _ => {}
        }
        let outcome = self.room.apply([update]);
        self.back.add(outcome.back);
        let draft = self.room.draft(self.back.clone());
        if outcome.draft_changed {
            self.saved = draft;
        } else {
            assert_eq!(self.saved, draft, "the app has to hear of this");
        }
    }

    fn prompt(&mut self, text: &str) {
        self.send(text.into(), When::Soon);
    }

    fn send(&mut self, message: Message, when: When) {
        self.room.send(message, when);
        self.saved = self.room.draft(self.back.clone());
    }

    /// Asks Pi something and waits for the answer.
    fn command(&mut self, command: serde_json::Value, answered: impl Fn(&Controls) -> bool) {
        let what = command.to_string();
        self.room.client.send(command);
        self.until(&what, |c| answered(&c.controls));
    }

    fn start_a_tool(&mut self) {
        self.until("loaded", |c| c.loaded);
        self.prompt("What is in this folder?");
        self.until("a tool runs", |c| {
            matches!(c.transcript.items.last(), Some(TranscriptItem::Tool { .. }))
        });
    }

    /// Has Pi run a tool, with a message to steer it and one for later.
    fn fill_the_queue(&mut self) {
        self.start_a_tool();
        self.prompt("Skip the src folder");
        self.send("Then read the README".into(), When::Later);
        self.until("both are in the queue", |c| {
            c.sending().next().is_none() && c.queue.messages().count() == 2
        });
    }

    /// Sends a prompt and waits until Pi is done.
    fn ask(&mut self, text: &str) {
        self.until("the session is loaded", |c| c.loaded);
        self.prompt(text);
        self.until("Pi is done", |c| {
            !c.is_working() && c.status == Status::Idle
        });
    }

    /// How many prompts the conversation has.
    fn prompts(&self) -> usize {
        let is_prompt = |m: &&serde_json::Value| {
            m["record"]["type"] == "message_start" && m["record"]["message"]["role"] == "user"
        };
        self.seen.iter().filter(is_prompt).count()
    }

    fn confirm(&mut self, yes: bool) {
        let id = self.room.chat.questions[0].dialog.id.clone();
        let reply = if yes { Reply::Yes } else { Reply::No };
        self.room
            .client
            .answer(self.room.chat.reply(&id, &reply).unwrap());
    }

    fn has(&self, f: impl Fn(&TranscriptItem) -> bool) -> bool {
        self.room.chat.transcript.items.iter().any(f)
    }
}

fn is_notice(item: &TranscriptItem, text: &str) -> bool {
    matches!(item, TranscriptItem::Notice(n) if n.contains(text))
}

/// Every message but the deltas, which go once a turn is over.
fn lasting(seen: &[serde_json::Value]) -> Vec<serde_json::Value> {
    host_conformance::lasting(seen)
}

#[test]
fn quitting_the_app_leaves_the_session_running() {
    let desk = Desk::new(&[("app", "tool-call 1")]);
    let host = desk.host();
    let pid = desk.host_pid();
    let session = desk.create(&host, "app");
    let mut w = Window::open(&host, &session);
    w.until("loaded", |c| c.loaded);
    w.prompt("list the files here");
    w.until("the turn starts", |c| c.transcript.running);
    let journaled = w.seen.clone();
    drop(w);

    // The app starts again. It finds the same host, and the finished turn.
    let host = desk.host();
    assert_eq!(desk.host_pid(), pid);
    wait_until("the turn ends without a client", || {
        host.sessions().unwrap()[0].status == Status::Idle
    });
    let mut w = Window::open(&host, &session);
    w.until("loaded", |c| c.loaded);
    assert_eq!(
        lasting(&w.seen)[..lasting(&journaled).len()],
        lasting(&journaled)
    );
    let items = &w.room.chat.transcript.items;
    assert_eq!(items[0], TranscriptItem::User("list the files here".into()));
    assert!(w.has(
        |i| matches!(i, TranscriptItem::Tool { name, status: ToolStatus::Done, output, .. }
            if name == "bash" && output.contains("README.md"))
    ));
    assert!(matches!(
        items.last(),
        Some(TranscriptItem::Assistant {
            streaming: false,
            ..
        })
    ));
    assert_eq!(desk.pis("app").len(), 1, "the same Pi all along");
    // No terminal session: Pi's file is in the app's own folder.
    let args = &desk.pis("app")[0];
    let own = Path::new("sessions").join(&*session.id).join("pi");
    let own = own.to_str().unwrap();
    assert!(args.contains("--session-dir") && args.contains(own));
}

#[test]
fn one_message_can_leave_the_queue() {
    let desk = Desk::new(&[("app", "queue-remove 1")]);
    let host = desk.host();
    let mut w = Window::open(&host, &desk.create(&host, "app"));
    w.fill_the_queue();
    let gone = w.room.chat.queue.messages().next().unwrap();
    assert_eq!(gone.text, "Skip the src folder");
    w.room.unqueue(gone);
    w.until("Pi is done", |c| c.status == Status::Idle);
    let users = w.room.chat.transcript.items.iter().filter_map(|i| match i {
        TranscriptItem::User(m) => Some(&*m.text),
        _ => None,
    });
    let users: Vec<_> = users.collect();
    assert_eq!(users, ["What is in this folder?", "Then read the README"]);
    assert!(w.room.chat.is_settled() && w.back.is_empty());
}

#[test]
fn stop_gives_the_queue_back() {
    let desk = Desk::new(&[("app", "queue-stop 1")]);
    let host = desk.host();
    let session = desk.create(&host, "app");
    let mut w = Window::open(&host, &session);
    w.fill_the_queue();
    let mut left = Left::default();
    left.add(w);
    let mut w = left.take(&session.id).expect("its queue can come back");
    w.room.stop();
    w.until("Pi has stopped", |c| {
        c.status == Status::Idle && c.is_settled()
    });
    assert_eq!(w.back.text, "Skip the src folder\n\nThen read the README");
    assert_eq!(w.prompts(), 1);
    assert!(w.has(|i| is_notice(i, "Stopped.")));
}

/// Real Pi queues both before it answers either.
#[test]
fn two_messages_sent_together_keep_their_own_texts() {
    let desk = Desk::new(&[("app", "queue-together 1")]);
    let host = desk.host();
    let mut w = Window::open(&host, &desk.create(&host, "app"));
    w.start_a_tool();
    w.prompt("Skip the src folder");
    w.prompt("Then read the README");
    w.until("both are in the queue", |c| c.sending().next().is_none());
    w.room.stop();
    w.until("Pi has stopped", |c| {
        c.status == Status::Idle && c.is_settled()
    });
    assert_eq!(w.back.text, "Skip the src folder\n\nThen read the README");
}

#[test]
fn stop_takes_back_a_prompt_that_waits_for_pi() {
    // Pi takes a second to exit, and the prompt waits for the next one.
    let desk = Desk::new(&[("app", "chat 0 1000")]);
    let host = desk.host();
    let app = desk.create(&host, "app");
    let mut w = Window::open(&host, &app);
    w.ask("Say hello");
    host.stop(&app.id).unwrap();
    w.prompt("Say hello");
    w.prompt("and goodbye");
    std::thread::sleep(Duration::from_millis(200));
    w.room.stop();
    w.until("it is back", |c| c.is_settled());
    assert_eq!(w.back.text, "Say hello\n\nand goodbye");
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(w.prompts(), 1);
    assert!(!w.has(|i| is_notice(i, "did not reach Pi")));
}

/// Pi would refuse it.
#[test]
fn nothing_can_be_sent_while_pi_compacts() {
    let desk = Desk::new(&[("app", "compaction 1")]);
    let host = desk.host();
    let mut w = Window::open(&host, &desk.create(&host, "app"));
    w.until("loaded", |c| c.loaded);
    assert!(w.room.can_send());
    w.room.client.send(json!({"type": "compact"}));
    w.until("Pi compacts", |c| c.is_compacting());
    assert!(!w.room.can_send());
    w.until("Pi is done", |c| c.status == Status::Idle);
    assert!(w.room.can_send());
}

/// The queue is only in Pi's memory.
#[test]
fn a_queue_comes_back_when_pi_dies() {
    let desk = Desk::new(&[("app", "queue-stop 1")]);
    let host = desk.host();
    let session = desk.create(&host, "app");
    let mut w = Window::open(&host, &session);
    w.fill_the_queue();
    kill(&desk.pi_pid("app", 0));
    w.until("Pi is back", |c| {
        c.status == Status::Idle && c.queue.is_empty()
    });
    assert_eq!(w.back.text, "Skip the src folder\n\nThen read the README");
    // Whoever opens the session later reads what Pi did not.
    let mut w = Window::open(&host, &session);
    w.until("loaded", |c| c.loaded);
    assert!(w.has(|i| is_notice(i, "Then read the README")) && w.back.is_empty());
}

/// The user sends something and goes to another session at once.
#[cfg(unix)]
#[test]
fn what_a_left_session_sent_is_not_lost() {
    let desk = Desk::new(&[("app", "chat 0")]);
    let host = desk.host();
    let app = desk.create(&host, "app");
    let mut w = Window::open(&host, &app);
    w.until("loaded", |c| c.loaded);
    let mut left = Left::default();

    let pid = desk.host_pid();
    signal("-STOP", &pid);
    w.prompt("Say hello");
    let draft = |w: &Window| w.room.draft("and then".into()).text;
    assert_eq!(draft(&w), "Say hello\n\nand then", "if the app dies now");
    left.add(w);
    signal("-CONT", &pid);
    let w = left.get_mut(&app.id).expect("kept until it has arrived");
    w.until("Pi is done", |c| !c.is_working());
    assert_eq!((draft(w), w.prompts()), ("and then".into(), 1));
    assert!(w.back.is_empty());
    left.let_go();
    assert!(left.get_mut(&app.id).is_none(), "nothing to wait for");

    let mut w = Window::open(&host, &app);
    w.until("loaded", |c| c.loaded);
    host.change(&app.id, &archive(true)).unwrap();
    w.prompt("Say hello");
    left.add(w);
    let w = left.get_mut(&app.id).unwrap();
    w.until("refused", |c| !c.is_working());
    assert_eq!(w.back.text, "Say hello");
}

#[test]
fn model_level_commands_and_pictures() {
    let desk = Desk::new(&[("app", "controls 1")]);
    let host = desk.host();
    let session = desk.create(&host, "app");
    let mut w = Window::open(&host, &session);
    w.until("loaded", |c| c.loaded);
    let ask = |what: &str| json!({"type": what});
    w.command(ask("get_state"), |c| c.model.is_some());
    assert_eq!(w.room.chat.controls.model.as_ref().unwrap().id, "mock-1");
    w.command(ask("get_available_models"), |c| c.models.is_some());
    w.room.ask("get_available_thinking_levels");
    w.until("the levels", |c| c.controls.levels.is_some());
    w.command(ask("get_commands"), |c| c.commands.is_some());
    let commands = w.room.chat.controls.commands.clone().unwrap();
    assert_eq!((commands.len(), &*commands[0].name), (3, "ask"));
    let model = w.room.chat.controls.models.as_ref().unwrap()[1].clone();
    let set = json!({"type": "set_model", "provider": model.provider, "modelId": model.id});
    w.room.set(set);
    w.until("the model", |c| c.controls.model.as_ref() == Some(&model));
    let level = json!({"type": "set_thinking_level", "level": "high"});
    w.command(level, |c| c.level.as_deref() == Some("high"));
    w.room.ask("get_available_thinking_levels");
    w.until("the levels", |c| c.controls.levels.is_some());
    assert_eq!(w.room.chat.controls.levels.as_ref().unwrap().len(), 5);
    let picture = Picture {
        mime: "image/png".into(),
        data: "iVBORw0KGgo=".into(),
    };
    let message = Message {
        text: "What is this?".into(),
        pictures: vec![picture],
    };
    w.send(message, When::Soon);
    w.until("Pi is done", |c| !c.is_working());
    assert!(w.has(|i| matches!(i, TranscriptItem::User(m) if m.pictures.len() == 1)));

    // Another window gets the same without asking, and not what is outdated.
    let mut late = Window::open(&host, &session);
    late.until("loaded", |c| c.loaded);
    let (a, b) = (&w.room.chat.controls, &late.room.chat.controls);
    assert_eq!((&a.model, &a.level), (&b.model, &b.level));
    assert_eq!((&a.models, &a.levels), (&b.models, &b.levels));
    let levels = |m: &&serde_json::Value| m["record"]["command"] == "get_available_thinking_levels";
    assert_eq!(w.seen.iter().filter(levels).count(), 2);
    assert_eq!(late.seen.iter().filter(levels).count(), 1);

    // The lists are those of one Pi. The next one is asked again, once.
    host.stop(&session.id).unwrap();
    w.until("stopped", |c| c.controls.models.is_none());
    for _ in 0..2 {
        w.seen.clear();
        w.room.ask("get_available_models");
        w.room.ask("get_available_models");
        w.until("the models", |c| c.controls.models.is_some());
        w.ask("What is this?");
        let models = |m: &&serde_json::Value| m["record"]["command"] == "get_available_models";
        assert_eq!(w.seen.iter().filter(models).count(), 1);
        // The picker asks each time it opens, and shows the old list until then.
        w.seen.clear();
        w.room.ask_again("get_available_models");
        assert!(w.room.chat.controls.models.is_some());
        w.ask("What is this?");
        assert_eq!(w.seen.iter().filter(models).count(), 1);
        host.stop(&session.id).unwrap();
        w.until("stopped", |c| c.controls.models.is_none());
    }
}

#[test]
fn a_window_survives_the_death_of_the_host() {
    let desk = Desk::new(&[("app", "chat 6")]);
    let host = desk.host();
    let session = desk.create(&host, "app");
    let mut w = Window::open(&host, &session);
    w.until("loaded", |c| c.loaded);
    w.prompt("Say hello");
    w.until("the reply streams", |c| {
        matches!(c.transcript.items.last(), Some(TranscriptItem::Assistant { blocks, .. }) if !blocks.is_empty())
    });
    let dead = desk.kill_host();

    // The client itself starts a new host.
    w.until("lost", |c| matches!(c.connection, Connection::Lost(_)));
    w.until("back", |c| {
        c.connection == Connection::Live && c.status == Status::Stopped
    });
    assert_ne!(desk.host_pid(), dead);
    assert!(!w.room.chat.is_working());
    assert!(w.has(|i| is_notice(i, "interrupted")), "{:#?}", w.room.chat);
    wait_until("the old Pi is gone", || {
        !alive(desk.pis("app")[0].split(' ').next().unwrap())
    });

    w.ask("Say hello");
    let seqs: Vec<u64> = w.seen.iter().map(|m| m["seq"].as_u64().unwrap()).collect();
    let expected: Vec<u64> = (1..=seqs.len() as u64).collect();
    assert_eq!(seqs, expected, "nothing is missing and nothing comes twice");
    // A window that opens now sees the same.
    let mut late = Window::open(&host, &session);
    late.until("loaded", |c| c.loaded);
    w.catch_up_with(&late);
    assert_eq!(lasting(&late.seen), lasting(&w.seen));
}

#[test]
fn a_prompt_sent_while_the_host_is_away_arrives_once() {
    let desk = Desk::new(&[("app", "chat 0")]);
    let host = desk.host();
    let session = desk.create(&host, "app");
    let mut w = Window::open(&host, &session);
    w.ask("Say hello");
    desk.kill_host();
    w.until("lost", |c| matches!(c.connection, Connection::Lost(_)));
    w.ask("Say hello");
    assert_eq!(w.prompts(), 2);
}

#[test]
fn a_session_opened_again_still_hears_its_window() {
    let desk = Desk::new(&[("app", "chat 0")]);
    let host = desk.host();
    let session = desk.create(&host, "app");
    for turns in 1..=3 {
        let mut w = Window::open(&host, &session);
        w.ask("Say hello");
        assert_eq!(w.prompts(), turns);
    }
}

#[test]
fn a_question_waits_for_the_next_window() {
    let desk = Desk::new(&[("app", "dialog 0")]);
    let host = desk.host();
    let session = desk.create(&host, "app");
    let mut w = Window::open(&host, &session);
    w.until("loaded", |c| c.loaded);
    w.prompt("Clean the build");
    w.until("the question", |c| !c.questions.is_empty());
    drop(w);
    let waiting = &host.sessions().unwrap()[0];
    assert!(waiting.needs_input);

    let mut w = Window::open(&host, &session);
    w.until("the question", |c| c.loaded && !c.questions.is_empty());
    assert_eq!(w.room.chat.questions.len(), 1);
    w.confirm(true);
    w.until("Pi is done", |c| c.status == Status::Idle);
    assert!(w.has(
        |i| matches!(i, TranscriptItem::Question { outcome: Some(o), title, .. }
            if o == "Yes" && title.contains("Run this command?"))
    ));
    assert!(!host.sessions().unwrap()[0].needs_input);
}

#[test]
fn a_new_host_clears_up_before_anybody_looks() {
    let desk = Desk::new(&[("app", "dialog 0")]);
    let host = desk.host();
    let session = desk.create(&host, "app");
    let mut w = Window::open(&host, &session);
    w.until("loaded", |c| c.loaded);
    w.prompt("Clean the build");
    w.until("the question", |c| !c.questions.is_empty());
    drop(w);
    desk.kill_host();
    let host = desk.host();
    wait_until("the list is true again", || {
        let s = &host.sessions().unwrap()[0];
        !s.needs_input && s.status == Status::Stopped
    });
    let pi = desk.pis("app")[0].split(' ').next().unwrap().to_owned();
    assert!(!alive(&pi));
    assert_eq!(desk.pis("app").len(), 1, "looking does not start Pi");
}

#[test]
fn sessions_in_different_folders_work_at_the_same_time() {
    let desk = Desk::new(&[("one", "tool-call 1"), ("two", "chat 1")]);
    let host = desk.host();
    let (one, two) = (desk.create(&host, "one"), desk.create(&host, "two"));
    let (mut a, mut b) = (Window::open(&host, &one), Window::open(&host, &two));
    a.until("loaded", |c| c.loaded);
    b.until("loaded", |c| c.loaded);
    a.prompt("list the files here");
    b.prompt("Say hello");
    a.until("one runs", |c| c.transcript.running);
    b.until("two runs", |c| c.transcript.running);
    let busy = host.sessions().unwrap();
    assert!(busy.iter().all(|s| s.status == Status::Working), "{busy:?}");
    for w in [&mut a, &mut b] {
        w.until("done", |c| c.status == Status::Idle && !c.is_working());
    }
    assert!(a.has(|i| matches!(i, TranscriptItem::Tool { .. })));
    assert!(!b.has(|i| matches!(i, TranscriptItem::Tool { .. })));
}

#[test]
fn stop_and_delete() {
    let desk = Desk::new(&[("app", "chat 0"), ("other", "chat 8")]);
    let host = desk.host();
    let (app, other) = (desk.create(&host, "app"), desk.create(&host, "other"));
    let mut w = Window::open(&host, &app);
    w.ask("Say hello");
    host.stop(&app.id).unwrap();
    w.until("stopped", |c| c.status == Status::Stopped);
    assert!(!w.has(|i| matches!(i, TranscriptItem::Notice(_))));
    w.ask("Say hello");
    assert_eq!(desk.pis("app").len(), 2, "the prompt started Pi again");

    // Also in the middle of a turn.
    let mut o = Window::open(&host, &other);
    o.until("loaded", |c| c.loaded);
    o.prompt("Say hello");
    o.until("runs", |c| c.transcript.running);
    let dir = desk.starter.home.join("sessions").join(&*other.id);
    assert!(dir.join("journal.db").exists());
    host.delete(&other.id).unwrap();
    assert!(!dir.exists());
    assert!(desk.dir.join("other/recording").exists());
    let pi = desk.pis("other")[0].split(' ').next().unwrap().to_owned();
    assert!(!alive(&pi));
    o.until("gone", |c| matches!(c.connection, Connection::Gone(_)));
    let left: Vec<String> = host
        .sessions()
        .unwrap()
        .iter()
        .map(|s| s.id.to_string())
        .collect();
    assert_eq!(left, [app.id.to_string()]);
    let again = host.delete(&other.id).unwrap_err();
    assert!(matches!(again, ApiFailure::Refused(p) if p.code == "notFound"));
}

#[test]
fn making_a_session() {
    let desk = Desk::new(&[("app", "chat 0")]);
    let host = desk.host();
    let first = desk.create(&host, "app");
    let again = desk.create(&host, "app");
    assert_eq!(first.id, again.id, "the same key gives the same session");
    let request = desk.request("app", "another key", None);
    assert_ne!(host.create(&request).unwrap().id, first.id);
    assert_eq!(host.sessions().unwrap().len(), 2);

    for bad in ["nowhere", "app/recording"] {
        let refused = host.create(&desk.request(bad, bad, None)).unwrap_err();
        assert!(matches!(refused, ApiFailure::Refused(p) if p.code == "invalid"));
    }
    assert_eq!(host.sessions().unwrap().len(), 2);
}

#[test]
fn a_folder_with_its_own_settings_needs_the_users_trust() {
    let desk = Desk::new(&[("plain", "chat 0"), ("yes", "chat 0"), ("no", "chat 0")]);
    for project in ["yes", "no"] {
        std::fs::create_dir(desk.dir.join(project).join(".pi")).unwrap();
        std::fs::write(desk.dir.join(project).join(".pi/settings.json"), "{}").unwrap();
    }
    let host = desk.host();
    desk.create(&host, "plain");
    let ApiFailure::Refused(asks) = host.create(&desk.request("yes", "y", None)).unwrap_err()
    else {
        panic!()
    };
    assert_eq!(asks.code, "trustNeeded");
    let file = desk.dir.join("yes").join(".pi").join("settings.json");
    assert_eq!(asks.resources, [file.display().to_string()]);
    assert_eq!(host.sessions().unwrap().len(), 1, "nothing was made");

    let yes = host.create(&desk.request("yes", "y", Some(true))).unwrap();
    host.create(&desk.request("no", "n", Some(false))).unwrap();
    // Asked once per folder.
    host.create(&desk.request("yes", "y2", None)).unwrap();
    wait_until("both have started", || desk.pis("yes").len() == 2);
    wait_until("the others have started", || {
        desk.pis("no").len() == 1 && desk.pis("plain").len() == 1
    });
    // And remembered by a new host.
    desk.kill_host();
    let mut w = Window::open(&host, &yes);
    w.ask("Say hello");

    wait_until("every Pi has started", || desk.pis("yes").len() == 3);
    let flags = |project: &str| -> Vec<&str> {
        let pis = desk.pis(project);
        let flag = |args: &String| {
            let has = |f: &str| args.split(' ').any(|a| a == f);
            match (has("--approve"), has("--no-approve")) {
                (true, false) => "approve",
                (false, true) => "no-approve",
                (false, false) => "none",
                _ => "both",
            }
        };
        pis.iter().map(flag).collect()
    };
    assert_eq!(flags("yes"), ["approve"; 3]);
    assert_eq!(flags("no"), ["no-approve"]);
    assert_eq!(flags("plain"), ["none"]);
}

#[test]
fn a_session_says_why_pi_does_not_run() {
    let mut desk = Desk::new(&[("app", "chat 0")]);
    let pi = desk.with_script();
    let host = desk.host();
    let session = desk.create(&host, "app");
    let mut w = Window::open(&host, &session);
    w.ask("Say hello");
    host.stop(&session.id).unwrap();
    w.until("stopped", |c| c.status == Status::Stopped);

    std::fs::rename(desk.dir.join("app"), desk.dir.join("moved")).unwrap();
    // Its past can be read, but Pi is not started in a missing folder.
    w.prompt("Say hello");
    w.until("refused", |c| !c.is_working());
    assert!(w.has(|i| is_notice(i, "is not there any more")));
    assert_eq!(w.room.chat.status, Status::Stopped);
    assert_eq!(w.prompts(), 1);
    assert!(host.list().unwrap().folders[0].missing);

    // Pi itself fails, and says something about it.
    std::fs::rename(desk.dir.join("moved"), desk.dir.join("app")).unwrap();
    let good = std::fs::read_to_string(&pi).unwrap();
    let bad = if cfg!(windows) {
        "console.error('Extension x is broken'); process.exitCode = 7;\n"
    } else {
        "#!/bin/sh\necho 'Extension x is broken' >&2\nexit 7\n"
    };
    std::fs::write(&pi, bad).unwrap();
    w.prompt("Say hello");
    w.until("failed", |c| c.status == Status::Failed && !c.is_working());
    assert!(
        w.has(|i| is_notice(i, "Extension x is broken")),
        "{:#?}",
        w.room.chat
    );
    let check = host.pi(true).unwrap();
    assert!(!check.ok && check.problem.is_some());

    std::fs::write(&pi, good).unwrap();
    w.ask("Say hello");
    assert!(host.pi(false).unwrap().ok);
}

/// The home folder is private, but what Pi makes in a project is not.
#[cfg(unix)]
#[test]
fn pi_has_the_users_umask() {
    let desk = Desk::new(&[("app", "chat 0")]);
    let host = desk.host();
    desk.create(&host, "app");
    wait_until("Pi has started", || !desk.pis("app").is_empty());
    let own = Command::new("sh").args(["-c", "umask"]).output().unwrap();
    let own = String::from_utf8(own.stdout).unwrap();
    assert_ne!(own.trim(), "0077", "the test needs another umask");
    let pi = std::fs::read_to_string(desk.dir.join("app.umask")).unwrap();
    assert_eq!(pi, own);
    let journals = desk.starter.home.join("sessions");
    let mode = journals.metadata().unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700);
}

#[cfg(unix)]
#[test]
fn pi_has_the_login_shells_umask() {
    let mut desk = Desk::new(&[("app", "chat 0")]);
    let script = |name: &str, text: String| {
        let path = desk.dir.join(name);
        write_program(&path, text);
        path
    };
    let shell = script("shell", "#!/bin/sh\numask 027\neval \"$4\"\n".into());
    // Starts the host for a user with that shell.
    let pi_host = script(
        "start",
        format!(
            "#!/bin/sh\nSHELL='{}' exec '{}' \"$@\"\n",
            shell.display(),
            env!("CARGO_BIN_EXE_pi-host")
        ),
    );
    desk.starter.pi_host = pi_host;
    desk.starter.serve_args.push("--login-env".into());
    let host = desk.host();
    desk.create(&host, "app");
    desk.wait_until_idle(&host);
    let pi = std::fs::read_to_string(desk.dir.join("app.umask")).unwrap();
    assert_eq!(pi.trim(), "0027");
}

/// A Pi that takes a minute to exit is still there when the next host starts.
/// Not on Windows, which ends it with its host.
#[test]
fn a_new_host_stops_the_pis_that_the_last_one_left() {
    let desk = Desk::new(&[
        ("app", "chat 0 60000"),
        ("gone", "chat 0 60000"),
        ("unloaded", "chat 0 60000"),
    ]);
    let host = desk.host();
    let app = desk.create(&host, "app");
    let gone = desk.create(&host, "gone");
    let unloaded = desk.create(&host, "unloaded");
    desk.wait_until_idle(&host);
    let unloaded_pi = desk.pi_pid("unloaded", 0);
    let (pi, gone_pi) = (desk.pi_pid("app", 0), desk.pi_pid("gone", 0));
    let files = desk.starter.home.join("sessions").join(&*gone.id);
    desk.kill_host();
    // This one was being deleted.
    let db = rusqlite::Connection::open(desk.starter.home.join("host.db")).unwrap();
    db.execute(
        "UPDATE sessions SET deleting = 1 WHERE id = ?1",
        [&*gone.id],
    )
    .unwrap();
    // And this one the next host does not load by itself.
    db.execute(
        "UPDATE sessions SET status = 'stopped' WHERE id = ?1",
        [&*unloaded.id],
    )
    .unwrap();
    drop(db);
    assert!(files.exists());
    let pis = [&unloaded_pi, &pi, &gone_pi];
    if cfg!(windows) {
        wait_until("Windows has ended them", || !pis.iter().any(|pi| alive(pi)));
    } else {
        assert!(pis.iter().all(|pi| alive(pi)));
    }

    let host = desk.host();
    host.delete(&unloaded.id).unwrap();
    assert!(!alive(&unloaded_pi));
    let left = host.sessions().unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].id, app.id);
    wait_until("its files are deleted", || !files.exists());
    assert!(!alive(&gone_pi), "first Pi goes, and then its files");
    let mut w = Window::open(&host, &app);
    w.ask("Say hello");
    assert!(!alive(&pi), "two Pis would write to one conversation");
    let db = rusqlite::Connection::open(desk.starter.home.join("host.db")).unwrap();
    let rows: i64 = db
        .query_row("SELECT count(*) FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 1);
}

/// Whoever asks an old host to retire may give up or quit. The host then goes
/// all the same: it takes no more work, so it would be of no use.
#[test]
fn a_host_retires_also_when_the_asker_has_gone() {
    use std::io::Write;
    let desk = Desk::new(&[("app", "chat 0 60000")]);
    let host = desk.host();
    let session = desk.create(&host, "app");
    desk.wait_until_idle(&host);
    desk.kill_host();
    // The new host needs two seconds to stop the old Pi, and answers after
    // that.
    let host = desk.host();
    let pid = desk.host_pid();
    let mut asker = socket::connect(&desk.starter.home.join("host.sock")).unwrap();
    asker
        .write_all(b"POST /host/retire HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\n\r\n")
        .unwrap();
    drop(asker);
    wait_until("the host has gone", || !alive(&pid));
    let mut w = Window::open(&host, &session);
    w.ask("Say hello");
}

/// Another build of pi-host: the same program with other bytes.
fn other_build(dir: &Path) -> PathBuf {
    let path = dir.join(program("other-pi-host"));
    let mut code = std::fs::read(env!("CARGO_BIN_EXE_pi-host")).unwrap();
    if !cfg!(target_os = "macos") {
        code.extend(b"other");
    }
    write_program(&path, code);
    if cfg!(target_os = "macos") {
        let sign = ["--force", "--sign", "-", "--identifier", "other"];
        let done = Command::new("codesign").args(sign).arg(&path).status();
        assert!(done.unwrap().success());
    }
    path
}

#[test]
fn an_update_replaces_an_idle_host_and_leaves_a_busy_one() {
    let desk = Desk::new(&[("app", "chat 0"), ("busy", "dialog 0")]);
    let old = desk.host();
    let app = desk.create(&old, "app");
    let mut w = Window::open(&old, &app);
    w.ask("Say hello");
    let first = desk.host_pid();

    let mut updated = desk.starter.clone();
    updated.pi_host = other_build(&desk.dir);
    let host = Host::start(updated.clone()).unwrap();
    let second = desk.host_pid();
    assert!(second != first && !alive(&first));
    // The window comes back by itself. Its next prompt starts Pi.
    w.until("lost", |c| matches!(c.connection, Connection::Lost(_)));
    w.until("back", |c| c.connection == Connection::Live);
    w.ask("Say hello");

    let busy = desk.create(&host, "busy");
    let mut b = Window::open(&host, &busy);
    b.until("loaded", |c| c.loaded);
    b.prompt("Clean the build");
    b.until("the question", |c| !c.questions.is_empty());
    let host = desk.host();
    assert_eq!(desk.host_pid(), second, "it is not interrupted");
    // The older host still does everything, also for the idle sessions.
    // Several of them: one that is asked after the busy one proves nothing.
    assert_eq!(host.sessions().unwrap().len(), 2);
    w.ask("Say hello");
    let idle: Vec<_> = (0..4)
        .map(|n| {
            let key = format!("idle {n}");
            let session = host.create(&desk.request("app", &key, None)).unwrap();
            let mut w = Window::open(&host, &session);
            w.ask("Say hello");
            w
        })
        .collect();
    desk.host();
    assert_eq!(desk.host_pid(), second);
    for mut w in idle {
        w.ask("Say hello");
        assert_eq!(w.prompts(), 2);
    }
    b.confirm(true);
    b.until("done", |c| c.status == Status::Idle);
    wait_until("the update goes in", || {
        desk.host();
        desk.host_pid() != second
    });
    // Both windows find the new host. If the test ended before, they could
    // still start one for a desk that is gone.
    for w in [&mut w, &mut b] {
        w.until("lost", |c| matches!(c.connection, Connection::Lost(_)));
        w.until("back", |c| c.connection == Connection::Live);
    }
}

/// There is no uninstaller: the user drags the app to the Trash.
#[test]
fn the_host_ends_once_the_app_is_deleted() {
    let mut desk = Desk::new(&[("app", "dialog 0")]);
    let app = desk.dir.join(program("app-of-the-user"));
    std::fs::copy(env!("CARGO_BIN_EXE_pi-host"), &app).unwrap();
    desk.starter.pi_host = app.clone();
    let look = ["--look-for-app-ms", "50"].map(String::from);
    desk.starter.serve_args.extend(look);
    let host = desk.host();
    let pid = desk.host_pid();
    let stays = |why: &str| {
        std::thread::sleep(Duration::from_millis(500));
        assert!(alive(&pid), "{why}");
    };
    let mut w = Window::open(&host, &desk.create(&host, "app"));
    w.prompt("Clean the build");
    w.until("the question", |c| !c.questions.is_empty());
    stays("the app is there");
    std::fs::rename(&app, desk.dir.join("in the Trash")).unwrap();
    stays("a window is open");
    let room = w.room;
    drop(w.updates);
    drop(room);
    stays("Pi asks something");
    let mut w = Window::open(&host, &host.sessions().unwrap()[0]);
    w.until("the question", |c| !c.questions.is_empty());
    w.confirm(true);
    w.until("done", |c| c.status == Status::Idle);
    drop(w);
    wait_until("the host has gone", || !alive(&pid));

    // The user changes their mind.
    std::fs::rename(desk.dir.join("in the Trash"), &app).unwrap();
    assert_eq!(desk.host().sessions().unwrap().len(), 1);
}

/// The same, with the launch agent that would start the host again. It is
/// added to the user's own, so this only runs when asked for.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "adds a launch agent for a moment"]
fn launchd_does_not_start_the_host_of_a_deleted_app() {
    let mut desk = Desk::new(&[("app", "chat 0")]);
    let app = desk.dir.join(program("app-of-the-user"));
    std::fs::copy(env!("CARGO_BIN_EXE_pi-host"), &app).unwrap();
    desk.starter.pi_host = app.clone();
    let label = format!("dev.pi-desktop.test-{}", std::process::id());
    desk.starter.launch_agent = Some(label.clone());
    let look = ["--look-for-app-ms", "50"].map(String::from);
    desk.starter.serve_args.extend(look);
    let agents = std::env::home_dir().unwrap().join("Library/LaunchAgents");
    let file = agents.join(format!("{label}.plist"));
    let uid = Command::new("id").arg("-u").output().unwrap().stdout;
    let service = format!("gui/{}/{label}", String::from_utf8(uid).unwrap().trim());
    let job = || {
        let out = Command::new("launchctl").args(["print", &service]).output();
        String::from_utf8(out.unwrap().stdout).unwrap()
    };

    let host = desk.host();
    let pid = desk.host_pid();
    let mut w = Window::open(&host, &desk.create(&host, "app"));
    w.ask("Say hello");
    drop(w);
    assert!(file.exists());
    assert!(job().contains(&format!("pid = {pid}\n")), "{}", job());
    // launchd starts a host again that did not end by itself.
    kill(&pid);
    wait_until("launchd has started it again", || desk.host_pid() != pid);
    let pid = desk.host_pid();

    std::fs::remove_file(&app).unwrap();
    wait_until("the host has gone", || !alive(&pid));
    // launchd waits up to ten seconds before it starts something again.
    std::thread::sleep(Duration::from_secs(15));
    let after = job();
    let _ = Command::new("launchctl")
        .args(["bootout", &service])
        .status();
    assert!(!after.contains("pid = "), "{after}");
    assert!(!file.exists());
}

/// What Pi writes can be a part of a prompt or a reply, or a key.
#[test]
fn the_log_does_not_quote_pi() {
    let mut desk = Desk::new(&[("app", "chat 0")]);
    let script = if cfg!(windows) {
        "if (process.argv[2] === '--version') console.log('1.10.0');\n\
         else { console.log('sk-one'); console.error('sk-two'); process.exitCode = 1; }\n"
    } else {
        "#!/bin/sh\n[ \"$1\" = --version ] && { echo 1.10.0; exit; }\n\
         echo sk-one; echo sk-two >&2; exit 1\n"
    };
    write_program(&desk.with_script(), script);
    let host = desk.host();
    let mut w = Window::open(&host, &desk.create(&host, "app"));
    w.until("Pi has failed", |c| c.status == Status::Failed);
    // The user does get to see it.
    let shown = format!("{:?}", w.seen);
    assert!(shown.contains("sk-two"), "{shown}");
    let log = desk.starter.log();
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(text.contains("Pi stopped unexpectedly"), "{text}");
    assert!(text.contains("(6 bytes)"), "{text}");
    assert!(!text.contains("sk-"), "{text}");
    // On Windows, tests/windows.rs looks at that.
    #[cfg(unix)]
    {
        let mode = log.metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

/// Earlier builds quoted Pi in a log of another name.
#[test]
fn the_log_of_an_earlier_build_goes_once_its_host_has_ended() {
    let desk = Desk::new(&[("app", "dialog 0")]);
    let host = desk.host();
    let first = desk.host_pid();
    let mut w = Window::open(&host, &desk.create(&host, "app"));
    w.prompt("Clean the build");
    w.until("the question", |c| !c.questions.is_empty());
    // As if the host that runs were of such a build.
    let old = desk.starter.home.join("host.log");
    std::fs::write(&old, "pi-host: ignoring a line: my prompt\n").unwrap();
    let mut updated = desk.starter.clone();
    updated.pi_host = other_build(&desk.dir);
    Host::start(updated.clone()).unwrap();
    assert_eq!(desk.host_pid(), first, "a question is open");
    assert!(old.exists(), "it is in use");
    w.confirm(true);
    w.until("done", |c| c.status == Status::Idle);
    wait_until("the update goes in", || {
        Host::start(updated.clone()).unwrap();
        desk.host_pid() != first
    });
    assert!(!old.exists());
    w.until("lost", |c| matches!(c.connection, Connection::Lost(_)));
    w.until("back", |c| c.connection == Connection::Live);
}

/// Pi can be idle and still have something to do.
#[test]
fn an_update_waits_for_a_question_and_for_a_command() {
    let desk = Desk::new(&[("ask", "later.jsonl 1"), ("bash", "user-bash 8")]);
    // An extension asks something on its own, outside of any turn.
    let question = json!({"type": "extension_ui_request", "id": "q", "method": "confirm",
        "title": "Tidy up?", "message": ""});
    let records = [
        json!({"recording": 1, "scenario": "later", "pi": "1.10.0", "description": ""}),
        json!({"t": 0, "in": {"id": "r-1", "type": "get_session_stats"}}),
        json!({"t": 1, "out": {"id": "r-1", "type": "response", "command": "get_session_stats", "success": true}}),
        json!({"t": 2, "out": question}),
        json!({"t": 3, "in": {"type": "extension_ui_response", "id": "q", "confirmed": true}}),
    ];
    let lines: String = records.iter().map(|r| format!("{r}\n")).collect();
    std::fs::write(desk.dir.join("ask/later.jsonl"), lines).unwrap();
    let mut updated = desk.starter.clone();
    updated.pi_host = other_build(&desk.dir);

    let host = desk.host();
    let first = desk.host_pid();
    let mut w = Window::open(&host, &desk.create(&host, "ask"));
    w.until("loaded", |c| c.loaded);
    w.room.client.send(json!({"type": "get_session_stats"}));
    w.until("the question", |c| !c.questions.is_empty());
    assert_eq!(w.room.chat.status, Status::Idle);
    Host::start(updated.clone()).unwrap();
    assert_eq!(desk.host_pid(), first, "a question is open");
    w.confirm(true);
    w.until("it is answered", |c| c.questions.is_empty());

    let mut b = Window::open(&host, &desk.create(&host, "bash"));
    b.until("loaded", |c| c.loaded && c.status == Status::Idle);
    b.room
        .client
        .send(json!({"type": "bash", "command": "sleep 1; echo finished"}));
    let sent = Instant::now();
    while !matches!(
        b.updates.recv_timeout(PATIENCE),
        Ok(Update::Accepted { .. })
    ) {
        assert!(sent.elapsed() < PATIENCE);
    }
    Host::start(updated.clone()).unwrap();
    assert_eq!(desk.host_pid(), first, "a command runs");
    wait_until("the update goes in", || {
        Host::start(updated.clone()).unwrap();
        desk.host_pid() != first
    });
    for w in [&mut w, &mut b] {
        w.until("lost", |c| matches!(c.connection, Connection::Lost(_)));
        w.until("back", |c| c.connection == Connection::Live);
    }
}

/// One session with Fake Pi, without a host around it.
fn bare_session(dir: &Path, env: &[(&str, &str)]) -> std::sync::Arc<pi_host::session::Session> {
    use pi_host::session::{Config, PiLaunch, Session};
    let env = env.iter().map(|(k, v)| (k.to_string(), v.to_string()));
    let launch = PiLaunch {
        program: fake_pi::binary_path().unwrap(),
        args: Vec::new(),
        cwd: None,
        env: Some(env.collect()),
        umask: None,
        version: None,
    };
    let config = Config {
        launch: Box::new(move || Ok(launch.clone())),
        pi_version: None,
        start_now: false,
        observer: None,
        refuse: None,
        idle_timeout: None,
        max_restarts: 0,
        presence: pi_host::presence::Presence::new(),
        unattended_timeout: PATIENCE,
    };
    let journal = pi_host::journal::Journal::open(&dir.join("journal.db")).unwrap();
    Session::start(journal, config).unwrap()
}

/// What a client gets for a command, after its welcome.
fn bare_command(session: &pi_host::session::Session, key: &str) -> Option<Vec<String>> {
    let conn = session.join(1);
    assert_eq!(session.next(conn).unwrap().len(), 1);
    let command = serde_json::from_value(json!({"type": "get_state"})).unwrap();
    session.command(conn, "app", key, command);
    let answer = session.next(conn);
    session.leave(conn);
    answer
}

/// A command that comes while the host retires is for the next one.
#[test]
fn a_retiring_session_sends_commands_away() {
    let dir = scratch_dir();
    let session = bare_session(&dir, &[]);
    assert!(session.retire());
    assert_eq!(bare_command(&session, "k-1"), None);
    session.carry_on();
    assert!(bare_command(&session, "k-1").unwrap()[0].contains(r#""id":"h-1""#));
    session.shut_down();
    let _ = std::fs::remove_dir_all(dir);
}

/// So is one that waits for Pi when the host is told to go.
#[test]
fn a_waiting_command_is_work_and_goes_to_the_next_host() {
    let dir = scratch_dir();
    let session = bare_session(&dir, &[("FAKE_PI_EXIT_DELAY_MS", "2000")]);
    bare_command(&session, "k-1").unwrap();
    wait_until("Pi has answered", || session.retire());
    session.carry_on();
    // Pi says nothing while it exits, and the command waits for the next.
    session.stop();
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| bare_command(&session, "k-2"));
        std::thread::sleep(Duration::from_millis(500));
        assert!(!session.retire(), "a command waits");
        session.shut_down();
        assert_eq!(waiting.join().unwrap(), None);
    });
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn two_apps_starting_together_get_one_host() {
    let desk = Desk::new(&[]);
    let hosts: Vec<_> = (0..4)
        .map(|_| {
            let starter = desk.starter.clone();
            std::thread::spawn(move || Host::start(starter).unwrap())
        })
        .collect();
    for h in hosts {
        assert!(h.join().unwrap().sessions().unwrap().is_empty());
    }
    #[cfg(unix)]
    {
        let ps = Command::new("ps")
            .args(["-axo", "args="])
            .output()
            .unwrap()
            .stdout;
        let home = desk.starter.home.display().to_string();
        let serving = String::from_utf8_lossy(&ps)
            .lines()
            .filter(|l| l.contains(&home) && l.contains(" serve "))
            .count();
        assert_eq!(serving, 1);
        let mode = |p: &Path| p.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&desk.starter.home), 0o700);
        assert_eq!(mode(&desk.starter.home.join("host.sock")), 0o600);
        assert_eq!(mode(&desk.starter.home.join("host.db")), 0o600);
    }
}

/// The app waits for the output of `pi-host start` to end. On macOS, that
/// program can get a pipe that another thread of the app is making, and the
/// host that it leaves must not keep it.
#[cfg(unix)]
#[test]
fn the_host_keeps_no_pipe_of_the_app_open() {
    use std::io::Read;
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    let desk = Desk::new(&[]);
    let (mut reader, writer) = std::io::pipe().unwrap();
    let raw = writer.as_raw_fd();
    let mut cmd = Command::new(&desk.starter.pi_host);
    cmd.arg("start").arg("--home").arg(&desk.starter.home);
    cmd.arg("--").args(&desk.starter.serve_args);
    // SAFETY: fcntl is async-signal-safe.
    unsafe {
        cmd.pre_exec(move || {
            nix::libc::fcntl(raw, nix::libc::F_SETFD, 0);
            Ok(())
        });
    }
    assert!(cmd.status().unwrap().success());
    drop(writer);
    let (send, end) = channel();
    std::thread::spawn(move || send.send(reader.read(&mut [0]).unwrap()));
    assert_eq!(end.recv_timeout(PATIENCE), Ok(0), "the host holds it open");
}

/// launchd runs the host, and starts it again after a crash.
#[cfg(target_os = "macos")]
#[test]
fn the_launch_agent() {
    let mut desk = Desk::new(&[("app", "chat 0")]);
    let label = format!("dev.pi-desktop.test-{}", std::process::id());
    desk.starter.launch_agent = Some(label.clone());
    struct Remove(String);
    impl Drop for Remove {
        fn drop(&mut self) {
            let uid = Command::new("id").arg("-u").output().unwrap().stdout;
            let uid = String::from_utf8_lossy(&uid).trim().to_owned();
            let service = format!("gui/{uid}/{}", self.0);
            let _ = Command::new("launchctl")
                .args(["bootout", &service])
                .status();
            let home = std::env::home_dir().unwrap();
            let plist = home.join(format!("Library/LaunchAgents/{}.plist", self.0));
            let _ = std::fs::remove_file(plist);
        }
    }
    let _remove = Remove(label.clone());

    let host = desk.host();
    let first = desk.host_pid();
    let listed = Command::new("launchctl")
        .args(["list", &label])
        .output()
        .unwrap();
    let listed = String::from_utf8_lossy(&listed.stdout).into_owned();
    assert!(
        listed.contains(&format!("\"PID\" = {first};")),
        "launchd runs the host: {listed}"
    );
    let session = desk.create(&host, "app");
    let mut w = Window::open(&host, &session);
    w.ask("Say hello");

    kill(&first);
    // Nobody asks for it here: launchd brings it back.
    wait_until("launchd starts it again", || {
        let pid = desk.host_pid();
        pid != first && alive(&pid)
    });
    w.ask("Say hello");
    // An update goes through launchd too.
    let mut updated = desk.starter.clone();
    updated.pi_host = other_build(&desk.dir);
    Host::start(updated).unwrap();
    w.ask("Say hello");
}

#[test]
fn what_a_window_shows_of_real_sessions() {
    let desk = Desk::new(&[
        ("error", "error 1"),
        ("deny", "dialog-deny 1"),
        ("select", "dialog-select 1"),
        ("timeout", "dialog-timeout 1"),
        ("abort", "abort 1"),
        ("lines", "u2028.jsonl 1"),
    ]);
    let host = desk.host();
    let open = |project: &str| Window::open(&host, &desk.create(&host, project));

    let mut w = open("error");
    w.ask("Trigger an error");
    assert!(w.has(|i| matches!(i, TranscriptItem::Notice(n) if n.contains("Invalid request"))));

    let mut w = open("deny");
    w.prompt("Clean the build");
    w.until("a question", |c| !c.questions.is_empty());
    w.confirm(false);
    w.until("Pi is done", |c| !c.is_working());
    assert!(w.has(|i| matches!(i, TranscriptItem::Question { outcome: Some(o), .. } if o == "No")));
    assert!(w.has(|i| matches!(i, TranscriptItem::Notice(n) if n == "Command blocked")));

    // Fake Pi stops with an error if it gets another answer than real Pi got.
    let mut w = open("select");
    w.prompt("Clean the build");
    w.until("a question", |c| !c.questions.is_empty());
    let dialog = w.room.chat.questions[0].dialog.clone();
    let choice = Reply::Value(dialog.options[0].clone());
    w.room
        .client
        .answer(w.room.chat.reply(&dialog.id, &choice).unwrap());
    w.until("Pi is done", |c| {
        assert_ne!(c.status, Status::Restarting, "Fake Pi refused the answer");
        !c.is_working()
    });

    // The extension waits only for a moment. No dead question stays.
    let mut w = open("timeout");
    w.ask("Clean the build");
    assert!(w.room.chat.questions.is_empty());
    assert!(w.has(|i| matches!(i, TranscriptItem::Question { outcome: Some(o), .. } if o == "No answer in time")));

    let mut w = open("abort");
    w.prompt("Write a long essay");
    w.until("Pi writes", |c| c.transcript.items.len() > 1);
    w.room.client.send(json!({"type": "abort"}));
    w.until("Pi has stopped", |c| !c.is_working());
    let notices = w.room.chat.transcript.items.iter();
    let notices = notices.filter(|i| matches!(i, TranscriptItem::Notice(_)));
    assert_eq!(
        notices.collect::<Vec<_>>(),
        [&TranscriptItem::Notice("Stopped.".into())]
    );

    // U+2028 ends a line in JavaScript, but not a record of Pi.
    let text = "line\u{2028}sep";
    let delta = json!({"type": "text_delta", "contentIndex": 0, "delta": text});
    let records = [
        json!({"recording": 1, "scenario": "u2028", "pi": "1.10.0", "description": ""}),
        json!({"t": 0, "in": {"id": "r-1", "type": "prompt", "message": "x"}}),
        json!({"t": 1, "out": {"id": "r-1", "type": "response", "command": "prompt", "success": true}}),
        json!({"t": 2, "out": {"type": "message_update", "assistantMessageEvent": delta}}),
        json!({"t": 3, "out": {"type": "agent_settled", "aborted": false}}),
    ];
    let lines: String = records.iter().map(|r| format!("{r}\n")).collect();
    assert!(lines.contains('\u{2028}'), "written as it is, not escaped");
    std::fs::write(desk.dir.join("lines/u2028.jsonl"), lines).unwrap();
    let mut w = open("lines");
    w.prompt("x");
    w.until("the text", |c| !c.transcript.items.is_empty());
    let TranscriptItem::Assistant { blocks, .. } = &w.room.chat.transcript.items[0] else {
        panic!("{:#?}", w.room.chat.transcript.items);
    };
    assert_eq!(blocks, &[AssistantBlock::Text(text.into())]);
}

fn archive(archived: bool) -> ChangeSession {
    ChangeSession {
        archived: Some(archived),
        title: None,
        trust: None,
    }
}

fn rename(title: &str) -> ChangeSession {
    serde_json::from_value(json!({ "title": title })).unwrap()
}

/// Waits for a list that satisfies `done`.
fn list_until(
    lists: &Receiver<ListUpdate>,
    what: &str,
    mut done: impl FnMut(&SessionList) -> bool,
) -> SessionList {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match lists.recv_timeout(left) {
            Ok(ListUpdate::List(list)) if done(&list) => return list,
            Ok(_) => {}
            Err(_) => panic!("timed out waiting: {what}"),
        }
    }
}

/// With the lists that the host really sends, for a user who looks at another
/// app. Lists are a second apart, so the turns take longer than that.
#[test]
fn work_is_done_only_if_nothing_cut_it_short() {
    let desk = Desk::new(&[("good", "tool-call 10"), ("bad", "error 15")]);
    let host = desk.host();
    let (tx, lists) = channel();
    let _list = ListClient::connect(host.clone(), move |u| drop(tx.send(u)));
    let good = desk.create(&host, "good");
    let bad = desk.create(&host, "bad");
    let mut notices = Notices::new(&desk.dir);
    let mut told = |session: &SessionInfo| {
        let mut said = None;
        list_until(&lists, "a notice", |list| {
            for notice in notices.look(list, false) {
                if let Notice::Show { session, text, .. } = notice {
                    assert!(said.replace((session, text)).is_none(), "only one");
                }
            }
            said.is_some()
        });
        let (about, text) = said.unwrap();
        assert_eq!(about, session.id.to_string());
        text
    };
    let begin = |session: &SessionInfo| {
        let mut w = Window::open(&desk.host(), session);
        w.until("loaded", |c| c.loaded);
        w.prompt("Go");
        w.until("work", |c| c.status == Status::Working);
        w
    };
    let (done, cut_short) = ("Pi is done.", "Pi stopped before it was done.");

    let w = begin(&good);
    assert_eq!(told(&good), done);
    drop(w);
    // Such as a key that the provider refuses.
    let w = begin(&bad);
    assert_eq!(told(&bad), cut_short);
    drop(w);
    let w = begin(&good);
    kill(&desk.pi_pid("good", desk.pis("good").len() - 1));
    assert_eq!(told(&good), cut_short);
    drop(w);
    let w = begin(&good);
    assert_eq!(told(&good), done);
    drop(w);
    let w = begin(&good);
    desk.kill_host();
    let _host = desk.host();
    assert_eq!(told(&good), cut_short);
    drop(w);
}

#[test]
fn the_sidebar_hears_of_every_change() {
    let desk = Desk::new(&[("app", "tool-call 3"), ("other", "chat 0")]);
    let host = desk.host();
    let (tx, lists) = channel();
    let _list = ListClient::connect(host.clone(), move |u| {
        let _ = tx.send(u);
    });
    let list = list_until(&lists, "a list", |_| true);
    assert!(list.sessions.is_empty() && list.folders.is_empty());

    let app = desk.create(&host, "app");
    let list = list_until(&lists, "the session", |l| l.sessions.len() == 1);
    assert_eq!(list.sessions[0].title, None);
    assert_eq!(
        list.folders[0].path,
        app.workspace.folder.to_string().parse().unwrap()
    );
    let mut w = Window::open(&host, &app);
    w.until("loaded", |c| c.loaded);
    w.prompt("list the files here\nand sort them");
    // The title comes a moment after the status.
    let list = list_until(&lists, "work", |l| {
        l.sessions[0].status == Status::Working && l.sessions[0].title.is_some()
    });
    assert_eq!(
        list.sessions[0].title.as_deref(),
        Some("list the files here")
    );
    list_until(&lists, "rest", |l| l.sessions[0].status == Status::Idle);

    // The latest prompt is first. Making a session counts too.
    let other = desk.create(&host, "other");
    let titles = |l: &SessionList| -> Vec<Option<String>> {
        l.sessions.iter().map(|s| s.title.clone()).collect()
    };
    let list = list_until(&lists, "two sessions", |l| l.sessions.len() == 2);
    assert_eq!(titles(&list), [None, Some("list the files here".into())]);

    if cfg!(windows) {
        // A folder cannot be renamed there while a program works in it.
        host.stop(&other.id).unwrap();
        list_until(&lists, "Pi has stopped", |l| {
            let other = l.sessions.iter().find(|s| s.id == other.id);
            other.unwrap().status == Status::Stopped
        });
    }
    std::fs::rename(desk.dir.join("other"), desk.dir.join("moved")).unwrap();
    list_until(&lists, "the folder is missing", |l| l.folders[1].missing);
    host.change(&app.id, &rename("Files")).unwrap();
    list_until(&lists, "the name", |l| {
        titles(l).contains(&Some("Files".into()))
    });
    // The client comes back after the host.
    desk.kill_host();
    list_until(&lists, "the list is true", |l| {
        l.sessions.iter().all(|s| s.status == Status::Stopped)
    });
    host.delete(&app.id).unwrap();
    list_until(&lists, "one is gone", |l| l.sessions.len() == 1);
}

#[test]
fn pi_learns_the_name_of_a_session() {
    let desk = Desk::new(&[("app", "chat 0")]);
    let host = desk.host();
    let app = desk.create(&host, "app");
    let mut w = Window::open(&host, &app);
    w.ask("Say hello");
    host.change(&app.id, &rename("  My greeting \n")).unwrap();
    // Fake Pi only says that it got the command.
    w.until("Pi is told", |c| {
        let mut items = c.transcript.items.iter();
        items.any(|i| is_notice(i, "set_session_name"))
    });
    host.stop(&app.id).unwrap();
    w.until("stopped", |c| c.status == Status::Stopped);
    w.ask("Say hello");
    assert!(!desk.pis("app")[1].contains("--name"), "it was told");

    // While Pi is stopped, its next start tells it, once.
    for (title, name) in [("Hello", "--name Hello"), ("", "--name Say hello")] {
        host.stop(&app.id).unwrap();
        w.until("stopped", |c| c.status == Status::Stopped);
        host.change(&app.id, &rename(title)).unwrap();
        w.ask("Say hello");
        let last = desk.pis("app").pop().unwrap();
        assert!(
            last.ends_with(name) || last.contains(&format!("{name} ")),
            "{last}"
        );
    }
    assert_eq!(
        host.sessions().unwrap()[0].title.as_deref(),
        Some("Say hello")
    );
    host.stop(&app.id).unwrap();
    w.until("stopped", |c| c.status == Status::Stopped);
    w.ask("Say hello");
    assert!(!desk.pis("app").pop().unwrap().contains("--name"));
}

#[test]
fn an_archived_session_rests() {
    let desk = Desk::new(&[("app", "chat 8")]);
    let host = desk.host();
    let app = desk.create(&host, "app");
    let mut w = Window::open(&host, &app);
    w.until("loaded", |c| c.loaded);
    w.prompt("Say hello");
    w.until("runs", |c| c.transcript.running);
    assert!(host.change(&app.id, &archive(true)).unwrap().archived);
    w.until("stopped", |c| c.status == Status::Stopped);
    // It can be read, but not used.
    let mut late = Window::open(&host, &app);
    late.until("loaded", |c| c.loaded);
    assert_eq!(late.prompts(), 1);
    late.prompt("Say hello");
    late.until("refused", |c| !c.is_working());
    assert!(late.has(|i| is_notice(i, "archived")));
    assert_eq!(desk.pis("app").len(), 1);

    assert!(!host.change(&app.id, &archive(false)).unwrap().archived);
    late.ask("Say hello");
    assert_eq!(late.prompts(), 2);
}

/// Nobody is there for a question, for as long as these tests say.
#[test]
fn a_question_is_declined_when_nobody_comes() {
    let mut desk = Desk::new(&[("app", "dialog-cancel 0")]);
    let options = [
        "--unattended-timeout-ms",
        "3000",
        "--idle-timeout-ms",
        "300",
    ];
    desk.starter.serve_args.extend(options.map(String::from));
    let host = desk.host();
    let app = desk.create(&host, "app");
    let info = || host.sessions().unwrap()[0].clone();
    let (tx, lists) = channel();
    let list = ListClient::connect(host.clone(), move |u| drop(tx.send(u)));
    list_until(&lists, "the list", |_| true);

    let mut w = Window::open(&host, &app);
    w.until("loaded", |c| c.loaded);
    w.prompt("Clean the build");
    w.until("the question", |c| !c.questions.is_empty());
    let dialog = w.room.chat.questions[0].dialog.id.clone();
    // The window goes, but the sidebar still shows the question.
    drop(w);
    std::thread::sleep(Duration::from_secs(4));
    let mut w = Window::open(&host, &app);
    w.until("loaded", |c| c.loaded);
    assert_eq!(w.room.chat.questions[0].dialog.id, dialog);

    // Now the sidebar goes too. The host looks every five seconds.
    drop(list);
    std::thread::sleep(Duration::from_secs(6));
    drop(w);
    // A client starts the time again.
    std::thread::sleep(Duration::from_millis(1800));
    let mut w = Window::open(&host, &app);
    w.until("loaded", |c| c.loaded);
    drop(w);
    std::thread::sleep(Duration::from_millis(1800));
    assert_eq!(info().status, Status::Working, "it still waits");
    // The turn ends, and the question does not keep Pi running.
    wait_until("Pi has stopped", || info().status == Status::Stopped);
    assert!(info().needs_input, "the user has not seen it");
    desk.kill_host();
    let host = desk.host();
    let info = || host.sessions().unwrap()[0].clone();
    assert!(info().needs_input, "not after a restart either");

    let mut w = Window::open(&host, &app);
    w.until("loaded", |c| c.loaded);
    assert!(w.room.chat.questions.is_empty());
    let why = "No answer for 30 minutes, so this was declined";
    assert!(w.has(|i| matches!(i, TranscriptItem::Question { outcome: Some(o), .. } if o == why)));
    wait_until("it was seen", || !info().needs_input);
}

#[test]
fn a_question_waits_its_full_time_however_long_nobody_was_there() {
    // Pi asks about four seconds after the prompt.
    let mut desk = Desk::new(&[("app", "dialog-cancel 10")]);
    let options = ["--unattended-timeout-ms", "2500"];
    desk.starter.serve_args.extend(options.map(String::from));
    let host = desk.host();
    let app = desk.create(&host, "app");
    let mut w = Window::open(&host, &app);
    w.until("loaded", |c| c.loaded);
    w.prompt("Clean the build");
    w.until("the host has it", |c| c.unconfirmed().next().is_none());
    drop(w);
    let left = Instant::now();
    wait_until("Pi asks", || host.sessions().unwrap()[0].needs_input);
    assert!(
        left.elapsed() > Duration::from_millis(2500),
        "asked too soon"
    );
    std::thread::sleep(Duration::from_millis(500));
    let mut w = Window::open(&host, &app);
    w.until("loaded", |c| c.loaded);
    assert_eq!(w.room.chat.questions.len(), 1, "it is still open");
}

/// A prompt waits for Pi to exit, to go to the next one. A stop also ends that.
#[test]
fn a_stop_is_also_for_prompts_that_wait() {
    // Pi takes a second to exit.
    let desk = Desk::new(&[("app", "chat 0 1000")]);
    let host = desk.host();
    let app = desk.create(&host, "app");
    let mut w = Window::open(&host, &app);
    type Act = fn(&Host, &SessionInfo);
    let stops: [Act; 3] = [
        |host, app| drop(host.stop(&app.id).unwrap()),
        |host, app| drop(host.change(&app.id, &archive(true)).unwrap()),
        |host, app| host.remove_folder(&app.workspace.folder).unwrap(),
    ];
    for (i, stop) in stops.iter().enumerate() {
        w.ask("Say hello");
        host.stop(&app.id).unwrap();
        w.prompt("Say hello");
        std::thread::sleep(Duration::from_millis(200));
        stop(&host, &app);
        w.until("the prompt is refused", |c| !c.is_working());
        w.until("stopped", |c| c.status == Status::Stopped);
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!((desk.pis("app").len(), w.prompts()), (i + 1, i + 1));
        assert_eq!(host.sessions().unwrap()[0].status, Status::Stopped);
        host.change(&app.id, &archive(false)).unwrap();
    }
    // What comes after a stop starts Pi, as before.
    w.ask("Say hello");
}

// Windows lets nobody move a folder while a program works in it.
#[cfg(unix)]
#[test]
fn a_turn_can_be_stopped_when_the_folder_is_gone() {
    let desk = Desk::new(&[("app", "abort 1")]);
    let host = desk.host();
    let mut w = Window::open(&host, &desk.create(&host, "app"));
    w.until("loaded", |c| c.loaded);
    w.prompt("Write a long essay");
    w.until("Pi writes", |c| c.transcript.items.len() > 1);
    std::fs::rename(desk.dir.join("app"), desk.dir.join("moved")).unwrap();
    w.room.client.send(json!({"type": "abort"}));
    w.until("Pi has stopped", |c| !c.is_working());
    assert!(w.has(|i| is_notice(i, "Stopped.")));
    assert!(!w.has(|i| is_notice(i, "is not there any more")));
}

/// Lists of the first version had no titles.
#[test]
fn sessions_from_before_titles_get_theirs() {
    let desk = Desk::new(&[("app", "chat 0"), ("new", "chat 0")]);
    let host = desk.host();
    let app = desk.create(&host, "app");
    Window::open(&host, &app).ask("Say hello\nand goodbye");
    desk.create(&host, "new");
    desk.kill_host();
    let db = rusqlite::Connection::open(desk.starter.home.join("host.db")).unwrap();
    for column in [
        "archived",
        "user_name",
        "pi_name",
        "first_prompt",
        "untold_name",
        "told_name",
        "provider",
        "start_commit",
        "start_changes",
        "forked_from",
        "forked_epoch",
        "forked_seq",
    ] {
        let sql = format!("ALTER TABLE sessions DROP COLUMN {column}");
        db.execute_batch(&sql).unwrap();
    }
    db.execute_batch("DELETE FROM folders; PRAGMA user_version = 1")
        .unwrap();
    drop(db);

    let host = desk.host();
    let sessions = host.sessions().unwrap();
    let title = |id: &str| {
        sessions
            .iter()
            .find(|s| *s.id == *id)
            .unwrap()
            .title
            .clone()
    };
    // Fake Pi says what was recorded, whatever it is asked.
    assert_eq!(title(&app.id).as_deref(), Some("Say hello"));
    assert_eq!(sessions.iter().filter(|s| s.title.is_none()).count(), 1);
}

#[test]
fn folders_in_the_sidebar() {
    let desk = Desk::new(&[("app", "chat 0"), ("empty", "chat 0")]);
    let settings = desk.dir.join("app").join(".pi").join("settings.json");
    std::fs::create_dir(desk.dir.join("app/.pi")).unwrap();
    std::fs::write(&settings, "{}").unwrap();
    let host = desk.host();
    let path = |name: &str| desk.dir.join(name).display().to_string();
    let listed = || -> Vec<(String, Option<bool>)> {
        let folders = host.list().unwrap().folders;
        folders
            .iter()
            .map(|f| (f.path.to_string(), f.trust))
            .collect()
    };
    // Also under another name for the same folder.
    host.add_folder(&path("empty")).unwrap();
    host.add_folder(&path("app/../empty")).unwrap();
    assert_eq!(listed(), [(path("empty"), None)]);
    assert!(host.add_folder(&path("nowhere")).is_err());
    let unlisted = host.trust_folder(&path("app"), true).unwrap_err();
    assert!(matches!(unlisted, ApiFailure::Refused(p) if p.code == "notFound"));

    let app = host.create(&desk.request("app", "a", Some(false))).unwrap();
    let mut w = Window::open(&host, &app);
    w.ask("Say hello");
    // The next Pi gets the new answer.
    assert_eq!(
        host.trust_folder(&path("app"), true).unwrap().trust,
        Some(true)
    );
    w.until("stopped", |c| c.status == Status::Stopped);
    w.ask("Say hello");
    let pis = desk.pis("app");
    assert!(
        pis[0].contains("--no-approve") && pis[1].contains(" --approve"),
        "{pis:?}"
    );

    host.remove_folder(&path("app")).unwrap();
    assert_eq!(listed(), [(path("empty"), None)]);
    assert!(settings.exists(), "its files stay");
    w.until("stopped", |c| c.status == Status::Stopped);
    assert!(host.sessions().unwrap()[0].archived);
    // Coming back, it is a folder that nobody has answered for.
    let ApiFailure::Refused(asks) = host.change(&app.id, &archive(false)).unwrap_err() else {
        panic!()
    };
    assert_eq!(asks.code, "trustNeeded");
    assert_eq!(asks.resources, [settings.display().to_string()]);
    let restore = ChangeSession {
        trust: Some(true),
        ..archive(false)
    };
    assert!(!host.change(&app.id, &restore).unwrap().archived);
    assert_eq!(listed(), [(path("app"), Some(true)), (path("empty"), None)]);
}

/// A new trust answer does not interrupt anything, but holds right after.
#[test]
fn a_busy_pi_goes_once_it_is_done_with_the_old_trust_answer() {
    let desk = Desk::new(&[("app", "dialog 0")]);
    let host = desk.host();
    let app = desk.create(&host, "app");
    let mut w = Window::open(&host, &app);
    w.until("loaded", |c| c.loaded);
    w.prompt("Clean the build");
    w.until("the question", |c| !c.questions.is_empty());
    host.trust_folder(&app.workspace.folder, false).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(w.room.chat.questions.len(), 1);
    w.confirm(true);
    w.until("done", |c| c.status == Status::Idle);
    // Nobody has to send anything for that.
    w.until("stopped", |c| c.status == Status::Stopped);
    assert_eq!(desk.pis("app").len(), 1);
    w.prompt("Clean the build");
    w.until("the question", |c| !c.questions.is_empty());
    let pis = desk.pis("app");
    assert!(pis.len() == 2 && pis[1].contains("--no-approve"), "{pis:?}");
}

/// A prompt can be there the moment that Pi is done.
#[test]
fn the_next_prompt_never_goes_to_a_pi_with_the_old_trust_answer() {
    let desk = Desk::new(&[("app", "dialog 0")]);
    let host = desk.host();
    let app = desk.create(&host, "app");
    let mut w = Window::open(&host, &app);
    w.until("loaded", |c| c.loaded);
    for round in 1..=5 {
        w.prompt("Clean the build");
        w.until("the question", |c| !c.questions.is_empty());
        let pis = desk.pis("app");
        assert_eq!(pis.len(), round, "{pis:?}");
        host.trust_folder(&app.workspace.folder, round % 2 == 0)
            .unwrap();
        w.confirm(true);
        w.until("done", |c| c.questions.is_empty() && !c.is_working());
    }
}

#[test]
fn an_answer_is_kept_but_never_typed_text() {
    let desk = Desk::new(&[("app", "ask.jsonl 0")]);
    let ask = |id: &str, method: &str| {
        json!({"type": "extension_ui_request", "id": id, "method": method,
            "title": method, "options": ["red", "blue"]})
    };
    let answer = |id: &str, key: &str, value: serde_json::Value| json!({"type": "extension_ui_response", "id": id, key: value});
    let mut records = vec![
        json!({"recording": 1, "scenario": "ask", "pi": "1.10.0", "description": ""}),
        json!({"t": 0, "in": {"id": "r-1", "type": "get_session_stats"}}),
        json!({"t": 0, "out": {"id": "r-1", "type": "response", "command": "get_session_stats", "success": true}}),
    ];
    let secret = "hunter2-typed-secret";
    let asked = [
        ("confirm", "confirmed", json!(false), Reply::No, "No"),
        (
            "select",
            "value",
            json!("blue"),
            Reply::Value("blue".into()),
            "blue",
        ),
        (
            "input",
            "value",
            json!(secret),
            Reply::Value(secret.into()),
            "Answered",
        ),
        (
            "editor",
            "value",
            json!(secret),
            Reply::Value(secret.into()),
            "Answered",
        ),
        (
            "input",
            "cancelled",
            json!(true),
            Reply::Cancel,
            "Cancelled",
        ),
    ];
    for (i, (method, key, value, ..)) in asked.iter().enumerate() {
        let id = format!("q-{i}");
        records.push(json!({"t": 0, "out": ask(&id, method)}));
        records.push(json!({"t": 0, "in": answer(&id, key, value.clone())}));
    }
    let lines: String = records.iter().map(|r| format!("{r}\n")).collect();
    std::fs::write(desk.dir.join("app/ask.jsonl"), lines).unwrap();

    let host = desk.host();
    let app = desk.create(&host, "app");
    let mut w = Window::open(&host, &app);
    w.until("loaded", |c| c.loaded);
    w.room.client.send(json!({"type": "get_session_stats"}));
    for (.., reply, _) in &asked {
        w.until("a question", |c| !c.questions.is_empty());
        let id = w.room.chat.questions[0].dialog.id.clone();
        w.room.client.answer(w.room.chat.reply(&id, reply).unwrap());
        w.until("it is answered", |c| {
            c.questions.iter().all(|q| q.dialog.id != id)
        });
    }
    // What a window sees that opens later.
    let mut late = Window::open(&host, &app);
    late.until("loaded", |c| c.loaded);
    let outcomes = late
        .room
        .chat
        .transcript
        .items
        .iter()
        .filter_map(|i| match i {
            TranscriptItem::Question { outcome, .. } => outcome.as_deref(),
            _ => None,
        });
    let expected: Vec<&str> = asked.iter().map(|a| a.4).collect();
    assert_eq!(outcomes.collect::<Vec<_>>(), expected);

    // Nor is it anywhere else in pi-host's folder.
    fn is_socket(path: &Path) -> bool {
        pi_platform::files::is_socket(&path.symlink_metadata().unwrap())
    }
    fn files(dir: &Path, found: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files(&path, found);
            } else if path.is_file() && !is_socket(&path) {
                found.push(path);
            }
        }
    }
    let mut found = Vec::new();
    files(&desk.starter.home, &mut found);
    assert!(found.iter().any(|f| f.ends_with("journal.db")));
    for file in found {
        // Windows lets nobody read these: the locks are empty, and the other
        // one holds the numbers of pages.
        let kind = file.extension().and_then(|e| e.to_str());
        if cfg!(windows) && matches!(kind, Some("lock" | "db-shm")) {
            continue;
        }
        let bytes = std::fs::read(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
        let hit = bytes.windows(secret.len()).any(|w| w == secret.as_bytes());
        assert!(!hit, "{} has the typed text", file.display());
    }
}

#[test]
fn files_are_found_in_the_sessions_own_folder() {
    let desk = Desk::new(&[("app", "chat 0"), ("other", "chat 0")]);
    let host = desk.host();
    let app = desk.create(&host, "app");
    let other = desk.create(&host, "other");
    std::fs::write(desk.dir.join("app/my notes.md"), "").unwrap();
    std::fs::write(desk.dir.join("other/nothing.md"), "").unwrap();
    let find = |id: &str, text: &str| host.find_files(id, text).unwrap().files;
    assert_eq!(find(&app.id, "NOTE"), ["my notes.md"]);
    assert!(find(&other.id, "note").is_empty());
    // No text gets out of the folder.
    assert!(find(&app.id, "../other/nothing").is_empty());
    assert!(host.find_files("no-such-session", "").is_err());
}

#[test]
fn a_session_tells_what_changed_since_it_started() {
    let desk = Desk::new(&[("app", "chat 0"), ("plain", "chat 0")]);
    let app = desk.dir.join("app");
    let git = |args: &[&str]| {
        let who = ["-c", "user.name=Test", "-c", "user.email=test@example.com"];
        let mut cmd = Command::new("git");
        let done = cmd.args(who).args(args).current_dir(&app).output().unwrap();
        assert!(done.status.success(), "{done:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["add", "."]);
    git(&["commit", "-qm", "first"]);
    let host = desk.host();
    let clean = desk.create(&host, "app");
    let seen = |id: &str| {
        let changes = host.changes(id).unwrap();
        let paths: Vec<String> = changes.files.iter().map(|f| f.path.clone()).collect();
        (changes.since, changes.had_changes, paths)
    };
    let start = ChangesSince::Start;
    let (yes, no) = (Some(true), Some(false));
    assert_eq!(seen(&clean.id), (start, no, vec![]));

    std::fs::write(app.join("mine"), "").unwrap();
    let dirty = host.create(&desk.request("app", "second", None)).unwrap();
    assert_eq!(seen(&dirty.id), (start, yes, vec!["mine".into()]));
    assert_eq!(seen(&clean.id), (start, no, vec!["mine".into()]));

    // Also what was committed, and after the host was started again.
    git(&["add", "."]);
    git(&["commit", "-qm", "second"]);
    desk.wait_until_idle(&host);
    desk.kill_host();
    assert_eq!(seen(&clean.id), (start, no, vec!["mine".into()]));

    // The branch goes back to before the session.
    let late = host.create(&desk.request("app", "third", None)).unwrap();
    git(&["reset", "-q", "--hard", "HEAD~"]);
    std::fs::write(app.join("later"), "").unwrap();
    let gone = (ChangesSince::StartGone, None, vec!["later".into()]);
    assert_eq!(seen(&late.id), gone);

    let plain = desk.create(&host, "plain");
    assert_eq!(seen(&plain.id), (ChangesSince::NoGit, None, vec![]));
    assert!(!desk.dir.join("plain/.git").exists());
    assert!(host.changes("no-such-session").is_err());
}
