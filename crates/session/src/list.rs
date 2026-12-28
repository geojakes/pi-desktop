//! The list of sessions and folders, kept up to date.

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use pi_session_protocol::{self as proto, SessionInfo, SessionList};
use pi_session_wire::{self as wire, Closer};

use crate::host::{ApiFailure, Host, is_gone, refusal};

const FIRST_RETRY: Duration = Duration::from_millis(100);
const LAST_RETRY: Duration = Duration::from_secs(5);
/// How often to ask a host that is too old to tell.
const POLL: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
pub enum ListUpdate {
    /// The whole list, as it is now.
    List(SessionList),
    /// The connection is lost, or a host refuses. The client keeps trying.
    Lost(String),
}

#[derive(Default)]
struct State {
    closed: bool,
    closer: Option<Closer>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Returns whether the client is still wanted after `time`.
    fn pause(&self, time: Duration) -> bool {
        let (st, _) = self
            .changed
            .wait_timeout_while(self.lock(), time, |st| !st.closed)
            .unwrap_or_else(|e| e.into_inner());
        !st.closed
    }
}

/// Dropping it closes the connection.
pub struct ListClient(Arc<Shared>);

impl Drop for ListClient {
    fn drop(&mut self) {
        let mut st = self.0.lock();
        st.closed = true;
        if let Some(closer) = st.closer.take() {
            closer.close();
        }
        self.0.changed.notify_all();
    }
}

enum End {
    Lost(String),
    /// The host is from before this list, and was asked once.
    TooOld,
}

impl<E: ToString> From<E> for End {
    fn from(e: E) -> Self {
        End::Lost(e.to_string())
    }
}

impl ListClient {
    /// `on_update` is called on the client's own thread.
    pub fn connect(host: Host, mut on_update: impl FnMut(ListUpdate) + Send + 'static) -> Self {
        let shared = Arc::<Shared>::default();
        let client = Self(shared.clone());
        let run = move || {
            let mut pause = FIRST_RETRY;
            loop {
                let mut worked = false;
                let end = watch(&host, &shared, &mut |list| {
                    worked = true;
                    on_update(ListUpdate::List(list));
                });
                shared.lock().closer = None;
                if worked {
                    pause = FIRST_RETRY;
                }
                let rest = match end {
                    Ok(never) => match never {},
                    Err(End::TooOld) => POLL,
                    Err(End::Lost(why)) => {
                        if shared.lock().closed {
                            return;
                        }
                        on_update(ListUpdate::Lost(why));
                        pause
                    }
                };
                if !shared.pause(rest) {
                    return;
                }
                pause = (pause * 2).min(LAST_RETRY);
            }
        };
        thread::Builder::new()
            .name("session list".into())
            .spawn(run)
            .expect("start a thread");
        client
    }
}

/// One connection, until it ends.
fn watch(
    host: &Host,
    shared: &Shared,
    on_list: &mut impl FnMut(SessionList),
) -> Result<std::convert::Infallible, End> {
    let open = || wire::open(host.socket(), "/sessions/live");
    let opened = match open() {
        Err(e) if is_gone(&e) => {
            host.ensure()?;
            open()?
        }
        opened => opened?,
    };
    let (mut receiver, sender) = match opened {
        Ok(ends) => ends,
        Err((404, _)) => {
            // An update that waits for a busy session. Perhaps it is done.
            host.update()?;
            on_list(host.list()?);
            return Err(End::TooOld);
        }
        Err((status, body)) => {
            let failure: ApiFailure = refusal(status, &body);
            return Err(failure.into());
        }
    };
    {
        let mut st = shared.lock();
        if st.closed {
            return Err(End::Lost(String::new()));
        }
        st.closer = Some(sender.closer()?);
    }
    while let Some(line) = receiver.receive()? {
        on_list(proto::decode(&line)?);
    }
    Err(End::Lost("the connection was closed".into()))
}

/// A folder in the sidebar, with its sessions.
#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    pub folder: String,
    /// What to call it in the list.
    pub name: String,
    pub missing: bool,
    /// The user's answer about the folder's own Pi settings.
    pub trust: Option<bool>,
    /// The most recently active first.
    pub sessions: Vec<SessionInfo>,
}

/// What is between the parts of a path.
const SEPARATORS: &[char] = if cfg!(windows) { &['\\', '/'] } else { &['/'] };

/// The last part of the path, with as many of those before it as it takes to
/// tell it from the `others`.
fn name(folder: &str, others: &[&str]) -> String {
    let parts = |path: &str| -> Vec<String> {
        let parts = path.split(SEPARATORS).filter(|p| !p.is_empty()).rev();
        parts.map(str::to_owned).collect()
    };
    let mine = parts(folder);
    let shared = |other: &&str| {
        let other = parts(other);
        mine.iter().zip(&other).take_while(|(a, b)| a == b).count()
    };
    let others = others.iter().filter(|o| **o != folder);
    let shared = others.map(shared).max().unwrap_or(0);
    if shared >= mine.len() {
        return folder.to_owned();
    }
    let mut parts = mine[..=shared].to_vec();
    parts.reverse();
    parts.join(std::path::MAIN_SEPARATOR_STR)
}

/// The archived sessions by folder, or the others and every listed folder.
/// The folder with the latest activity comes first, one without sessions last.
pub fn groups(list: &SessionList, archived: bool) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    let known = |path: &str| list.folders.iter().find(|f| *f.path == *path);
    let group = |path: &str| Group {
        folder: path.to_owned(),
        name: String::new(),
        missing: known(path).is_some_and(|f| f.missing),
        trust: known(path).and_then(|f| f.trust),
        sessions: Vec::new(),
    };
    // The list starts with the latest.
    for session in list.sessions.iter().filter(|s| s.archived == archived) {
        let path = session.workspace.folder.as_str();
        let i = groups.iter().position(|g| g.folder == path);
        let i = i.unwrap_or_else(|| {
            groups.push(group(path));
            groups.len() - 1
        });
        groups[i].sessions.push(session.clone());
    }
    if !archived {
        for folder in &list.folders {
            if !groups.iter().any(|g| g.folder == *folder.path) {
                groups.push(group(&folder.path));
            }
        }
    }
    let folders: Vec<_> = groups.iter().map(|g| g.folder.clone()).collect();
    let folders: Vec<_> = folders.iter().map(String::as_str).collect();
    for group in &mut groups {
        group.name = name(&group.folder, &folders);
    }
    groups
}

/// How long ago, in one word.
pub fn ago(then_ms: u64, now_ms: u64) -> String {
    let minutes = now_ms.saturating_sub(then_ms) / 60_000;
    match minutes {
        0 => "now".into(),
        1..60 => format!("{minutes}m"),
        60..1440 => format!("{}h", minutes / 60),
        1440..10080 => format!("{}d", minutes / 1440),
        _ => format!("{}w", minutes / 10080),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use serde_json::json;

    #[test]
    fn the_sidebar_groups_sessions_by_folder() {
        let session = |id: &str, folder: &str, archived: bool| {
            json!({"id": id, "workspace": {"folder": folder}, "createdAt": 1, "updatedAt": 2,
                "status": "idle", "needsInput": false, "archived": archived})
        };
        let list: SessionList = serde_json::from_value(json!({
            "sessions": [session("1", "/x/b", false), session("2", "/x/a", false),
                session("3", "/x/b", false), session("4", "/x/gone", true)],
            "folders": [{"path": "/x/a", "trust": false}, {"path": "/x/b", "missing": true},
                {"path": "/x/empty"}],
        }))
        .unwrap();
        let shape = |archived: bool| -> Vec<(String, usize)> {
            let groups = groups(&list, archived);
            let shape = groups.iter().map(|g| (g.name.clone(), g.sessions.len()));
            shape.collect()
        };
        let named = |n: &str, count: usize| (n.to_owned(), count);
        assert_eq!(
            shape(false),
            [named("b", 2), named("a", 1), named("empty", 0)]
        );
        assert_eq!(shape(true), [named("gone", 1)]);
        let shown = groups(&list, false);
        assert!(shown[0].missing && !shown[1].missing);
        assert_eq!(shown[1].trust, Some(false));
    }

    /// A host from before the live list is asked for the list again and again,
    /// and each time also whether it can be replaced now.
    #[cfg(unix)]
    #[test]
    fn a_host_that_is_too_old_is_replaced_when_it_can_be() {
        let dir = std::env::temp_dir().join(format!("pi-old-host-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (socket, calls) = (dir.join("sock"), dir.join("calls"));
        let _ = std::fs::remove_file(&socket);
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                let request = wire::read_request(&stream).unwrap().unwrap();
                let (status, body) = match request.wants_websocket() {
                    true => (404, r#"{"error": {"code": "notFound", "message": "no"}}"#),
                    false => (200, r#"{"sessions": [], "folders": []}"#),
                };
                wire::respond(&stream, status, body).unwrap();
            }
        });
        let script = format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\necho '{{\"socket\": \"{}\", \"outdated\": false}}'\n",
            calls.display(),
            socket.display()
        );
        let pi_host = dir.join("pi-host");
        std::fs::write(&pi_host, script).unwrap();
        let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        std::fs::set_permissions(&pi_host, mode).unwrap();
        let host = Host::start(crate::Starter {
            pi_host,
            home: dir.clone(),
            launch_agent: None,
            serve_args: Vec::new(),
        })
        .unwrap();

        let (tx, lists) = std::sync::mpsc::channel();
        let client = ListClient::connect(host, move |update| tx.send(update).unwrap());
        let update = lists.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(matches!(update, ListUpdate::List(_)), "{update:?}");
        drop(client);
        let calls = std::fs::read_to_string(&calls).unwrap();
        let calls: Vec<_> = calls.lines().collect();
        // One for `Host::start`, one before the list.
        assert_eq!(calls.len(), 2, "{calls:?}");
        assert!(!calls[1].contains("--any-build"), "only that replaces it");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn folders_with_the_same_name_can_be_told_apart() {
        let all = ["/a/api", "/b/api", "/x/b/api", "/a/web", "/"];
        let names: Vec<_> = all.iter().map(|f| name(f, &all)).collect();
        let expected = ["a/api", "/b/api", "x/b/api", "web", "/"];
        for (name, expected) in names.iter().zip(expected) {
            assert_eq!(Path::new(name), Path::new(expected));
        }
    }

    #[test]
    fn how_long_ago() {
        let minute = 60_000;
        let day = 24 * 60 * minute;
        let cases = [
            (0, "now"),
            (59 * minute, "59m"),
            (day - 1, "23h"),
            (6 * day, "6d"),
            (30 * day, "4w"),
        ];
        for (time, word) in cases {
            assert_eq!(ago(1000, 1000 + time), word);
        }
        assert_eq!(ago(2000, 1000), "now", "the clock was changed");
    }
}
