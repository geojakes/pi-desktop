//! Copies a conversation, or its beginning, for a new session.
//!
//! There are two copies: the journal, for the clients, and Pi's own session
//! file. Pi appends to that file only, so its beginning is a session file too.
//! Pi makes the new session from it, with `--fork`, when it first starts.

use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use pi_session_protocol::Position;
use serde_json::Value;

use crate::journal::{Journal, JournalError};
use crate::launch;
use crate::manager::Problem;

/// Beside the folder of Pi's session files: what Pi has to begin with.
const SEED: &str = "fork.jsonl";

/// Fills `to`, the folder of a new session, from another session's folder.
/// Returns the last message in the journal that both have.
pub fn fill(from: &Path, to: &Path, before: Option<&Position>) -> Result<Position, Problem> {
    std::fs::create_dir_all(to)?;
    let source = from.join("journal.db");
    let mut journal = Journal::open(&to.join("journal.db"))?;
    let copied = match journal.copy_from(&source, before.map(|at| (at.epoch, at.seq))) {
        Err(JournalError::NoMessage) => {
            let why = "There is no message of yours to fork from.";
            return Err(Problem::new(400, "invalid", why));
        }
        copied => copied?,
    };
    let pi_session = copied.pi_session.as_deref();
    let file = pi_session.map(|id| conversation(from, id)).transpose()?;
    if let Some(file) = file.flatten() {
        let seed = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(to.join(SEED))?;
        let found = copy(BufReader::new(file), &seed, copied.sent)?;
        seed.sync_all()?;
        if before.is_some() && !found {
            let why = "Pi has not saved this message, so the session can't be forked here.";
            return Err(Problem::new(409, "unavailable", why));
        }
    } else if journal.first_prompt()?.is_some() {
        // Pi saves nothing before its first answer.
        let why = "Pi has not saved this conversation, so the session can't be forked.";
        return Err(Problem::new(409, "unavailable", why));
    }
    // The new names have to last too.
    File::open(to)?.sync_all()?;
    Ok(Position {
        epoch: journal.last_epoch(),
        seq: journal.last_seq(),
    })
}

/// What there is of a session's conversation for Pi. The session can be a fork
/// itself, and Pi may not have made its own file from the seed, or not all of
/// it.
fn conversation(session: &Path, pi_session: &str) -> std::io::Result<Option<File>> {
    // First: it goes once Pi has its own.
    let seed = File::open(session.join(SEED)).ok();
    let own = launch::pi_session_file(&session.join("pi"), pi_session);
    let own = own.map(File::open).transpose()?;
    let (Some(mut own), Some(mut seed)) = (own.as_ref(), seed.as_ref()) else {
        return Ok(own.or(seed));
    };
    let short = is_cut_short(own, seed)?;
    own.rewind()?;
    seed.rewind()?;
    Ok(Some(if short { seed } else { own }.try_clone()?))
}

/// Whether a session file has only the beginning of what is in the seed, and
/// nothing else. Or nothing that Pi can use: without its first line, Pi does
/// not find the file and begins with an empty conversation.
fn is_cut_short(own: impl Read, seed: impl Read) -> std::io::Result<bool> {
    let entries = |file| {
        BufReader::new(file).lines().filter_map(|line| {
            let entry = line.map(|line| serde_json::from_str::<Value>(&line));
            match entry {
                Ok(Ok(entry)) => Some(Ok(entry)),
                // Half a line, where the writing stopped.
                Ok(Err(_)) => None,
                Err(e) => Some(Err(e)),
            }
        })
    };
    let is_header = |entry: &Value| entry["type"] == "session";
    let mut own = entries(Box::new(own) as Box<dyn Read>);
    if !own.next().transpose()?.is_some_and(|e| is_header(&e)) {
        return Ok(true);
    }
    for entry in entries(Box::new(seed)) {
        let entry = entry?;
        if is_header(&entry) {
            continue;
        }
        match own.next().transpose()? {
            None => return Ok(true),
            Some(next) if next["id"] != entry["id"] => return Ok(false),
            Some(_) => {}
        }
    }
    Ok(false)
}

/// What Pi needs besides its other arguments when it starts for a fork.
pub fn pi_args(session_dir: &Path, pi_session: &str) -> Result<Vec<String>, String> {
    let seed = session_dir.with_file_name(SEED);
    if !seed.exists() {
        return Ok(Vec::new());
    }
    let mut own = launch::pi_session_file(session_dir, pi_session);
    if let Some(file) = &own {
        // Pi was killed while it wrote it.
        let open = |path: &Path| File::open(path).map_err(|e| e.to_string());
        let short = is_cut_short(open(file)?, open(&seed)?);
        if short.map_err(|e| e.to_string())? {
            // Kept, under a name that Pi does not look for.
            let aside = file.with_extension("damaged");
            std::fs::rename(file, aside).map_err(|e| e.to_string())?;
            own = None;
        }
    }
    let mut args = Vec::new();
    if own.is_none() {
        let seed = seed.to_str().ok_or("the session's folder is not UTF-8")?;
        args.extend(["--fork".into(), seed.to_owned()]);
    }
    let Some(settings) = settings_without_messages(own.as_deref().unwrap_or(&seed)) else {
        if own.is_some() {
            // Pi has made its own from it.
            let _ = std::fs::remove_file(&seed);
        }
        return Ok(args);
    };
    // Pi forgets them as long as the conversation is empty.
    let [model, level] = settings;
    for (option, entry, name) in [
        ("--provider", &model, "provider"),
        ("--model", &model, "modelId"),
        ("--thinking", &level, "thinkingLevel"),
    ] {
        if let Some(value) = entry.as_ref().and_then(|e| e[name].as_str()) {
            args.extend([option.into(), value.into()]);
        }
    }
    Ok(args)
}

/// The latest entries that set the model and the thinking level in a session
/// file. `None` if there are messages in it.
fn settings_without_messages(file: &Path) -> Option<[Option<Value>; 2]> {
    let mut latest = [None, None];
    for line in BufReader::new(File::open(file).ok()?).lines() {
        let Ok(entry) = serde_json::from_str::<Value>(&line.ok()?) else {
            continue;
        };
        let role = entry["message"]["role"].as_str();
        if matches!(role, Some("user" | "assistant")) {
            return None;
        }
        if let Some(place) = setting(&entry) {
            latest[place] = Some(entry);
        }
    }
    Some(latest)
}

/// 0 for an entry that sets the model, 1 for the thinking level.
fn setting(entry: &Value) -> Option<usize> {
    match entry["type"].as_str() {
        Some("model_change") => Some(0),
        Some("thinking_level_change") => Some(1),
        _ => None,
    }
}

/// Copies a session file up to the user's message from the time `sent`, or
/// all of it. The model and the thinking level at the end of it are those of
/// the copy too. Returns whether the message was there.
fn copy(from: impl BufRead, to: impl Write, sent: Option<i64>) -> std::io::Result<bool> {
    let mut to = BufWriter::new(to);
    let mut last = Value::Null;
    let mut found = false;
    // The entries that set them last. Those that are not copied are later.
    let mut late: [Option<Value>; 2] = [None, None];
    let mut early: [Option<Value>; 2] = [None, None];
    for line in from.lines() {
        let line = line?;
        // Pi may be writing the last one.
        let Ok(entry) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let message = &entry["message"];
        let is_it = entry["type"] == "message"
            && message["role"] == "user"
            && sent.is_some_and(|sent| message["timestamp"] == sent);
        if is_it && entry["parentId"] != last {
            // The conversation went back before it: what comes first in the
            // file is not what comes first in the conversation.
            return Ok(false);
        }
        found |= is_it;
        if !found {
            if entry["type"] != "session" {
                last = entry["id"].clone();
            }
            writeln!(to, "{line}")?;
        }
        let Some(place) = setting(&entry) else {
            continue;
        };
        let latest = if found { &mut late } else { &mut early };
        latest[place] = Some(entry);
    }
    for (early, late) in early.into_iter().zip(late) {
        let Some(mut late) = late else { continue };
        let same = |name: &str| early.as_ref().is_some_and(|e| e[name] == late[name]);
        if ["provider", "modelId", "thinkingLevel"]
            .into_iter()
            .all(same)
        {
            continue;
        }
        let id = late["id"].clone();
        late["parentId"] = std::mem::replace(&mut last, id);
        writeln!(to, "{late}")?;
    }
    to.flush()?;
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const HEADER: &str = r#"{"type":"session","version":3,"id":"s"}"#;

    fn user(id: &str, parent: &str, sent: i64) -> String {
        json!({"type": "message", "id": id, "parentId": parent,
            "message": {"role": "user", "content": "x", "timestamp": sent}})
        .to_string()
    }

    fn model(id: &str, parent: Option<&str>, model: &str) -> String {
        json!({"type": "model_change", "id": id, "parentId": parent, "provider": "p",
            "modelId": model})
        .to_string()
    }

    fn copied(lines: &[&str], sent: Option<i64>) -> (bool, Vec<String>) {
        let mut out = Vec::new();
        let found = copy(lines.join("\n").as_bytes(), &mut out, sent).unwrap();
        let out = String::from_utf8(out).unwrap();
        (found, out.lines().map(str::to_owned).collect())
    }

    #[test]
    fn the_beginning_is_copied_with_the_latest_model() {
        let (first, one, two) = (model("a", None, "m1"), user("b", "a", 1), user("c", "b", 2));
        let (same, other) = (model("d", Some("c"), "m1"), model("e", Some("d"), "m2"));
        let level =
            r#"{"type":"thinking_level_change","id":"f","parentId":"e","thinkingLevel":"high"}"#;
        let half = r#"{"type":"mess"#;
        let all = [HEADER, &first, &one, &two, &same, half];
        let start = [HEADER.to_owned(), first.clone(), one.clone()];
        assert_eq!(copied(&all, Some(2)), (true, start.to_vec()));
        assert_eq!(copied(&all, None).1.len(), 5);

        let all = [HEADER, &first, &one, &two, &same, &other, level];
        let (found, lines) = copied(&all, Some(2));
        assert!(found);
        assert_eq!(lines[..3], start);
        let last: Vec<Value> = lines[3..]
            .iter()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let short: Vec<_> = last.iter().map(|e| [&e["id"], &e["parentId"]]).collect();
        assert_eq!(json!(short), json!([["e", "b"], ["f", "e"]]));
        assert_eq!(last[0]["modelId"], "m2");
    }

    #[test]
    fn a_file_that_pi_did_not_finish_is_told_apart() {
        let (first, one, two) = (model("a", None, "m1"), user("b", "a", 1), user("c", "b", 2));
        let short = |own: &[&str], seed: &[&str]| {
            is_cut_short(
                std::io::Cursor::new(own.join("\n")),
                std::io::Cursor::new(seed.join("\n")),
            )
            .unwrap()
        };
        let seed = [HEADER, &first, &one];
        assert!(short(&[], &seed) && short(&[HEADER], &seed));
        assert!(short(&[HEADER, &first, r#"{"type":"mess"#], &seed));
        assert!(!short(&seed, &seed));
        assert!(!short(&[HEADER, &first, &one, &two], &seed));
        // Pi cannot open it.
        assert!(short(&["\0\0", &first, &one, &two], &seed));
        // It has something of its own, which must not be lost.
        assert!(!short(&[HEADER, &first, &two], &seed));
    }

    #[test]
    fn a_message_that_is_not_after_the_others_is_not_found() {
        let (one, two) = (user("b", "a", 1), user("c", "a", 2));
        let first = model("a", None, "m1");
        assert!(copied(&[HEADER, &first, &one, &two], Some(1)).0);
        assert!(!copied(&[HEADER, &first, &one, &two], Some(2)).0);
        assert!(!copied(&[HEADER, &first, &one, &two], Some(3)).0);
    }
}
