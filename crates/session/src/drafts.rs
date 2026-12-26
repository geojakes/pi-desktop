//! What the user has written and not sent yet, kept for each session until
//! the app is opened again.

use std::collections::HashMap;
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use crate::message::Message;

/// So long a draft can be lost if the app dies.
const DELAY: Duration = Duration::from_millis(300);

#[derive(Clone)]
pub struct Drafts(Arc<Shared>);

struct Shared {
    dir: PathBuf,
    /// Those that are not on disk yet.
    waiting: Mutex<HashMap<String, Message>>,
    changed: Condvar,
    /// Held while files are written, so that an older draft never replaces a
    /// newer one.
    writing: Mutex<()>,
}

impl Drafts {
    pub fn new(dir: PathBuf) -> Self {
        let shared = Arc::new(Shared {
            dir,
            waiting: Mutex::default(),
            changed: Condvar::new(),
            writing: Mutex::default(),
        });
        let writer = shared.clone();
        std::thread::spawn(move || {
            loop {
                let waiting = writer.waiting();
                drop(writer.changed.wait_while(waiting, |w| w.is_empty()));
                std::thread::sleep(DELAY);
                writer.write();
            }
        });
        Self(shared)
    }

    pub fn load(&self, session: &str) -> Message {
        if let Some(message) = self.0.waiting().get(session) {
            return message.clone();
        }
        let text = self.0.file(session).map(std::fs::read);
        let Some(Ok(text)) = text else {
            return Message::default();
        };
        serde_json::from_slice(&text).unwrap_or_default()
    }

    /// Keeps `message` instead of what was there. Does not block.
    pub fn save(&self, session: &str, message: Message) {
        self.0.waiting().insert(session.to_owned(), message);
        self.0.changed.notify_all();
    }

    /// Writes what is not on disk yet.
    pub fn flush(&self) {
        self.0.write();
    }

    /// Forgets the drafts of sessions that are gone.
    pub fn keep_only(&self, exists: impl Fn(&str) -> bool) {
        for entry in std::fs::read_dir(&self.0.dir).into_iter().flatten() {
            let Ok(path) = entry.map(|e| e.path()) else {
                continue;
            };
            let session = path.file_stem().and_then(|s| s.to_str());
            if session.is_none_or(|s| !exists(s)) {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

impl Shared {
    fn waiting(&self) -> MutexGuard<'_, HashMap<String, Message>> {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn file(&self, session: &str) -> Option<PathBuf> {
        let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        let plain = !session.is_empty() && session.chars().all(plain);
        plain.then(|| self.dir.join(format!("{session}.json")))
    }

    fn write(&self) {
        let _one_at_a_time = self.writing.lock().unwrap_or_else(|e| e.into_inner());
        // They stay in `waiting` until they are written, for `load`.
        let drafts = self.waiting().clone();
        for (session, message) in drafts {
            let Some(file) = self.file(&session) else {
                continue;
            };
            if let Err(e) = self.write_one(&file, &message) {
                pi_session_wire::log!(
                    "pi-desktop: could not keep a draft in {}: {e}",
                    file.display()
                );
            }
            let mut waiting = self.waiting();
            if waiting.get(&session) == Some(&message) {
                waiting.remove(&session);
            }
        }
    }

    fn write_one(&self, file: &Path, message: &Message) -> io::Result<()> {
        if message.is_empty() {
            return match std::fs::remove_file(file) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        let mut dir = std::fs::DirBuilder::new();
        dir.recursive(true).mode(0o700).create(&self.dir)?;
        let new = file.with_extension("new");
        let _ = std::fs::remove_file(&new);
        let mut options = std::fs::OpenOptions::new();
        let mut f = options
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&new)?;
        f.write_all(&serde_json::to_vec(message)?)?;
        std::fs::rename(new, file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("drafts-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_draft_is_there_at_once_and_after_a_restart() {
        let dir = scratch("restart");
        let drafts = Drafts::new(dir.clone());
        assert!(drafts.load("s-1").is_empty());
        drafts.save("s-1", "first".into());
        drafts.save("s-1", "half a thou".into());
        drafts.save("s-2", "other".into());
        assert_eq!(drafts.load("s-1").text, "half a thou");
        drafts.flush();
        let again = Drafts::new(dir.clone());
        assert_eq!(again.load("s-1").text, "half a thou");
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&dir.join("s-1.json")), 0o600);

        // Sent, or deleted with its session.
        again.save("s-1", Message::default());
        again.flush();
        again.keep_only(|s| s != "s-2");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn typing_on_while_a_draft_is_written_loses_nothing() {
        let dir = scratch("race");
        let drafts = Drafts::new(dir.clone());
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(Relaxed) {
                    drafts.flush();
                }
            });
            for i in 0..2000 {
                let text = i.to_string();
                drafts.save("s-1", (&*text).into());
                std::thread::sleep(Duration::from_micros(i % 100));
                let now = drafts.load("s-1").text;
                if now != text {
                    done.store(true, Relaxed);
                    panic!("{now} instead of {text}");
                }
            }
            done.store(true, Relaxed);
        });
        // The writer may be at work. After this it has nothing left to write.
        drafts.flush();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn it_is_written_without_being_told() {
        let dir = scratch("delay");
        let drafts = Drafts::new(dir.clone());
        // The writer is asleep by now, and has to be woken.
        std::thread::sleep(Duration::from_millis(100));
        drafts.save("s-1", "text".into());
        drafts.save("../s-1", "no such session".into());
        let file = dir.join("s-1.json");
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !file.exists() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!dir.with_file_name("s-1.json").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
