//! This version of the app together with the pi-host of the release before.
//! That one stays for as long as a session works, so the two must get along.
//!
//! `scripts/test-previous-host.sh` builds the old one and runs this.

#![cfg(unix)]

#[path = "common/desk.rs"]
mod desk;

use desk::{Desk, PATIENCE, Talk, wait_until};
use host_conformance::write_program;
use pi_session::{Host, ListClient, ListUpdate, When};
use pi_session_protocol::{ForkSession, Status};

#[test]
#[ignore = "needs the pi-host of the release before"]
fn the_host_of_the_release_before_carries_on_and_is_then_replaced() {
    let previous = std::env::var("PREVIOUS_PI_HOST").expect("PREVIOUS_PI_HOST is its path");
    let desk = Desk::new();
    let mut old = desk.starter.clone();
    old.pi_host = desk.dir.join("old-pi-host");
    let script = std::fs::read_to_string(&desk.starter.pi_host).unwrap();
    let script = script.replace(env!("CARGO_BIN_EXE_pi-host"), &previous);
    write_program(&old.pi_host, script);
    let pid = || std::fs::read_to_string(desk.starter.home.join("host.lock")).unwrap();

    // The user updates the app in the middle of a turn.
    let host = Host::start(old).unwrap();
    let mut talk = Talk::new(&desk, &host);
    talk.says("before the update", "Nothing to do.");
    let wait =
        r#"use bash {"command": "touch began; until [ -e go ]; do sleep 0.1; done; echo went"}"#;
    talk.room.send(wait.into(), When::Soon);
    wait_until("Pi works", || desk.dir.join("project/began").exists());
    let session = talk.room.id.clone();
    drop(talk);
    let old_pid = pid();

    let host = Host::start(desk.starter.clone()).unwrap();
    assert_eq!(pid(), old_pid, "a session works");
    assert!(host.is_outdated());
    let (tx, lists) = std::sync::mpsc::channel();
    let _list = ListClient::connect(host.clone(), move |update| {
        let _ = tx.send(update);
    });
    let listed = loop {
        if let ListUpdate::List(list) = lists.recv_timeout(PATIENCE).unwrap() {
            break list;
        }
    };
    assert_eq!(listed.sessions[0].status, Status::Working);
    assert!(host.info().is_ok() && host.pi(false).unwrap().ok);
    // What the old host cannot do is refused, in words.
    let key = "k-fork".parse().unwrap();
    let fork = host.fork(&session, &ForkSession { key, before: None });
    let changes = host.changes(&session);
    for refused in [fork.map(|_| ()), changes.map(|_| ())] {
        if let Err(why) = refused {
            assert!(!why.to_string().is_empty());
        }
    }

    let mut talk = Talk::open(&host, &session);
    let shows =
        |talk: &Talk, text: &str| format!("{:?}", talk.room.chat.transcript.items).contains(text);
    assert!(shows(&talk, "before the update"));
    talk.room.send("in between".into(), When::Soon);
    std::fs::write(desk.dir.join("project/go"), "").unwrap();
    talk.until("Pi has read it", |r| {
        format!("{:?}", r.chat.transcript.items).contains("in between")
    });
    talk.until("Pi rests", |r| !r.chat.is_working());
    drop(talk);

    // Now it can go. Nothing is lost.
    wait_until("the new host is there", || {
        host.update().unwrap();
        !host.is_outdated()
    });
    assert_ne!(pid(), old_pid);
    let host = desk.host();
    let mut talk = Talk::open(&host, &session);
    assert!(shows(&talk, "before the update") && shows(&talk, "in between"));
    talk.says("recite", "in between, recite.");
    assert!(shows(&talk, "You said: before the update, use bash"));
    let key = "k-fork".parse().unwrap();
    assert!(
        host.fork(&session, &ForkSession { key, before: None })
            .is_ok()
    );
}
