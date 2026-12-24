//! Pi's events, as far as the app draws them. See Pi's `docs/json.md`.
//!
//! Every other record is [`Event::Other`], so a newer Pi never breaks this.

use serde::Deserialize;
use serde_json::Value;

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

impl From<Value> for Event {
    fn from(record: Value) -> Self {
        serde_json::from_value(record.clone()).unwrap_or(Event::Other(record))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn known_events_are_typed_and_others_are_kept() {
        let delta = json!({"type":"message_update","usage":{"input":1},"assistantMessageEvent":
            {"type":"text_delta","contentIndex":0,"delta":"Hi"}});
        assert_eq!(
            Event::from(delta),
            Event::MessageUpdate {
                assistant_message_event: AssistantEvent::TextDelta {
                    content_index: 0,
                    delta: "Hi".into()
                }
            }
        );
        for other in [
            json!({"type":"compaction_start","reason":"threshold"}),
            json!({"type":"message_update","assistantMessageEvent":{"type":"brand_new"}}),
        ] {
            assert_eq!(Event::from(other.clone()), Event::Other(other));
        }
    }
}
