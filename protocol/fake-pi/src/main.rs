//! `fake-pi`: plays a recorded Pi session back as `pi --mode rpc`.
//!
//! It accepts and ignores Pi's own options, so a host can start it in place
//! of `pi`. Each command it reads is answered with the output real Pi gave
//! to the matching command in the recording, with the recorded delays.
//! Commands are answered one at a time, in order.
//!
//! Options (each also settable through the environment variable in brackets,
//! which is easier when a host builds Pi's command line itself):
//!
//!   --recording NAME|PATH   built-in recording or a .jsonl file  [FAKE_PI_RECORDING] (default: chat)
//!   --speed X               multiply delays by X; 0 plays instantly [FAKE_PI_SPEED] (default: 1)
//!   --loop                  start the recording again when it runs out [FAKE_PI_LOOP=1]
//!   --crash-after N         exit abruptly after writing N records   [FAKE_PI_CRASH_AFTER]
//!   --crash-once FILE       crash only if FILE does not exist yet, then create it [FAKE_PI_CRASH_ONCE]
//!   --crash-while FILE      crash (as --crash-after says) only while FILE exists [FAKE_PI_CRASH_WHILE]
//!   --die-with-prompt FILE  exit on getting a prompt while FILE exists, without a word about it
//!                           [FAKE_PI_DIE_WITH_PROMPT]
//!   --deaf-while FILE       while FILE exists: close stdin at start, so writes to Pi fail, write FILE.closed,
//!                           then exit with 1 after 2 s [FAKE_PI_DEAF_WHILE]
//!   --exit-code N           exit code for a crash (default 1)       [FAKE_PI_EXIT_CODE]
//!   --bad-line-after N      write one line that is not JSON after N records [FAKE_PI_BAD_LINE_AFTER]
//!   --exit-delay-ms N       wait N ms after stdin closes before exiting, like a slow Pi [FAKE_PI_EXIT_DELAY_MS]
//!
//! With FAKE_PI_OF_FOLDER=1, the file `recording` of the folder that it runs in
//! says the recording, the speed and the exit delay, and it notes its process
//! id and arguments in a file beside the folder, with the ending `.log`.
//!
//!   --version               print the recording's Pi version and exit
//!
//! Answering a dialog: the answer must have the id of an open dialog request
//! and the same `confirmed`, `value` and `cancelled` as the recorded answer.
//! Otherwise Fake Pi writes why to stderr and exits with code 3
//! (`EXIT_WRONG_ANSWER`), which a host sees as a crash. Like real Pi, it
//! ignores a `cancelled` answer to a dialog that has timed out or that the
//! guard extension's report has closed. A command the recording has no
//! answer for gets `success: false`, except `get_state`, which gets a
//! minimal idle state.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use fake_pi::{
    DIALOGS_KEY, EXIT_WRONG_ANSWER, Output, Recording, Segment, answer_mismatch, rewrite_id,
};
use serde_json::{Map, Value, json};

struct Options {
    recording: String,
    speed: f64,
    looping: bool,
    crash_after: Option<u64>,
    crash_once: Option<PathBuf>,
    crash_while: Option<PathBuf>,
    die_with_prompt: Option<PathBuf>,
    deaf_while: Option<PathBuf>,
    exit_code: i32,
    bad_line_after: Option<u64>,
    exit_delay_ms: u64,
    print_version: bool,
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// Does what FAKE_PI_OF_FOLDER asks for.
fn obey_folder() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--version") {
        return Ok(());
    }
    let folder = std::env::current_dir()?;
    let mut log = folder.clone().into_os_string();
    log.push(".log");
    let mut log = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(log)?;
    log.write_all(format!("{} {}\n", std::process::id(), args.join(" ")).as_bytes())?;
    let said = std::fs::read_to_string(folder.join("recording"))?;
    let names = ["RECORDING", "SPEED", "EXIT_DELAY_MS"];
    let values = names.into_iter().zip(said.split_whitespace());
    for (name, value) in values.chain([("LOOP", "1")]) {
        // SAFETY: there is no other thread yet.
        unsafe { std::env::set_var(format!("FAKE_PI_{name}"), value) };
    }
    Ok(())
}

fn parse_options() -> Result<Options, String> {
    let mut o = Options {
        recording: env("FAKE_PI_RECORDING").unwrap_or_else(|| "chat".into()),
        speed: env("FAKE_PI_SPEED")
            .map(|s| s.parse().map_err(|_| "FAKE_PI_SPEED"))
            .transpose()?
            .unwrap_or(1.0),
        looping: env("FAKE_PI_LOOP").is_some_and(|v| v != "0"),
        crash_after: env("FAKE_PI_CRASH_AFTER")
            .map(|s| s.parse().map_err(|_| "FAKE_PI_CRASH_AFTER"))
            .transpose()?,
        crash_once: env("FAKE_PI_CRASH_ONCE").map(PathBuf::from),
        crash_while: env("FAKE_PI_CRASH_WHILE").map(PathBuf::from),
        die_with_prompt: env("FAKE_PI_DIE_WITH_PROMPT").map(PathBuf::from),
        deaf_while: env("FAKE_PI_DEAF_WHILE").map(PathBuf::from),
        exit_code: env("FAKE_PI_EXIT_CODE")
            .map(|s| s.parse().map_err(|_| "FAKE_PI_EXIT_CODE"))
            .transpose()?
            .unwrap_or(1),
        bad_line_after: env("FAKE_PI_BAD_LINE_AFTER")
            .map(|s| s.parse().map_err(|_| "FAKE_PI_BAD_LINE_AFTER"))
            .transpose()?,
        exit_delay_ms: env("FAKE_PI_EXIT_DELAY_MS")
            .map(|s| s.parse().map_err(|_| "FAKE_PI_EXIT_DELAY_MS"))
            .transpose()?
            .unwrap_or(0),
        print_version: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or(format!("{name} needs a value"));
        match arg.as_str() {
            "--recording" => o.recording = value("--recording")?,
            "--speed" => o.speed = value("--speed")?.parse().map_err(|_| "--speed")?,
            "--loop" => o.looping = true,
            "--crash-after" => {
                o.crash_after = Some(
                    value("--crash-after")?
                        .parse()
                        .map_err(|_| "--crash-after")?,
                )
            }
            "--crash-once" => o.crash_once = Some(value("--crash-once")?.into()),
            "--die-with-prompt" => o.die_with_prompt = Some(value("--die-with-prompt")?.into()),
            "--crash-while" => o.crash_while = Some(value("--crash-while")?.into()),
            "--deaf-while" => o.deaf_while = Some(value("--deaf-while")?.into()),
            "--exit-code" => {
                o.exit_code = value("--exit-code")?.parse().map_err(|_| "--exit-code")?
            }
            "--bad-line-after" => {
                o.bad_line_after = Some(
                    value("--bad-line-after")?
                        .parse()
                        .map_err(|_| "--bad-line-after")?,
                )
            }
            "--exit-delay-ms" => {
                o.exit_delay_ms = value("--exit-delay-ms")?
                    .parse()
                    .map_err(|_| "--exit-delay-ms")?
            }
            "--version" | "-v" => o.print_version = true,
            // Anything else is one of Pi's own options (--mode rpc,
            // --session-dir DIR, -e EXT, ...): accepted and ignored.
            _ => {}
        }
    }
    Ok(o)
}

enum Input {
    Command(Map<String, Value>),
    Malformed(String),
    Eof,
}

struct Player {
    segments: Vec<Segment>,
    cursor: usize,
    options: Options,
    written: u64,
    bad_line_done: bool,
    /// Dialog requests written and not answered yet, and when each times out.
    open_dialogs: Vec<(String, Option<Instant>)>,
    /// Ids of dialogs that closed without an answer.
    gone_dialogs: Vec<String>,
    /// The live id for each recorded command id. An answer can come later,
    /// after other commands.
    ids: HashMap<String, Option<String>>,
    stdout: std::io::Stdout,
}

impl Player {
    fn write_record(&mut self, record: &Value) {
        if record["type"] == "extension_ui_request"
            && matches!(
                record["method"].as_str(),
                Some("select" | "confirm" | "input" | "editor")
            )
            && let Some(id) = record["id"].as_str()
        {
            let timeout = record["timeout"].as_u64().map(Duration::from_millis);
            self.open_dialogs
                .push((id.to_owned(), timeout.map(|t| Instant::now() + t)));
        }
        if record["statusKey"] == DIALOGS_KEY {
            let closed = self.open_dialogs.drain(..).map(|(id, _)| id);
            self.gone_dialogs.extend(closed);
        }
        let mut out = self.stdout.lock();
        let _ = writeln!(out, "{}", serde_json::to_string(record).unwrap());
        let _ = out.flush();
        drop(out);
        self.written += 1;
        if let Some(n) = self.options.bad_line_after
            && !self.bad_line_done
            && self.written >= n
        {
            self.bad_line_done = true;
            let mut out = self.stdout.lock();
            let _ = writeln!(out, "this line is not JSON {{");
            let _ = out.flush();
        }
        self.maybe_crash();
    }

    fn maybe_crash(&self) {
        let Some(n) = self.options.crash_after else {
            return;
        };
        if self.written < n {
            return;
        }
        if let Some(file) = &self.options.crash_while
            && !file.exists()
        {
            return;
        }
        if let Some(marker) = &self.options.crash_once {
            if marker.exists() {
                return;
            }
            let _ = std::fs::write(marker, b"crashed\n");
        }
        eprintln!("fake-pi: crashing after {} records, as asked", self.written);
        std::process::exit(self.options.exit_code);
    }

    /// Finds the next segment answering a command of this type.
    fn find(&mut self, kind: &str) -> Option<Segment> {
        let matches = |s: &Segment| s.command.get("type").and_then(Value::as_str) == Some(kind);
        if let Some(i) = self.segments[self.cursor..].iter().position(matches) {
            let i = self.cursor + i;
            self.cursor = i + 1;
            return Some(self.segments[i].clone());
        }
        if self.options.looping
            && kind != "extension_ui_response"
            && let Some(i) = self.segments.iter().position(matches)
        {
            self.cursor = i + 1;
            return Some(self.segments[i].clone());
        }
        None
    }

    /// Writes a segment's output with the recorded delays, giving Pi's
    /// response the live command id.
    fn play(&mut self, segment: Segment, live_id: Option<&str>) {
        let recorded_id = segment
            .command
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if let Some(id) = recorded_id {
            self.ids.insert(id, live_id.map(str::to_owned));
        }
        for (delay, output) in segment.output {
            if self.options.speed > 0.0 && delay > 0 {
                thread::sleep(Duration::from_secs_f64(
                    delay as f64 * self.options.speed / 1000.0,
                ));
            }
            match output {
                Output::Record(record) => {
                    let recorded = record["id"].as_str().map(str::to_owned);
                    let record = match recorded.as_ref().and_then(|id| self.ids.get(id)) {
                        Some(live) => rewrite_id(record, recorded.as_deref(), live.as_deref()),
                        None => record,
                    };
                    self.write_record(&record);
                }
                Output::Stderr(line) => eprintln!("{line}"),
            }
        }
    }

    fn handle(&mut self, command: Map<String, Value>) {
        let kind = command
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let live_id = command.get("id").and_then(Value::as_str).map(str::to_owned);
        if kind == "extension_ui_response" {
            let now = Instant::now();
            let timed_out = |d: &mut (String, Option<Instant>)| d.1.is_some_and(|at| at <= now);
            let timed_out = self.open_dialogs.extract_if(.., timed_out);
            self.gone_dialogs.extend(timed_out.map(|(id, _)| id));
            let id = live_id.as_deref().unwrap_or_default();
            if command.get("cancelled") == Some(&json!(true))
                && self.gone_dialogs.iter().any(|d| d == id)
            {
                return;
            }
            let open: Vec<String> = self.open_dialogs.iter().map(|d| d.0.clone()).collect();
            let segment = self.find(&kind);
            if let Some(why) =
                answer_mismatch(&command, segment.as_ref().map(|s| &s.command), &open)
            {
                eprintln!("fake-pi: wrong dialog answer: {why}");
                std::process::exit(EXIT_WRONG_ANSWER);
            }
            self.open_dialogs.retain(|d| d.0 != id);
            self.play(segment.expect("checked above"), None);
            return;
        }
        if kind == "prompt"
            && let Some(file) = &self.options.die_with_prompt
            && file.exists()
        {
            eprintln!("fake-pi: dying with a prompt, as asked");
            std::process::exit(self.options.exit_code);
        }
        if let Some(segment) = self.find(&kind) {
            self.play(segment, live_id.as_deref());
            return;
        }
        let mut response = json!({"type": "response", "command": kind});
        if let Some(id) = &live_id {
            response["id"] = json!(id);
        }
        if kind == "get_state" {
            response["success"] = json!(true);
            response["data"] = json!({"isStreaming": false, "isCompacting": false, "messageCount": 0, "pendingMessageCount": 0});
        } else {
            response["success"] = json!(false);
            response["error"] = json!(format!("fake-pi: the recording has no answer for {kind}"));
        }
        self.write_record(&response);
    }
}

fn main() {
    if env("FAKE_PI_OF_FOLDER").is_some()
        && let Err(e) = obey_folder()
    {
        eprintln!("fake-pi: FAKE_PI_OF_FOLDER: {e}");
        std::process::exit(2);
    }
    let options = match parse_options() {
        Ok(o) => o,
        Err(e) => {
            eprintln!("fake-pi: {e}");
            std::process::exit(2);
        }
    };
    let recording = match Recording::load(&options.recording) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("fake-pi: {e}");
            std::process::exit(2);
        }
    };
    if options.print_version {
        println!("{}", recording.pi_version);
        return;
    }

    let mut player = Player {
        segments: recording.segments(),
        cursor: 0,
        options,
        written: 0,
        bad_line_done: false,
        open_dialogs: Vec::new(),
        gone_dialogs: Vec::new(),
        ids: HashMap::new(),
        stdout: std::io::stdout(),
    };
    player.maybe_crash(); // --crash-after 0 crashes at start.
    if let Some(file) = &player.options.deaf_while
        && file.exists()
    {
        play_deaf(file);
    }

    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        // Split on LF only, like Pi; strip a trailing CR.
        let mut reader = BufReader::new(std::io::stdin().lock());
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            while matches!(buf.last(), Some(b'\n' | b'\r')) {
                buf.pop();
            }
            if buf.is_empty() {
                continue;
            }
            let input = match serde_json::from_slice::<Value>(&buf) {
                Ok(Value::Object(map)) => Input::Command(map),
                Ok(_) => Input::Malformed("expected a JSON object".into()),
                Err(e) => Input::Malformed(e.to_string()),
            };
            if tx.send(input).is_err() {
                return;
            }
        }
        let _ = tx.send(Input::Eof);
    });

    while let Ok(input) = rx.recv() {
        match input {
            Input::Command(cmd) => player.handle(cmd),
            Input::Malformed(err) => player.write_record(
                &json!({"type":"response","command":"parse","success":false,"error":format!("Failed to parse command: {err}")}),
            ),
            Input::Eof => break,
        }
    }
    // Real Pi takes a while to shut down after its stdin closes.
    if player.options.exit_delay_ms > 0 {
        thread::sleep(Duration::from_millis(player.options.exit_delay_ms));
    }
}

/// A Pi that stopped reading: its stdin is closed, so a host's write fails
/// (EPIPE) and nothing at all reaches it. It exits after two seconds, so the
/// host starts a new one.
fn play_deaf(file: &std::path::Path) -> ! {
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn close(fd: i32) -> i32;
        }
        // SAFETY: closes this process's own stdin, which nothing else uses.
        unsafe {
            close(0);
        }
    }
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetStdHandle(which: u32) -> *mut std::ffi::c_void;
            fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
        }
        // SAFETY: closes this process's own stdin, which nothing else uses.
        unsafe {
            CloseHandle(GetStdHandle(-10_i32 as u32));
        }
    }
    eprintln!("fake-pi: not reading stdin, as asked");
    // Tells a test that writes to this Pi now fail.
    let mut closed = file.as_os_str().to_owned();
    closed.push(".closed");
    let _ = std::fs::write(closed, b"");
    thread::sleep(Duration::from_secs(2));
    std::process::exit(1);
}
