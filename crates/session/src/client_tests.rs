//! `SessionClient` against a host that follows a script, for what a real
//! host does only in rare moments.

use pi_platform::socket::UnixListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, channel};

use pi_session_wire as wire;
use serde_json::{Value, json};

use super::*;
use crate::{Chat, Todo};

const PATIENCE: Duration = Duration::from_secs(10);

/// The host's end of one connection.
struct Line {
    receiver: wire::Receiver,
    sender: Sender,
}

impl Line {
    fn read(&mut self) -> Value {
        serde_json::from_str(&self.receiver.receive().unwrap().unwrap()).unwrap()
    }

    fn send(&mut self, messages: &[Value]) {
        for message in messages {
            self.sender.send([&*message.to_string()]).unwrap();
        }
    }

    /// Says welcome. Returns the number that the client resumes from.
    fn welcome(&mut self) -> u64 {
        assert!(self.read()["hello"].is_object());
        self.send(&[
            json!({"welcome": {"protocol": 1, "host": "script", "journal": "j-1",
            "epoch": 1, "seq": 2, "status": "idle", "openDialogs": []}}),
        ]);
        self.read()["resumeFrom"]["seq"].as_u64().unwrap()
    }
}

/// A client whose host does one of `script` with each connection, and then
/// closes it, except for the last.
struct Play {
    client: SessionClient,
    updates: Receiver<Update>,
    socket: PathBuf,
}

type Step = Box<dyn FnOnce(&mut Line) + Send>;

fn play(script: Vec<Step>) -> Play {
    static N: AtomicU32 = AtomicU32::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let socket = std::env::temp_dir().join(format!("pi-script-{}-{n}", std::process::id()));
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket).unwrap();
    thread::spawn(move || {
        let mut last = None;
        for step in script {
            drop(last.take());
            let (stream, _) = listener.accept().unwrap();
            let request = wire::read_request(&stream).unwrap().unwrap();
            let (receiver, sender) = request.accept(stream).unwrap();
            let mut line = Line { receiver, sender };
            step(&mut line);
            last = Some(line);
        }
        // Holds the last connection until the tests are over.
        thread::park();
    });
    let (tx, updates) = channel();
    let client = SessionClient::connect(Host::at(&socket), "s", "test", move |u| {
        let _ = tx.send(u);
    });
    Play {
        client,
        updates,
        socket,
    }
}

impl Drop for Play {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket);
    }
}

fn name(update: &Update) -> &'static str {
    match update {
        Update::Connected(_) => "connected",
        Update::Reset => "reset",
        Update::Message(_) => "message",
        Update::CaughtUp => "caught up",
        Update::Accepted { .. } => "accepted",
        Update::Refused { .. } => "refused",
        Update::Error(_) => "error",
        Update::Lost(_) => "lost",
        Update::Gone(_) => "gone",
    }
}

impl Play {
    /// Waits for the updates with these names, in this order.
    fn expect(&self, names: &[&str]) -> Vec<Update> {
        let mut seen = Vec::new();
        for expected in names {
            let update = self.updates.recv_timeout(PATIENCE);
            let update = update.unwrap_or_else(|_| panic!("no {expected:?} after {seen:?}"));
            assert_eq!(name(&update), *expected, "{update:?} after {seen:?}");
            seen.push(update);
        }
        seen
    }
}

fn replay_from(seq: u64) -> Value {
    json!({"replay": {"from": seq, "reset": false}})
}

fn status(epoch: u64, seq: u64, status: &str) -> Value {
    json!({"epoch": epoch, "seq": seq, "status": status})
}

fn caught_up() -> Value {
    json!({"caughtUp": {"epoch": 1, "seq": 2}})
}

#[test]
fn each_message_comes_once_and_a_shorter_journal_starts_over() {
    let dialog = json!({"epoch": 1, "seq": 2,
        "dialog": {"id": "d-1", "method": "confirm", "title": "Go on?"}});
    let whole = [
        replay_from(1),
        status(1, 1, "idle"),
        dialog.clone(),
        caught_up(),
    ];
    let again = whole.clone();
    let play = play(vec![
        Box::new(move |line| {
            assert_eq!(line.welcome(), 0);
            line.send(&whole);
        }),
        // A host sends an open question again, with its old number.
        Box::new(move |line| {
            assert_eq!(line.welcome(), 2);
            line.send(&[replay_from(3), dialog, caught_up()]);
        }),
        // The host has lost what the client saw, as after a restored backup.
        Box::new(|line| {
            assert_eq!(line.welcome(), 2);
            line.send(&[replay_from(2), caught_up()]);
        }),
        Box::new(move |line| {
            assert_eq!(line.welcome(), 0);
            line.send(&again);
        }),
    ]);
    play.expect(&["connected", "message", "message", "caught up", "lost"]);
    play.expect(&["connected", "caught up", "lost"]);
    play.expect(&["connected", "reset"]);
    play.expect(&["connected", "message", "message", "caught up"]);
}

#[test]
fn a_replay_from_the_start_replaces_everything() {
    let whole = |reset: bool| {
        [
            json!({"replay": {"from": 1, "reset": reset}}),
            status(1, 1, "starting"),
            status(1, 2, "idle"),
            caught_up(),
        ]
    };
    let play = play(vec![
        Box::new(move |line| {
            line.welcome();
            line.send(&whole(false));
        }),
        Box::new(move |line| {
            assert_eq!(line.welcome(), 2);
            line.send(&whole(true));
        }),
        Box::new(|line| {
            assert_eq!(line.welcome(), 2);
        }),
    ]);
    play.expect(&["connected", "message", "message", "caught up", "lost"]);
    play.expect(&["connected", "reset", "message", "message", "caught up"]);
    play.expect(&["lost", "connected"]);
}

#[test]
fn a_command_without_an_ack_is_sent_again() {
    let (tx, commands) = channel();
    let first = tx.clone();
    let play = play(vec![
        Box::new(move |line| {
            line.welcome();
            line.send(&[replay_from(1), caught_up()]);
            first.send(line.read()).unwrap();
        }),
        Box::new(move |line| {
            line.welcome();
            line.send(&[replay_from(1), caught_up()]);
            let command = line.read();
            let ack = json!({"key": command["key"], "id": "h-1", "epoch": 1, "seq": 2});
            line.send(&[json!({ "ack": ack })]);
            tx.send(command).unwrap();
            tx.send(line.read()).unwrap();
        }),
    ]);
    play.expect(&["connected", "caught up"]);
    let key = play.client.send(json!({"type": "abort"}));
    let updates = play.expect(&["lost", "connected", "caught up", "accepted"]);
    let Some(Update::Accepted {
        key: accepted,
        after: Some((1, 2)),
        ..
    }) = updates.last()
    else {
        panic!("{updates:?}");
    };
    assert_eq!(*accepted, key);
    let next = || commands.recv_timeout(PATIENCE).unwrap();
    let sent = next();
    assert_eq!((&sent["key"], next()), (&json!(key), sent.clone()));
    // Not again once it has its ack: what comes next is the next command.
    let second = play.client.send(json!({"type": "get_state"}));
    assert_eq!(next()["key"], second);
}

/// By then the host has forgotten the key, so the command might run twice.
#[test]
fn an_old_command_is_not_sent_again() {
    let (close, closes) = channel();
    let (tx, commands) = channel();
    let first = tx.clone();
    let play = play(vec![
        Box::new(move |line| {
            line.welcome();
            line.send(&[replay_from(1), caught_up()]);
            first.send(line.read()).unwrap();
            closes.recv().unwrap();
        }),
        Box::new(move |line| {
            line.welcome();
            line.send(&[replay_from(1), caught_up()]);
            tx.send(line.read()).unwrap();
        }),
    ]);
    play.expect(&["connected", "caught up"]);
    let old = play.client.send(json!({"type": "abort"}));
    commands.recv_timeout(PATIENCE).unwrap();
    // As if the connection had been away for a while.
    let long_ago = SystemTime::now() - proto::COMMAND_KEY_TTL;
    play.client.0.lock().outbox[0].first_sent = Some(long_ago);
    close.send(()).unwrap();
    let updates = play.expect(&["lost", "connected", "refused", "caught up"]);
    assert!(matches!(&updates[2], Update::Refused { key, .. } if *key == old));
    let new = play.client.send(json!({"type": "get_state"}));
    assert_eq!(commands.recv_timeout(PATIENCE).unwrap()["key"], new);
}

/// The host stored the ack and died before Pi had read the prompt.
#[test]
fn a_prompt_that_died_with_the_host_comes_back() {
    let play = play(vec![
        Box::new(|line| {
            line.welcome();
            line.send(&[
                replay_from(1),
                status(1, 1, "starting"),
                status(1, 2, "idle"),
                caught_up(),
            ]);
            line.read();
        }),
        Box::new(|line| {
            assert_eq!(line.welcome(), 2);
            let end = json!({"caughtUp": {"epoch": 5, "seq": 3}});
            line.send(&[replay_from(3), status(5, 3, "stopped"), end]);
            let key = line.read()["key"].take();
            line.send(&[json!({"ack": {"key": key, "id": "h-1", "epoch": 1, "seq": 2}})]);
        }),
    ]);
    let mut chat = Chat::new();
    for update in play.expect(&["connected", "message", "message", "caught up"]) {
        chat.apply(update);
    }
    let prompt = json!({"type": "prompt", "message": "hi"});
    chat.prompt_sent(play.client.send(prompt), "hi".into());
    let updates = play.expect(&["lost", "connected", "message", "caught up", "accepted"]);
    let back: Vec<_> = updates.into_iter().map(|u| chat.apply(u)).collect();
    let hi = Todo::GiveBack("hi".into());
    assert_eq!(back, [vec![], vec![], vec![], vec![], vec![hi]]);
    assert!(!chat.is_working());
}

/// The host knows a command by the client's name and the key.
#[test]
fn clients_with_one_name_have_different_keys() {
    let nowhere = Host::at(std::path::Path::new("/nonexistent/pi-host.sock"));
    let keys: std::collections::HashSet<String> = (0..20)
        .map(|_| {
            let client = SessionClient::connect(nowhere.clone(), "s", "test", |_| {});
            client.send(json!({"type": "abort"}))
        })
        .collect();
    assert_eq!(keys.len(), 20);
}
