//! The MCP servers of the user's Pi, for `GET /mcp/live`.
//!
//! Pi's own `pi mcp` finds out how the servers are, and signs in and out.
//! Adding, removing and switching are edits of Pi's `mcp.json`: on a command
//! line, everybody on this computer could read the server's command.
//! A project's own servers are only listed.

use std::collections::HashSet;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use pi_platform::files::Private;
use pi_session_protocol::{
    self as proto, McpClientMessage, McpHostMessage, McpServer, McpServerState, NewMcpServer,
};
use pi_session_wire::{Receiver, Sender};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::keychain::{Deleted, Keychain};
use crate::launch::{Found, pi_command};
use crate::{process, trust};

/// Pi gives each server a minute for an answer, and tries three times.
const LIST_LIMIT: Duration = Duration::from_secs(200);
const SIGN_IN_LIMIT_S: u64 = 900;
/// How often to look whether Pi in the terminal has changed something.
const WATCH: Duration = Duration::from_secs(1);
const TICK: Duration = Duration::from_millis(10);
/// How many lists Pi makes at once for a window. All but the newest are
/// outdated, and end as soon as they can.
const LISTS: usize = 3;
/// Pi holds the lock of its sign-ins for moments only.
const LOCK_WAIT: Duration = Duration::from_secs(5);
/// A lock this old was left behind by a Pi that died.
const LOCK_LEFT: Duration = Duration::from_secs(30);
/// The same for the locks of `trust.json` and `settings.json`: from then on, the
/// next Pi takes them over.
const SHORT_LOCK_LEFT: Duration = Duration::from_secs(10);

pub struct Mcp {
    /// An empty folder, so that no project's servers are started.
    pub folder: PathBuf,
    pub keychain: Arc<Keychain>,
}

/// What `pi mcp` needs to run.
struct Pi {
    found: Arc<Found>,
    bin: PathBuf,
    agent: PathBuf,
    folder: PathBuf,
    keychain: Arc<Keychain>,
    /// The folders in the app's list.
    projects: Projects,
}

type Projects = Box<dyn Fn() -> Option<Vec<PathBuf>> + Send + Sync>;

/// What the threads of one client share.
struct Shared {
    pi: Pi,
    to_client: Mutex<Sender>,
    wanted: Mutex<Wanted>,
    news: Condvar,
}

#[derive(Default)]
struct Wanted {
    /// The servers are to be looked at again.
    list: bool,
    project: Option<PathBuf>,
    /// The client has gone.
    closed: bool,
    /// Something is being done, and this ends it.
    stop: Option<Arc<AtomicBool>>,
}

impl Mcp {
    /// Serves one client until it has gone. `trusted` tells the user's answer
    /// for a project, and `projects` all that the app knows. `changed` is called
    /// when `mcp.json` has changed.
    pub fn serve(
        &self,
        found: Arc<Found>,
        mut client: Receiver,
        mut to_client: Sender,
        trusted: impl Fn(&Path) -> Option<bool> + Send + 'static,
        projects: impl Fn() -> Option<Vec<PathBuf>> + Send + Sync + 'static,
        changed: impl Fn() + Send + Sync + 'static,
    ) -> std::io::Result<()> {
        let pi = match (
            found.problem(),
            found.pi.clone(),
            trust::agent_dir(&found.env),
        ) {
            (None, Ok(bin), Some(agent)) => Pi {
                found,
                bin,
                agent,
                folder: self.folder.clone(),
                keychain: self.keychain.clone(),
                projects: Box::new(projects),
            },
            (problem, ..) => {
                let why = problem.unwrap_or_else(|| "Your home folder is not known.".into());
                to_client.send([&*failed(None, &why)])?;
                to_client.close();
                return Ok(());
            }
        };
        let closer = to_client.closer()?;
        let shared = Arc::new(Shared {
            pi,
            to_client: Mutex::new(to_client),
            wanted: Mutex::default(),
            news: Condvar::new(),
        });
        let changed = Arc::new(changed);
        // What could not be deleted the last time, and what belongs to a server
        // that was removed in the terminal.
        shared.clone().sweep();
        let lister = shared.clone();
        let tell = changed.clone();
        // Not waited for: a list that is being made goes on to its end after
        // the client has gone, so that Pi stops the servers itself.
        thread::spawn(move || lister.keep_list(&trusted, &*tell));

        let result = loop {
            let message = match client.receive() {
                Ok(Some(line)) => proto::decode::<McpClientMessage>(&line),
                Ok(None) => break Ok(()),
                Err(e) => break Err(e),
            };
            // Without the message, or what serde says about it.
            let Ok(message) = message else {
                break Err(std::io::Error::other("not a message about MCP servers"));
            };
            shared.take(message, &changed);
        };
        let mut wanted = shared.wanted();
        wanted.closed = true;
        if let Some(stop) = &wanted.stop {
            stop.store(true, Ordering::SeqCst);
        }
        shared.news.notify_all();
        // What is being done has come to its end after this.
        while wanted.stop.is_some() {
            wanted = shared.news.wait(wanted).unwrap_or_else(|e| e.into_inner());
        }
        drop(wanted);
        closer.close();
        result
    }
}

impl Shared {
    fn wanted(&self) -> MutexGuard<'_, Wanted> {
        self.wanted.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn send(&self, message: &str) {
        let mut to_client = self.to_client.lock().unwrap_or_else(|e| e.into_inner());
        // If the client has gone, the reader notices.
        let _ = to_client.send([message]);
    }

    fn take(
        self: &Arc<Self>,
        message: McpClientMessage,
        changed: &Arc<impl Fn() + Send + Sync + 'static>,
    ) {
        use McpClientMessage as Asks;
        let mut wanted = self.wanted();
        let name = match &message {
            Asks::ListMcpServersMessage(m) => {
                wanted.list = true;
                wanted.project = m.list.folder.as_ref().map(PathBuf::from);
                self.news.notify_all();
                return;
            }
            Asks::CancelMcpMessage(_) => {
                if let Some(stop) = &wanted.stop {
                    stop.store(true, Ordering::SeqCst);
                }
                return;
            }
            Asks::AddMcpServerMessage(m) => m.add.name.clone(),
            Asks::RemoveMcpServerMessage(m) => m.remove.name.clone(),
            Asks::TurnMcpServerMessage(m) => m.turn.name.clone(),
            Asks::SignInMcpServerMessage(m) => m.sign_in.name.clone(),
            Asks::SignOutMcpServerMessage(m) => m.sign_out.name.clone(),
        };
        if wanted.stop.is_some() {
            drop(wanted);
            return self.send(&failed(Some(&name), "Something else is still being done."));
        }
        let stop = Arc::new(AtomicBool::new(false));
        wanted.stop = Some(stop.clone());
        drop(wanted);
        let shared = self.clone();
        let changed = changed.clone();
        thread::spawn(move || {
            let edits = !matches!(
                message,
                Asks::SignInMcpServerMessage(_) | Asks::SignOutMcpServerMessage(_)
            );
            // A server is gone before anything that can take time.
            let is_gone = matches!(message, Asks::RemoveMcpServerMessage(_));
            let result = shared.act(message, &stop);
            // Also after a problem: a server can be gone while its sign-in is not.
            if edits {
                changed();
            }
            let answer = match &result {
                Ok(()) => json!({"done": {"name": name}}).to_string(),
                Err(_) if !is_gone && stop.load(Ordering::SeqCst) => {
                    json!({"cancelled": {"name": name}}).to_string()
                }
                Err(why) => failed(Some(&name), why),
            };
            let mut wanted = shared.wanted();
            wanted.stop = None;
            wanted.list = true;
            shared.news.notify_all();
            drop(wanted);
            shared.send(&answer);
        });
    }

    fn act(self: &Arc<Self>, message: McpClientMessage, stop: &AtomicBool) -> Result<(), String> {
        use McpClientMessage as Asks;
        let pi = &self.pi;
        match message {
            Asks::AddMcpServerMessage(m) => {
                let result = add(&pi.config(), &m.add, &pi.keychain, stop);
                if result.is_err() {
                    self.clone().sweep();
                }
                result
            }
            Asks::RemoveMcpServerMessage(m) => {
                let name = &m.remove.name;
                let config = pi.config();
                let mut left = Vec::new();
                let mut url = None;
                let mut keys = Vec::new();
                edit(&config, false, |servers| {
                    let gone = servers.shift_remove(&**name);
                    let gone = gone.ok_or_else(|| no_such(name))?;
                    keys = pi.keychain.items_in(&values(&gone).join("\n"));
                    url = address(&gone);
                    Ok(())
                })?;
                if !keys.is_empty() {
                    let keychain = &pi.keychain;
                    let deleted = keychain.delete_unused(keys, &config, &pi.projects, stop);
                    if deleted != Deleted::All {
                        left.push(
                            "its key is still in your Keychain: it could not be deleted. Pi \
                             Desktop tries again when you open this screen."
                                .to_owned(),
                        );
                    }
                }
                if let Err(why) = pi.forget(name, url) {
                    left.push(format!("Pi still has its sign-in: {why}"));
                }
                if left.is_empty() {
                    return Ok(());
                }
                Err(format!("{name} is removed, but {}", left.join(" Also, ")))
            }
            Asks::TurnMcpServerMessage(m) => edit(&pi.config(), false, |servers| {
                let server = servers
                    .get_mut(&*m.turn.name)
                    .and_then(Value::as_object_mut);
                let server = server.ok_or_else(|| no_such(&m.turn.name))?;
                if m.turn.on {
                    server.shift_remove("enabled");
                } else {
                    server.insert("enabled".into(), false.into());
                }
                Ok(())
            }),
            Asks::SignInMcpServerMessage(m) => {
                let limit = SIGN_IN_LIMIT_S.to_string();
                let args = ["login", "--timeout", &limit, "--", &*m.sign_in.name];
                pi.mcp(&args, stop, |line| {
                    if line.starts_with("https://") || line.starts_with("http://") {
                        self.send(&json!({"progress": {"url": line}}).to_string());
                    }
                })
            }
            Asks::SignOutMcpServerMessage(m) => {
                pi.mcp(&["logout", "--", &m.sign_out.name], stop, |_| {})
            }
            Asks::ListMcpServersMessage(_) | Asks::CancelMcpMessage(_) => Ok(()),
        }
    }

    /// Deletes the keys that no server uses. Nobody waits for it, because it can
    /// wait for the user to unlock the Keychain.
    fn sweep(self: Arc<Self>) {
        thread::spawn(move || {
            let pi = &self.pi;
            pi.keychain.sweep(&pi.config(), &pi.projects);
        });
    }

    /// Sends the list when it is asked for, and when `mcp.json` changes: first
    /// the servers as they are set up, and then how they are. A server can take
    /// minutes to answer. A change during that time starts this again.
    fn keep_list(self: &Arc<Self>, trusted: &impl Fn(&Path) -> Option<bool>, changed: &impl Fn()) {
        let config = self.pi.config();
        let lists = Arc::new(());
        let mut asked = false;
        let mut seen = file_state(&config);
        loop {
            let mut wanted = self.wanted();
            while !wanted.list && !wanted.closed {
                let (back, _) = self
                    .news
                    .wait_timeout(wanted, WATCH)
                    .unwrap_or_else(|e| e.into_inner());
                wanted = back;
                if asked && file_state(&config) != seen {
                    break;
                }
            }
            if wanted.closed {
                return;
            }
            // What was asked for here has told already.
            let by_others = !wanted.list;
            wanted.list = false;
            asked = true;
            let project = wanted.project.clone();
            drop(wanted);
            seen = file_state(&config);
            if by_others {
                changed();
            }
            let env = &self.pi.found.env;
            let project =
                project.filter(|p| trusted(p).unwrap_or_else(|| trust::pi_trusts(p, env)));
            let ours = project.map(|p| project_servers(&p)).unwrap_or_default();
            // With a mistake in the file, only Pi's answer says anything.
            if seen.is_none() || read_json(&config).is_ok() {
                self.send(&list(&self.pi.servers(), &ours, &[]));
            }
            let is_over = || {
                let wanted = self.wanted();
                wanted.list || wanted.closed || file_state(&config) != seen
            };
            while Arc::strong_count(&lists) > LISTS && !is_over() {
                thread::sleep(TICK);
            }
            if is_over() {
                continue;
            }
            let outdated = Arc::new(AtomicBool::new(false));
            let (tell, looked) = channel();
            let (shared, one, needless) = (self.clone(), lists.clone(), outdated.clone());
            thread::spawn(move || {
                let _one = one;
                let _ = tell.send(shared.pi.look(&needless));
            });
            loop {
                match looked.recv_timeout(TICK) {
                    _ if is_over() => {
                        outdated.store(!self.wanted().closed, Ordering::SeqCst);
                        break;
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                    Ok(Ok((servers, problems))) => {
                        self.send(&list(&servers, &ours, &problems));
                        break;
                    }
                    Ok(Err(why)) => {
                        self.send(&failed(None, &why));
                        break;
                    }
                }
            }
        }
    }
}

impl Pi {
    fn config(&self) -> PathBuf {
        self.agent.join("mcp.json")
    }

    fn command(&self) -> Command {
        let mut cmd = pi_command(&self.bin);
        cmd.arg("mcp")
            .current_dir(&self.folder)
            .env_clear()
            .envs(&self.found.env);
        cmd
    }

    /// The servers as they are set up. This starts nothing.
    fn servers(&self) -> Vec<McpServer> {
        let mut servers = configured(&self.config(), McpServerState::Checking);
        let signed_in = self.signed_in();
        for server in &mut servers {
            server.signed_in = signed_in.contains(&*server.name);
        }
        servers
    }

    /// Has Pi connect to all servers, until this is `outdated`. Returns also
    /// what is wrong with the file.
    fn look(&self, outdated: &AtomicBool) -> Result<(Vec<McpServer>, Vec<String>), String> {
        // Not successful if any server is not.
        let needless = || outdated.load(Ordering::SeqCst);
        let ask = || -> Result<Option<Value>, String> {
            let mut cmd = self.command();
            cmd.args(["list", "--json"]).stderr(Stdio::null());
            let out = process::run_unless(&mut cmd, "", LIST_LIMIT, needless, self.is_renewing())?;
            let report = serde_json::from_str(&out.stdout);
            Ok(report
                .inspect_err(|e| {
                    // Without the text, which can have a key in it.
                    let (code, size) = (out.code, out.stdout.len());
                    pi_session_wire::log!(
                        "pi-host: pi mcp list ended with {code:?} after {size} bytes: {e}"
                    );
                })
                .ok())
        };
        // Pi says nothing if it can't look up at once which folders are trusted.
        // One that was killed can have left that lock, and nobody would ask
        // again.
        let lock = lock_of(&self.agent.join("trust.json"));
        let report = match ask()? {
            None => {
                while is_held(&lock, SHORT_LOCK_LEFT) && !needless() {
                    thread::sleep(TICK);
                }
                ask()?
            }
            report => report,
        };
        let report = report.ok_or("Pi did not say how the MCP servers are.")?;
        let strings = |list: &Value| -> Vec<String> {
            let list = list.as_array().into_iter().flatten();
            list.filter_map(Value::as_str).map(str::to_owned).collect()
        };
        let signed_in = self.signed_in();
        let servers = report["servers"].as_array().into_iter().flatten();
        let servers = servers.filter_map(|s| {
            let name = s["name"].as_str()?;
            Some(McpServer {
                name: name.to_owned(),
                target: s["transport"].as_str().unwrap_or_default().to_owned(),
                state: match s["state"].as_str()? {
                    "connected" => McpServerState::Connected,
                    "needs-auth" => McpServerState::NeedsSignIn,
                    "disabled" => McpServerState::Off,
                    _ => McpServerState::Failed,
                },
                tools: strings(&s["tools"]),
                error: s["error"].as_str().map(readable),
                from_project: false,
                signed_in: signed_in.contains(name),
            })
        });
        Ok((servers.collect(), strings(&report["errors"])))
    }

    fn sign_ins(&self) -> PathBuf {
        self.agent.join("mcp-auth.json")
    }

    /// Whether a Pi is renewing a sign-in or saving one. Many servers take the
    /// old one back when they give a new one, so who kills Pi then signs the user
    /// out. Pi holds a lock from reading the old one to saving the new one:
    /// `withRefreshLock` for a server's own, that of `auth.json` for a model
    /// provider's. One that is killed with the lock of `trust.json` keeps the
    /// next ones from starting.
    fn is_renewing(&self) -> process::Busy {
        let agent = self.agent.clone();
        let files = [self.sign_ins(), agent.join("auth.json")];
        let short = ["trust.json", "settings.json"].map(|f| lock_of(&agent.join(f)));
        Arc::new(move || {
            let of_file = |file: &PathBuf| {
                let file = file.canonicalize().unwrap_or_else(|_| file.clone());
                is_held(&lock_of(&file), LOCK_LEFT)
            };
            let others = std::fs::read_dir(&agent).into_iter().flatten().flatten();
            files.iter().any(of_file)
                || short.iter().any(|lock| is_held(lock, SHORT_LOCK_LEFT))
                || others
                    .filter(|f| {
                        let name = f.file_name();
                        let name = name.to_string_lossy();
                        name.starts_with("mcp-auth-refresh-") && name.ends_with(".lock")
                    })
                    .any(|f| is_held(&f.path(), LOCK_LEFT))
        })
    }

    /// The servers that use a sign-in and have one, by Pi's `usesOAuth` and
    /// `storeKeys`. Pi can sign out of these only.
    fn signed_in(&self) -> HashSet<String> {
        let config = read_json(&self.config()).unwrap_or_default();
        let saved = read_json(&self.sign_ins()).unwrap_or_default();
        let servers = config["mcpServers"].as_object().into_iter().flatten();
        let has_one = servers.filter(|(name, server)| {
            let mut headers = server["headers"].as_object().into_iter().flatten();
            let has_key = headers.any(|(h, _)| h.eq_ignore_ascii_case("authorization"));
            let url = address(server).filter(|_| !has_key && server["auth"].is_null());
            let Some(url) = url else {
                return false;
            };
            // Older Pis saved it by the address alone.
            let state = saved
                .get(format!("{}{url}", saved_as(name)))
                .or_else(|| saved.get(&url));
            state.is_some_and(|s| !s["tokens"].is_null())
        });
        has_one.map(|(name, _)| name.clone()).collect()
    }

    /// Deletes the sign-ins of a server that is gone, for every address that it
    /// has had. Pi would keep them. `pi mcp logout` works only for a server that
    /// is still there, and only for its present address. `url` is that one.
    fn forget(&self, name: &str, url: Option<String>) -> Result<(), String> {
        let path = self.sign_ins();
        let text = |e: std::io::Error| format!("{}: {e}", path.display());
        // Pi locks the file itself, not a link to it.
        let file = match path.canonicalize() {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            file => file.map_err(text)?,
        };
        let _lock = PiLock::take(&file).map_err(text)?;
        let mut saved = read_json(&file).map_err(|e| format!("{}: {e}", path.display()))?;
        let Some(all) = saved.as_object_mut() else {
            return Ok(());
        };
        let before = all.len();
        all.retain(|key, _| !key.starts_with(&saved_as(name)));
        // As in Pi, one that an older Pi saved by the address alone is only the
        // server's if it has no other.
        if let Some(url) = url.filter(|_| all.len() == before) {
            all.shift_remove(&url);
        }
        if all.len() == before {
            return Ok(());
        }
        let left = serde_json::to_string_pretty(&saved).map_err(|e| e.to_string())?;
        replace(&file, format!("{left}\n").as_bytes(), false).map_err(text)
    }

    /// Runs `pi mcp` with these arguments. `said` gets each line of its
    /// output, while it runs.
    fn mcp(&self, args: &[&str], stop: &AtomicBool, said: impl Fn(&str)) -> Result<(), String> {
        let mut cmd = self.command();
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        process::prepare(&mut cmd, self.found.umask);
        let busy = self.is_renewing();
        let (mut child, _listed) = process::start(&mut cmd, busy.clone())
            .map_err(|e| format!("Pi could not start: {e}"))?;
        let mut out = BufReader::new(child.stdout.take().expect("piped"));
        let mut problems = child.stderr.take().expect("piped");
        let ended = AtomicBool::new(false);
        thread::scope(|scope| {
            let problems = scope.spawn(move || {
                let mut text = Vec::new();
                let _ = problems.read_to_end(&mut text);
                String::from_utf8_lossy(&text).trim().to_owned()
            });
            let ended = &ended;
            let pid = process::pid_of(&child);
            scope.spawn(move || {
                while !ended.load(Ordering::SeqCst) {
                    if stop.load(Ordering::SeqCst) && process::kill_unless(pid, &*busy) {
                        return;
                    }
                    thread::sleep(Duration::from_millis(20));
                }
            });
            let mut line = String::new();
            while matches!(out.read_line(&mut line), Ok(1..)) {
                said(line.trim());
                line.clear();
            }
            let status = child.wait();
            ended.store(true, Ordering::SeqCst);
            let problems = problems.join().unwrap_or_default();
            match status {
                Ok(status) if status.success() => Ok(()),
                _ if problems.is_empty() => Err("Pi stopped unexpectedly.".into()),
                _ => Err(problems),
            }
        })
    }
}

/// How the names of a server's sign-ins begin in `mcp-auth.json`. The address
/// follows.
fn saved_as(name: &str) -> String {
    format!("mcp__{}|", name.replace('-', "_"))
}

/// A server's address as Pi has it in `mcp-auth.json`.
fn address(server: &Value) -> Option<String> {
    let url = url::Url::parse(server["url"].as_str()?).ok()?;
    Some(url.into())
}

fn lock_of(file: &Path) -> PathBuf {
    let mut lock = file.as_os_str().to_owned();
    lock.push(".lock");
    lock.into()
}

/// Whether a Pi has this lock. One that is older was left behind.
fn is_held(lock: &Path, left: Duration) -> bool {
    let taken = lock.metadata().and_then(|m| m.modified()).ok();
    // Pi can give it a time that is still to come.
    taken.is_some_and(|t| t.elapsed().unwrap_or_default() < left)
}

/// The lock that Pi takes before it changes one of its files: a folder beside
/// it.
struct PiLock(PathBuf);

impl PiLock {
    fn take(file: &Path) -> std::io::Result<Self> {
        let lock = lock_of(file);
        let deadline = Instant::now() + LOCK_WAIT;
        loop {
            match std::fs::create_dir(&lock) {
                Ok(()) => return Ok(Self(lock)),
                // Windows says so while the last lock is being removed.
                Err(e) if cfg!(windows) && e.kind() == ErrorKind::PermissionDenied => {
                    if Instant::now() > deadline {
                        return Err(e);
                    }
                }
                Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e),
                Err(e) if Instant::now() > deadline => return Err(e),
                Err(_) => {}
            }
            let taken = lock.metadata().and_then(|m| m.modified()).ok();
            let age = taken.and_then(|t| t.elapsed().ok());
            if age.is_some_and(|age| age > LOCK_LEFT) {
                let _ = std::fs::remove_dir(&lock);
            } else {
                thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

impl Drop for PiLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.0);
    }
}

/// Pi names the whole command that could not read a key.
fn readable(error: &str) -> String {
    if error.contains("from shell command: ") && error.contains(" find-generic-password ") {
        return "The stored key could not be read. If your Keychain is locked, unlock it.".into();
    }
    error.to_owned()
}

/// The values that can be secrets, as they are in `mcp.json`.
fn values(server: &Value) -> Vec<&str> {
    let maps = [&server["headers"], &server["env"]];
    let maps = maps.into_iter().filter_map(Value::as_object);
    maps.flat_map(Map::values)
        .filter_map(Value::as_str)
        .collect()
}

fn failed(name: Option<&str>, message: &str) -> String {
    let mut failed = json!({"message": message});
    if let Some(name) = name {
        failed["name"] = name.into();
    }
    json!({ "failed": failed }).to_string()
}

fn list(servers: &[McpServer], project: &[McpServer], problems: &[String]) -> String {
    // As in Pi, the project's own replaces another one of the same name.
    let replaced = |s: &McpServer| project.iter().any(|p| p.name == s.name);
    let all: Vec<_> = servers
        .iter()
        .filter(|s| !replaced(s))
        .chain(project)
        .collect();
    let message = json!({"servers": all, "problems": problems});
    debug_assert!(serde_json::from_value::<McpHostMessage>(message.clone()).is_ok());
    message.to_string()
}

fn no_such(name: &str) -> String {
    format!("There is no server \"{name}\" any more.")
}

fn read_json(path: &Path) -> Result<Value, String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| e.to_string())
}

/// Changes when the file does.
fn file_state(path: &Path) -> Option<(SystemTime, u64)> {
    let m = path.metadata().ok()?;
    Some((m.modified().ok()?, m.len()))
}

/// The servers in an `mcp.json` that can be read. The state is for those
/// that are on.
fn configured(path: &Path, state: McpServerState) -> Vec<McpServer> {
    let config = read_json(path).unwrap_or_default();
    let servers = config["mcpServers"].as_object().into_iter().flatten();
    let servers = servers.filter_map(|(name, s)| {
        let target = match (s["url"].as_str(), s["command"].as_str()) {
            (Some(url), _) => url.to_owned(),
            (None, Some(command)) => {
                let args = s["args"].as_array().into_iter().flatten();
                let words = args.filter_map(Value::as_str);
                let words: Vec<_> = std::iter::once(command).chain(words).collect();
                words.join(" ")
            }
            // A project can also only change one of the user's servers.
            (None, None) => return None,
        };
        let is_off = s["enabled"] == false;
        Some(McpServer {
            name: name.clone(),
            target,
            state: if is_off { McpServerState::Off } else { state },
            tools: Vec::new(),
            error: None,
            from_project: false,
            signed_in: false,
        })
    });
    servers.collect()
}

fn project_servers(folder: &Path) -> Vec<McpServer> {
    let mut servers = configured(&folder.join(".pi/mcp.json"), McpServerState::Unknown);
    for server in &mut servers {
        server.from_project = true;
    }
    servers
}

fn add(
    config: &Path,
    new: &NewMcpServer,
    keychain: &Keychain,
    stop: &AtomicBool,
) -> Result<(), String> {
    let name = new.name.trim();
    let allowed = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    if name.is_empty() || !name.chars().all(allowed) {
        return Err("A name has only letters, digits, - and _ in it.".into());
    }
    if name.starts_with('-') {
        return Err("A name can't begin with -.".into());
    }
    let mut headers: Vec<_> = new.headers.iter().collect();
    headers.sort();
    let mut env: Vec<_> = new.env.iter().collect();
    env.sort();
    let is_header = |c: char| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c);
    let is_variable = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let is_named =
        |name: &str, allowed: &dyn Fn(char) -> bool| !name.is_empty() && name.chars().all(allowed);
    if headers.iter().any(|(n, _)| !is_named(n, &is_header)) {
        return Err("This is not the name of a header.".into());
    }
    if env.iter().any(|(n, _)| !is_named(n, &is_variable)) {
        return Err("This is not the name of a variable.".into());
    }
    let mut server = match (&new.url, &new.command) {
        (Some(url), None) if url.starts_with("https://") || url.starts_with("http://") => {
            json!({ "url": url })
        }
        (Some(_), None) => return Err("The address must begin with https:// or http://.".into()),
        (None, Some(command)) if !command.is_empty() => {
            let mut server = json!({ "command": command });
            if !new.args.is_empty() {
                server["args"] = json!(new.args);
            }
            server
        }
        _ => return Err("A server needs an address or a command.".into()),
    };
    let bearer = new.token.as_ref().map(|t| format!("Bearer {t}"));
    let authorization = "Authorization".to_owned();
    if let Some(bearer) = &bearer {
        if headers
            .iter()
            .any(|(n, _)| n.eq_ignore_ascii_case(&authorization))
        {
            return Err("The token and the header both set Authorization.".into());
        }
        headers.push((&authorization, bearer));
    }
    if new.url.is_some() && !env.is_empty() || new.command.is_some() && !headers.is_empty() {
        return Err("Headers are for an address, and variables for a command.".into());
    }
    // Pi takes these two for the same.
    let same = |other: &&String| other.replace('-', "_") == name.replace('-', "_");
    let is_free = |servers: &Map<String, Value>| match servers.keys().find(same) {
        Some(other) => Err(format!("There is already a server \"{other}\".")),
        None => Ok(()),
    };
    is_free(File::read(config)?.servers()?)?;
    // The user may have to unlock the Keychain, so this is not part of the edit.
    let mut making = keychain.making(config);
    for (what, secrets) in [("headers", &headers), ("env", &env)] {
        for (key, secret) in secrets {
            server[what][key.as_str()] = making.keep(name, secret, stop)?.into();
        }
    }
    let has_keys = keychain.tool.is_none() && !(headers.is_empty() && env.is_empty());
    edit(config, has_keys, |servers| {
        is_free(servers)?;
        servers.insert(name.to_owned(), server);
        Ok(())
    })
}

/// An `mcp.json`.
struct File {
    path: PathBuf,
    text: Option<String>,
    config: Value,
}

impl File {
    fn read(path: &Path) -> Result<Self, String> {
        // People keep this file elsewhere and link to it.
        let path = path.canonicalize().unwrap_or_else(|_| path.to_owned());
        let shown = path.display();
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == ErrorKind::NotFound => None,
            Err(e) => return Err(format!("{shown}: {e}")),
        };
        let config = match &text {
            Some(text) => serde_json::from_str(text.trim_start_matches('\u{feff}'))
                .map_err(|e| format!("{shown} has a mistake in it, so it was not changed: {e}"))?,
            None => json!({}),
        };
        Ok(Self { path, text, config })
    }

    fn servers(&mut self) -> Result<&mut Map<String, Value>, String> {
        let shown = self.path.display();
        self.config
            .as_object_mut()
            .map(|c| c.entry("mcpServers").or_insert_with(|| json!({})))
            .and_then(Value::as_object_mut)
            .ok_or_else(|| format!("{shown} is not what Pi expects, so it was not changed."))
    }
}

/// Changes the servers in an `mcp.json`, and leaves everything else in it as
/// it is. From then on only the user can read it if it `has_keys`.
fn edit(
    path: &Path,
    has_keys: bool,
    change: impl FnOnce(&mut Map<String, Value>) -> Result<(), String>,
) -> Result<(), String> {
    // Two windows can do this at once.
    static EDITING: Mutex<()> = Mutex::new(());
    let _editing = EDITING.lock().unwrap_or_else(|e| e.into_inner());
    let mut file = File::read(path)?;
    change(file.servers()?)?;

    let indent = file.text.as_deref().and_then(indentation).unwrap_or("  ");
    let mut text = Vec::new();
    let format = serde_json::ser::PrettyFormatter::with_indent(indent.as_bytes());
    let mut to_text = serde_json::Serializer::with_formatter(&mut text, format);
    file.config
        .serialize(&mut to_text)
        .map_err(|e| e.to_string())?;
    text.push(b'\n');
    replace(&file.path, &text, has_keys).map_err(|e| format!("{}: {e}", file.path.display()))
}

/// Nobody sees half a file, also if this stops halfway.
fn replace(path: &Path, text: &[u8], is_private: bool) -> std::io::Result<()> {
    let folder = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(folder)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let new = folder.join(format!(".{name}.{}", std::process::id()));
    // From a host that died with the same process id.
    let _ = std::fs::remove_file(&new);
    let write = || {
        // Only for the user, because a command can contain a key.
        let mut options = std::fs::OpenOptions::new();
        let mut file = options.write(true).create_new(true).private().open(&new)?;
        if let Ok(old) = path.metadata()
            && !is_private
        {
            file.set_permissions(old.permissions())?;
        }
        file.write_all(text)?;
        file.sync_all()?;
        std::fs::rename(&new, path)
    };
    let result = write();
    if result.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    result
}

fn indentation(text: &str) -> Option<&str> {
    let line = text
        .lines()
        .find(|l| l.starts_with([' ', '\t']) && !l.trim().is_empty())?;
    Some(&line[..line.len() - line.trim_start().len()])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pi-host-mcp-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn new(name: &str) -> NewMcpServer {
        serde_json::from_value(json!({"name": name, "url": "https://example.com/mcp"})).unwrap()
    }

    fn add_new(config: &Path, new: &NewMcpServer) -> Result<(), String> {
        let keychain = Keychain::new(None, "/no/such".into());
        add(config, new, &keychain, &AtomicBool::new(false))
    }

    #[cfg(unix)]
    #[test]
    fn an_edit_leaves_the_rest_of_the_file_as_it_is() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = folder("edit");
        let (kept, config) = (dir.join("kept.json"), dir.join("mcp.json"));
        let before = "{\n\t\"zeta\": 1,\n\t\"mcpServers\": {\n\t\t\"b\": {\n\t\t\t\"command\": \"x\",\n\t\t\t\
                      \"odd\": [\n\t\t\t\t1.50\n\t\t\t]\n\t\t}\n\t},\n\t\"alpha\": \"ü\"\n}\n";
        fs::write(&kept, before).unwrap();
        fs::set_permissions(&kept, fs::Permissions::from_mode(0o640)).unwrap();
        symlink(&kept, &config).unwrap();

        add_new(&config, &new("a")).unwrap();
        assert!(config.is_symlink());
        let added = fs::read_to_string(&kept).unwrap();
        assert!(added.contains("\"a\": {\n\t\t\t\"url\""), "{added}");
        assert_eq!(kept.metadata().unwrap().permissions().mode() & 0o777, 0o640);
        edit(&config, false, |servers| {
            servers.shift_remove("a");
            Ok(())
        })
        .unwrap();
        let after = fs::read_to_string(&kept).unwrap();
        assert_eq!(after.replace("1.50", "1.5"), before.replace("1.50", "1.5"));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2, "nothing is left");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn what_pi_could_not_use_is_not_written() {
        let dir = folder("refuse");
        let config = dir.join("mcp.json");
        add_new(&config, &new("my-docs")).unwrap();
        let before = fs::read_to_string(&config).unwrap();
        let no_scheme = json!({"name": "x", "url": "file:///etc/passwd"});
        let nothing = json!({"name": "x"});
        let both = json!({"name": "x", "url": "https://a", "command": "b"});
        for bad in [no_scheme, nothing, both] {
            assert!(add_new(&config, &serde_json::from_value(bad).unwrap()).is_err());
        }
        // Pi has one name for these two.
        for name in ["my_docs", "my-docs", "", "my docs", "a/b", "-x"] {
            assert!(add_new(&config, &new(name)).is_err(), "{name}");
        }
        assert_eq!(fs::read_to_string(&config).unwrap(), before);
        for odd in ["[]", "{\"mcpServers\": 3}", "", "{\"a\": 1,}"] {
            fs::write(&config, odd).unwrap();
            assert!(add_new(&config, &new("a")).is_err());
            assert_eq!(fs::read_to_string(&config).unwrap(), odd);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_lock_of_pi_is_waited_for_unless_it_was_left_behind() {
        let dir = folder("lock");
        let (file, lock) = (dir.join("a.json"), dir.join("a.json.lock"));
        let theirs = PiLock::take(&file).unwrap();
        let ours = thread::spawn({
            let file = file.clone();
            move || PiLock::take(&file).map(|_| Instant::now())
        });
        thread::sleep(Duration::from_millis(200));
        let freed = Instant::now();
        drop(theirs);
        assert!(ours.join().unwrap().unwrap() >= freed);
        assert!(!lock.exists());

        fs::create_dir(&lock).unwrap();
        assert!(PiLock::take(&file).is_err(), "somebody holds it");
        let old = SystemTime::now() - LOCK_LEFT - Duration::from_secs(1);
        let mut folder = fs::OpenOptions::new();
        #[cfg(unix)]
        folder.read(true);
        #[cfg(windows)]
        {
            use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
            // What it takes to open a folder.
            std::os::windows::fs::OpenOptionsExt::custom_flags(
                folder.write(true),
                FILE_FLAG_BACKUP_SEMANTICS,
            );
        }
        folder.open(&lock).unwrap().set_modified(old).unwrap();
        drop(PiLock::take(&file).unwrap());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_projects_own_server_replaces_the_users() {
        let dir = folder("project");
        fs::create_dir(dir.join(".pi")).unwrap();
        let theirs = json!({"mcpServers": {"docs": {"url": "https://b"},
            "mine": {"enabled": false}, "off": {"command": "c", "enabled": false}}});
        fs::write(dir.join(".pi/mcp.json"), theirs.to_string()).unwrap();
        let ours =
            json!({"mcpServers": {"docs": {"url": "https://a"}, "mine": {"url": "https://m"}}});
        fs::write(dir.join("mcp.json"), ours.to_string()).unwrap();
        let ours = configured(&dir.join("mcp.json"), McpServerState::Checking);
        let all = list(&ours, &project_servers(&dir), &[]);
        let all: Value = serde_json::from_str(&all).unwrap();
        let all: Vec<_> = all["servers"].as_array().unwrap().iter().collect();
        let short = |s: &&Value| format!("{} {} {}", s["name"], s["target"], s["state"]);
        let all: Vec<_> = all.iter().map(short).collect();
        assert_eq!(
            all.join("\n").replace('"', ""),
            "mine https://m checking\ndocs https://b unknown\noff c off"
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
