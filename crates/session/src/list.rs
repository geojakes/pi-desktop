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
    pub missing: bool,
    /// The user's answer about the folder's own Pi settings.
    pub trust: Option<bool>,
    /// The most recently active first.
    pub sessions: Vec<SessionInfo>,
}

impl Group {
    /// The last part of the path.
    pub fn name(&self) -> &str {
        let name = self.folder.trim_end_matches('/').rsplit('/').next();
        name.filter(|n| !n.is_empty()).unwrap_or(&self.folder)
    }
}

/// The archived sessions by folder, or the others and every listed folder.
/// The folder with the latest activity comes first, one without sessions last.
pub fn groups(list: &SessionList, archived: bool) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    let known = |path: &str| list.folders.iter().find(|f| *f.path == *path);
    let group = |path: &str| Group {
        folder: path.to_owned(),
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
            let shape = groups
                .iter()
                .map(|g| (g.name().to_owned(), g.sessions.len()));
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
