//! A session that a window has open, or has left with something on its way.

use std::collections::HashSet;

use pi_session_protocol::Status;
use serde_json::{Value, json};

use crate::chat::{Chat, Connection, Todo};
use crate::client::{SessionClient, Update};
use crate::message::{Message, When};
use crate::providers::Effect;
use crate::sent::Queued;

/// What came of some updates, for the prompt box.
#[derive(Debug, Default)]
pub struct Outcome {
    /// Not with Pi, so it goes back into the box, before what is there.
    pub back: Message,
    /// The draft is another one now.
    pub draft_changed: bool,
}

pub struct Room {
    pub id: String,
    pub chat: Chat,
    pub client: SessionClient,
    /// Pi is being stopped, to start with the user's new sign-ins.
    pub renewing: bool,
    /// What this Pi was asked. Its answers are for as long as it runs.
    asked: HashSet<&'static str>,
    /// The next Pi is to be asked which model it has.
    finding_model: bool,
}

impl Room {
    pub fn new(id: String, client: SessionClient) -> Self {
        Self {
            id,
            chat: Chat::new(),
            client,
            renewing: false,
            asked: HashSet::new(),
            finding_model: false,
        }
    }

    /// Before it is loaded, it is not known whether Pi is busy.
    pub fn can_send(&self) -> bool {
        let gone = matches!(self.chat.connection, Connection::Gone(_));
        self.chat.loaded && !gone && !self.renewing && !self.chat.is_compacting()
    }

    pub fn send(&mut self, message: Message, when: When) {
        let key = self.client.send(message.to_command(when));
        self.chat.prompt_sent(key, message);
    }

    /// Whether Pi has to stop, and [`Room::find_model`] after that: it has a
    /// model now, but not since it started. After a sign-in in the app, the
    /// host has stopped it already.
    pub fn is_behind(&self, told: &Effect) -> bool {
        let is_news = told.found_model || told.has_model && self.chat.needs_model;
        is_news && told.connected.is_none() && self.chat.loaded && !self.chat.is_working()
    }

    /// Shows which model there is now that a provider was connected. For that,
    /// Pi has to start: the host has stopped it, or is about to.
    pub fn find_model(&mut self) {
        self.chat.needs_model = false;
        self.finding_model = !self.chat.is_working();
        self.apply([]);
    }

    /// Has Pi go on after it stopped halfway. It still knows what it did.
    pub fn carry_on(&mut self) {
        let message = Message {
            text: "Continue".into(),
            pictures: Vec::new(),
        };
        self.send(message, When::Soon);
    }

    /// Stops Pi, and gets back what it has not read. Aborting alone would
    /// make it go on with its queue.
    pub fn stop(&mut self) {
        self.clear_queue(None);
        let key = self.client.send(json!({"type": "abort"}));
        self.chat.no_word_of(key);
    }

    /// Takes one message out of Pi's queue. Pi can only drop all of them, so
    /// the others go to it again.
    pub fn unqueue(&mut self, message: Queued) {
        self.clear_queue(Some(message));
    }

    fn clear_queue(&mut self, except: Option<Queued>) {
        let key = self.client.send(json!({"type": "clear_queue"}));
        self.chat.queue_cleared(key, except);
    }

    /// Asks Pi something about itself, once. This starts Pi if it does not
    /// run.
    pub fn ask(&mut self, what: &'static str) {
        if self.chat.loaded && self.asked.insert(what) {
            let key = self.client.send(json!({"type": what}));
            self.chat.no_word_of(key);
        }
    }

    /// Asks Pi also if it has answered before. The old answer stays until the
    /// new one is here.
    pub fn ask_again(&mut self, what: &'static str) {
        self.asked.remove(what);
        self.ask(what);
    }

    pub fn set(&mut self, command: Value) {
        if command["type"] == "set_model" {
            self.asked.remove("get_available_thinking_levels");
        }
        self.client.send(command);
    }

    /// Takes in updates, and answers those that need no user.
    pub fn apply(&mut self, updates: impl IntoIterator<Item = Update>) -> Outcome {
        let runs = |s: Status| matches!(s, Status::Idle | Status::Working);
        let before = self.chat.status;
        let unconfirmed = self.chat.unconfirmed().count();
        let mut back = Message::default();
        for update in updates {
            for todo in self.chat.apply(update) {
                match todo {
                    Todo::GiveBack(message) => back.add(message),
                    Todo::Send(message, when) => self.send(message, when),
                }
            }
        }
        if runs(before) && !runs(self.chat.status) {
            self.asked.clear();
        }
        // Only a Pi that runs is asked: looking at a session does not start
        // one.
        let live = self.chat.connection == Connection::Live;
        // Another Pi can have another model, after a provider was signed out.
        if live && (runs(self.chat.status) || std::mem::take(&mut self.finding_model)) {
            self.ask("get_state");
        }
        Outcome {
            draft_changed: !back.is_empty() || self.chat.unconfirmed().count() != unconfirmed,
            back,
        }
    }

    /// What is lost if the app dies now: the messages that may not have
    /// reached the host, and what is in the box.
    pub fn draft(&self, typed: Message) -> Message {
        let mut draft = Message::default();
        for message in self.chat.unconfirmed() {
            draft.add(message.clone());
        }
        draft.add(typed);
        draft
    }

    /// What the user should know of the session now. `None`: it is ready.
    pub fn doing(&self) -> Option<String> {
        match &self.chat.connection {
            Connection::Connecting => return Some("Opening…".into()),
            Connection::Lost(why) => return Some(format!("Connecting again… ({why})")),
            Connection::Gone(why) => return Some(format!("This session cannot be opened: {why}")),
            Connection::Live if !self.chat.loaded => return Some("Opening…".into()),
            Connection::Live => {}
        }
        let doing = match self.chat.status {
            _ if !self.chat.questions.is_empty() => "Pi needs your answer",
            _ if self.chat.is_compacting() => {
                "Pi is compacting the conversation. It takes messages again after that."
            }
            _ if self.chat.is_working() || self.renewing => "Pi is working…",
            Status::Starting | Status::Restarting => "Starting Pi…",
            Status::Failed => "Pi does not run",
            // A stopped Pi starts by itself with the next message.
            _ => return None,
        };
        Some(doing.into())
    }
}

impl AsRef<Room> for Room {
    fn as_ref(&self) -> &Room {
        self
    }
}

/// The sessions that the user has left, for as long as something of theirs can
/// still come back.
pub struct Left<T>(Vec<T>);

impl<T> Default for Left<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T: AsRef<Room>> Left<T> {
    /// Keeps a session, or lets it go if there is nothing to wait for.
    pub fn add(&mut self, session: T) {
        self.0.push(session);
        self.let_go();
    }

    /// Call after updates.
    pub fn let_go(&mut self) {
        self.0.retain(|s| !s.as_ref().chat.is_settled());
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut T> {
        self.0.iter_mut().find(|s| s.as_ref().id == id)
    }

    /// The user goes back to the session, or has deleted it.
    pub fn take(&mut self, id: &str) -> Option<T> {
        let i = self.0.iter().position(|s| s.as_ref().id == id)?;
        Some(self.0.remove(i))
    }
}
