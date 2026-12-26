//! What a window shows of a session: the transcript, open questions, and
//! what Pi is doing.

use std::collections::HashSet;

use pi_session_protocol::{
    Answer, Dialog, DialogClosedReason, GivenAnswer, HostMessage, Status, StatusMessage,
};
use serde_json::Value;

use crate::client::{Position, Update};
use crate::controls::Controls;
use crate::events::Event;
use crate::mcp::pi_notice;
use crate::message::{Message, When};
use crate::sent::{End, Fate, Queue, Queued, Response, Sent, What};
use crate::transcript::{Transcript, TranscriptItem};
use crate::trouble::Trouble;

#[derive(Debug, Clone, PartialEq)]
pub enum Connection {
    Connecting,
    Live,
    /// Lost, and trying again.
    Lost(String),
    Gone(String),
}

/// A question from an extension that waits for the user.
#[derive(Debug, Clone)]
pub struct Question {
    pub dialog: Dialog,
    /// What the user chose here, until the host confirms it.
    pub answer: Option<String>,
}

/// What the user can say to a question.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    Yes,
    No,
    /// An option of the list, or a text.
    Value(String),
    Cancel,
}

impl Reply {
    /// Exactly one field may be set: Pi takes an answer that says
    /// `cancelled` for a refusal, whatever else is in it.
    fn to_answer(&self, dialog: &str) -> Answer {
        let mut answer = Answer {
            dialog: dialog.to_owned(),
            confirmed: None,
            value: None,
            cancelled: None,
        };
        match self {
            Self::Yes => answer.confirmed = Some(true),
            Self::No => answer.confirmed = Some(false),
            Self::Value(value) => answer.value = Some(value.clone()),
            Self::Cancel => answer.cancelled = Some(true),
        }
        answer
    }

    /// What another window answered, or this one before it was closed. The
    /// host does not tell what was typed.
    fn of(answer: &GivenAnswer) -> Option<Self> {
        match (answer.confirmed, &answer.value, answer.cancelled) {
            (Some(true), ..) => Some(Self::Yes),
            (Some(false), ..) => Some(Self::No),
            (_, Some(value), _) => Some(Self::Value(value.clone())),
            (.., Some(true)) => Some(Self::Cancel),
            _ => None,
        }
    }

    /// What the transcript says of it.
    fn shown(&self) -> String {
        match self {
            Self::Yes => "Yes".into(),
            Self::No => "No".into(),
            Self::Value(value) => value.clone(),
            Self::Cancel => "Cancelled".into(),
        }
    }
}

/// What the window has to do after an update.
#[derive(Debug, Clone, PartialEq)]
pub enum Todo {
    /// This is not with Pi, so the user gets it back.
    GiveBack(Message),
    /// Send this to Pi, again.
    Send(Message, When),
}

#[derive(Debug)]
pub struct Chat {
    pub transcript: Transcript,
    pub status: Status,
    pub connection: Connection,
    /// The whole session has been replayed.
    pub loaded: bool,
    pub questions: Vec<Question>,
    /// Pi has no model that it can use, and must be restarted once the user
    /// has signed in to one.
    pub needs_model: bool,
    /// The latest run ended because of the user's sign-in.
    pub trouble: Option<Trouble>,
    pub controls: Controls,
    /// What Pi has not read yet.
    pub queue: Queue,
    /// What the user wrote for the texts in the queue, as far as this client
    /// knows.
    originals: Vec<(String, Message)>,
    /// The texts that came into the queue while messages were on their way
    /// to it. An extension can put its own there.
    newly_queued: Vec<String>,
    /// Messages that come back to the user once it is known what else does,
    /// so that they are in order.
    returned: Vec<Message>,
    compacting: bool,
    sent: Vec<Sent>,
    /// The keys of commands that the window sent by itself, or that make no
    /// sense without Pi.
    unimportant: HashSet<String>,
    /// The latest message.
    at: Position,
    /// How long the transcript was after each message that made it longer.
    lengths: Vec<(Position, usize)>,
    /// The items that are messages which Pi got from the user, and where they
    /// begin in the session.
    prompts: Vec<(usize, Position)>,
}

impl Default for Chat {
    fn default() -> Self {
        Self::new()
    }
}

impl Chat {
    pub fn new() -> Self {
        Self {
            transcript: Transcript::new(),
            status: Status::Starting,
            connection: Connection::Connecting,
            loaded: false,
            questions: Vec::new(),
            needs_model: false,
            trouble: None,
            controls: Controls::default(),
            queue: Queue::default(),
            originals: Vec::new(),
            newly_queued: Vec::new(),
            returned: Vec::new(),
            compacting: false,
            sent: Vec::new(),
            unimportant: HashSet::new(),
            at: (0, 0),
            lengths: Vec::new(),
            prompts: Vec::new(),
        }
    }

    /// Where the session can be forked before this item: a message of the user
    /// that is a part of the conversation.
    pub fn fork_point(&self, item: usize) -> Option<Position> {
        let i = self.prompts.binary_search_by_key(&item, |(i, _)| *i).ok()?;
        Some(self.prompts[i].1)
    }

    /// How many items there were after this message.
    pub fn items_until(&self, at: Position) -> usize {
        let before = self.lengths.partition_point(|(then, _)| *then <= at);
        before.checked_sub(1).map_or(0, |i| self.lengths[i].1)
    }

    /// Pi is busy, or about to be.
    pub fn is_working(&self) -> bool {
        self.sending().next().is_some() || self.status == Status::Working
    }

    /// Pi takes no messages now.
    pub fn is_compacting(&self) -> bool {
        self.compacting
    }

    /// The messages that are on their way to Pi.
    pub fn sending(&self) -> impl Iterator<Item = &Message> {
        self.sent.iter().filter_map(|s| match &s.what {
            What::Prompt { message, .. } => Some(message),
            _ => None,
        })
    }

    /// Those of them that may never have reached the host, or that did not
    /// reach Pi and are about to come back.
    pub fn unconfirmed(&self) -> impl Iterator<Item = &Message> {
        let sent = self.sent.iter().filter_map(|s| match &s.what {
            What::Prompt { message, .. } if s.taken.is_none() => Some(message),
            _ => None,
        });
        self.returned.iter().chain(sent)
    }

    /// Nothing that this client sent can still come back to the user.
    pub fn is_settled(&self) -> bool {
        let queued =
            |text: &String| self.queue.soon.contains(text) || self.queue.later.contains(text);
        self.sent.is_empty() && !self.originals.iter().any(|(text, _)| queued(text))
    }

    /// Call right after sending a message.
    pub fn prompt_sent(&mut self, key: String, message: Message) {
        self.needs_model = false;
        if self.sending().next().is_none() {
            self.newly_queued.clear();
        }
        let started = false;
        self.sent
            .push(Sent::new(key, What::Prompt { message, started }));
    }

    /// Call right after sending `clear_queue`. What was in the queue then
    /// comes back to the user, or goes to Pi again if only `except` is to go.
    pub fn queue_cleared(&mut self, key: String, except: Option<Queued>) {
        self.sent.push(Sent::new(key, What::TakeBack { except }));
    }

    /// The user does not need to know if this command does not reach Pi.
    pub fn no_word_of(&mut self, key: String) {
        self.unimportant.insert(key);
    }

    /// The user has stopped Pi, and does not have the queue back yet.
    fn is_stopping(&self) -> bool {
        let stop = |s: &Sent| matches!(s.what, What::TakeBack { except: None });
        self.sent.iter().any(stop)
    }

    /// Notes something that may decide what became of the commands.
    fn settle(&mut self, fate: &Fate) -> Vec<Todo> {
        let mut ends = Vec::new();
        let at = self.at;
        self.sent
            .retain_mut(|sent| match sent.settled_by(at, fate) {
                Some(end) => {
                    ends.push((sent.what.clone(), end));
                    false
                }
                None => true,
            });
        ends.into_iter()
            .flat_map(|(what, end)| self.ended(what, end))
            .collect()
    }

    fn accepted(&mut self, key: &str, id: String, after: Option<Position>) -> Vec<Todo> {
        let Some(i) = self.sent.iter().position(|s| s.key == key) else {
            return Vec::new();
        };
        // A host that does not say when: what was seen is not about this
        // command, as far as anybody can tell.
        match self.sent[i].taken(id, after.unwrap_or(self.at)) {
            Some(end) => {
                let what = self.sent.remove(i).what;
                self.ended(what, end)
            }
            None => Vec::new(),
        }
    }

    fn ended(&mut self, what: What, end: End) -> Vec<Todo> {
        match (what, end) {
            (What::Prompt { message, .. }, End::Back) => vec![Todo::GiveBack(message)],
            (What::Prompt { message, .. }, End::Queued(texts)) => {
                // Pi's text is another one for a `/skill` or a template. If it
                // is not certain which, the user can still get Pi's text.
                let same = texts.iter().find(|t| **t == message.text);
                let text = same.or(match &texts[..] {
                    [only] => Some(only),
                    _ => None,
                });
                if let Some(text) = text {
                    if let Some(i) = self.newly_queued.iter().position(|t| t == text) {
                        self.newly_queued.remove(i);
                    }
                    self.originals.push((text.clone(), message));
                }
                Vec::new()
            }
            (What::TakeBack { except: None }, End::Cleared(queue)) => self.give_back(queue),
            (What::TakeBack { except: Some(gone) }, End::Cleared(queue)) => {
                let mut again = Vec::new();
                let lists = [(When::Soon, queue.soon), (When::Later, queue.later)];
                for (when, mut texts) in lists {
                    // Pi may have read some since. It reads the first ones.
                    let up_to = texts.len().min(gone.place + 1);
                    let place = texts[..up_to].iter().rposition(|t| *t == gone.text);
                    if let Some(place) = place.filter(|_| gone.when == when) {
                        texts.remove(place);
                    }
                    for text in texts {
                        again.push((self.original(text), when));
                    }
                }
                if self.is_stopping() {
                    let messages = again.into_iter().map(|(message, _)| message);
                    self.returned.extend(messages);
                    return Vec::new();
                }
                let send = |(message, when)| Todo::Send(message, when);
                again.into_iter().map(send).collect()
            }
            _ => Vec::new(),
        }
    }

    fn give_back(&mut self, queue: Queue) -> Vec<Todo> {
        let texts = queue.soon.into_iter().chain(queue.later);
        let messages: Vec<_> = texts.map(|t| self.original(t)).collect();
        messages.into_iter().map(Todo::GiveBack).collect()
    }

    /// The host has emptied the queue, because Pi took a message only after
    /// the user had stopped it. Each client gets back what it has sent.
    fn give_back_own(&mut self, queue: &Queue) -> Vec<Todo> {
        let mut own = Vec::new();
        for text in queue.soon.iter().chain(&queue.later) {
            if self.originals.iter().any(|(t, _)| t == text) {
                own.push(Todo::GiveBack(self.original(text.clone())));
            }
        }
        own
    }

    /// Drops the originals of messages that Pi has read. Of several with the
    /// same text, it has read the first ones.
    fn forget_read(&mut self) {
        let mut unread: Vec<String> = self.queue.messages().map(|m| m.text).collect();
        let mut kept = Vec::new();
        for original in std::mem::take(&mut self.originals).into_iter().rev() {
            if let Some(i) = unread.iter().position(|t| *t == original.0) {
                unread.remove(i);
                kept.push(original);
            }
        }
        kept.reverse();
        self.originals = kept;
    }

    /// What the user wrote for a text that was in the queue.
    fn original(&mut self, text: String) -> Message {
        match self.originals.iter().position(|(t, _)| *t == text) {
            Some(i) => self.originals.remove(i).1,
            None => text.as_str().into(),
        }
    }

    /// Notes the user's reply to a question, and returns what to send to the
    /// host. `None` if the question is closed or has its answer.
    pub fn reply(&mut self, dialog: &str, reply: &Reply) -> Option<Answer> {
        let mut open = self.questions.iter_mut();
        let q = open.find(|q| q.dialog.id == dialog && q.answer.is_none())?;
        q.answer = Some(reply.shown());
        Some(reply.to_answer(dialog))
    }

    /// Takes in an update.
    pub fn apply(&mut self, update: Update) -> Vec<Todo> {
        let mut todo = self.take_in(update);
        if !self.is_stopping() {
            todo.extend(self.returned.drain(..).map(Todo::GiveBack));
        }
        let length = self.transcript.items.len();
        if self.lengths.last().map_or(0, |(_, l)| *l) != length {
            self.lengths.push((self.at, length));
        }
        todo
    }

    fn take_in(&mut self, update: Update) -> Vec<Todo> {
        match update {
            Update::Connected(_) => {
                self.connection = Connection::Live;
                // An answer may have been lost with the old connection.
                for q in &mut self.questions {
                    q.answer = None;
                }
            }
            Update::Lost(why) => self.connection = Connection::Lost(why),
            Update::Gone(why) => {
                self.connection = Connection::Gone(why);
                let sent = std::mem::take(&mut self.sent);
                let ended = sent.into_iter().map(|s| self.ended(s.what, End::Back));
                return ended.flatten().collect();
            }
            Update::Reset => {
                // All of it comes again.
                let mut sent = std::mem::take(&mut self.sent);
                for sent in &mut sent {
                    sent.seen.clear();
                    if let What::Prompt { started, .. } = &mut sent.what {
                        *started = false;
                    }
                }
                *self = Self {
                    connection: self.connection.clone(),
                    originals: std::mem::take(&mut self.originals),
                    returned: std::mem::take(&mut self.returned),
                    unimportant: std::mem::take(&mut self.unimportant),
                    sent,
                    ..Self::new()
                }
            }
            Update::CaughtUp => self.loaded = true,
            Update::Accepted { key, id, after } => {
                self.unimportant.remove(&key);
                return self.accepted(&key, id, after);
            }
            Update::Refused {
                key,
                problem,
                withdrawn,
            } => {
                let sent = self.sent.iter().position(|s| s.key == key);
                let what = sent.map(|i| self.sent.remove(i).what);
                // Where there is no Pi, there is no queue.
                let take_back = matches!(what, Some(What::TakeBack { .. }));
                if !withdrawn && !take_back && !self.unimportant.remove(&key) {
                    self.transcript
                        .push_notice(format!("That did not reach Pi: {problem}"));
                }
                match what {
                    Some(What::Prompt { message, .. }) if withdrawn => {
                        self.returned.push(message);
                    }
                    Some(what) => return self.ended(what, End::Back),
                    None => {}
                }
            }
            Update::Error(problem) => {
                self.transcript.push_notice(problem);
                for q in &mut self.questions {
                    q.answer = None;
                }
            }
            Update::Message(message) => return self.message(message),
        }
        Vec::new()
    }

    fn message(&mut self, message: HostMessage) -> Vec<Todo> {
        if let Some(at) = message.position() {
            self.at = at;
        }
        match message {
            HostMessage::RecordMessage(m) => {
                if let Some(prompt) = m.prompt {
                    self.show_handled(&prompt.text, (m.epoch, prompt.seq));
                }
                return self.record(m.record.into_value());
            }
            HostMessage::StatusMessage(m) => return self.status(m),
            HostMessage::DialogMessage(m) => {
                let d = m.dialog;
                let text = d.message.as_deref().unwrap_or_default();
                self.transcript.ask(&d.id, &d.title, text);
                self.questions.push(Question {
                    dialog: d,
                    answer: None,
                });
            }
            HostMessage::DialogClosedMessage(m) => {
                let id = &m.dialog_closed.id;
                let i = self.questions.iter().position(|q| q.dialog.id == *id);
                let answer = i.and_then(|i| self.questions.remove(i).answer);
                let how = match m.dialog_closed.reason {
                    DialogClosedReason::Answered => answer
                        .or_else(|| Some(Reply::of(m.dialog_closed.answer.as_ref()?)?.shown()))
                        .unwrap_or_else(|| "Answered".into()),
                    DialogClosedReason::TimedOut => "No answer in time".into(),
                    DialogClosedReason::Unattended => {
                        "No answer for 30 minutes, so this was declined".into()
                    }
                    DialogClosedReason::Withdrawn => "Not needed any more".into(),
                    DialogClosedReason::Cancelled => "Cancelled".into(),
                    DialogClosedReason::PiExited => "Pi stopped before it was answered".into(),
                    DialogClosedReason::Stopped => "Pi was stopped before it was answered".into(),
                };
                self.transcript.close_question(id, &how);
            }
            _ => {}
        }
        Vec::new()
    }

    /// Pi's own code or an extension handled a prompt, such as a slash
    /// command, so it is no message of the conversation. It belongs where the
    /// user sent it: before the questions and notices that it led to.
    fn show_handled(&mut self, text: &str, after: Position) {
        let before = self.lengths.partition_point(|(at, _)| *at <= after);
        let place = self.items_until(after);
        self.transcript
            .insert(place, TranscriptItem::User(text.into()));
        for (_, length) in &mut self.lengths[before..] {
            *length += 1;
        }
        for (item, _) in &mut self.prompts {
            *item += usize::from(*item >= place);
        }
    }

    fn status(&mut self, m: StatusMessage) -> Vec<Todo> {
        self.status = m.status;
        if matches!(m.status, Status::Idle | Status::Working) {
            return Vec::new();
        }
        // Pi is gone, or about to be started.
        self.compacting = false;
        self.needs_model = false;
        let interrupted = self.transcript.cut_off();
        self.controls.stopped();
        // Pi's queue is gone with it.
        let queue = std::mem::take(&mut self.queue);
        self.note_unread(&queue);
        // Reopening the session later says so again, but gives nothing back.
        let mut lost = Vec::new();
        if self.loaded {
            lost = self.give_back(queue);
        }
        lost.extend(self.settle(&Fate::Stopped));
        let what = match m.status {
            Status::Failed => "Pi does not run. Your next message starts it again.",
            Status::Restarting if interrupted => {
                "Pi stopped in the middle of its work, and is starting again. \
                 Send a message to let it carry on."
            }
            Status::Restarting => "Pi stopped, and is starting again.",
            _ if interrupted => {
                "This was interrupted before Pi was done. Send a message to let it carry on."
            }
            _ => return lost,
        };
        let why = m.reason.map(|r| format!("\n{r}")).unwrap_or_default();
        self.transcript.push_notice(format!("{what}{why}"));
        lost
    }

    fn note_unread(&mut self, queue: &Queue) {
        for unread in queue.messages() {
            self.transcript
                .push_notice(format!("Pi stopped before it read this: {}", unread.text));
        }
    }

    fn record(&mut self, record: Value) -> Vec<Todo> {
        match record["type"].as_str().unwrap_or_default() {
            "response" => return self.response(&record),
            "extension_ui_request" => {
                if record["method"] == "notify" {
                    let text = record["message"].as_str().unwrap_or_default();
                    self.transcript.push_notice(pi_notice(text));
                }
                return Vec::new();
            }
            "queue_update" => {
                self.queue_changed(&record);
                return Vec::new();
            }
            "thinking_level_changed" => self.controls.level(&record["level"]),
            "agent_start" => {
                self.needs_model = false;
                self.trouble = None;
            }
            "message_end" if record["message"]["role"] == "assistant" => {
                self.trouble = Trouble::new(&record["message"]);
            }
            "compaction_start" => self.compacting = true,
            "compaction_end" => self.compacting = false,
            _ => {}
        }
        let kind = &record["type"];
        let is_prompt = kind == "message_start" && record["message"]["role"] == "user";
        if is_prompt {
            self.prompts.push((self.transcript.items.len(), self.at));
        }
        let turn = is_prompt || kind == "agent_settled";
        self.transcript.apply(&Event::from(record));
        if turn {
            return self.settle(&Fate::Turn);
        }
        Vec::new()
    }

    fn queue_changed(&mut self, record: &Value) {
        let queue = Queue::new(&record["steering"], &record["followUp"]);
        for (old, new) in [
            (&self.queue.soon, &queue.soon),
            (&self.queue.later, &queue.later),
        ] {
            self.newly_queued
                .extend(new.iter().skip(old.len()).cloned());
        }
        self.queue = queue;
    }

    fn response(&mut self, record: &Value) -> Vec<Todo> {
        let id = record["id"].as_str().unwrap_or_default().to_owned();
        let command = record["command"].as_str().unwrap_or("a command");
        let data = &record["data"];
        if record["success"] != false {
            self.controls.response(command, data);
            let response = match (command, data["disposition"].as_str()) {
                ("clear_queue", _) => {
                    Response::Cleared(Queue::new(&data["steering"], &data["followUp"]))
                }
                (_, Some("started")) => Response::Started,
                (_, Some("queued")) => Response::Queued(self.newly_queued.clone()),
                _ => Response::Done,
            };
            let mut todo = Vec::new();
            if let Response::Cleared(queue) = &response
                && id.starts_with("host-")
            {
                self.note_unread(queue);
                todo = self.give_back_own(queue);
            }
            todo.extend(self.settle(&Fate::Response(id, response)));
            if self.sending().next().is_none() {
                self.newly_queued.clear();
            }
            self.forget_read();
            return todo;
        }
        let problem = record["error"].as_str().unwrap_or("no reason given");
        // Pi names its own `/login`, which only works in a terminal.
        if command == "prompt" && problem.contains("/login") {
            self.needs_model = true;
        } else {
            self.transcript
                .push_notice(format!("Pi refused {command}: {problem}"));
        }
        self.settle(&Fate::Response(id, Response::Refused))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::Picture;
    use crate::transcript::{ToolStatus, TranscriptItem};
    use serde_json::json;

    struct Feed(Chat, u64);

    fn back(text: &str) -> Vec<Todo> {
        vec![Todo::GiveBack(text.into())]
    }

    impl Feed {
        fn send(&mut self, body: Value) -> Vec<Todo> {
            self.1 += 1;
            let mut m = json!({"epoch": 1, "seq": self.1});
            m.as_object_mut()
                .unwrap()
                .extend(body.as_object().unwrap().clone());
            let m = serde_json::from_value(m).unwrap();
            self.0.apply(Update::Message(m))
        }
        fn record(&mut self, record: Value) -> Vec<Todo> {
            self.send(json!({ "record": record }))
        }
        fn is_sending(&self) -> bool {
            self.0.sending().next().is_some()
        }
        fn accept(&mut self, key: &str, id: &str) -> Vec<Todo> {
            self.0.apply(Update::Accepted {
                key: key.into(),
                id: id.into(),
                after: Some((1, self.1)),
            })
        }
        /// Pi's answer to a prompt.
        fn prompt_is(&mut self, id: &str, disposition: &str) -> Vec<Todo> {
            self.record(json!({"type": "response", "id": id, "command": "prompt",
                "success": true, "data": {"disposition": disposition}}))
        }
        fn queue(&mut self, soon: &[&str], later: &[&str]) -> Vec<Todo> {
            self.record(json!({"type": "queue_update", "steering": soon, "followUp": later}))
        }
        fn notices(&self) -> Vec<&str> {
            let items = self.0.transcript.items.iter();
            items
                .filter_map(|i| match i {
                    TranscriptItem::Notice(n) => Some(n.as_str()),
                    _ => None,
                })
                .collect()
        }
    }

    #[test]
    fn a_prompt_that_pi_refuses_comes_back() {
        let mut f = Feed(Chat::new(), 0);
        f.send(json!({"status": "idle"}));
        f.0.prompt_sent("k-1".into(), "hi".into());
        assert!(f.0.is_working() && f.0.sending().eq([&Message::from("hi")]));
        let accepted = Update::Accepted {
            key: "k-1".into(),
            id: "h-7".into(),
            after: Some((1, 1)),
        };
        f.0.apply(accepted);
        // Somebody else's command.
        let other = json!({"type":"response","id":"h-6","command":"bash","success":true});
        assert_eq!(f.record(other), []);
        assert!(f.0.is_working());
        let no_model = json!({"type":"response","id":"h-7","command":"prompt","success":false,
            "error":"No API key found for the selected model.\n\nUse /login to log in"});
        assert_eq!(f.record(no_model), back("hi"));
        assert!(!f.0.is_working() && f.0.needs_model);

        // Taken, but its turn has not begun: still busy. Then Pi dies.
        f.0.prompt_sent("k-3".into(), "again".into());
        f.0.apply(Update::Accepted {
            key: "k-3".into(),
            id: "h-8".into(),
            after: Some((1, f.1)),
        });
        let taken = json!({"type":"response","id":"h-8","command":"prompt","success":true,
            "data":{"disposition":"started"}});
        f.record(taken);
        assert!(f.0.is_working() && !f.0.needs_model);
        assert_eq!(f.send(json!({"status": "stopped"})), back("again"));

        f.0.prompt_sent("k-2".into(), "again".into());
        let refused = Update::Refused {
            key: "k-2".into(),
            problem: "Pi is not running".into(),
            withdrawn: false,
        };
        assert_eq!(f.0.apply(refused), back("again"));
        assert_eq!(f.notices(), ["That did not reach Pi: Pi is not running"]);
    }

    /// The connection was lost right after a prompt was sent, so the ack comes
    /// after all that happened since.
    #[test]
    fn a_late_ack_tells_what_became_of_the_prompt() {
        let user =
            json!({"record": {"type":"message_start","message":{"role":"user","content":"hi"}}});
        let refused = json!({"record": {"type":"response","id":"h-7","command":"prompt",
            "success":false,"error":"Busy"}});
        let handled = json!({"record": {"type":"response","id":"h-7","command":"prompt",
            "success":true,"data":{"disposition":"handled"}}});
        let other = json!({"record": {"type":"response","id":"h-6","command":"prompt",
            "success":false,"error":"Busy"}});
        let status = |s: &str| json!({"status": s});
        // What came before the ack, the number of the message after which Pi
        // got the prompt, and then: is it back, and does the chat still wait?
        let (back, waits) = (back("hi"), true);
        let started = json!({"record": {"type":"response","id":"h-7","command":"prompt",
            "success":true,"data":{"disposition":"started"}}});
        let cases = [
            // The host died with it, or only Pi did.
            (vec![status("stopped")], Some(1), back.clone(), !waits),
            (
                vec![status("restarting"), status("starting"), status("idle")],
                Some(1),
                back.clone(),
                !waits,
            ),
            // It waited for the next host, and that one's Pi has it.
            (
                vec![status("stopped"), status("idle")],
                Some(3),
                vec![],
                waits,
            ),
            // It ran, and then the host died.
            (
                vec![started.clone(), user.clone(), status("stopped")],
                Some(1),
                vec![],
                !waits,
            ),
            // Pi took it, but died before it was in the conversation.
            (
                vec![started, status("stopped")],
                Some(1),
                back.clone(),
                !waits,
            ),
            // Somebody else's turn, before this one was sent.
            (vec![user, status("stopped")], Some(2), back.clone(), !waits),
            (vec![refused], Some(1), back.clone(), !waits),
            (vec![handled, status("stopped")], Some(1), vec![], !waits),
            (vec![other], Some(1), vec![], waits),
            (vec![status("stopped")], None, vec![], waits),
        ];
        for (messages, after, expected, waiting) in cases {
            let mut f = Feed(Chat::new(), 0);
            f.send(status("idle"));
            f.0.prompt_sent("k-1".into(), "hi".into());
            for m in &messages {
                assert_eq!(f.send(m.clone()), [], "too early to tell: {messages:?}");
            }
            let ack = Update::Accepted {
                key: "k-1".into(),
                id: "h-7".into(),
                after: after.map(|seq| (1, seq)),
            };
            let got = f.0.apply(ack);
            assert_eq!(got, expected, "{messages:?} {after:?}");
            assert_eq!(f.is_sending(), waiting, "{messages:?} {after:?}");
        }
    }

    /// The host's files came back from a backup while a prompt waited: the
    /// numbers start lower again, in a later epoch.
    #[test]
    fn a_later_epoch_settles_a_prompt_also_with_lower_numbers() {
        for late_ack in [false, true] {
            let mut f = Feed(Chat::new(), 89);
            f.send(json!({"status": "idle"}));
            f.0.prompt_sent("k-1".into(), "hi".into());
            let accepted = Update::Accepted {
                key: "k-1".into(),
                id: "h-7".into(),
                after: Some((1, 90)),
            };
            let stopped = json!({"epoch": 2, "seq": 4, "status": "stopped"});
            let stopped = Update::Message(serde_json::from_value(stopped).unwrap());
            let mut updates = [accepted, stopped];
            if late_ack {
                updates.reverse();
            }
            let [first, second] = updates;
            assert_eq!(f.0.apply(first), []);
            assert_eq!(f.0.apply(second), back("hi"));
        }
    }

    #[test]
    fn a_session_that_is_gone_gives_the_prompt_back() {
        let mut f = Feed(Chat::new(), 0);
        f.0.prompt_sent("k-1".into(), "hi".into());
        assert_eq!(f.0.apply(Update::Lost("closed".into())), []);
        let gone = Update::Gone("deleted".into());
        assert_eq!(f.0.apply(gone), back("hi"));
        assert!(!f.0.is_working());
    }

    #[test]
    fn a_reply_says_one_thing() {
        let mut f = Feed(Chat::new(), 0);
        let cases = [
            (Reply::Yes, json!({"dialog": "d", "confirmed": true}), "Yes"),
            (Reply::No, json!({"dialog": "d", "confirmed": false}), "No"),
            (
                Reply::Value("b".into()),
                json!({"dialog": "d", "value": "b"}),
                "b",
            ),
            (
                Reply::Cancel,
                json!({"dialog": "d", "cancelled": true}),
                "Cancelled",
            ),
        ];
        for (reply, sent, shown) in cases {
            f.send(json!({"dialog": {"id":"d","method":"select","title":"Which?"}}));
            let answer = f.0.reply("d", &reply).unwrap();
            assert_eq!(serde_json::to_value(answer).unwrap(), sent);
            assert_eq!(f.0.reply("d", &Reply::Yes), None, "answered twice");
            f.send(json!({"dialogClosed": {"id":"d","reason":"answered"}}));
            let Some(TranscriptItem::Question { outcome, .. }) = f.0.transcript.items.last() else {
                panic!("no question");
            };
            assert_eq!(outcome.as_deref(), Some(shown));
        }
    }

    #[test]
    fn a_turn_that_was_cut_off_says_so() {
        let mut f = Feed(Chat::new(), 0);
        f.record(json!({"type":"agent_start"}));
        f.record(json!({"type":"tool_execution_start","toolCallId":"c","toolName":"bash","args":{"command":"make"}}));
        f.send(json!({"dialog": {"id":"d-1","method":"confirm","title":"Go on?"}}));
        assert_eq!(f.0.questions.len(), 1);
        // The host died and came back.
        f.send(json!({"dialogClosed": {"id":"d-1","reason":"piExited"}}));
        f.send(json!({"status": "stopped"}));
        assert!(f.0.questions.is_empty() && !f.0.transcript.running);
        assert!(matches!(
            &f.0.transcript.items[..],
            [
                TranscriptItem::Tool { status: ToolStatus::CutOff, .. },
                TranscriptItem::Question { outcome: Some(_), .. },
                TranscriptItem::Notice(n),
            ] if n.contains("interrupted")
        ));
        // Starting it again is not worth a word.
        f.send(json!({"status": "starting"}));
        f.send(json!({"status": "idle"}));
        assert_eq!(f.notices().len(), 1);
        f.send(json!({"status": "failed", "reason": "Pi is not installed."}));
        assert!(f.notices()[1].ends_with("again.\nPi is not installed."));
    }

    #[test]
    fn an_answer_shows_until_the_host_confirms_it() {
        let mut f = Feed(Chat::new(), 0);
        f.send(json!({"dialog": {"id":"d-1","method":"confirm","title":"Go on?"}}));
        assert!(f.0.reply("d-1", &Reply::Yes).is_some());
        assert_eq!(f.0.questions[0].answer.as_deref(), Some("Yes"));
        // It never arrived.
        f.0.apply(Update::Error("dialog d-1: Pi is not running".into()));
        assert_eq!(f.0.questions[0].answer, None);
        assert!(f.0.reply("d-1", &Reply::No).is_some());
        f.send(json!({"dialogClosed": {"id":"d-1","reason":"answered"}}));
        assert!(matches!(
            &f.0.transcript.items[0],
            TranscriptItem::Question { outcome: Some(o), .. } if o == "No"
        ));
    }

    /// Pi works, and has two messages in its queue.
    fn with_a_queue() -> Feed {
        let mut f = Feed(Chat::new(), 0);
        f.send(json!({"status": "working"}));
        f.0.apply(Update::CaughtUp);
        let skill = Message {
            text: "/skill:tidy src".into(),
            pictures: vec![Picture {
                mime: "image/png".into(),
                data: "AAAA".into(),
            }],
        };
        f.0.prompt_sent("k-1".into(), skill);
        f.accept("k-1", "h-1");
        // Pi replaces a skill with its text.
        f.queue(&["Tidy up, carefully: src"], &[]);
        assert_eq!(f.prompt_is("h-1", "queued"), []);
        assert!(!f.is_sending(), "it is in the queue instead");
        f.0.prompt_sent("k-2".into(), "then push".into());
        f.accept("k-2", "h-2");
        f.queue(&["Tidy up, carefully: src"], &["then push"]);
        f.prompt_is("h-2", "queued");
        f
    }

    fn cleared(id: &str, soon: &[&str], later: &[&str]) -> Value {
        json!({"type": "response", "id": id, "command": "clear_queue", "success": true,
            "data": {"steering": soon, "followUp": later}})
    }

    #[test]
    fn the_queue_comes_back_as_the_user_wrote_it() {
        let mut f = with_a_queue();
        assert!(
            !f.0.is_settled(),
            "only this client knows what the user wrote"
        );
        // Somebody else's message is among them.
        f.queue(&["Tidy up, carefully: src", "other"], &["then push"]);
        f.0.queue_cleared("k-3".into(), None);
        f.accept("k-3", "h-3");
        f.queue(&[], &[]);
        let texts = (["Tidy up, carefully: src", "other"], ["then push"]);
        let todo = f.record(cleared("h-3", &texts.0, &texts.1));
        let [Todo::GiveBack(a), Todo::GiveBack(b), Todo::GiveBack(c)] = &todo[..] else {
            panic!("{todo:?}");
        };
        assert_eq!((&*a.text, a.pictures.len()), ("/skill:tidy src", 1));
        assert_eq!((&*b.text, &*c.text), ("other", "then push"));
        assert!(f.0.is_settled());
        // Then Pi is stopped. Nothing comes back twice.
        assert_eq!(f.send(json!({"status": "stopped"})), []);
        assert!(f.0.is_settled());
        // Another window's `clear_queue` is not for this one.
        assert_eq!(f.record(cleared("h-9", &["x"], &[])), []);
    }

    #[test]
    fn one_message_can_be_taken_out_of_the_queue() {
        let mut f = with_a_queue();
        let gone = f.0.queue.messages().next().unwrap();
        assert_eq!((gone.when, gone.place), (When::Soon, 0));
        f.0.queue_cleared("k-3".into(), Some(gone.clone()));
        f.accept("k-3", "h-3");
        f.queue(&[], &[]);
        let todo = f.record(cleared("h-3", &["Tidy up, carefully: src"], &["then push"]));
        assert_eq!(todo, [Todo::Send("then push".into(), When::Later)]);

        // Pi has read it in the meantime: the others all go again.
        f.0.queue_cleared("k-4".into(), Some(gone));
        f.accept("k-4", "h-4");
        let todo = f.record(cleared("h-4", &["other"], &[]));
        assert_eq!(todo, [Todo::Send("other".into(), When::Soon)]);
    }

    /// The user takes the second message out while Pi reads the first.
    #[test]
    fn a_message_moves_up_before_it_is_taken_out() {
        let mut f = Feed(Chat::new(), 0);
        f.queue(&["a", "b", "c", "b"], &["b"]);
        let gone = f.0.queue.messages().nth(1).unwrap();
        f.0.queue_cleared("k-1".into(), Some(gone));
        f.accept("k-1", "h-1");
        let todo = f.record(cleared("h-1", &["b", "c", "b"], &["b"]));
        let send = |text: &str, when| Todo::Send(text.into(), when);
        let expected = [
            send("c", When::Soon),
            send("b", When::Soon),
            send("b", When::Later),
        ];
        assert_eq!(todo, expected);
    }

    #[test]
    fn stop_right_after_taking_one_out_sends_nothing_again() {
        let mut f = with_a_queue();
        let gone = f.0.queue.messages().next().unwrap();
        f.0.queue_cleared("k-3".into(), Some(gone));
        f.0.queue_cleared("k-4".into(), None);
        f.accept("k-3", "h-3");
        let skill = "Tidy up, carefully: src";
        assert_eq!(f.record(cleared("h-3", &[skill], &["then push"])), []);
        let kept: Vec<_> = f.0.unconfirmed().collect();
        assert_eq!(kept, [&Message::from("then push")], "if the app dies now");
        f.accept("k-4", "h-4");
        assert_eq!(f.record(cleared("h-4", &[], &[])), back("then push"));
    }

    fn withdrawn(key: &str) -> Update {
        Update::Refused {
            key: key.into(),
            problem: "Pi was stopped before it got this".into(),
            withdrawn: true,
        }
    }

    /// What Pi had not got was sent after what is in its queue.
    #[test]
    fn all_comes_back_in_the_order_in_which_it_was_sent() {
        let mut f = with_a_queue();
        f.0.prompt_sent("k-3".into(), "third".into());
        f.0.prompt_sent("k-4".into(), "fourth".into());
        f.0.queue_cleared("k-5".into(), None);
        assert_eq!(f.0.apply(withdrawn("k-3")), []);
        assert_eq!(f.0.apply(withdrawn("k-4")), []);
        assert_eq!(f.0.unconfirmed().count(), 2);
        f.accept("k-5", "h-5");
        let skill = "Tidy up, carefully: src";
        let todo = f.record(cleared("h-5", &[skill], &["then push"]));
        let texts = todo.iter().map(|t| match t {
            Todo::GiveBack(m) => &*m.text,
            other => panic!("{other:?}"),
        });
        let texts: Vec<_> = texts.collect();
        assert_eq!(texts, ["/skill:tidy src", "then push", "third", "fourth"]);
        assert!(f.notices().is_empty() && f.0.is_settled());

        // Another window stopped Pi.
        f.0.prompt_sent("k-6".into(), "fifth".into());
        assert_eq!(f.0.apply(withdrawn("k-6")), back("fifth"));
    }

    /// Pi took a message only after the stop, so the host emptied the queue.
    #[test]
    fn the_hosts_own_stop_gives_everyone_their_own_back() {
        let mut f = with_a_queue();
        f.queue(&["Tidy up, carefully: src", "other"], &["then push"]);
        f.queue(&[], &[]);
        let texts = (["Tidy up, carefully: src", "other"], ["then push"]);
        let todo = f.record(cleared("host-9", &texts.0, &texts.1));
        assert_eq!(todo.len(), 2, "{todo:?}");
        assert_eq!(todo[1..], back("then push"));
        assert_eq!(f.notices().len(), 3);
        assert!(f.0.is_settled());
    }

    /// An extension put a message of its own into the queue meanwhile.
    #[test]
    fn a_message_is_not_taken_for_another() {
        for (typed, back_as) in [("mine", "mine"), ("/template", "a template")] {
            let mut f = Feed(Chat::new(), 0);
            let picture = Picture {
                mime: "image/png".into(),
                data: "AAAA".into(),
            };
            let message = Message {
                text: typed.into(),
                pictures: vec![picture],
            };
            f.0.prompt_sent("k-1".into(), message);
            f.accept("k-1", "h-1");
            f.queue(&[back_as], &[]);
            f.queue(&[back_as, "an extension's"], &[]);
            f.prompt_is("h-1", "queued");
            f.0.queue_cleared("k-2".into(), None);
            f.accept("k-2", "h-2");
            let todo = f.record(cleared("h-2", &[back_as, "an extension's"], &[]));
            let [Todo::GiveBack(a), Todo::GiveBack(b)] = &todo[..] else {
                panic!("{todo:?}");
            };
            let pictures = usize::from(typed == "mine");
            assert_eq!((&*a.text, a.pictures.len()), (back_as, pictures));
            assert_eq!((&*b.text, b.pictures.len()), ("an extension's", 0));
        }
    }

    /// Everything comes again after a reset, but only this client knows what
    /// the user wrote.
    #[test]
    fn a_reset_keeps_what_the_user_wrote() {
        let mut f = with_a_queue();
        f.0.prompt_sent("k-3".into(), "hi".into());
        f.accept("k-3", "h-3");
        f.prompt_is("h-3", "started");
        assert_eq!(f.0.apply(Update::Reset), []);
        // Not begun, as far as this client has heard since.
        let user = json!({"type":"message_start","message":{"role":"user","content":"x"}});
        f.record(user);
        assert!(f.is_sending());
        f.0.apply(Update::CaughtUp);
        f.queue(&["Tidy up, carefully: src"], &[]);
        let todo = f.send(json!({"status": "stopped"}));
        let [Todo::GiveBack(a), Todo::GiveBack(b)] = &todo[..] else {
            panic!("{todo:?}");
        };
        assert_eq!((&*a.text, a.pictures.len()), ("/skill:tidy src", 1));
        assert_eq!(b.text, "hi");
    }

    #[test]
    fn what_pi_has_read_does_not_come_back_with_a_later_message() {
        let mut f = with_a_queue();
        f.queue(&[], &["then push"]);
        // The same text, typed by hand this time.
        f.0.prompt_sent("k-3".into(), "Tidy up, carefully: src".into());
        f.accept("k-3", "h-3");
        f.queue(&["Tidy up, carefully: src"], &["then push"]);
        f.prompt_is("h-3", "queued");
        f.0.queue_cleared("k-4".into(), None);
        f.accept("k-4", "h-4");
        let texts = ["Tidy up, carefully: src"];
        let todo = f.record(cleared("h-4", &texts, &["then push"]));
        assert_eq!(todo[..1], back("Tidy up, carefully: src"));
    }

    #[test]
    fn a_queue_is_not_lost_with_pi() {
        let mut f = with_a_queue();
        let todo = f.send(json!({"status": "restarting"}));
        assert_eq!(todo.len(), 2, "{todo:?}");
        assert!(f.0.queue.is_empty());
        assert!(f.notices()[0].ends_with("Tidy up, carefully: src"));

        // When the session is opened later, the user reads of it.
        let mut f = Feed(Chat::new(), 0);
        f.queue(&[], &["then push"]);
        assert_eq!(f.send(json!({"status": "stopped"})), []);
        assert!(f.notices()[0].ends_with("then push"));
    }

    /// A message of the queue gets into the conversation while another is on
    /// its way to Pi.
    #[test]
    fn someone_elses_message_does_not_settle_a_prompt() {
        let mut f = with_a_queue();
        f.0.prompt_sent("k-3".into(), "hi".into());
        f.accept("k-3", "h-3");
        f.record(json!({"type":"message_start","message":{"role":"user","content":"then push"}}));
        assert!(f.is_sending());
        let todo = f.send(json!({"status": "stopped"}));
        // Pi would have read its queue first.
        assert_eq!((todo.len(), todo.last()), (3, back("hi").first()));
    }

    #[test]
    fn a_handled_command_shows_where_it_was_sent() {
        let mut f = Feed(Chat::new(), 0);
        f.record(json!({"type":"message_start","message":{"role":"user","content":"hello"}}));
        f.send(json!({"status": "idle"}));
        let notice = json!({"type":"extension_ui_request","method":"notify","message":"Deployed"});
        f.record(notice);
        let response = json!({"type":"response","id":"h-1","command":"prompt","success":true,
            "data":{"disposition":"handled"}});
        f.send(json!({"record": response, "prompt": {"text": "/deploy", "seq": 2}}));
        // And again, after a turn that it did not wait for.
        f.send(json!({"record": response, "prompt": {"text": "/early", "seq": 0}}));
        // And one that was sent when "hello" was the last message.
        f.send(json!({"record": response, "prompt": {"text": "/next", "seq": 1}}));
        let shown = f.0.transcript.items.iter().map(|i| match i {
            TranscriptItem::User(m) => &*m.text,
            TranscriptItem::Notice(n) => n,
            other => panic!("{other:?}"),
        });
        let shown: Vec<_> = shown.collect();
        assert_eq!(shown, ["/early", "hello", "/next", "/deploy", "Deployed"]);
    }

    #[test]
    fn controls_follow_pi() {
        let mut f = Feed(Chat::new(), 0);
        let model = |id: &str, input: Value| json!({"provider": "mock", "id": id, "input": input});
        let answer = |command: &str, data: Value| json!({"type":"response","id":"h-1","command":command,"success":true,"data":data});
        f.record(answer(
            "get_state",
            json!({"model": model("a", json!(["text"])),
            "thinkingLevel": "off"}),
        ));
        f.record(answer(
            "get_available_models",
            json!({"models": [
            model("a", json!(["text"])), model("b", json!(["text", "image"]))]}),
        ));
        f.record(answer(
            "get_available_thinking_levels",
            json!({"levels": ["off"]}),
        ));
        f.record(answer(
            "get_commands",
            json!({"commands": [
            {"name": "share", "source": "extension"}]}),
        ));
        assert_eq!(f.0.controls.models.as_ref().unwrap().len(), 2);
        f.record(answer("set_model", model("b", json!(["text", "image"]))));
        f.record(json!({"type": "thinking_level_changed", "level": "high"}));
        let c = &f.0.controls;
        let now = c.model.as_ref().unwrap();
        assert_eq!((&*now.name, now.sees_pictures), ("b", Some(true)));
        assert_eq!(c.level.as_deref(), Some("high"));
        assert_eq!(c.levels, None, "those were the other model's");

        // `/share` is an extension's here, and `/settings` always Pi's own.
        assert_eq!(c.only_in_terminal("/share it"), None);
        assert_eq!(c.only_in_terminal("/settings"), Some("settings"));
        assert_eq!(c.only_in_terminal("/model\nx"), Some("model"));
        for text in ["/usr/bin is full", "settings", "/", "/ settings", ""] {
            assert_eq!(c.only_in_terminal(text), None, "{text}");
        }
        f.send(json!({"status": "stopped"}));
        let c = &f.0.controls;
        assert!(c.models.is_none() && c.commands.is_none() && c.model.is_some());
        let none = json!({"provider": "unknown", "id": "unknown", "input": []});
        f.record(answer("get_state", json!({"model": none})));
        assert_eq!(f.0.controls.model, None);
    }
}
