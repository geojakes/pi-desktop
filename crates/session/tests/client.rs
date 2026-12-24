//! `SessionClient` against a host that follows a script, for what a real
//! host does only in rare moments.

#![cfg(unix)]

use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::mpsc::{Sender, channel};
use std::time::Duration;

use pi_session::{Host, SessionClient, Update};
use pi_session_wire as wire;
use serde_json::{Value, json};

/// Accepts one connection for each of `answers`: what to send once the
/// client resumes. Each connection is closed after that, except the last.
/// What the clients resumed from goes to `resumed`.
fn scripted_host(answers: Vec<Vec<Value>>, resumed: Sender<Value>) -> PathBuf {
    let socket = std::env::temp_dir().join(format!("pi-script-{}", std::process::id()));
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket).unwrap();
    std::thread::spawn(move || {
        let mut last = None;
        for answer in answers {
            drop(last.take());
            let (stream, _) = listener.accept().unwrap();
            let request = wire::read_request(&stream).unwrap().unwrap();
            let (mut receiver, mut sender) = request.accept(stream).unwrap();
            let mut read = || -> Value {
                serde_json::from_str(&receiver.receive().unwrap().unwrap()).unwrap()
            };
            assert!(read()["hello"].is_object());
            let welcome = json!({"welcome": {"protocol": 1, "host": "script", "journal": "j-1",
                "epoch": 1, "seq": 2, "status": "idle", "openDialogs": ["d-1"]}});
            sender.send([&*welcome.to_string()]).unwrap();
            resumed.send(read()["resumeFrom"].take()).unwrap();
            for message in answer {
                sender.send([&*message.to_string()]).unwrap();
            }
            last = Some((receiver, sender));
        }
        // Holds the last connection until the test is over.
        std::thread::park();
    });
    socket
}

fn replay_from(seq: u64) -> Value {
    json!({"replay": {"from": seq, "reset": false}})
}

#[test]
fn each_message_comes_once_and_a_shorter_journal_starts_over() {
    let status = json!({"epoch": 1, "seq": 1, "status": "idle"});
    let dialog = json!({"epoch": 1, "seq": 2,
        "dialog": {"id": "d-1", "method": "confirm", "title": "Go on?"}});
    let end = json!({"caughtUp": {"epoch": 1, "seq": 2}});
    let whole = vec![replay_from(1), status, dialog.clone(), end.clone()];
    let answers = vec![
        whole.clone(),
        // A host sends an open question again, with its old number.
        vec![replay_from(3), dialog, end.clone()],
        // The host has lost what the client saw, as after a restored backup.
        vec![replay_from(2), end],
        whole,
    ];
    let (resumed, asked) = channel();
    let (tx, updates) = channel();
    let socket = scripted_host(answers, resumed);
    let _client = SessionClient::connect(Host::at(&socket), "s", "test", move |u| {
        let _ = tx.send(u);
    });

    let expected = [
        ["connected", "message", "message", "caught up", "lost"].as_slice(),
        &["connected", "caught up", "lost"],
        &["connected", "reset"],
        &["connected", "message", "message", "caught up"],
    ]
    .concat();
    let seen = expected.iter().map_while(|_| {
        let update = updates.recv_timeout(Duration::from_secs(5)).ok()?;
        Some(match update {
            Update::Connected(_) => "connected",
            Update::Reset => "reset",
            Update::Message(_) => "message",
            Update::CaughtUp => "caught up",
            Update::Lost(_) => "lost",
            other => panic!("{other:?}"),
        })
    });
    assert_eq!(seen.collect::<Vec<_>>(), expected);
    let _ = std::fs::remove_file(socket);
    let asked = asked.try_iter().map(|r| r["seq"].as_u64().unwrap());
    assert_eq!(asked.collect::<Vec<_>>(), [0, 2, 2, 0]);
}
