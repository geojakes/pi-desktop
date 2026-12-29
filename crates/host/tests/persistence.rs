//! What pi-host adds to the protocol: sessions outlive the host process, and
//! Pi starts the way the user's terminal would start it.

mod common;
#[path = "common/os.rs"]
mod os;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use common::harness;
use host_conformance::{
    Client, Launch, RunningHost, is_delta, lasting, record_type, write_program,
};
use os::alive;
use serde_json::{Value, json};

fn prompt(text: &str) -> Value {
    json!({"type": "prompt", "message": text})
}

/// Joins from the start and waits until Pi is idle in this epoch.
fn join_idle(host: &RunningHost, name: &str) -> (Client, Vec<Value>) {
    let (mut c, mut seen) = Client::join(&host.socket, name);
    let last = seen.iter().rev().find_map(|m| m["status"].as_str());
    if last != Some("idle") {
        seen.extend(c.until_status("idle"));
    }
    (c, seen)
}

fn run(c: &mut Client, key: &str) -> Vec<Value> {
    let mut seen = Vec::new();
    let ack = c.command(key, prompt("Say hello"), &mut seen);
    assert!(ack["id"].is_string(), "{ack}");
    seen.extend(c.until(|m| record_type(m) == "agent_settled"));
    seen.extend(c.until_status("idle"));
    seen
}

fn position(m: &Value) -> (u64, u64) {
    (m["epoch"].as_u64().unwrap(), m["seq"].as_u64().unwrap())
}

fn script(dir: &Path, name: &str, text: &str) -> PathBuf {
    let path = dir.join(name);
    write_program(&path, text);
    path
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Reads a file that a test script writes under another name and then
/// renames. The host reports idle once Pi's process exists, which can be
/// before that process has run its first line.
fn read_written(path: &Path) -> String {
    wait_until("the script writes its file", || path.exists());
    std::fs::read_to_string(path).unwrap()
}

/// A `pi` that writes its process id to `pi.pid` in `dir`, then becomes Fake
/// Pi.
#[cfg(unix)]
fn traced_pi(dir: &Path) -> PathBuf {
    let fake = fake_pi::binary_path().unwrap();
    script(
        dir,
        "pi",
        &format!(
            "#!/bin/sh\n[ \"$1\" = --version ] || {{ echo $$ > '{0}/pid.new'; mv '{0}/pid.new' '{0}/pi.pid'; }}\nexec '{1}' \"$@\"\n",
            dir.display(),
            fake.display()
        ),
    )
}

#[test]
fn a_session_carries_on_after_the_host_is_killed() {
    let h = harness(&[]);
    // Slowed down, so that the kill lands in the middle of the reply.
    let slow = Launch::recording("chat").fake("SPEED", "4");
    let host = h.start(&slow);
    let (mut a, mut seen) = join_idle(&host, "mac");
    let journal = a.journal.clone();
    let ack = a.command("k-1", prompt("Say hello"), &mut seen);
    let mut deltas = 0;
    seen.extend(a.until(|m| {
        deltas += u32::from(is_delta(m));
        deltas == 3
    }));
    let dir = host.crash();

    let host = h.start_in(dir, &Launch::recording("chat"));
    let (mut b, welcome) = Client::hello(&host.socket, "mac");
    assert_eq!(welcome["journal"], journal.as_str(), "the same journal");
    let (epoch, seq) = position(seen.last().unwrap());
    let r = b.resume_in(&journal, epoch, seq);
    assert!(!r.reset);
    assert_eq!(r.from, seq + 1);

    // Everything the first client saw is still there: the reply was cut
    // short, so its deltas are all there is of it.
    let (_c, replay) = Client::join(&host.socket, "other");
    let count = seen.len();
    assert_eq!(replay[..count], seen[..], "history is intact");
    let next = replay.iter().find(|m| position(m).0 > epoch).unwrap();
    assert!(position(next).0 > epoch, "a new host is a new epoch");

    // A retry of the command the old host accepted is not run again.
    let mut between = Vec::new();
    assert_eq!(b.command("k-1", prompt("Say hello"), &mut between), ack);
    // The new Pi may have been there before this client was.
    let mut known = r.messages.iter().chain(&between);
    if !known.any(|m| m["status"] == "idle") {
        between.extend(b.until_status("idle"));
    }
    // A new one runs, under an id that was never used.
    let mut after = Vec::new();
    let new = b.command("k-2", prompt("Say hello"), &mut after);
    assert_ne!(new["id"], ack["id"]);
    after.extend(b.until(|m| record_type(m) == "agent_settled"));
    let ran = [between, after].concat();
    let prompts = ran
        .iter()
        .filter(|m| record_type(m) == "response" && m["record"]["command"] == "prompt");
    assert_eq!(prompts.count(), 1);
}

#[test]
fn a_dialog_left_open_by_a_dead_host_is_closed() {
    let h = harness(&[]);
    let launch = Launch::recording("dialog");
    let host = h.start(&launch);
    let (mut a, _) = join_idle(&host, "a");
    a.command("k", prompt("Where am I?"), &mut Vec::new());
    let id = a.until(|m| m.get("dialog").is_some()).pop().unwrap()["dialog"]["id"].clone();
    let host = h.start_in(host.crash(), &launch);
    let (mut b, seen) = join_idle(&host, "b");
    let closed = seen.iter().find(|m| m.get("dialogClosed").is_some());
    assert_eq!(
        closed.unwrap()["dialogClosed"],
        json!({"id": id, "reason": "piExited"})
    );
    // Its id is not used again.
    b.command("k", prompt("Where am I?"), &mut Vec::new());
    let next = b.until(|m| m.get("dialog").is_some()).pop().unwrap();
    assert_ne!(next["dialog"]["id"], id);
}

#[test]
fn deltas_go_once_the_turn_has_settled_and_live_clients_have_them() {
    let h = harness(&[]);
    let host = h.start(&Launch::recording("chat").fake("LOOP", "1"));
    let (mut a, mut live) = join_idle(&host, "a");
    // Several runs that nobody but `a` reads, faster than it reads them.
    live.extend(run(&mut a, "k-1"));
    live.extend(run(&mut a, "k-2"));
    let live: Vec<Value> = live
        .into_iter()
        .filter(|m| m.get("seq").is_some())
        .collect();
    for pair in live.windows(2) {
        assert_eq!(
            position(&pair[1]).1,
            position(&pair[0]).1 + 1,
            "no gap live"
        );
    }
    assert!(live.iter().any(is_delta));

    let mut replay = Vec::new();
    wait_until("the deltas are deleted", || {
        replay = Client::join(&host.socket, "b").1;
        !replay.iter().any(is_delta)
    });
    assert_eq!(replay, lasting(&live), "nothing else changes");
}

#[test]
fn a_live_client_that_reads_slowly_still_gets_every_delta() {
    let h = harness(&[]);
    let host = h.start(&Launch::recording("tool-call").fake("LOOP", "1"));
    let (mut slow, _) = join_idle(&host, "slow");
    let (mut fast, _) = join_idle(&host, "fast");
    // `slow` is live and reads nothing while turns settle, until far more
    // is waiting for it than a socket and its reader thread hold.
    let mut live = Vec::new();
    let mut bytes = 0;
    while bytes < 3_000_000 {
        let turn = run(&mut fast, &format!("k-{}", live.len()));
        bytes += turn.iter().map(|m| m.to_string().len()).sum::<usize>();
        live.extend(turn.into_iter().filter(|m| m.get("seq").is_some()));
    }
    let last = live.last().unwrap();
    let got = slow.until(|m| m == last);
    assert!(got == live, "the slow client missed something");
    drop((slow, fast));
    wait_until("the deltas are deleted", || {
        !Client::join(&host.socket, "late").1.iter().any(is_delta)
    });
}

/// Kills the host and puts its journal back to an earlier copy, as a restored
/// backup or a lost disk would.
#[test]
fn an_epoch_missing_from_a_restored_journal_is_not_reused() {
    let h = harness(&[]);
    let launch = Launch::recording("chat").fake("LOOP", "1");
    let mut host = h.start(&launch);
    let (mut a, _) = join_idle(&host, "a");
    run(&mut a, "k-1");
    // Everything is in the main file and its -wal.
    let files = ["journal.db", "journal.db-wal"];
    let copy = |from: &Path, to: &Path| {
        for f in files {
            let _ = std::fs::remove_file(to.join(f));
            if from.join(f).exists() {
                std::fs::copy(from.join(f), to.join(f)).unwrap();
            }
        }
        let _ = std::fs::remove_file(to.join("journal.db-shm"));
    };
    os::end(host.pid());
    host.wait();
    let backup = host_conformance::scratch_dir();
    copy(&host.dir, &backup);

    let host = h.start_in(host.crash(), &launch);
    let (mut a, _) = join_idle(&host, "a");
    let lost = position(run(&mut a, "k-2").last().unwrap());
    let dir = host.crash();
    copy(&backup, &dir);

    let host = h.start_in(dir, &launch);
    let (mut b, _) = join_idle(&host, "b");
    // Now the host is past the position the client had.
    run(&mut b, "k-3");
    let now = position(run(&mut b, "k-4").last().unwrap());
    assert!(now.0 != lost.0 && now.1 > lost.1);
    let (mut c, w) = Client::hello(&host.socket, "a");
    let r = c.resume_in(w["journal"].as_str().unwrap(), lost.0, lost.1);
    assert!(r.reset);
    assert_eq!(r.from, 1);
    std::fs::remove_dir_all(backup).unwrap();
}

#[test]
fn a_client_that_stops_reading_does_not_hold_up_the_others() {
    let h = harness(&[]);
    let host = h.start(&Launch::recording("tool-call").fake("LOOP", "1"));
    // Says hello and resumes, then never reads: its socket buffer fills.
    use std::io::Write;
    let mut stuck = pi_platform::socket::connect(&host.socket).unwrap();
    stuck
        .write_all(b"{\"hello\":{\"protocol\":[1,1],\"client\":\"stuck\"}}\n{\"resumeFrom\":{\"journal\":\"x\",\"epoch\":0,\"seq\":0}}\n")
        .unwrap();
    let (mut a, _) = join_idle(&host, "a");
    let started = Instant::now();
    for i in 0..60 {
        run(&mut a, &format!("k-{i}"));
    }
    assert!(started.elapsed() < Duration::from_secs(15));
}

#[cfg(unix)]
#[test]
fn a_pi_left_behind_by_a_dead_host_is_stopped_first() {
    let h0 = harness(&[]);
    let dir = host_conformance::scratch_dir();
    let mut h = h0;
    h.fake_pi = traced_pi(&dir);
    // This Pi takes a minute to notice that its host is gone.
    let host = h.start_in(
        dir.clone(),
        &Launch::recording("chat").fake("EXIT_DELAY_MS", "60000"),
    );
    join_idle(&host, "a");
    let old = read_written(&dir.join("pi.pid"));
    let dir = host.crash();
    assert!(alive(old.trim()));
    let host = h.start_in(dir, &Launch::recording("chat"));
    join_idle(&host, "b");
    assert!(!alive(old.trim()), "two Pis on one session");
}

#[cfg(unix)]
#[test]
fn sigterm_stops_pi_and_tells_clients() {
    let mut h = harness(&[]);
    let dir = host_conformance::scratch_dir();
    h.fake_pi = traced_pi(&dir);
    let mut host = h.start_in(dir.clone(), &Launch::recording("chat"));
    let (mut a, _) = join_idle(&host, "a");
    let pi = read_written(&dir.join("pi.pid"));
    let pid = host.pid().to_string();
    assert!(Command::new("kill").arg(pid).status().unwrap().success());
    a.until_status("stopped");
    assert!(a.is_closed_within(Duration::from_secs(5)));
    assert!(host.wait().success());
    assert!(!alive(pi.trim()));
    assert!(!host.socket.exists());
}

#[test]
fn one_journal_has_one_host() {
    let h = harness(&[]);
    let host = h.start(&Launch::recording("chat"));
    let out = Command::new(&h.host.program)
        .args(["session", "--journal"])
        .arg(host.dir.join("journal.db"))
        .arg("--socket")
        .arg(host.dir.join("other.sock"))
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(err.contains("already using"), "{err}");
}

#[test]
fn a_pi_that_stops_reading_is_restarted() {
    let mut h = harness(&[]);
    let dir = host_conformance::scratch_dir();
    // Like Pi, it runs its tool in a process group of its own.
    h.fake_pi = if cfg!(windows) {
        let code = "import { spawn } from 'node:child_process';\n\
                    import { renameSync, writeFileSync } from 'node:fs';\n\
                    if (process.argv[2] === '--version') { console.log('1.10.0'); process.exit(); }\n\
                    const wait = ['-e', 'setTimeout(() => {}, 600_000)'];\n\
                    const tool = spawn(process.execPath, wait, { detached: true, stdio: 'ignore' });\n\
                    writeFileSync('tool.new', String(tool.pid));\n\
                    try { renameSync('tool.new', 'tool'); } catch {}\n\
                    setTimeout(() => {}, 600_000);\n";
        os::npm_program(&dir, "pi", code)
    } else {
        script(
            &dir,
            "pi",
            "#!/bin/bash\n[ \"$1\" = --version ] && { echo 1.10.0; exit; }\nset -m\nsleep 601 &\necho $! > tool.new; [ -e tool ] || mv tool.new tool\nexec sleep 600\n",
        )
    };
    let host = h.start_in(dir.clone(), &Launch::default());
    let (mut a, _) = join_idle(&host, "a");
    // More than a pipe holds.
    a.send(&json!({"command": prompt(&"x".repeat(1 << 20)), "key": "k"}));
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut acked = false;
    loop {
        assert!(Instant::now() < deadline);
        if let Some(m) = a.recv_within(Duration::from_secs(1)) {
            // Part of the command got through, so it must not be retried.
            acked |= m["ack"]["id"].is_string();
            if m["status"] == "restarting" {
                break;
            }
        }
    }
    assert!(acked);
    let tool = read_written(&dir.join("tool"));
    wait_until("the tool of the killed Pi is gone", || !alive(tool.trim()));
}

#[test]
fn a_pi_that_hangs_on_its_version_does_not_hold_up_a_stop() {
    let dir = host_conformance::scratch_dir();
    #[cfg(windows)]
    let pi = os::npm_program(
        &dir,
        "pi",
        "import { renameSync, writeFileSync } from 'node:fs';\n\
         writeFileSync('pid.new', String(process.pid)); renameSync('pid.new', 'pid');\n\
         setInterval(() => {}, 1e6);\n",
    );
    #[cfg(unix)]
    let pi = script(
        &dir,
        "pi",
        &format!(
            "#!/bin/sh\necho $$ > '{0}/pid.new'; mv '{0}/pid.new' '{0}/pid'\nexec sleep 600\n",
            dir.display()
        ),
    );
    let mut host = Command::new(env!("CARGO_BIN_EXE_pi-host"));
    #[cfg(windows)]
    {
        // Then Ctrl+Break is for this one alone.
        use std::os::windows::process::CommandExt;
        host.creation_flags(windows_sys::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP);
    }
    let mut host = host
        .args([
            "session",
            "--journal",
            "journal.db",
            "--socket",
            "s",
            "--pi-bin",
        ])
        .arg(pi)
        .current_dir(&dir)
        .spawn()
        .unwrap();
    let version = read_written(&dir.join("pid"));
    os::interrupt(host.id());
    wait_until("the host stops", || host.try_wait().unwrap().is_some());
    wait_until("the helper is gone", || !alive(version.trim()));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_file_that_is_not_a_socket_is_left_alone() {
    let dir = host_conformance::scratch_dir();
    std::fs::write(dir.join("notes"), "mine").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_pi-host"))
        .args(["session", "--journal", "journal.db", "--socket", "notes"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert_eq!(std::fs::read_to_string(dir.join("notes")).unwrap(), "mine");
    std::fs::remove_dir_all(dir).unwrap();
}

/// The first line a client gets is Pi's own way of starting: which
/// arguments and which environment.
#[cfg(unix)]
#[test]
fn pi_starts_with_the_guard_its_session_and_the_shells_environment() {
    let dir = host_conformance::scratch_dir();
    let fake = fake_pi::binary_path().unwrap();
    let mut h = harness(&["--login-env", "--session-dir", "pi sessions"]);
    h.fake_pi = script(
        &dir,
        "pi",
        &format!(
            "#!/bin/sh\n[ \"$1\" = --version ] || {{ umask > umask; env > env; printf '%s\\n' \"$@\" > args.new; mv args.new args; }}\nexec '{}' \"$@\"\n",
            fake.display()
        ),
    );
    // A shell that sets up nvm-like things only when interactive, prints a
    // banner, and leaves something running that holds its output open.
    let shell = script(
        &dir,
        "shell",
        "#!/bin/sh\necho Welcome\nsleep 30 &\n[ \"$1 $2 $3\" = '-i -l -c' ] || exit 1\nexport FROM_RC=\"it's \\\"here\\\"\n\u{2028}second line\"\numask 027\neval \"$4\"\nexit 3\n",
    );
    let start = |dir: PathBuf| {
        let mut launch = Launch::recording("chat");
        launch.env = vec![("SHELL".into(), shell.display().to_string())];
        h.start_in(dir, &launch)
    };
    let host = start(dir.clone());
    join_idle(&host, "a");
    let args = read_written(&dir.join("args"));
    let args: Vec<&str> = args.lines().collect();
    assert_eq!(args[..3], ["--mode", "rpc", "-e"]);
    let guard = std::fs::read_to_string(args[3]).unwrap();
    assert!(guard.contains("session_before_switch") && guard.contains("session_before_fork"));
    assert_eq!(args[4..7], ["--session-dir", "pi sessions", "--session-id"]);
    let env = std::fs::read_to_string(dir.join("env")).unwrap();
    assert!(
        env.contains("FROM_RC=it's \"here\"\n\u{2028}second line"),
        "{env}"
    );
    assert!(!env.contains("RESOLVING"));
    let umask = std::fs::read_to_string(dir.join("umask")).unwrap();
    assert_eq!(umask.trim(), "0027");

    // The next host gives Pi the same session id.
    let session = args[7].to_owned();
    std::fs::remove_file(dir.join("args")).unwrap();
    let host = start(host.crash());
    join_idle(&host, "a");
    let args = read_written(&dir.join("args"));
    assert_eq!(args.lines().nth(7), Some(session.as_str()));
}

#[test]
fn check_says_which_pi_runs_and_whether_it_is_supported() {
    let dir = host_conformance::scratch_dir();
    let check = |pi: &Path| {
        let out = Command::new(env!("CARGO_BIN_EXE_pi-host"))
            .arg("check")
            .env("PI_BIN", pi)
            .output()
            .unwrap();
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let pi = |name: &str, version: &str| {
        if cfg!(windows) {
            os::npm_program(&dir, name, &format!("console.log('{version}')"))
        } else {
            script(&dir, name, &format!("#!/bin/sh\necho {version}\n"))
        }
    };
    let good = pi("good", "1.10.2");
    let r = check(&good);
    assert_eq!((&r["ok"], &r["version"]), (&json!(true), &json!("1.10.2")));
    let old = pi("old", "1.9.0");
    let r = check(&old);
    assert_eq!(r["ok"], false);
    assert!(r["problem"].as_str().unwrap().contains("1.9.0"), "{r}");
    let r = check(&dir.join("missing"));
    assert_eq!(r["ok"], false);
    assert!(r["problem"].is_string(), "{r}");
    std::fs::remove_dir_all(dir).unwrap();
}
