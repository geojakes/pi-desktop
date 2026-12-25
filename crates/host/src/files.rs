//! Finds files in a session's folder by a part of their path, for the `@`
//! list of the prompt box. What Git ignores is left out.

use std::collections::BinaryHeap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ignore::WalkBuilder;
use pi_session_protocol::FoundFiles;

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
    // As terminal Pi does it: hidden files are files too, but not Git's own.
    let walk = WalkBuilder::new(folder)
        .hidden(false)
        .filter_entry(|e| e.file_name() != ".git")
        .build();
    for entry in walk.flatten() {
        if entries.len() >= limits.files || start.elapsed() > limits.time {
            partial = true;
            break;
        }
        let Ok(path) = entry.path().strip_prefix(folder) else {
            continue;
        };
        // Other names cannot be written in a message.
        let Some(path) = path.to_str().filter(|p| !p.contains(char::is_control)) else {
            continue;
        };
        if path.is_empty() {
            continue;
        }
        let mut path = path.to_owned();
        if entry.file_type().is_some_and(|t| t.is_dir()) {
            path.push('/');
        }
        entries.push(Entry {
            lower: path.to_lowercase(),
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

/// The best ones first.
fn search(entries: &[Entry], text: &str) -> Vec<String> {
    let text = text.to_lowercase();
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

    #[test]
    fn a_link_that_leads_back_does_not_matter() {
        let dir = folder("links");
        put(&dir, "a/b", "");
        std::os::unix::fs::symlink(&dir, dir.join("a/back")).unwrap();
        assert_eq!(find(&dir, ""), ["a/", "a/b", "a/back"]);
        assert!(find(&dir.join("gone"), "").is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
}
