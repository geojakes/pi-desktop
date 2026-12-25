//! Rebuilding a chat transcript from Pi's event stream.
//!
//! Pi streams assistant messages as deltas (`message_update`) and then sends
//! the authoritative message (`message_end`). Tools report start, partial
//! output, and end. [`Transcript::apply`] folds those events into
//! [`TranscriptItem`]s that a UI can draw as they change.

use serde_json::Value;

use crate::change::FileChange;
use crate::events::{AssistantEvent, Event};
use crate::message::Message;
use crate::trouble::{Trouble, readable};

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
    User(Message),
    Assistant {
        blocks: Vec<AssistantBlock>,
        streaming: bool,
    },
    Tool {
        id: String,
        name: String,
        summary: String,
        output: String,
        /// What it changes in a file, or changed once it is done.
        change: Option<FileChange>,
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
    /// The items from here on may be others than at the last
    /// [`Transcript::take_changed`].
    changed_from: usize,
}

impl Transcript {
    pub fn new() -> Self {
        Self::default()
    }

    /// Which items to draw again: all from this one on.
    pub fn take_changed(&mut self) -> usize {
        std::mem::replace(&mut self.changed_from, self.items.len()).min(self.items.len())
    }

    fn changed(&mut self, i: usize) {
        self.changed_from = self.changed_from.min(i);
    }

    fn push(&mut self, item: TranscriptItem) {
        self.insert(self.items.len(), item);
    }

    pub(crate) fn insert(&mut self, i: usize, item: TranscriptItem) {
        self.changed(i);
        self.items.insert(i, item);
    }

    /// The last item that fits, to be changed.
    fn last_mut(&mut self, fits: impl Fn(&TranscriptItem) -> bool) -> Option<&mut TranscriptItem> {
        let i = self.items.iter().rposition(fits)?;
        self.changed(i);
        Some(&mut self.items[i])
    }

    /// Adds a notice line, for example when Pi exits.
    pub fn push_notice(&mut self, text: impl Into<String>) {
        self.push(TranscriptItem::Notice(text.into()));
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
                    self.push(TranscriptItem::User(Message::from_content(
                        &message["content"],
                    )));
                    true
                }
                Some("assistant") => {
                    self.push(TranscriptItem::Assistant {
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
                    self.push(TranscriptItem::Assistant {
                        blocks,
                        streaming: false,
                    });
                }
                if let Some(error) = error {
                    self.push_notice(match Trouble::new(message) {
                        Some(trouble) => trouble.text(),
                        None => format!("Error: {}", readable(&error)),
                    });
                }
                true
            }
            Event::ToolExecutionStart {
                tool_call_id,
                tool_name,
                args,
            } => {
                self.push(TranscriptItem::Tool {
                    id: tool_call_id.clone(),
                    name: tool_name.clone(),
                    summary: summarize_args(tool_name, args),
                    output: String::new(),
                    change: FileChange::planned(tool_name, args),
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
                tool_name,
                result,
                is_error,
            } => {
                let text = result_text(result);
                match self.tool_mut(tool_call_id) {
                    Some(TranscriptItem::Tool {
                        output,
                        change,
                        status,
                        ..
                    }) => {
                        *output = text;
                        let planned = change.take();
                        *status = if *is_error {
                            ToolStatus::Failed
                        } else {
                            *change = planned.and_then(|c| c.done(tool_name, result));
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
            self.push(TranscriptItem::Assistant {
                blocks: Vec::new(),
                streaming: true,
            });
        }
        let Some(TranscriptItem::Assistant { blocks, .. }) = self.last_mut(|_| true) else {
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
        let runs = |i: &TranscriptItem| matches!(i, TranscriptItem::Tool { status, .. } if *status == ToolStatus::Running);
        while let Some(TranscriptItem::Tool { status, .. }) = self.last_mut(runs) {
            *status = ToolStatus::CutOff;
        }
        std::mem::take(&mut self.running)
    }

    pub fn ask(&mut self, id: &str, title: &str, message: &str) {
        self.push(TranscriptItem::Question {
            id: id.into(),
            title: title.into(),
            message: message.into(),
            outcome: None,
        });
    }

    pub fn close_question(&mut self, id: &str, how: &str) {
        let asked =
            |i: &TranscriptItem| matches!(i, TranscriptItem::Question { id: q, .. } if q == id);
        if let Some(TranscriptItem::Question { outcome, .. }) = self.last_mut(asked) {
            *outcome = Some(how.into());
        }
    }

    fn finish_streaming(&mut self) {
        while let Some(TranscriptItem::Assistant { streaming, .. }) = self.last_assistant_mut() {
            *streaming = false;
        }
    }

    fn last_assistant_mut(&mut self) -> Option<&mut TranscriptItem> {
        self.last_mut(|i| {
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
        self.last_mut(|i| matches!(i, TranscriptItem::Tool { id: tid, .. } if tid == id))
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
    use crate::change::ChangeKind;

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
                change: None,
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

    /// The recording was made with pi-host's guard, which tells what `write` did.
    #[test]
    fn a_tool_call_shows_what_it_changes_and_then_what_it_changed() {
        let mut t = Transcript::new();
        let mut planned = Vec::new();
        for line in include_str!("../../../protocol/recordings/edits.jsonl").lines() {
            let line: Value = serde_json::from_str(line).unwrap();
            let Some(out) = line.get("out") else { continue };
            t.apply(&out.clone().into());
            if out["type"] == "tool_execution_start"
                && let Some(TranscriptItem::Tool { change, .. }) = t.items.last()
            {
                let change = change.as_ref().unwrap();
                planned.push((change.kind, change.len()));
            }
        }
        let (plan, write) = (ChangeKind::Planned, ChangeKind::ToWrite);
        assert_eq!(planned, [(plan, 5), (write, 3), (write, 3), (plan, 2)]);
        let done = t.items.iter().filter_map(|item| match item {
            TranscriptItem::Tool { change, status, .. } => {
                let change = change.as_ref().map(|c| (c.path.as_str(), c.kind, c.len()));
                Some((*status, change))
            }
            _ => None,
        });
        let expected = [
            (
                ToolStatus::Done,
                Some(("src/main.rs", ChangeKind::Edited, 5)),
            ),
            (
                ToolStatus::Done,
                Some(("docs/hello.md", ChangeKind::Created, 3)),
            ),
            (ToolStatus::Done, Some(("README.md", ChangeKind::Edited, 4))),
            (ToolStatus::Failed, None),
        ];
        assert_eq!(done.collect::<Vec<_>>(), expected);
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

    /// The window draws again only what `take_changed` names.
    #[test]
    fn names_every_item_that_changed() {
        let mut t = Transcript::new();
        let mut before: Vec<TranscriptItem> = Vec::new();
        let (mut steps, mut spared) = (0, 0);
        let mut check = |t: &mut Transcript, what: &str| {
            let from = t.take_changed();
            assert_eq!(t.items[..from], before[..from], "{what}");
            steps += 1;
            spared += usize::from(from == t.items.len());
            before = t.items.clone();
        };
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../protocol/recordings");
        for file in std::fs::read_dir(dir).unwrap() {
            let text = std::fs::read_to_string(file.unwrap().path()).unwrap();
            for line in text.lines() {
                let line: Value = serde_json::from_str(line).unwrap();
                if let Some(out) = line.get("out") {
                    t.apply(&out.clone().into());
                    check(&mut t, &out.to_string());
                }
            }
            t.ask("q", "Sure?", "");
            check(&mut t, "ask");
            t.push_notice("Pi has stopped");
            check(&mut t, "notice");
            t.close_question("q", "Declined");
            check(&mut t, "close_question");
            t.insert(t.items.len() - 1, TranscriptItem::Notice("late".into()));
            check(&mut t, "insert");
            let start = r#"{"type":"tool_execution_start","toolCallId":"x","toolName":"bash"}"#;
            apply_all(&mut t, &[r#"{"type":"agent_start"}"#, start]);
            t.push_notice("after it");
            check(&mut t, "tool");
            t.cut_off();
            check(&mut t, "cut_off");
        }
        assert!(
            steps > 300 && spared > 50,
            "{steps} steps, {spared} without a change"
        );
    }
}
