//! Rebuilding a chat transcript from Pi's event stream.
//!
//! Pi streams assistant messages as deltas (`message_update`) and then sends
//! the authoritative message (`message_end`). Tools report start, partial
//! output, and end. [`Transcript::apply`] folds those events into
//! [`TranscriptItem`]s that a UI can draw as they change.

use serde_json::Value;

use crate::events::{AssistantEvent, Event};

#[derive(Debug, Clone, PartialEq)]
pub enum AssistantBlock {
    Text(String),
    Thinking(String),
    /// A tool call the model asked for; its execution shows up as a separate
    /// [`TranscriptItem::Tool`].
    ToolCall {
        name: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolStatus {
    Running,
    Done,
    Failed,
    /// Pi went away before the tool was done.
    CutOff,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TranscriptItem {
    User(String),
    Assistant {
        blocks: Vec<AssistantBlock>,
        streaming: bool,
    },
    Tool {
        id: String,
        name: String,
        summary: String,
        output: String,
        status: ToolStatus,
    },
    /// Something an extension asked the user.
    Question {
        id: String,
        title: String,
        message: String,
        /// How it ended; `None` while it waits for an answer.
        outcome: Option<String>,
    },
    /// A status line, such as a retry or an error.
    Notice(String),
}

#[derive(Debug, Default, Clone)]
pub struct Transcript {
    pub items: Vec<TranscriptItem>,
    /// True between `agent_start` and `agent_settled`.
    pub running: bool,
}

impl Transcript {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a notice line, for example when Pi exits.
    pub fn push_notice(&mut self, text: impl Into<String>) {
        self.items.push(TranscriptItem::Notice(text.into()));
    }

    /// Applies one event. Returns true if anything visible changed.
    pub fn apply(&mut self, event: &Event) -> bool {
        match event {
            Event::AgentStart => {
                self.running = true;
                true
            }
            Event::AgentSettled { aborted } => {
                self.running = false;
                self.finish_streaming();
                if *aborted {
                    self.push_notice("Stopped.");
                }
                true
            }
            Event::MessageStart { message } => match role(message) {
                Some("user") => {
                    self.items.push(TranscriptItem::User(text_of(message)));
                    true
                }
                Some("assistant") => {
                    self.items.push(TranscriptItem::Assistant {
                        blocks: Vec::new(),
                        streaming: true,
                    });
                    true
                }
                _ => false,
            },
            Event::MessageUpdate {
                assistant_message_event,
            } => self.apply_delta(assistant_message_event),
            Event::MessageEnd { message } => {
                if role(message) != Some("assistant") {
                    return false;
                }
                let blocks = blocks_of(message);
                // An aborted message also carries an errorMessage ("Request
                // was aborted"); `agent_settled` already says "Stopped.".
                let aborted = message.get("stopReason").and_then(Value::as_str) == Some("aborted");
                let error = message
                    .get("errorMessage")
                    .and_then(Value::as_str)
                    .filter(|_| !aborted)
                    .map(str::to_owned);
                if let Some(TranscriptItem::Assistant {
                    blocks: current,
                    streaming,
                }) = self.last_assistant_mut()
                {
                    *current = blocks;
                    *streaming = false;
                } else {
                    self.items.push(TranscriptItem::Assistant {
                        blocks,
                        streaming: false,
                    });
                }
                if let Some(error) = error {
                    self.push_notice(format!("Error: {error}"));
                }
                true
            }
            Event::ToolExecutionStart {
                tool_call_id,
                tool_name,
                args,
            } => {
                self.items.push(TranscriptItem::Tool {
                    id: tool_call_id.clone(),
                    name: tool_name.clone(),
                    summary: summarize_args(tool_name, args),
                    output: String::new(),
                    status: ToolStatus::Running,
                });
                true
            }
            Event::ToolExecutionUpdate {
                tool_call_id,
                partial_result,
                ..
            } => {
                let text = result_text(partial_result);
                match self.tool_mut(tool_call_id) {
                    Some(TranscriptItem::Tool { output, .. }) => {
                        *output = text;
                        true
                    }
                    _ => false,
                }
            }
            Event::ToolExecutionEnd {
                tool_call_id,
                result,
                is_error,
                ..
            } => {
                let text = result_text(result);
                match self.tool_mut(tool_call_id) {
                    Some(TranscriptItem::Tool { output, status, .. }) => {
                        *output = text;
                        *status = if *is_error {
                            ToolStatus::Failed
                        } else {
                            ToolStatus::Done
                        };
                        true
                    }
                    _ => false,
                }
            }
            Event::AutoRetryStart {
                attempt,
                max_attempts,
                error_message,
            } => {
                self.push_notice(format!(
                    "Retrying ({attempt}/{max_attempts}): {error_message}"
                ));
                true
            }
            _ => false,
        }
    }

    fn apply_delta(&mut self, event: &AssistantEvent) -> bool {
        if !matches!(
            self.items.last(),
            Some(TranscriptItem::Assistant {
                streaming: true,
                ..
            })
        ) {
            self.items.push(TranscriptItem::Assistant {
                blocks: Vec::new(),
                streaming: true,
            });
        }
        let Some(TranscriptItem::Assistant { blocks, .. }) = self.items.last_mut() else {
            unreachable!()
        };
        match event {
            AssistantEvent::TextStart { content_index } => {
                set_block(blocks, *content_index, AssistantBlock::Text(String::new()));
            }
            AssistantEvent::TextDelta {
                content_index,
                delta,
            } => {
                append(blocks, *content_index, delta, false);
            }
            AssistantEvent::TextEnd {
                content_index,
                content,
            } => {
                set_block(
                    blocks,
                    *content_index,
                    AssistantBlock::Text(content.clone()),
                );
            }
            AssistantEvent::ThinkingStart { content_index } => {
                set_block(
                    blocks,
                    *content_index,
                    AssistantBlock::Thinking(String::new()),
                );
            }
            AssistantEvent::ThinkingDelta {
                content_index,
                delta,
            } => {
                append(blocks, *content_index, delta, true);
            }
            AssistantEvent::ThinkingEnd {
                content_index,
                content,
            } => {
                set_block(
                    blocks,
                    *content_index,
                    AssistantBlock::Thinking(content.clone()),
                );
            }
            AssistantEvent::ToolcallStart {
                content_index,
                tool_name,
                ..
            } => {
                set_block(
                    blocks,
                    *content_index,
                    AssistantBlock::ToolCall {
                        name: tool_name.clone(),
                    },
                );
            }
            AssistantEvent::ToolcallDelta { .. } => return false,
            AssistantEvent::ToolcallEnd { .. }
            | AssistantEvent::Start
            | AssistantEvent::Done { .. }
            | AssistantEvent::Error { .. } => return false,
        }
        true
    }

    /// Pi went away: nothing that was in progress will be finished. Returns
    /// whether a turn was running.
    pub fn cut_off(&mut self) -> bool {
        self.finish_streaming();
        for item in &mut self.items {
            if let TranscriptItem::Tool { status, .. } = item
                && *status == ToolStatus::Running
            {
                *status = ToolStatus::CutOff;
            }
        }
        std::mem::take(&mut self.running)
    }

    pub fn ask(&mut self, id: &str, title: &str, message: &str) {
        self.items.push(TranscriptItem::Question {
            id: id.into(),
            title: title.into(),
            message: message.into(),
            outcome: None,
        });
    }

    pub fn close_question(&mut self, id: &str, how: &str) {
        for item in self.items.iter_mut().rev() {
            if let TranscriptItem::Question { id: q, outcome, .. } = item
                && q == id
            {
                *outcome = Some(how.into());
                return;
            }
        }
    }

    fn finish_streaming(&mut self) {
        for item in &mut self.items {
            if let TranscriptItem::Assistant { streaming, .. } = item {
                *streaming = false;
            }
        }
    }

    fn last_assistant_mut(&mut self) -> Option<&mut TranscriptItem> {
        self.items.iter_mut().rev().find(|i| {
            matches!(
                i,
                TranscriptItem::Assistant {
                    streaming: true,
                    ..
                }
            )
        })
    }

    fn tool_mut(&mut self, id: &str) -> Option<&mut TranscriptItem> {
        self.items
            .iter_mut()
            .rev()
            .find(|i| matches!(i, TranscriptItem::Tool { id: tid, .. } if tid == id))
    }
}

fn set_block(blocks: &mut Vec<AssistantBlock>, index: usize, block: AssistantBlock) {
    while blocks.len() <= index {
        blocks.push(AssistantBlock::Text(String::new()));
    }
    blocks[index] = block;
}

fn append(blocks: &mut Vec<AssistantBlock>, index: usize, delta: &str, thinking: bool) {
    if blocks.len() <= index {
        let empty = if thinking {
            AssistantBlock::Thinking(String::new())
        } else {
            AssistantBlock::Text(String::new())
        };
        set_block(blocks, index, empty);
    }
    match &mut blocks[index] {
        AssistantBlock::Text(text) | AssistantBlock::Thinking(text) => text.push_str(delta),
        AssistantBlock::ToolCall { .. } => {}
    }
}

fn role(message: &Value) -> Option<&str> {
    message.get("role").and_then(Value::as_str)
}

/// Text of a user message: `content` is a string or a list of blocks.
fn text_of(message: &Value) -> String {
    match message.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn blocks_of(message: &Value) -> Vec<AssistantBlock> {
    let Some(Value::Array(parts)) = message.get("content") else {
        return Vec::new();
    };
    parts
        .iter()
        .filter_map(|p| match p.get("type").and_then(Value::as_str) {
            Some("text") => Some(AssistantBlock::Text(str_field(p, "text"))),
            Some("thinking") => Some(AssistantBlock::Thinking(str_field(p, "thinking"))),
            Some("toolCall") => Some(AssistantBlock::ToolCall {
                name: str_field(p, "name"),
            }),
            _ => None,
        })
        .collect()
}

fn str_field(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// Text content of a tool result (`{ content: [{type: "text", text}] }`).
fn result_text(result: &Value) -> String {
    match result.get("content") {
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// A one-line description of a tool call, such as the bash command or path.
fn summarize_args(tool: &str, args: &Value) -> String {
    let key = match tool {
        "bash" => "command",
        "read" | "write" | "edit" => "path",
        _ => "",
    };
    if let Some(s) = args.get(key).and_then(Value::as_str) {
        return s.lines().next().unwrap_or_default().to_owned();
    }
    let compact = args.to_string();
    if compact.chars().count() > 120 {
        compact.chars().take(117).collect::<String>() + "..."
    } else {
        compact
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply_all(t: &mut Transcript, records: &[&str]) {
        for r in records {
            t.apply(&serde_json::from_str::<Value>(r).unwrap().into());
        }
    }

    #[test]
    fn streams_text_then_replaces_with_final_message() {
        let mut t = Transcript::new();
        apply_all(
            &mut t,
            &[
                r#"{"type":"agent_start"}"#,
                r#"{"type":"message_start","message":{"role":"user","content":"Hi","timestamp":1}}"#,
                r#"{"type":"message_end","message":{"role":"user","content":"Hi","timestamp":1}}"#,
                r#"{"type":"message_start","message":{"role":"assistant","content":[]}}"#,
                r#"{"type":"message_update","assistantMessageEvent":{"type":"text_start","contentIndex":0}}"#,
                r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"Hel"}}"#,
                r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"lo"}}"#,
            ],
        );
        assert!(t.running);
        assert_eq!(t.items[0], TranscriptItem::User("Hi".into()));
        assert_eq!(
            t.items[1],
            TranscriptItem::Assistant {
                blocks: vec![AssistantBlock::Text("Hello".into())],
                streaming: true
            }
        );

        apply_all(
            &mut t,
            &[
                r#"{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"Hello!"}]}}"#,
                r#"{"type":"agent_settled","aborted":false}"#,
            ],
        );
        assert!(!t.running);
        assert_eq!(t.items.len(), 2);
        assert_eq!(
            t.items[1],
            TranscriptItem::Assistant {
                blocks: vec![AssistantBlock::Text("Hello!".into())],
                streaming: false
            }
        );
    }

    #[test]
    fn tool_lifecycle() {
        let mut t = Transcript::new();
        apply_all(
            &mut t,
            &[
                r#"{"type":"tool_execution_start","toolCallId":"c1","toolName":"bash","args":{"command":"ls -la\necho hi"}}"#,
                r#"{"type":"tool_execution_update","toolCallId":"c1","toolName":"bash","args":{},"partialResult":{"content":[{"type":"text","text":"part"}]}}"#,
            ],
        );
        assert_eq!(
            t.items[0],
            TranscriptItem::Tool {
                id: "c1".into(),
                name: "bash".into(),
                summary: "ls -la".into(),
                output: "part".into(),
                status: ToolStatus::Running
            }
        );
        apply_all(
            &mut t,
            &[
                r#"{"type":"tool_execution_end","toolCallId":"c1","toolName":"bash","result":{"content":[{"type":"text","text":"all"}]},"isError":true}"#,
            ],
        );
        let TranscriptItem::Tool { output, status, .. } = &t.items[0] else {
            panic!()
        };
        assert_eq!(output, "all");
        assert_eq!(*status, ToolStatus::Failed);
    }

    #[test]
    fn aborted_run_adds_notice_and_stops_streaming() {
        let mut t = Transcript::new();
        apply_all(
            &mut t,
            &[
                r#"{"type":"agent_start"}"#,
                r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"par"}}"#,
                r#"{"type":"agent_settled","aborted":true}"#,
            ],
        );
        assert!(matches!(
            t.items[0],
            TranscriptItem::Assistant {
                streaming: false,
                ..
            }
        ));
        assert_eq!(t.items[1], TranscriptItem::Notice("Stopped.".into()));
    }

    #[test]
    fn assistant_error_message_becomes_notice() {
        let mut t = Transcript::new();
        apply_all(
            &mut t,
            &[
                r#"{"type":"message_start","message":{"role":"assistant","content":[]}}"#,
                r#"{"type":"message_end","message":{"role":"assistant","content":[],"stopReason":"error","errorMessage":"No API key"}}"#,
            ],
        );
        assert_eq!(
            t.items.last(),
            Some(&TranscriptItem::Notice("Error: No API key".into()))
        );
    }
}
