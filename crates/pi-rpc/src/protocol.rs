//! Typed records for Pi's RPC protocol.
//!
//! Only the records the desktop app uses are typed. Every other event is kept
//! as [`Event::Other`] so a newer Pi never breaks parsing.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A command written to Pi's stdin. See Pi's `docs/rpc-commands.md`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    Prompt {
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        message: String,
        /// `"steer"` or `"followUp"`; required while the agent is streaming.
        #[serde(rename = "streamingBehavior", skip_serializing_if = "Option::is_none")]
        streaming_behavior: Option<String>,
    },
    Abort {
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    GetState {
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    /// The answer to an extension dialog (`extension_ui_request`).
    ExtensionUiResponse {
        id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        value: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        confirmed: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        cancelled: Option<bool>,
    },
}

impl Command {
    /// Serializes the command as one JSONL record, including the trailing LF.
    pub fn to_record(&self) -> String {
        let mut line = serde_json::to_string(self).expect("commands always serialize");
        line.push('\n');
        line
    }
}

/// The reply to one command.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Response {
    #[serde(default)]
    pub id: Option<String>,
    pub command: String,
    pub success: bool,
    #[serde(default)]
    pub data: Option<Value>,
    #[serde(default)]
    pub error: Option<String>,
}

/// One update inside a streaming assistant message (`message_update`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum AssistantEvent {
    Start,
    TextStart {
        content_index: usize,
    },
    TextDelta {
        content_index: usize,
        delta: String,
    },
    TextEnd {
        content_index: usize,
        content: String,
    },
    ThinkingStart {
        content_index: usize,
    },
    ThinkingDelta {
        content_index: usize,
        delta: String,
    },
    ThinkingEnd {
        content_index: usize,
        content: String,
    },
    ToolcallStart {
        content_index: usize,
        id: String,
        tool_name: String,
    },
    ToolcallDelta {
        content_index: usize,
        delta: String,
    },
    ToolcallEnd {
        content_index: usize,
        tool_call: Value,
    },
    Done {
        reason: Value,
        message: Value,
    },
    Error {
        reason: Value,
        error: Value,
    },
}

/// A session event. See Pi's `docs/json.md`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum Event {
    AgentStart,
    AgentEnd {
        #[serde(default)]
        will_retry: bool,
    },
    AgentSettled {
        #[serde(default)]
        aborted: bool,
    },
    TurnStart,
    TurnEnd,
    MessageStart {
        message: Value,
    },
    MessageUpdate {
        assistant_message_event: AssistantEvent,
    },
    MessageEnd {
        message: Value,
    },
    ToolExecutionStart {
        tool_call_id: String,
        tool_name: String,
        args: Value,
    },
    ToolExecutionUpdate {
        tool_call_id: String,
        tool_name: String,
        #[serde(default)]
        partial_result: Value,
    },
    ToolExecutionEnd {
        tool_call_id: String,
        tool_name: String,
        #[serde(default)]
        result: Value,
        #[serde(default)]
        is_error: bool,
    },
    AutoRetryStart {
        attempt: u32,
        max_attempts: u32,
        #[serde(default)]
        error_message: String,
    },
    /// Any event this crate does not type yet, kept as raw JSON.
    #[serde(skip)]
    Other(Value),
}

/// Everything the reader side of [`crate::PiProcess`] can deliver.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    Response(Response),
    Event(Event),
    /// An `extension_ui_request` or other record the app does not handle yet.
    Unhandled(Value),
    /// A stdout line that was not valid JSON. Pi reserves stdout for records,
    /// so this points at a bug or a wrong executable.
    Malformed {
        line: String,
        error: String,
    },
    /// One line of Pi's stderr (diagnostics, never protocol data).
    Stderr(String),
    /// Pi's stdout closed: the process exited or is exiting.
    Exited {
        code: Option<i32>,
    },
}

/// Parses one stdout record (without its trailing LF).
pub fn parse_record(line: &str) -> Incoming {
    let line = line.strip_suffix('\r').unwrap_or(line);
    let value: Value = match serde_json::from_str(line) {
        Ok(value) => value,
        Err(err) => {
            return Incoming::Malformed {
                line: line.to_owned(),
                error: err.to_string(),
            };
        }
    };
    match value.get("type").and_then(Value::as_str) {
        Some("response") => match serde_json::from_value(value.clone()) {
            Ok(response) => Incoming::Response(response),
            Err(_) => Incoming::Unhandled(value),
        },
        Some(kind) if kind.starts_with("extension_ui") => Incoming::Unhandled(value),
        Some(_) => match serde_json::from_value::<Event>(value.clone()) {
            Ok(event) => Incoming::Event(event),
            Err(_) => Incoming::Event(Event::Other(value)),
        },
        None => Incoming::Unhandled(value),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn prompt_serializes_as_one_record() {
        let cmd = Command::Prompt {
            id: Some("req-1".into()),
            message: "Hello".into(),
            streaming_behavior: None,
        };
        assert_eq!(
            cmd.to_record(),
            "{\"type\":\"prompt\",\"id\":\"req-1\",\"message\":\"Hello\"}\n"
        );
    }

    #[test]
    fn steer_uses_camel_case_field() {
        let cmd = Command::Prompt {
            id: None,
            message: "x".into(),
            streaming_behavior: Some("steer".into()),
        };
        let v: Value = serde_json::from_str(cmd.to_record().trim_end()).unwrap();
        assert_eq!(v["streamingBehavior"], "steer");
    }

    #[test]
    fn parses_response() {
        let rec = r#"{"id":"req-2","type":"response","command":"prompt","success":true,"data":{"disposition":"started"}}"#;
        let Incoming::Response(r) = parse_record(rec) else {
            panic!()
        };
        assert_eq!(r.id.as_deref(), Some("req-2"));
        assert!(r.success);
        assert_eq!(r.data.unwrap()["disposition"], "started");
    }

    #[test]
    fn parses_text_delta() {
        let rec = r#"{"type":"message_update","usage":{"input":1},"assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"Hi"}}"#;
        assert_eq!(
            parse_record(rec),
            Incoming::Event(Event::MessageUpdate {
                assistant_message_event: AssistantEvent::TextDelta {
                    content_index: 0,
                    delta: "Hi".into()
                }
            })
        );
    }

    #[test]
    fn parses_tool_end_and_strips_cr() {
        let rec = "{\"type\":\"tool_execution_end\",\"toolCallId\":\"c1\",\"toolName\":\"bash\",\"result\":{},\"isError\":true}\r";
        let Incoming::Event(Event::ToolExecutionEnd {
            tool_call_id,
            is_error,
            ..
        }) = parse_record(rec)
        else {
            panic!()
        };
        assert_eq!(tool_call_id, "c1");
        assert!(is_error);
    }

    #[test]
    fn unknown_event_is_kept() {
        let rec = r#"{"type":"compaction_start","reason":"threshold"}"#;
        assert_eq!(
            parse_record(rec),
            Incoming::Event(Event::Other(
                json!({"type":"compaction_start","reason":"threshold"})
            ))
        );
    }

    #[test]
    fn known_event_with_unexpected_shape_is_kept() {
        let rec = r#"{"type":"message_update","assistantMessageEvent":{"type":"brand_new"}}"#;
        assert!(matches!(
            parse_record(rec),
            Incoming::Event(Event::Other(_))
        ));
    }

    #[test]
    fn extension_ui_is_unhandled() {
        let rec = r#"{"type":"extension_ui_request","id":"u1","method":"confirm"}"#;
        assert!(matches!(parse_record(rec), Incoming::Unhandled(_)));
    }

    #[test]
    fn malformed_line() {
        assert!(matches!(
            parse_record("not json"),
            Incoming::Malformed { .. }
        ));
    }
}
