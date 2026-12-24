//! Serves one session on a Unix socket: the session protocol as one JSON
//! object per LF-ended line.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use pi_session_protocol::{self as proto, ClientMessage};
use serde_json::json;

use crate::session::Session;

/// The longest line a client may send. Prompts can carry images as base64.
const MAX_LINE: u64 = 64 * 1024 * 1024;
/// A client that reads nothing for this long is disconnected. It can come
/// back and resume.
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

/// Binds `path`, readable only by this user. Takes over the socket file of a
/// host that is gone, but not that of a running one.
pub fn bind(path: &Path) -> std::io::Result<UnixListener> {
    if UnixStream::connect(path).is_ok() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AddrInUse,
            "another host is listening there",
        ));
    }
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_socket() => std::fs::remove_file(path)?,
        Ok(_) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "there is a file that is not a socket",
            ));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// Accepts clients until the process exits.
pub fn serve(session: &Arc<Session>, listener: UnixListener) {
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
        let session = session.clone();
        thread::spawn(move || {
            if let Err(e) = client(&session, stream) {
                eprintln!("pi-host: client: {e}");
            }
        });
    }
}

fn is_same_user(stream: &UnixStream) -> bool {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let peer = nix::sys::socket::getsockopt(stream, nix::sys::socket::sockopt::PeerCredentials)
        .map(|c| nix::unistd::Uid::from_raw(c.uid()));
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let peer = nix::unistd::getpeereid(stream).map(|(uid, _)| uid);
    peer.is_ok_and(|uid| uid == nix::unistd::geteuid())
}

struct Lines {
    reader: BufReader<UnixStream>,
}

impl Lines {
    /// The next line that is not empty; `None` when the client is gone.
    fn next(&mut self) -> std::io::Result<Option<String>> {
        loop {
            let mut buf = Vec::new();
            (&mut self.reader)
                .take(MAX_LINE)
                .read_until(b'\n', &mut buf)?;
            if buf.pop_if(|b| *b == b'\n').is_none() {
                // The end, a line cut short, or one that is too long.
                return Ok(None);
            }
            buf.pop_if(|b| *b == b'\r');
            if !buf.is_empty() {
                return Ok(Some(String::from_utf8_lossy(&buf).into_owned()));
            }
        }
    }
}

fn client(session: &Arc<Session>, mut stream: UnixStream) -> std::io::Result<()> {
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    let mut lines = Lines {
        reader: BufReader::new(stream.try_clone()?),
    };

    // Before hello there is no session client, so answer directly.
    let (name, protocol) = loop {
        let Some(line) = lines.next()? else {
            return Ok(());
        };
        let refusal = match proto::decode::<ClientMessage>(&line) {
            Ok(ClientMessage::HelloMessage(m)) => {
                let [low, high] = m.hello.protocol.0;
                let chosen = high.min(proto::PROTOCOL_MAX);
                if chosen >= low.max(proto::PROTOCOL_MIN) {
                    break (m.hello.client.to_string(), chosen);
                }
                let supported = [proto::PROTOCOL_MIN, proto::PROTOCOL_MAX];
                json!({"refused": {
                    "reason": format!("this host speaks protocol {}-{}", supported[0], supported[1]),
                    "supported": supported,
                }})
            }
            Ok(_) => json!({"error": {"message": "the first message must be hello"}}),
            Err(e) => {
                let message = format!("not a valid client message: {e}");
                let reply = json!({"error": {"message": message}});
                stream.write_all(proto::encode(&reply).as_bytes())?;
                continue;
            }
        };
        return stream.write_all(proto::encode(&refusal).as_bytes());
    };

    let conn = session.join(protocol);
    let writer = {
        let session = session.clone();
        thread::spawn(move || {
            while let Some(messages) = session.next(conn) {
                if stream.write_all(messages.concat().as_bytes()).is_err() {
                    break;
                }
            }
            // Also ends the reader below.
            let _ = stream.shutdown(std::net::Shutdown::Both);
        })
    };
    while let Ok(Some(line)) = lines.next() {
        match proto::decode::<ClientMessage>(&line) {
            Ok(ClientMessage::HelloMessage(_)) => {
                session.error(conn, "hello was already sent on this connection")
            }
            Ok(ClientMessage::ResumeFromMessage(m)) => {
                let from = m.resume_from;
                session.resume(conn, &from.journal, from.epoch, from.seq);
            }
            Ok(ClientMessage::CommandMessage(m)) => session.command(conn, &name, &m.key, m.command),
            Ok(ClientMessage::AnswerMessage(m)) => session.answer(conn, m.answer),
            Err(e) => session.error(conn, &format!("not a valid client message: {e}")),
        }
    }
    session.leave(conn);
    let _ = writer.join();
    Ok(())
}
