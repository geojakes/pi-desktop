//! Recorded Pi sessions and the logic that plays them back.
//!
//! A recording (see `protocol/recordings/` and `protocol/recorder/`) is a
//! real `pi --mode rpc` run: the commands a client wrote to Pi's stdin, and
//! everything Pi wrote back, with timestamps. [`Recording::segments`] splits
//! it at each command, so a player can answer a live client the way Pi did.

use serde_json::{Map, Value};

/// Every recording in `protocol/recordings`, built into the binary so Fake
/// Pi runs anywhere without the repository.
pub const RECORDINGS: &[(&str, &str)] = &[
    ("chat", include_str!("../../recordings/chat.jsonl")),
    (
        "tool-call",
        include_str!("../../recordings/tool-call.jsonl"),
    ),
    ("edits", include_str!("../../recordings/edits.jsonl")),
    ("error", include_str!("../../recordings/error.jsonl")),
    ("abort", include_str!("../../recordings/abort.jsonl")),
    ("retry", include_str!("../../recordings/retry.jsonl")),
    (
        "compaction",
        include_str!("../../recordings/compaction.jsonl"),
    ),
    ("dialog", include_str!("../../recordings/dialog.jsonl")),
    (
        "dialog-cancel",
        include_str!("../../recordings/dialog-cancel.jsonl"),
    ),
    (
        "dialog-deny",
        include_str!("../../recordings/dialog-deny.jsonl"),
    ),
    (
        "dialog-select",
        include_str!("../../recordings/dialog-select.jsonl"),
    ),
    (
        "dialog-timeout",
        include_str!("../../recordings/dialog-timeout.jsonl"),
    ),
    (
        "dialog-withdraw",
        include_str!("../../recordings/dialog-withdraw.jsonl"),
    ),
    (
        "dialog-overlap",
        include_str!("../../recordings/dialog-overlap.jsonl"),
    ),
    (
        "dialog-abort",
        include_str!("../../recordings/dialog-abort.jsonl"),
    ),
    (
        "dialog-command",
        include_str!("../../recordings/dialog-command.jsonl"),
    ),
    (
        "user-bash",
        include_str!("../../recordings/user-bash.jsonl"),
    ),
    ("steer", include_str!("../../recordings/steer.jsonl")),
    (
        "queue-remove",
        include_str!("../../recordings/queue-remove.jsonl"),
    ),
    (
        "queue-stop",
        include_str!("../../recordings/queue-stop.jsonl"),
    ),
    (
        "queue-together",
        include_str!("../../recordings/queue-together.jsonl"),
    ),
    (
        "stop-early",
        include_str!("../../recordings/stop-early.jsonl"),
    ),
    ("controls", include_str!("../../recordings/controls.jsonl")),
];

/// The status key under which pi-host's guard extension reports that Pi has
/// no open dialog any more.
pub const DIALOGS_KEY: &str = "pi-host:dialogs";

/// The exit code Fake Pi uses when a dialog answer does not match the
/// recording: wrong id, an answer to no open dialog, or a different answer.
pub const EXIT_WRONG_ANSWER: i32 = 3;

/// The fields of an `extension_ui_response` that carry the answer.
pub const ANSWER_FIELDS: &[&str] = &["confirmed", "value", "cancelled"];

/// Checks a live dialog answer against the recorded one. `open` holds the
/// ids of the dialog requests Fake Pi has written and not seen answered.
/// Returns why they differ, or `None` when they match.
pub fn answer_mismatch(
    live: &Map<String, Value>,
    recorded: Option<&Map<String, Value>>,
    open: &[String],
) -> Option<String> {
    let id = live.get("id").and_then(Value::as_str).unwrap_or_default();
    if !open.iter().any(|o| o == id) {
        return Some(format!(
            "answer for dialog id {id:?}, but the open dialogs are {open:?}"
        ));
    }
    let Some(recorded) = recorded else {
        return Some("the recording has no answer at this point".into());
    };
    let recorded_id = recorded
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if recorded_id != id {
        return Some(format!(
            "answer for dialog id {id:?}, but the recording answers {recorded_id:?}"
        ));
    }
    let pick = |m: &Map<String, Value>| -> Vec<(String, Value)> {
        ANSWER_FIELDS
            .iter()
            .filter_map(|k| m.get(*k).map(|v| (k.to_string(), v.clone())))
            .collect()
    };
    let (want, got) = (pick(recorded), pick(live));
    (want != got).then(|| format!("the recording answers {want:?}, the client sent {got:?}"))
}

/// Finds the `fake-pi` executable for tests in other crates: `FAKE_PI_BIN`,
/// or Cargo's target folder above the running test binary (`cargo test`
/// builds every workspace binary before it runs tests).
pub fn binary_path() -> Option<std::path::PathBuf> {
    if let Some(p) = std::env::var_os("FAKE_PI_BIN") {
        return Some(p.into());
    }
    let exe = std::env::current_exe().ok()?;
    let name = if cfg!(windows) {
        "fake-pi.exe"
    } else {
        "fake-pi"
    };
    if let Some(found) = exe.ancestors().map(|d| d.join(name)).find(|p| p.is_file())
        && !older_than_sources(&found)
    {
        return Some(found);
    }
    build_for_tests(&exe, name)
}

/// True when a Fake Pi source file or recording changed after `binary` was
/// built, so a test would run stale code (`cargo test -p other-crate` does
/// not rebuild it).
fn older_than_sources(binary: &std::path::Path) -> bool {
    let modified = |p: &std::path::Path| p.metadata().and_then(|m| m.modified()).ok();
    let Some(built) = modified(binary) else {
        return true;
    };
    let crate_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = vec![crate_dir.join("Cargo.toml")];
    for dir in [crate_dir.join("src"), crate_dir.join("../recordings")] {
        if let Ok(entries) = std::fs::read_dir(dir) {
            files.extend(entries.flatten().map(|e| e.path()));
        }
    }
    files
        .iter()
        .filter_map(|f| modified(f))
        .any(|changed| changed > built)
}

/// `cargo test -p some-crate` builds only that crate's binaries, so Fake Pi
/// may be missing. Builds it once with the Cargo that compiled this crate,
/// into its own target folder (the main one is locked while tests run).
fn build_for_tests(exe: &std::path::Path, name: &str) -> Option<std::path::PathBuf> {
    static BUILT: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    BUILT
        .get_or_init(|| {
            let cargo = option_env!("CARGO").unwrap_or("cargo");
            let manifest = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
            let target = exe.parent()?.join("fake-pi-for-tests");
            let status = std::process::Command::new(cargo)
                .args([
                    "build",
                    "--quiet",
                    "--bin",
                    "fake-pi",
                    "--manifest-path",
                    manifest,
                ])
                .arg("--target-dir")
                .arg(&target)
                .stdout(std::process::Stdio::null())
                .status()
                .ok()?;
            let path = target.join("debug").join(name);
            (status.success() && path.is_file()).then_some(path)
        })
        .clone()
}

/// One line of a recording after the header.
#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    /// A command the client sent, `t` ms after Pi started.
    In { t: u64, command: Map<String, Value> },
    /// A record Pi wrote to stdout.
    Out { t: u64, record: Value },
    /// A line Pi wrote to stderr.
    Stderr { t: u64, line: String },
    /// Pi exited.
    Exit { t: u64, code: Option<i32> },
}

impl Entry {
    pub fn t(&self) -> u64 {
        match self {
            Entry::In { t, .. }
            | Entry::Out { t, .. }
            | Entry::Stderr { t, .. }
            | Entry::Exit { t, .. } => *t,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Recording {
    pub scenario: String,
    pub pi_version: String,
    pub description: String,
    pub entries: Vec<Entry>,
}

/// The output Pi produced in answer to one command.
#[derive(Debug, Clone)]
pub struct Segment {
    /// The command as recorded, with its recorded id (if any).
    pub command: Map<String, Value>,
    /// The output that followed, each with its delay in ms after the
    /// previous item (the first one after the command).
    pub output: Vec<(u64, Output)>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Output {
    Record(Value),
    Stderr(String),
}

impl Recording {
    /// Looks a recording up by name (`chat`) or reads it from a path.
    pub fn load(name_or_path: &str) -> Result<Self, String> {
        if let Some((_, text)) = RECORDINGS.iter().find(|(n, _)| *n == name_or_path) {
            return Self::parse(text);
        }
        let text = std::fs::read_to_string(name_or_path).map_err(|e| {
            let names: Vec<_> = RECORDINGS.iter().map(|(n, _)| *n).collect();
            format!(
                "no recording named {name_or_path:?} ({e}); built-in recordings: {}",
                names.join(", ")
            )
        })?;
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let mut lines = text.lines().filter(|l| !l.trim().is_empty());
        let header: Value = serde_json::from_str(lines.next().ok_or("empty recording")?)
            .map_err(|e| e.to_string())?;
        if header.get("recording") != Some(&Value::from(1)) {
            return Err("not a version 1 recording".into());
        }
        let field = |k: &str| {
            header
                .get(k)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let mut entries = Vec::new();
        for (n, line) in lines.enumerate() {
            let v: Value =
                serde_json::from_str(line).map_err(|e| format!("line {}: {e}", n + 2))?;
            let t = v.get("t").and_then(Value::as_u64).unwrap_or(0);
            let entry = if let Some(Value::Object(cmd)) = v.get("in") {
                Entry::In {
                    t,
                    command: cmd.clone(),
                }
            } else if let Some(rec) = v.get("out") {
                Entry::Out {
                    t,
                    record: rec.clone(),
                }
            } else if let Some(Value::String(s)) = v.get("stderr") {
                Entry::Stderr { t, line: s.clone() }
            } else if let Some(code) = v.get("exit") {
                Entry::Exit {
                    t,
                    code: code.as_i64().map(|c| c as i32),
                }
            } else {
                return Err(format!("line {}: unknown entry", n + 2));
            };
            entries.push(entry);
        }
        Ok(Self {
            scenario: field("scenario"),
            pi_version: field("pi"),
            description: field("description"),
            entries,
        })
    }

    /// Splits the recording at each command. Output before the first command
    /// (Pi writes none in RPC mode) and the exit entry are dropped.
    pub fn segments(&self) -> Vec<Segment> {
        let mut segments: Vec<Segment> = Vec::new();
        let mut last_t = 0;
        for entry in &self.entries {
            match entry {
                Entry::In { t, command } => {
                    segments.push(Segment {
                        command: command.clone(),
                        output: Vec::new(),
                    });
                    last_t = *t;
                }
                Entry::Out { t, record } => {
                    if let Some(seg) = segments.last_mut() {
                        seg.output
                            .push((t.saturating_sub(last_t), Output::Record(record.clone())));
                        last_t = *t;
                    }
                }
                Entry::Stderr { t, line } => {
                    if let Some(seg) = segments.last_mut() {
                        seg.output
                            .push((t.saturating_sub(last_t), Output::Stderr(line.clone())));
                        last_t = *t;
                    }
                }
                Entry::Exit { .. } => {}
            }
        }
        segments
    }
}

/// Returns the record with its `id` changed from the recorded command id to
/// the live one, for Pi's `response` records and `bash_execution_update`.
pub fn rewrite_id(mut record: Value, recorded: Option<&str>, live: Option<&str>) -> Value {
    let Some(obj) = record.as_object_mut() else {
        return record;
    };
    let matches = match (obj.get("id").and_then(Value::as_str), recorded) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    };
    if matches {
        match live {
            Some(id) => {
                obj.insert("id".into(), Value::String(id.into()));
            }
            None => {
                obj.remove("id");
            }
        }
    }
    record
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_built_in_recording_parses_and_starts_with_a_command() {
        for (name, _) in RECORDINGS {
            let r = Recording::load(name).unwrap();
            assert_eq!(&r.scenario, name);
            assert!(!r.pi_version.is_empty());
            assert!(
                matches!(r.entries.first(), Some(Entry::In { .. })),
                "{name}"
            );
            assert!(
                matches!(r.entries.last(), Some(Entry::Exit { code: Some(0), .. })),
                "{name}"
            );
            let segs = r.segments();
            assert!(!segs.is_empty());
            // Before anything else, Pi answers a command. In `stop-early`,
            // that is not the first one.
            let mut records = segs.iter().flat_map(|s| &s.output);
            let first_out = records.find_map(|(_, o)| match o {
                Output::Record(r) if r["type"] != "queue_update" => Some(r),
                _ => None,
            });
            assert_eq!(first_out.unwrap()["type"], "response", "{name}");
            let id = &segs[0].command["id"];
            let answered = r
                .entries
                .iter()
                .any(|e| matches!(e, Entry::Out { record, .. } if record["id"] == *id));
            assert!(answered, "{name}");
        }
    }

    #[test]
    fn every_prompt_recording_settles() {
        for (name, _) in RECORDINGS {
            let r = Recording::load(name).unwrap();
            let settled = r.entries.iter().any(
                |e| matches!(e, Entry::Out { record, .. } if record["type"] == "agent_settled"),
            );
            assert!(settled, "{name} never reaches agent_settled");
        }
    }

    #[test]
    fn dialog_recording_splits_at_the_answer() {
        let segs = Recording::load("dialog").unwrap().segments();
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[1].command["type"], "extension_ui_response");
        let Output::Record(last) = &segs[0].output.last().unwrap().1 else {
            panic!()
        };
        assert_eq!(last["type"], "extension_ui_request");
        assert_eq!(last["method"], "confirm");
    }

    #[test]
    fn answers_must_match_the_recording() {
        let obj = |v: serde_json::Value| v.as_object().unwrap().clone();
        let rec =
            obj(serde_json::json!({"type":"extension_ui_response","id":"d1","confirmed":true}));
        let open = vec!["d1".to_string()];
        assert_eq!(answer_mismatch(&rec.clone(), Some(&rec), &open), None);
        let flipped =
            obj(serde_json::json!({"type":"extension_ui_response","id":"d1","confirmed":false}));
        assert!(answer_mismatch(&flipped, Some(&rec), &open).is_some());
        let bogus =
            obj(serde_json::json!({"type":"extension_ui_response","id":"bogus","confirmed":true}));
        assert!(answer_mismatch(&bogus, Some(&rec), &open).is_some());
        assert!(answer_mismatch(&rec, Some(&rec), &[]).is_some());
        assert!(answer_mismatch(&rec, None, &open).is_some());
        let empty = obj(serde_json::json!({"type":"extension_ui_response","id":"d1"}));
        assert!(answer_mismatch(&empty, Some(&rec), &open).is_some());
    }

    #[test]
    fn rewrites_only_the_matching_id() {
        let rec = serde_json::json!({"type":"response","id":"r-1"});
        assert_eq!(
            rewrite_id(rec.clone(), Some("r-1"), Some("h-9"))["id"],
            "h-9"
        );
        assert_eq!(
            rewrite_id(rec.clone(), Some("r-2"), Some("h-9"))["id"],
            "r-1"
        );
        assert!(rewrite_id(rec, Some("r-1"), None).get("id").is_none());
    }
}
