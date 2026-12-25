//! Compares a folder with an earlier commit, by asking the user's Git.
//!
//! The folder can be from anywhere, and its repository's settings can name
//! programs for Git to run. None of them is run here, and nothing in the
//! repository changes, not even its index.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::Read;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use pi_session_protocol::{ChangedFile, ChangedFileStatus as Status, NotShown};

use crate::launch::{Env, is_executable};
use crate::process;

/// For one question to Git.
const PATIENCE: Duration = Duration::from_secs(20);
/// Git does not look into larger files, and calls them binary.
const LARGE_FILE: u64 = 1024 * 1024;

/// How much one comparison tells.
#[derive(Clone, Copy)]
struct Limits {
    files: usize,
    /// Of the diffs of all files.
    all: usize,
    /// Of the diff of one file.
    one: usize,
}

const LIMITS: Limits = Limits {
    files: 5_000,
    all: 8 * 1024 * 1024,
    one: 512 * 1024,
};

/// Room for the names of the files that changed.
const NAMES: usize = 4 * 1024 * 1024;

/// Settings that would change what Git prints here, or have it run or write
/// something.
const SETTINGS: [(&str, &str); 9] = [
    ("core.fsmonitor", "false"),
    ("core.hooksPath", "/dev/null"),
    ("core.bigFileThreshold", "1m"),
    ("core.quotePath", "false"),
    // Else `git diff` writes the index, also without optional locks.
    ("diff.autoRefreshIndex", "false"),
    ("diff.noprefix", "false"),
    ("diff.mnemonicPrefix", "false"),
    ("diff.suppressBlankEmpty", "false"),
    ("diff.interHunkContext", "0"),
];

/// Why there is nothing to compare with.
#[derive(Debug, PartialEq, Eq)]
pub enum NoGit {
    /// The folder is not in a repository.
    Unused,
    /// It is, but there is no Git to ask.
    Missing,
}

pub struct Git {
    program: PathBuf,
    folder: PathBuf,
    env: Env,
}

#[derive(Debug)]
pub struct Compared {
    pub files: Vec<ChangedFile>,
    /// There are more files.
    pub partial: bool,
}

impl Git {
    /// `env` says where Git is.
    pub fn of(folder: &Path, env: &Env) -> Result<Self, NoGit> {
        if !folder.ancestors().any(|f| f.join(".git").exists()) {
            return Err(NoGit::Unused);
        }
        let mut env = env.clone();
        // They can name another repository, or programs.
        env.retain(|name, _| !name.starts_with("GIT_"));
        let program = find(&env).ok_or(NoGit::Missing)?;
        for (name, value) in [
            ("GIT_OPTIONAL_LOCKS", "0"),
            ("GIT_TERMINAL_PROMPT", "0"),
            // Files that a partial clone lacks are not fetched.
            ("GIT_NO_LAZY_FETCH", "1"),
            ("GIT_ALLOW_PROTOCOL", "none"),
            ("LC_ALL", "C"),
        ] {
            env.insert(name.into(), value.into());
        }
        Ok(Self {
            program,
            folder: folder.to_owned(),
            env,
        })
    }

    fn command(&self, settings: &[(String, String)], args: &[&str]) -> Command {
        let mut cmd = Command::new(&self.program);
        cmd.current_dir(&self.folder).env_clear().envs(&self.env);
        let own = SETTINGS.map(|(name, value)| (name.to_owned(), value.to_owned()));
        // Not with `-c`, where a name cannot have a `=` in it.
        let all = own.iter().chain(settings);
        cmd.env("GIT_CONFIG_COUNT", all.clone().count().to_string());
        for (i, (name, value)) in all.enumerate() {
            cmd.env(format!("GIT_CONFIG_KEY_{i}"), name);
            cmd.env(format!("GIT_CONFIG_VALUE_{i}"), value);
        }
        cmd.arg("--no-pager").args(args);
        cmd
    }

    /// The exit code and the output.
    fn ask(&self, args: &[&str]) -> Result<(Option<i32>, String), String> {
        let done = process::run(&mut self.command(&[], args), PATIENCE)?;
        Ok((done.code, done.stdout))
    }

    /// The commit that is checked out. Before the first one, the empty tree.
    pub fn head(&self) -> Result<String, String> {
        let head = ["rev-parse", "--verify", "--quiet", "HEAD^{commit}"];
        match self.ask(&head)? {
            (Some(0), commit) => Ok(commit),
            (Some(1), _) => self.empty_tree(),
            _ => Err(refused()),
        }
    }

    fn empty_tree(&self) -> Result<String, String> {
        match self.ask(&["hash-object", "-t", "tree", "/dev/null"])? {
            (Some(0), tree) => Ok(tree),
            _ => Err(refused()),
        }
    }

    /// Whether the current branch goes on from this result of [`Git::head`].
    pub fn is_behind_head(&self, start: &str) -> bool {
        let mut cmd = self.command(&[], &["merge-base", "--is-ancestor", start, "HEAD"]);
        // That a commit is not there is an answer too.
        let done = process::run(cmd.stderr(Stdio::null()), PATIENCE);
        done.is_ok_and(|done| done.code == Some(0))
            || self.empty_tree().is_ok_and(|tree| tree == start)
    }

    /// Settings that keep the repository's own filters from running. Those
    /// from the user's settings, such as Git LFS, do run.
    fn without_filters(&self) -> Result<Vec<(String, String)>, String> {
        let list = [
            "config",
            "--show-scope",
            "--name-only",
            "-z",
            "--get-regexp",
            r"^filter\.",
        ];
        let mut cmd = self.command(&[], &list);
        let (code, out) = process::read_from(&mut cmd, PATIENCE, NAMES as u64)?;
        if !matches!(code, Some(0 | 1)) {
            return Err(refused());
        }
        let mut drivers = HashSet::new();
        let mut words = out.split(|b| *b == 0);
        while let (Some(scope), Some(name)) = (words.next(), words.next()) {
            if matches!(scope, b"local" | b"worktree") {
                let name = String::from_utf8(name.to_vec()).map_err(|_| refused())?;
                let driver = name.rsplit_once('.').map(|(driver, _)| driver.to_owned());
                drivers.extend(driver);
            }
        }
        let off = |driver: String| {
            [("clean", ""), ("process", ""), ("required", "false")]
                .map(|(name, value)| (format!("{driver}.{name}"), value.to_owned()))
        };
        Ok(drivers.into_iter().flat_map(off).collect())
    }

    /// How the files are different from those of a commit or tree.
    pub fn compare(&self, commit: &str) -> Result<Compared, String> {
        self.compare_with(commit, LIMITS)
    }

    fn compare_with(&self, commit: &str, limits: Limits) -> Result<Compared, String> {
        let settings = self.without_filters()?;
        let read = |args: &[&str], most: usize| {
            let mut cmd = self.command(&settings, args);
            let (code, out) = process::read_from(&mut cmd, PATIENCE, most as u64)?;
            let cut = out.len() >= most;
            if code != Some(0) && !cut {
                return Err(refused());
            }
            Ok((out, cut))
        };
        let new = ["ls-files", "-z", "--others", "--exclude-standard"];
        let (new, new_cut) = read(&new, NAMES)?;
        let diff = [
            "diff",
            "--raw",
            "--patch",
            "-z",
            "--find-renames",
            "--unified=3",
            "--relative",
            "--submodule=short",
            "--ignore-submodules=dirty",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            commit,
            "--",
            ".",
        ];
        let (diff, diff_cut) = read(&diff, NAMES + limits.all)?;

        let (entries, mut partial) = entries(&diff, diff_cut);
        let mut left = limits.all;
        let told = entries.into_iter().map(|e| e.told(limits, &mut left));
        let mut files: Vec<ChangedFile> = told.collect();
        // The last one can be cut in two.
        let end = new.iter().rposition(|b| *b == 0).unwrap_or(0);
        partial |= new_cut;
        for path in new[..end].split(|b| *b == 0).filter(|p| !p.is_empty()) {
            if files.len() >= limits.files {
                partial = true;
                break;
            }
            files.extend(self.new_file(path, limits, &mut left));
        }
        partial |= files.len() > limits.files;
        files.truncate(limits.files);
        files.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(Compared { files, partial })
    }

    /// A file that Git does not know yet. `None` if it is gone again.
    fn new_file(&self, path: &[u8], limits: Limits, left: &mut usize) -> Option<ChangedFile> {
        let name = String::from_utf8_lossy(path).into_owned();
        let told = |hunks, not_shown| ChangedFile {
            path: name.clone(),
            old_path: None,
            status: Status::Added,
            hunks,
            not_shown,
        };
        if path.ends_with(b"/") {
            return Some(told(None, Some(NotShown::Kind)));
        }
        let path = self.folder.join(OsString::from_vec(path.to_vec()));
        let meta = path.symlink_metadata().ok()?;
        let text = if meta.is_symlink() {
            path.read_link().ok()?.into_os_string().into_vec()
        } else if meta.len() > LARGE_FILE {
            return Some(told(None, Some(NotShown::Large)));
        } else {
            let mut text = Vec::new();
            // It can have become something else, which must not be waited for.
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
                .open(&path);
            let read = file.and_then(|f| f.take(LARGE_FILE + 1).read_to_end(&mut text));
            if read.is_err() {
                // Not readable: that it is new is still true.
                return path.exists().then(|| told(None, Some(NotShown::Kind)));
            }
            text
        };
        if text.is_empty() {
            return Some(told(None, None));
        }
        // As Git finds it out.
        if text[..text.len().min(8000)].contains(&0) {
            return Some(told(None, Some(NotShown::Binary)));
        }
        let text = String::from_utf8_lossy(&text);
        let lines = text.split_terminator('\n').count();
        let mut hunk = format!("@@ -0,0 +1,{lines} @@\n");
        for line in text.split_terminator('\n') {
            hunk.push('+');
            hunk += line;
            hunk.push('\n');
        }
        if !text.ends_with('\n') {
            hunk += "\\ No newline at end of file\n";
        }
        let (hunks, not_shown) = fit(hunk, limits, left);
        Some(told(hunks, not_shown))
    }
}

/// The diff of one file, if there is room for it.
fn fit(hunks: String, limits: Limits, left: &mut usize) -> (Option<String>, Option<NotShown>) {
    if hunks.len() > limits.one {
        return (None, Some(NotShown::Large));
    }
    match left.checked_sub(hunks.len()) {
        Some(rest) => {
            *left = rest;
            (Some(hunks), None)
        }
        None => (None, Some(NotShown::Limit)),
    }
}

fn refused() -> String {
    "Git cannot read this folder. Run `git status` in it to see why.".into()
}

/// Git on the `PATH`.
fn find(env: &Env) -> Option<PathBuf> {
    let path = env.get("PATH")?;
    let mut all = std::env::split_paths(path).map(|dir| dir.join("git"));
    all.find(|git| is_executable(git) && !is_only_an_offer(git))
}

/// On a Mac without Apple's developer tools, this is not Git: it opens a
/// window that offers to install them.
fn is_only_an_offer(git: &Path) -> bool {
    if !cfg!(target_os = "macos") || git != Path::new("/usr/bin/git") {
        return false;
    }
    let mut cmd = Command::new("/usr/bin/xcode-select");
    let found = process::run(cmd.arg("--print-path"), PATIENCE);
    !found.is_ok_and(|done| done.code == Some(0))
}

/// One line of `git diff --raw`, with what `--patch` says about it.
struct Entry<'a> {
    status: u8,
    old: &'a [u8],
    new: &'a [u8],
    /// Whether its text may be missing only because the output was cut off.
    cut: bool,
    /// From its `diff --git` on. Two for a file that became another kind.
    parts: Vec<&'a [u8]>,
}

impl Entry<'_> {
    fn heading(&self) -> Vec<u8> {
        let quote = |side: &str, path: &[u8]| quoted(&[side.as_bytes(), path].concat());
        let names = [quote("a/", self.old), quote("b/", self.new)];
        [b"diff --git ", &names[0][..], b" ", &names[1]].concat()
    }

    fn told(self, limits: Limits, left: &mut usize) -> ChangedFile {
        let text = |path: &[u8]| String::from_utf8_lossy(path).into_owned();
        let status = match self.status {
            b'A' => Status::Added,
            b'D' => Status::Deleted,
            b'R' => Status::Renamed,
            _ => Status::Modified,
        };
        let (hunks, not_shown) = match &self.parts[..] {
            _ if self.status == b'T' => (None, Some(NotShown::Kind)),
            _ if self.cut => (None, Some(NotShown::Limit)),
            [part] => {
                let start = find_line(part, b"@@ ");
                let is_binary = || find_line(part, b"Binary files ").is_some();
                match start {
                    Some(at) => fit(text(&part[at..]), limits, left),
                    None if is_binary() => (None, Some(NotShown::Binary)),
                    None => (None, None),
                }
            }
            _ => (None, None),
        };
        ChangedFile {
            path: text(self.new),
            old_path: (status == Status::Renamed).then(|| text(self.old)),
            status,
            hunks,
            not_shown,
        }
    }
}

/// Where the first line that starts like this begins.
fn find_line(text: &[u8], start: &[u8]) -> Option<usize> {
    let mut at = 0;
    for line in text.split_inclusive(|b| *b == b'\n') {
        if line.starts_with(start) {
            return Some(at);
        }
        at += line.len();
    }
    None
}

/// Reads the output of `git diff --raw --patch -z`, which can be `cut` off.
/// Also tells whether there are files that it does not name.
fn entries(out: &[u8], cut: bool) -> (Vec<Entry<'_>>, bool) {
    let mut entries = Vec::new();
    let mut rest = out;
    let mut word = || {
        let end = rest.iter().position(|b| *b == 0)?;
        let word = &rest[..end];
        rest = &rest[end + 1..];
        Some(word)
    };
    let mut unnamed = cut;
    while let Some(line) = word() {
        // An empty word is between the names and the patch.
        if line.is_empty() {
            unnamed = false;
            break;
        }
        let status = line.rsplit(|b| *b == b' ').next();
        let status = status.and_then(|s| s.first()).copied().unwrap_or(b'M');
        let Some(old) = word() else { break };
        let new = if matches!(status, b'R' | b'C') {
            let Some(new) = word() else { break };
            new
        } else {
            old
        };
        entries.push(Entry {
            status,
            old,
            new,
            cut: false,
            parts: Vec::new(),
        });
    }

    // A line of a file never starts like this: it has a sign before it.
    let mut starts = Vec::new();
    let mut at = 0;
    for line in rest.split_inclusive(|b| *b == b'\n') {
        if line.starts_with(b"diff --git ") {
            starts.push(at);
        }
        at += line.len();
    }
    let ends = starts.iter().skip(1).copied().chain([rest.len()]);
    let mut parts: Vec<&[u8]> = starts.iter().zip(ends).map(|(s, e)| &rest[*s..e]).collect();
    if cut {
        // Where it was cut off is in this one.
        parts.pop();
    }
    // They come in the same order. A file that only looks changed has none.
    let mut of = 0;
    for part in parts {
        let heading = part.split(|b| *b == b'\n').next().unwrap_or_default();
        let found = entries[of..].iter().position(|e| e.heading() == heading);
        if let Some(found) = found {
            of += found;
            entries[of].parts.push(part);
        }
    }
    if cut {
        for entry in &mut entries[of..] {
            entry.cut = entry.parts.is_empty();
        }
    }
    entries.retain(|e| e.cut || !e.parts.is_empty());
    (entries, unnamed)
}

/// A name as Git writes it with `core.quotePath` off.
fn quoted(name: &[u8]) -> Vec<u8> {
    let special = |b: u8| b < 0x20 || b == 0x7f || b == b'"' || b == b'\\';
    if !name.iter().copied().any(special) {
        return name.to_vec();
    }
    let mut out = vec![b'"'];
    for b in name.iter().copied() {
        let short = match b {
            0x07 => b'a',
            0x08 => b'b',
            b'\t' => b't',
            b'\n' => b'n',
            0x0b => b'v',
            0x0c => b'f',
            b'\r' => b'r',
            b'"' | b'\\' => b,
            _ if special(b) => {
                out.extend(format!("\\{b:03o}").bytes());
                continue;
            }
            _ => {
                out.push(b);
                continue;
            }
        };
        out.extend([b'\\', short]);
    }
    out.push(b'"');
    out
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;

    struct Repo(PathBuf);

    impl Repo {
        fn new(name: &str) -> Self {
            let name = format!("pi-git-{name}-{}", std::process::id());
            let dir = std::env::temp_dir().join(name);
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            let repo = Self(dir.canonicalize().unwrap());
            repo.git(&["init", "-q", "-b", "main"]);
            repo.git(&["config", "user.name", "Test"]);
            repo.git(&["config", "user.email", "test@example.com"]);
            repo
        }

        fn git(&self, args: &[&str]) {
            let done = Command::new("git").args(args).current_dir(&self.0).output();
            let done = done.unwrap();
            assert!(done.status.success(), "git {args:?}: {done:?}");
        }

        fn put(&self, file: &str, text: impl AsRef<[u8]>) {
            let path = self.0.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn commit(&self) {
            self.git(&["add", "--all"]);
            self.git(&["commit", "-qm", "work"]);
        }

        fn ask(&self) -> Git {
            Git::of(&self.0, &crate::launch::own_env()).unwrap()
        }
    }

    impl Drop for Repo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// One line for each file: its status, path, old path, and either its
    /// lines or why they are not shown.
    fn told(compared: &Compared) -> Vec<String> {
        let line = |f: &ChangedFile| {
            let old = f.old_path.as_ref().map(|old| format!(" from {old}"));
            let lines = f.hunks.iter().flat_map(|h| h.lines());
            let lines: Vec<_> = lines.filter(|l| l.starts_with(['+', '-'])).collect();
            let why = f.not_shown.map(|why| format!(" ({why})"));
            let (old, why) = (old.unwrap_or_default(), why.unwrap_or_default());
            let line = format!("{} {}{old}{why} {}", f.status, f.path, lines.join(" "));
            line.trim_end().to_owned()
        };
        compared.files.iter().map(line).collect()
    }

    /// Everything in a folder, with what is in it and when it was written.
    fn state(folder: &Path, all: &mut Vec<(PathBuf, std::time::SystemTime, Vec<u8>)>) {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let meta = path.symlink_metadata().unwrap();
            if meta.is_dir() {
                state(&path, all);
            }
            let text = fs::read(&path).unwrap_or_default();
            all.push((path, meta.modified().unwrap(), text));
        }
        all.sort();
    }

    #[test]
    fn every_kind_of_change_is_told() {
        let repo = Repo::new("kinds");
        repo.put("edited", "1\n2\n");
        repo.put("binary", b"\0\x01");
        repo.put("gone", "x\n");
        repo.put("old name", "one\ntwo\nthree\nfour\n");
        repo.put("tool.sh", "echo\n");
        repo.put("becomes a link", "text\n");
        repo.put("staged", "s\n");
        repo.put("only touched", "t\n");
        repo.put("grows", "small\n");
        repo.put(".gitignore", "ignored\n");
        repo.commit();
        let git = repo.ask();
        let start = git.head().unwrap();
        assert!(git.compare(&start).unwrap().files.is_empty());

        // In a commit, in the index and only in the folder.
        repo.put("committed", "c\n");
        repo.commit();
        repo.put("staged", "s\nt\n");
        repo.git(&["add", "staged"]);
        repo.git(&["mv", "old name", "new \"näme\"\t"]);
        repo.put("edited", "1\n3");
        repo.put("binary", b"\0\x02");
        repo.put("only touched", "t\n");
        repo.put("grows", "long line\n".repeat(200_000));
        repo.put("ignored", "i\n");
        fs::remove_file(repo.0.join("gone")).unwrap();
        fs::remove_file(repo.0.join("becomes a link")).unwrap();
        symlink("edited", repo.0.join("becomes a link")).unwrap();
        let program = fs::Permissions::from_mode(0o755);
        fs::set_permissions(repo.0.join("tool.sh"), program).unwrap();
        repo.put("new/file", "n\nm");
        repo.put("new/empty", "");
        repo.put("new/binary", b"x\0");
        repo.put("new/large", vec![b'x'; LARGE_FILE as usize + 1]);
        symlink("/nowhere", repo.0.join("new/link")).unwrap();
        fs::create_dir(repo.0.join("another")).unwrap();
        repo.git(&["init", "-q", "another"]);

        let compared = git.compare(&start).unwrap();
        assert!(!compared.partial);
        let expected = [
            "added another/ (kind)",
            "modified becomes a link (kind)",
            "modified binary (binary)",
            "added committed +c",
            "modified edited -2 +3",
            "deleted gone -x",
            "modified grows (binary)",
            "added new/binary (binary)",
            "added new/empty",
            "added new/file +n +m",
            "added new/large (large)",
            "added new/link +/nowhere",
            "renamed new \"näme\"\t from old name",
            "modified staged +t",
            "modified tool.sh",
        ];
        let mut expected = expected.map(str::to_owned);
        expected.sort_by_key(|l| l.split_once(' ').unwrap().1.to_owned());
        let mut lines = told(&compared);
        lines.sort_by_key(|l| l.split_once(' ').unwrap().1.to_owned());
        assert_eq!(lines, expected);
        let hunks = |path: &str| {
            let file = compared.files.iter().find(|f| f.path == path);
            file.unwrap().hunks.clone().unwrap()
        };
        let end = "\\ No newline at end of file\n";
        assert_eq!(
            hunks("edited"),
            format!("@@ -1,2 +1,2 @@\n 1\n-2\n+3\n{end}")
        );
        assert_eq!(hunks("new/file"), format!("@@ -0,0 +1,2 @@\n+n\n+m\n{end}"));
    }

    #[test]
    fn nothing_is_run_and_nothing_is_written() {
        let repo = Repo::new("traps");
        repo.put("a.txt", "a\n");
        repo.put("b.txt", "b\n");
        repo.put(".gitattributes", "*.txt filter=trap diff=trap\n");
        repo.commit();
        let git = repo.ask();
        let start = git.head().unwrap();

        let ran = repo.0.with_extension("ran");
        let _ = fs::remove_file(&ran);
        let trap = format!("sh -c 'echo ran >> {}; cat'", ran.display());
        let hooks = repo.0.join(".git/hooks");
        fs::create_dir_all(&hooks).unwrap();
        for hook in ["post-index-change", "fsmonitor"] {
            let text = format!("#!/bin/sh\necho {hook} >> {}\n", ran.display());
            host_conformance::write_program(&hooks.join(hook), text);
        }
        // Before the settings are there: this writes the index.
        repo.put("staged.txt", "s\n");
        repo.git(&["add", "staged.txt"]);
        let _ = fs::remove_file(&ran);
        for name in [
            "filter.trap.clean",
            "filter.trap.smudge",
            "filter.a=b.c.clean",
            "diff.trap.textconv",
            "diff.trap.command",
            "diff.external",
            "core.pager",
            "core.sshCommand",
        ] {
            repo.git(&["config", name, &trap]);
        }
        repo.git(&["config", "filter.trap.required", "true"]);
        repo.git(&["config", "core.fsmonitor", ".git/hooks/fsmonitor"]);
        // These would only change what is printed.
        for (name, value) in [
            ("diff.noprefix", "true"),
            ("diff.mnemonicPrefix", "true"),
            ("diff.context", "0"),
            ("diff.submodule", "log"),
            ("color.ui", "always"),
            ("core.quotePath", "true"),
        ] {
            repo.git(&["config", name, value]);
        }
        // The traps work, or this test would prove nothing.
        repo.put("b.txt", "b\n");
        repo.git(&["add", "b.txt"]);
        let traps = fs::read_to_string(&ran).unwrap();
        for trap in ["ran", "fsmonitor", "post-index-change"] {
            assert!(traps.contains(trap), "{trap} did not run: {traps}");
        }
        fs::remove_file(&ran).unwrap();
        // Git would run it in place of the other one.
        repo.git(&["config", "filter.trap.process", &trap]);

        repo.put("a.txt", "a\nmore\n");
        repo.put("b.txt", "b\n");
        repo.put("new.txt", "n\n");
        let (mut before, mut after) = (Vec::new(), Vec::new());
        state(&repo.0, &mut before);
        let compared = git.compare(&start).unwrap();
        assert!(git.is_behind_head(&start));
        state(&repo.0, &mut after);
        assert!(!ran.exists(), "{:?}", fs::read_to_string(&ran));
        assert!(before == after, "something was written");
        let expected = [
            "modified a.txt +more",
            "added new.txt +n",
            "added staged.txt +s",
        ];
        assert_eq!(told(&compared), expected);
        let hunks = compared.files[0].hunks.as_deref();
        assert_eq!(hunks, Some("@@ -1 +1,2 @@\n a\n+more\n"));
    }

    #[test]
    fn a_session_can_start_before_the_first_commit_or_on_another_branch() {
        let repo = Repo::new("starts");
        let git = repo.ask();
        let nothing = git.head().unwrap();
        repo.put("a", "1\n");
        assert_eq!(told(&git.compare(&nothing).unwrap()), ["added a +1"]);
        repo.commit();
        assert!(git.is_behind_head(&nothing));
        assert_eq!(told(&git.compare(&nothing).unwrap()), ["added a +1"]);

        let first = git.head().unwrap();
        repo.git(&["switch", "-qc", "other"]);
        repo.put("a", "2\n");
        repo.commit();
        let other = git.head().unwrap();
        assert!(git.is_behind_head(&first) && git.is_behind_head(&other));
        repo.git(&["switch", "-q", "main"]);
        assert!(!git.is_behind_head(&other));
        let gone = "0123456789012345678901234567890123456789";
        assert!(!git.is_behind_head(gone));
    }

    #[test]
    fn a_folder_in_a_repository_is_only_that_folder() {
        let repo = Repo::new("part");
        repo.put("outside", "o\n");
        repo.put("part/inside", "i\n");
        repo.commit();
        repo.put("outside", "changed\n");
        repo.put("part/inside", "changed\n");
        repo.put("part/new", "n\n");
        repo.put("new", "n\n");
        let git = Git::of(&repo.0.join("part"), &crate::launch::own_env()).unwrap();
        let compared = git.compare(&git.head().unwrap()).unwrap();
        let expected = ["modified inside -i +changed", "added new +n"];
        assert_eq!(told(&compared), expected);
    }

    #[test]
    fn a_folder_without_git_is_told_apart_from_a_mac_without_it() {
        let repo = Repo::new("without");
        let nowhere = Env::from([("PATH".into(), "/nowhere".into())]);
        assert_eq!(Git::of(&repo.0, &nowhere).err(), Some(NoGit::Missing));
        fs::remove_dir_all(repo.0.join(".git")).unwrap();
        assert_eq!(Git::of(&repo.0, &nowhere).err(), Some(NoGit::Unused));
        fs::create_dir(repo.0.join(".git")).unwrap();
        let broken = repo.ask();
        assert!(broken.head().is_err());
        assert!(broken.compare("HEAD").is_err());
    }

    #[test]
    fn what_is_too_much_is_listed_without_its_lines() {
        let repo = Repo::new("much");
        for i in 0..20 {
            repo.put(&format!("old-{i:02}"), "x\n");
        }
        repo.commit();
        for i in 0..20 {
            repo.put(&format!("old-{i:02}"), "line of text\n".repeat(100));
            repo.put(&format!("z-new-{i:02}"), "line of text\n".repeat(100));
        }
        let git = repo.ask();
        let head = git.head().unwrap();
        let compare = |files, all, one| {
            let limits = Limits { files, all, one };
            let compared = git.compare_with(&head, limits).unwrap();
            let why = compared
                .files
                .iter()
                .map(|f| (f.not_shown, f.hunks.is_some()));
            (why.collect::<Vec<_>>(), compared.partial)
        };
        let shown = (None, true);
        let (all, partial) = compare(1000, 1 << 20, 1 << 20);
        assert_eq!((all, partial), (vec![shown; 40], false));
        let (some, partial) = compare(1000, 10_000, 1 << 20);
        assert!(!partial);
        assert_eq!(some.len(), 40);
        assert_eq!(some.iter().filter(|s| **s == shown).count(), 7);
        assert_eq!(some[39], (Some(NotShown::Limit), false));
        let (none, partial) = compare(1000, 1 << 20, 1000);
        assert_eq!(
            (none, partial),
            (vec![(Some(NotShown::Large), false); 40], false)
        );
        let (few, partial) = compare(25, 1 << 20, 1 << 20);
        assert_eq!((few.len(), partial), (25, true));
    }

    #[test]
    fn output_that_was_cut_off_says_so() {
        let out = b":100644 100644 1 0 M\0a\0:100644 100644 1 0 M\0b\0:100644 100644 1 0 M\0c\0\0\
            diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-1\n+2\n\
            diff --git a/b b/b\n--- a/b\n+++ b/b\n@@ -1 +1 @@\n-1";
        let cuts = |out: &[u8]| {
            let (entries, unnamed) = entries(out, true);
            let cuts: Vec<bool> = entries.iter().map(|e| e.cut).collect();
            (cuts, unnamed)
        };
        assert_eq!(cuts(out), (vec![false, true, true], false));
        let names = out.iter().position(|b| *b == b'd').unwrap();
        assert_eq!(cuts(&out[..names - 1]), (vec![true, true, true], true));
        // All of it: `b` and `c` only look changed.
        let (whole, unnamed) = entries(&out[..names], false);
        assert_eq!((whole.len(), unnamed), (0, false));
    }
}
