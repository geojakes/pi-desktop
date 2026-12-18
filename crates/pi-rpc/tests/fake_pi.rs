//! Runs `PiProcess` against a fake Pi written in Node (tests/fixtures/fake-pi.mjs).
//! Skipped when `node` is not installed.

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

use pi_rpc::{AssistantBlock, Command, Event, Incoming, PiConfig, PiProcess, Transcript, TranscriptItem};

fn fake_pi() -> Option<PiConfig> {
    let node = which("node")?;
    let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-pi.mjs");
    let mut config = PiConfig::new(node, std::env::temp_dir());
    config.leading_args.push(script.display().to_string());
    Some(config)
}

fn which(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join(name)).find(|p| p.is_file())
}

fn recv(rx: &mpsc::Receiver<Incoming>) -> Incoming {
    rx.recv_timeout(Duration::from_secs(10)).expect("record from fake pi")
}

#[test]
fn prompt_round_trip_builds_transcript() {
    let Some(config) = fake_pi() else {
        eprintln!("node not found; skipping");
        return;
    };
    let (tx, rx) = mpsc::channel();
    let pi = PiProcess::spawn(&config, move |rec| {
        let _ = tx.send(rec);
    })
    .unwrap();

    let id = pi.prompt("hello").unwrap();
    let mut transcript = Transcript::new();
    let mut saw_response = false;
    let mut saw_stderr = false;
    loop {
        match recv(&rx) {
            Incoming::Response(r) => {
                assert_eq!(r.id.as_deref(), Some(id.as_str()));
                assert!(r.success);
                saw_response = true;
            }
            Incoming::Stderr(line) => {
                assert_eq!(line, "fake pi ready");
                saw_stderr = true;
            }
            Incoming::Event(e) => {
                let settled = matches!(e, Event::AgentSettled { .. });
                transcript.apply(&e);
                if settled {
                    break;
                }
            }
            other => panic!("unexpected {other:?}"),
        }
    }
    assert!(saw_response);
    assert_eq!(transcript.items[0], TranscriptItem::User("hello".into()));
    assert_eq!(
        transcript.items[1],
        TranscriptItem::Assistant {
            blocks: vec![AssistantBlock::Text("line\u{2028}sep echo: hello".into())],
            streaming: false
        }
    );

    pi.send(&Command::GetState { id: Some("s1".into()) }).unwrap();
    pi.shutdown();
    let mut exit_code = None;
    while exit_code.is_none() {
        match recv(&rx) {
            Incoming::Exited { code } => exit_code = Some(code),
            Incoming::Stderr(_) => saw_stderr = true,
            Incoming::Response(r) => assert_eq!(r.command, "get_state"),
            other => panic!("unexpected {other:?}"),
        }
    }
    assert_eq!(exit_code, Some(Some(0)));
    // stderr is read on its own thread, so it can arrive at any point.
    let _ = saw_stderr;
}

#[test]
fn missing_program_is_a_spawn_error() {
    let config = PiConfig::new("/definitely/not/pi", std::env::temp_dir());
    assert!(PiProcess::spawn(&config, |_| {}).is_err());
}
