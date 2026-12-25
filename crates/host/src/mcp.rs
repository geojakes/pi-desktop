//! The MCP servers of the user's Pi, for `GET /mcp/live`.
//!
//! Pi's own `pi mcp` finds out how the servers are, and signs in and out.
//! Adding, removing and switching are edits of Pi's `mcp.json`: on a command
//! line, everybody on this computer could read the server's command.
//! A project's own servers are only listed.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, SystemTime};

use nix::unistd::Pid;
use pi_session_protocol::{
    self as proto, McpClientMessage, McpHostMessage, McpServer, McpServerState, NewMcpServer,
};
use pi_session_wire::{Receiver, Sender};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::launch::Found;
use crate::{process, trust};

/// Pi gives each server a minute for an answer, and tries three times.
const LIST_LIMIT: Duration = Duration::from_secs(200);
const SIGN_IN_LIMIT_S: u64 = 900;
/// How often to look whether Pi in the terminal has changed something.
const WATCH: Duration = Duration::from_secs(1);

pub struct Mcp {
    /// An empty folder, so that no project's servers are started.
    pub folder: PathBuf,
}

/// What `pi mcp` needs to run.
struct Pi {
    found: Arc<Found>,
    bin: PathBuf,
    agent: PathBuf,
    folder: PathBuf,
}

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
    /// for a project. `changed` is called when `mcp.json` has changed.
    pub fn serve(
        &self,
        found: Arc<Found>,
        mut client: Receiver,
        mut to_client: Sender,
        trusted: impl Fn(&Path) -> Option<bool> + Send + 'static,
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
        let lister = shared.clone();
        let tell = changed.clone();
        // Not waited for: a list that is being made goes on to its end, so
        // that Pi stops the servers that it has started.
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
            let result = shared.act(message, &stop);
            if edits && result.is_ok() {
                changed();
            }
            let answer = match &result {
                Ok(()) => json!({"done": {"name": name}}).to_string(),
                Err(_) if stop.load(Ordering::SeqCst) => {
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

    fn act(&self, message: McpClientMessage, stop: &AtomicBool) -> Result<(), String> {
        use McpClientMessage as Asks;
        let pi = &self.pi;
        match message {
            Asks::AddMcpServerMessage(m) => add(&pi.config(), &m.add),
            Asks::RemoveMcpServerMessage(m) => {
                let name = &m.remove.name;
                // Pi would keep it, and use it for the next server of that name.
                if pi.signed_in(name) {
                    pi.mcp(&["logout", name], stop, |_| {})?;
                }
                edit(&pi.config(), |servers| {
                    let gone = servers.shift_remove(&**name);
                    gone.map(|_| ()).ok_or_else(|| no_such(name))
                })
            }
            Asks::TurnMcpServerMessage(m) => edit(&pi.config(), |servers| {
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
                let args = ["login", &*m.sign_in.name, "--timeout", &limit];
                pi.mcp(&args, stop, |line| {
                    if line.starts_with("https://") || line.starts_with("http://") {
                        self.send(&json!({"progress": {"url": line}}).to_string());
                    }
                })
            }
            Asks::SignOutMcpServerMessage(m) => pi.mcp(&["logout", &m.sign_out.name], stop, |_| {}),
            Asks::ListMcpServersMessage(_) | Asks::CancelMcpMessage(_) => Ok(()),
        }
    }

    /// Sends the list when it is asked for, and when `mcp.json` changes.
    fn keep_list(&self, trusted: &impl Fn(&Path) -> Option<bool>, changed: &impl Fn()) {
        let mut asked = false;
        let mut seen = file_state(&self.pi.config());
        loop {
            let mut wanted = self.wanted();
            while !wanted.list && !wanted.closed {
                let (back, _) = self
                    .news
                    .wait_timeout(wanted, WATCH)
                    .unwrap_or_else(|e| e.into_inner());
                wanted = back;
                if asked && file_state(&self.pi.config()) != seen {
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
            seen = file_state(&self.pi.config());
            if by_others {
                changed();
            }
            let env = &self.pi.found.env;
            let project =
                project.filter(|p| trusted(p).unwrap_or_else(|| trust::pi_trusts(p, env)));
            let ours = project.map(|p| project_servers(&p)).unwrap_or_default();
            let servers = self.pi.servers();
            if servers.iter().any(|s| s.state == McpServerState::Checking) {
                self.send(&list(&servers, &ours, &[]));
            }
            match self.pi.look() {
                Ok((servers, problems)) => self.send(&list(&servers, &ours, &problems)),
                Err(why) => self.send(&failed(None, &why)),
            }
        }
    }
}

impl Pi {
    fn config(&self) -> PathBuf {
        self.agent.join("mcp.json")
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.bin);
        cmd.arg("mcp")
            .current_dir(&self.folder)
            .env_clear()
            .envs(&self.found.env);
        cmd
    }

    /// The servers as they are set up. This starts nothing.
    fn servers(&self) -> Vec<McpServer> {
        let mut servers = configured(&self.config(), McpServerState::Checking);
        for server in &mut servers {
            server.signed_in = self.signed_in(&server.name);
        }
        servers
    }

    /// Has Pi connect to all servers. Returns also what is wrong with the
    /// file.
    fn look(&self) -> Result<(Vec<McpServer>, Vec<String>), String> {
        let mut cmd = self.command();
        cmd.args(["list", "--json"]).stderr(Stdio::null());
        // Not successful if any server is not.
        let out = process::run(&mut cmd, LIST_LIMIT)?.stdout;
        let report: Value = serde_json::from_str(&out)
            .map_err(|_| "Pi did not say how the MCP servers are.".to_owned())?;
        let strings = |list: &Value| -> Vec<String> {
            let list = list.as_array().into_iter().flatten();
            list.filter_map(Value::as_str).map(str::to_owned).collect()
        };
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
                error: s["error"].as_str().map(str::to_owned),
                from_project: false,
                signed_in: self.signed_in(name),
            })
        });
        Ok((servers.collect(), strings(&report["errors"])))
    }

    /// Whether Pi keeps a sign-in for this server, by the name that Pi's
    /// `mcpNamespace` gives it. The URL behind that does not matter here.
    fn signed_in(&self, name: &str) -> bool {
        let start = format!("mcp__{}|", name.replace('-', "_"));
        let saved = read_json(&self.agent.join("mcp-auth.json")).unwrap_or_default();
        let mut saved = saved.as_object().into_iter().flatten();
        saved.any(|(key, state)| key.starts_with(&start) && !state["tokens"].is_null())
    }

    /// Runs `pi mcp` with these arguments. `said` gets each line of its
    /// output, while it runs.
    fn mcp(&self, args: &[&str], stop: &AtomicBool, said: impl Fn(&str)) -> Result<(), String> {
        let mut cmd = self.command();
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        process::with_umask(&mut cmd, self.found.umask);
        let mut child = cmd
            .spawn()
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
            let pid = Pid::from_raw(child.id() as i32);
            scope.spawn(move || {
                while !ended.load(Ordering::SeqCst) {
                    if stop.load(Ordering::SeqCst) {
                        return process::kill_tree(pid);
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

fn add(config: &Path, new: &NewMcpServer) -> Result<(), String> {
    let name = new.name.trim();
    let allowed = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    if name.is_empty() || !name.chars().all(allowed) {
        return Err("A name has only letters, digits, - and _ in it.".into());
    }
    let server = match (&new.url, &new.command) {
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
    edit(config, |servers| {
        // Pi takes these two for the same.
        let same = |other: &&String| other.replace('-', "_") == name.replace('-', "_");
        if let Some(other) = servers.keys().find(same) {
            return Err(format!("There is already a server \"{other}\"."));
        }
        servers.insert(name.to_owned(), server);
        Ok(())
    })
}

/// Changes the servers in an `mcp.json`, and leaves everything else in it as
/// it is.
fn edit(
    path: &Path,
    change: impl FnOnce(&mut Map<String, Value>) -> Result<(), String>,
) -> Result<(), String> {
    // Two windows can do this at once.
    static EDITING: Mutex<()> = Mutex::new(());
    let _editing = EDITING.lock().unwrap_or_else(|e| e.into_inner());
    // People keep this file elsewhere and link to it.
    let path = path.canonicalize().unwrap_or_else(|_| path.to_owned());
    let shown = path.display();
    let old = match std::fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("{shown}: {e}")),
    };
    let mut config = match &old {
        Some(text) => serde_json::from_str(text.trim_start_matches('\u{feff}'))
            .map_err(|e| format!("{shown} has a mistake in it, so it was not changed: {e}"))?,
        None => json!({}),
    };
    let servers = config
        .as_object_mut()
        .map(|c| c.entry("mcpServers").or_insert_with(|| json!({})))
        .and_then(Value::as_object_mut)
        .ok_or_else(|| format!("{shown} is not what Pi expects, so it was not changed."))?;
    change(servers)?;

    let indent = old.as_deref().and_then(indentation).unwrap_or("  ");
    let mut text = Vec::new();
    let format = serde_json::ser::PrettyFormatter::with_indent(indent.as_bytes());
    let mut to_text = serde_json::Serializer::with_formatter(&mut text, format);
    config.serialize(&mut to_text).map_err(|e| e.to_string())?;
    text.push(b'\n');
    replace(&path, &text).map_err(|e| format!("{shown}: {e}"))
}

/// Nobody sees half a file, also if this stops halfway.
fn replace(path: &Path, text: &[u8]) -> std::io::Result<()> {
    let folder = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(folder)?;
    let new = folder.join(format!(".mcp.json.{}", std::process::id()));
    // From a host that died with the same process id.
    let _ = std::fs::remove_file(&new);
    let write = || {
        // Only for the user, because a command can contain a key.
        let mut options = std::fs::OpenOptions::new();
        let mut file = options
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&new)?;
        if let Ok(old) = path.metadata() {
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
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pi-host-mcp-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn new(name: &str) -> NewMcpServer {
        serde_json::from_value(json!({"name": name, "url": "https://example.com/mcp"})).unwrap()
    }

    #[test]
    fn an_edit_leaves_the_rest_of_the_file_as_it_is() {
        let dir = folder("edit");
        let (kept, config) = (dir.join("kept.json"), dir.join("mcp.json"));
        let before = "{\n\t\"zeta\": 1,\n\t\"mcpServers\": {\n\t\t\"b\": {\n\t\t\t\"command\": \"x\",\n\t\t\t\
                      \"odd\": [\n\t\t\t\t1.50\n\t\t\t]\n\t\t}\n\t},\n\t\"alpha\": \"ü\"\n}\n";
        fs::write(&kept, before).unwrap();
        fs::set_permissions(&kept, fs::Permissions::from_mode(0o640)).unwrap();
        symlink(&kept, &config).unwrap();

        add(&config, &new("a")).unwrap();
        assert!(config.is_symlink());
        let added = fs::read_to_string(&kept).unwrap();
        assert!(added.contains("\"a\": {\n\t\t\t\"url\""), "{added}");
        assert_eq!(kept.metadata().unwrap().permissions().mode() & 0o777, 0o640);
        edit(&config, |servers| {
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
        add(&config, &new("my-docs")).unwrap();
        let before = fs::read_to_string(&config).unwrap();
        let no_scheme = json!({"name": "x", "url": "file:///etc/passwd"});
        let nothing = json!({"name": "x"});
        let both = json!({"name": "x", "url": "https://a", "command": "b"});
        for bad in [no_scheme, nothing, both] {
            assert!(add(&config, &serde_json::from_value(bad).unwrap()).is_err());
        }
        // Pi has one name for these two.
        for name in ["my_docs", "my-docs", "", "my docs", "a/b"] {
            assert!(add(&config, &new(name)).is_err(), "{name}");
        }
        assert_eq!(fs::read_to_string(&config).unwrap(), before);
        for odd in ["[]", "{\"mcpServers\": 3}", "", "{\"a\": 1,}"] {
            fs::write(&config, odd).unwrap();
            assert!(add(&config, &new("a")).is_err());
            assert_eq!(fs::read_to_string(&config).unwrap(), odd);
        }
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
