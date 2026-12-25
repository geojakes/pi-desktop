//! A connection to the host for as long as something is on the screen.

use std::marker::PhantomData;
use std::thread;

use pi_session_protocol::{
    self as proto, McpClientMessage, McpHostMessage, ProvidersClientMessage, ProvidersHostMessage,
};
use pi_session_wire as wire;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::host::{ApiFailure, Host, is_gone, refusal};

/// What a client says on one of the host's WebSockets.
pub trait Topic: Serialize {
    const PATH: &'static str;
    /// What the host says there.
    type Said: DeserializeOwned;
}

impl Topic for ProvidersClientMessage {
    const PATH: &'static str = "/providers/live";
    type Said = ProvidersHostMessage;
}

impl Topic for McpClientMessage {
    const PATH: &'static str = "/mcp/live";
    type Said = McpHostMessage;
}

/// Dropping it cancels what is being done.
pub struct Live<T> {
    sender: wire::Sender,
    closer: wire::Closer,
    topic: PhantomData<T>,
}

impl<T: Topic> Live<T> {
    /// Blocks until the host has answered. `on_update` is called on a thread
    /// of the client, last with the reason why the connection has ended.
    pub fn connect(
        host: &Host,
        mut on_update: impl FnMut(Result<T::Said, String>) + Send + 'static,
    ) -> Result<Self, ApiFailure> {
        let open = || wire::open(host.socket(), T::PATH);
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
                return Err(ApiFailure::Unreachable(
                    "it is from an older version, and is replaced when no session works".into(),
                ));
            }
            Err((status, body)) => return Err(refusal(status, &body)),
        };
        let closer = sender.closer()?;
        thread::Builder::new()
            .name(T::PATH.trim_start_matches('/').into())
            .spawn(move || {
                let why = loop {
                    match receiver.receive() {
                        // One of a newer host.
                        Ok(Some(line)) => {
                            if let Ok(message) = proto::decode(&line) {
                                on_update(Ok(message));
                            }
                        }
                        Ok(None) => break "The connection was closed.".into(),
                        Err(e) => break e.to_string(),
                    }
                };
                on_update(Err(why));
            })?;
        Ok(Self {
            sender,
            closer,
            topic: PhantomData,
        })
    }

    /// If it does not arrive, the connection has ended, and `on_update` says so.
    pub fn send(&mut self, message: &T) {
        let _ = self.sender.send([&*proto::encode(message)]);
    }
}

impl<T> Drop for Live<T> {
    fn drop(&mut self) {
        self.closer.close();
    }
}
