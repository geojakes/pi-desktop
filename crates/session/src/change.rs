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
    pub(crate) hunks: String,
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
                for (old, new) in edits(args)? {
                    let (old, new) = (&*old, &*new);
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

    /// What the call has changed, from its result. A call can have worked
    /// though the arguments did not tell what it `planned`.
    pub(crate) fn done(planned: Option<Self>, tool: &str, result: &Value) -> Option<Self> {
        let details = &result["details"];
        if let Some(patch) = details["patch"].as_str() {
            let path = planned.map(|p| p.path).or_else(|| named(patch))?;
            return matches!(tool, "write" | "edit").then(|| Self {
                path,
                kind: ChangeKind::Edited,
                hunks: without_names(patch).to_owned(),
            });
        }
        let kind = match tool {
            "write" if details["created"] == true => ChangeKind::Created,
            "write" => ChangeKind::Replaced,
            // An `edit` of another extension.
            _ => return None,
        };
        Some(Self { kind, ..planned? })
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
        let name = writable(name);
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
        ends(&patch)
    }
}

/// The patch without the `\r` of Windows' ends of lines, which would be drawn.
pub(crate) fn ends(patch: &str) -> String {
    patch.replace("\r\n", "\n")
}

/// A name that can be in a patch as it is.
pub(crate) fn writable(name: &str) -> String {
    let special = |c: char| c.is_control() || matches!(c, '"' | '\\');
    name.replace(special, "_")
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

/// The old and new texts of an `edit`, in each of the shapes that Pi accepts:
/// a list, a list written as text, a single one, and one beside the path.
fn edits(args: &Value) -> Option<Vec<(String, String)>> {
    let read = |edit: &Value| {
        let text = |key: &str| edit[key].as_str().map(str::to_owned);
        Some((text("oldText")?, text("newText")?))
    };
    let written = args["edits"].as_str();
    let written = written.and_then(|text| serde_json::from_str::<Value>(text).ok());
    let mut edits = match written.as_ref().unwrap_or(&args["edits"]) {
        Value::Array(list) => list.iter().map(read).collect::<Option<Vec<_>>>()?,
        one => read(one).into_iter().collect(),
    };
    edits.extend(read(args));
    (!edits.is_empty()).then_some(edits)
}

/// The path at the head of a patch from Pi.
fn named(patch: &str) -> Option<String> {
    let name = patch.lines().find_map(|l| l.strip_prefix("+++ "))?;
    Some(name.to_owned())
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
    fn the_ends_of_lines_of_windows_are_not_drawn() {
        let args = json!({"path": "a", "content": "one\r\ntwo\r\n"});
        let plan = FileChange::planned("write", &args).unwrap();
        assert!(plan.patch(None).ends_with("+one\n+two\n"));
        assert!(ends("@@ -0,0 +1 @@\n+one\r\n").ends_with("+one\n"));
    }

    #[test]
    fn a_result_says_what_became_of_the_plan() {
        let args = json!({"path": "a", "content": "one\n\ntwo"});
        let plan = || FileChange::planned("write", &args).unwrap();
        let body = "@@ -0,0 +1,3 @@\n+one\n+\n+two\n";
        let done = |tool, result: &Value| FileChange::done(Some(plan()), tool, result);
        let created = done("write", &json!({"details": {"created": true}}));
        let patch = format!("--- /dev/null\n+++ b/a\n{body}");
        assert_eq!(created.unwrap().patch(None), patch);
        let unknown = done("write", &json!({"content": []})).unwrap();
        assert_eq!(unknown.kind, ChangeKind::Replaced);
        let details =
            json!({"details": {"patch": "--- a\n+++ a\n@@ -1,1 +1,1 @@\n---- x\n+@@ y\n"}});
        let edited = done("write", &details).unwrap();
        assert_eq!(edited.hunks, "@@ -1,1 +1,1 @@\n---- x\n+@@ y\n");
        assert_eq!(edited.len(), 2);
        let same = json!({"details": {"patch": "--- a\n+++ a\n"}});
        assert!(done("write", &same).unwrap().is_empty());
        assert_eq!(done("edit", &json!({})), None);
    }

    #[test]
    fn an_edit_can_come_in_every_shape_that_pi_accepts() {
        let one = json!({"oldText": "a", "newText": "b"});
        let list = json!([one]);
        for args in [
            json!({"path": "f", "edits": list}),
            json!({"path": "f", "edits": list.to_string()}),
            json!({"path": "f", "edits": one}),
            json!({"path": "f", "edits": one.to_string()}),
            json!({"path": "f", "oldText": "a", "newText": "b"}),
            json!({"path": "f", "edits": [], "oldText": "a", "newText": "b"}),
        ] {
            let plan = FileChange::planned("edit", &args).unwrap();
            assert_eq!(plan.hunks, "@@ -1,1 +1,1 @@\n-a\n+b\n", "{args}");
        }
        assert_eq!(FileChange::planned("edit", &json!({"path": "f"})), None);
        // Whatever the arguments were, the result tells.
        let details = json!({"details": {"patch": "--- a b\n+++ a b\n@@ -1,1 +1,1 @@\n-a\n+b\n"}});
        let done = FileChange::done(None, "edit", &details).unwrap();
        assert_eq!((&*done.path, done.len()), ("a b", 2));
        assert_eq!(FileChange::done(None, "bash", &details), None);
        assert_eq!(FileChange::done(None, "write", &json!({})), None);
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
