//! The session API on a Unix socket, for both ends: pi-host serves it, and
//! the app and the tests use it.
//!
//! A connection carries one HTTP/1.1 request. `GET /sessions/:id/live` turns
//! it into a WebSocket whose text messages are session protocol messages,
//! one each. The paths and bodies are in `protocol/schema`.

#![cfg(unix)]

pub mod log;
pub mod panics;

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tungstenite::protocol::{Role, WebSocket, WebSocketConfig};
use tungstenite::{Error, Message};

/// The longest message. Prompts and records can carry images as base64.
const MAX_MESSAGE: usize = 64 * 1024 * 1024;
/// The longest head and body of a request that is not a WebSocket.
const MAX_HEAD: u64 = 16 * 1024;
const MAX_BODY: u64 = 1024 * 1024;
/// The other end gets this long to take or send something.
const IO_TIMEOUT: Duration = Duration::from_secs(30);

fn invalid(problem: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, problem)
}

/// Whether the process at the other end runs as this user.
pub fn is_same_user(stream: &UnixStream) -> bool {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let peer = nix::sys::socket::getsockopt(stream, nix::sys::socket::sockopt::PeerCredentials)
        .map(|c| nix::unistd::Uid::from_raw(c.uid()));
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let peer = nix::unistd::getpeereid(stream).map(|(uid, _)| uid);
    peer.is_ok_and(|uid| uid == nix::unistd::geteuid())
}

// ----- the WebSocket -----

/// One end's view of the socket. Reading a ping makes the reader write a
/// pong while the other thread may be writing a message. tungstenite hands
/// over whole frames, and each `write` here writes all it gets under one
/// lock, so frames never mix.
struct Shared {
    read: UnixStream,
    write: Arc<Mutex<UnixStream>>,
}

impl Read for Shared {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.read.read(buf)
    }
}

impl Write for Shared {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.write
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .write_all(buf)?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Reads messages from a live connection.
pub struct Receiver(WebSocket<Shared>);
/// Writes messages to a live connection.
pub struct Sender(WebSocket<Shared>);

fn split(stream: UnixStream, already_read: Vec<u8>, role: Role) -> io::Result<(Receiver, Sender)> {
    set_timeout(stream.set_read_timeout(None))?;
    set_timeout(stream.set_write_timeout(Some(IO_TIMEOUT)))?;
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE));
    let write = Arc::new(Mutex::new(stream.try_clone()?));
    let half = |read| Shared {
        read,
        write: write.clone(),
    };
    let sender = WebSocket::from_raw_socket(half(stream.try_clone()?), role, Some(config));
    let receiver = WebSocket::from_partially_read(half(stream), already_read, role, Some(config));
    Ok((Receiver(receiver), Sender(sender)))
}

impl Receiver {
    /// The next message; `None` when the other end is gone.
    pub fn receive(&mut self) -> io::Result<Option<String>> {
        loop {
            match self.0.read() {
                Ok(Message::Text(text)) => return Ok(Some(text.to_string())),
                Ok(Message::Binary(_)) => return Err(invalid("a binary message")),
                Ok(Message::Close(_)) => return Ok(None),
                Ok(_) => {}
                Err(Error::ConnectionClosed | Error::AlreadyClosed) => return Ok(None),
                Err(Error::Io(e)) => return Err(e),
                Err(e) => return Err(invalid(e)),
            }
        }
    }
}

impl Sender {
    /// Sends messages together. A trailing LF is left out.
    pub fn send<'a>(&mut self, messages: impl IntoIterator<Item = &'a str>) -> io::Result<()> {
        let io = |e| match e {
            Error::Io(e) => e,
            e => invalid(e),
        };
        for m in messages {
            let text = m.strip_suffix('\n').unwrap_or(m);
            self.0.write(Message::text(text)).map_err(io)?;
        }
        self.0.flush().map_err(io)
    }

    /// Something that ends the connection from any thread, also while the
    /// other end reads nothing.
    pub fn closer(&self) -> io::Result<Closer> {
        self.0.get_ref().read.try_clone().map(Closer)
    }

    /// Says goodbye and ends the connection.
    pub fn close(mut self) {
        let _ = self.0.close(None);
        let _ = self.0.get_ref().read.shutdown(Shutdown::Both);
    }
}

pub struct Closer(UnixStream);

impl Closer {
    pub fn close(&self) {
        let _ = self.0.shutdown(Shutdown::Both);
    }
}

// ----- HTTP, the server's end -----

pub struct Request {
    pub method: String,
    /// Without the query.
    pub path: String,
    pub query: String,
    pub body: Vec<u8>,
    /// The client asks for a WebSocket: its key, and what it sent early.
    websocket: Option<(String, Vec<u8>)>,
}

/// For the result of setting a socket's timeout. macOS refuses that when the
/// other end is gone. Then reads and writes return at once, so the timeout
/// is not missed, and what the other end sent before is still there to read.
pub fn set_timeout(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(e) if e.kind() == io::ErrorKind::InvalidInput => Ok(()),
        result => result,
    }
}

/// Reads the connection's request. `None` if the client left without one.
pub fn read_request(stream: &UnixStream) -> io::Result<Option<Request>> {
    set_timeout(stream.set_read_timeout(Some(IO_TIMEOUT)))?;
    set_timeout(stream.set_write_timeout(Some(IO_TIMEOUT)))?;
    let mut reader = BufReader::new(stream);
    let head = read_head(&mut reader)?;
    if head.is_empty() {
        return Ok(None);
    }
    let mut headers = [httparse::EMPTY_HEADER; 32];
    let mut parsed = httparse::Request::new(&mut headers);
    if !parsed.parse(&head).map_err(invalid)?.is_complete() {
        return Err(invalid("a request cut short"));
    }
    let target = parsed.path.unwrap_or_default();
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut request = Request {
        method: parsed.method.unwrap_or_default().to_owned(),
        path: path.to_owned(),
        query: query.to_owned(),
        body: Vec::new(),
        websocket: None,
    };
    let upgrades =
        header(parsed.headers, "upgrade").is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
    if upgrades && let Some(key) = header(parsed.headers, "sec-websocket-key") {
        request.websocket = Some((key.to_owned(), reader.buffer().to_vec()));
    } else {
        request.body = read_body(&mut reader, parsed.headers, 0)?;
    }
    Ok(Some(request))
}

impl Request {
    pub fn wants_websocket(&self) -> bool {
        self.websocket.is_some()
    }

    /// Accepts the WebSocket that `wants_websocket` announced.
    pub fn accept(self, mut stream: UnixStream) -> io::Result<(Receiver, Sender)> {
        let (key, early) = self.websocket.ok_or_else(|| invalid("not a WebSocket"))?;
        let accept = tungstenite::handshake::derive_accept_key(key.as_bytes());
        write!(
            stream,
            "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
             Sec-WebSocket-Accept: {accept}\r\n\r\n"
        )?;
        split(stream, early, Role::Server)
    }
}

/// Answers the connection's request with JSON.
pub fn respond(mut stream: &UnixStream, status: u16, json: &str) -> io::Result<()> {
    let reason = match status {
        200 => "OK",
        201 => "Created",
        400 => "Bad Request",
        404 => "Not Found",
        409 => "Conflict",
        _ => "Internal Server Error",
    };
    let answer = format!(
        "HTTP/1.1 {status} {reason}\r\nConnection: close\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\n\r\n{json}",
        json.len()
    );
    stream.write_all(answer.as_bytes())
}

// ----- HTTP, the client's end -----

/// Sends one request and returns the status and body of the answer.
/// `patience` is how long the host may take.
pub fn request(
    socket: &Path,
    method: &str,
    target: &str,
    body: &str,
    patience: Duration,
) -> io::Result<(u16, Vec<u8>)> {
    let mut stream = connect(socket)?;
    set_timeout(stream.set_read_timeout(Some(patience)))?;
    let head = format!(
        "{method} {target} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    stream.write_all((head + body).as_bytes())?;
    read_answer(&mut BufReader::new(&stream))
}

/// Opens the WebSocket at `target`. If the host answers with something
/// else, returns that answer.
#[allow(clippy::type_complexity)]
pub fn open(socket: &Path, target: &str) -> io::Result<Result<(Receiver, Sender), (u16, Vec<u8>)>> {
    let mut stream = connect(socket)?;
    set_timeout(stream.set_read_timeout(Some(IO_TIMEOUT)))?;
    let key = tungstenite::handshake::client::generate_key();
    write!(
        stream,
        "GET {target} HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
         Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {key}\r\n\r\n"
    )?;
    let mut reader = BufReader::new(&stream);
    let head = read_head(&mut reader)?;
    let mut headers = [httparse::EMPTY_HEADER; 32];
    let mut answer = httparse::Response::new(&mut headers);
    if !answer.parse(&head).map_err(invalid)?.is_complete() {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let status = answer.code.unwrap_or(0);
    if status != 101 {
        let body = read_body(&mut reader, answer.headers, u64::MAX)?;
        return Ok(Err((status, body)));
    }
    let accept = tungstenite::handshake::derive_accept_key(key.as_bytes());
    if header(answer.headers, "sec-websocket-accept") != Some(&accept) {
        return Err(invalid("not a WebSocket server"));
    }
    let early = reader.buffer().to_vec();
    split(stream, early, Role::Client).map(Ok)
}

fn connect(socket: &Path) -> io::Result<UnixStream> {
    let stream = UnixStream::connect(socket)?;
    if !is_same_user(&stream) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the host belongs to another user",
        ));
    }
    set_timeout(stream.set_write_timeout(Some(IO_TIMEOUT)))?;
    Ok(stream)
}

fn read_answer(reader: &mut impl BufRead) -> io::Result<(u16, Vec<u8>)> {
    let head = read_head(reader)?;
    let mut headers = [httparse::EMPTY_HEADER; 32];
    let mut answer = httparse::Response::new(&mut headers);
    if !answer.parse(&head).map_err(invalid)?.is_complete() {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let body = read_body(reader, answer.headers, u64::MAX)?;
    Ok((answer.code.unwrap_or(0), body))
}

// ----- both ends -----

/// Reads up to and including the empty line. Empty if there is nothing.
fn read_head(reader: &mut impl BufRead) -> io::Result<Vec<u8>> {
    let mut head = Vec::new();
    let mut limited = reader.take(MAX_HEAD);
    loop {
        let n = limited.read_until(b'\n', &mut head)?;
        if head.ends_with(b"\r\n\r\n") || (n == 0 && head.is_empty()) {
            return Ok(head);
        }
        if n == 0 {
            return Err(invalid("a message cut short, or too long"));
        }
    }
}

fn header<'a>(headers: &[httparse::Header<'a>], name: &str) -> Option<&'a str> {
    let h = headers.iter().find(|h| h.name.eq_ignore_ascii_case(name))?;
    std::str::from_utf8(h.value).ok().map(str::trim)
}

fn read_body(
    reader: &mut impl BufRead,
    headers: &[httparse::Header],
    max: u64,
) -> io::Result<Vec<u8>> {
    let length: u64 = match header(headers, "content-length") {
        Some(n) => n.parse().map_err(invalid)?,
        None => 0,
    };
    if length > max.max(MAX_BODY) {
        return Err(invalid("a body that is too long"));
    }
    let mut body = Vec::new();
    if reader.take(length).read_to_end(&mut body)? as u64 != length {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::thread;

    fn socket(name: &str) -> (std::path::PathBuf, UnixListener) {
        let path = std::path::PathBuf::from(format!("/tmp/pi-wire-{name}-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        (path, listener)
    }

    #[test]
    fn a_request_and_its_answer() {
        let (path, listener) = socket("http");
        let server = thread::spawn(move || {
            let (s, _) = listener.accept().unwrap();
            let r = read_request(&s).unwrap().unwrap();
            assert_eq!((r.method.as_str(), r.path.as_str()), ("POST", "/sessions"));
            assert_eq!(
                (r.query.as_str(), r.body.as_slice()),
                ("a=1", &b"{\"x\":1}"[..])
            );
            assert!(!r.wants_websocket());
            respond(&s, 409, "{\"no\":true}").unwrap();
            // A client that goes away without a word is not an error.
            let (s, _) = listener.accept().unwrap();
            assert!(read_request(&s).unwrap().is_none());
        });
        let wait = Duration::from_secs(10);
        let (status, body) = request(&path, "POST", "/sessions?a=1", "{\"x\":1}", wait).unwrap();
        assert_eq!((status, body.as_slice()), (409, &b"{\"no\":true}"[..]));
        drop(UnixStream::connect(&path).unwrap());
        server.join().unwrap();
        std::fs::remove_file(path).unwrap();
    }

    /// Pings make the reading thread answer while the writing thread sends
    /// large messages. No frame may land inside another.
    #[test]
    fn pongs_do_not_break_messages() {
        let (path, listener) = socket("ping");
        const N: usize = 200;
        let server = thread::spawn(move || {
            let (s, _) = listener.accept().unwrap();
            let r = read_request(&s).unwrap().unwrap();
            assert!(r.wants_websocket());
            let (mut rx, mut tx) = r.accept(s).unwrap();
            let writer = thread::spawn(move || {
                let big = "x".repeat(300_000);
                for i in 0..N {
                    tx.send([format!("{i}{big}\n").as_str()]).unwrap();
                }
                tx
            });
            assert_eq!(rx.receive().unwrap().as_deref(), Some("done"));
            writer.join().unwrap().close();
        });
        let (mut rx, mut tx) = open(&path, "/live").unwrap().ok().unwrap();
        let pings = thread::spawn(move || {
            for _ in 0..N {
                tx.0.send(Message::Ping(vec![1; 100].into())).unwrap();
            }
            tx
        });
        for i in 0..N {
            let m = rx.receive().unwrap().unwrap();
            assert!(m.starts_with(&i.to_string()) && m.ends_with('x'));
        }
        pings.join().unwrap().send(["done"]).unwrap();
        assert_eq!(rx.receive().ok().flatten(), None, "closed");
        server.join().unwrap();
        std::fs::remove_file(path).unwrap();
    }
}
