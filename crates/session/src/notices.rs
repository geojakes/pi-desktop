//! What the user is told about their sessions while they look at something
//! else.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use pi_session_protocol::{SessionList, Status};
use serde::{Deserialize, Serialize};

/// Which kinds of notices the user wants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Wanted {
    pub needs_input: bool,
    pub done: bool,
}

impl Default for Wanted {
    fn default() -> Self {
        Self {
            needs_input: true,
            done: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    /// Replaces an earlier one about the same session.
    Show {
        session: String,
        title: String,
        text: &'static str,
    },
    /// The user does not have to look any more.
    Remove(String),
}

/// Compares each list of sessions with the one before.
pub struct Notices {
    file: PathBuf,
    wanted: Wanted,
    working: HashSet<String>,
    asking: HashSet<String>,
    /// Those with a notice that says that they need the user.
    told: HashSet<String>,
    /// Those with any notice that the user may not have seen.
    unseen: HashSet<String>,
}

impl Notices {
    /// `home` keeps what the user wants.
    pub fn new(home: &Path) -> Self {
        let file = home.join("notifications.json");
        let wanted = std::fs::read(&file).unwrap_or_default();
        Self {
            wanted: serde_json::from_slice(&wanted).unwrap_or_default(),
            file,
            working: HashSet::new(),
            asking: HashSet::new(),
            told: HashSet::new(),
            unseen: HashSet::new(),
        }
    }

    pub fn wanted(&self) -> &Wanted {
        &self.wanted
    }

    pub fn want(&mut self, wanted: Wanted) -> io::Result<()> {
        self.wanted = wanted;
        let new = self.file.with_extension("new");
        std::fs::write(&new, serde_json::to_vec_pretty(&self.wanted)?)?;
        std::fs::rename(new, &self.file)
    }

    /// `in_front` is whether the user looks at the app.
    pub fn look(&mut self, list: &SessionList, in_front: bool) -> Vec<Notice> {
        let mut notices = Vec::new();
        let sessions = list.sessions.iter().filter(|s| !s.archived);
        let (mut working, mut asking) = (HashSet::new(), HashSet::new());
        for session in sessions {
            let id = session.id.to_string();
            let show = |text| Notice::Show {
                session: id.clone(),
                title: session
                    .title
                    .clone()
                    .unwrap_or_else(|| "New session".into()),
                text,
            };
            let was_working = self.working.contains(&id);
            let works = match session.status {
                Status::Working => true,
                // Pi is on its way to going on, or to having failed.
                Status::Starting | Status::Restarting => was_working,
                Status::Idle | Status::Stopped | Status::Failed => false,
            };
            if session.needs_input {
                if !self.asking.contains(&id) && !in_front && self.wanted.needs_input {
                    notices.push(show("Pi has a question for you."));
                    self.told.insert(id.clone());
                }
                asking.insert(id.clone());
            } else if was_working && !works && !in_front && self.wanted.done {
                self.told.remove(&id);
                notices.push(show(if session.status == Status::Failed {
                    "Pi stopped because of an error."
                } else {
                    "Pi is done."
                }));
            }
            if works {
                working.insert(id);
            }
        }
        // Answered in another window, declined, or gone.
        let settled = self.told.extract_if(|id| !asking.contains(id));
        notices.extend(settled.map(Notice::Remove));
        for notice in &notices {
            match notice {
                Notice::Show { session, .. } => self.unseen.insert(session.clone()),
                Notice::Remove(session) => self.unseen.remove(session),
            };
        }
        (self.working, self.asking) = (working, asking);
        notices
    }

    /// The user looks at a session. Returns whether it has a notice, which is
    /// then to be removed.
    pub fn seen(&mut self, session: &str) -> bool {
        self.told.remove(session);
        self.unseen.remove(session)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn list(sessions: &[(&str, &str, bool)]) -> SessionList {
        let session = |(id, status, needs_input): &(&str, &str, bool)| {
            json!({"id": id, "title": format!("Title {id}"), "status": status,
                "needsInput": needs_input, "archived": *id == "old", "createdAt": 1,
                "updatedAt": 1, "workspace": {"folder": "/a"}})
        };
        let sessions: Vec<_> = sessions.iter().map(session).collect();
        serde_json::from_value(json!({"sessions": sessions, "folders": []})).unwrap()
    }

    fn notices(name: &str) -> (PathBuf, Notices) {
        let home = std::env::temp_dir().join(format!("pi-notices-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let notices = Notices::new(&home);
        (home, notices)
    }

    /// In few words.
    fn said(notices: Vec<Notice>) -> Vec<String> {
        let say = |notice| match notice {
            Notice::Show { title, text, .. } => format!("{title}: {text}"),
            Notice::Remove(session) => format!("not {session}"),
        };
        notices.into_iter().map(say).collect()
    }

    const NOTHING: [&str; 0] = [];

    #[test]
    fn a_session_that_is_done_or_asks_is_told_once() {
        let (home, mut n) = notices("once");
        // What was so before the app was opened is no news.
        let first = list(&[("a", "working", false), ("b", "working", true)]);
        assert_eq!(said(n.look(&first, true)), NOTHING);
        let asks = list(&[("a", "working", true), ("b", "working", true)]);
        assert_eq!(
            said(n.look(&asks, false)),
            ["Title a: Pi has a question for you."]
        );
        assert_eq!(said(n.look(&asks, false)), NOTHING);
        let goes_on = list(&[("a", "working", false), ("b", "working", true)]);
        assert_eq!(said(n.look(&goes_on, false)), ["not a"]);
        let done = list(&[("a", "idle", false), ("b", "working", true)]);
        assert_eq!(said(n.look(&done, false)), ["Title a: Pi is done."]);
        assert!(n.seen("a") && !n.seen("a") && !n.seen("b"));
        // Pi rests after a while.
        let rests = list(&[("a", "stopped", false), ("b", "working", true)]);
        assert_eq!(said(n.look(&rests, false)), NOTHING);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn nothing_is_said_to_a_user_who_looks() {
        let (home, mut n) = notices("looks");
        n.look(&list(&[("a", "working", false)]), true);
        assert_eq!(
            said(n.look(&list(&[("a", "working", true)]), true)),
            NOTHING
        );
        assert_eq!(said(n.look(&list(&[("a", "idle", false)]), true)), NOTHING);
        assert_eq!(said(n.look(&list(&[("a", "idle", false)]), false)), NOTHING);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn a_crash_of_pi_is_not_the_end_of_its_work() {
        let (home, mut n) = notices("crash");
        n.look(&list(&[("a", "working", false)]), false);
        for status in ["restarting", "starting", "working"] {
            assert_eq!(said(n.look(&list(&[("a", status, false)]), false)), NOTHING);
        }
        let failed = list(&[("a", "failed", false)]);
        assert_eq!(
            said(n.look(&failed, false)),
            ["Title a: Pi stopped because of an error."]
        );
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn each_kind_can_be_turned_off_for_good() {
        let (home, mut n) = notices("off");
        let steps = [
            list(&[("a", "working", false), ("old", "working", true)]),
            list(&[("a", "working", true)]),
            list(&[("a", "idle", false)]),
        ];
        let all = |n: &mut Notices| -> Vec<String> {
            steps.iter().flat_map(|l| said(n.look(l, false))).collect()
        };
        let (question, done) = (
            "Title a: Pi has a question for you.",
            "Title a: Pi is done.",
        );
        assert_eq!(all(&mut n), [question, done]);
        n.want(Wanted {
            needs_input: false,
            done: true,
        })
        .unwrap();
        assert_eq!(all(&mut Notices::new(&home)), [done]);
        n.want(Wanted {
            needs_input: true,
            done: false,
        })
        .unwrap();
        assert_eq!(all(&mut Notices::new(&home)), [question, "not a"]);
        std::fs::remove_dir_all(home).unwrap();
    }
}
