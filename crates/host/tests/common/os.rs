//! What the tests do to processes, and the programs that they make, on each
//! system.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

use pi_host::process::{self, Pid};

/// Whether a process still runs. It can note `id:milliseconds`, with the time
/// of the note: Windows soon gives an id to another one, which began later.
pub fn alive(noted: &str) -> bool {
    let (pid, at) = noted.trim().split_once(':').unwrap_or((noted.trim(), ""));
    let mark = process::mark(Pid::from_raw(pid.parse().unwrap()));
    let (_, began) = mark.split_once(' ').unwrap();
    if cfg!(windows) && !began.is_empty() && !at.is_empty() {
        // In steps of 100 ns since 1601.
        let began = began.parse::<u64>().unwrap() / 10_000 - 11_644_473_600_000;
        return began <= at.parse().unwrap();
    }
    !began.is_empty()
}

/// Kills one process, which gets no chance to do anything about it.
pub fn kill(noted: &str) {
    let pid = noted.split(':').next().unwrap();
    assert!(pid.trim().parse::<i32>().is_ok_and(|p| p > 1), "{pid:?}");
    let mut cmd = if cfg!(windows) {
        let mut cmd = std::process::Command::new("taskkill");
        cmd.args(["/F", "/PID"]);
        cmd
    } else {
        let mut cmd = std::process::Command::new("kill");
        cmd.arg("-KILL");
        cmd
    };
    let _ = cmd.arg(pid.trim()).output();
}

/// Ends a host of one session: with a signal, or, on Windows, at once.
pub fn end(pid: u32) {
    if cfg!(windows) {
        kill(&pid.to_string());
    } else {
        interrupt(pid);
    }
}

/// Asks a program to end, with a signal or with Ctrl+Break. On Windows, it has
/// to lead a process group.
pub fn interrupt(pid: u32) {
    #[cfg(unix)]
    {
        let mut kill = std::process::Command::new("kill");
        assert!(kill.arg(pid.to_string()).status().unwrap().success());
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Console::{CTRL_BREAK_EVENT, GenerateConsoleCtrlEvent};
        // SAFETY: this only sends it.
        let sent = unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid) };
        assert_ne!(sent, 0, "{}", std::io::Error::last_os_error());
    }
}

/// The process id of the host that serves this folder.
pub fn host_pid(home: &Path) -> Option<String> {
    // Nobody can read a file that is locked on Windows.
    let file = home.join(if cfg!(windows) {
        "host.pid"
    } else {
        "host.lock"
    });
    let text = std::fs::read_to_string(file).ok()?;
    Some(text.trim().to_owned())
}

/// Has the host stop as at the end of a day: with a signal, or, on Windows,
/// which has none, as an update does.
pub fn ask_to_stop(home: &Path) {
    let Some(pid) = host_pid(home) else { return };
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("kill").arg(&pid).status();
    }
    #[cfg(windows)]
    {
        use std::time::{Duration, Instant};
        let deadline = Instant::now() + Duration::from_secs(20);
        // One that works on something says no.
        let mut goes = false;
        while alive(&pid) && Instant::now() < deadline {
            if !goes {
                let wait = Duration::from_secs(5);
                let socket = home.join("host.sock");
                let said = pi_session_wire::request(&socket, "POST", "/host/retire", "", wait);
                goes = said.is_ok_and(|(_, body)| {
                    let said: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
                    said["retired"] == true
                });
                if !goes {
                    kill(&pid);
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = std::fs::remove_file(home.join("host.sock"));
    }
}

/// Makes a program out of JavaScript, as npm installs one on Windows. Returns
/// what a terminal would run.
pub fn npm_program(dir: &Path, name: &str, code: &str) -> PathBuf {
    let place = dir.join("node_modules").join(name);
    std::fs::create_dir_all(&place).unwrap();
    std::fs::write(place.join("cli.mjs"), code).unwrap();
    let script = format!(
        "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\nSETLOCAL\r\n\
         CALL :find_dp0\r\nSET \"_prog=node\"\r\n\
         endLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & \"%_prog%\"  \
         \"%dp0%\\node_modules\\{name}\\cli.mjs\" %*\r\n"
    );
    let path = dir.join(format!("{name}.cmd"));
    std::fs::write(&path, script).unwrap();
    path
}

/// The real Pi on Windows, with only these variables and those of Windows. It
/// notes its process id, the time and its arguments in `pis.log`. `first` is run before
/// it.
pub fn npm_pi(dir: &Path, cli: &Path, env: &[(&str, String)], first: &str) -> PathBuf {
    let env: serde_json::Map<_, _> = env
        .iter()
        .map(|(name, value)| (name.to_string(), value.as_str().into()))
        .collect();
    let code = format!(
        "import {{ appendFileSync, readFileSync }} from 'node:fs';\n\
         import {{ pathToFileURL }} from 'node:url';\n\
         appendFileSync({log}, `${{process.pid}}:${{Date.now()}} ${{process.argv.slice(2).join(' ')}}\\n`);\n\
         const keep = /^(path|pathext|system.*|windir|comspec|temp|tmp|program.*|common.*|os|processor.*|number_of.*)$/i;\n\
         for (const name of Object.keys(process.env)) if (!keep.test(name)) delete process.env[name];\n\
         Object.assign(process.env, {env});\n\
         {first}\n\
         await import(pathToFileURL({cli}));\n",
        log = serde_json::json!(dir.join("pis.log")),
        env = serde_json::Value::from(env),
        cli = serde_json::json!(cli),
    );
    npm_program(dir, "pi", &code)
}

/// The same program with a few variables of its own. They stay with what it
/// starts.
#[cfg(windows)]
pub fn with_env(dir: &Path, name: &str, program: &str, env: &[(&str, String)]) -> PathBuf {
    let mut script = String::from("@ECHO off\r\n");
    for (name, value) in env {
        script += &format!("SET \"{name}={value}\"\r\n");
    }
    script += &format!("\"{program}\" %*\r\n");
    let path = dir.join(format!("{name}.cmd"));
    std::fs::write(&path, script).unwrap();
    path
}
