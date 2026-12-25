//! `@` and a part of a path, in the text of a message. Pi reads the file, so
//! only its path is written, as Pi's terminal does it.

use std::ops::Range;

use pi_session_protocol::FoundFiles;

/// One that is being typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mention {
    /// Where it is in the text, in bytes.
    pub range: Range<usize>,
    /// The part of a path.
    pub typed: String,
}

impl Mention {
    /// The one that the cursor is in, or right behind.
    pub fn at(text: &str, cursor: usize) -> Option<Self> {
        let before = text.get(..cursor)?;
        let line = before.rfind('\n').map_or(0, |i| i + 1);
        // One in quotes can have spaces in it.
        let quoted = before[line..].rfind("@\"").map(|i| line + i);
        let open = quoted.filter(|i| !before[i + 2..].contains('"'));
        let (start, typed) = match open {
            Some(i) => (i, &before[i + 2..]),
            None => {
                let word = before
                    .char_indices()
                    .rev()
                    .find(|(_, c)| c.is_whitespace())
                    .map_or(0, |(i, c)| i + c.len_utf8());
                let start = word + before[word..].find('@')?;
                (start, &before[start + 1..])
            }
        };
        // Not in "me@example.com".
        let ahead = before[..start].chars().next_back();
        if !ahead.is_none_or(|c| c.is_whitespace() || "([{<`'\"".contains(c)) {
            return None;
        }
        let rest = &text[cursor..];
        let end = if open.is_some() {
            let line = rest.split('\n').next().unwrap_or_default();
            line.find('"').map_or(0, |i| i + 1)
        } else {
            rest.find(char::is_whitespace).unwrap_or(rest.len())
        };
        Some(Self {
            range: start..cursor + end,
            typed: typed.to_owned(),
        })
    }
}

/// What to write for a file. A folder has a `/` at its end, and the user can
/// type on from there.
pub fn mention(path: &str) -> String {
    if path.contains(char::is_whitespace) {
        format!("@\"{path}\" ")
    } else if path.ends_with('/') {
        format!("@{path}")
    } else {
        format!("@{path} ")
    }
}

/// Asks the host for files, one question at a time, however fast the user
/// types.
#[derive(Debug, Default)]
pub struct Finder {
    asked: bool,
    found: Option<(String, FoundFiles)>,
}

impl Finder {
    /// What to ask the host now, for what is typed.
    pub fn want(&mut self, typed: &str) -> Option<String> {
        if self.asked || matches!(&self.found, Some((text, _)) if text == typed) {
            return None;
        }
        self.asked = true;
        Some(typed.to_owned())
    }

    /// The host has answered, or could not. The user may have typed on since.
    pub fn found(&mut self, text: String, files: Option<FoundFiles>) {
        self.asked = false;
        let files = files.unwrap_or_else(|| FoundFiles {
            files: Vec::new(),
            partial: false,
        });
        self.found = Some((text, files));
    }

    /// The user does something else. The files can change until the next time.
    pub fn forget(&mut self) {
        self.found = None;
    }

    /// What the list shows, which is empty while the host looks. `None` if
    /// there is no list: nothing fits, or the user only moved the cursor to
    /// a file name, and Enter sends the message.
    pub fn list(&self, typed: &str) -> Option<Vec<String>> {
        match self.files(typed) {
            Some(files) => (!files.is_empty()).then_some(files),
            None => self.asked.then(Vec::new),
        }
    }

    /// `None` if that is not known yet.
    fn files(&self, typed: &str) -> Option<Vec<String>> {
        let (text, found) = self.found.as_ref()?;
        if text == typed {
            return Some(found.files.clone());
        }
        // Those of before that still fit, so that the list does not flicker.
        let (text, typed) = (text.to_lowercase(), typed.to_lowercase());
        let files = found.files.iter();
        let fitting = files.filter(|f| f.to_lowercase().contains(&typed));
        let fitting: Vec<_> = fitting.cloned().collect();
        (typed.starts_with(&text) && !fitting.is_empty()).then_some(fitting)
    }

    /// Not all files of the folder can be found.
    pub fn is_partial(&self) -> bool {
        matches!(&self.found, Some((_, found)) if found.partial)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `|` is the cursor. Returns the text with the mention in brackets.
    fn at(text: &str) -> Option<(String, String)> {
        let cursor = text.find('|').unwrap();
        let text = text.replacen('|', "", 1);
        let m = Mention::at(&text, cursor)?;
        Some((text[m.range].to_owned(), m.typed))
    }

    #[test]
    fn a_mention_is_found_at_the_cursor() {
        let is = |text: &str, whole: &str, typed: &str| {
            assert_eq!(at(text), Some((whole.into(), typed.into())), "{text}");
        };
        is("@|", "@", "");
        is("read @src/ma|", "@src/ma", "src/ma");
        is("read @src/ma| and", "@src/ma", "src/ma");
        is("read @src/|main.rs and", "@src/main.rs", "src/");
        is("two\nlines (@ä|", "@ä", "ä");
        is("x\u{3000}@a|", "@a", "a");
        is("see @\"my no|", "@\"my no", "my no");
        is("see @\"my no|tes.md\" now", "@\"my notes.md\"", "my no");
        for text in [
            "|@a",
            "@a |",
            "me@example.com|",
            "see @\"a b\" |",
            "@a\n|",
            "plain|",
        ] {
            assert_eq!(at(text), None, "{text}");
        }
    }

    #[test]
    fn it_can_be_read_back() {
        for path in ["src/main.rs", "my notes.md", "src/"] {
            let text = mention(path);
            let end = text.trim_end().trim_end_matches('"').len();
            assert_eq!(Mention::at(&text, end).unwrap().typed, path);
        }
        assert_eq!(mention("src/"), "@src/", "to type on");
        assert_eq!(mention("a b"), "@\"a b\" ");
    }

    #[test]
    fn enter_waits_only_for_an_answer_that_will_come() {
        let mut finder = Finder::default();
        assert_eq!(finder.list("ma"), None);
        assert!(finder.want("ma").is_some());
        assert_eq!(finder.list("ma"), Some(vec![]));
        let files = |files: &[&str]| {
            Some(FoundFiles {
                files: files.iter().map(|f| (*f).to_owned()).collect(),
                partial: false,
            })
        };
        finder.found("ma".into(), files(&["src/map.rs"]));
        assert_eq!(finder.list("ma"), Some(vec!["src/map.rs".into()]));
        // The user took it, and then went back into its name.
        finder.forget();
        assert_eq!(finder.list("src/map.r"), None);
        // Nothing fits, or the host could not look.
        for answer in [files(&[]), None] {
            assert!(finder.want("zz").is_some());
            finder.found("zz".into(), answer);
            assert_eq!(finder.list("zz"), None);
            finder.forget();
        }
    }

    #[test]
    fn typing_fast_asks_once_at_a_time() {
        let found = |files: &[&str]| {
            Some(FoundFiles {
                files: files.iter().map(|f| (*f).to_owned()).collect(),
                partial: false,
            })
        };
        let mut finder = Finder::default();
        assert_eq!(finder.want("m"), Some("m".into()));
        assert_eq!(finder.files("m"), None);
        assert_eq!(finder.want("ma"), None);
        assert_eq!(finder.want("mai"), None);
        finder.found("m".into(), found(&["Main.rs", "mod.rs"]));
        // Enter must not take one that no longer fits.
        assert_eq!(finder.files("mai"), Some(vec!["Main.rs".into()]));
        assert_eq!(finder.files("mx"), None, "there may be others");
        assert_eq!(finder.files("x"), None);
        assert_eq!(finder.files("od"), None, "not more of the same name");
        assert_eq!(finder.want("mai"), Some("mai".into()));
        finder.found("mai".into(), found(&[]));
        assert_eq!(finder.files("mai"), Some(vec![]));
        assert_eq!(finder.want("mai"), None);
        finder.forget();
        assert_eq!(finder.want("mai"), Some("mai".into()));
    }
}
