//! Compares a folder with an earlier commit, by asking the user's Git.
//!
//! The folder can be from anywhere, and its repository's settings can name
//! programs for Git to run. None of them is run here, and nothing in the
//! repository changes, not even its index.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
#[cfg(unix)]
use std::ffi::OsStr;
use std::ffi::OsString;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pi_platform::files::open_itself as open;
use pi_platform::program;
use pi_session_protocol::{ChangedFile, ChangedFileStatus as Status, NotShown};
use sha2::{Digest, Sha256};

use crate::launch::{Env, is_executable};
use crate::process;

/// For one question to Git.
const PATIENCE: Duration = Duration::from_secs(20);
/// Git does not look into larger files, and calls them binary.
const LARGE_FILE: u64 = 1024 * 1024;
/// For reading the files of Git LFS, which can be very large.
const LFS_PATIENCE: Duration = Duration::from_secs(10);
/// Git LFS commits something smaller, and a link leads to something shorter.
const SMALL_BLOB: usize = 4096;
/// How many files are compared one by one that Git was told to forget.
const FORGOTTEN: usize = 50;
/// How much is named on one command line, and how much input is given.
const NAMED_AT_ONCE: usize = 100 * 1024;
const INPUT_AT_ONCE: usize = 8 * 1024;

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
    /// When all of its answers must be there.
    until: Option<Instant>,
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
            // A name can start with a `:`.
            ("GIT_LITERAL_PATHSPECS", "1"),
            ("LC_ALL", "C"),
        ] {
            env.insert(name.into(), value.into());
        }
        Ok(Self {
            program,
            folder: folder.to_owned(),
            env,
            until: None,
        })
    }

    /// Gives up after this time, whatever is asked.
    pub fn within(mut self, time: Duration) -> Self {
        self.until = Some(Instant::now() + time);
        self
    }

    fn patience(&self) -> Duration {
        let left = |until: Instant| until.saturating_duration_since(Instant::now());
        self.until
            .map_or(PATIENCE, |until| left(until).min(PATIENCE))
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
        let done = process::run(&mut self.command(&[], args), self.patience())?;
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
        match self.ask(&["hash-object", "-t", "tree", "--stdin"])? {
            (Some(0), tree) => Ok(tree),
            _ => Err(refused()),
        }
    }

    /// Whether the current branch goes on from this result of [`Git::head`].
    pub fn is_behind_head(&self, start: &str) -> bool {
        let mut cmd = self.command(&[], &["merge-base", "--is-ancestor", start, "HEAD"]);
        // That a commit is not there is an answer too.
        let done = process::run(cmd.stderr(Stdio::null()), self.patience());
        done.is_ok_and(|done| done.code == Some(0))
            || self.empty_tree().is_ok_and(|tree| tree == start)
    }

    /// The names of the filters that are set up, by the repository or by the
    /// user. The user's own can do what the repository tells them, as Git LFS
    /// does, so none of them is run.
    fn filters(&self) -> Result<HashSet<String>, String> {
        let list = ["config", "--name-only", "-z", "--get-regexp", r"^filter\."];
        let mut cmd = self.command(&[], &list);
        let (code, out) = process::read_from(&mut cmd, self.patience(), NAMES as u64)?;
        if !matches!(code, Some(0 | 1)) {
            return Err(refused());
        }
        let mut filters = HashSet::new();
        for name in out.split(|b| *b == 0) {
            let name = std::str::from_utf8(name).map_err(|_| refused())?;
            let name = name.split_once('.').and_then(|(_, n)| n.rsplit_once('.'));
            filters.extend(name.map(|(filter, _)| filter.to_owned()));
        }
        Ok(filters)
    }

    /// How the files are different from those of a commit or tree.
    pub fn compare(&self, commit: &str) -> Result<Compared, String> {
        self.compare_with(commit, LIMITS)
    }

    fn compare_with(&self, commit: &str, limits: Limits) -> Result<Compared, String> {
        let filters = self.filters()?;
        let off = |filter: &String| {
            [("clean", ""), ("process", ""), ("required", "false")]
                .map(|(name, value)| (format!("filter.{filter}.{name}"), value.to_owned()))
        };
        let settings: Vec<_> = filters.iter().flat_map(off).collect();
        let read = |args: &[&str], most: usize| {
            let mut cmd = self.command(&settings, args);
            let (code, out) = process::read_from(&mut cmd, self.patience(), most as u64)?;
            let cut = out.len() >= most;
            if code != Some(0) && !cut {
                return Err(refused());
            }
            Ok((out, cut))
        };
        let new = ["ls-files", "-z", "--others", "--exclude-standard"];
        let (new, new_cut) = read(&new, NAMES)?;
        // The last one can be cut in two.
        let end = new.iter().rposition(|b| *b == 0).unwrap_or(0);
        let new = new[..end].split(|b| *b == 0).filter(|p| !p.is_empty());
        let mut new: Vec<&[u8]> = new.collect();
        let diff = [
            "diff",
            "--raw",
            "--no-abbrev",
            "--patch",
            "-z",
            "--find-renames",
            "--unified=3",
            "--relative",
            "--submodule=short",
            "--ignore-submodules=dirty",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            commit,
            "--",
            ".",
        ];
        let (diff, diff_cut) = read(&diff, NAMES + limits.all)?;
        let (mut entries, mut partial) = entries(&diff, diff_cut);
        self.find_forgotten(&mut entries, &mut new);
        self.drop_unchanged(&settings, &mut entries)?;
        if !filters.is_empty() {
            self.look_at_filtered(&settings, &filters, &mut entries)?;
        }
        let forgotten = |e: &&mut Entry| e.is_forgotten && !e.is_filtered;
        for entry in entries.iter_mut().filter(forgotten).take(FORGOTTEN) {
            let old = String::from_utf8_lossy(entry.old_id);
            let args = ["diff", "--unified=3", "--no-ext-diff", "--no-textconv"];
            let mut cmd = self.command(&settings, &args);
            cmd.args(["--no-color", &old, "--"]).arg(named(entry.new));
            let most = (limits.one + NAMES) as u64;
            let (code, out) = process::read_from(&mut cmd, self.patience(), most)?;
            if code == Some(0) && !out.is_empty() {
                entry.parts.push(out.into());
            }
        }

        let mut left = limits.all;
        let told = entries.into_iter().filter_map(|e| {
            // Its own text says more than what Git would make of it.
            if e.is_filtered && e.status == b'A' {
                return self.new_file(e.new, limits, &mut left);
            }
            Some(e.told(limits, &mut left))
        });
        let mut files: Vec<ChangedFile> = told.collect();
        partial |= new_cut;
        for path in new {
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

    fn full(&self, path: &[u8]) -> PathBuf {
        self.folder.join(named(path))
    }

    /// After `git rm --cached`, a file is still there but Git calls it both
    /// deleted and new.
    fn find_forgotten(&self, entries: &mut [Entry], new: &mut Vec<&[u8]>) {
        let names: HashSet<&[u8]> = new.iter().copied().collect();
        let mut found = HashSet::new();
        for entry in entries.iter_mut() {
            if entry.status != b'D' || !names.contains(entry.old) {
                continue;
            }
            let Ok(meta) = self.full(entry.old).symlink_metadata() else {
                continue;
            };
            let was_link = entry.old_mode == LINK;
            entry.status = if meta.is_symlink() == was_link {
                b'M'
            } else {
                b'T'
            };
            entry.new_mode = entry.old_mode;
            entry.is_forgotten = true;
            entry.cut = false;
            entry.parts.clear();
            found.insert(entry.old);
        }
        new.retain(|path| !found.contains(path));
    }

    /// Git also names files that were only written again as they were, and has
    /// nothing to tell about them. Only those are dropped which are shown to
    /// be the same: Git can have another reason to tell nothing.
    fn drop_unchanged(
        &self,
        settings: &[(String, String)],
        entries: &mut Vec<Entry>,
    ) -> Result<(), String> {
        let is_open = |e: &Entry| {
            e.status == b'M'
                && !e.cut
                && e.parts.is_empty()
                && e.old_mode == e.new_mode
                && e.new_id.iter().all(|b| *b == b'0')
        };
        let mut same: HashSet<&[u8]> = HashSet::new();
        let mut files: Vec<&Entry> = entries.iter().filter(|e| is_open(e)).collect();
        let links: Vec<&Entry> = files.extract_if(.., |e| e.old_mode == LINK).collect();
        files.retain(|e| e.old_mode.starts_with(b"100"));
        // As Git would commit it, and as it is: a file can have been committed
        // before the settings about the ends of lines.
        for how in [
            &["hash-object", "--"][..],
            &["hash-object", "--no-filters", "--"],
        ] {
            let names: Vec<&[u8]> = files.iter().map(|e| e.new).collect();
            let ids = self.hashes(settings, how, &names)?;
            files.retain(|e| {
                let is_same = ids.get(e.new).is_some_and(|id| id == e.old_id);
                if is_same {
                    same.insert(e.new);
                }
                !is_same
            });
        }
        let targets = self.small_blobs(links.iter().map(|e| e.old_id))?;
        for link in links {
            let path = self.full(link.new);
            let target = match path.read_link() {
                Ok(target) => Some(as_git_writes(target.into_os_string())),
                // With `core.symlinks` off, as often on Windows, it is a file
                // that says where the link would go.
                Err(_) => path
                    .symlink_metadata()
                    .ok()
                    .filter(|m| m.is_file() && m.len() <= GIT_LOOKS_AT as u64)
                    .and_then(|_| std::fs::read(&path).ok()),
            };
            if target.is_some_and(|t| targets.get(link.old_id) == Some(&t)) {
                same.insert(link.new);
            }
        }
        entries.retain(|e| !(is_open(e) && same.contains(e.new)));
        Ok(())
    }

    /// Runs Git with all these paths. If it fails, nothing is told about the
    /// one that is to blame, such as one that is gone again.
    fn hashes<'a>(
        &self,
        settings: &[(String, String)],
        args: &[&str],
        paths: &[&'a [u8]],
    ) -> Result<HashMap<&'a [u8], Vec<u8>>, String> {
        let mut ids = HashMap::new();
        let mut parts: Vec<&[&[u8]]> = in_parts(paths, NAMED_AT_ONCE);
        while let Some(part) = parts.pop() {
            let mut cmd = self.command(settings, args);
            cmd.args(part.iter().map(|p| named(p)));
            cmd.stderr(Stdio::null());
            let (code, out) = process::read_from(&mut cmd, self.patience(), u64::MAX)?;
            if code == Some(0) {
                let lines = out.split(|b| *b == b'\n').map(<[u8]>::to_vec);
                ids.extend(part.iter().copied().zip(lines));
            } else if part.len() > 1 {
                let (a, b) = part.split_at(part.len() / 2);
                parts.extend([a, b]);
            }
        }
        Ok(ids)
    }

    /// What was committed under these ids, where it is small.
    fn small_blobs<'a>(
        &self,
        ids: impl Iterator<Item = &'a [u8]>,
    ) -> Result<HashMap<&'a [u8], Vec<u8>>, String> {
        let ask = |how: &str, ids: &[&[u8]]| {
            let input = ids.iter().map(|id| String::from_utf8_lossy(id) + "\n");
            let input: String = input.collect();
            let mut cmd = self.command(&[], &["cat-file", how]);
            let never = Arc::new(|| false);
            let most = u64::MAX;
            let done =
                process::run_until(&mut cmd, &input, self.patience(), most, || false, never)?;
            match done {
                (Some(0), out) => Ok(out),
                _ => Err(refused()),
            }
        };
        // `<id> blob <size>`, or `<id> missing`.
        let size = |line: &[u8]| {
            let size = line.rsplit(|b| *b == b' ').next()?;
            std::str::from_utf8(size).ok()?.parse::<usize>().ok()
        };
        let mut blobs = HashMap::new();
        let ids: Vec<&[u8]> = ids.collect();
        for part in in_parts(&ids, INPUT_AT_ONCE) {
            let sizes = ask("--batch-check", part)?;
            let sizes = sizes.split(|b| *b == b'\n').map(size);
            let small = part.iter().zip(sizes);
            let small = small.filter(|(_, size)| size.is_some_and(|size| size <= SMALL_BLOB));
            let small: Vec<&[u8]> = small.map(|(id, _)| *id).collect();
            if small.is_empty() {
                continue;
            }
            let out = ask("--batch", &small)?;
            let mut rest = &out[..];
            for id in small {
                let end = rest.iter().position(|b| *b == b'\n').ok_or_else(refused)?;
                let size = size(&rest[..end]).ok_or_else(refused)?;
                let blob = rest.get(end + 1..end + 1 + size).ok_or_else(refused)?;
                blobs.insert(id, blob.to_vec());
                rest = rest.get(end + size + 2..).unwrap_or_default();
            }
        }
        Ok(blobs)
    }

    /// Marks the files that Git commits through a filter: what is in the
    /// folder is not what it would commit, so its diff says nothing. A file of
    /// Git LFS can be compared without it.
    fn look_at_filtered(
        &self,
        settings: &[(String, String)],
        filters: &HashSet<String>,
        entries: &mut Vec<Entry>,
    ) -> Result<(), String> {
        let can_be = |e: &Entry| {
            matches!(e.status, b'A' | b'M' | b'R') && !e.is_exact && e.new_mode.starts_with(b"100")
        };
        let names = entries.iter().filter(|e| can_be(e)).map(|e| e.new);
        let names: Vec<&[u8]> = names.collect();
        let mut filtered: HashSet<Vec<u8>> = HashSet::new();
        for part in in_parts(&names, NAMED_AT_ONCE) {
            let mut cmd = self.command(settings, &["check-attr", "-z", "filter", "--"]);
            cmd.args(part.iter().map(|p| named(p)));
            let (code, out) = process::read_from(&mut cmd, self.patience(), u64::MAX)?;
            if code != Some(0) {
                return Err(refused());
            }
            // The path, `filter`, and the name of the filter.
            let words: Vec<&[u8]> = out.split(|b| *b == 0).collect();
            for [path, _, filter] in words.as_chunks().0 {
                if std::str::from_utf8(filter).is_ok_and(|name| filters.contains(name)) {
                    filtered.insert(path.to_vec());
                }
            }
        }
        for entry in entries.iter_mut() {
            entry.is_filtered = can_be(entry) && filtered.contains(entry.new);
        }

        let is_open = |e: &&Entry| e.is_filtered && e.status == b'M';
        let pointers = self.small_blobs(entries.iter().filter(is_open).map(|e| e.old_id))?;
        let until = Instant::now() + LFS_PATIENCE.min(self.patience());
        entries.retain_mut(|e| {
            let pointer = pointers.get(e.old_id).filter(|_| is_open(&&*e));
            let pointer = pointer.and_then(|text| LfsPointer::read(text));
            if pointer.is_some_and(|p| p.is_for(&self.full(e.new), until)) {
                // Then only what kind of file it is can be different.
                e.is_same_text = true;
            }
            !e.is_same_text || e.old_mode != e.new_mode
        });
        Ok(())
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
        let path = self.full(path);
        let meta = path.symlink_metadata().ok()?;
        let text = if meta.is_symlink() {
            as_git_writes(path.read_link().ok()?.into_os_string())
        } else if meta.len() > LARGE_FILE {
            return Some(told(None, Some(NotShown::Large)));
        } else {
            let read = open(&path).and_then(|mut file| {
                let mut text = Vec::new();
                file.by_ref()
                    .take(GIT_LOOKS_AT as u64)
                    .read_to_end(&mut text)?;
                // Its diff is longer than itself.
                let room = limits.one.min(*left) as u64;
                if meta.len() <= room && !text.contains(&0) {
                    file.take(LARGE_FILE + 1).read_to_end(&mut text)?;
                }
                Ok(text)
            });
            let Ok(text) = read else {
                // Not readable: that it is new is still true.
                return path.exists().then(|| told(None, Some(NotShown::Kind)));
            };
            text
        };
        if text.is_empty() {
            return Some(told(None, None));
        }
        if text[..text.len().min(GIT_LOOKS_AT)].contains(&0) {
            return Some(told(None, Some(NotShown::Binary)));
        }
        if meta.len() > limits.one as u64 {
            return Some(told(None, Some(NotShown::Large)));
        }
        if meta.len() > *left as u64 {
            return Some(told(None, Some(NotShown::Limit)));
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

/// Where Git looks for a zero, to tell whether a file is text.
const GIT_LOOKS_AT: usize = 8000;
/// The mode of a link in Git.
const LINK: &[u8] = b"120000";

/// A name as Git gives it. On Windows that is UTF-8.
#[cfg(unix)]
fn named(name: &[u8]) -> &OsStr {
    std::os::unix::ffi::OsStrExt::from_bytes(name)
}
#[cfg(windows)]
fn named(name: &[u8]) -> OsString {
    String::from_utf8_lossy(name).into_owned().into()
}

/// The other way around.
fn as_git_writes(name: OsString) -> Vec<u8> {
    #[cfg(unix)]
    return std::os::unix::ffi::OsStringExt::into_vec(name);
    #[cfg(windows)]
    name.to_string_lossy().replace('\\', "/").into_bytes()
}

/// Splits a list so that the text of no part is longer than `most`, unless it
/// is a single one.
fn in_parts<'a, 'b>(all: &'b [&'a [u8]], most: usize) -> Vec<&'b [&'a [u8]]> {
    let mut parts = Vec::new();
    let (mut start, mut size) = (0, 0);
    for (i, one) in all.iter().enumerate() {
        size += one.len() + 1;
        if size > most && i > start {
            parts.push(&all[start..i]);
            (start, size) = (i, one.len() + 1);
        }
    }
    if start < all.len() {
        parts.push(&all[start..]);
    }
    parts
}

/// What Git LFS commits in place of a file.
struct LfsPointer {
    sha256: String,
    size: u64,
}

impl LfsPointer {
    /// `None` also if LFS had other programs change the file first.
    fn read(text: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(text).ok()?;
        let mut lines = text.lines();
        (lines.next()? == "version https://git-lfs.github.com/spec/v1").then_some(())?;
        let sha256 = lines.next()?.strip_prefix("oid sha256:")?.to_owned();
        let size = lines.next()?.strip_prefix("size ")?.parse().ok()?;
        lines.next().is_none().then_some(Self { sha256, size })
    }

    /// Whether this file is the one. False if that takes too long.
    fn is_for(&self, path: &Path, until: Instant) -> bool {
        let same = || -> io::Result<bool> {
            let mut file = open(path)?;
            let meta = file.metadata()?;
            if !meta.is_file() || meta.len() != self.size {
                return Ok(false);
            }
            let mut sum = Sha256::new();
            let mut part = vec![0; 256 * 1024];
            loop {
                match file.read(&mut part)? {
                    0 => break,
                    n if Instant::now() < until => sum.update(&part[..n]),
                    _ => return Ok(false),
                }
            }
            let sum = sum.finalize();
            Ok(sum.iter().map(|b| format!("{b:02x}")).collect::<String>() == self.sha256)
        };
        same().unwrap_or(false)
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
    // Others would be looked for in the session's folder.
    let dirs = std::env::split_paths(path).filter(|dir| dir.is_absolute());
    let mut all = dirs.map(|dir| dir.join(program("git")));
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
    old_mode: &'a [u8],
    new_mode: &'a [u8],
    old_id: &'a [u8],
    /// Zeros if it is only in the folder.
    new_id: &'a [u8],
    /// Renamed, and otherwise the same.
    is_exact: bool,
    /// It was committed, but Git was told to forget it.
    is_forgotten: bool,
    /// A filter makes something else of it that Git commits.
    is_filtered: bool,
    /// Not different from what was committed, though Git says so.
    is_same_text: bool,
    /// Whether its text may be missing only because the output was cut off.
    cut: bool,
    /// From its `diff --git` on. Two for a file that became another kind.
    parts: Vec<Cow<'a, [u8]>>,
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
            _ if self.is_same_text => (None, None),
            _ if self.is_filtered => (None, Some(NotShown::Filter)),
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
            [] if self.is_forgotten => (None, Some(NotShown::Limit)),
            _ => (None, Some(NotShown::Unknown)),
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
/// Also tells whether there are files that it does not name. A file without
/// parts may only look changed.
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
        // `:<old mode> <new mode> <old id> <new id> <status>`
        let mut facts = line[1..].split(|b| *b == b' ');
        let mut fact = || facts.next().unwrap_or_default();
        let (old_mode, new_mode, old_id, new_id) = (fact(), fact(), fact(), fact());
        let kind = fact();
        let status = kind.first().copied().unwrap_or(b'M');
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
            old_mode,
            new_mode,
            old_id,
            new_id,
            is_exact: kind == b"R100",
            is_forgotten: false,
            is_filtered: false,
            is_same_text: false,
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
    // They come in the same order.
    let mut of = 0;
    for part in parts {
        let heading = part.split(|b| *b == b'\n').next().unwrap_or_default();
        let found = entries[of..].iter().position(|e| e.heading() == heading);
        if let Some(found) = found {
            of += found;
            entries[of].parts.push(part.into());
        }
    }
    if cut {
        for entry in &mut entries[of..] {
            entry.cut = entry.parts.is_empty();
        }
    }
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
    use std::fs::File;
    #[cfg(unix)]
    use std::os::unix::fs::{PermissionsExt, symlink};

    use pi_platform::files::canonical;
    use pi_platform::program;

    use super::*;

    struct Repo(PathBuf);

    impl Repo {
        fn new(name: &str) -> Self {
            let name = format!("pi-git-{name}-{}", std::process::id());
            let dir = std::env::temp_dir().join(name);
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            let repo = Self(canonical(&dir).unwrap());
            repo.git(&["init", "-q", "-b", "main"]);
            repo.git(&["config", "user.name", "Test"]);
            // Git for Windows sets it for everybody.
            repo.git(&["config", "core.autocrlf", "false"]);
            repo.git(&["config", "user.email", "test@example.com"]);
            repo
        }

        fn git(&self, args: &[&str]) -> String {
            let done = Command::new("git").args(args).current_dir(&self.0).output();
            let done = done.unwrap();
            assert!(done.status.success(), "git {args:?}: {done:?}");
            String::from_utf8(done.stdout).unwrap().trim().to_owned()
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

    /// A path as the shell and Git's settings take it.
    fn plain(path: &Path) -> String {
        path.display().to_string().replace('\\', "/")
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
        // Windows has no such names, links or modes.
        let new_name = if cfg!(windows) {
            "new näme"
        } else {
            "new \"näme\"\t"
        };
        repo.git(&["mv", "old name", new_name]);
        repo.put("edited", "1\n3");
        repo.put("binary", b"\0\x02");
        repo.put("only touched", "t\n");
        repo.put("grows", "long line\n".repeat(200_000));
        repo.put("ignored", "i\n");
        fs::remove_file(repo.0.join("gone")).unwrap();
        #[cfg(unix)]
        {
            fs::remove_file(repo.0.join("becomes a link")).unwrap();
            symlink("edited", repo.0.join("becomes a link")).unwrap();
            let program = fs::Permissions::from_mode(0o755);
            fs::set_permissions(repo.0.join("tool.sh"), program).unwrap();
            symlink("/nowhere", repo.0.join("new-link")).unwrap();
        }
        repo.put("new/file", "n\nm");
        repo.put("new/empty", "");
        repo.put("new/binary", b"x\0");
        repo.put("new/large", vec![b'x'; LARGE_FILE as usize + 1]);
        fs::create_dir(repo.0.join("another")).unwrap();
        repo.git(&["init", "-q", "another"]);

        let compared = git.compare(&start).unwrap();
        assert!(!compared.partial);
        let renamed = format!("renamed {new_name} from old name");
        let mut expected = vec![
            "added another/ (kind)",
            "modified binary (binary)",
            "added committed +c",
            "modified edited -2 +3",
            "deleted gone -x",
            "modified grows (binary)",
            "added new/binary (binary)",
            "added new/empty",
            "added new/file +n +m",
            "added new/large (large)",
            &renamed,
            "modified staged +t",
        ];
        if cfg!(unix) {
            expected.extend([
                "modified becomes a link (kind)",
                "added new-link +/nowhere",
                "modified tool.sh",
            ]);
        }
        let mut expected: Vec<_> = expected.into_iter().map(str::to_owned).collect();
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
        let trap = format!("sh -c 'echo ran >> {}; cat'", plain(&ran));
        let hooks = repo.0.join(".git/hooks");
        fs::create_dir_all(&hooks).unwrap();
        for hook in ["post-index-change", "fsmonitor"] {
            let text = format!("#!/bin/sh\necho {hook} >> {}\n", plain(&ran));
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
            ("diff.srcPrefix", "old/"),
            ("diff.dstPrefix", "new/"),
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
            "modified a.txt (filter)",
            "added new.txt +n",
            "added staged.txt +s",
        ];
        assert_eq!(told(&compared), expected);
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
        let (whole, unnamed) = entries(&out[..names], false);
        assert_eq!((whole.len(), unnamed), (3, false));
        assert!(whole.iter().all(|e| !e.cut && e.parts.is_empty()));
    }

    #[test]
    fn files_of_git_lfs_are_compared_without_it() {
        let repo = Repo::new("lfs");
        let ran = repo.0.with_extension("ran");
        let _ = fs::remove_file(&ran);
        // In the user's own settings, where it may do what it likes.
        let user = repo.0.with_extension("user");
        let _ = fs::remove_dir_all(&user);
        fs::create_dir_all(&user).unwrap();
        let trap = |what: &str| format!("echo {what} >> {}", plain(&ran));
        // What Git LFS commits for a file. Not by its name: a computer can have
        // it set up for everybody.
        let clean = "f=$(mktemp); cat > $f; s=$(wc -c < $f | tr -d ' '); \
            h=$( (sha256sum $f 2>/dev/null || shasum -a 256 $f) | cut -d' ' -f1); rm $f; \
            printf 'version https://git-lfs.github.com/spec/v1\\noid sha256:%s\\nsize %s\\n' $h $s";
        let program = user.join("clean");
        let text = format!("#!/bin/sh\n{}\n{clean}\n", trap("clean"));
        host_conformance::write_program(&program, text);
        let settings = format!(
            "[user]\nname = T\nemail = t@example.com\n\
             [core]\nautocrlf = false\n[filter \"big\"]\nclean = sh {}\nrequired = true\n",
            plain(&program)
        );
        fs::write(user.join(".gitconfig"), settings).unwrap();
        let mut env = crate::launch::own_env();
        env.insert("HOME".into(), user.display().to_string());
        env.remove("XDG_CONFIG_HOME");
        let git_as_user = |args: &[&str]| {
            let mut cmd = Command::new("git");
            let done = cmd.args(args).current_dir(&repo.0).env("HOME", &user);
            let done = done.output().unwrap();
            assert!(done.status.success(), "git {args:?}: {done:?}");
        };
        repo.put(".gitattributes", "*.bin filter=big -text\n");
        for name in ["same", "touched", "edited", "run", "gone"] {
            repo.put(&format!("{name}.bin"), format!("content of {name}\n"));
        }
        git_as_user(&["add", "--all"]);
        git_as_user(&["commit", "-qm", "work"]);
        assert!(ran.exists(), "the filter is not in use");
        let git = Git::of(&repo.0, &env).unwrap();
        let start = git.head().unwrap();

        repo.put("touched.bin", "content of touched\n");
        let later = std::time::SystemTime::now() + Duration::from_secs(100);
        let file = File::options().write(true).open(repo.0.join("touched.bin"));
        file.unwrap().set_modified(later).unwrap();
        // As long as before.
        repo.put("edited.bin", "content of edixed\n");
        #[cfg(unix)]
        fs::set_permissions(repo.0.join("run.bin"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::remove_file(repo.0.join("gone.bin")).unwrap();
        repo.put("new.bin", "n\n");
        repo.put("staged.bin", "s\n");
        git_as_user(&["add", "staged.bin"]);
        fs::remove_file(&ran).unwrap();

        let (mut before, mut after) = (Vec::new(), Vec::new());
        state(&repo.0, &mut before);
        let mut lines = told(&git.compare(&start).unwrap());
        state(&repo.0, &mut after);
        assert!(!ran.exists(), "{:?}", fs::read_to_string(&ran));
        assert!(before == after, "something was written");
        let gone = lines.iter().position(|l| l.starts_with("deleted gone.bin"));
        lines.remove(gone.unwrap());
        let mut expected = vec![
            "modified edited.bin (filter)",
            "added new.bin +n",
            "modified run.bin",
            "added staged.bin +s",
        ];
        if cfg!(windows) {
            expected.remove(2);
        }
        assert_eq!(lines, expected);
        let _ = fs::remove_dir_all(&user);
    }

    #[test]
    fn a_file_that_git_was_told_to_forget_is_there_once() {
        let repo = Repo::new("forgotten");
        // Git gives such a name a meaning. Windows has none.
        let edited = if cfg!(windows) { "edited" } else { ":edited" };
        for name in ["kept", edited, "gone"] {
            repo.put(name, "1\n");
        }
        #[cfg(unix)]
        symlink("kept", repo.0.join("link")).unwrap();
        repo.commit();
        let git = repo.ask();
        let start = git.head().unwrap();
        repo.git(&["rm", "-q", "--cached", "-r", "."]);
        repo.put(edited, "1\n2\n");
        fs::remove_file(repo.0.join("gone")).unwrap();
        repo.put("new", "n\n");
        let modified = format!("modified {edited} +2");
        let expected = [&*modified, "deleted gone -1", "added new +n"];
        assert_eq!(told(&git.compare(&start).unwrap()), expected);
    }

    #[test]
    fn a_change_is_not_dropped_when_git_does_not_tell_what_it_is() {
        let repo = Repo::new("untold");
        repo.put("crlf", "1\r\n");
        repo.put("edited", "1\n");
        #[cfg(unix)]
        symlink("a", repo.0.join("link")).unwrap();
        repo.commit();
        repo.git(&["config", "core.autocrlf", "true"]);
        let git = repo.ask();
        let start = git.head().unwrap();
        // Written again as they were.
        #[cfg(unix)]
        {
            fs::remove_file(repo.0.join("link")).unwrap();
            symlink("a", repo.0.join("link")).unwrap();
        }
        repo.put("crlf", "1\r\n");
        let old = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let file = File::options().write(true).open(repo.0.join("crlf"));
        file.unwrap().set_modified(old).unwrap();
        assert!(git.compare(&start).unwrap().files.is_empty());

        repo.put("edited", "2\n");
        let id = "0123456789012345678901234567890123456789";
        let none = "0".repeat(40);
        let out = format!(":100644 100644 {id} {none} M\0edited\0\0diff --git x/edited y/edited\n");
        let (mut entries, _) = entries(out.as_bytes(), false);
        git.drop_unchanged(&[], &mut entries).unwrap();
        let mut left = 100;
        let told = entries.pop().unwrap().told(LIMITS, &mut left);
        assert_eq!(told.not_shown, Some(NotShown::Unknown));
    }

    /// With the settings that Git for Windows has for most.
    #[test]
    fn ends_of_lines_and_links_as_on_windows() {
        let repo = Repo::new("crlf");
        repo.git(&["config", "core.autocrlf", "true"]);
        repo.git(&["config", "core.symlinks", "false"]);
        for name in ["touched", "edited"] {
            repo.put(name, "1\r\n2\r\n3\r\n");
        }
        for name in ["link", "other link"] {
            repo.put(name, "touched");
        }
        repo.git(&["add", "--all"]);
        for name in ["link", "other link"] {
            let id = repo.git(&["hash-object", name]);
            let link = format!("120000,{id},{name}");
            repo.git(&["update-index", "--cacheinfo", &link]);
        }
        repo.git(&["commit", "-qm", "work"]);
        let git = repo.ask();
        let start = git.head().unwrap();
        assert!(git.compare(&start).unwrap().files.is_empty());

        // Written again as they were.
        let old = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        for name in ["touched", "link"] {
            let file = File::options().write(true).open(repo.0.join(name));
            file.unwrap().set_modified(old).unwrap();
        }
        assert_eq!(told(&git.compare(&start).unwrap()), Vec::<String>::new());

        repo.put("edited", "1\r\ntwo\r\n3\r\n");
        repo.put("other link", "edited");
        repo.put("new", "n\r\n");
        let compared = git.compare(&start).unwrap();
        let lines = told(&compared);
        assert_eq!(lines[0], "modified edited -2 +two");
        assert_eq!(lines[1], "added new +n");
        assert!(lines[2].starts_with("modified other link"), "{lines:?}");
        assert_eq!(lines.len(), 3);
    }

    #[test]
    fn git_is_not_looked_for_in_the_folder() {
        let repo = Repo::new("path");
        host_conformance::write_program(&repo.0.join(program("git")), "#!/bin/sh\n");
        for path in [&[""][..], &["."], &["bin", ".", ""]] {
            let path = std::env::join_paths(path).unwrap().into_string().unwrap();
            let env = Env::from([("PATH".into(), path)]);
            assert_eq!(Git::of(&repo.0, &env).err(), Some(NoGit::Missing));
        }
        let env = Env::from([("PATH".into(), repo.0.display().to_string())]);
        assert!(Git::of(&repo.0, &env).is_ok());
    }

    #[test]
    fn an_answer_can_be_needed_soon() {
        let repo = Repo::new("soon");
        let git = repo.ask().within(Duration::ZERO);
        assert!(git.head().is_err());
        assert!(repo.ask().within(PATIENCE).head().is_ok());
    }
}
