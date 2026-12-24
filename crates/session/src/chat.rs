//! What a window shows of a session: the transcript, open questions, and
//! what Pi is doing.

use pi_session_protocol::{Answer, Dialog, DialogClosedReason, HostMessage, Status, StatusMessage};
use serde_json::Value;

use crate::client::Update;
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

/// A prompt that Pi has not taken yet.
#[derive(Debug, Clone)]
struct Sent {
    key: String,
    id: Option<String>,
    text: String,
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
            id: None,
            text,
        });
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
            Update::Gone(why) => self.connection = Connection::Gone(why),
            Update::Reset => {
                *self = Self {
                    connection: self.connection.clone(),
                    sent: self.sent.take(),
                    ..Self::new()
                }
            }
            Update::CaughtUp => self.loaded = true,
            Update::Accepted { key, id } => {
                if let Some(sent) = self.sent.as_mut().filter(|s| s.key == key) {
                    sent.id = Some(id);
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
                    DialogClosedReason::Answered => match answer {
                        Some(answer) => answer,
                        None => "Answered".into(),
                    },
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
        // The Pi that took the prompt did not get to it.
        let lost = self.sent.take_if(|s| s.id.is_some()).map(|s| s.text);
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
            "message_start" if record["message"]["role"] == "user" => self.sent = None,
            "agent_settled" => self.sent = None,
            _ => {}
        }
        self.transcript.apply(&Event::from(record));
        None
    }

    fn response(&mut self, record: &Value) -> Option<String> {
        let mine = |s: &mut Sent| s.id.is_some() && s.id.as_deref() == record["id"].as_str();
        if record["success"] != false {
            // Otherwise a turn starts, with the prompt as its first message.
            if record["data"]["disposition"] == "handled" {
                self.sent.take_if(mine);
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
        self.sent.take_if(mine).map(|s| s.text)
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
