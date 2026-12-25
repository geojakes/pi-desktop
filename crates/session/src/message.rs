//! What the user writes to Pi.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Picture {
    /// Such as `image/png`.
    pub mime: String,
    /// In base64. Shared, because it can be large and has many copies.
    pub data: Arc<str>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pictures: Vec<Picture>,
}

/// When Pi reads a message that comes while it works. Otherwise it makes no
/// difference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    /// Before it asks the model again.
    Soon,
    /// Once it is done.
    Later,
}

impl Message {
    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty() && self.pictures.is_empty()
    }

    /// Puts another message behind this one.
    pub fn add(&mut self, other: Self) {
        if !self.text.is_empty() && !other.text.is_empty() {
            self.text.push_str("\n\n");
        }
        self.text.push_str(&other.text);
        self.pictures.extend(other.pictures);
    }

    /// The command that sends it. Pi queues it while it works, and otherwise
    /// begins at once. Its `steer` and `follow_up` would do neither for a
    /// slash command, nor for a Pi that has just become idle.
    pub fn to_command(&self, when: When) -> Value {
        let behavior = match when {
            When::Soon => "steer",
            When::Later => "followUp",
        };
        let mut command = json!({
            "type": "prompt",
            "message": self.text,
            "streamingBehavior": behavior,
        });
        if !self.pictures.is_empty() {
            let images = self
                .pictures
                .iter()
                .map(|p| json!({"type": "image", "data": &*p.data, "mimeType": p.mime}));
            command["images"] = images.collect();
        }
        command
    }

    /// Reads the `content` of a user's message: a string or a list of blocks.
    pub fn from_content(content: &Value) -> Self {
        if let Value::String(text) = content {
            return text.as_str().into();
        }
        let parts = content.as_array().map(Vec::as_slice).unwrap_or_default();
        let text = |v: &Value| v.as_str().map(str::to_owned);
        let texts: Vec<_> = parts.iter().filter_map(|p| text(&p["text"])).collect();
        let pictures = parts.iter().filter_map(|p| {
            Some(Picture {
                mime: text(&p["mimeType"])?,
                data: p["data"].as_str()?.into(),
            })
        });
        Self {
            text: texts.join("\n"),
            pictures: pictures.collect(),
        }
    }
}

impl From<&str> for Message {
    fn from(text: &str) -> Self {
        Self {
            text: text.into(),
            pictures: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_goes_to_pi_and_comes_back() {
        let message = Message {
            text: "look".into(),
            pictures: vec![Picture {
                mime: "image/png".into(),
                data: "AAAA".into(),
            }],
        };
        let image = json!({"type": "image", "data": "AAAA", "mimeType": "image/png"});
        let sent = |behavior: &str| {
            json!({"type": "prompt", "message": "look", "streamingBehavior": behavior,
                "images": [image]})
        };
        assert_eq!(message.to_command(When::Soon), sent("steer"));
        assert_eq!(message.to_command(When::Later), sent("followUp"));
        let content = json!([{"type": "text", "text": "look"}, image]);
        assert_eq!(Message::from_content(&content), message);
    }
}
