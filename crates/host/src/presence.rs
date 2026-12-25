//! Whether somebody could answer a question: how long no client has been
//! connected.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

/// How long a question waits when no client is connected.
pub const UNATTENDED: std::time::Duration = std::time::Duration::from_secs(30 * 60);

struct State {
    clients: usize,
    /// When the last one left. `Instant` stands still while a Mac sleeps.
    left: Instant,
}

/// Shared by everything that a client can be connected to.
pub struct Presence(Mutex<State>);

/// One client. Dropping it says that the client has gone.
pub struct Present(Arc<Presence>);

impl Presence {
    pub fn new() -> Arc<Self> {
        Arc::new(Self(Mutex::new(State {
            clients: 0,
            left: Instant::now(),
        })))
    }

    pub fn enter(self: &Arc<Self>) -> Present {
        self.lock().clients += 1;
        Present(self.clone())
    }

    /// Since when nobody has been connected, or `None` if somebody is.
    pub fn nobody_since(&self) -> Option<Instant> {
        let st = self.lock();
        (st.clients == 0).then_some(st.left)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Drop for Present {
    fn drop(&mut self) {
        let mut st = self.0.lock();
        st.clients -= 1;
        st.left = Instant::now();
    }
}
