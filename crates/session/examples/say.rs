//! Sends a prompt to the newest session of a pi-host, and waits for the reply.
//! `scripts/app-smoke.sh` uses it beside the real app.
//!
//! Usage: say SOCKET PROMPT REPLY

use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use pi_session::{Host, Message, Room, SessionClient, When};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [socket, prompt, reply] = &args[..] else {
        return Err("usage: say SOCKET PROMPT REPLY".into());
    };
    let host = Host::at(socket);
    let session = host.sessions()?.first().ok_or("no session")?.id.to_string();
    let (tx, updates) = channel();
    let client = SessionClient::connect(host, &session, "say", move |update| {
        let _ = tx.send(update);
    });
    let mut room = Room::new(session, client);
    let message = Message {
        text: prompt.clone(),
        pictures: Vec::new(),
    };
    room.send(message, When::Soon);
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let items = format!("{:?}", room.chat.transcript.items);
        if items.contains(reply.as_str()) && !room.chat.is_working() {
            println!("Pi has answered.");
            return Ok(());
        }
        let left = deadline.saturating_duration_since(Instant::now());
        let update = updates.recv_timeout(left);
        room.apply([update.map_err(|_| format!("no such reply in {items}"))?]);
    }
}
