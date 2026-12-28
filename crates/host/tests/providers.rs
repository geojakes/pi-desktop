//! Connecting model providers, with the real Pi: what counts here is what
//! ends up in Pi's own files, and that Pi in the terminal can use it.
//!
//! Needs `npm ci` in `protocol/recorder`. The providers are stand-ins on this
//! computer, and so is the Keychain, but for the tests that are ignored.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use host_conformance::scratch_dir;
use pi_platform::files::canonical;
use pi_session::{
    Host, Intent, Message, Providers, ProvidersClient, ProvidersUpdate, Purpose, Room,
    SessionClient, SignIns, Starter, Step, Trouble, TroubleKind, Update, When, describe, now_ms,
};
use pi_session_protocol::{
    CreateSession, ProviderAsk, ProviderAskKind, ProviderFrom, ProviderState,
    ProvidersClientMessage, Status,
};
use serde_json::{Value, json};

#[path = "common/os.rs"]
mod os;

const PATIENCE: Duration = Duration::from_secs(60);

/// Has Pi's calls to `https://host/path` go to `/host/path` of the stand-in,
/// so that nothing here reaches a real provider. With the file `hurry`, the 15
/// minutes for a sign-in are over at once.
const REDIRECT: &str = r#"
import { existsSync } from "node:fs";
const timeout = AbortSignal.timeout.bind(AbortSignal);
AbortSignal.timeout = (ms) =>
    timeout(ms === 15 * 60_000 && existsSync(`${process.env.HOME}/../hurry`) ? 1_500 : ms);
let real = globalThis.fetch;
const redirected = (what, options) => {
    const url = new URL(what instanceof Request ? what.url : what);
    if (url.protocol === "https:") {
        const there = `${process.env.STAND_IN}/${url.host}${url.pathname}${url.search}`;
        return real(there, what instanceof Request ? { ...what, ...options } : options);
    }
    return real(what, options);
};
Object.defineProperty(globalThis, "fetch", {
    configurable: true,
    get: () => redirected,
    set: (next) => { if (next !== redirected) real = next; },
});
"#;

/// Answers for the servers that people sign in to with an account. The files
/// `entered` and `denied` say what the user did on the page of the code.
fn account_server(path: &str, asked: &str, dir: &Path) -> (u16, Value) {
    let has = |part: &str| asked.split('&').any(|p| p == part);
    let models = json!([
        {"id": "gpt-5.3-codex", "model_picker_enabled": true, "capabilities": {"type": "chat"}},
    ]);
    let token = "tid=secret-copilot;proxy-ep=proxy.individual.githubcopilot.com;";
    match path {
        "/auth.openai.com/api/accounts/oauth/token" if has("code=good") => {
            let answer = json!({"access_token": "secret-access", "refresh_token": "secret-refresh",
                "id_token": "secret-id", "expires_in": 3600,
                "scope": "openid chatgpt.tokens.use.direct"});
            (200, answer)
        }
        "/auth.openai.com/api/accounts/oauth/token" if has("code=odd") => {
            (500, json!({"access_token": "secret-odd"}))
        }
        "/auth.openai.com/api/accounts/oauth/token" => (400, json!({"error": "invalid_grant"})),
        "/github.com/login/device/code" => {
            let answer = json!({"device_code": "secret-device", "user_code": "ABCD-1234",
                "verification_uri": "https://github.com/login/device",
                "interval": 1, "expires_in": 900});
            (200, answer)
        }
        "/github.com/login/oauth/access_token" if dir.join("denied").exists() => {
            (200, json!({"error": "access_denied"}))
        }
        "/github.com/login/oauth/access_token" if dir.join("entered").exists() => {
            (200, json!({"access_token": "secret-github"}))
        }
        "/github.com/login/oauth/access_token" => (200, json!({"error": "authorization_pending"})),
        "/api.github.com/copilot_internal/v2/token" => (
            200,
            json!({"token": token, "expires_at": 4_000_000_000_u64}),
        ),
        "/api.individual.githubcopilot.com/models" => (200, json!({"data": models})),
        _ => (404, json!({"error": {"message": "Not here."}})),
    }
}

/// Answers like Anthropic. What it says depends on the key.
fn stand_in(stream: TcpStream, dir: &Path) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let (mut key, mut length) = (String::new(), 0);
    let mut first = String::new();
    reader.read_line(&mut first)?;
    let path = first.split([' ', '?']).nth(1).unwrap_or_default();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let Some((name, value)) = line.trim().split_once(": ") else {
            if line.trim().is_empty() {
                break;
            }
            continue;
        };
        match name.to_lowercase().as_str() {
            "x-api-key" => key = value.to_owned(),
            "content-length" => length = value.parse().unwrap_or(0),
            _ => {}
        }
    }
    let mut asked = String::new();
    reader.take(length).read_to_string(&mut asked)?;
    if !path.starts_with("/v1/") {
        let (status, body) = account_server(path, &asked, dir);
        return answer(&stream, status, "application/json", &body.to_string());
    }
    let wants_tool = asked.contains("use a tool") && !asked.contains("tool_result");
    let error = |kind: &str, message: &str| {
        json!({"type": "error", "error": {"type": kind, "message": message}}).to_string()
    };
    let (status, body) = match key.split('-').next().unwrap_or_default() {
        "good" => (200, String::new()),
        "poor" => {
            let why = "Your credit balance is too low to access the Anthropic API.";
            (400, error("invalid_request_error", why))
        }
        "broken" => (500, error("api_error", "Something broke.")),
        "slow" => {
            std::thread::sleep(PATIENCE);
            return Ok(());
        }
        _ => {
            let why = format!("invalid x-api-key {key}");
            (401, error("authentication_error", &why))
        }
    };
    let (kind, body) = if status == 200 {
        let (block, delta, stop) = if wants_tool {
            let input = json!({"command": "sleep 3; echo the tool ran"}).to_string();
            (
                json!({"type": "tool_use", "id": "t1", "name": "bash", "input": {}}),
                json!({"type": "input_json_delta", "partial_json": input}),
                "tool_use",
            )
        } else {
            (
                json!({"type": "text", "text": ""}),
                json!({"type": "text_delta", "text": "Hi from the stand-in."}),
                "end_turn",
            )
        };
        let events = [
            json!({"type": "message_start", "message": {"id": "m", "type": "message",
                "role": "assistant", "model": "x", "content": [], "stop_reason": null,
                "stop_sequence": null, "usage": {"input_tokens": 1, "output_tokens": 1}}}),
            json!({"type": "content_block_start", "index": 0,
                "content_block": block}),
            json!({"type": "content_block_delta", "index": 0, "delta": delta}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "message_delta", "usage": {"output_tokens": 5},
                "delta": {"stop_reason": stop, "stop_sequence": null}}),
            json!({"type": "message_stop"}),
        ];
        let events =
            events.map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()));
        ("text/event-stream", events.concat())
    } else {
        ("application/json", body)
    };
    answer(&stream, status, kind, &body)
}

fn answer(mut stream: &TcpStream, status: u16, kind: &str, body: &str) -> std::io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status} X\r\ncontent-type: {kind}\r\ncontent-length: {}\r\n\
         connection: close\r\n\r\n{body}",
        body.len()
    )
}

#[cfg(unix)]
/// Does what macOS's `security` does for the commands used here. Notes its
/// arguments, as another program could see them.
const SECURITY: &str = include_str!("common/security.py");

/// A user with Pi, and nobody signed in.
struct Desk {
    dir: PathBuf,
    starter: Starter,
}

impl Desk {
    fn new(keychain: bool) -> Self {
        let dir = canonical(&scratch_dir()).unwrap();
        #[cfg(unix)]
        let tool = {
            let tool = dir.join("security");
            host_conformance::write_program(&tool, SECURITY);
            // Not given, macOS would use the real one.
            keychain.then_some(tool)
        };
        // Pi's own file has the keys there.
        #[cfg(windows)]
        let tool = (keychain && false).then(PathBuf::new);
        Self::with_tool(dir, tool)
    }

    fn with_tool(dir: PathBuf, tool: Option<PathBuf>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let provider = format!("http://{}", listener.local_addr().unwrap());
        let folder = dir.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                let folder = folder.clone();
                std::thread::spawn(move || stand_in(stream, &folder));
            }
        });
        for folder in ["agent", "user", "project"] {
            std::fs::create_dir(dir.join(folder)).unwrap();
        }
        let models = json!({"providers": {"anthropic": {"baseUrl": provider}}});
        std::fs::write(dir.join("agent/models.json"), models.to_string()).unwrap();
        std::fs::write(dir.join("variables"), "").unwrap();
        std::fs::write(dir.join("redirect.mjs"), REDIRECT).unwrap();

        let modules = "../../protocol/recorder/node_modules/@earendil-works/pi-coding-agent";
        let cli = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(modules)
            .join("dist/cli.js");
        assert!(cli.exists(), "run `npm ci` in protocol/recorder first");
        let pi = pi(&dir, &cli, &provider);
        let mut serve_args = vec!["--pi-bin".into(), pi.display().to_string()];
        if let Some(tool) = tool {
            serve_args.extend(["--security-tool".into(), tool.display().to_string()]);
        }
        let starter = Starter {
            pi_host: env!("CARGO_BIN_EXE_pi-host").into(),
            home: dir.join("home"),
            launch_agent: None,
            serve_args,
        };
        Self { dir, starter }
    }

    /// What runs Pi in the terminal.
    fn pi(&self) -> PathBuf {
        self.dir.join(if cfg!(windows) { "pi.cmd" } else { "pi" })
    }

    fn host(&self) -> Host {
        Host::start(self.starter.clone()).unwrap()
    }

    fn read(&self, file: &str) -> Value {
        let text = std::fs::read(self.dir.join(file)).unwrap_or_default();
        serde_json::from_slice(&text).unwrap_or(Value::Null)
    }

    fn write_auth(&self, auth: &Value) {
        std::fs::write(self.dir.join("agent/auth.json"), auth.to_string()).unwrap();
    }

    fn auth(&self) -> Value {
        self.read("agent/auth.json")
    }

    /// The keys in the Keychain, or, on Windows, in Pi's own file.
    fn kept(&self) -> Vec<String> {
        if cfg!(windows) {
            let auth = self.auth();
            let all = auth.as_object().into_iter().flat_map(|all| all.values());
            let keys = all.filter_map(|one| one["key"].as_str());
            return keys.map(str::to_owned).collect();
        }
        let items = self.read("keychain.json");
        let items = items.as_object().cloned().unwrap_or_default();
        items.values().map(|v| v.as_str().unwrap().into()).collect()
    }

    /// The key that Pi in the terminal would use.
    fn terminal_key(&self) -> String {
        self.terminal_says("print-api-key", "anthropic")
    }

    fn terminal_says(&self, command: &str, provider: &str) -> String {
        let out = Command::new(self.pi())
            .args(["auth", command, "--provider", provider])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    /// The Pis that run for the providers.
    fn helpers(&self) -> usize {
        let started = std::fs::read_to_string(self.dir.join("pis.log")).unwrap();
        let mine = started.lines().filter(|l| l.contains("providers.ts"));
        mine.filter(|l| os::alive(l.split(' ').next().unwrap()))
            .count()
    }

    /// Every file of the test but Pi's own and the Keychain.
    fn everything_written(&self) -> String {
        fn read(dir: &Path, all: &mut Vec<u8>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    read(&path, all);
                } else if !path.ends_with("keychain.json") {
                    all.extend(std::fs::read(&path).unwrap_or_default());
                }
            }
        }
        let mut all = Vec::new();
        read(&self.dir, &mut all);
        String::from_utf8_lossy(&all).into_owned()
    }

    fn stop(&self) {
        os::ask_to_stop(&self.starter.home);
        wait_until("the host is gone", || {
            !self.starter.home.join("host.sock").exists()
        });
    }
}

/// The real Pi, with this provider and none of the developer's own keys.
#[cfg(unix)]
fn pi(dir: &Path, cli: &Path, provider: &str) -> PathBuf {
    let script = format!(
        "#!/bin/sh\necho \"$$ $*\" >> '{dir}/pis.log'\nexec env -i PATH=\"$PATH\" HOME='{dir}/user' PI_OFFLINE=1 \
         PI_CODING_AGENT_DIR='{dir}/agent' STAND_IN='{provider}' \
         NODE_OPTIONS='--import={dir}/redirect.mjs' \
         ${{PI_HOST_SECURITY_TOOL:+PI_HOST_SECURITY_TOOL=\"$PI_HOST_SECURITY_TOOL\"}} \
         $(cat '{dir}/variables') node '{cli}' \"$@\"\n",
        dir = dir.display(),
        cli = cli.display()
    );
    let pi = dir.join("pi");
    host_conformance::write_program(&pi, &script);
    pi
}

#[cfg(windows)]
fn pi(dir: &Path, cli: &Path, provider: &str) -> PathBuf {
    let user = dir.join("user").display().to_string();
    let agent = dir.join("agent").display().to_string();
    let env = [
        ("USERPROFILE", user.clone()),
        ("HOME", user),
        ("PI_OFFLINE", "1".into()),
        ("PI_CODING_AGENT_DIR", agent),
        ("STAND_IN", provider.into()),
    ];
    let first = format!(
        "for (const v of readFileSync({}, 'utf8').split(/\\s+/).filter(Boolean)) {{\n\
           const at = v.indexOf('=');\n\
           process.env[v.slice(0, at)] = v.slice(at + 1);\n\
         }}\n\
         await import(pathToFileURL({}));",
        json!(dir.join("variables")),
        json!(dir.join("redirect.mjs"))
    );
    os::npm_pi(dir, cli, &env, &first)
}

impl Drop for Desk {
    fn drop(&mut self) {
        if self.starter.home.join("host.sock").exists() {
            self.stop();
        }
        if std::thread::panicking() {
            let log = std::fs::read_to_string(self.starter.log());
            eprintln!("--- pi-host.log\n{}", log.unwrap_or_default());
        } else {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The providers as a window shows them.
struct Screen {
    client: ProvidersClient,
    updates: Receiver<ProvidersUpdate>,
    shown: Providers,
    /// The provider that everything is done with.
    id: &'static str,
    /// What the browser was told to show.
    opened: Vec<String>,
}

impl Screen {
    fn open(host: &Host) -> Self {
        Self::open_for(host, Purpose::Browse)
    }

    fn open_for(host: &Host, purpose: Purpose) -> Self {
        let (tx, updates) = channel();
        let client = ProvidersClient::connect(host, move |u| drop(tx.send(u))).unwrap();
        let mut screen = Self {
            client,
            updates,
            shown: Providers::new(purpose),
            id: "anthropic",
            opened: Vec::new(),
        };
        screen.wait("the list", |s| s.list.is_some());
        screen
    }

    fn wait(&mut self, what: &str, done: impl Fn(&Providers) -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !done(&self.shown) {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.updates.recv_timeout(left) {
                Ok(update) => {
                    let effect = self.shown.apply(update);
                    self.opened.extend(effect.open);
                    if let Some(message) = effect.send {
                        self.client.send(&message);
                    }
                }
                Err(e) => panic!("waiting for {what}: {e}: {:?}", self.shown.step),
            }
        }
    }

    fn send(&mut self, message: Option<ProvidersClientMessage>) {
        self.client.send(&message.expect("something to send"));
    }

    /// Up to the first question.
    fn begin(&mut self, intent: Intent) -> ProviderAsk {
        let first = self.shown.want(self.id, intent);
        let message = first.or_else(|| self.shown.confirm());
        self.send(message);
        self.wait("the question", |s| {
            matches!(&s.step, Some((_, Step::Ask(_))))
        });
        match &self.shown.step {
            Some((_, Step::Ask(ask))) => ask.clone(),
            _ => unreachable!(),
        }
    }

    /// Up to where the host has the key.
    fn give(&mut self, key: &str) {
        let ask = self.begin(Intent::Connect);
        // The host does not count on the window to leave out an empty one.
        let raw = json!({"answer": {"id": ask.id, "value": key}});
        let answer = self.shown.answer(key);
        self.send(answer.or_else(|| serde_json::from_value(raw).ok()));
    }

    fn cancel(&mut self) {
        let cancel = self.shown.cancel();
        self.send(cancel);
        self.wait("the end", |s| s.step.is_none());
        assert_eq!(self.shown.note, None);
    }

    /// Returns what the user is told, and whether that is a problem.
    fn connect(&mut self, key: &str) -> (String, bool) {
        self.give(key);
        self.finish()
    }

    fn sign_out(&mut self) -> (String, bool) {
        assert_eq!(self.shown.want(self.id, Intent::Disconnect), None);
        let message = self.shown.confirm();
        self.send(message);
        self.finish()
    }

    fn finish(&mut self) -> (String, bool) {
        self.wait("the result", |s| s.step.is_none());
        assert_eq!(self.shown.problem, None);
        let (id, note) = self.shown.note.clone().expect("a result");
        assert_eq!(id, self.id);
        (note.text, note.is_problem)
    }

    fn remedy(&self, trouble: &Trouble) -> &'static str {
        let mut sign_ins = SignIns::default();
        sign_ins.take_in(self.shown.list.as_ref().unwrap(), now_ms());
        sign_ins.remedy(trouble)
    }

    fn state(&self) -> String {
        describe(self.shown.get(self.id).unwrap())
    }
}

// About the Keychain.
#[cfg(unix)]
#[test]
fn a_key_from_the_app_works_in_pi_everywhere() {
    let desk = Desk::new(true);
    let others = json!({"mistral": {"type": "api_key", "key": "$SOMETHING"}});
    desk.write_auth(&others);
    let host = desk.host();
    let mut screen = Screen::open(&host);
    let (first, _) = screen.shown.sorted();
    let first: Vec<_> = first.iter().map(|p| p.name.as_str()).take(3).collect();
    assert_eq!(first, ["Anthropic", "OpenAI", "OpenAI Codex"]);
    assert_eq!(screen.state(), "Not connected");
    assert!(!screen.shown.get("amazon-bedrock").unwrap().takes_key);

    let key = "good-'\"\\$HOME!`x`";
    assert_eq!(
        screen.connect(key),
        ("Anthropic is connected.".into(), false)
    );
    assert_eq!(screen.state(), "Connected with an API key");
    let auth = desk.auth();
    assert_eq!(auth["mistral"], others["mistral"]);
    let command = auth["anthropic"]["key"].as_str().unwrap();
    assert!(
        command.starts_with('!') && command.ends_with(" -w"),
        "{command}"
    );
    assert_eq!(desk.kept(), [key]);

    // A chat, in a session that ran before there was a key.
    drop(screen);
    wait_until("the helper is gone", || desk.helpers() == 0);
    let hex: String = key.bytes().map(|b| format!("{b:02x}")).collect();
    let written = desk.everything_written();
    assert!(!written.contains(key) && !written.contains(&hex));

    // Another one takes its place, and the first is not left behind.
    let mut screen = Screen::open(&host);
    assert_eq!(screen.shown.want("anthropic", Intent::Connect), None);
    assert!(matches!(
        screen.shown.step,
        Some((_, Step::Confirm(Intent::Connect)))
    ));
    screen.shown.cancel();
    assert!(!screen.connect("good-2").1);
    assert_eq!(desk.kept(), ["good-2"]);
    assert_ne!(desk.auth()["anthropic"]["key"], *command);

    // Pi in the terminal does not need the app.
    drop(screen);
    desk.stop();
    assert_eq!(desk.terminal_key(), "good-2");

    let mut screen = Screen::open(&desk.host());
    let done = screen.sign_out();
    assert_eq!(done, ("Signed out of Anthropic.".into(), false));
    assert_eq!(screen.state(), "Not connected");
    assert_eq!(desk.auth(), others);
    assert!(desk.kept().is_empty());
    assert!(!desk.dir.join("deleted-in-use").exists());
}

// About the Keychain.
#[cfg(unix)]
#[test]
fn a_key_that_could_not_be_deleted_is_not_forgotten() {
    let desk = Desk::new(true);
    let host = desk.host();
    let locked = desk.dir.join("locked");
    let mut screen = Screen::open(&host);
    assert!(!screen.connect("good-1").1);
    std::fs::write(&locked, "").unwrap();
    let (text, problem) = screen.sign_out();
    assert!(problem && text.starts_with("Signed out of Anthropic."));
    assert!(text.contains("still in your Keychain"), "{text}");
    assert!(text.contains("“Pi Desktop: Anthropic”, account “anthropic."));
    assert_eq!(desk.auth(), json!({}));
    assert_eq!(desk.kept(), ["good-1"]);

    std::fs::remove_file(&locked).unwrap();
    drop(screen);

    // macOS asks the user to unlock it, and the tool waits for that.
    let asks = desk.dir.join("asks");
    std::fs::write(&asks, "").unwrap();
    let waiting = || {
        let ps = Command::new("ps").args(["-axo", "args="]).output().unwrap();
        let tool = format!("{}/security delete", desk.dir.display());
        String::from_utf8_lossy(&ps.stdout).contains(&tool)
    };
    let mut screen = Screen::open(&host);
    wait_until("it asks", waiting);
    let begun = Instant::now();
    assert!(screen.connect("bad").0.contains("did not accept this key"));
    assert!(begun.elapsed() < Duration::from_secs(30), "nobody waits");
    assert!(waiting());
    drop(screen);
    wait_until("no tool is left", || !waiting());
    std::fs::remove_file(&asks).unwrap();

    let mut screen = Screen::open(&host);
    wait_until("the key is deleted", || desk.kept().is_empty());
    // The one in use stays, of course.
    assert!(!screen.connect("good-2").1);
    drop(screen);
    let screen = Screen::open(&host);
    drop(screen);
    wait_until("the helper is gone", || desk.helpers() == 0);
    assert_eq!(desk.kept(), ["good-2"]);
    assert_eq!(desk.terminal_key(), "good-2");
}

// About the Keychain.
#[cfg(unix)]
#[test]
fn closing_while_a_key_is_saved_leaves_one_that_works() {
    let desk = Desk::new(true);
    let host = desk.host();
    let mut screen = Screen::open(&host);
    assert!(!screen.connect("good-1").1);
    let slow = desk.dir.join("slow");
    std::fs::write(&slow, "").unwrap();
    let writes = || {
        let log = std::fs::read_to_string(desk.dir.join("security.log")).unwrap();
        log.lines().filter(|l| *l == "[\"-i\"]").count()
    };
    screen.give("good-2");
    wait_until("the write", || writes() == 2);
    drop(screen);
    wait_until("the helper is gone", || desk.helpers() == 0);
    std::fs::remove_file(&slow).unwrap();
    // Nothing else goes on after it.
    std::thread::sleep(Duration::from_secs(3));
    let kept = desk.kept();
    assert_eq!(kept, [desk.terminal_key()]);
    assert_eq!(kept, ["good-2"], "it was not interrupted");
}

#[test]
fn only_a_key_that_the_provider_refuses_is_not_saved() {
    let desk = Desk::new(true);
    let host = desk.host();
    let mut screen = Screen::open(&host);
    let (text, problem) = screen.connect("wrong-1");
    assert!(
        problem && text.contains("did not accept this key"),
        "{text}"
    );
    assert!(!text.contains("wrong-1"), "{text}");
    assert_eq!(desk.auth()["anthropic"], Value::Null);
    assert!(desk.kept().is_empty());

    let (text, problem) = screen.connect("poor-1");
    assert!(problem && text.contains("can't pay"), "{text}");
    assert!(text.ends_with("pay: Your credit balance is too low to access the Anthropic API."));
    assert_eq!(desk.kept(), ["poor-1"]);
    let (text, problem) = screen.connect("broken-1");
    assert!(problem && text.contains("could not be checked"), "{text}");
    assert_eq!(desk.kept(), ["broken-1"]);

    // What was there stays when the next one is refused, or is no key.
    let before = desk.auth();
    assert!(screen.connect("wrong-2").1);
    for typed in [
        "",
        "two words",
        "good-1\ndelete-generic-password",
        "good-\u{e9}",
    ] {
        let (text, problem) = screen.connect(typed);
        assert!(problem && text.contains("not a key"), "{typed:?}: {text}");
    }
    assert_eq!(desk.auth(), before);
    assert_eq!(desk.kept(), ["broken-1"]);
}

#[test]
fn stopping_halfway_changes_nothing_and_leaves_nothing_running() {
    let desk = Desk::new(true);
    let host = desk.host();
    let mut screen = Screen::open(&host);
    assert!(!screen.connect("good-1").1);
    let before = desk.auth();

    screen.give("slow-1");
    screen.wait(
        "the check",
        |s| matches!(&s.step, Some((_, Step::Busy(what))) if what.contains("with Anthropic")),
    );
    screen.cancel();
    assert_eq!(screen.state(), "Connected with an API key");

    // The window closes instead.
    screen.give("slow-2");
    screen.wait(
        "the check",
        |s| matches!(&s.step, Some((_, Step::Busy(what))) if what.contains("with Anthropic")),
    );
    assert_eq!(desk.helpers(), 1);
    let closed = Instant::now();
    drop(screen);
    wait_until("the helper is gone", || desk.helpers() == 0);
    assert!(closed.elapsed() < Duration::from_secs(20), "it was killed");
    assert_eq!(desk.auth(), before);
    assert_eq!(desk.kept(), ["good-1"]);
}

const CALLBACK: &str = "127.0.0.1:1455";

/// Where the provider sends the browser back to, for this sign-in.
fn way_back(authorize: &str, code: &str) -> String {
    let state = authorize
        .split(['?', '&'])
        .find(|p| p.starts_with("state="));
    let state = state.expect("a state");
    format!("/auth/callback?code={code}&client_id=c1&{state}")
}

/// Returns the page that the user sees at the end.
fn browse(path: &str) -> String {
    let mut stream = TcpStream::connect(CALLBACK).unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nhost: x\r\nconnection: close\r\n\r\n"
    )
    .unwrap();
    let mut page = String::new();
    let _ = stream.read_to_string(&mut page);
    page
}

// One test, because this sign-in always uses the same port.
#[test]
fn an_account_signs_in_through_the_browser() {
    let desk = Desk::new(true);
    let host = desk.host();
    let mut screen = Screen::open(&host);
    screen.id = "openai";
    // The stand-in has no such models, so this key is saved without a check.
    let (text, _) = screen.connect("some-key");
    assert!(text.contains("could not be checked"), "{text}");
    assert_eq!(desk.kept(), ["some-key"]);
    let with_key = desk.auth();

    // Not finished, in different ways: the key stays.
    let ask = screen.begin(Intent::SignIn);
    assert_eq!(ask.kind, ProviderAskKind::Code);
    let page = screen.opened.pop().expect("a page");
    let start = "https://auth.openai.com/api/accounts/authorize?";
    assert!(page.starts_with(start), "{page}");
    assert!(browse("/auth/callback?code=good&client_id=c1&state=x").contains("mismatch"));
    screen.cancel();
    wait_until("the port is free", || TcpStream::connect(CALLBACK).is_err());
    for (code, why) in [("late", "invalid_grant"), ("odd", "(500)")] {
        screen.begin(Intent::SignIn);
        browse(&way_back(&screen.opened.pop().unwrap(), code));
        let (text, problem) = screen.finish();
        assert!(problem && text.contains(why), "{text}");
        assert!(!text.contains("secret"), "{text}");
    }
    std::fs::write(desk.dir.join("hurry"), "").unwrap();
    screen.begin(Intent::SignIn);
    let (text, problem) = screen.finish();
    assert!(problem && text.contains("took too long"), "{text}");
    std::fs::remove_file(desk.dir.join("hurry")).unwrap();
    wait_until("the port is free", || TcpStream::connect(CALLBACK).is_err());
    let other = TcpListener::bind(CALLBACK).unwrap();
    let message = screen.shown.want("openai", Intent::SignIn);
    assert_eq!(message, None);
    let message = screen.shown.confirm();
    screen.send(message);
    let (text, problem) = screen.finish();
    assert!(problem && text.contains("Port 1455 is in use"), "{text}");
    drop(other);
    assert_eq!(desk.auth(), with_key);
    assert_eq!(desk.kept(), ["some-key"]);

    screen.begin(Intent::SignIn);
    browse(&way_back(&screen.opened.pop().unwrap(), "good"));
    assert_eq!(screen.finish(), ("OpenAI is connected.".into(), false));
    assert_eq!(screen.state(), "Signed in with an account");
    assert_eq!(desk.auth()["openai"]["type"], "oauth");
    assert!(desk.kept().is_empty(), "the key is of no more use");
    assert_eq!(
        desk.terminal_says("print-bearer-token", "openai"),
        "secret-access"
    );

    // Another Pi renews its token, or signs out, while the browser is open.
    let mut renewed = desk.auth();
    renewed["openai"]["access"] = json!("renewed");
    for other in [renewed, json!({})] {
        let with_account = desk.auth();
        screen.begin(Intent::SignIn);
        desk.write_auth(&other);
        screen.cancel();
        assert_eq!(desk.auth(), other);
        desk.write_auth(&with_account);
        screen.wait("the account", |s| {
            s.get("openai").unwrap().from == Some(ProviderFrom::Account)
        });
        screen.begin(Intent::SignIn);
        desk.write_auth(&other);
        browse(&way_back(&screen.opened.pop().unwrap(), "late"));
        let (text, problem) = screen.finish();
        assert!(problem && text.contains("invalid_grant"), "{text}");
        assert_eq!(desk.auth(), other);
        desk.write_auth(&with_account);
        screen.wait("the account", |s| {
            s.get("openai").unwrap().from == Some(ProviderFrom::Account)
        });
    }

    // The window closes while the browser is open.
    let with_account = desk.auth();
    screen.begin(Intent::SignIn);
    drop(screen);
    wait_until("the helper is gone", || desk.helpers() == 0);
    assert!(TcpStream::connect(CALLBACK).is_err());
    assert_eq!(desk.auth(), with_account);

    let mut screen = Screen::open(&host);
    screen.id = "openai";
    assert_eq!(screen.sign_out().0, "Signed out of OpenAI.");
    assert_eq!(desk.auth(), json!({}));

    // The browser runs on another computer, or could not come back.
    screen.begin(Intent::SignIn);
    let address = way_back(&screen.opened.pop().unwrap(), "good");
    let answer = screen.shown.answer(&format!("http://{CALLBACK}{address}"));
    screen.send(answer);
    assert_eq!(screen.finish(), ("OpenAI is connected.".into(), false));
    // A key takes the place of the account.
    screen.connect("some-key");
    assert_eq!(desk.auth()["openai"]["type"], "api_key");
    assert_eq!(desk.terminal_says("print-api-key", "openai"), "some-key");
}

#[test]
fn an_account_signs_in_with_a_code() {
    let desk = Desk::new(true);
    let host = desk.host();
    let mut screen = Screen::open(&host);
    screen.id = "github-copilot";
    let start = |screen: &mut Screen| {
        // Whose GitHub: nothing means github.com.
        assert_eq!(screen.begin(Intent::SignIn).kind, ProviderAskKind::Text);
        let answer = screen.shown.answer("");
        screen.send(answer);
        screen.wait("the code", |s| s.page.is_some());
        let page = screen.shown.page.clone().unwrap();
        assert_eq!(page.url, "https://github.com/login/device");
        assert_eq!(page.code.as_deref(), Some("ABCD-1234"));
        assert!(screen.opened.is_empty(), "the code has to be read first");
    };
    start(&mut screen);
    screen.cancel();
    assert_eq!(screen.shown.page, None);

    std::fs::write(desk.dir.join("denied"), "").unwrap();
    start(&mut screen);
    let (text, problem) = screen.finish();
    assert!(problem && text.contains("access_denied"), "{text}");
    assert_eq!(desk.auth()["github-copilot"], Value::Null);
    std::fs::remove_file(desk.dir.join("denied")).unwrap();

    start(&mut screen);
    std::fs::write(desk.dir.join("entered"), "").unwrap();
    let done = screen.finish();
    assert_eq!(done, ("GitHub Copilot is connected.".into(), false));
    assert_eq!(screen.state(), "Signed in with an account");
    assert_eq!(desk.auth()["github-copilot"]["refresh"], "secret-github");
    assert!(
        desk.terminal_says("print-bearer-token", "github-copilot")
            .contains("secret-copilot")
    );
    let saved = &desk.auth()["github-copilot"]["availableModelIds"];
    assert_eq!(saved, &json!(["gpt-5.3-codex"]));
    // Without extensions: Pi 1.10.0 reads its models a second time in the
    // background for an extension that adds a provider, as its own for llama.cpp
    // does, and lists the models of every account until that is done.
    let models = Command::new(desk.pi())
        .args(["-ne", "--list-models"])
        .output()
        .unwrap();
    let models = String::from_utf8_lossy(&models.stdout).into_owned();
    assert!(models.contains("gpt-5.3-codex"), "{models}");
    assert_eq!(models.matches("github-copilot").count(), 1, "{models}");
    assert_eq!(screen.sign_out().0, "Signed out of GitHub Copilot.");
    assert_eq!(desk.auth(), json!({}));
}

/// Its terms do not allow it in other apps.
#[test]
fn anthropic_is_never_offered_with_an_account() {
    let desk = Desk::new(true);
    let host = desk.host();
    let mut screen = Screen::open(&host);
    let offers = |s: &Screen| s.shown.get("anthropic").unwrap().account_sign_in.clone();
    assert_eq!(offers(&screen), None);
    assert!(screen.shown.want("anthropic", Intent::Connect).is_some());
    // Whatever a window sends.
    let raw = json!({"connect": {"provider": "anthropic", "with": "account"}});
    screen.send(serde_json::from_value(raw).ok());
    let (text, problem) = screen.finish();
    assert!(
        problem && text.contains("no sign-in with an account"),
        "{text}"
    );

    // One from Pi in the terminal ends: the way on is a key.
    let account = json!({"type": "oauth", "access": "a", "refresh": "r", "expires": 1});
    desk.write_auth(&json!({"anthropic": account}));
    screen.wait("the account", |s| {
        s.get("anthropic").unwrap().from == Some(ProviderFrom::Account)
    });
    assert_eq!(offers(&screen), None);
    let trouble = Trouble {
        provider: "anthropic".into(),
        kind: TroubleKind::Expired,
        at: now_ms(),
    };
    assert_eq!(screen.remedy(&trouble), "Use an API key");
    assert_eq!(
        screen.connect("good-1"),
        ("Anthropic is connected.".into(), false)
    );
    assert_eq!(desk.terminal_key(), "good-1");
}

#[test]
fn a_refused_key_of_the_environment_is_replaced_by_a_saved_one() {
    let desk = Desk::new(true);
    std::fs::write(desk.dir.join("variables"), "ANTHROPIC_API_KEY=revoked-1").unwrap();
    let host = desk.host();
    let mut talk = Talk::new(&desk, &host);
    talk.say("one");
    talk.until("the refusal", |r| r.chat.trouble.is_some());
    let trouble = talk.room.chat.trouble.clone().unwrap();
    // What the button opens.
    let mut screen = Screen::open_for(&host, Purpose::Mend(trouble.clone()));
    assert_eq!(screen.remedy(&trouble), "Replace key");
    screen.wait("the question", |s| {
        matches!(&s.step, Some((_, Step::Ask(_))))
    });
    let answer = screen.shown.answer("good-1");
    screen.send(answer);
    assert_eq!(screen.finish(), ("Anthropic is connected.".into(), false));
    talk.room.carry_on();
    talk.until("the reply", |r| shows(r, "Hi from the stand-in."));
}

#[test]
fn what_terminal_pi_and_the_environment_say_is_shown() {
    let desk = Desk::new(true);
    std::fs::write(desk.dir.join("variables"), "ANTHROPIC_API_KEY=good-env").unwrap();
    let host = desk.host();
    let mut screen = Screen::open(&host);
    assert!(
        screen.state().contains("(ANTHROPIC_API_KEY)"),
        "{}",
        screen.state()
    );

    // Pi in the terminal signs in.
    desk.write_auth(
        &json!({"anthropic": {"type": "oauth", "access": "a", "refresh": "r",
        "expires": 9_999_999_999_999_u64}}),
    );
    screen.wait("the account", |s| {
        describe(s.get("anthropic").unwrap()) == "Signed in with an account"
    });
    let (text, problem) = screen.sign_out();
    assert!(!problem && text.contains("ANTHROPIC_API_KEY"), "{text}");
    assert_eq!(desk.auth(), json!({}));
}

// About the Keychain.
#[cfg(unix)]
#[test]
fn a_locked_keychain_is_a_reason_not_a_loss() {
    let desk = Desk::new(true);
    let host = desk.host();
    let mut screen = Screen::open(&host);
    assert!(!screen.connect("good-1").1);
    let before = desk.auth();
    std::fs::write(desk.dir.join("locked"), "").unwrap();
    let (text, problem) = screen.connect("good-2");
    assert!(problem && text.contains("Keychain"), "{text}");
    assert_eq!(desk.auth(), before);
    drop(screen);

    let mut screen = Screen::open(&host);
    let state = screen.shown.get("anthropic").unwrap().state;
    assert_eq!(state, ProviderState::Unreadable);
    assert!(screen.state().contains("could not be read"));
    std::fs::remove_file(desk.dir.join("locked")).unwrap();
    assert!(!screen.connect("good-3").1);
    assert_eq!(desk.kept(), ["good-3"]);
}

/// Elsewhere than on a Mac, Pi keeps the key itself.
#[test]
#[cfg(not(target_os = "macos"))]
fn without_a_keychain_the_key_is_in_pis_own_file() {
    let desk = Desk::new(false);
    let mut screen = Screen::open(&desk.host());
    // Pi would run a command and read a variable, if this were stored as it is.
    let mut changed = None;
    // The last one again: the provider may take it now, and did not before.
    for key in ["good-$HOME-${HOME}-$$", "good-1", "good-1"] {
        assert!(!screen.connect(key).1);
        assert_eq!(desk.terminal_key(), key);
        let before = changed;
        changed = screen.shown.get("anthropic").unwrap().changed_at;
        assert!(changed > before);
    }
    let file = desk.dir.join("agent/auth.json");
    #[cfg(unix)]
    {
        let mode = file.metadata().unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    #[cfg(windows)]
    assert!(file.exists());
}

/// A session as a window shows it.
struct Talk {
    room: Room,
    updates: Receiver<Update>,
}

impl Talk {
    fn new(desk: &Desk, host: &Host) -> Self {
        let request = json!({"key": "k", "workspace": {"folder": desk.dir.join("project")}});
        let request: CreateSession = serde_json::from_value(request).unwrap();
        let session = host.create(&request).unwrap().id.to_string();
        let (tx, updates) = channel::<Update>();
        let client = SessionClient::connect(host.clone(), &session, "test", move |u| {
            let _ = tx.send(u);
        });
        let room = Room::new(session, client);
        let mut talk = Self { room, updates };
        talk.until("Pi is there", |r| r.can_send());
        talk
    }

    fn until(&mut self, what: &str, done: impl Fn(&Room) -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !done(&self.room) {
            let left = deadline.saturating_duration_since(Instant::now());
            let update = self.updates.recv_timeout(left);
            let update = update.unwrap_or_else(|_| {
                let chat = &self.room.chat;
                let items = &chat.transcript.items;
                panic!(
                    "waiting: {what}. It is {:?}, {:?}, with {:?} and {items:#?}",
                    chat.status, chat.connection, chat.trouble
                )
            });
            self.room.apply([update]);
        }
    }

    fn say(&mut self, text: &str) {
        let message = Message {
            text: text.into(),
            pictures: Vec::new(),
        };
        self.room.send(message, When::Soon);
    }
}

fn shows(room: &Room, text: &str) -> bool {
    format!("{:?}", room.chat.transcript.items).contains(text)
}

fn has_a_model(room: &Room) -> bool {
    let model = room.chat.controls.model.as_ref();
    model.is_some_and(|m| m.provider == "anthropic")
}

#[test]
fn a_session_that_ran_before_can_use_the_new_key() {
    let desk = Desk::new(true);
    let host = desk.host();
    let mut talk = Talk::new(&desk, &host);
    talk.say("one");
    talk.until("no model", |r| r.chat.needs_model);

    let mut screen = Screen::open(&host);
    assert!(!screen.connect("good-1").1);
    // It is on the screen before the user has sent anything.
    talk.room.find_model();
    talk.until("the model", has_a_model);
    talk.say("two");
    talk.until("the reply", |r| shows(r, "Hi from the stand-in."));
    // For whoever signs out while the session works.
    let provider = host.sessions().unwrap()[0].provider.clone();
    assert_eq!(provider.as_deref(), Some("anthropic"));
}

#[test]
fn a_run_that_loses_its_sign_in_goes_on_after_the_next() {
    let desk = Desk::new(true);
    let host = desk.host();
    let mut screen = Screen::open(&host);
    assert!(!screen.connect("good-1").1);
    let mut talk = Talk::new(&desk, &host);
    talk.say("use a tool");
    talk.until("the tool", |r| shows(r, "Running"));
    let done = screen.sign_out();
    assert_eq!(done, ("Signed out of Anthropic.".into(), false));
    talk.until("the end", |r| r.chat.trouble.is_some());
    talk.until("Pi rests", |r| !r.chat.is_working());
    let trouble = talk.room.chat.trouble.clone().unwrap();
    assert_eq!(trouble.text(), "Signed out of Anthropic.");
    assert_eq!(screen.remedy(&trouble), "Sign in again");
    assert!(shows(&talk.room, "status: Done"));

    assert!(!screen.connect("good-2").1);
    assert_eq!(talk.room.chat.trouble, Some(trouble), "nothing is sent");
    talk.room.carry_on();
    talk.until("the reply", |r| shows(r, "Hi from the stand-in."));
    assert_eq!(talk.room.chat.trouble, None);

    // The provider takes the key back.
    desk.write_auth(&json!({"anthropic": {"type": "api_key", "key": "revoked-1"}}));
    talk.say("more");
    talk.until("the refusal", |r| r.chat.trouble.is_some());
    let trouble = talk.room.chat.trouble.as_ref().unwrap();
    screen.wait("the key", |s| {
        s.get("anthropic").unwrap().state == ProviderState::Connected
    });
    assert_eq!(screen.remedy(trouble), "Replace key");
    assert!(trouble.text().contains("invalid x-api-key"));
}

#[test]
fn signing_out_leaves_a_run_with_another_provider_alone() {
    let desk = Desk::new(true);
    let file = desk.dir.join("agent/models.json");
    let mut models: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let other = json!({"baseUrl": models["providers"]["anthropic"]["baseUrl"], "apiKey": "good-other",
        "api": "anthropic-messages", "models": [{"id": "m", "contextWindow": 200_000, "maxTokens": 8000}]});
    models["providers"]["other"] = other;
    std::fs::write(file, models.to_string()).unwrap();
    let settings = json!({"defaultProvider": "other", "defaultModel": "m"});
    std::fs::write(desk.dir.join("agent/settings.json"), settings.to_string()).unwrap();

    let host = desk.host();
    let mut screen = Screen::open(&host);
    assert!(!screen.connect("good-1").1);
    let mut talk = Talk::new(&desk, &host);
    talk.say("use a tool");
    talk.until("the tool", |r| shows(r, "Running"));
    let provider = host.sessions().unwrap()[0].provider.clone();
    assert_eq!(provider.as_deref(), Some("other"));
    assert_eq!(screen.sign_out().0, "Signed out of Anthropic.");
    assert!(talk.room.chat.is_working(), "signed out during the run");
    talk.until("the reply", |r| shows(r, "Hi from the stand-in."));
    assert!(shows(&talk.room, "the tool ran"));
    assert_eq!(talk.room.chat.trouble, None);
}

/// A window that was opened later has only the session and the host.
#[test]
fn a_window_that_opens_later_knows_that_the_sign_in_is_new() {
    let desk = Desk::new(true);
    let host = desk.host();
    desk.write_auth(&json!({"anthropic": {"type": "api_key", "key": "revoked-1"}}));
    let mut talk = Talk::new(&desk, &host);
    talk.say("one");
    talk.until("the refusal", |r| r.chat.trouble.is_some());
    talk.until("Pi rests", |r| !r.chat.is_working());
    let trouble = talk.room.chat.trouble.clone().unwrap();
    let over = |host: &Host| {
        let screen = Screen::open(host);
        let mut sign_ins = SignIns::default();
        sign_ins.take_in(screen.shown.list.as_ref().unwrap(), now_ms());
        sign_ins.have_mended(&trouble)
    };
    assert!(!over(&host), "it is still the refused one");

    // Of another provider.
    let mut auth = desk.auth();
    auth["mistral"] = json!({"type": "api_key", "key": "x"});
    desk.write_auth(&auth);
    assert!(!over(&host), "the refused one is as it was");

    // The same key, which the provider takes again.
    let mut screen = Screen::open(&host);
    assert!(!screen.connect("good-1").1);
    drop(screen);
    assert!(over(&host));
    desk.stop();
    let host = desk.host();
    assert!(over(&host), "also after the host has started again");
    if cfg!(unix) {
        assert!(!desk.everything_written().contains("good-1"));
    }

    // With Pi in the terminal.
    desk.write_auth(&json!({"anthropic": {"type": "api_key", "key": "revoked-2"}}));
    talk.say("two");
    talk.until("a new refusal", |r| {
        r.chat.trouble.as_ref().is_some_and(|t| t.at > trouble.at)
    });
    talk.until("Pi rests", |r| !r.chat.is_working());
    let trouble = talk.room.chat.trouble.clone().unwrap();
    desk.write_auth(&json!({"anthropic": {"type": "api_key", "key": "good-3"}}));
    let screen = Screen::open(&host);
    let provider = screen.shown.get("anthropic").unwrap();
    assert!(trouble.is_mended(provider, now_ms()));
    talk.room.carry_on();
    talk.until("the reply", |r| shows(r, "Hi from the stand-in."));
}

#[test]
fn a_session_finds_the_model_of_a_sign_in_from_the_terminal() {
    let desk = Desk::new(true);
    let host = desk.host();
    let mut talk = Talk::new(&desk, &host);
    talk.say("one");
    talk.until("no model", |r| r.chat.needs_model);
    desk.write_auth(&json!({"anthropic": {"type": "api_key", "key": "good-1"}}));

    // What the button "Connect a model" does.
    let mut start = Providers::new(Purpose::Start);
    let list = Screen::open(&host).shown.list.unwrap();
    let list = json!({ "providers": list });
    let effect = start.apply(Ok(serde_json::from_value(list).unwrap()));
    assert!(effect.done && talk.room.is_behind(&effect));
    host.stop(&talk.room.id).unwrap();
    talk.room.find_model();
    assert!(!talk.room.chat.needs_model);
    talk.until("the model", has_a_model);
    assert!(!talk.room.is_behind(&Default::default()));

    // Each new Pi is asked, because it can have another model.
    host.stop(&talk.room.id).unwrap();
    talk.until("Pi has stopped", |r| r.chat.status == Status::Stopped);
    talk.room.chat.controls.model = None;
    talk.say("two");
    talk.until("the model again", has_a_model);
}

/// The user's own Keychain settings, put back at the end.
#[cfg(target_os = "macos")]
struct RealKeychain {
    file: PathBuf,
    default: String,
    all: Vec<String>,
}

#[cfg(target_os = "macos")]
impl RealKeychain {
    fn run(args: &[&str]) -> String {
        let out = Command::new("/usr/bin/security")
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn new(dir: &Path) -> Self {
        let names = |text: String| -> Vec<String> {
            let lines = text.lines().map(|l| l.trim().trim_matches('"').to_owned());
            lines.filter(|l| !l.is_empty()).collect()
        };
        let default = names(Self::run(&["default-keychain", "-d", "user"])).remove(0);
        let all = names(Self::run(&["list-keychains", "-d", "user"]));
        let file = dir.join("test.keychain-db");
        let new = Self { file, default, all };
        let path = new.file.to_str().unwrap();
        Self::run(&["create-keychain", "-p", "test", path]);
        Self::run(&["list-keychains", "-d", "user", "-s", path]);
        Self::run(&["default-keychain", "-d", "user", "-s", path]);
        new.unlock();
        new
    }

    fn unlock(&self) {
        let path = self.file.to_str().unwrap();
        Self::run(&["unlock-keychain", "-p", "test", path]);
    }

    fn lock(&self) {
        Self::run(&["lock-keychain", self.file.to_str().unwrap()]);
    }
}

#[cfg(target_os = "macos")]
impl Drop for RealKeychain {
    fn drop(&mut self) {
        let security = |args: &[&str]| {
            let _ = Command::new("/usr/bin/security").args(args).status();
        };
        security(&["default-keychain", "-d", "user", "-s", &self.default]);
        let mut list = vec!["list-keychains", "-d", "user", "-s"];
        list.extend(self.all.iter().map(String::as_str));
        security(&list);
        security(&["delete-keychain", self.file.to_str().unwrap()]);
    }
}

/// If macOS asked for a password, this would time out.
#[test]
#[cfg(target_os = "macos")]
#[ignore = "changes the user's default Keychain while it runs"]
fn the_real_keychain_keeps_a_key() {
    let dir = canonical(&scratch_dir()).unwrap();
    let keychain = RealKeychain::new(&dir);
    let desk = Desk::with_tool(dir, None);
    let home = std::env::var("HOME").unwrap();
    // macOS finds the Keychain through it.
    std::fs::write(desk.dir.join("variables"), format!("HOME={home}")).unwrap();
    let host = desk.host();
    let mut screen = Screen::open(&host);
    for key in ["good-'\"\\$HOME!`x`", "good-2"] {
        assert_eq!(
            screen.connect(key),
            ("Anthropic is connected.".into(), false)
        );
        assert_eq!(desk.terminal_key(), key);
    }
    let command = desk.auth()["anthropic"]["key"].as_str().unwrap().to_owned();
    assert!(command.starts_with("!/usr/bin/security "), "{command}");
    let read = || {
        let sh = Command::new("sh").args(["-c", &command[1..]]).output();
        String::from_utf8(sh.unwrap().stdout).unwrap()
    };
    assert_eq!(read(), "good-2\n");
    let items = || RealKeychain::run(&["dump-keychain", keychain.file.to_str().unwrap()]);
    assert_eq!(items().matches("\"Pi Desktop\"").count(), 1);
    drop(screen);

    keychain.lock();
    let mut screen = Screen::open(&host);
    let state = screen.shown.get("anthropic").unwrap().state;
    assert_eq!(state, ProviderState::Unreadable);
    keychain.unlock();
    assert!(!screen.sign_out().1);
    assert_eq!(items().matches("\"Pi Desktop\"").count(), 0);
    assert_eq!(read(), "");
}
