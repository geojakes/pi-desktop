//! Finds files in a session's folder by a part of their path, for the `@`
//! list of the prompt box. What Git ignores is left out.

use std::borrow::Cow;
use std::collections::BinaryHeap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ignore::WalkBuilder;
use pi_session_protocol::FoundFiles;
use unicode_normalization::UnicodeNormalization;

/// More than somebody would scroll through instead of typing on.
const MOST_SHOWN: usize = 50;

/// Where to stop reading a folder, for one like the home folder.
#[derive(Clone, Copy)]
pub struct Limits {
    pub files: usize,
    pub time: Duration,
}

const LIMITS: Limits = Limits {
    files: 300_000,
    time: Duration::from_secs(5),
};

/// How deep to look first, so that a big folder in a folder that is too large
/// does not hide what is beside it.
const FIRST: [usize; 2] = [1, 3];

/// A list is good for this long, or this many times what it took to make.
const GOOD_FOR: Duration = Duration::from_secs(3);
const GOOD_FOR_TIMES: u32 = 10;
/// Lists of so many folders are kept.
const KEPT: usize = 3;

struct Entry {
    /// From the folder, with `/`, also at the end of a folder.
    path: String,
    /// What it is compared by.
    lower: String,
}

struct Listing {
    entries: Vec<Entry>,
    /// Not everything is in it.
    partial: bool,
    made: Instant,
    took: Duration,
}

/// One folder's list. Who asks while it is made waits for it.
type Slot = Arc<Mutex<Option<Arc<Listing>>>>;

#[derive(Default)]
pub struct Files {
    /// The most recently used is the last.
    folders: Mutex<Vec<(PathBuf, Slot)>>,
}

impl Files {
    pub fn find(&self, folder: &Path, text: &str) -> FoundFiles {
        let listing = self.listing(folder);
        FoundFiles {
            files: search(&listing.entries, text),
            partial: listing.partial,
        }
    }

    fn listing(&self, folder: &Path) -> Arc<Listing> {
        let slot = {
            let mut folders = self.folders.lock().unwrap_or_else(|e| e.into_inner());
            let known = folders.iter().position(|(f, _)| f == folder);
            let entry = match known {
                Some(at) => folders.remove(at),
                None => (folder.to_owned(), Slot::default()),
            };
            let slot = entry.1.clone();
            folders.push(entry);
            if folders.len() > KEPT {
                folders.remove(0);
            }
            slot
        };
        let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(listing) = &*slot
            && listing.made.elapsed() < GOOD_FOR.max(listing.took * GOOD_FOR_TIMES)
        {
            return listing.clone();
        }
        let listing = Arc::new(read(folder, LIMITS));
        *slot = Some(listing.clone());
        listing
    }
}

fn read(folder: &Path, limits: Limits) -> Listing {
    let start = Instant::now();
    let mut entries = Vec::new();
    let mut partial = false;
    // As terminal Pi does it: hidden files are files too, but not Git's own,
    // and links are followed.
    let mut walk = WalkBuilder::new(folder);
    walk.hidden(false)
        .follow_links(true)
        .filter_entry(|e| e.file_name() != ".git");
    let from = [0].into_iter().chain(FIRST);
    let to = FIRST.into_iter().map(Some).chain([None]);
    let walks = from.zip(to).flat_map(|(from, to)| {
        let walk = walk.max_depth(to).build().flatten();
        walk.filter(move |e| e.depth() > from)
    });
    for entry in walks {
        if entries.len() >= limits.files || start.elapsed() > limits.time {
            partial = true;
            break;
        }
        let Ok(path) = entry.path().strip_prefix(folder) else {
            continue;
        };
        let Some(path) = path.to_str().filter(|p| can_be_written(p)) else {
            continue;
        };
        let mut path = if cfg!(windows) {
            path.replace('\\', "/")
        } else {
            path.to_owned()
        };
        if entry.file_type().is_some_and(|t| t.is_dir()) {
            path.push('/');
        }
        entries.push(Entry {
            lower: comparable(&path),
            path,
        });
    }
    Listing {
        entries,
        partial,
        made: Instant::now(),
        took: start.elapsed(),
    }
}

/// Whether it can be in a message, see `mention` in `pi-session`.
fn can_be_written(path: &str) -> bool {
    let needs_quotes = path.contains(char::is_whitespace);
    !path.contains(char::is_control) && !(needs_quotes && path.contains('"'))
}

/// A Mac can have "ä" in a name as an "a" and two dots.
fn comparable(text: &str) -> String {
    let text = if text.is_ascii() {
        Cow::from(text)
    } else {
        text.nfc().collect()
    };
    text.to_lowercase()
}

/// The best ones first.
fn search(entries: &[Entry], text: &str) -> Vec<String> {
    let text = comparable(text);
    let mut best = BinaryHeap::new();
    for entry in entries {
        let Some(fit) = fit(&entry.lower, &text) else {
            continue;
        };
        let depth = entry.path.trim_end_matches('/').matches('/').count();
        let order = (fit, depth, entry.path.len(), &entry.path);
        if best.len() < MOST_SHOWN {
            best.push(order);
        } else if best.peek().is_some_and(|worst| order < *worst) {
            best.pop();
            best.push(order);
        }
    }
    let best = best.into_sorted_vec();
    best.into_iter().map(|(.., path)| path.clone()).collect()
}

/// How well a path fits, 0 is best. Both are in lower case.
fn fit(path: &str, text: &str) -> Option<u8> {
    let whole = path.trim_end_matches('/');
    let name = whole.rsplit('/').next().unwrap_or(whole);
    if text.is_empty() {
        return Some(0);
    }
    if name == text || whole == text {
        return Some(0);
    }
    if name.starts_with(text) || path.starts_with(text) {
        return Some(1);
    }
    if name.contains(text) {
        return Some(2);
    }
    path.contains(text).then_some(3)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process::Command;

    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pi-files-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn put(folder: &Path, file: &str, text: &str) {
        let path = folder.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn find(folder: &Path, text: &str) -> Vec<String> {
        Files::default().find(folder, text).files
    }

    #[test]
    fn what_git_ignores_is_not_there() {
        let dir = folder("ignored");
        let git = |args: &[&str]| {
            let done = Command::new("git").args(args).current_dir(&dir).status();
            assert!(done.unwrap().success());
        };
        git(&["init", "-q"]);
        put(&dir, ".gitignore", "target/\n*.log\n!keep.log\n");
        put(&dir, "sub/.gitignore", "secret.txt\n");
        for file in [
            "target/a.rs",
            "b.log",
            "keep.log",
            "sub/secret.txt",
            "secret.txt",
            ".github/ci.yml",
            "node.rs",
        ] {
            put(&dir, file, "");
        }
        let all = find(&dir, "");
        let mut sorted = all.clone();
        sorted.sort();
        let expected = [
            ".github/",
            ".github/ci.yml",
            ".gitignore",
            "keep.log",
            "node.rs",
            "secret.txt",
            "sub/",
            "sub/.gitignore",
        ];
        assert_eq!(sorted, expected);
        // A session in a part of the repository.
        assert_eq!(find(&dir.join("sub"), ""), [".gitignore"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_likely_ones_come_first() {
        let paths = [
            "docs/main/readme.md",
            "src/domain.rs",
            "src/deep/er/main.rs",
            "main.rs",
            "src/main.rs",
            "Mail/index.ts",
            "src/maint/x.rs",
            "zzz",
        ];
        let entries: Vec<_> = paths
            .iter()
            .map(|p| Entry {
                path: (*p).into(),
                lower: p.to_lowercase(),
            })
            .collect();
        let found = search(&entries, "MAIN");
        let expected = [
            "main.rs",
            "src/main.rs",
            "src/deep/er/main.rs",
            "src/domain.rs",
            "src/maint/x.rs",
            "docs/main/readme.md",
        ];
        assert_eq!(found, expected);
        assert_eq!(search(&entries, "src/ma")[0], "src/main.rs");
        assert!(search(&entries, "nothing").is_empty());

        let many = (0..MOST_SHOWN * 2).rev().map(|i| format!("a/x{i:03}"));
        let entries: Vec<_> = many
            .map(|path| Entry {
                lower: path.clone(),
                path,
            })
            .collect();
        let found = search(&entries, "x");
        assert_eq!((found.len(), &*found[0]), (MOST_SHOWN, "a/x000"));
        assert_eq!(found[MOST_SHOWN - 1], format!("a/x{:03}", MOST_SHOWN - 1));
    }

    #[test]
    fn a_folder_without_end_is_read_in_part() {
        let dir = folder("limits");
        for i in 0..20 {
            put(&dir, &format!("f{i}"), "");
        }
        let limits = |files, time| Limits { files, time };
        let some = read(&dir, limits(5, Duration::MAX));
        assert!(some.partial && some.entries.len() == 5);
        assert!(read(&dir, limits(50, Duration::ZERO)).partial);
        assert!(!read(&dir, limits(50, Duration::MAX)).partial);
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_link_that_leads_back_does_not_matter() {
        let dir = folder("links");
        put(&dir, "a/b", "");
        std::os::unix::fs::symlink(&dir, dir.join("a/back")).unwrap();
        assert_eq!(find(&dir, ""), ["a/", "a/b"]);
        assert!(find(&dir.join("gone"), "").is_empty());

        let other = folder("linked");
        put(&other, "deep/c", "");
        std::os::unix::fs::symlink(&other, dir.join("link")).unwrap();
        assert_eq!(find(&dir, "link/deep"), ["link/deep/", "link/deep/c"]);
        fs::remove_dir_all(dir).unwrap();
        fs::remove_dir_all(other).unwrap();
    }

    #[test]
    fn a_big_folder_does_not_hide_the_others() {
        let dir = folder("big");
        // So many that one of them comes first, whatever the order.
        for i in 0..1200 {
            put(&dir, &format!("big{}/a/b/c/{i}", i % 20), "");
        }
        let beside = ["a/1/2", "m", "zeta/1/2"];
        for file in beside {
            put(&dir, file, "");
        }
        let limits = Limits {
            files: 80,
            time: Duration::MAX,
        };
        let some = read(&dir, limits);
        assert!(some.partial && some.entries.len() == 80);
        let paths: Vec<_> = some.entries.iter().map(|e| &*e.path).collect();
        assert!(beside.iter().all(|f| paths.contains(f)), "{paths:?}");
        // Nothing is there twice.
        let mut once = read(&dir, LIMITS).entries;
        let all = 1200 + 20 * 4 + beside.len() + 4;
        assert_eq!(once.len(), all);
        once.sort_by(|a, b| a.path.cmp(&b.path));
        once.dedup_by(|a, b| a.path == b.path);
        assert_eq!(once.len(), all);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_new_file_is_found_soon() {
        let dir = folder("new");
        put(&dir, "one", "");
        let files = Files::default();
        assert_eq!(files.find(&dir, "").files, ["one"]);
        put(&dir, "two", "");
        assert_eq!(files.find(&dir, "").files, ["one"], "not read every time");
        {
            let folders = files.folders.lock().unwrap();
            let mut slot = folders[0].1.lock().unwrap();
            let listing = Arc::get_mut(slot.as_mut().unwrap()).unwrap();
            listing.made = listing.made.checked_sub(GOOD_FOR).unwrap();
            listing.took = Duration::ZERO;
        }
        assert_eq!(files.find(&dir, "").files, ["one", "two"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unusual_names() {
        let dir = folder("names");
        // Decomposed, as some programs on a Mac write it.
        let mut names = vec!["A\u{308}pfel", "c d"];
        // Windows has no files with such names.
        if !cfg!(windows) {
            names.extend(["a\nb", "a \"b\"", "a\"b"]);
        }
        for name in &names {
            put(&dir, name, "");
        }
        assert_eq!(find(&dir, "\u{e4}pf"), ["A\u{308}pfel"]);
        let mut all = find(&dir, "");
        all.sort();
        names.retain(|name| !name.contains('\n') && !name.contains(" \""));
        names.sort();
        assert_eq!(all, names);
        fs::remove_dir_all(dir).unwrap();
    }
}
