//! Types for the Pi session protocol.
//!
//! The types in this crate are generated at build time from
//! `protocol/schema/session-protocol.schema.json`, so a schema change breaks
//! every consumer's build at once. This file adds only the protocol version,
//! the JSONL framing and a few constructors.
//!
//! A client and a host exchange one JSON object per line, split on LF only:
//!
//! ```text
//! client -> host  {"hello":{"protocol":[1,1],"client":"mac-7f3a"}}
//! host -> client  {"welcome":{"protocol":1,"host":"reference-host 0.1.0",...}}
//! client -> host  {"resumeFrom":{"journal":"j-5c1e...","epoch":0,"seq":0}}
//! host -> client  {"replay":{"from":1,"reset":false}}
//! host -> client  {"epoch":1,"seq":1,"status":"starting"} ... {"caughtUp":{...}}
//! client -> host  {"command":{"type":"prompt","message":"hi"},"key":"k-1"}
//! host -> client  {"ack":{"key":"k-1","id":"h-1"}}
//! ```

#![allow(clippy::all)]

mod generated {
    include!(concat!(env!("OUT_DIR"), "/generated.rs"));
}

pub mod pi;

pub use generated::*;
pub use pi::{PiCommand, PiRecord};

/// The protocol versions this crate speaks.
pub const PROTOCOL_MIN: u64 = 1;
pub const PROTOCOL_MAX: u64 = 1;

/// The JSON Schema this crate was generated from.
pub const SCHEMA: &str = include_str!("../../schema/session-protocol.schema.json");

/// How long a host remembers a command key, so a retried command is not run
/// twice.
pub const COMMAND_KEY_TTL: std::time::Duration = std::time::Duration::from_secs(600);

/// Pi commands a host refuses, because they would replace the session under
/// the host.
pub const BLOCKED_COMMANDS: &[&str] = &["new_session", "switch_session", "fork", "clone"];

/// Serializes one message as a JSONL line, with the trailing LF.
pub fn encode<T: serde::Serialize>(message: &T) -> String {
    let mut line = serde_json::to_string(message).expect("protocol messages always serialize");
    line.push('\n');
    line
}

/// Parses one line (without its LF; a trailing CR is ignored).
pub fn decode<T: serde::de::DeserializeOwned>(line: &str) -> Result<T, serde_json::Error> {
    serde_json::from_str(line.strip_suffix('\r').unwrap_or(line))
}

impl ClientMessage {
    pub fn hello(client: &str) -> Self {
        ClientMessage::HelloMessage(HelloMessage {
            hello: Hello {
                protocol: VersionRange([PROTOCOL_MIN, PROTOCOL_MAX]),
                client: client
                    .try_into()
                    .expect("client id must be 1 to 128 characters"),
            },
        })
    }

    /// A Pi command. `command` must be a JSON object with a `type`.
    pub fn command(key: &str, command: serde_json::Value) -> Self {
        ClientMessage::CommandMessage(CommandMessage {
            command: PiCommand::try_from(command)
                .expect("a Pi command is an object with a type and no id"),
            key: key
                .try_into()
                .expect("command key must be 1 to 128 characters"),
        })
    }

    /// Resumes from `(epoch, seq)` of the journal `journal` (the id from
    /// `welcome`). A client with no cache passes epoch 0 and seq 0.
    pub fn resume_from(journal: &str, epoch: u64, seq: u64) -> Self {
        ClientMessage::ResumeFromMessage(ResumeFromMessage {
            resume_from: ResumeFrom {
                journal: journal
                    .try_into()
                    .expect("journal id must be 1 to 128 characters"),
                epoch,
                seq,
            },
        })
    }

    pub fn answer(answer: Answer) -> Self {
        ClientMessage::AnswerMessage(AnswerMessage { answer })
    }
}

impl HostMessage {
    /// The `(epoch, seq)` of a numbered message, or `None` for the others.
    pub fn position(&self) -> Option<(u64, u64)> {
        match self {
            HostMessage::RecordMessage(m) => Some((m.epoch, m.seq)),
            HostMessage::StatusMessage(m) => Some((m.epoch, m.seq)),
            HostMessage::DialogMessage(m) => Some((m.epoch, m.seq)),
            HostMessage::DialogClosedMessage(m) => Some((m.epoch, m.seq)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn validator() -> jsonschema::Validator {
        let schema: Value = serde_json::from_str(SCHEMA).unwrap();
        jsonschema::validator_for(&schema).unwrap()
    }

    fn check(kind: &str, message: Value) {
        let wrapped = json!({ kind: message });
        let v = validator();
        let errors: Vec<String> = v.iter_errors(&wrapped).map(|e| e.to_string()).collect();
        assert!(
            errors.is_empty(),
            "{message} is not a valid {kind} message: {errors:?}"
        );
    }

    fn reject(kind: &str, message: Value) {
        assert!(
            !validator().is_valid(&json!({ kind: message })),
            "{message} should not be a valid {kind} message"
        );
    }

    #[test]
    fn examples_in_the_design_are_valid() {
        check(
            "client",
            json!({"hello":{"protocol":[1,2],"client":"mac-7f3a"}}),
        );
        check(
            "client",
            json!({"command":{"type":"prompt","message":"hi"},"key":"k-91"}),
        );
        check(
            "client",
            json!({"resumeFrom":{"journal":"j-5c1e","epoch":3,"seq":1180}}),
        );
        check(
            "client",
            json!({"answer":{"dialog":"d-4","confirmed":true}}),
        );
        check(
            "host",
            json!({"welcome":{"protocol":1,"host":"reference-host 0.1.0","journal":"j-5c1e","pi":"1.10.0","epoch":3,"seq":1187,"status":"idle","openDialogs":[]}}),
        );
        check("host", json!({"ack":{"key":"k-91","id":"h-512"}}));
        check(
            "host",
            json!({"ack":{"key":"k-92","error":"new_session is not allowed","code":"blocked"}}),
        );
        check("host", json!({"replay":{"from":1181,"reset":false}}));
        check(
            "host",
            json!({"epoch":3,"seq":1188,"record":{"type":"agent_start"}}),
        );
        check("host", json!({"epoch":3,"seq":1189,"status":"working"}));
        check(
            "host",
            json!({"epoch":3,"seq":1190,"dialog":{"id":"d-4","method":"confirm","title":"Run?"}}),
        );
        check(
            "host",
            json!({"epoch":3,"seq":1191,"dialogClosed":{"id":"d-4","reason":"answered"}}),
        );
        check("host", json!({"caughtUp":{"epoch":3,"seq":1191}}));
        check(
            "host",
            json!({"refused":{"reason":"no common version","supported":[1,1]}}),
        );
    }

    #[test]
    fn schema_rejects_bad_messages() {
        reject(
            "client",
            json!({"command":{"type":"prompt","id":"x"},"key":"k"}),
        );
        reject("client", json!({"command":{"type":"prompt"}}));
        reject("client", json!({"hello":{"protocol":[1],"client":"a"}}));
        reject(
            "host",
            json!({"epoch":1,"seq":2,"record":{"type":"x"},"status":"idle"}),
        );
        reject("host", json!({"epoch":1,"seq":2,"status":"sleeping"}));
        reject("client", json!({"resumeFrom":{"epoch":3,"seq":1180}}));
        reject("host", json!({"ack":{"key":"k","error":"no code"}}));
        reject(
            "host",
            json!({"ack":{"key":"k","error":"x","code":"later"}}),
        );
        reject("host", json!({"replay":{"from":0,"reset":false}}));
    }

    #[test]
    fn client_messages_round_trip() {
        let msgs = [
            ClientMessage::hello("mac-1"),
            ClientMessage::command("k-1", json!({"type":"prompt","message":"hi"})),
            ClientMessage::resume_from("j-1", 2, 40),
            ClientMessage::answer(Answer {
                dialog: "d-1".into(),
                value: Some("Allow".into()),
                confirmed: None,
                cancelled: None,
            }),
        ];
        for m in msgs {
            let line = encode(&m);
            assert!(line.ends_with('\n') && !line[..line.len() - 1].contains('\n'));
            let back: ClientMessage = decode(line.trim_end_matches('\n')).unwrap();
            assert_eq!(
                serde_json::to_value(&back).unwrap(),
                serde_json::to_value(&m).unwrap()
            );
            check("client", serde_json::from_str(&line).unwrap());
        }
    }

    #[test]
    fn host_messages_decode_to_the_right_variant() {
        let m: HostMessage =
            decode(r#"{"epoch":1,"seq":5,"record":{"type":"agent_start","x":[1]}}"#).unwrap();
        let HostMessage::RecordMessage(r) = &m else {
            panic!("{m:?}")
        };
        assert_eq!(r.record.kind(), "agent_start");
        assert_eq!(
            r.record.get("x"),
            Some(&json!([1])),
            "Pi records pass unchanged"
        );
        assert_eq!(m.position(), Some((1, 5)));

        let m: HostMessage = decode(r#"{"epoch":1,"seq":6,"status":"idle"}"#).unwrap();
        assert!(matches!(
            m,
            HostMessage::StatusMessage(StatusMessage {
                status: Status::Idle,
                ..
            })
        ));

        let m: HostMessage = decode("{\"ack\":{\"key\":\"k\",\"id\":\"h-1\"}}\r").unwrap();
        assert!(matches!(m, HostMessage::AckMessage(_)));
        assert_eq!(m.position(), None);
    }

    #[test]
    fn messages_about_providers_are_valid() {
        for message in [
            json!({"connect": {"provider": "openai", "with": "key"}}),
            json!({"connect": {"provider": "openai", "with": "account"}}),
            json!({"disconnect": {"provider": "openai"}}),
            json!({"answer": {"id": "q1", "value": "a key"}}),
            json!({"cancel": {}}),
        ] {
            check("providersClient", message.clone());
            let read: ProvidersClientMessage = decode(&message.to_string()).unwrap();
            assert_eq!(serde_json::to_value(read).unwrap(), message);
        }
        // From an app that knows only keys.
        let old = r#"{"connect": {"provider": "openai"}}"#;
        let read: ProvidersClientMessage = decode(old).unwrap();
        assert_eq!(json!(read)["connect"]["with"], "key");
        for message in [
            json!({"providers": [
                {"id": "openai", "name": "OpenAI", "takesKey": true, "state": "notConnected"},
                {"id": "groq", "name": "Groq", "takesKey": true, "state": "connected",
                    "from": "environment", "variable": "GROQ_API_KEY"},
            ]}),
            json!({"ask": {"id": "q1", "message": "Enter an API key"}}),
            json!({"progress": {"message": "Checking…"}}),
            json!({"progress": {"message": "Enter this", "url": "https://x/", "code": "A-1"}}),
            json!({"connected": {"provider": "openai", "notChecked": "It did not answer."}}),
            json!({"disconnected": {"provider": "openai"}}),
            json!({"disconnected": {"provider": "openai", "keyLeft": "openai.0a"}}),
            json!({"cancelled": {"provider": "openai"}}),
            json!({"failed": {"message": "Pi could not start."}}),
        ] {
            check("providersHost", message.clone());
            decode::<ProvidersHostMessage>(&message.to_string()).unwrap();
        }
        reject("providersClient", json!({"connect": {}}));
        let odd = json!({"providers": [{"id": "x", "name": "X", "takesKey": true, "state": "?"}]});
        reject("providersHost", odd);
    }

    #[test]
    fn messages_about_mcp_servers_are_valid() {
        for message in [
            json!({"list": {}}),
            json!({"list": {"folder": "/a"}}),
            json!({"add": {"name": "docs", "url": "https://example.com/mcp"}}),
            json!({"add": {"name": "docs", "url": "https://a", "token": "t", "headers": {"X-A": "b"}}}),
            json!({"add": {"name": "docs", "command": "npx", "args": ["-y", "x"]}}),
            json!({"add": {"name": "docs", "command": "npx", "args": ["x"], "env": {"A": "b"}}}),
            json!({"remove": {"name": "docs"}}),
            json!({"turn": {"name": "docs", "on": false}}),
            json!({"signIn": {"name": "docs"}}),
            json!({"signOut": {"name": "docs"}}),
            json!({"cancel": {}}),
        ] {
            check("mcpClient", message.clone());
            let read: McpClientMessage = decode(&message.to_string()).unwrap();
            assert_eq!(serde_json::to_value(read).unwrap(), message);
        }
        for message in [
            json!({"servers": [
                {"name": "docs", "target": "https://a", "state": "needsSignIn"},
                {"name": "git", "target": "x y", "state": "connected", "tools": ["a"],
                    "signedIn": true},
                {"name": "its", "target": "z", "state": "unknown", "fromProject": true},
                {"name": "bad", "target": "z", "state": "failed", "error": "No."},
            ], "problems": ["mcp.json: no"]}),
            json!({"progress": {"url": "https://a/authorize"}}),
            json!({"done": {"name": "docs"}}),
            json!({"cancelled": {"name": "docs"}}),
            json!({"failed": {"name": "docs", "message": "No."}}),
            json!({"failed": {"message": "Pi could not start."}}),
        ] {
            check("mcpHost", message.clone());
            decode::<McpHostMessage>(&message.to_string()).unwrap();
        }
        reject("mcpClient", json!({"signIn": {}}));
    }

    #[test]
    fn unicode_separators_stay_inside_one_line() {
        let m = ClientMessage::command("k", json!({"type":"prompt","message":"a\u{2028}b\nc"}));
        let line = encode(&m);
        assert_eq!(line.matches('\n').count(), 1);
        let back = decode::<ClientMessage>(line.trim_end()).unwrap();
        assert_eq!(
            serde_json::to_value(back).unwrap(),
            serde_json::to_value(m).unwrap()
        );
    }
}
