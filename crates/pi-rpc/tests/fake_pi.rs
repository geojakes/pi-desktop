//! Runs `PiProcess` and `Chat` against Fake Pi playing real recorded Pi
//! sessions (protocol/recordings).

use std::sync::mpsc;
use std::time::Duration;

use pi_rpc::{
    AssistantBlock, Chat, ChatStatus, Command, Incoming, PiConfig, PiProcess, ToolStatus,
    TranscriptItem,
};

fn fake_pi(recording: &str) -> PiConfig {
    let bin = fake_pi::binary_path()
        .expect("fake-pi not built: run `cargo build -p fake-pi` or set FAKE_PI_BIN");
    let mut config = PiConfig::new(bin, std::env::temp_dir());
    config.extra_args = vec![
        "--recording".into(),
        recording.into(),
        "--speed".into(),
        "0".into(),
    ];
    config
}

fn start(config: &PiConfig) -> (PiProcess, mpsc::Receiver<Incoming>) {
    let (tx, rx) = mpsc::channel();
    let pi = PiProcess::spawn(config, move |rec| {
        let _ = tx.send(rec);
    })
    .unwrap();
    (pi, rx)
}

/// Feeds Pi's output into a `Chat` until the run settles, sending any
/// replies the chat asks for.
fn run_until_settled(pi: &PiProcess, rx: &mpsc::Receiver<Incoming>, chat: &mut Chat) {
    let mut saw_working = false;
    loop {
        let rec = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("record from fake pi");
        let out = chat.apply(rec);
        if let Some(reply) = out.reply {
            pi.send(&reply).unwrap();
        }
        saw_working |= chat.is_working();
        if saw_working && chat.status == ChatStatus::Idle {
            return;
        }
    }
}

#[test]
fn list_the_files_here_streams_a_tool_call_and_a_reply() {
    let (pi, rx) = start(&fake_pi("tool-call"));
    let mut chat = Chat::new();
    pi.prompt("list the files here").unwrap();
    run_until_settled(&pi, &rx, &mut chat);

    let items = &chat.transcript.items;
    assert_eq!(items[0], TranscriptItem::User("list the files here".into()));
    let tool = items.iter().find_map(|i| match i {
        TranscriptItem::Tool {
            name,
            summary,
            output,
            status,
            ..
        } => Some((name, summary, output, status)),
        _ => None,
    });
    let (name, summary, output, status) = tool.expect("a tool card");
    assert_eq!(
        (name.as_str(), summary.as_str(), *status),
        ("bash", "ls", ToolStatus::Done)
    );
    assert!(
        output.contains("README.md") && output.contains("src"),
        "real `ls` output was recorded: {output}"
    );
    let TranscriptItem::Assistant { blocks, streaming } = items.last().unwrap() else {
        panic!("{items:?}")
    };
    assert!(!streaming);
    assert_eq!(
        blocks,
        &vec![AssistantBlock::Text(
            "This folder holds README.md and a src folder with main.rs.".into()
        )]
    );

    pi.shutdown();
    loop {
        if let Incoming::Exited { code } = rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            assert_eq!(code, Some(0));
            break;
        }
    }
}

#[test]
fn dialog_from_an_extension_is_cancelled_and_the_run_finishes() {
    let (pi, rx) = start(&fake_pi("dialog-cancel"));
    let mut chat = Chat::new();
    pi.prompt("Clean the build").unwrap();
    run_until_settled(&pi, &rx, &mut chat);
    let notices: Vec<_> = chat
        .transcript
        .items
        .iter()
        .filter_map(|i| {
            if let TranscriptItem::Notice(n) = i {
                Some(n.as_str())
            } else {
                None
            }
        })
        .collect();
    assert!(
        notices.iter().any(|n| n.contains("Run this command?")),
        "{notices:?}"
    );
    assert!(
        notices.iter().any(|n| n.contains("Command blocked")),
        "notify becomes a notice: {notices:?}"
    );
}

#[test]
fn model_error_is_shown() {
    let (pi, rx) = start(&fake_pi("error"));
    let mut chat = Chat::new();
    pi.prompt("Trigger an error").unwrap();
    run_until_settled(&pi, &rx, &mut chat);
    assert!(
        chat.transcript
            .items
            .iter()
            .any(|i| matches!(i, TranscriptItem::Notice(n) if n.contains("Invalid request"))),
        "{:?}",
        chat.transcript.items
    );
}

#[test]
fn crash_is_reported_with_its_exit_code() {
    let mut config = fake_pi("chat");
    config
        .extra_args
        .extend(["--crash-after".into(), "3".into()]);
    let (pi, rx) = start(&config);
    let mut chat = Chat::new();
    pi.prompt("Say hello").unwrap();
    loop {
        let rec = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        chat.apply(rec);
        if let ChatStatus::Exited(code) = chat.status {
            assert_eq!(code, Some(1));
            break;
        }
    }
}

#[test]
fn unicode_line_separator_stays_inside_a_record() {
    // A recording whose reply contains U+2028, which is valid inside a JSON
    // string and must not split the record.
    let dir = std::env::temp_dir().join(format!("pi-rpc-u2028-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("u2028.jsonl");
    let delta = "line\u{2028}sep";
    std::fs::write(
        &path,
        format!(
            "{}\n{}\n{}\n{}\n{}\n",
            r#"{"recording":1,"scenario":"u2028","pi":"test","description":""}"#,
            r#"{"t":0,"in":{"id":"r-1","type":"prompt","message":"x"}}"#,
            r#"{"t":1,"out":{"id":"r-1","type":"response","command":"prompt","success":true}}"#,
            serde_json::json!({"t":2,"out":{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":delta}}}),
            r#"{"t":3,"out":{"type":"agent_settled","aborted":false}}"#,
        ),
    )
    .unwrap();
    let (pi, rx) = start(&fake_pi(path.to_str().unwrap()));
    let mut chat = Chat::new();
    pi.prompt("x").unwrap();
    loop {
        let rec = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(
            !matches!(rec, Incoming::Malformed { .. }),
            "U+2028 split a record: {rec:?}"
        );
        chat.apply(rec);
        if chat.status == ChatStatus::Idle && !chat.transcript.items.is_empty() {
            break;
        }
    }
    let TranscriptItem::Assistant { blocks, .. } = &chat.transcript.items[0] else {
        panic!()
    };
    assert_eq!(blocks, &vec![AssistantBlock::Text(delta.into())]);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn missing_program_is_a_spawn_error() {
    let config = PiConfig::new("/definitely/not/pi", std::env::temp_dir());
    assert!(PiProcess::spawn(&config, |_| {}).is_err());
}

#[test]
fn get_state_command_round_trips() {
    let (pi, rx) = start(&fake_pi("chat"));
    pi.send(&Command::GetState {
        id: Some("s1".into()),
    })
    .unwrap();
    loop {
        if let Incoming::Response(r) = rx.recv_timeout(Duration::from_secs(10)).unwrap() {
            assert_eq!(
                (r.id.as_deref(), r.command.as_str(), r.success),
                (Some("s1"), "get_state", true)
            );
            break;
        }
    }
}

#[test]
fn abort_shows_one_stopped_notice() {
    // The abort recording: a reply starts streaming and the client aborts.
    let (pi, rx) = start(&fake_pi("abort"));
    let mut chat = Chat::new();
    pi.prompt("Write a long essay").unwrap();
    pi.abort().unwrap();
    run_until_settled(&pi, &rx, &mut chat);
    let notices: Vec<_> = chat
        .transcript
        .items
        .iter()
        .filter_map(|i| {
            if let TranscriptItem::Notice(n) = i {
                Some(n.as_str())
            } else {
                None
            }
        })
        .collect();
    assert_eq!(notices, vec!["Stopped."]);
}

#[test]
fn a_pi_that_ignores_a_closed_stdin_is_killed() {
    // Fake Pi waits ten seconds after its stdin closes, like a Pi busy in a
    // long tool call.
    let mut config = fake_pi("chat");
    config
        .extra_args
        .extend(["--exit-delay-ms".into(), "10000".into()]);
    let (pi, rx) = start(&config);
    let pi = std::sync::Arc::new(pi);
    let started = std::time::Instant::now();
    pi.shutdown_then_kill(Duration::from_millis(300));
    loop {
        match rx.recv_timeout(Duration::from_secs(5)).expect("Pi exits") {
            Incoming::Exited { code } => {
                assert_eq!(code, None, "killed by a signal");
                break;
            }
            _ => continue,
        }
    }
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(pi.has_exited());
}
