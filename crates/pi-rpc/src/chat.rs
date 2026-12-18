//! A chat with one Pi process: the transcript plus Pi's state.
//!
//! [`Chat::apply`] takes everything [`crate::PiProcess`] delivers and says
//! whether the view must repaint, and whether a reply must go back to Pi.
//! It has no UI code, so it is tested against Fake Pi recordings.

use std::collections::VecDeque;

use serde_json::Value;

use crate::protocol::{Command, Event, Incoming};
use crate::transcript::Transcript;

#[derive(Debug, Clone, PartialEq)]
pub enum ChatStatus {
    /// Pi was started and has not answered yet.
    Starting,
    /// Pi waits for a prompt.
    Idle,
    /// Pi is running a prompt.
    Working,
    /// Pi exited.
    Exited(Option<i32>),
}

#[derive(Debug, Default)]
pub struct Applied {
    /// Something visible changed.
    pub changed: bool,
    /// A command to send to Pi right away.
    pub reply: Option<Command>,
}

#[derive(Debug)]
pub struct Chat {
    pub transcript: Transcript,
    pub status: ChatStatus,
    /// The last lines Pi wrote to stderr, for error reports.
    pub stderr: VecDeque<String>,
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
            status: ChatStatus::Starting,
            stderr: VecDeque::new(),
        }
    }

    pub fn is_working(&self) -> bool {
        self.status == ChatStatus::Working
    }

    pub fn apply(&mut self, incoming: Incoming) -> Applied {
        let mut out = Applied::default();
        match incoming {
            Incoming::Event(event) => {
                match &event {
                    Event::AgentStart => self.status = ChatStatus::Working,
                    Event::AgentSettled { .. } => self.status = ChatStatus::Idle,
                    _ => {}
                }
                out.changed = self.transcript.apply(&event)
                    || matches!(event, Event::AgentStart | Event::AgentSettled { .. });
            }
            Incoming::Response(r) => {
                if self.status == ChatStatus::Starting {
                    self.status = ChatStatus::Idle;
                    out.changed = true;
                }
                if !r.success {
                    let error = r.error.unwrap_or_else(|| "no reason given".into());
                    self.transcript
                        .push_notice(format!("Pi refused {}: {error}", r.command));
                    out.changed = true;
                }
            }
            Incoming::Unhandled(value) => {
                if value.get("type").and_then(Value::as_str) == Some("extension_ui_request") {
                    let method = value
                        .get("method")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let title = value
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    match method {
                        "select" | "confirm" | "input" | "editor" => {
                            // Dialogs come with pi-host in L1. Until then, say
                            // what was asked and cancel, so Pi does not wait.
                            self.transcript.push_notice(format!(
                                "An extension asked \"{title}\". This test app cannot answer questions yet, so it was cancelled."
                            ));
                            if let Some(id) = value.get("id").and_then(Value::as_str) {
                                out.reply = Some(Command::ExtensionUiResponse {
                                    id: id.to_owned(),
                                    value: None,
                                    confirmed: None,
                                    cancelled: Some(true),
                                });
                            }
                            out.changed = true;
                        }
                        "notify" => {
                            let message = value
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            self.transcript.push_notice(message.to_owned());
                            out.changed = true;
                        }
                        _ => {}
                    }
                }
            }
            Incoming::Malformed { line, .. } => {
                let short: String = line.chars().take(80).collect();
                self.transcript
                    .push_notice(format!("Pi wrote a line that is not a record: {short}"));
                out.changed = true;
            }
            Incoming::Stderr(line) => {
                if self.stderr.len() == 20 {
                    self.stderr.pop_front();
                }
                self.stderr.push_back(line);
            }
            Incoming::Exited { code } => {
                self.status = ChatStatus::Exited(code);
                let tail = self
                    .stderr
                    .iter()
                    .rev()
                    .take(3)
                    .rev()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n");
                let mut notice = match code {
                    Some(0) => "Pi exited.".to_owned(),
                    Some(c) => format!("Pi exited with code {c}."),
                    None => "Pi was stopped by a signal.".to_owned(),
                };
                if code != Some(0) && !tail.is_empty() {
                    notice.push_str(&format!(" Last output:\n{tail}"));
                }
                self.transcript.push_notice(notice);
                out.changed = true;
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::parse_record;
    use crate::transcript::TranscriptItem;

    #[test]
    fn dialogs_are_cancelled_with_a_notice() {
        let mut chat = Chat::new();
        let out = chat.apply(parse_record(
            r#"{"type":"extension_ui_request","id":"u1","method":"confirm","title":"Run?"}"#,
        ));
        assert!(out.changed);
        assert_eq!(
            out.reply,
            Some(Command::ExtensionUiResponse {
                id: "u1".into(),
                value: None,
                confirmed: None,
                cancelled: Some(true)
            })
        );
        assert!(
            matches!(chat.transcript.items.last(), Some(TranscriptItem::Notice(n)) if n.contains("Run?"))
        );
    }

    #[test]
    fn status_follows_the_run() {
        let mut chat = Chat::new();
        chat.apply(parse_record(
            r#"{"type":"response","command":"prompt","success":true,"id":"1"}"#,
        ));
        assert_eq!(chat.status, ChatStatus::Idle);
        chat.apply(parse_record(r#"{"type":"agent_start"}"#));
        assert!(chat.is_working());
        chat.apply(parse_record(r#"{"type":"agent_settled","aborted":false}"#));
        assert_eq!(chat.status, ChatStatus::Idle);
    }

    #[test]
    fn exit_shows_stderr_tail() {
        let mut chat = Chat::new();
        chat.apply(Incoming::Stderr("Error: no model configured".into()));
        chat.apply(Incoming::Exited { code: Some(1) });
        assert_eq!(chat.status, ChatStatus::Exited(Some(1)));
        assert!(
            matches!(chat.transcript.items.last(), Some(TranscriptItem::Notice(n)) if n.contains("no model configured"))
        );
    }
}
