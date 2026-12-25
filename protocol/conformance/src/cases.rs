//! The conformance cases. Each one starts its own host.

use std::time::Duration;

use serde_json::{Value, json};

use crate::{Client, Harness, Launch, lasting, record_type, scratch_dir};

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
        "resume_with_another_journal_id_resets",
        resume_with_another_journal_id_resets,
    ),
    (
        "resume_from_an_older_epoch_stops_at_the_next_epoch",
        resume_from_an_older_epoch_stops_at_the_next_epoch,
    ),
    (
        "replay_and_caught_up_come_even_with_nothing_to_replay",
        replay_and_caught_up_come_even_with_nothing_to_replay,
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
        "a_retry_while_the_first_try_waits_runs_once",
        a_retry_while_the_first_try_waits_runs_once,
    ),
    (
        "ack_comes_before_the_commands_output",
        ack_comes_before_the_commands_output,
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
    (
        "an_ack_says_when_pi_got_the_command",
        an_ack_says_when_pi_got_the_command,
    ),
    (
        "a_command_that_died_with_pi_can_be_told",
        a_command_that_died_with_pi_can_be_told,
    ),
    ("crash_loop_gives_up", crash_loop_gives_up),
    (
        "a_command_after_failed_starts_pi",
        a_command_after_failed_starts_pi,
    ),
    (
        "an_unavailable_refusal_is_not_remembered",
        an_unavailable_refusal_is_not_remembered,
    ),
    (
        "dialog_is_resent_and_first_answer_wins",
        dialog_is_resent_and_first_answer_wins,
    ),
    ("dialogs_close_when_pi_exits", dialogs_close_when_pi_exits),
    (
        "dialog_confirm_false_reaches_pi",
        dialog_confirm_false_reaches_pi,
    ),
    ("dialog_cancel_reaches_pi", dialog_cancel_reaches_pi),
    (
        "dialog_select_value_reaches_pi",
        dialog_select_value_reaches_pi,
    ),
    ("invalid_answers_are_refused", invalid_answers_are_refused),
    (
        "fire_and_forget_ui_is_a_plain_record",
        fire_and_forget_ui_is_a_plain_record,
    ),
    (
        "idle_timeout_stops_pi_and_a_command_starts_it",
        idle_timeout_stops_pi_and_a_command_starts_it,
    ),
    (
        "a_command_during_the_idle_stop_is_delivered",
        a_command_during_the_idle_stop_is_delivered,
    ),
    ("compaction_counts_as_working", compaction_counts_as_working),
    (
        "host_survives_bad_lines_from_pi",
        host_survives_bad_lines_from_pi,
    ),
    ("session_outlives_its_clients", session_outlives_its_clients),
    (
        "an_abort_that_pi_never_answered_ends_with_that_pi",
        an_abort_that_pi_never_answered_ends_with_that_pi,
    ),
    (
        "a_command_that_pi_never_answered_ends_with_that_pi",
        a_command_that_pi_never_answered_ends_with_that_pi,
    ),
    (
        "a_dialog_closes_when_its_timeout_passes",
        a_dialog_closes_when_its_timeout_passes,
    ),
    (
        "a_dialog_closes_when_pi_withdraws_it",
        a_dialog_closes_when_pi_withdraws_it,
    ),
    (
        "a_dialog_times_out_while_another_stays_open",
        a_dialog_times_out_while_another_stays_open,
    ),
    (
        "abort_cancels_dialogs_until_pi_has_stopped",
        abort_cancels_dialogs_until_pi_has_stopped,
    ),
    (
        "a_commands_dialog_outlives_the_turn",
        a_commands_dialog_outlives_the_turn,
    ),
    (
        "an_unanswered_command_keeps_pi_running",
        an_unanswered_command_keeps_pi_running,
    ),
    (
        "pi_gets_one_message_at_a_time",
        pi_gets_one_message_at_a_time,
    ),
    (
        "an_abort_takes_back_the_messages_that_wait",
        an_abort_takes_back_the_messages_that_wait,
    ),
    (
        "a_message_after_an_abort_waits_until_pi_has_stopped",
        a_message_after_an_abort_waits_until_pi_has_stopped,
    ),
    (
        "an_abort_that_waits_for_a_message_cancels_its_dialog",
        an_abort_that_waits_for_a_message_cancels_its_dialog,
    ),
    ("a_stop_does_not_start_pi", a_stop_does_not_start_pi),
    (
        "a_message_that_begins_after_the_abort_is_stopped",
        a_message_that_begins_after_the_abort_is_stopped,
    ),
    (
        "a_client_that_joins_mid_turn_gets_the_turn_so_far",
        a_client_that_joins_mid_turn_gets_the_turn_so_far,
    ),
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
    assert!(w["journal"].as_str().is_some_and(|j| !j.is_empty()));
    // The id belongs to the journal, not the connection.
    let (_d, w2) = Client::hello(&host.socket, "conformance-2");
    assert_eq!(w["journal"], w2["journal"]);
    // Another session has another journal.
    let other = h.start(&Launch::recording("chat"));
    let (_e, w3) = Client::hello(&other.socket, "conformance");
    assert_ne!(w["journal"], w3["journal"], "a new journal gets a new id");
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
    c.send(&json!({"resumeFrom": {"journal": "j-1", "epoch": 0, "seq": 0}}));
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
    assert_replays(&replay, &live);

    let mid = &live[live.len() / 2];
    let (mut c, _) = Client::hello(&host.socket, "c");
    let tail = c.resume(mid["epoch"].as_u64().unwrap(), mid["seq"].as_u64().unwrap());
    assert_replays(&tail, &live[live.len() / 2 + 1..]);
}

/// A replay holds what live clients saw, in order and unchanged. Only
/// streaming deltas may be missing.
fn assert_replays(replay: &[Value], live: &[Value]) {
    assert_eq!(lasting(replay), lasting(live));
    let mut rest = live.iter();
    for m in replay {
        assert!(rest.any(|l| l == m), "not seen live, or out of order: {m}");
    }
}

fn resume_from_an_unknown_position_replays_everything(h: &Harness) {
    let host = h.start(&Launch::recording("chat"));
    let (mut a, seen) = Client::join(&host.socket, "a");
    ready(&mut a, &seen);
    let (mut b, w) = Client::hello(&host.socket, "b");
    let journal = b.journal.clone();
    // A seq the host never reached.
    let r = b.resume_in(
        &journal,
        w["epoch"].as_u64().unwrap(),
        w["seq"].as_u64().unwrap() + 1000,
    );
    assert!(
        r.reset,
        "a position past the journal's end resets the client"
    );
    assert_eq!(r.from, 1);
    assert_eq!(r.messages.first().map(|m| m["seq"].clone()), Some(json!(1)));
    // An epoch the host never had.
    let (mut c, w) = Client::hello(&host.socket, "c");
    let r = c.resume_in(&journal, w["epoch"].as_u64().unwrap() + 5, 1);
    assert!(r.reset && r.from == 1, "an unknown epoch resets the client");
}

fn resume_with_another_journal_id_resets(h: &Harness) {
    // A client's cache from one host...
    let first = h.start(&Launch::recording("chat"));
    let (mut a, seen) = Client::join(&first.socket, "a");
    let seen = [seen.clone(), ready(&mut a, &seen)].concat();
    let (_, after) = run_prompt(&mut a, "k-1", "Say hello");
    let cached = numbered(&[seen, after].concat());
    let last = cached.last().unwrap().clone();
    let old_journal = a.journal.clone();
    drop(a);
    drop(first);
    // ...resumed on a new host whose journal has gone further.
    let second = h.start(&Launch::recording("chat").fake("LOOP", "1"));
    let (mut b, seen) = Client::join(&second.socket, "b");
    ready(&mut b, &seen);
    run_prompt(&mut b, "k-1", "Say hello");
    run_prompt(&mut b, "k-2", "Say hello");
    let (mut c, w) = Client::hello(&second.socket, "a");
    assert_ne!(w["journal"].as_str(), Some(old_journal.as_str()));
    assert!(w["seq"].as_u64() > last["seq"].as_u64());
    let r = c.resume_in(
        &old_journal,
        last["epoch"].as_u64().unwrap(),
        last["seq"].as_u64().unwrap(),
    );
    assert!(r.reset, "another journal's position must reset the client");
    assert_eq!(r.from, 1);
    assert_eq!(r.messages.first().map(|m| m["seq"].clone()), Some(json!(1)));
    assert_eq!(
        r.messages.last().map(|m| m["seq"].clone()),
        Some(r.caught_up["seq"].clone()),
        "the whole journal is replayed"
    );
}

fn resume_from_an_older_epoch_stops_at_the_next_epoch(h: &Harness) {
    let marker = scratch_dir().join("crashed");
    let launch = Launch::recording("chat")
        .fake("CRASH_AFTER", "4")
        .fake("CRASH_ONCE", marker.to_str().unwrap());
    let host = h.start(&launch);
    let (mut c, mut seen) = Client::join(&host.socket, "a");
    seen.extend(ready(&mut c, &seen));
    let mut msgs = Vec::new();
    c.command(
        "k-1",
        json!({"type": "prompt", "message": "Say hello"}),
        &mut msgs,
    );
    let mut restarted = false;
    msgs.extend(c.until(|m| {
        restarted |= m["status"] == "restarting";
        restarted && m["status"] == "idle"
    }));
    let all = numbered(&[seen, msgs].concat());
    let first_epoch = all[0]["epoch"].as_u64().unwrap();
    let next_start = all
        .iter()
        .find(|m| m["epoch"].as_u64() > Some(first_epoch))
        .expect("a second epoch")["seq"]
        .as_u64()
        .unwrap();
    let journal = c.journal.clone();

    // A client that stopped inside the first epoch resumes right after its
    // position.
    let (mut b, _) = Client::hello(&host.socket, "b");
    let r = b.resume_in(&journal, first_epoch, next_start - 2);
    assert!(!r.reset);
    assert_eq!(r.from, next_start - 1);
    assert_eq!(r.messages, all[(next_start - 2) as usize..].to_vec());

    // A client that claims the first epoch went further than this journal
    // has it gets everything from the next epoch's start again, also when
    // its position is past the journal's end.
    let last_seq = all.last().unwrap()["seq"].as_u64().unwrap();
    for (name, seq) in [("d", last_seq), ("e", last_seq + 1000)] {
        let (mut d, _) = Client::hello(&host.socket, name);
        let r = d.resume_in(&journal, first_epoch, seq);
        assert!(!r.reset);
        assert_eq!(
            r.from, next_start,
            "replay starts at the next epoch's first seq"
        );
        assert_eq!(r.messages.first().unwrap()["seq"], next_start);
    }
    let _ = std::fs::remove_dir_all(marker.parent().unwrap());
}

fn replay_and_caught_up_come_even_with_nothing_to_replay(h: &Harness) {
    let host = h.start(&Launch::recording("chat"));
    let (mut a, seen) = Client::join(&host.socket, "a");
    ready(&mut a, &seen);
    let (mut b, w) = Client::hello(&host.socket, "b");
    let journal = b.journal.clone();
    let (epoch, seq) = (w["epoch"].as_u64().unwrap(), w["seq"].as_u64().unwrap());
    let r = b.resume_in(&journal, epoch, seq);
    assert!(!r.reset);
    assert_eq!(r.from, seq + 1);
    assert!(r.messages.is_empty());
    assert_eq!(r.caught_up["seq"], seq);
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

fn a_retry_while_the_first_try_waits_runs_once(h: &Harness) {
    // During an idle stop with a slow Pi, the first command waits for Pi.
    // The same client retries the same key on a second connection.
    let launch = Launch {
        idle_timeout_ms: Some(200),
        ..Launch::recording("chat").fake("EXIT_DELAY_MS", "1000")
    };
    let host = h.start(&launch);
    let (mut watcher, seen) = Client::join(&host.socket, "watcher");
    ready(&mut watcher, &seen);
    std::thread::sleep(Duration::from_millis(450));
    let (mut first, _) = Client::hello(&host.socket, "same");
    let (mut second, _) = Client::hello(&host.socket, "same");
    let command = json!({"command": {"type": "get_state"}, "key": "k-1"});
    first.send(&command);
    std::thread::sleep(Duration::from_millis(50));
    second.send(&command);
    let a = first.recv();
    let b = second.recv();
    assert!(a["ack"]["id"].is_string(), "{a}");
    assert_eq!(a, b, "the retry gets the first ack");
    let id = a["ack"]["id"].clone();
    let mut msgs = watcher.until(|m| m["record"]["type"] == "response" && m["record"]["id"] == id);
    while let Some(m) = watcher.recv_within(QUIET) {
        msgs.push(m);
    }
    let responses = msgs
        .iter()
        .filter(|m| m["record"]["type"] == "response")
        .count();
    assert_eq!(responses, 1, "Pi ran get_state once: {msgs:?}");
}

fn ack_comes_before_the_commands_output(h: &Harness) {
    let host = h.start(&Launch::recording("chat"));
    let (mut c, seen) = Client::join(&host.socket, "conformance");
    ready(&mut c, &seen);
    for i in 0..30 {
        let mut before = Vec::new();
        let ack = c.command(&format!("k-{i}"), json!({"type": "get_state"}), &mut before);
        let id = ack["id"].as_str().expect("get_state is accepted");
        assert!(
            !before.iter().any(|m| m["record"]["id"] == id),
            "Pi's response came before the ack: {before:?}"
        );
        c.until(|m| m["record"]["type"] == "response" && m["record"]["id"] == id);
    }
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
    assert!(
        last["epoch"].as_u64().unwrap() > first_epoch,
        "a restarted Pi runs in a later epoch"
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
            .any(|m| record_type(m) == "agent_settled" && m["epoch"].as_u64() > Some(first_epoch))
    );
    let _ = std::fs::remove_dir_all(marker.parent().unwrap());
}

fn an_ack_says_when_pi_got_the_command(h: &Harness) {
    let launch = Launch {
        idle_timeout_ms: Some(200),
        ..Launch::recording("chat")
    };
    let host = h.start(&launch);
    let (mut c, seen) = Client::join(&host.socket, "conformance");
    if last_status(&seen) != Some("stopped") {
        c.until_status("stopped");
    }
    // The command waits for the next Pi, and the ack names that one.
    let mut seen = Vec::new();
    let ack = c.command("k-1", json!({"type": "get_state"}), &mut seen);
    let id = ack["id"].as_str().expect("get_state is accepted");
    // The ack can overtake the messages before it.
    seen.extend(c.until(|m| m["record"]["id"] == id));
    let latest = seen.iter().find(|m| m["seq"] == ack["seq"]);
    let latest = latest.expect("the ack names a new message");
    assert_eq!(latest["status"], "idle");
    let answer = seen.last().unwrap();
    assert!(ack["seq"].as_u64() < answer["seq"].as_u64());
    for m in [latest, answer] {
        assert_eq!(m["epoch"], ack["epoch"]);
    }
}

fn a_command_that_died_with_pi_can_be_told(h: &Harness) {
    let dir = scratch_dir();
    let dying = dir.join("dying");
    let launch = Launch::recording("chat").fake("DIE_WITH_PROMPT", dying.to_str().unwrap());
    let host = h.start(&launch);
    let (mut watcher, seen) = Client::join(&host.socket, "watcher");
    ready(&mut watcher, &seen);
    // Pi dies with the prompt. The client that sent it is gone by then.
    std::fs::write(&dying, b"").unwrap();
    let prompt = json!({"type": "prompt", "message": "Say hello"});
    let (mut c, _) = Client::hello(&host.socket, "conformance");
    c.send(&json!({"command": prompt, "key": "k-1"}));
    drop(c);
    let died = watcher.until_status("restarting").pop().unwrap();
    std::fs::remove_file(&dying).unwrap();
    watcher.until_status("idle");

    let (mut c, replay) = Client::join(&host.socket, "conformance");
    let ack = c.command("k-1", prompt, &mut Vec::new());
    assert!(ack["id"].is_string(), "{ack}");
    assert!(ack["epoch"].as_u64() <= died["epoch"].as_u64(), "{ack}");
    assert!(ack["seq"].as_u64() < died["seq"].as_u64(), "{ack}");
    assert!(!replay.iter().any(|m| m["record"]["id"] == ack["id"]));
    assert_eq!(c.recv_within(QUIET), None, "the host does not repeat it");
    let _ = std::fs::remove_dir_all(dir);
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
    // A command starts Pi once more. Whether it reaches the crashing Pi
    // first (an id) or not (unavailable) is a race; either way the host
    // tries again, and gives up again.
    let mut seen = Vec::new();
    let ack = c.command("k-1", json!({"type": "prompt", "message": "hi"}), &mut seen);
    assert!(
        ack["id"].is_string() || ack["code"] == "unavailable",
        "{ack}"
    );
    if last_status(&seen) != Some("failed") {
        seen.extend(c.until_status("failed"));
    }
    assert!(
        seen.iter().any(|m| m["status"] == "starting"),
        "the command started Pi again: {seen:?}"
    );
}

fn a_command_after_failed_starts_pi(h: &Harness) {
    let dir = scratch_dir();
    let broken = dir.join("broken");
    std::fs::write(&broken, b"").unwrap();
    let launch = Launch {
        max_restarts: Some(1),
        ..Launch::recording("chat")
            .fake("CRASH_AFTER", "0")
            .fake("CRASH_WHILE", broken.to_str().unwrap())
    };
    let host = h.start(&launch);
    let (mut c, seen) = Client::join(&host.socket, "conformance");
    if last_status(&seen) != Some("failed") {
        c.until_status("failed");
    }
    // Pi is fixed; the next command starts it and runs.
    std::fs::remove_file(&broken).unwrap();
    let (ack, after) = run_prompt(&mut c, "k-1", "Say hello");
    assert!(ack["id"].is_string(), "{ack}");
    assert!(after.iter().any(|m| record_type(m) == "agent_settled"));
    let _ = std::fs::remove_dir_all(dir);
}

fn an_unavailable_refusal_is_not_remembered(h: &Harness) {
    let dir = scratch_dir();
    let deaf = dir.join("deaf");
    std::fs::write(&deaf, b"").unwrap();
    // While the file exists, each Fake Pi closes its stdin, so the host
    // cannot write to it, and exits after 2 s.
    let host = h.start(&Launch::recording("chat").fake("DEAF_WHILE", deaf.to_str().unwrap()));
    let (mut c, seen) = Client::join(&host.socket, "conformance");
    ready(&mut c, &seen);
    // Wait until Fake Pi has closed its stdin (it writes deaf.closed).
    let closed = dir.join("deaf.closed");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !closed.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "Fake Pi never went deaf"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let prompt = json!({"type": "prompt", "message": "Say hello"});
    let mut seen = Vec::new();
    let ack = c.command("k-1", prompt.clone(), &mut seen);
    assert_eq!(ack["code"], "unavailable", "{ack}");
    // Pi is fixed. Once the deaf Pi exits and a new one is up, the same key
    // is tried again and now runs.
    std::fs::remove_file(&deaf).unwrap();
    seen.extend(c.until_status("restarting"));
    seen.extend(c.until_status("idle"));
    let ack = c.command("k-1", prompt, &mut seen);
    assert!(
        ack["id"].is_string(),
        "an unavailable refusal must not be remembered under the key: {ack}"
    );
    c.until(|m| record_type(m) == "agent_settled");
    let _ = std::fs::remove_dir_all(dir);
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
    let closed = json!({"id": id, "reason": "answered", "answer": {"confirmed": true}});
    assert_eq!(
        b.until(|m| m.get("dialogClosed").is_some()).last().unwrap()["dialogClosed"],
        closed
    );
    assert_eq!(
        a.until(|m| m.get("dialogClosed").is_some()).last().unwrap()["dialogClosed"],
        closed
    );

    a.send(&json!({"answer": {"dialog": id, "confirmed": false}}));
    // The refusal may come after the rest of the run, so wait for it alone.
    let late = a.until(|m| m.get("error").is_some());
    assert!(
        late.last().unwrap()["error"]["message"].is_string(),
        "a second answer is refused"
    );

    let mut rest = late;
    if !rest.iter().any(|m| record_type(m) == "agent_settled") {
        rest.extend(a.until(|m| record_type(m) == "agent_settled"));
    }
    let end = rest
        .iter()
        .find(|m| record_type(m) == "tool_execution_end")
        .expect("the tool ran");
    assert_eq!(end["record"]["isError"], false);
}

/// How many records a recording writes up to and including the `nth` one
/// that matches.
fn records_through(recording: &str, nth: usize, matches: impl Fn(&Value) -> bool) -> String {
    let recording = fake_pi::Recording::load(recording).unwrap();
    let mut found = 0;
    let mut records = 0;
    for entry in &recording.entries {
        if let fake_pi::Entry::Out { record, .. } = entry {
            records += 1;
            found += usize::from(matches(record));
            if found == nth {
                return records.to_string();
            }
        }
    }
    panic!("the recording has no such record");
}

fn is_confirm(record: &Value) -> bool {
    record["method"] == "confirm"
}

fn dialogs_close_when_pi_exits(h: &Harness) {
    let marker = scratch_dir().join("crashed");
    let launch = Launch::recording("dialog")
        .fake("CRASH_AFTER", &records_through("dialog", 1, is_confirm))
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

/// Runs the recording's prompt, answers its dialog with `answer`, and
/// returns everything up to the run's end. Fake Pi exits (and the host
/// reports `restarting`) if the host does not pass the answer on as given.
fn answer_dialog(recording: &str, prompt: &str, answer: Value, h: &Harness) -> Vec<Value> {
    let host = h.start(&Launch::recording(recording));
    let (mut c, seen) = Client::join(&host.socket, "conformance");
    ready(&mut c, &seen);
    c.command(
        "k-1",
        json!({"type": "prompt", "message": prompt}),
        &mut Vec::new(),
    );
    let msgs = c.until(|m| m.get("dialog").is_some());
    let id = msgs.last().unwrap()["dialog"]["id"].clone();
    let mut message = answer.clone();
    message["dialog"] = id;
    c.send(&json!({ "answer": message }));
    let rest = c.until(|m| record_type(m) == "agent_settled" || m["status"] == "restarting");
    assert_ne!(
        rest.last().unwrap()["status"],
        "restarting",
        "Pi did not get the answer that was sent (Fake Pi exits on a wrong id or answer)"
    );
    let closed = rest.iter().find_map(|m| m.get("dialogClosed")).unwrap();
    assert_eq!(
        closed["answer"], answer,
        "other clients see what was chosen"
    );
    rest
}

fn tool_blocked(rest: &[Value]) -> bool {
    rest.iter()
        .find(|m| record_type(m) == "tool_execution_end")
        .is_some_and(|m| m["record"]["isError"] == true)
}

fn dialog_confirm_false_reaches_pi(h: &Harness) {
    let rest = answer_dialog(
        "dialog-deny",
        "Remove the temp files",
        json!({"confirmed": false}),
        h,
    );
    assert!(tool_blocked(&rest), "the denied tool call was blocked");
}

fn dialog_cancel_reaches_pi(h: &Harness) {
    let rest = answer_dialog(
        "dialog-cancel",
        "Clean the build",
        json!({"cancelled": true}),
        h,
    );
    assert!(tool_blocked(&rest), "the cancelled tool call was blocked");
}

fn dialog_select_value_reaches_pi(h: &Harness) {
    let rest = answer_dialog(
        "dialog-select",
        "How many files are here?",
        json!({"value": "Run it"}),
        h,
    );
    assert!(!tool_blocked(&rest), "the chosen option ran the tool");
}

fn invalid_answers_are_refused(h: &Harness) {
    for (recording, prompt, bad, good) in [
        (
            "dialog",
            "Where am I?",
            vec![json!({}), json!({"value": "yes"})],
            json!({"confirmed": true}),
        ),
        (
            "dialog-select",
            "How many files are here?",
            vec![
                json!({}),
                json!({"value": "Maybe"}),
                json!({"confirmed": true}),
            ],
            json!({"value": "Run it"}),
        ),
    ] {
        let host = h.start(&Launch::recording(recording));
        let (mut c, seen) = Client::join(&host.socket, "conformance");
        ready(&mut c, &seen);
        c.command(
            "k-1",
            json!({"type": "prompt", "message": prompt}),
            &mut Vec::new(),
        );
        let msgs = c.until(|m| m.get("dialog").is_some());
        let id = msgs.last().unwrap()["dialog"]["id"].clone();
        for mut answer in bad {
            answer["dialog"] = id.clone();
            c.send(&json!({ "answer": answer }));
            let m = c.recv();
            assert!(
                m.get("error").is_some(),
                "{recording}: {answer} must be refused, got {m}"
            );
        }
        let (_d, w) = Client::hello(&host.socket, "check");
        assert_eq!(w["openDialogs"], json!([id]), "the dialog is still open");
        let mut answer = good;
        answer["dialog"] = id;
        c.send(&json!({ "answer": answer }));
        let rest = c.until(|m| record_type(m) == "agent_settled" || m["status"] == "restarting");
        assert_eq!(record_type(rest.last().unwrap()), "agent_settled");
    }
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
    assert!(
        settled["epoch"].as_u64().unwrap() > epoch,
        "Pi starts again in a new epoch"
    );
}

fn a_command_during_the_idle_stop_is_delivered(h: &Harness) {
    // Pi takes a second to exit, like real Node Pi, so the command arrives
    // while the host is still stopping it.
    let launch = Launch {
        idle_timeout_ms: Some(200),
        ..Launch::recording("chat").fake("EXIT_DELAY_MS", "1000")
    };
    let host = h.start(&launch);
    let (mut c, seen) = Client::join(&host.socket, "conformance");
    ready(&mut c, &seen);
    // The idle stop starts about 200 ms after Pi is idle; Pi exits about a
    // second later.
    std::thread::sleep(Duration::from_millis(450));
    let (ack, after) = run_prompt(&mut c, "k-1", "Say hello");
    assert!(ack["id"].is_string(), "{ack}");
    assert!(
        after.iter().any(|m| m["status"] == "stopped"),
        "the command really did arrive during the stop: {after:?}"
    );
}

fn compaction_counts_as_working(h: &Harness) {
    let host = h.start(&Launch::recording("compaction"));
    let (mut c, seen) = Client::join(&host.socket, "conformance");
    ready(&mut c, &seen);
    run_prompt(&mut c, "k-1", "What is ownership in Rust?");
    run_prompt(&mut c, "k-2", "Explain it in one sentence");
    let mut msgs = Vec::new();
    let ack = c.command("k-3", json!({"type": "compact"}), &mut msgs);
    assert!(ack["id"].is_string());
    msgs.extend(c.until(|m| m["status"] == "idle"));
    let start = msgs
        .iter()
        .position(|m| record_type(m) == "compaction_start")
        .expect("compaction started");
    let working = msgs.iter().position(|m| m["status"] == "working");
    assert!(
        working.is_some_and(|w| w < start),
        "status is working before compaction_start: {msgs:?}"
    );
    let end = msgs
        .iter()
        .position(|m| record_type(m) == "compaction_end")
        .expect("compaction ended");
    assert!(
        msgs.iter().rposition(|m| m["status"] == "idle").unwrap() > end,
        "status goes back to idle after compaction_end"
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
    // Look in now and then, without staying connected, until the run is
    // done (the recording plays at real speed; CI machines can be slow).
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        std::thread::sleep(Duration::from_millis(500));
        let (b, replay) = Client::join(&host.socket, "b");
        drop(b);
        if replay.iter().any(|m| record_type(m) == "agent_settled") {
            assert_eq!(last_status(&replay), Some("idle"));
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "Pi did not finish without a client"
        );
    }
}

/// Starts a host with a recording whose first prompt makes an extension ask,
/// and returns everything up to the first dialog.
fn ask(h: &Harness, launch: &Launch) -> (crate::RunningHost, Client, Vec<Value>) {
    let host = h.start(launch);
    let (mut c, mut seen) = Client::join(&host.socket, "a");
    ready(&mut c, &seen);
    seen.clear();
    let prompt = json!({"type": "prompt", "message": "Where am I?"});
    c.command("k-1", prompt, &mut seen);
    seen.extend(c.until(|m| m.get("dialog").is_some()));
    (host, c, seen)
}

/// The dialogs that closed, with their reasons, in order.
fn closed(messages: &[Value]) -> Vec<(String, String)> {
    let text = |v: &Value| v.as_str().unwrap().to_owned();
    messages
        .iter()
        .filter_map(|m| m.get("dialogClosed"))
        .map(|d| (text(&d["id"]), text(&d["reason"])))
        .collect()
}

fn dialog_ids(messages: &[Value]) -> Vec<String> {
    let ids = messages.iter().filter_map(|m| m["dialog"]["id"].as_str());
    ids.map(str::to_owned).collect()
}

/// After the turn: no dialog is open, clients never saw the guard's report,
/// and Pi did not have to be restarted because of a wrong answer.
fn assert_clean(host: &crate::RunningHost, epoch: &Value, seen: &[Value]) {
    let (_, w) = Client::hello(&host.socket, "check");
    assert_eq!(w["openDialogs"], json!([]));
    assert_eq!(&w["epoch"], epoch, "Pi was restarted");
    let report = |m: &&Value| m["record"]["statusKey"] == "pi-host:dialogs";
    assert_eq!(seen.iter().find(report), None);
}

fn a_dialog_closes_when_its_timeout_passes(h: &Harness) {
    let (host, mut c, mut seen) = ask(h, &Launch::recording("dialog-timeout").fake("SPEED", "1"));
    let id = dialog_ids(&seen).remove(0);
    seen.extend(c.until_status("idle"));
    assert_eq!(closed(&seen), [(id.clone(), "timedOut".into())]);
    c.send(&json!({"answer": {"dialog": id, "confirmed": true}}));
    let late = c.until(|m| m.get("error").is_some());
    assert_eq!(closed(&late), [], "a late answer is refused");
    assert_clean(&host, &seen[1]["epoch"], &seen);
}

fn a_dialog_closes_when_pi_withdraws_it(h: &Harness) {
    let (host, mut c, mut seen) = ask(h, &Launch::recording("dialog-withdraw"));
    let id = dialog_ids(&seen).remove(0);
    seen.extend(c.until_status("idle"));
    assert_eq!(closed(&seen), [(id, "withdrawn".into())]);
    assert_clean(&host, &seen[1]["epoch"], &seen);
}

/// Pi reports overlapping dialogs only when the last one closes, so the host
/// has to watch the clock itself.
fn a_dialog_times_out_while_another_stays_open(h: &Harness) {
    let (host, mut c, mut seen) = ask(h, &Launch::recording("dialog-overlap"));
    seen.extend(c.until(|m| m.get("dialogClosed").is_some()));
    let ids = dialog_ids(&seen);
    assert_eq!(ids.len(), 2);
    assert_eq!(closed(&seen), [(ids[0].clone(), "timedOut".into())]);
    let (_, w) = Client::hello(&host.socket, "b");
    assert_eq!(w["openDialogs"], json!([ids[1]]));
    c.send(&json!({"answer": {"dialog": ids[1], "confirmed": true}}));
    let rest = c.until_status("idle");
    assert_eq!(closed(&rest), [(ids[1].clone(), "answered".into())]);
    seen.extend(rest);
    assert_clean(&host, &seen[1]["epoch"], &seen);
}

/// Stop has to work while a question is open that does not listen to it, and
/// also when that question is followed by another.
fn abort_cancels_dialogs_until_pi_has_stopped(h: &Harness) {
    let (host, mut c, mut seen) = ask(h, &Launch::recording("dialog-abort"));
    let ack = c.command("k-2", json!({"type": "abort"}), &mut seen);
    seen.extend(c.until(|m| m["record"]["command"] == "abort"));
    assert_eq!(seen.last().unwrap()["record"]["id"], ack["id"]);
    let ids = dialog_ids(&seen);
    assert_eq!(ids.len(), 2, "a second dialog opened after the abort");
    let cancelled = |id: &String| (id.clone(), "cancelled".to_owned());
    assert_eq!(closed(&seen), ids.iter().map(cancelled).collect::<Vec<_>>());
    assert!(seen.iter().any(|m| record_type(m) == "agent_settled"));
    assert_clean(&host, &seen[1]["epoch"], &seen);
}

fn a_commands_dialog_outlives_the_turn(h: &Harness) {
    let host = h.start(&Launch::recording("dialog-command"));
    let (mut c, mut seen) = Client::join(&host.socket, "a");
    ready(&mut c, &seen);
    seen.clear();
    let prompt = json!({"type": "prompt", "message": "What is in this folder?"});
    c.command("k-1", prompt, &mut seen);
    seen.extend(c.until(|m| record_type(m) == "tool_execution_start"));
    let ack = c.command(
        "k-2",
        json!({"type": "prompt", "message": "/ask"}),
        &mut seen,
    );
    seen.extend(c.until_status("idle"));
    let id = dialog_ids(&seen).remove(0);
    assert_eq!(closed(&seen), [], "the question is not the turn's");
    c.send(&json!({"answer": {"dialog": id, "confirmed": true}}));
    let rest = c.until(|m| m["record"]["id"] == ack["id"]);
    assert_eq!(closed(&rest), [(id, "answered".into())]);
    // It is no message of the conversation, so the host says what was sent.
    let handled = json!({"text": "/ask", "seq": ack["seq"]});
    assert_eq!(rest.last().unwrap()["prompt"], handled);
    seen.extend(rest);
    let with_prompt = seen.iter().filter(|m| m.get("prompt").is_some());
    assert_eq!(with_prompt.count(), 1);
    assert_clean(&host, &seen[1]["epoch"], &seen);
}

fn an_unanswered_command_keeps_pi_running(h: &Harness) {
    // The command takes a second, much longer than the idle timeout.
    let launch = Launch {
        idle_timeout_ms: Some(300),
        ..Launch::recording("user-bash").fake("SPEED", "1")
    };
    let host = h.start(&launch);
    let (mut c, mut seen) = Client::join(&host.socket, "a");
    let hello = json!({"type": "prompt", "message": "Say hello"});
    c.command("k-1", hello, &mut seen);
    seen.extend(c.until(|m| record_type(m) == "agent_settled"));
    seen.clear();
    let bash = json!({"type": "bash", "command": "sleep 1; echo finished"});
    let ack = c.command("k-2", bash, &mut seen);
    seen.extend(c.until(|m| m["record"]["id"] == ack["id"] && record_type(m) == "response"));
    assert_eq!(seen.last().unwrap()["record"]["data"]["exitCode"], 0);
    assert!(!seen.iter().any(|m| m["status"] == "stopped"));
    // After that, the idle stop works as usual.
    c.until_status("stopped");
}

fn a_client_that_joins_mid_turn_gets_the_turn_so_far(h: &Harness) {
    let host = h.start(&Launch::recording("chat").fake("SPEED", "8"));
    let (mut a, mut live) = Client::join(&host.socket, "a");
    if last_status(&live) != Some("idle") {
        live.extend(a.until_status("idle"));
    }
    a.command(
        "k-1",
        json!({"type": "prompt", "message": "Say hello"}),
        &mut live,
    );
    let mut deltas = 0;
    live.extend(a.until(|m| {
        deltas += usize::from(crate::is_delta(m));
        deltas == 3
    }));
    let live = numbered(&live);
    let (_b, replay) = Client::join(&host.socket, "b");
    let replay = numbered(&replay);
    assert!(
        !replay.iter().any(|m| record_type(m) == "agent_settled"),
        "the turn was over too soon for this test"
    );
    assert_eq!(replay[..live.len()], live, "deltas of a running turn stay");
}

/// Pi works on commands side by side, so what they lead to could not be told
/// apart.
fn pi_gets_one_message_at_a_time(h: &Harness) {
    let host = h.start(&Launch::recording("queue-remove"));
    let (mut c, mut seen) = Client::join(&host.socket, "a");
    ready(&mut c, &seen);
    let prompt = |text: &str| json!({"type": "prompt", "message": text});
    for (key, text) in [("k-1", "one"), ("k-2", "two"), ("k-3", "three")] {
        c.send(&json!({"command": prompt(text), "key": key}));
    }
    seen.clear();
    let answers = |m: &Value| m["record"]["command"] == "prompt";
    while seen.iter().filter(|m| answers(m)).count() < 3 {
        seen.extend(c.until(answers));
    }
    let acks: Vec<_> = seen.iter().filter_map(|m| m.get("ack")).collect();
    let answers: Vec<_> = seen.iter().filter(|m| answers(m)).collect();
    for i in 1..3 {
        assert_eq!(answers[i - 1]["record"]["id"], acks[i - 1]["id"]);
        let (sent, answered) = (&acks[i]["seq"], &answers[i - 1]["seq"]);
        assert!(sent.as_u64() >= answered.as_u64(), "{sent} {answered}");
    }
}

fn an_abort_takes_back_the_messages_that_wait(h: &Harness) {
    // Pi takes a second to exit after the idle stop.
    let launch = Launch {
        idle_timeout_ms: Some(200),
        ..Launch::recording("chat").fake("EXIT_DELAY_MS", "1000")
    };
    let host = h.start(&launch);
    let (mut a, seen) = Client::join(&host.socket, "a");
    ready(&mut a, &seen);
    std::thread::sleep(Duration::from_millis(450));
    let prompt = json!({"type": "prompt", "message": "Say hello"});
    a.send(&json!({"command": prompt, "key": "k-1"}));
    std::thread::sleep(Duration::from_millis(50));
    // Someone else stops it.
    let (mut b, _) = Client::hello(&host.socket, "b");
    b.send(&json!({"command": {"type": "abort"}, "key": "k-1"}));
    let ack = a.until(|m| m.get("ack").is_some()).pop().unwrap();
    assert_eq!(ack["ack"]["code"], "withdrawn", "{ack}");
    // The answer stays the same: a retry must not run it after the stop.
    let mut seen = Vec::new();
    let again = a.command("k-1", prompt.clone(), &mut seen);
    assert_eq!(again, ack["ack"]);
    // What is sent after the stop runs.
    a.send(&json!({"command": prompt, "key": "k-2"}));
    seen.extend(a.until(|m| record_type(m) == "agent_settled"));
    let users =
        |m: &&Value| record_type(m) == "message_start" && m["record"]["message"]["role"] == "user";
    assert_eq!(seen.iter().filter(users).count(), 1);
}

/// Pi would stop it too, or leave it in its queue.
fn a_message_after_an_abort_waits_until_pi_has_stopped(h: &Harness) {
    let (_host, mut c, mut seen) = ask(h, &Launch::recording("dialog-abort"));
    let prompt = json!({"type": "prompt", "message": "Where am I?"});
    c.send(&json!({"command": {"type": "abort"}, "key": "k-2"}));
    c.send(&json!({"command": prompt, "key": "k-3"}));
    // An ack may overtake the records before it, so its number counts.
    seen.extend(c.until(|m| m["record"]["command"] == "abort"));
    let stopped = seen.last().unwrap()["seq"].clone();
    let is_ack = |m: &Value| m["ack"]["key"] == "k-3";
    if !seen.iter().any(is_ack) {
        seen.extend(c.until(is_ack));
    }
    let ack = &seen.iter().find(|m| is_ack(m)).unwrap()["ack"];
    assert!(ack["seq"].as_u64() >= stopped.as_u64(), "{ack}");
}

/// An extension's command answers only once its question has an answer.
fn an_abort_that_waits_for_a_message_cancels_its_dialog(h: &Harness) {
    let host = h.start(&Launch::recording("dialog-command"));
    let (mut c, mut seen) = Client::join(&host.socket, "a");
    ready(&mut c, &seen);
    seen.clear();
    let prompt = |text: &str| json!({"type": "prompt", "message": text});
    c.command("k-1", prompt("What is in this folder?"), &mut seen);
    seen.extend(c.until(|m| record_type(m) == "tool_execution_start"));
    c.command("k-2", prompt("/ask"), &mut seen);
    if dialog_ids(&seen).is_empty() {
        seen.extend(c.until(|m| m.get("dialog").is_some()));
    }
    let id = dialog_ids(&seen).remove(0);
    c.send(&json!({"command": {"type": "abort"}, "key": "k-3"}));
    let seen = c.until(|m| m.get("dialogClosed").is_some());
    assert_eq!(closed(&seen), [(id, "cancelled".into())]);
    let ack = seen.iter().find(|m| m.get("ack").is_some());
    assert_eq!(ack, None, "the abort waited for the dialog");
}

fn a_stop_does_not_start_pi(h: &Harness) {
    let launch = Launch {
        idle_timeout_ms: Some(100),
        ..Launch::recording("chat")
    };
    let host = h.start(&launch);
    let (mut c, seen) = Client::join(&host.socket, "a");
    if last_status(&seen) != Some("stopped") {
        c.until_status("stopped");
    }
    for kind in ["clear_queue", "abort"] {
        let ack = c.command(kind, json!({"type": kind}), &mut Vec::new());
        assert_eq!(ack["code"], "unavailable", "{ack}");
    }
    assert_eq!(c.recv_within(QUIET), None);
}

/// An extension holds a prompt up for longer than the host waits. The user
/// stops Pi and leaves.
fn a_message_that_begins_after_the_abort_is_stopped(h: &Harness) {
    let host = h.start(&Launch::recording("stop-early"));
    let (mut c, seen) = Client::join(&host.socket, "a");
    ready(&mut c, &seen);
    let prompt = json!({"type": "prompt", "message": "Slowly look at this folder"});
    let mut seen = Vec::new();
    let prompt = c.command("k-1", prompt, &mut seen);
    c.command("k-2", json!({"type": "clear_queue"}), &mut seen);
    let abort = c.command("k-3", json!({"type": "abort"}), &mut seen);
    assert!(abort["id"].is_string(), "{abort}");
    assert!(!seen.iter().any(|m| m["record"]["id"] == prompt["id"]));
    drop(c);
    let (mut c, mut seen) = Client::join(&host.socket, "b");
    let settled = |m: &Value| record_type(m) == "agent_settled";
    if !seen.iter().any(settled) {
        seen.extend(c.until(settled));
    }
    assert_eq!(
        seen.iter().find(|m| settled(m)).unwrap()["record"]["aborted"],
        true
    );
    let own = |m: &&Value| {
        let id = m["record"]["id"].as_str().unwrap_or_default();
        record_type(m) == "response" && id.starts_with("host-")
    };
    let kinds = seen
        .iter()
        .filter(own)
        .map(|m| m["record"]["command"].clone());
    assert_eq!(kinds.collect::<Vec<_>>()[0], "clear_queue");
    // What comes after that is not stopped.
    let mut seen = Vec::new();
    c.command(
        "k-4",
        json!({"type": "prompt", "message": "Say hello"}),
        &mut seen,
    );
    seen.extend(c.until(settled));
    assert_ne!(seen.last().unwrap()["record"]["aborted"], true);
}

fn an_abort_that_pi_never_answered_ends_with_that_pi(h: &Harness) {
    // Pi crashes right after the second question, before it answers the
    // abort.
    let marker = scratch_dir().join("crashed");
    let launch = Launch::recording("dialog-abort")
        .fake(
            "CRASH_AFTER",
            &records_through("dialog-abort", 2, is_confirm),
        )
        .fake("CRASH_ONCE", marker.to_str().unwrap());
    let (host, mut c, mut seen) = ask(h, &launch);
    c.command("k-2", json!({"type": "abort"}), &mut seen);
    seen.extend(c.until(|m| m["status"] == "restarting"));
    assert!(!seen.iter().any(|m| m["record"]["command"] == "abort"));
    c.until_status("idle");
    // The new Pi was not told to stop, so its question stays open.
    let prompt = json!({"type": "prompt", "message": "Where am I?"});
    let mut seen = Vec::new();
    c.command("k-3", prompt, &mut seen);
    seen.extend(c.until(|m| m.get("dialog").is_some()));
    let id = dialog_ids(&seen).remove(0);
    while let Some(m) = c.recv_within(QUIET) {
        seen.push(m);
    }
    assert_eq!(closed(&seen), []);
    let (_, w) = Client::hello(&host.socket, "check");
    assert_eq!(w["openDialogs"], json!([id]));
    let _ = std::fs::remove_dir_all(marker.parent().unwrap());
}

fn a_command_that_pi_never_answered_ends_with_that_pi(h: &Harness) {
    // Pi crashes while its bash command runs.
    let marker = scratch_dir().join("crashed");
    let running = |r: &Value| r["type"] == "bash_execution_update";
    let launch = Launch {
        idle_timeout_ms: Some(300),
        ..Launch::recording("user-bash")
            .fake("CRASH_AFTER", &records_through("user-bash", 1, running))
            .fake("CRASH_ONCE", marker.to_str().unwrap())
    };
    let host = h.start(&launch);
    let (mut c, mut seen) = Client::join(&host.socket, "a");
    let hello = json!({"type": "prompt", "message": "Say hello"});
    c.command("k-1", hello, &mut seen);
    c.command(
        "k-2",
        json!({"type": "bash", "command": "sleep 1"}),
        &mut seen,
    );
    if !seen.iter().any(|m| m["status"] == "restarting") {
        c.until_status("restarting");
    }
    // The new Pi has nothing to do, so the idle stop works.
    c.until_status("stopped");
    let _ = std::fs::remove_dir_all(marker.parent().unwrap());
}
