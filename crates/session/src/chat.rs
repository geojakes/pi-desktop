//! What a window shows of a session: the transcript, open questions, and
//! what Pi is doing.

use pi_session_protocol::{
    Answer, Dialog, DialogClosedReason, GivenAnswer, HostMessage, Status, StatusMessage,
};
use serde_json::Value;

use crate::client::{Position, Update};
use crate::events::Event;
use crate::transcript::Transcript;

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

/// A prompt that is not in the conversation yet.
#[derive(Debug, Clone)]
struct Sent {
    key: String,
    text: String,
    /// Once the host has told: Pi's id for it, and the message after which it
    /// went to Pi.
    taken: Option<(String, Position)>,
    /// What happened before the host told, by message. After a lost
    /// connection, this can include all that became of the prompt.
    seen: Vec<(Position, Fate)>,
}

/// What can decide what became of a prompt.
#[derive(Debug, Clone)]
enum Fate {
    /// A user's message is in the conversation, or a turn is over.
    Turn,
    /// Pi said that a command is done or refused; this is the command's id.
    Done(String),
    Refused(String),
    /// Pi stopped. It does not get what it had not begun again.
    Stopped,
}

impl Sent {
    /// Whether that settles it, and if so, whether the user gets the text
    /// back.
    fn settled_by(&self, at: Position, fate: &Fate) -> Option<bool> {
        let (mine, after) = self.taken.as_ref()?;
        match fate {
            _ if at <= *after => None,
            Fate::Turn => Some(false),
            Fate::Done(id) => (id == mine).then_some(false),
            Fate::Refused(id) => (id == mine).then_some(true),
            Fate::Stopped => Some(true),
        }
    }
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
    compacting: bool,
    sent: Option<Sent>,
    /// The latest message.
    at: Position,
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
            compacting: false,
            sent: None,
            at: (0, 0),
        }
    }

    /// Pi is busy: a new prompt must wait.
    pub fn is_working(&self) -> bool {
        self.sent.is_some() || self.status == Status::Working
    }

    pub fn is_compacting(&self) -> bool {
        self.compacting
    }

    /// The prompt that is on its way to Pi.
    pub fn sending(&self) -> Option<&str> {
        self.sent.as_ref().map(|s| s.text.as_str())
    }

    /// Call right after sending a prompt.
    pub fn prompt_sent(&mut self, key: String, text: String) {
        self.needs_model = false;
        self.sent = Some(Sent {
            key,
            text,
            taken: None,
            seen: Vec::new(),
        });
    }

    /// Notes something that may decide what became of the prompt. Returns
    /// its text if Pi did not take it.
    fn settle(&mut self, fate: Fate) -> Option<String> {
        let sent = self.sent.as_mut()?;
        if sent.taken.is_none() {
            sent.seen.push((self.at, fate));
            return None;
        }
        let back = sent.settled_by(self.at, &fate)?;
        self.sent.take().map(|s| s.text).filter(|_| back)
    }

    fn accepted(&mut self, id: String, after: Option<Position>) -> Option<String> {
        let sent = self.sent.as_mut()?;
        // A host that does not say when: what was seen is not about this
        // prompt, as far as anybody can tell.
        sent.taken = Some((id, after.unwrap_or(self.at)));
        let mut seen = sent.seen.iter();
        let back = seen.find_map(|(at, fate)| sent.settled_by(*at, fate))?;
        self.sent.take().map(|s| s.text).filter(|_| back)
    }

    /// Notes the user's reply to a question, and returns what to send to the
    /// host. `None` if the question is closed or has its answer.
    pub fn reply(&mut self, dialog: &str, reply: &Reply) -> Option<Answer> {
        let mut open = self.questions.iter_mut();
        let q = open.find(|q| q.dialog.id == dialog && q.answer.is_none())?;
        q.answer = Some(reply.shown());
        Some(reply.to_answer(dialog))
    }

    /// Takes in an update. Returns the text of a prompt that did not reach
    /// Pi, for the user to send again.
    pub fn apply(&mut self, update: Update) -> Option<String> {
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
                return self.sent.take().map(|s| s.text);
            }
            Update::Reset => {
                // All of it comes again.
                let mut sent = self.sent.take();
                if let Some(sent) = &mut sent {
                    sent.seen.clear();
                }
                *self = Self {
                    connection: self.connection.clone(),
                    sent,
                    ..Self::new()
                }
            }
            Update::CaughtUp => self.loaded = true,
            Update::Accepted { key, id, after } => {
                if self.sent.as_ref().is_some_and(|s| s.key == key) {
                    return self.accepted(id, after);
                }
            }
            Update::Refused { key, problem } => {
                self.transcript
                    .push_notice(format!("That did not reach Pi: {problem}"));
                return self.sent.take_if(|s| s.key == key).map(|s| s.text);
            }
            Update::Error(problem) => {
                self.transcript.push_notice(problem);
                for q in &mut self.questions {
                    q.answer = None;
                }
            }
            Update::Message(message) => return self.message(message),
        }
        None
    }

    fn message(&mut self, message: HostMessage) -> Option<String> {
        if let Some(at) = message.position() {
            self.at = at;
        }
        match message {
            HostMessage::RecordMessage(m) => return self.record(m.record.into_value()),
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
                    DialogClosedReason::Withdrawn => "Not needed any more".into(),
                    DialogClosedReason::Cancelled => "Cancelled".into(),
                    DialogClosedReason::PiExited => "Pi stopped before it was answered".into(),
                    DialogClosedReason::Stopped => "Pi was stopped before it was answered".into(),
                };
                self.transcript.close_question(id, &how);
            }
            _ => {}
        }
        None
    }

    fn status(&mut self, m: StatusMessage) -> Option<String> {
        self.status = m.status;
        if matches!(m.status, Status::Idle | Status::Working) {
            return None;
        }
        // Pi is gone, or about to be started.
        self.compacting = false;
        self.needs_model = false;
        let interrupted = self.transcript.cut_off();
        let lost = self.settle(Fate::Stopped);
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

    fn record(&mut self, record: Value) -> Option<String> {
        match record["type"].as_str().unwrap_or_default() {
            "response" => return self.response(&record),
            "extension_ui_request" => {
                if record["method"] == "notify" {
                    let text = record["message"].as_str().unwrap_or_default();
                    self.transcript.push_notice(text);
                }
                return None;
            }
            "agent_start" => self.needs_model = false,
            "compaction_start" => self.compacting = true,
            "compaction_end" => self.compacting = false,
            _ => {}
        }
        let kind = &record["type"];
        let turn = kind == "agent_settled"
            || kind == "message_start" && record["message"]["role"] == "user";
        self.transcript.apply(&Event::from(record));
        if turn {
            return self.settle(Fate::Turn);
        }
        None
    }

    fn response(&mut self, record: &Value) -> Option<String> {
        let id = record["id"].as_str().unwrap_or_default().to_owned();
        if record["success"] != false {
            // Otherwise the prompt gets into the conversation, now or later.
            if record["data"]["disposition"] == "handled" {
                return self.settle(Fate::Done(id));
            }
            return None;
        }
        let problem = record["error"].as_str().unwrap_or("no reason given");
        // Pi names its own `/login`, which only works in a terminal.
        if problem.contains("/login") {
            self.needs_model = true;
        } else {
            let command = record["command"].as_str().unwrap_or("a command");
            self.transcript
                .push_notice(format!("Pi refused {command}: {problem}"));
        }
        self.settle(Fate::Refused(id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::{ToolStatus, TranscriptItem};
    use serde_json::json;

    struct Feed(Chat, u64);

    impl Feed {
        fn send(&mut self, body: Value) -> Option<String> {
            self.1 += 1;
            let mut m = json!({"epoch": 1, "seq": self.1});
            m.as_object_mut()
                .unwrap()
                .extend(body.as_object().unwrap().clone());
            let m = serde_json::from_value(m).unwrap();
            self.0.apply(Update::Message(m))
        }
        fn record(&mut self, record: Value) -> Option<String> {
            self.send(json!({ "record": record }))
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
        assert!(f.0.is_working() && f.0.sending() == Some("hi"));
        let accepted = Update::Accepted {
            key: "k-1".into(),
            id: "h-7".into(),
            after: Some((1, 1)),
        };
        f.0.apply(accepted);
        // Somebody else's command.
        let other = json!({"type":"response","id":"h-6","command":"bash","success":true});
        assert_eq!(f.record(other), None);
        assert!(f.0.is_working());
        let no_model = json!({"type":"response","id":"h-7","command":"prompt","success":false,
            "error":"No API key found for the selected model.\n\nUse /login to log in"});
        assert_eq!(f.record(no_model).as_deref(), Some("hi"));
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
        let back = f.send(json!({"status": "stopped"}));
        assert_eq!(back.as_deref(), Some("again"));

        f.0.prompt_sent("k-2".into(), "again".into());
        let refused = Update::Refused {
            key: "k-2".into(),
            problem: "Pi is not running".into(),
        };
        assert_eq!(f.0.apply(refused).as_deref(), Some("again"));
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
        let (back, waits) = (Some("hi"), true);
        let cases = [
            // The host died with it, or only Pi did.
            (vec![status("stopped")], Some(1), back, !waits),
            (
                vec![status("restarting"), status("starting"), status("idle")],
                Some(1),
                back,
                !waits,
            ),
            // It waited for the next host, and that one's Pi has it.
            (
                vec![status("stopped"), status("idle")],
                Some(3),
                None,
                waits,
            ),
            // It ran, and then the host died.
            (vec![user.clone(), status("stopped")], Some(1), None, !waits),
            // Somebody else's turn, before this one was sent.
            (vec![user, status("stopped")], Some(2), back, !waits),
            (vec![refused], Some(1), back, !waits),
            (vec![handled, status("stopped")], Some(1), None, !waits),
            (vec![other], Some(1), None, waits),
            (vec![status("stopped")], None, None, waits),
        ];
        for (messages, after, expected, waiting) in cases {
            let mut f = Feed(Chat::new(), 0);
            f.send(status("idle"));
            f.0.prompt_sent("k-1".into(), "hi".into());
            for m in &messages {
                assert_eq!(f.send(m.clone()), None, "too early to tell: {messages:?}");
            }
            let ack = Update::Accepted {
                key: "k-1".into(),
                id: "h-7".into(),
                after: after.map(|seq| (1, seq)),
            };
            let got = f.0.apply(ack);
            assert_eq!(got.as_deref(), expected, "{messages:?} {after:?}");
            assert_eq!(f.0.sending().is_some(), waiting, "{messages:?} {after:?}");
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
            assert_eq!(f.0.apply(first), None);
            assert_eq!(f.0.apply(second).as_deref(), Some("hi"));
        }
    }

    #[test]
    fn a_session_that_is_gone_gives_the_prompt_back() {
        let mut f = Feed(Chat::new(), 0);
        f.0.prompt_sent("k-1".into(), "hi".into());
        assert_eq!(f.0.apply(Update::Lost("closed".into())), None);
        let back = f.0.apply(Update::Gone("deleted".into()));
        assert_eq!(back.as_deref(), Some("hi"));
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
}
