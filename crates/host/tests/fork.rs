//! Forks of a conversation, with the real Pi.

#[path = "common/desk.rs"]
mod desk;

use std::path::PathBuf;
#[cfg(unix)]
use std::process::Command;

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
    let files = std::fs::read_dir(dir).into_iter().flatten();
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

fn dir(desk: &Desk, session: &str) -> PathBuf {
    desk.starter.home.join("sessions").join(session)
}

#[test]
fn a_fork_can_be_forked_before_pi_has_its_conversation() {
    let desk = Desk::new();
    let host = desk.host();
    let mut talk = Talk::new(&desk, &host);
    let id = talk.room.id.clone();
    for text in ["one", "two", "three"] {
        talk.says(text, "Nothing to do");
    }
    // Pi does not start.
    let pi = desk.pis_code();
    let script = std::fs::read(&pi).unwrap();
    let broken = if cfg!(windows) {
        "process.exit(1);"
    } else {
        "#!/bin/sh\nexit 1\n"
    };
    host_conformance::write_program(&pi, broken);
    let first = fork(&host, &id, "first", None).unwrap();
    wait_until("the first fork has failed", || {
        let sessions = host.sessions().unwrap();
        let first = sessions.iter().find(|s| s.id == first.id);
        first.is_some_and(|s| s.status == Status::Failed)
    });
    assert_eq!(pi_files(&desk, &first.id), []);
    let end = fork(&host, &first.id, "end", None).unwrap();
    let three = Some(point(&talk, "three"));
    let middle = fork(&host, &first.id, "middle", three).unwrap();
    host_conformance::write_program(&pi, &script);
    for (made, said) in [(end, "one, two, three"), (middle, "one, two")] {
        host.stop(&made.id).unwrap();
        let mut new = Talk::open(&host, &made.id);
        new.says("recite", &format!("You said: {said}, recite."));
    }

    // Pi was killed while it wrote its own file.
    let made = fork(&host, &id, "short", None).unwrap();
    wait_until("Pi has its file", || !pi_files(&desk, &made.id).is_empty());
    host.stop(&made.id).unwrap();
    // Else it goes on writing after its file is cut below.
    wait_until("Pi is gone", || {
        let sessions = host.sessions().unwrap();
        let made = sessions.iter().find(|s| s.id == made.id);
        made.is_some_and(|s| s.status == Status::Stopped)
    });
    let [(file, text)] = &pi_files(&desk, &made.id)[..] else {
        panic!("one file");
    };
    let half = text.len() / 2;
    std::fs::write(file, &text[..half]).unwrap();
    assert!(dir(&desk, &made.id).join("fork.jsonl").exists());
    let mut new = Talk::open(&host, &made.id);
    new.says("recite", "You said: one, two, three, recite.");
    let kept = std::fs::read(file.with_extension("damaged")).unwrap();
    assert_eq!(kept, text[..half]);
}

#[cfg(unix)]
#[test]
fn a_fork_that_was_not_completed_is_made_again() {
    let desk = Desk::new();
    let host = desk.host();
    let mut talk = Talk::new(&desk, &host);
    let id = talk.room.id.clone();
    talk.says("one", "Nothing to do");
    host.stop(&id).unwrap();
    drop(talk);

    // The host waits in the middle of it, for somebody to write this file.
    let (file, text) = pi_files(&desk, &id).remove(0);
    std::fs::remove_file(&file).unwrap();
    let made = Command::new("mkfifo").arg(&file).status().unwrap();
    assert!(made.success());
    let count = || {
        let all = std::fs::read_dir(desk.starter.home.join("sessions"));
        all.unwrap().count()
    };
    std::thread::scope(|scope| {
        let asked = scope.spawn(|| fork(&host, &id, "again", None));
        wait_until("the host has begun", || count() == 2);
        assert_eq!(host.sessions().unwrap().len(), 1);
        let pid = std::fs::read_to_string(desk.starter.home.join("host.lock")).unwrap();
        let killed = Command::new("kill").args(["-KILL", pid.trim()]).status();
        assert!(killed.unwrap().success());
        assert!(asked.join().unwrap().is_err());
    });
    std::fs::remove_file(&file).unwrap();
    std::fs::write(&file, text).unwrap();

    let host = desk.host();
    assert_eq!(host.sessions().unwrap().len(), 1);
    let made = fork(&host, &id, "again", None).unwrap();
    assert_eq!(made.title.as_deref(), Some("Fork of one"));
    let mut new = Talk::open(&host, &made.id);
    new.says("recite", "You said: one, recite.");
    wait_until("the first try is gone", || count() == 2);
    assert_eq!(host.sessions().unwrap().len(), 2);
}

#[test]
fn a_conversation_that_pi_did_not_save_is_not_forked() {
    let desk = Desk::new();
    let host = desk.host();
    let mut talk = Talk::new(&desk, &host);
    let id = talk.room.id.clone();
    talk.says("one", "Nothing to do");
    host.stop(&id).unwrap();
    std::fs::remove_file(&pi_files(&desk, &id)[0].0).unwrap();
    let refused = fork(&host, &id, "end", None);
    assert!(matches!(refused, Err(ApiFailure::Refused(p)) if p.code == "unavailable"));
    // There is nothing before the first message.
    assert!(fork(&host, &id, "first", Some(point(&talk, "one"))).is_ok());
    assert_eq!(host.sessions().unwrap().len(), 2);
}
