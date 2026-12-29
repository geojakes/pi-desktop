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
    // A program of Windows and two of Git Bash, one of them behind another
    // Bash. Those leave their parents.
    let code =
        "require('fs').writeFileSync('tools', process.pid + '\\n'); setInterval(() => {}, 1e6)";
    let command = format!(
        "node -e \"{code}\" & until [ -s tools ]; do sleep 0.1; done; \
         sleep 600 & cat /proc/$!/winpid >> tools; \
         bash -c 'sleep 601 & cat /proc/$!/winpid >> tools; wait'"
    );
    let args = serde_json::json!({ "command": command });
    talk.room
        .send(format!("use bash {args}").as_str().into(), When::Soon);
    let tools = desk.dir.join("project/tools");
    let tools = || std::fs::read_to_string(&tools).unwrap_or_default();
    wait_until("the tools run", || tools().lines().count() == 3);
    let tools = tools();
    assert!(tools.lines().all(os::alive), "{tools}");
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
    assert!(!tools.lines().any(os::alive), "a tool goes on: {tools}");
}

/// What a tool leaves when all ends well goes on: it can be a server that the
/// user wanted.
#[test]
fn what_a_tool_leaves_goes_on_after_a_stop() {
    let desk = Desk::new();
    let host = desk.host();
    let mut talk = Talk::new(&desk, &host);
    let command = "(sleep 600 & cat /proc/$!/winpid > left) > /dev/null 2>&1; echo done";
    let args = serde_json::json!({ "command": command });
    talk.says(&format!("use bash {args}"), "done");
    let left = std::fs::read_to_string(desk.dir.join("project/left")).unwrap();
    host.stop(&talk.room.id).unwrap();
    talk.until("Pi has stopped", |r| {
        r.chat.status == pi_session_protocol::Status::Stopped
    });
    let lives = os::alive(&left);
    os::kill(&left);
    assert!(lives);
}

/// Pi as its own installer for Windows puts it there, with no other Node to be
/// found. CI installs it, and names its `pi.cmd` in `INSTALLED_PI`.
#[test]
#[ignore = "needs a Pi of that installer"]
fn a_pi_of_its_own_installer_works() {
    let pi = std::env::var("INSTALLED_PI").unwrap();
    let mut desk = Desk::new();
    let path = std::env::var_os("PATH").unwrap();
    let path = std::env::split_paths(&path).filter(|dir| !dir.join("node.exe").exists());
    let path = std::env::join_paths(path).unwrap().into_string().unwrap();
    let user = desk.dir.join("user").display().to_string();
    let agent = desk.dir.join("agent").display().to_string();
    let env = [
        ("PATH", path),
        ("USERPROFILE", user.clone()),
        ("HOME", user),
        ("PI_OFFLINE", "1".into()),
        ("PI_CODING_AGENT_DIR", agent),
    ];
    let program = env!("CARGO_BIN_EXE_pi-host");
    desk.starter.pi_host = os::with_env(&desk.dir, "pi-host-alone", program, &env);
    desk.starter.serve_args = vec!["--pi-bin".into(), pi];
    let host = desk.host();
    let check = host.pi(true).unwrap();
    assert!(check.ok, "{check:?}");
    let mut talk = Talk::new(&desk, &host);
    talk.says("hi", "Nothing to do.");
}
