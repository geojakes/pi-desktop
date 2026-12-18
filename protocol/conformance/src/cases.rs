//! The conformance cases. Each one starts its own host.

use std::time::Duration;

use serde_json::{Value, json};

use crate::{Client, Harness, Launch, record_type, scratch_dir};

type Case = fn(&Harness);

pub const CASES: &[(&str, Case)] = &[
    ("handshake_welcome", handshake_welcome),
    (
        "handshake_refuses_unknown_versions",
        handshake_refuses_unknown_versions,
    ),
    ("first_message_must_be_hello", first_message_must_be_hello),
    (
        "invalid_message_gets_an_error",
        invalid_message_gets_an_error,
    ),
    (
        "numbered_messages_wait_for_resume",
        numbered_messages_wait_for_resume,
    ),
    (
        "prompt_streams_numbered_records_in_order",
        prompt_streams_numbered_records_in_order,
    ),
    (
        "replay_matches_what_live_clients_saw",
        replay_matches_what_live_clients_saw,
    ),
    (
        "resume_from_an_unknown_position_replays_everything",
        resume_from_an_unknown_position_replays_everything,
    ),
    (
        "two_clients_see_the_same_stream",
        two_clients_see_the_same_stream,
    ),
    (
        "duplicate_key_runs_the_command_once",
        duplicate_key_runs_the_command_once,
    ),
    (
        "keys_are_scoped_to_the_client",
        keys_are_scoped_to_the_client,
    ),
    (
        "session_replacement_is_refused",
        session_replacement_is_refused,
    ),
    (
        "command_with_an_id_is_rejected",
        command_with_an_id_is_rejected,
    ),
    (
        "pi_crash_restarts_in_a_new_epoch",
        pi_crash_restarts_in_a_new_epoch,
    ),
    ("crash_loop_gives_up", crash_loop_gives_up),
    (
        "dialog_is_resent_and_first_answer_wins",
        dialog_is_resent_and_first_answer_wins,
    ),
    ("dialogs_close_when_pi_exits", dialogs_close_when_pi_exits),
    (
        "fire_and_forget_ui_is_a_plain_record",
        fire_and_forget_ui_is_a_plain_record,
    ),
    (
        "idle_timeout_stops_pi_and_a_command_starts_it",
        idle_timeout_stops_pi_and_a_command_starts_it,
    ),
    (
        "host_survives_bad_lines_from_pi",
        host_survives_bad_lines_from_pi,
    ),
    ("session_outlives_its_clients", session_outlives_its_clients),
];

const QUIET: Duration = Duration::from_millis(300);

fn numbered(messages: &[Value]) -> Vec<Value> {
    messages
        .iter()
        .filter(|m| m.get("seq").is_some())
        .cloned()
        .collect()
}

fn last_status(messages: &[Value]) -> Option<&str> {
    messages.iter().rev().find_map(|m| m["status"].as_str())
}

/// Waits until Pi is idle, given what the client has seen so far.
fn ready(c: &mut Client, seen: &[Value]) -> Vec<Value> {
    if last_status(seen) == Some("idle") {
        Vec::new()
    } else {
        c.until_status("idle")
    }
}

/// Runs a prompt to the end; returns the ack and every message after it,
/// up to and including the `idle` status after `agent_settled`.
fn run_prompt(c: &mut Client, key: &str, text: &str) -> (Value, Vec<Value>) {
    let mut seen = Vec::new();
    let ack = c.command(key, json!({"type": "prompt", "message": text}), &mut seen);
    assert!(ack["id"].is_string(), "prompt was not accepted: {ack}");
    let mut settled = seen.iter().any(|m| record_type(m) == "agent_settled");
    let rest = c.until(|m| {
        if record_type(m) == "agent_settled" {
            settled = true;
        }
        settled && m["status"] == "idle"
    });
    seen.extend(rest);
    (ack, seen)
}

fn assert_consecutive(messages: &[Value]) {
    for pair in messages.windows(2) {
        let (a, b) = (
            pair[0]["seq"].as_u64().unwrap(),
            pair[1]["seq"].as_u64().unwrap(),
        );
        assert_eq!(
            b,
            a + 1,
            "sequence numbers must go up by one: {} then {}",
            pair[0],
            pair[1]
        );
        assert!(
            pair[1]["epoch"].as_u64() >= pair[0]["epoch"].as_u64(),
            "epochs never go down"
        );
    }
}

fn handshake_welcome(h: &Harness) {
    let host = h.start(&Launch::recording("chat"));
    let (_c, w) = Client::hello(&host.socket, "conformance");
    assert_eq!(w["protocol"], 1);
    assert!(w["host"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(w["openDialogs"].as_array().is_some_and(|a| a.is_empty()));
    assert!(w["seq"].is_u64() && w["epoch"].is_u64());
}

fn handshake_refuses_unknown_versions(h: &Harness) {
    let host = h.start(&Launch::recording("chat"));
    let mut c = Client::connect(&host.socket);
    c.send(&json!({"hello": {"protocol": [7, 9], "client": "future"}}));
    let m = c.recv();
    assert!(m.get("refused").is_some(), "expected refused, got {m}");
    assert!(
        c.is_closed_within(Duration::from_secs(2)),
        "the host must close after refusing"
    );
}

fn first_message_must_be_hello(h: &Harness) {
    let host = h.start(&Launch::recording("chat"));
    let mut c = Client::connect(&host.socket);
    c.send(&json!({"resumeFrom": {"epoch": 0, "seq": 0}}));
    let m = c.recv();
    assert!(m.get("error").is_some(), "expected an error, got {m}");
    assert!(
        c.is_closed_within(Duration::from_secs(2)),
        "the host must close after a missing hello"
    );
}

fn invalid_message_gets_an_error(h: &Harness) {
    let host = h.start(&Launch::recording("chat"));
    let (mut c, _) = Client::hello(&host.socket, "conformance");
    c.send_raw("this is not json\n");
    assert!(c.recv().get("error").is_some());
    c.send(&json!({"answer": {"dialog": 4}}));
    assert!(c.recv().get("error").is_some());
    // The connection is still usable.
    let replay = c.resume(0, 0);
    assert!(!replay.is_empty());
}

fn numbered_messages_wait_for_resume(h: &Harness) {
    let host = h.start(&Launch::recording("chat"));
    // Let Pi start, so its status messages exist.
    let (mut watcher, seen) = Client::join(&host.socket, "watcher");
    ready(&mut watcher, &seen);

    let (mut c, _) = Client::hello(&host.socket, "late");
    let mut before = Vec::new();
    let ack = c.command(
        "k-1",
        json!({"type": "prompt", "message": "Say hello"}),
        &mut before,
    );
    assert!(ack["id"].is_string());
    assert!(
        before.is_empty(),
        "no numbered messages before resumeFrom: {before:?}"
    );
    watcher.until(|m| record_type(m) == "agent_settled");
    assert_eq!(
        c.recv_within(QUIET),
        None,
        "no numbered messages before resumeFrom"
    );
    let replay = c.resume(0, 0);
    assert!(replay.iter().any(|m| record_type(m) == "agent_settled"));
}

fn prompt_streams_numbered_records_in_order(h: &Harness) {
    let host = h.start(&Launch::recording("chat"));
    let (mut c, mut seen) = Client::join(&host.socket, "conformance");
    seen.extend(ready(&mut c, &seen));
    let (ack, after) = run_prompt(&mut c, "k-1", "Say hello");
    let id = ack["id"].as_str().unwrap();

    let all = numbered(&[seen, after.clone()].concat());
    assert_eq!(all[0]["seq"], 1, "the journal starts at seq 1");
    assert_consecutive(&all);
    let epoch = after[0]["epoch"].clone();
    assert!(
        after.iter().all(|m| m["epoch"] == epoch),
        "one Pi process, one epoch"
    );

    let response = after
        .iter()
        .position(|m| record_type(m) == "response" && m["record"]["id"] == id);
    let response = response.expect("Pi's response carries the host's command id");
    assert_eq!(after[response]["record"]["command"], "prompt");
    let start = after
        .iter()
        .position(|m| record_type(m) == "agent_start")
        .expect("agent_start");
    let deltas = after
        .iter()
        .filter(|m| m["record"]["assistantMessageEvent"]["type"] == "text_delta")
        .count();
    assert!(deltas >= 2, "the reply streams as several deltas");
    let working = after
        .iter()
        .position(|m| m["status"] == "working")
        .expect("status working");
    assert!(
        working <= start + 1,
        "status turns working when Pi starts the run"
    );
    assert_eq!(last_status(&after), Some("idle"));
}

fn replay_matches_what_live_clients_saw(h: &Harness) {
    let host = h.start(&Launch::recording("chat"));
    let (mut a, mut seen) = Client::join(&host.socket, "a");
    seen.extend(ready(&mut a, &seen));
    let (_, after) = run_prompt(&mut a, "k-1", "Say hello");
    let live = numbered(&[seen, after].concat());

    let (_b, replay) = Client::join(&host.socket, "b");
    assert_eq!(
        replay, live,
        "a full replay is exactly what a live client saw"
    );

    let mid = &live[live.len() / 2];
    let (mut c, _) = Client::hello(&host.socket, "c");
    let tail = c.resume(mid["epoch"].as_u64().unwrap(), mid["seq"].as_u64().unwrap());
    assert_eq!(
        tail,
        live[live.len() / 2 + 1..].to_vec(),
        "resumeFrom sends only what comes after"
    );
}

fn resume_from_an_unknown_position_replays_everything(h: &Harness) {
    let host = h.start(&Launch::recording("chat"));
    let (mut a, seen) = Client::join(&host.socket, "a");
    ready(&mut a, &seen);
    let (mut b, w) = Client::hello(&host.socket, "b");
    let replay = b.resume(
        w["epoch"].as_u64().unwrap() + 5,
        w["seq"].as_u64().unwrap() + 1000,
    );
    assert_eq!(replay.first().map(|m| m["seq"].clone()), Some(json!(1)));
}

fn two_clients_see_the_same_stream(h: &Harness) {
    let host = h.start(&Launch::recording("chat"));
    let (mut a, seen_a) = Client::join(&host.socket, "a");
    ready(&mut a, &seen_a);
    let (mut b, seen_b) = Client::join(&host.socket, "b");
    ready(&mut b, &seen_b);
    let (_, after_a) = run_prompt(&mut a, "k-1", "Say hello");
    let mut settled = false;
    let after_b = b.until(|m| {
        settled |= record_type(m) == "agent_settled";
        settled && m["status"] == "idle"
    });
    assert!(
        after_b.iter().all(|m| m.get("ack").is_none()),
        "acks go only to the client that sent the command"
    );
    assert_eq!(
        numbered(&after_a),
        after_b,
        "both clients see the same numbered messages in the same order"
    );
}

fn duplicate_key_runs_the_command_once(h: &Harness) {
    let host = h.start(&Launch::recording("chat"));
    let (mut c, seen) = Client::join(&host.socket, "conformance");
    ready(&mut c, &seen);
    let (ack, mut after) = run_prompt(&mut c, "k-same", "Say hello");
    let mut more = Vec::new();
    let again = c.command(
        "k-same",
        json!({"type": "prompt", "message": "Say hello"}),
        &mut more,
    );
    assert_eq!(again, ack, "a repeated key gets the first ack again");
    while let Some(m) = c.recv_within(QUIET) {
        more.push(m);
    }
    after.extend(more);
    let responses = after
        .iter()
        .filter(|m| record_type(m) == "response" && m["record"]["command"] == "prompt")
        .count();
    assert_eq!(responses, 1, "Pi must see the command once");
}

fn keys_are_scoped_to_the_client(h: &Harness) {
    let host = h.start(&Launch::recording("chat"));
    let (mut a, seen) = Client::join(&host.socket, "a");
    ready(&mut a, &seen);
    let (mut b, _) = Client::join(&host.socket, "b");
    let ack_a = a.command("k-1", json!({"type": "get_state"}), &mut Vec::new());
    let ack_b = b.command("k-1", json!({"type": "get_state"}), &mut Vec::new());
    assert!(ack_a["id"].is_string() && ack_b["id"].is_string());
    assert_ne!(
        ack_a["id"], ack_b["id"],
        "the same key from two clients is two commands"
    );
}

fn session_replacement_is_refused(h: &Harness) {
    let host = h.start(&Launch::recording("chat"));
    let (mut c, seen) = Client::join(&host.socket, "conformance");
    ready(&mut c, &seen);
    for (i, kind) in ["new_session", "switch_session", "fork", "clone"]
        .iter()
        .enumerate()
    {
        let mut between = Vec::new();
        let ack = c.command(&format!("k-{i}"), json!({"type": kind}), &mut between);
        assert!(
            ack["error"].is_string() && ack.get("id").is_none(),
            "{kind} must be refused: {ack}"
        );
        assert!(between.is_empty());
    }
    assert_eq!(
        c.recv_within(QUIET),
        None,
        "refused commands never reach Pi"
    );
}

fn command_with_an_id_is_rejected(h: &Harness) {
    let host = h.start(&Launch::recording("chat"));
    let (mut c, seen) = Client::join(&host.socket, "conformance");
    ready(&mut c, &seen);
    c.send(&json!({"command": {"type": "get_state", "id": "mine"}, "key": "k-1"}));
    let m = c.recv();
    assert!(
        m.get("error").is_some(),
        "a command carrying its own id is invalid: {m}"
    );
}

fn pi_crash_restarts_in_a_new_epoch(h: &Harness) {
    let marker = scratch_dir().join("crashed");
    let launch = Launch::recording("chat")
        .fake("CRASH_AFTER", "4")
        .fake("CRASH_ONCE", marker.to_str().unwrap());
    let host = h.start(&launch);
    let (mut c, mut seen) = Client::join(&host.socket, "conformance");
    seen.extend(ready(&mut c, &seen));
    let first_epoch = seen.last().unwrap()["epoch"].as_u64().unwrap();
    let mut msgs = Vec::new();
    let ack = c.command(
        "k-1",
        json!({"type": "prompt", "message": "Say hello"}),
        &mut msgs,
    );
    assert!(ack["id"].is_string());
    let mut restarted = false;
    msgs.extend(c.until(|m| {
        restarted |= m["status"] == "restarting";
        restarted && m["status"] == "idle"
    }));
    let all = numbered(&[seen, msgs.clone()].concat());
    assert_consecutive(&all);
    let last = all.last().unwrap();
    assert_eq!(
        last["epoch"].as_u64().unwrap(),
        first_epoch + 1,
        "a restarted Pi runs in the next epoch"
    );
    assert!(
        !msgs.iter().any(|m| record_type(m) == "agent_settled"),
        "the crash cut the run short"
    );

    // The new Pi works.
    let (_, after) = run_prompt(&mut c, "k-2", "Say hello");
    assert!(
        after
            .iter()
            .any(|m| record_type(m) == "agent_settled" && m["epoch"] == first_epoch + 1)
    );
    let _ = std::fs::remove_dir_all(marker.parent().unwrap());
}

fn crash_loop_gives_up(h: &Harness) {
    let launch = Launch {
        max_restarts: Some(2),
        ..Launch::recording("chat").fake("CRASH_AFTER", "0")
    };
    let host = h.start(&launch);
    let (mut c, seen) = Client::join(&host.socket, "conformance");
    if last_status(&seen) != Some("failed") {
        c.until_status("failed");
    }
    let ack = c.command(
        "k-1",
        json!({"type": "prompt", "message": "hi"}),
        &mut Vec::new(),
    );
    assert!(
        ack["error"].is_string(),
        "commands fail while Pi is down: {ack}"
    );
}

fn dialog_is_resent_and_first_answer_wins(h: &Harness) {
    let host = h.start(&Launch::recording("dialog"));
    let (mut a, seen) = Client::join(&host.socket, "a");
    ready(&mut a, &seen);
    let mut msgs = Vec::new();
    a.command(
        "k-1",
        json!({"type": "prompt", "message": "Where am I?"}),
        &mut msgs,
    );
    let msgs = a.until(|m| m.get("dialog").is_some());
    let dialog = msgs.last().unwrap().clone();
    let d = &dialog["dialog"];
    assert_eq!(d["method"], "confirm");
    assert_eq!(d["title"], "Run this command?");
    assert_eq!(d["message"], "pwd");
    let id = d["id"].as_str().unwrap().to_owned();

    // A client that connects now learns about the open dialog, and gets it
    // again even though it resumes after it.
    let (mut b, w) = Client::hello(&host.socket, "b");
    assert_eq!(w["openDialogs"], json!([id]));
    let resent = b.resume(w["epoch"].as_u64().unwrap(), w["seq"].as_u64().unwrap());
    assert_eq!(
        resent,
        vec![dialog.clone()],
        "open dialogs are sent again after resumeFrom"
    );

    b.send(&json!({"answer": {"dialog": id, "confirmed": true}}));
    let closed = json!({"id": id, "reason": "answered"});
    assert_eq!(
        b.until(|m| m.get("dialogClosed").is_some()).last().unwrap()["dialogClosed"],
        closed
    );
    assert_eq!(
        a.until(|m| m.get("dialogClosed").is_some()).last().unwrap()["dialogClosed"],
        closed
    );

    a.send(&json!({"answer": {"dialog": id, "confirmed": false}}));
    let late = a.until(|m| m.get("error").is_some() || record_type(m) == "agent_settled");
    assert!(
        late.last().unwrap().get("error").is_some(),
        "a second answer is refused"
    );

    let rest = a.until(|m| record_type(m) == "agent_settled");
    let end = rest
        .iter()
        .find(|m| record_type(m) == "tool_execution_end")
        .expect("the tool ran");
    assert_eq!(end["record"]["isError"], false);
}

/// How many records the dialog recording writes up to and including its
/// dialog request.
fn records_through_dialog() -> usize {
    let text = include_str!("../../recordings/dialog.jsonl");
    let mut n = 0;
    for line in text.lines().skip(1) {
        let v: Value = serde_json::from_str(line).unwrap();
        if let Some(out) = v.get("out") {
            n += 1;
            if out["type"] == "extension_ui_request" {
                return n;
            }
        }
    }
    panic!("the dialog recording has no dialog");
}

fn dialogs_close_when_pi_exits(h: &Harness) {
    let marker = scratch_dir().join("crashed");
    let launch = Launch::recording("dialog")
        .fake("CRASH_AFTER", &records_through_dialog().to_string())
        .fake("CRASH_ONCE", marker.to_str().unwrap());
    let host = h.start(&launch);
    let (mut c, seen) = Client::join(&host.socket, "conformance");
    ready(&mut c, &seen);
    c.command(
        "k-1",
        json!({"type": "prompt", "message": "Where am I?"}),
        &mut Vec::new(),
    );
    let msgs = c.until(|m| m.get("dialogClosed").is_some());
    let id = msgs
        .iter()
        .find_map(|m| m["dialog"]["id"].as_str())
        .expect("a dialog opened")
        .to_owned();
    assert_eq!(
        msgs.last().unwrap()["dialogClosed"],
        json!({"id": id, "reason": "piExited"})
    );
    let rest = c.until_status("idle");
    assert!(rest.iter().any(|m| m["status"] == "restarting"));
    let (_, w) = Client::hello(&host.socket, "late");
    assert_eq!(w["openDialogs"], json!([]));
    let _ = std::fs::remove_dir_all(marker.parent().unwrap());
}

fn fire_and_forget_ui_is_a_plain_record(h: &Harness) {
    let host = h.start(&Launch::recording("dialog-cancel"));
    let (mut c, seen) = Client::join(&host.socket, "conformance");
    ready(&mut c, &seen);
    c.command(
        "k-1",
        json!({"type": "prompt", "message": "Clean the build"}),
        &mut Vec::new(),
    );
    let msgs = c.until(|m| m.get("dialog").is_some());
    let id = msgs.last().unwrap()["dialog"]["id"].clone();
    c.send(&json!({"answer": {"dialog": id, "cancelled": true}}));
    let rest = c.until(|m| record_type(m) == "agent_settled");
    let notify = rest
        .iter()
        .find(|m| record_type(m) == "extension_ui_request")
        .expect("notify is forwarded");
    assert_eq!(notify["record"]["method"], "notify");
    let end = rest
        .iter()
        .find(|m| record_type(m) == "tool_execution_end")
        .unwrap();
    assert_eq!(
        end["record"]["isError"], true,
        "the cancelled tool call was blocked"
    );
}

fn idle_timeout_stops_pi_and_a_command_starts_it(h: &Harness) {
    let launch = Launch {
        idle_timeout_ms: Some(300),
        ..Launch::recording("chat")
    };
    let host = h.start(&launch);
    let (mut c, seen) = Client::join(&host.socket, "conformance");
    let epoch = if last_status(&seen) == Some("stopped") {
        seen.last().unwrap()["epoch"].as_u64().unwrap()
    } else {
        c.until_status("stopped").last().unwrap()["epoch"]
            .as_u64()
            .unwrap()
    };
    let (_, after) = run_prompt(&mut c, "k-1", "Say hello");
    let settled = after
        .iter()
        .find(|m| record_type(m) == "agent_settled")
        .unwrap();
    assert_eq!(
        settled["epoch"].as_u64().unwrap(),
        epoch + 1,
        "Pi starts again in a new epoch"
    );
}

fn host_survives_bad_lines_from_pi(h: &Harness) {
    let host = h.start(&Launch::recording("chat").fake("BAD_LINE_AFTER", "3"));
    let (mut c, seen) = Client::join(&host.socket, "conformance");
    ready(&mut c, &seen);
    let (_, after) = run_prompt(&mut c, "k-1", "Say hello");
    assert!(!after.iter().any(|m| m["status"] == "restarting"));
}

fn session_outlives_its_clients(h: &Harness) {
    let host = h.start(&Launch::recording("chat").fake("SPEED", "1"));
    {
        let (mut a, seen) = Client::join(&host.socket, "a");
        ready(&mut a, &seen);
        let ack = a.command(
            "k-1",
            json!({"type": "prompt", "message": "Say hello"}),
            &mut Vec::new(),
        );
        assert!(ack["id"].is_string());
    } // a disconnects while Pi works
    std::thread::sleep(Duration::from_millis(1500));
    let (_b, replay) = Client::join(&host.socket, "b");
    assert!(
        replay.iter().any(|m| record_type(m) == "agent_settled"),
        "Pi finished without a client"
    );
    assert_eq!(last_status(&replay), Some("idle"));
}
