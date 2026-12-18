//! Runs the host conformance suite against the reference host, one test per
//! case, with Fake Pi in place of Pi.

use std::path::PathBuf;

use host_conformance::{CASES, Harness, HostUnderTest};

fn harness() -> Harness {
    Harness {
        host: HostUnderTest {
            program: PathBuf::from(env!("CARGO_BIN_EXE_reference-host")),
            args: Vec::new(),
        },
        fake_pi: fake_pi(),
    }
}

fn fake_pi() -> PathBuf {
    fake_pi::binary_path()
        .expect("fake-pi not found: run `cargo build -p fake-pi`, or set FAKE_PI_BIN")
}

fn run(name: &str) {
    let (_, case) = CASES.iter().find(|(n, _)| *n == name).expect("case exists");
    case(&harness());
}

macro_rules! cases {
    ($($name:ident),* $(,)?) => {
        $( #[test] fn $name() { run(stringify!($name)); } )*

        #[test]
        fn every_case_has_a_test() {
            let listed = [$(stringify!($name)),*];
            for (name, _) in CASES {
                assert!(listed.contains(name), "add {name} to the cases! list");
            }
        }
    };
}

cases!(
    handshake_welcome,
    handshake_refuses_unknown_versions,
    first_message_must_be_hello,
    invalid_message_gets_an_error,
    numbered_messages_wait_for_resume,
    prompt_streams_numbered_records_in_order,
    replay_matches_what_live_clients_saw,
    resume_from_an_unknown_position_replays_everything,
    resume_with_another_journal_id_resets,
    resume_from_an_older_epoch_stops_at_the_next_epoch,
    replay_and_caught_up_come_even_with_nothing_to_replay,
    two_clients_see_the_same_stream,
    duplicate_key_runs_the_command_once,
    a_retry_while_the_first_try_waits_runs_once,
    ack_comes_before_the_commands_output,
    keys_are_scoped_to_the_client,
    session_replacement_is_refused,
    command_with_an_id_is_rejected,
    pi_crash_restarts_in_a_new_epoch,
    crash_loop_gives_up,
    a_command_after_failed_starts_pi,
    an_unavailable_refusal_is_not_remembered,
    dialog_is_resent_and_first_answer_wins,
    dialogs_close_when_pi_exits,
    dialog_confirm_false_reaches_pi,
    dialog_cancel_reaches_pi,
    dialog_select_value_reaches_pi,
    invalid_answers_are_refused,
    fire_and_forget_ui_is_a_plain_record,
    idle_timeout_stops_pi_and_a_command_starts_it,
    a_command_during_the_idle_stop_is_delivered,
    compaction_counts_as_working,
    host_survives_bad_lines_from_pi,
    session_outlives_its_clients,
);
