//! A connection to one session that mends itself.
//!
//! One thread connects, resumes and reads; for each connection, another one
//! writes. So [`SessionClient::send`] never waits for the host.

use std::hash::{BuildHasher, Hasher, RandomState};
use std::io;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, SystemTime};

use pi_session_protocol::{
    self as proto, Ack, Answer, ClientMessage, HostMessage, RefusalCode, Welcome,
};
use pi_session_wire::{self as wire, Closer, Sender};
use serde_json::Value;

use crate::host::{ApiFailure, Host, is_gone, refusal};

/// A command is sent again after a lost connection only while the host
/// surely still knows its key; after that it might run twice.
const RESEND_FOR: Duration = Duration::from_secs(proto::COMMAND_KEY_TTL.as_secs() - 60);
const FIRST_RETRY: Duration = Duration::from_millis(100);
const LAST_RETRY: Duration = Duration::from_secs(5);

/// Where a message is in a journal: its epoch and its number. A later epoch
/// comes after, also if its numbers are lower because the host lost some.
pub type Position = (u64, u64);

/// What happens in a session, in order.
#[derive(Debug, Clone)]
pub enum Update {
    /// Connected. What the client missed follows.
    Connected(Welcome),
    /// Everything so far is void; the whole session follows.
    Reset,
    /// A numbered message. Each one comes once.
    Message(HostMessage),
    /// The client has everything there is.
    CaughtUp,
    /// A command went to Pi; `id` is in Pi's response to it. If the
    /// connection was lost in between, this comes after all that the command
    /// did: it went to Pi after the message `after`.
    Accepted {
        key: String,
        id: String,
        after: Option<Position>,
    },
    /// A command will not run.
    Refused {
        key: String,
        problem: String,
        /// Because the user stopped Pi before Pi got it.
        withdrawn: bool,
    },
    /// The host could not use something this client sent.
    Error(String),
    /// The connection is lost. The client keeps trying.
    Lost(String),
    /// The session cannot be opened. The client has given up.
    Gone(String),
}

struct Outgoing {
    /// Commands have a key, and stay until they are acknowledged.
    key: Option<String>,
    line: String,
    /// The connection this was last sent on; 0 for none.
    sent_on: u64,
    first_sent: Option<SystemTime>,
}

#[derive(Default)]
struct State {
    outbox: Vec<Outgoing>,
    /// Numbers the connections. A writer stops when it is not the latest.
    connection: u64,
    closer: Option<Closer>,
    /// Begins every key. The host remembers the keys of a client's name, also
    /// those of an earlier client with that name.
    key_prefix: String,
    next_key: u64,
    closed: bool,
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
}

/// Dropping it closes the connection. The session carries on.
pub struct SessionClient(Arc<Shared>);

impl Drop for SessionClient {
    fn drop(&mut self) {
        let mut st = self.0.lock();
        st.closed = true;
        if let Some(closer) = st.closer.take() {
            closer.close();
        }
        self.0.changed.notify_all();
    }
}

impl SessionClient {
    /// Connects to a session. `client` names this client to the host and
    /// is in its log. `on_update` is called on the client's own thread.
    pub fn connect(
        host: Host,
        session: &str,
        client: &str,
        on_update: impl FnMut(Update) + Send + 'static,
    ) -> Self {
        let shared = Arc::<Shared>::default();
        // Each `RandomState` has its own random keys.
        let random = RandomState::new().build_hasher().finish();
        shared.lock().key_prefix = format!("k-{random:016x}");
        let connection = Connection {
            shared: shared.clone(),
            host,
            path: Host::live_path(session),
            client: client.to_owned(),
            on_update,
            at: None,
        };
        thread::Builder::new()
            .name("session".into())
            .spawn(move || connection.run())
            .expect("start a thread");
        Self(shared)
    }

    /// Sends a Pi command, a JSON object with a `type`, now or as soon as
    /// there is a connection. Returns its key.
    pub fn send(&self, command: Value) -> String {
        let mut st = self.0.lock();
        st.next_key += 1;
        let key = format!("{}-{}", st.key_prefix, st.next_key);
        let line = proto::encode(&ClientMessage::command(&key, command));
        self.push(&mut st, Some(key.clone()), line);
        key
    }

    pub fn answer(&self, answer: Answer) {
        let line = proto::encode(&ClientMessage::answer(answer));
        self.push(&mut self.0.lock(), None, line);
    }

    fn push(&self, st: &mut State, key: Option<String>, line: String) {
        st.outbox.push(Outgoing {
            key,
            line,
            sent_on: 0,
            first_sent: None,
        });
        self.0.changed.notify_all();
    }
}

/// How a connection ended.
enum End {
    Lost(String),
    Gone(String),
    /// The cache does not fit what the host has: connect again without it.
    StartOver,
}

impl From<io::Error> for End {
    fn from(e: io::Error) -> Self {
        End::Lost(e.to_string())
    }
}

struct Connection<F> {
    shared: Arc<Shared>,
    host: Host,
    path: String,
    client: String,
    on_update: F,
    /// The journal and position of the last message delivered.
    at: Option<(String, u64, u64)>,
}

impl<F: FnMut(Update)> Connection<F> {
    fn run(mut self) {
        let mut pause = FIRST_RETRY;
        loop {
            let mut worked = false;
            let end = self.once(&mut worked).unwrap_or_else(|end| end);
            let mut st = self.shared.lock();
            st.closer = None;
            // Ends this connection's writer.
            st.connection += 1;
            self.shared.changed.notify_all();
            if st.closed {
                return;
            }
            drop(st);
            match end {
                End::StartOver => continue,
                End::Gone(why) => {
                    (self.on_update)(Update::Gone(why));
                    return;
                }
                End::Lost(why) => (self.on_update)(Update::Lost(why)),
            }
            if worked {
                pause = FIRST_RETRY;
            }
            let st = self.shared.lock();
            let (st, _) = self
                .shared
                .changed
                .wait_timeout_while(st, pause, |st| !st.closed)
                .unwrap_or_else(|e| e.into_inner());
            if st.closed {
                return;
            }
            pause = (pause * 2).min(LAST_RETRY);
        }
    }

    /// One connection, from hello to its end.
    fn once(&mut self, worked: &mut bool) -> Result<End, End> {
        let opened = match wire::open(self.host.socket(), &self.path) {
            Err(e) if is_gone(&e) => {
                self.host.ensure().map_err(|e| End::Lost(e.to_string()))?;
                wire::open(self.host.socket(), &self.path)?
            }
            opened => opened?,
        };
        let (mut receiver, mut sender) = opened.map_err(|(status, body)| {
            let failure = refusal(status, &body);
            match &failure {
                ApiFailure::Refused(p) if status < 500 => End::Gone(p.message.clone()),
                _ => End::Lost(failure.to_string()),
            }
        })?;
        {
            let mut st = self.shared.lock();
            st.closer = Some(sender.closer()?);
            if st.closed {
                return Err(End::Lost(String::new()));
            }
        }
        sender.send([&*proto::encode(&ClientMessage::hello(&self.client))])?;
        let mut sender = Some(sender);
        while let Some(line) = receiver.receive()? {
            let message: HostMessage = proto::decode(&line)
                .map_err(|e| End::Lost(format!("a message this app does not know: {e}")))?;
            match message {
                HostMessage::WelcomeMessage(m) => {
                    let welcome = m.welcome;
                    let journal = welcome.journal.to_string();
                    let known = self.at.take_if(|at| at.0 != journal);
                    if known.is_some() {
                        (self.on_update)(Update::Reset);
                    }
                    let (epoch, seq) = self.at.as_ref().map_or((0, 0), |at| (at.1, at.2));
                    self.at = Some((journal.clone(), epoch, seq));
                    let resume = ClientMessage::resume_from(&journal, epoch, seq);
                    let mut s = sender
                        .take()
                        .ok_or(End::Lost("welcome came twice".into()))?;
                    s.send([&*proto::encode(&resume)])?;
                    (self.on_update)(Update::Connected(welcome));
                    self.start_writer(s);
                }
                HostMessage::RefusedMessage(m) => {
                    return Ok(End::Gone(format!(
                        "This app and its background process do not fit together: {}",
                        m.refused.reason
                    )));
                }
                HostMessage::ReplayMessage(m) => {
                    let Some(at) = &mut self.at else { continue };
                    if m.replay.reset {
                        (at.1, at.2) = (0, 0);
                        (self.on_update)(Update::Reset);
                    } else if u64::from(m.replay.from) <= at.2 {
                        // Some of what was delivered is not in the journal.
                        self.at = None;
                        (self.on_update)(Update::Reset);
                        return Ok(End::StartOver);
                    }
                }
                HostMessage::CaughtUpMessage(_) => {
                    *worked = true;
                    (self.on_update)(Update::CaughtUp);
                }
                HostMessage::AckMessage(m) => self.acknowledged(m.ack),
                HostMessage::ErrorMessage(m) => (self.on_update)(Update::Error(m.error.message)),
                message => {
                    let Some((epoch, seq)) = message.position() else {
                        continue;
                    };
                    // Open dialogs are sent again with their old numbers.
                    if let Some(at) = self.at.as_mut().filter(|at| seq > at.2) {
                        (at.1, at.2) = (epoch, seq);
                        (self.on_update)(Update::Message(message));
                    }
                }
            }
        }
        Ok(End::Lost("the connection was closed".into()))
    }

    fn acknowledged(&mut self, ack: Ack) {
        let key = ack.key;
        let mut st = self.shared.lock();
        let before = st.outbox.len();
        st.outbox.retain(|o| o.key.as_deref() != Some(&*key));
        let known = st.outbox.len() < before;
        drop(st);
        if known {
            (self.on_update)(match ack.id {
                Some(id) => Update::Accepted {
                    key,
                    id,
                    after: ack.epoch.zip(ack.seq),
                },
                None => Update::Refused {
                    key,
                    problem: ack.error.unwrap_or_default(),
                    withdrawn: ack.code == Some(RefusalCode::Withdrawn),
                },
            });
        }
    }

    /// Sends what waits, then whatever comes, until this connection is
    /// replaced or the client is dropped.
    fn start_writer(&mut self, mut sender: Sender) {
        let mut st = self.shared.lock();
        st.connection += 1;
        let me = st.connection;
        let now = SystemTime::now();
        let too_old = |o: &Outgoing| {
            o.first_sent
                .is_some_and(|t| now.duration_since(t).unwrap_or_default() > RESEND_FOR)
        };
        let dropped: Vec<String> = st
            .outbox
            .iter()
            .filter(|o| too_old(o))
            .filter_map(|o| o.key.clone())
            .collect();
        st.outbox.retain(|o| !too_old(o));
        drop(st);
        for key in dropped {
            let problem = "the connection was lost for too long to tell whether this arrived";
            (self.on_update)(Update::Refused {
                key,
                problem: problem.into(),
                withdrawn: false,
            });
        }

        let shared = self.shared.clone();
        thread::spawn(move || {
            loop {
                let mut st = shared.lock();
                let line = loop {
                    if st.closed || st.connection != me {
                        return;
                    }
                    if let Some(i) = st.outbox.iter().position(|o| o.sent_on != me) {
                        if st.outbox[i].key.is_none() {
                            break st.outbox.remove(i).line;
                        }
                        let o = &mut st.outbox[i];
                        o.sent_on = me;
                        o.first_sent.get_or_insert_with(SystemTime::now);
                        break o.line.clone();
                    }
                    st = shared.changed.wait(st).unwrap_or_else(|e| e.into_inner());
                };
                drop(st);
                if sender.send([&*line]).is_err() {
                    // The reader finds out too, and connects again.
                    return sender.close();
                }
            }
        });
    }
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;
