//! What only Windows has.

#![cfg(windows)]

#[path = "common/desk.rs"]
mod desk;

use std::process::Command;

use desk::{Desk, Talk, os, wait_until};
use pi_session::When;

/// The names in the list of who has rights to something.
fn who(path: &std::path::Path) -> Vec<String> {
    let out = Command::new("icacls").arg(path).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let text = text.replacen(path.to_str().unwrap(), "", 1);
    let entries = text.lines().filter_map(|l| l.split_once(":("));
    let mut who: Vec<_> = entries.map(|(name, _)| name.trim().to_owned()).collect();
    who.sort();
    who.dedup();
    who
}

#[test]
fn nobody_else_can_read_the_home_folder() {
    let desk = Desk::new();
    let host = desk.host();
    let mut talk = Talk::new(&desk, &host);
    talk.says("hi", "Nothing to do.");
    let me = std::env::var("USERNAME").unwrap().to_lowercase();
    let home = &desk.starter.home;
    let session = home.join("sessions").join(&talk.room.id);
    for path in [
        home.clone(),
        home.join("host.db"),
        home.join("pi-host.log"),
        home.join("host.sock"),
        session.join("journal.db"),
    ] {
        let who = who(&path);
        assert_eq!(who.len(), 3, "{path:?}: {who:?}");
        assert!(
            who.iter().all(|w| {
                let w = w.to_lowercase();
                w.ends_with(&format!("\\{me}"))
                    || w == r"nt authority\system"
                    || w == r"builtin\administrators"
            }),
            "{path:?}: {who:?}"
        );
    }
}

/// The app or Windows can end the host at any moment. Pi's tool is then still
/// there, and must not work beside the next Pi.
#[test]
fn a_real_pi_and_its_tool_do_not_outlive_their_host() {
    let desk = Desk::new();
    let host = desk.host();
    let mut talk = Talk::new(&desk, &host);
    let code =
        "require('fs').writeFileSync('tool', String(process.pid)); setInterval(() => {}, 1e6)";
    let args = serde_json::json!({ "command": format!("node -e \"{code}\"") });
    talk.room
        .send(format!("use bash {args}").as_str().into(), When::Soon);
    let tool = desk.dir.join("project/tool");
    wait_until("the tool runs", || {
        std::fs::read_to_string(&tool).is_ok_and(|t| !t.is_empty())
    });
    let tool = std::fs::read_to_string(tool).unwrap();
    let pis = std::fs::read_to_string(desk.dir.join("pis.log")).unwrap();
    let pi = pis.lines().find(|l| l.contains("--mode rpc")).unwrap();
    let pi = pi.split(' ').next().unwrap();
    os::kill(&desk.host_pid());

    let session = talk.room.id.clone();
    drop(talk);
    let host = desk.host();
    let mut talk = Talk::open(&host, &session);
    talk.says("hi", "Nothing to do.");
    assert!(!os::alive(pi), "two Pis would write to one conversation");
    wait_until("the tool is gone", || !os::alive(&tool));
}
