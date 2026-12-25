//! Forks of a conversation, with the real Pi.

#![cfg(unix)]

#[path = "common/desk.rs"]
mod desk;

use std::path::PathBuf;

use desk::{Desk, Talk, wait_until};
use pi_session::{ApiFailure, Host, TranscriptItem, When};
use pi_session_protocol::{ForkSession, Position, SessionInfo, Status};
use serde_json::json;

/// What the user has said, as the window shows it.
fn said(talk: &Talk) -> Vec<String> {
    let items = talk.room.chat.transcript.items.iter();
    let said = items.filter_map(|item| match item {
        TranscriptItem::User(message) => Some(message.text.clone()),
        _ => None,
    });
    said.collect()
}

fn point(talk: &Talk, text: &str) -> Position {
    let items = &talk.room.chat.transcript.items;
    let is_it = |i: &TranscriptItem| matches!(i, TranscriptItem::User(m) if m.text == text);
    let (epoch, seq) = talk
        .room
        .chat
        .fork_point(items.iter().position(is_it).unwrap())
        .unwrap();
    Position { epoch, seq }
}

fn fork(
    host: &Host,
    session: &str,
    key: &str,
    before: Option<Position>,
) -> Result<SessionInfo, ApiFailure> {
    let key = key.parse().unwrap();
    host.fork(session, &ForkSession { key, before })
}

/// Pi's own files of a session, with what is in them.
fn pi_files(desk: &Desk, session: &str) -> Vec<(PathBuf, Vec<u8>)> {
    let dir = desk.starter.home.join("sessions").join(session).join("pi");
    let files = std::fs::read_dir(dir).unwrap();
    let mut files: Vec<_> = files
        .map(|f| f.unwrap().path())
        .map(|f| (f.clone(), std::fs::read(f).unwrap()))
        .collect();
    files.sort();
    files
}

/// Waits until Pi has told which model it has, and it is the one that was
/// chosen last.
fn has_other(talk: &mut Talk) {
    talk.until("Pi is there", |r| r.chat.status == Status::Idle);
    talk.until("the other model", |r| {
        let model = r.chat.controls.model.as_ref();
        model.is_some_and(|m| m.id == "other")
    });
}

#[test]
fn a_fork_goes_on_from_where_it_began() {
    let desk = Desk::new();
    let models = desk.dir.join("agent/models.json");
    let mut both = desk.read("agent/models.json");
    let list = both["providers"]["mock"]["models"].as_array_mut().unwrap();
    let mut other = list[0].clone();
    other["id"] = json!("other");
    list.push(other);
    std::fs::write(models, both.to_string()).unwrap();

    let host = desk.host();
    let mut talk = Talk::new(&desk, &host);
    let id = talk.room.id.clone();
    for text in ["one", "two", "three"] {
        talk.says(text, "Nothing to do");
    }
    talk.room
        .set(json!({"type": "set_model", "provider": "mock", "modelId": "other"}));
    has_other(&mut talk);
    let before = pi_files(&desk, &id);
    assert_eq!(before.len(), 1);

    let cases = [
        ("first", Some("one"), vec![]),
        ("middle", Some("two"), vec!["one"]),
        ("last", Some("three"), vec!["one", "two"]),
        ("end", None, vec!["one", "two", "three"]),
    ];
    let mut forks = Vec::new();
    for (key, at, expected) in cases {
        let made = fork(&host, &id, key, at.map(|at| point(&talk, at))).unwrap();
        assert_eq!(made.title.as_deref(), Some("Fork of one"));
        assert_eq!(made.workspace, host.sessions().unwrap()[0].workspace);
        let from = made.forked_from.clone().unwrap();
        assert_eq!(from.session, id);
        // The same request again gives the same session.
        assert_eq!(fork(&host, &id, key, None).unwrap().id, made.id);

        let mut new = Talk::open(&host, &made.id);
        assert_eq!(said(&new), expected, "{key}");
        let shown = format!("{:?}", new.room.chat.transcript.items);
        assert!(
            !shown.contains("interrupted") && !shown.contains("Notice"),
            "{shown}"
        );
        let copied = new.room.chat.items_until((from.at.epoch, from.at.seq));
        assert_eq!(copied, new.room.chat.transcript.items.len());
        has_other(&mut new);
        // Also after Pi had to stop before the first message.
        host.stop(&made.id).unwrap();
        new.until("Pi has stopped", |r| r.chat.status == Status::Stopped);
        new.room.ask_again("get_state");
        has_other(&mut new);
        let mut all = expected.join(", ");
        all += if all.is_empty() { "recite" } else { ", recite" };
        new.says("recite", &format!("You said: {all}."));
        forks.push((new, all));
    }
    assert!(pi_files(&desk, &id) == before, "the original has changed");
    assert_eq!(said(&talk), ["one", "two", "three"]);

    // A fork of a fork, and none of them needs the first.
    let (new, all) = forks.pop().unwrap();
    let second = fork(&host, &new.room.id, "second", None).unwrap();
    assert_eq!(second.title.as_deref(), Some("Fork of Fork of one"));
    drop((talk, new, forks));
    host.delete(&id).unwrap();
    wait_until("every Pi is idle", || {
        let sessions = host.sessions().unwrap();
        sessions.iter().all(|s| s.status == Status::Idle)
    });
    desk.stop();
    let mut second = Talk::open(&desk.host(), &second.id);
    second.says("recite", &format!("You said: {all}, recite."));
}

#[test]
fn a_session_at_work_can_be_forked_from_a_message() {
    let desk = Desk::new();
    let host = desk.host();
    let mut talk = Talk::new(&desk, &host);
    let id = talk.room.id.clone();
    talk.says("one", "Nothing to do");
    let wait = r#"use bash {"command": "until [ -e go ]; do sleep 0.1; done"}"#;
    talk.room.send(wait.into(), When::Soon);
    talk.until("a step", |r| {
        let last = r.chat.transcript.items.last();
        matches!(last, Some(TranscriptItem::Tool { .. }))
    });
    talk.room.send("in between".into(), When::Soon);
    talk.until("it is in the queue", |r| !r.chat.queue.soon.is_empty());

    let refused = fork(&host, &id, "end", None);
    assert!(matches!(refused, Err(ApiFailure::Refused(p)) if p.code == "busy"));
    let count = |host: &Host| host.sessions().unwrap().len();
    assert_eq!(count(&host), 1);
    let made = fork(&host, &id, "start", Some(point(&talk, wait))).unwrap();
    let mut new = Talk::open(&host, &made.id);
    assert_eq!(said(&new), ["one"]);
    new.says("recite", "You said: one, recite.");

    // A message that Pi read in the middle of its work.
    std::fs::write(desk.dir.join("project/go"), "").unwrap();
    talk.until("Pi is done", |r| !r.chat.is_working());
    assert_eq!(said(&talk), ["one", wait, "in between"]);
    let made = fork(&host, &id, "between", Some(point(&talk, "in between"))).unwrap();
    let mut new = Talk::open(&host, &made.id);
    assert_eq!(said(&new), ["one", wait]);
    let shown = format!("{:?}", new.room.chat.transcript.items);
    assert!(!shown.contains("Notice"), "{shown}");
    new.says("recite", "}, recite.");

    // Only the user's messages.
    let nothing = Position { epoch: 1, seq: 1 };
    let refused = fork(&host, &id, "nowhere", Some(nothing));
    assert!(matches!(refused, Err(ApiFailure::Refused(p)) if p.code == "invalid"));
    assert_eq!(count(&host), 3);
}
