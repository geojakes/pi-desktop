//! The session API on a Unix socket. The paths and bodies are described in
//! `protocol/schema`; a cloud gateway serves the same ones.

use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use pi_session_protocol::{
    self as proto, ApiError, CreateSession, HostInfo, Retired, SessionList, VersionRange,
};
use pi_session_wire::{self as wire, Receiver, Request, Sender, is_same_user};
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
                eprintln!("pi-host: accept: {e}");
                thread::sleep(Duration::from_millis(100));
                continue;
            }
        };
        if !is_same_user(&stream) {
            eprintln!("pi-host: refused a connection from another user");
            continue;
        }
        let api = api.clone();
        thread::spawn(move || {
            if let Err(e) = api.connection(stream) {
                eprintln!("pi-host: client: {e}");
            }
        });
    }
}

type Answer = Result<(u16, String), Problem>;

fn ok(status: u16, body: &impl Serialize) -> Answer {
    let body = serde_json::to_string(body).expect("API answers always serialize");
    Ok((status, body))
}

impl Api {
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
            ("GET", ["sessions"]) => {
                let sessions = manager.list()?;
                ok(200, &SessionList { sessions })
            }
            ("POST", ["sessions"]) => {
                let body: CreateSession = serde_json::from_slice(&request.body)
                    .map_err(|e| Problem::new(400, "invalid", e.to_string()))?;
                ok(201, &manager.create(&body)?)
            }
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
