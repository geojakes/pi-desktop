//! The session API on a Unix socket. The paths and bodies are described in
//! `protocol/schema`; a cloud gateway serves the same ones.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use pi_platform::socket::{UnixListener, UnixStream, is_same_user};
use pi_session_protocol::{
    self as proto, ApiError, ChangeFolder, CreateSession, HostInfo, Retired, VersionRange,
};
use pi_session_wire::{self as wire, Receiver, Request, Sender};
use serde::Serialize;

use crate::manager::{Manager, Problem};
use crate::serve::{self, Messages, Output};
use crate::session::HOST_NAME;

impl Messages for Receiver {
    fn next(&mut self) -> std::io::Result<Option<String>> {
        Receiver::receive(self)
    }
}

impl Output for Sender {
    fn send(&mut self, lines: &[String]) -> std::io::Result<()> {
        Sender::send(self, lines.iter().map(String::as_str))
    }
    fn close(self) {
        Sender::close(self)
    }
}

/// The least time between two lists for a client.
const LIST_PAUSE: Duration = Duration::from_secs(1);
/// How often to look whether a folder has gone, or come back.
const FOLDER_CHECK: Duration = Duration::from_secs(5);

pub struct Api {
    pub manager: Arc<Manager>,
    /// Identifies the running program file.
    pub build: String,
    /// Called once a client may be told that this host retires.
    pub retire: Box<dyn Fn() + Send + Sync>,
}

/// Accepts clients until the process exits.
pub fn serve(api: Arc<Api>, listener: UnixListener) {
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(stream) => stream,
            Err(e) => {
                // Out of file descriptors, most likely: let some close.
                pi_session_wire::log!("pi-host: accept: {e}");
                thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        if !is_same_user(&stream) {
            pi_session_wire::log!(
                "pi-host: refused a connection from another user, or from one with other rights"
            );
            continue;
        }
        let api = api.clone();
        thread::spawn(move || {
            if let Err(e) = api.connection(stream) {
                pi_session_wire::log!("pi-host: client: {e}");
            }
        });
    }
}

type Answer = Result<(u16, String), Problem>;

fn ok(status: u16, body: &impl Serialize) -> Answer {
    let body = serde_json::to_string(body).expect("API answers always serialize");
    Ok((status, body))
}

fn parse<T: serde::de::DeserializeOwned>(request: &Request) -> Result<T, Problem> {
    serde_json::from_slice(&request.body).map_err(|e| Problem::new(400, "invalid", e.to_string()))
}

impl Api {
    /// Sends the list now and after each change, until the client is gone.
    fn watch_list(&self, mut receiver: Receiver, mut sender: Sender) -> std::io::Result<()> {
        let gone = Arc::new(AtomicBool::new(false));
        let reader = gone.clone();
        thread::spawn(move || {
            // There is nothing to say to this path. This answers pings.
            while let Ok(Some(_)) = receiver.receive() {}
            reader.store(true, Ordering::SeqCst);
        });
        let _present = self.manager.watcher();
        let mut sent = String::new();
        let mut seen = 0;
        while !gone.load(Ordering::SeqCst) {
            // Before the list is read, so that no change is missed.
            seen = self.manager.wait_for_change(seen, Duration::ZERO);
            let list = match self.manager.list() {
                Ok(list) => list,
                Err(_) => break,
            };
            let list = serde_json::to_string(&list)?;
            if list != sent {
                sender.send([&*list])?;
                sent = list;
                thread::sleep(LIST_PAUSE);
            }
            seen = self.manager.wait_for_change(seen, FOLDER_CHECK);
        }
        sender.close();
        Ok(())
    }

    fn connection(&self, stream: UnixStream) -> std::io::Result<()> {
        let request = match wire::read_request(&stream) {
            Ok(Some(request)) => request,
            Ok(None) => return Ok(()),
            Err(e) => {
                let problem = Problem::new(400, "invalid", e.to_string());
                return refuse(&stream, problem);
            }
        };
        let path = request.path.clone();
        let path: Vec<&str> = path.split('/').skip(1).collect();
        if let ("GET", ["sessions", "live"]) = (request.method.as_str(), &path[..]) {
            if !request.wants_websocket() {
                let problem = Problem::new(400, "invalid", "this path needs a WebSocket");
                return refuse(&stream, problem);
            }
            let (receiver, sender) = request.accept(stream)?;
            return self.watch_list(receiver, sender);
        }
        if let ("GET", ["sessions", id, "live"]) = (request.method.as_str(), &path[..]) {
            if !request.wants_websocket() {
                let problem = Problem::new(400, "invalid", "this path needs a WebSocket");
                return refuse(&stream, problem);
            }
            return match self.manager.open(id) {
                Ok(session) => {
                    let (receiver, sender) = request.accept(stream)?;
                    serve::client(&session, receiver, sender)
                }
                Err(problem) => refuse(&stream, problem),
            };
        }
        if let ("GET", ["providers", "live"]) = (request.method.as_str(), &path[..]) {
            if !request.wants_websocket() {
                let problem = Problem::new(400, "invalid", "this path needs a WebSocket");
                return refuse(&stream, problem);
            }
            let (receiver, sender) = request.accept(stream)?;
            let manager = self.manager.clone();
            let _present = manager.watcher();
            let pi = manager.pi.get(false);
            let changed = {
                let manager = manager.clone();
                move || manager.renew_all()
            };
            return manager.providers.serve(&pi, receiver, sender, changed);
        }
        if let ("GET", ["mcp", "live"]) = (request.method.as_str(), &path[..]) {
            if !request.wants_websocket() {
                let problem = Problem::new(400, "invalid", "this path needs a WebSocket");
                return refuse(&stream, problem);
            }
            let (receiver, sender) = request.accept(stream)?;
            let manager = self.manager.clone();
            let _present = manager.watcher();
            let trusted = {
                let manager = manager.clone();
                move |folder: &Path| manager.trust(folder)
            };
            let changed = {
                let manager = manager.clone();
                move || manager.renew_all()
            };
            let pi = manager.pi.get(false);
            let folders = {
                let manager = manager.clone();
                move || manager.folder_paths()
            };
            let mcp = &manager.mcp;
            return mcp.serve(pi, receiver, sender, trusted, folders, changed);
        }
        if let ("POST", ["host", "retire"]) = (request.method.as_str(), &path[..]) {
            let retired = self.manager.retire();
            let body = serde_json::to_string(&Retired { retired })?;
            let told = wire::respond(&stream, 200, &body);
            // Also if the asker has gone: this host takes no more work.
            if retired {
                (self.retire)();
            }
            return told;
        }
        match self.answer(&request, &path) {
            Ok((status, body)) => wire::respond(&stream, status, &body),
            Err(problem) => refuse(&stream, problem),
        }
    }

    fn answer(&self, request: &Request, path: &[&str]) -> Answer {
        let manager = &self.manager;
        match (request.method.as_str(), path) {
            ("GET", ["sessions"]) => ok(200, &manager.list()?),
            ("POST", ["sessions"]) => {
                let body: CreateSession = parse(request)?;
                ok(201, &manager.create(&body)?)
            }
            ("PATCH", ["sessions", id]) => ok(200, &manager.change(id, &parse(request)?)?),
            ("GET", ["folders"]) => ok(200, &manager.folders()?),
            ("POST", ["folders"]) => ok(201, &manager.add_folder(&parse(request)?)?),
            ("PATCH", ["folders"]) => ok(200, &manager.change_folder(&parse(request)?)?),
            ("DELETE", ["folders"]) => {
                let body: ChangeFolder = parse(request)?;
                manager.remove_folder(&body)?;
                ok(200, &serde_json::json!({}))
            }
            ("POST", ["sessions", id, "files"]) => {
                ok(200, &manager.find_files(id, &parse(request)?)?)
            }
            ("POST", ["sessions", id, "fork"]) => ok(201, &manager.fork(id, &parse(request)?)?),
            ("GET", ["sessions", id, "changes"]) => ok(200, &manager.changes(id)?),
            ("POST", ["sessions", id, "stop"]) => ok(200, &manager.stop(id)?),
            ("DELETE", ["sessions", id]) => {
                manager.delete(id)?;
                ok(200, &serde_json::json!({}))
            }
            ("GET", ["host"]) => ok(
                200,
                &HostInfo {
                    host: HOST_NAME.into(),
                    build: self.build.clone(),
                    protocol: VersionRange([proto::PROTOCOL_MIN, proto::PROTOCOL_MAX]),
                },
            ),
            ("GET", ["host", "pi"]) => {
                let again = request.query.split('&').any(|q| q == "refresh=1");
                ok(200, &manager.pi.get(again).check())
            }
            _ => Err(Problem::new(404, "notFound", "there is nothing here")),
        }
    }
}

fn refuse(stream: &UnixStream, problem: Problem) -> std::io::Result<()> {
    let body = ApiError {
        error: problem.body,
    };
    let body = serde_json::to_string(&body).expect("API answers always serialize");
    wire::respond(stream, problem.status, &body)
}
