//! What a window shows of the files that changed in a session's folder: what
//! the host found by asking Git, and what the session's own steps tell.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf, is_separator};

use pi_session_protocol::{
    ChangedFile, ChangedFileStatus as Status, ChangesSince as Since, NotShown, SessionChanges,
};

use crate::change::{ChangeKind, FileChange, ends, writable};
use crate::transcript::{Transcript, TranscriptItem};

/// The changed files of one session, and whether they are being looked at.
#[derive(Debug, Default)]
pub struct Changes {
    pub review: Option<Review>,
    /// Why there is no new one.
    pub problem: Option<String>,
    is_asking: bool,
    /// Something happened after the host was asked.
    is_old: bool,
}

impl Changes {
    /// Whether to ask the host now. If it is being asked, it is asked again
    /// after that.
    pub fn look(&mut self) -> bool {
        self.is_old = self.is_asking;
        !std::mem::replace(&mut self.is_asking, true)
    }

    /// Takes what the host said. True if it has to be asked once more.
    pub fn told(&mut self, told: Result<Review, String>) -> bool {
        self.is_asking = false;
        match told {
            Ok(review) => {
                self.review = Some(review);
                self.problem = None;
            }
            Err(why) => self.problem = Some(why),
        }
        std::mem::take(&mut self.is_old)
    }

    pub fn is_looking(&self) -> bool {
        self.is_asking
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Review {
    pub title: &'static str,
    /// What to know about the list.
    pub notes: Vec<&'static str>,
    pub files: Vec<ReviewedFile>,
    /// How many files there are. One can be there more than once.
    pub count: usize,
    pub partial: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewedFile {
    /// Only this one has it. It ends with the name of the file.
    pub key: String,
    /// As the user would call it.
    pub path: String,
    pub full: PathBuf,
    /// How it changed, if not in its lines.
    pub what: String,
    /// The session changed it with a step of its own.
    pub by_session: bool,
    pub is_there: bool,
    /// It can be opened in an editor.
    pub is_text: bool,
    /// Why no lines are shown.
    pub note: &'static str,
    /// For one file, that the key names.
    pub patch: String,
}

/// A file that a step of the session has changed.
struct Step<'a> {
    full: PathBuf,
    change: &'a FileChange,
}

/// Puts together what the host told and what the steps of the session did in
/// `folder`.
pub fn review(
    told: &SessionChanges,
    steps: &[FileChange],
    folder: &Path,
    home: Option<&Path>,
) -> Review {
    let steps: Vec<Step> = steps
        .iter()
        .filter(|change| !change.is_empty() || change.kind == ChangeKind::Created)
        .map(|change| Step {
            full: place(&change.path, folder, home),
            change,
        })
        .collect();
    let mine: HashSet<&Path> = steps.iter().map(|s| s.full.as_path()).collect();
    let mut keys = HashSet::new();
    let has_git = !matches!(told.since, Since::NoGit | Since::GitMissing);

    let mut files: Vec<ReviewedFile> = Vec::new();
    for file in &told.files {
        // With the separators of the system: Git always has `/`.
        let full: PathBuf = folder.join(&file.path).components().collect();
        let by_session = mine.contains(full.as_path());
        files.push(compared(file, full, by_session, &mut keys));
    }
    // Git cannot tell about them.
    let rest = steps
        .iter()
        .filter(|s| !has_git || !s.full.starts_with(folder));
    let mut rest: Vec<&Step> = rest.collect();
    // The changes of one file are one after the other.
    rest.sort_by(|a, b| a.full.cmp(&b.full));
    let mut many = 0;
    for (i, step) in rest.iter().enumerate() {
        let of_same = |s: &&&Step| s.full == step.full;
        let nth = i - rest.iter().position(|s| s.full == step.full).unwrap_or(i) + 1;
        let all = rest.iter().filter(of_same).count();
        many += usize::from(nth == 1);
        files.push(done(step, folder, (nth, all), &mut keys));
    }

    let mut notes = Vec::new();
    match told.since {
        Since::StartUnknown => {
            notes.push("Pi Desktop did not note which commit this session started from.")
        }
        Since::StartGone => notes.push(
            "The commit that this session started from is not part of the current branch any more.",
        ),
        Since::NoGit => notes
            .push("Files changed by commands can't be shown, because this folder doesn't use Git."),
        Since::GitMissing => {
            notes.push("Files changed by commands can't be shown, because Git is not installed.")
        }
        Since::Start => {}
    }
    if has_git {
        notes.push("Your own changes and those of other sessions are here too.");
    }
    match told.had_changes {
        Some(true) => {
            notes.push("Some changes that were not committed are from before the session.")
        }
        None if told.since == Since::Start => notes.push(
            "Some changes can be from before the session: looking for them took too long when it started.",
        ),
        _ => {}
    }
    if told.partial {
        notes.push("There are more changed files than are listed here.");
    }
    if has_git && many > 0 {
        notes.push("Files outside the folder are at the end, as this session changed them.");
    }
    Review {
        title: match told.since {
            Since::Start => "Changes in this folder since the session started",
            Since::StartUnknown | Since::StartGone => {
                "Changes in this folder since the last commit"
            }
            Since::NoGit | Since::GitMissing => "Files that this session changed",
        },
        notes,
        count: told.files.len() + many,
        files,
        partial: told.partial,
    }
}

impl Transcript {
    /// What the steps changed in files, from this item on.
    pub fn changes(&self, from: usize) -> Vec<FileChange> {
        let done = |change: &&FileChange| {
            !matches!(change.kind, ChangeKind::Planned | ChangeKind::ToWrite)
        };
        let change = |item: &'_ TranscriptItem| match item {
            TranscriptItem::Tool { change, .. } => change.as_ref().filter(done).cloned(),
            _ => None,
        };
        self.items.iter().skip(from).filter_map(change).collect()
    }
}

fn compared(
    file: &ChangedFile,
    full: PathBuf,
    by_session: bool,
    keys: &mut HashSet<String>,
) -> ReviewedFile {
    let is_there = file.status != Status::Deleted;
    let note = match file.not_shown {
        Some(NotShown::Binary) => "This file is not text, or very large.",
        Some(NotShown::Large) => "This is too large to show.",
        Some(NotShown::Kind) if file.path.ends_with('/') => "This is another Git repository.",
        Some(NotShown::Kind) => "This is now another kind of file, or cannot be read.",
        Some(NotShown::Limit) => "There are too many changes to show this one too.",
        Some(NotShown::Filter) => {
            "Git changes this file with a filter, such as Git LFS, so its lines can't be compared."
        }
        Some(NotShown::Unknown) => "Git does not say what changed in this file.",
        None if file.status == Status::Renamed => "Only the name changed.",
        None if file.status == Status::Modified => "Only the permissions changed.",
        None => "The file is empty.",
    };
    let what = match (&file.old_path, file.status) {
        (Some(old), _) => format!("was {old}"),
        (_, Status::Added) => "new".into(),
        (_, Status::Deleted) => "deleted".into(),
        _ => String::new(),
    };
    let key = key(&file.path, keys);
    let hunks = file.hunks.as_deref().unwrap_or_default();
    ReviewedFile {
        patch: patch(&key, hunks, file.status),
        key,
        path: file.path.clone(),
        full,
        what,
        by_session,
        is_there,
        is_text: is_there
            && matches!(
                file.not_shown,
                None | Some(NotShown::Limit | NotShown::Unknown)
            ),
        note,
    }
}

fn done(
    step: &Step,
    folder: &Path,
    (nth, all): (usize, usize),
    keys: &mut HashSet<String>,
) -> ReviewedFile {
    let path = step.full.strip_prefix(folder).unwrap_or(&step.full);
    // As Git writes it.
    let path = path.display().to_string();
    let path = if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path
    };
    let mut what = match step.change.kind {
        ChangeKind::Created => "new".into(),
        // What was there before is not known.
        ChangeKind::Replaced => "written".into(),
        _ => String::new(),
    };
    if all > 1 {
        let comma = if what.is_empty() { "" } else { ", " };
        what += &format!("{comma}change {nth} of {all}");
    }
    let status = match step.change.kind {
        ChangeKind::Created => Status::Added,
        _ => Status::Modified,
    };
    let key = key(path.trim_start_matches('/'), keys);
    ReviewedFile {
        patch: patch(&key, &step.change.hunks, status),
        key,
        path,
        full: step.full.clone(),
        what,
        by_session: true,
        is_there: true,
        is_text: true,
        note: "The file is empty.",
    }
}

/// Two files can look the same when what a patch cannot have is replaced.
fn key(path: &str, taken: &mut HashSet<String>) -> String {
    let name = writable(path.trim_end_matches('/'));
    let mut key = name.clone();
    let mut n = 2;
    while !taken.insert(key.clone()) {
        key = format!("{n}/{name}");
        n += 1;
    }
    key
}

fn patch(key: &str, hunks: &str, status: Status) -> String {
    if hunks.is_empty() {
        // The reader of patches wants one. The note is shown in its place.
        return format!("diff --git a/{key} b/{key}\nBinary files a/{key} and b/{key} differ\n");
    }
    let (old, new) = match status {
        Status::Added => ("/dev/null".into(), format!("b/{key}")),
        Status::Deleted => (format!("a/{key}"), "/dev/null".into()),
        _ => (format!("a/{key}"), format!("b/{key}")),
    };
    format!("--- {old}\n+++ {new}\n{}", ends(hunks))
}

/// Where the file is that a tool call names, as Pi reads it.
fn place(path: &str, folder: &Path, home: Option<&Path>) -> PathBuf {
    let path = path.strip_prefix('@').unwrap_or(path);
    let path = path.strip_prefix("file://").unwrap_or(path);
    let path = match (path.strip_prefix('~'), home) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with(is_separator) => {
            home.join(rest.trim_start_matches(is_separator))
        }
        _ => folder.join(path),
    };
    let mut clean = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                clean.pop();
            }
            part => clean.push(part),
        }
    }
    if clean.starts_with(folder) {
        return clean;
    }
    // The same folder can have two names, as /tmp has on a Mac.
    let real = clean
        .parent()
        .and_then(|p| pi_platform::files::canonical(p).ok());
    match (real, clean.file_name()) {
        (Some(real), Some(name)) if real.starts_with(folder) => real.join(name),
        _ => clean,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn told(value: serde_json::Value) -> SessionChanges {
        serde_json::from_value(value).unwrap()
    }

    fn step(tool: &str, path: &str, details: serde_json::Value) -> FileChange {
        let args = json!({"path": path, "content": "x\n", "oldText": "1", "newText": "2"});
        let plan = FileChange::planned(tool, &args).unwrap();
        FileChange::done(Some(plan), tool, &json!({"details": details})).unwrap()
    }

    fn edit(path: &str) -> FileChange {
        let patch = "--- a\n+++ a\n@@ -1 +1 @@\n-1\n+2\n";
        step("edit", path, json!({"patch": patch}))
    }

    fn lines(review: &Review) -> Vec<String> {
        let line = |f: &ReviewedFile| {
            let by = if f.by_session { "*" } else { "" };
            format!("{by}{} [{}] {}", f.path, f.key, f.what)
        };
        review.files.iter().map(line).collect()
    }

    const FOLDER: &str = "/work/app";

    fn look(told: &SessionChanges, steps: &[FileChange]) -> Review {
        review(told, steps, Path::new(FOLDER), Some(Path::new("/home/me")))
    }

    #[test]
    fn git_tells_the_changes_and_the_steps_whose_they_are() {
        let hunk = "@@ -1 +1 @@\n-1\n+2\n";
        let told = told(json!({"since": "start", "hadChanges": true, "files": [
            {"path": "a.rs", "status": "modified", "hunks": hunk},
            {"path": "b\n.rs", "status": "added", "hunks": "@@ -0,0 +1 @@\n+2\n"},
            {"path": "b\t.rs", "status": "deleted", "hunks": "@@ -1 +0,0 @@\n-1\n"},
            {"path": "c", "status": "renamed", "oldPath": "d"},
            {"path": "e", "status": "modified", "notShown": "binary"},
        ]}));
        let steps = [
            edit("a.rs"),
            edit("./sub/../a.rs"),
            edit("@c"),
            edit("/work/app/unchanged since"),
            edit("~/notes"),
            edit("../other/x.rs"),
        ];
        let review = look(&told, &steps);
        let expected = [
            "*a.rs [a.rs] ",
            "b\n.rs [b_.rs] new",
            "b\t.rs [2/b_.rs] deleted",
            "*c [c] was d",
            "e [e] ",
            "*/home/me/notes [home/me/notes] ",
            "*/work/other/x.rs [work/other/x.rs] ",
        ];
        assert_eq!(lines(&review), expected);
        assert_eq!((review.count, review.notes.len()), (7, 3));
        let patches: Vec<_> = review.files.iter().map(|f| f.patch.as_str()).collect();
        assert_eq!(patches[0], format!("--- a/a.rs\n+++ b/a.rs\n{hunk}"));
        assert!(patches[1].starts_with("--- /dev/null\n+++ b/b_.rs\n@@"));
        assert!(patches[2].starts_with("--- a/2/b_.rs\n+++ /dev/null\n@@"));
        assert!(patches[3].ends_with("Binary files a/c and b/c differ\n"));
        let can: Vec<_> = review
            .files
            .iter()
            .map(|f| (f.is_there, f.is_text))
            .collect();
        let (yes, no) = ((true, true), (true, false));
        assert_eq!(can, [yes, yes, (false, false), yes, no, yes, yes]);
    }

    #[cfg(windows)]
    #[test]
    fn a_file_is_where_windows_says() {
        let told =
            told(json!({"since": "start", "files": [{"path": "a/b.rs", "status": "added"}]}));
        let review = super::review(&told, &[], Path::new(r"C:\x"), None);
        assert_eq!(review.files[0].full.to_str(), Some(r"C:\x\a\b.rs"));
    }

    #[test]
    fn it_says_whether_changes_are_from_before_the_session() {
        let notes = |value| look(&told(value), &[]).notes.len();
        let start = |had: bool| json!({"since": "start", "hadChanges": had, "files": []});
        assert_eq!((notes(start(false)), notes(start(true))), (1, 2));
        let unknown = look(&told(json!({"since": "start", "files": []})), &[]);
        assert!(unknown.notes[1].starts_with("Some changes can be from before"));
        // This one has a note of its own, about the start itself.
        assert_eq!(notes(json!({"since": "startGone", "files": []})), 2);
    }

    #[test]
    fn without_git_the_steps_are_the_list() {
        let told = told(json!({"since": "noGit", "files": []}));
        let steps = [
            step("write", "new", json!({"created": true})),
            edit("b"),
            edit("/work/app/new"),
            step("write", "b", json!({})),
            // Nothing in it changed.
            step("write", "c", json!({"patch": "--- c\n+++ c\n"})),
        ];
        let review = look(&told, &steps);
        let expected = [
            "*b [b] change 1 of 2",
            "*b [2/b] written, change 2 of 2",
            "*new [new] new, change 1 of 2",
            "*new [2/new] change 2 of 2",
        ];
        assert_eq!(lines(&review), expected);
        assert_eq!(review.count, 2);
        assert_eq!(review.title, "Files that this session changed");
        let why = "Files changed by commands can't be shown, because this folder doesn't use Git.";
        assert_eq!(review.notes, [why]);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_with_two_names_is_one_folder() {
        let dir = std::env::temp_dir().join(format!("pi-changes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("real")).unwrap();
        std::os::unix::fs::symlink("real", dir.join("name")).unwrap();
        let real = dir.join("real").canonicalize().unwrap();
        let path = dir.join("name/file");
        assert_eq!(
            place(path.to_str().unwrap(), &real, None),
            real.join("file")
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn what_happens_while_the_host_is_asked_is_asked_again() {
        let mut changes = Changes::default();
        let empty = || Ok(look(&told(json!({"since": "start", "files": []})), &[]));
        assert!(changes.look());
        assert!(!changes.told(empty()));
        assert!(changes.look());
        assert!(!changes.look() && !changes.look());
        assert!(changes.told(empty()));
        assert!(changes.look());
        assert!(!changes.told(Err("no".into())));
        // What was found before stays.
        assert!(changes.review.is_some() && changes.problem.is_some());
        assert!(changes.look());
        assert!(!changes.told(empty()) && changes.problem.is_none());
    }
}
