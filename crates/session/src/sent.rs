//! What this client has sent and what became of it.

use crate::client::Position;
use serde_json::Value;

use crate::message::{Message, When};

#[derive(Debug, Clone)]
pub(crate) enum What {
    /// A prompt that is neither in the conversation nor in Pi's queue yet.
    Prompt { message: Message, started: bool },
    /// All of Pi's queue comes back to the user, or if `except` is set, all
    /// but that message goes to Pi again.
    TakeBack { except: Option<Queued> },
}

/// A message in Pi's queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Queued {
    pub when: When,
    /// Its place among those with the same `when`.
    pub place: usize,
    /// As Pi has it: Pi replaces a `/skill` or a template with its text.
    pub text: String,
}

/// Pi's queue, or what was taken from it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Queue {
    pub soon: Vec<String>,
    pub later: Vec<String>,
}

impl Queue {
    pub(crate) fn new(soon: &Value, later: &Value) -> Self {
        let texts = |list: &Value| {
            let list = list.as_array().map(Vec::as_slice).unwrap_or_default();
            let texts = list.iter().filter_map(|t| t.as_str().map(str::to_owned));
            texts.collect()
        };
        Self {
            soon: texts(soon),
            later: texts(later),
        }
    }

    /// In the order in which Pi reads them.
    pub fn messages(&self) -> impl Iterator<Item = Queued> {
        let of = |when, texts: &[String]| {
            let one = move |(place, text): (usize, &String)| Queued {
                when,
                place,
                text: text.clone(),
            };
            texts.iter().enumerate().map(one).collect::<Vec<_>>()
        };
        let all = [of(When::Soon, &self.soon), of(When::Later, &self.later)];
        all.into_iter().flatten()
    }

    pub fn is_empty(&self) -> bool {
        self.soon.is_empty() && self.later.is_empty()
    }
}

/// Something that can decide what became of a command.
#[derive(Debug, Clone)]
pub(crate) enum Fate {
    /// A user's message is in the conversation, or a turn is over.
    Turn,
    /// Pi stopped. It does not get what it had not begun again.
    Stopped,
    /// Pi's response to the command with this id.
    Response(String, Response),
}

#[derive(Debug, Clone)]
pub(crate) enum Response {
    /// Pi takes the prompt, but could still die before it is in the
    /// conversation.
    Started,
    /// Pi has it in its queue, as one of the texts that came into it lately.
    Queued(Vec<String>),
    /// Nothing more to expect.
    Done,
    Refused,
    Cleared(Queue),
}

/// How it ended.
#[derive(Debug)]
pub(crate) enum End {
    Done,
    Back,
    Queued(Vec<String>),
    Cleared(Queue),
}

#[derive(Debug, Clone)]
pub(crate) struct Sent {
    pub key: String,
    pub what: What,
    /// Once the host has told: Pi's id for it, and the message after which it
    /// went to Pi.
    pub taken: Option<(String, Position)>,
    /// What happened before the host told, by message. After a lost
    /// connection, this can include all that became of it.
    pub seen: Vec<(Position, Fate)>,
}

impl Sent {
    pub fn new(key: String, what: What) -> Self {
        Self {
            key,
            what,
            taken: None,
            seen: Vec::new(),
        }
    }

    /// Whether that settles it, and if so, how.
    pub fn settled_by(&mut self, at: Position, fate: &Fate) -> Option<End> {
        let Some((mine, after)) = &self.taken else {
            self.seen.push((at, fate.clone()));
            return None;
        };
        if at <= *after {
            return None;
        }
        match fate {
            Fate::Turn => match self.what {
                What::Prompt { started: true, .. } => Some(End::Done),
                _ => None,
            },
            Fate::Stopped => Some(End::Back),
            Fate::Response(id, _) if id != mine => None,
            Fate::Response(_, Response::Started) => {
                if let What::Prompt { started, .. } = &mut self.what {
                    *started = true;
                }
                None
            }
            Fate::Response(_, Response::Queued(texts)) => Some(End::Queued(texts.clone())),
            Fate::Response(_, Response::Done) => Some(End::Done),
            Fate::Response(_, Response::Refused) => Some(End::Back),
            Fate::Response(_, Response::Cleared(queue)) => Some(End::Cleared(queue.clone())),
        }
    }

    /// The host has told when Pi got it.
    pub fn taken(&mut self, id: String, after: Position) -> Option<End> {
        self.taken = Some((id, after));
        let seen = std::mem::take(&mut self.seen);
        seen.iter()
            .find_map(|(at, fate)| self.settled_by(*at, fate))
    }
}
