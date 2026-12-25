//! What a tool call changes in a file.
//!
//! Pi's `edit` puts a unified patch in the `details` of its result, and
//! pi-host's guard extension adds one to the result of `write`. Until there is
//! a result, for example while an extension asks the user to allow the call,
//! the arguments tell what Pi means to do.

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    /// Pi means to do this. The line numbers are not those of the file.
    Planned,
    /// Pi means to write this, over what may be there.
    ToWrite,
    Edited,
    Created,
    /// All that is in the file now. What was there before is not known.
    Replaced,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    /// As Pi named it.
    pub path: String,
    pub kind: ChangeKind,
    /// The parts of a unified patch, without the names of the file above them.
    hunks: String,
}

impl FileChange {
    /// What a call with these arguments would change.
    pub(crate) fn planned(tool: &str, args: &Value) -> Option<Self> {
        let mut kind = ChangeKind::Planned;
        let hunks = match tool {
            "write" => {
                kind = ChangeKind::ToWrite;
                hunk(1, "", args["content"].as_str()?)
            }
            "edit" => {
                let mut hunks = String::new();
                let mut line = 1;
                for edit in args["edits"].as_array()? {
                    let (old, new) = (edit["oldText"].as_str()?, edit["newText"].as_str()?);
                    hunks += &hunk(line, old, new);
                    // One line further, so that they stay apart.
                    line += 1 + old.lines().count().max(new.lines().count());
                }
                hunks
            }
            _ => return None,
        };
        Some(Self {
            path: args["path"].as_str()?.into(),
            kind,
            hunks,
        })
    }

    /// What the call has changed, from its result.
    pub(crate) fn done(self, tool: &str, result: &Value) -> Option<Self> {
        let details = &result["details"];
        let patch = details["patch"].as_str();
        let (kind, hunks) = match tool {
            _ if patch.is_some() => (ChangeKind::Edited, without_names(patch?).to_owned()),
            "write" if details["created"] == true => (ChangeKind::Created, self.hunks),
            "write" => (ChangeKind::Replaced, self.hunks),
            // An `edit` of another extension.
            _ => return None,
        };
        let path = self.path;
        Some(Self { path, kind, hunks })
    }

    /// It holds all of the file, and not what is new in it.
    pub fn is_whole_file(&self) -> bool {
        matches!(self.kind, ChangeKind::ToWrite | ChangeKind::Replaced)
    }

    /// How many lines the change shows.
    pub fn len(&self) -> usize {
        let shown = |l: &&str| !l.starts_with("@@ ") && !l.starts_with('\\');
        self.hunks.split_terminator('\n').filter(shown).count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn added(&self) -> usize {
        self.hunks
            .split('\n')
            .filter(|l| l.starts_with('+'))
            .count()
    }

    pub fn removed(&self) -> usize {
        self.hunks
            .split('\n')
            .filter(|l| l.starts_with('-'))
            .count()
    }

    /// A unified patch with the first `lines` lines, or with all.
    pub fn patch(&self, lines: Option<usize>) -> String {
        let name = self.path.rsplit(['/', '\\']).next().unwrap_or_default();
        let name: String = name
            .chars()
            .map(|c| if c.is_control() || c == '"' { '_' } else { c })
            .collect();
        let mut patch = match self.kind {
            ChangeKind::Created => format!("--- /dev/null\n+++ b/{name}\n"),
            _ => format!("--- a/{name}\n+++ b/{name}\n"),
        };
        let mut left = lines.unwrap_or(usize::MAX);
        for line in self.hunks.split_inclusive('\n') {
            if line.starts_with("@@ ") || line.starts_with('\\') {
                // No heading without a line below it.
                if left == 0 {
                    break;
                }
            } else {
                let Some(fewer) = left.checked_sub(1) else {
                    break;
                };
                left = fewer;
            }
            patch += line;
        }
        patch
    }
}

/// The patch of `old` to `new`, all lines changed, at `line`.
fn hunk(line: usize, old: &str, new: &str) -> String {
    let (gone, come) = (old.lines().count(), new.lines().count());
    if gone + come == 0 {
        return String::new();
    }
    let at = |count: usize| if count == 0 { line - 1 } else { line };
    let mut hunk = format!("@@ -{},{gone} +{},{come} @@\n", at(gone), at(come));
    for (sign, text) in [('-', old), ('+', new)] {
        for line in text.split_terminator('\n') {
            hunk.push(sign);
            hunk += line;
            hunk.push('\n');
        }
    }
    hunk
}

/// From the first part on.
fn without_names(patch: &str) -> &str {
    match patch.find("\n@@ ") {
        _ if patch.starts_with("@@ ") => patch,
        Some(end) => &patch[end + 1..],
        None => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_plan_is_a_patch() {
        let args = json!({"path": "src/a\nb.rs", "edits": [
            {"oldText": "one\ntwo", "newText": "1"}, {"oldText": "x\n", "newText": ""}]});
        let plan = FileChange::planned("edit", &args).unwrap();
        let expected = "--- a/a_b.rs\n+++ b/a_b.rs\n@@ -1,2 +1,1 @@\n-one\n-two\n+1\n\
                        @@ -4,1 +3,0 @@\n-x\n";
        assert_eq!(plan.patch(None), expected);
        assert_eq!(plan.len(), 4);
        assert_eq!(FileChange::planned("bash", &json!({"command": "ls"})), None);
        assert_eq!(FileChange::planned("edit", &json!({"path": "a"})), None);
    }

    #[test]
    fn a_result_says_what_became_of_the_plan() {
        let args = json!({"path": "a", "content": "one\n\ntwo"});
        let plan = || FileChange::planned("write", &args).unwrap();
        let body = "@@ -0,0 +1,3 @@\n+one\n+\n+two\n";
        let created = plan().done("write", &json!({"details": {"created": true}}));
        let patch = format!("--- /dev/null\n+++ b/a\n{body}");
        assert_eq!(created.unwrap().patch(None), patch);
        let unknown = plan().done("write", &json!({"content": []})).unwrap();
        assert_eq!(unknown.kind, ChangeKind::Replaced);
        let details =
            json!({"details": {"patch": "--- a\n+++ a\n@@ -1,1 +1,1 @@\n---- x\n+@@ y\n"}});
        let edited = plan().done("write", &details).unwrap();
        assert_eq!(edited.hunks, "@@ -1,1 +1,1 @@\n---- x\n+@@ y\n");
        assert_eq!(edited.len(), 2);
        let same = json!({"details": {"patch": "--- a\n+++ a\n"}});
        assert!(plan().done("write", &same).unwrap().is_empty());
        assert_eq!(plan().done("edit", &json!({})), None);
    }

    #[test]
    fn a_long_change_can_be_cut() {
        let args = json!({"path": "a", "edits": [
            {"oldText": "1", "newText": "2"}, {"oldText": "3", "newText": "4"}]});
        let plan = FileChange::planned("edit", &args).unwrap();
        let cut = |n| {
            plan.patch(Some(n))
                .lines()
                .skip(2)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        assert_eq!(cut(2), ["@@ -1,1 +1,1 @@", "-1", "+2"]);
        assert_eq!(cut(3).len(), 5);
        assert_eq!(cut(9).len(), 6);
    }
}
