//! Pi's own commands and records, carried unchanged inside protocol messages.
//!
//! They are JSON objects with every field kept, so a newer Pi never loses
//! data on the way through a host. Deserializing checks only what the schema
//! requires: a string `type`, and for commands, no `id` (the host sets it).

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

/// A Pi RPC command without `id`, such as `{"type":"prompt","message":"hi"}`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(transparent)]
pub struct PiCommand(Map<String, Value>);

/// A record from Pi's stdout, such as `{"type":"agent_start"}`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(transparent)]
pub struct PiRecord(Map<String, Value>);

impl PiCommand {
    /// The command's `type`, such as `prompt`.
    pub fn kind(&self) -> &str {
        self.0
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }
    pub fn fields(&self) -> &Map<String, Value> {
        &self.0
    }
    /// The command as Pi expects it on stdin, with the host's id added.
    pub fn with_id(&self, id: &str) -> Map<String, Value> {
        let mut map = self.0.clone();
        map.insert("id".into(), Value::String(id.into()));
        map
    }
}

impl PiRecord {
    /// The record's `type`, such as `message_update`.
    pub fn kind(&self) -> &str {
        self.0
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }
    pub fn fields(&self) -> &Map<String, Value> {
        &self.0
    }
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.0.get(key)
    }
    pub fn into_value(self) -> Value {
        Value::Object(self.0)
    }
}

impl TryFrom<Value> for PiCommand {
    type Error = String;
    fn try_from(value: Value) -> Result<Self, String> {
        let Value::Object(map) = value else {
            return Err("a Pi command must be a JSON object".into());
        };
        match map.get("type") {
            Some(Value::String(t)) if !t.is_empty() => {}
            _ => return Err("a Pi command needs a string `type`".into()),
        }
        if map.contains_key("id") {
            return Err("a Pi command must not carry `id`: the host sets it".into());
        }
        Ok(Self(map))
    }
}

impl TryFrom<Value> for PiRecord {
    type Error = String;
    fn try_from(value: Value) -> Result<Self, String> {
        let Value::Object(map) = value else {
            return Err("a Pi record must be a JSON object".into());
        };
        if !matches!(map.get("type"), Some(Value::String(_))) {
            return Err("a Pi record needs a string `type`".into());
        }
        Ok(Self(map))
    }
}

impl<'de> Deserialize<'de> for PiCommand {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        PiCommand::try_from(Value::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}

impl<'de> Deserialize<'de> for PiRecord {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        PiRecord::try_from(Value::deserialize(d)?).map_err(serde::de::Error::custom)
    }
}
