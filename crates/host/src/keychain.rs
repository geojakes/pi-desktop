//! Keys for MCP servers in the macOS Keychain. Pi's `mcp.json` has the
//! command that reads each one, with the system's own tool, so Pi in the
//! terminal works without the app. `assets/providers.ts` does the same for
//! the model providers.

use std::collections::HashSet;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use crate::process::{self, Finished};

const SERVICE: &str = "Pi Desktop";
/// The user may have to unlock the Keychain first.
const LIMIT: Duration = Duration::from_secs(60);
const ITEM_NOT_FOUND: i32 = 44;

pub struct Keychain {
    /// Elsewhere than on macOS there is none, and Pi's file has the keys.
    pub tool: Option<PathBuf>,
    /// A file here for each item that this has made, with its [`Note`].
    notes: PathBuf,
    /// The items whose server is being added.
    making: Mutex<HashSet<String>>,
    sweeping: Mutex<Sweeping>,
}

/// Whether somebody deletes what is not used any more.
#[derive(Default)]
struct Sweeping {
    is_on: bool,
    /// Asked for in the meantime.
    again: bool,
}

/// What came of deleting items.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Deleted {
    All,
    /// One is left that should be gone.
    NotAll,
    /// The same, because the user did not unlock the Keychain.
    NoAnswer,
}

/// What is known of an item. After it comes the `mcp.json` that the item is for.
#[derive(Clone, Copy, PartialEq)]
enum Note {
    /// It is being made.
    Doubtful,
    /// That file has used it.
    Used,
}

impl Note {
    fn text(self, config: &Path) -> String {
        let word = match self {
            Self::Doubtful => "doubtful",
            Self::Used => "used",
        };
        format!("{word}\n{}", config.display())
    }
}

/// The items for one new server. None of them is deleted while this lives.
pub struct Making<'a> {
    keychain: &'a Keychain,
    config: &'a Path,
    accounts: Vec<String>,
}

impl Drop for Making<'_> {
    fn drop(&mut self) {
        let mut making = locked(&self.keychain.making);
        for account in &self.accounts {
            making.remove(account);
        }
    }
}

impl Making<'_> {
    /// Returns what goes into `config` for the secret. `stop` ends the wait for
    /// a user who does not unlock the Keychain.
    pub fn keep(
        &mut self,
        server: &str,
        secret: &str,
        stop: &AtomicBool,
    ) -> Result<String, String> {
        // The tool shows any other as hex.
        if secret.is_empty() || !secret.chars().all(|c| matches!(c, ' '..='~')) {
            return Err("A key can have only letters, digits and signs in it.".into());
        }
        let Some(tool) = &self.keychain.tool else {
            // Pi reads `$` as a variable and `!` at the start as a command.
            let secret = secret.replace('$', "$$");
            let is_command = secret.starts_with('!');
            return Ok(if is_command {
                format!("${secret}")
            } else {
                secret
            });
        };
        let account = format!("mcp.{server}.{}", random().map_err(|e| e.to_string())?);
        let hex: String = secret.bytes().map(|b| format!("{b:02x}")).collect();
        // On stdin, because every program can see the arguments of others.
        let line = format!(
            "add-generic-password -s \"{SERVICE}\" -a \"{account}\" \
             -l \"{SERVICE}: MCP {server}\" -X {hex}\n"
        );
        if line.len() > 4000 {
            return Err("This key is too long.".into());
        }
        locked(&self.keychain.making).insert(account.clone());
        self.accounts.push(account.clone());
        self.keychain
            .note(&account, Note::Doubtful, self.config)
            .map_err(|e| e.to_string())?;
        run(tool, &["-i"], &line, stop)?;
        // The tool does not say whether that worked. This is what Pi will do.
        let find = ["find-generic-password", "-s", SERVICE, "-a", &account, "-w"];
        let found = run(tool, &find, "", stop)?;
        if found.stdout.trim_end_matches('\n') != secret {
            return Err("The key could not be saved in the Keychain. Is it locked?".into());
        }
        Ok(command(tool, &account))
    }
}

impl Keychain {
    pub fn new(tool: Option<PathBuf>, notes: PathBuf) -> Self {
        Self {
            tool,
            notes,
            making: Mutex::default(),
            sweeping: Mutex::default(),
        }
    }

    /// For a new server in `config`. [`Keychain::sweep`] has to follow if it
    /// does not get there.
    pub fn making<'a>(&'a self, config: &'a Path) -> Making<'a> {
        Making {
            keychain: self,
            config,
            accounts: Vec::new(),
        }
    }

    /// The items of this app that a text of `mcp.json` uses.
    pub fn items_in(&self, text: &str) -> Vec<String> {
        let Some(tool) = &self.tool else {
            return Vec::new();
        };
        let accounts = text.split(" -a 'mcp.").skip(1).filter_map(|part| {
            let account = format!("mcp.{}", part.split_once("' -w")?.0);
            (is_name(&account) && text.contains(&command(tool, &account))).then_some(account)
        });
        accounts.collect()
    }

    fn note(&self, account: &str, note: Note, config: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.notes)?;
        // Renamed into place, because a sweep can read it at this moment, and
        // would take half a note for one of another file.
        let new = self.notes.join(format!(".{account}.{}", random()?));
        std::fs::write(&new, note.text(config))?;
        std::fs::rename(new, self.notes.join(account))
    }

    /// Deletes the items for `config` that nothing uses any more, also because
    /// Pi in the terminal has removed their server. What cannot be deleted is
    /// tried again the next time. This can wait for the user to unlock the
    /// Keychain. `projects` tells the folders whose servers may use them, too,
    /// or `None` if they are not known now.
    pub fn sweep(&self, config: &Path, projects: &dyn Fn() -> Option<Vec<PathBuf>>) {
        // Another one that waits would only ask the user once more.
        {
            let mut sweeping = locked(&self.sweeping);
            if sweeping.is_on {
                sweeping.again = true;
                return;
            }
            sweeping.is_on = true;
        }
        loop {
            let noted = std::fs::read_dir(&self.notes).into_iter().flatten();
            let mut accounts: Vec<_> = noted
                .flatten()
                .map(|note| note.file_name().to_string_lossy().into_owned())
                .filter(|account| is_name(account))
                .collect();
            accounts.sort();
            let deleted = self.delete_unused(accounts, config, projects, &AtomicBool::new(false));
            let mut sweeping = locked(&self.sweeping);
            let again = std::mem::take(&mut sweeping.again);
            if !again || deleted == Deleted::NoAnswer {
                sweeping.is_on = false;
                return;
            }
        }
    }

    /// Deletes those of these items that nothing uses.
    pub fn delete_unused(
        &self,
        accounts: Vec<String>,
        config: &Path,
        projects: &dyn Fn() -> Option<Vec<PathBuf>>,
        stop: &AtomicBool,
    ) -> Deleted {
        let Some(tool) = &self.tool else {
            return Deleted::All;
        };
        let uses = |text: &str, account: &str| text.contains(&format!("'{account}'"));
        // People move servers there.
        let in_projects = |account: &str| {
            let Some(projects) = projects() else {
                return true;
            };
            projects.iter().any(|folder| {
                match std::fs::read_to_string(folder.join(".pi/mcp.json")) {
                    Ok(text) => uses(&text, account),
                    Err(e) => e.kind() != ErrorKind::NotFound,
                }
            })
        };
        let mut result = Deleted::All;
        for account in accounts {
            let known = std::fs::read_to_string(self.notes.join(&account)).ok();
            let is_doubtful = known == Some(Note::Doubtful.text(config));
            let was_used = known.as_ref() == Some(&Note::Used.text(config));
            let is_ours = known.is_none() || is_doubtful || was_used;
            // Before the files are read: what is not here now is in `config` if
            // its server was added.
            if !is_ours || locked(&self.making).contains(&account) {
                continue;
            }
            // Anew for each item: the one before can have waited for the user,
            // who can have moved a server in that time.
            let in_use = match std::fs::read_to_string(config) {
                // Only a file that says all.
                Ok(text) if serde_json::from_str::<serde_json::Value>(&text).is_ok() => Some(text),
                Err(e) if e.kind() == ErrorKind::NotFound => None,
                _ => return Deleted::NotAll,
            };
            let is_used = in_use.as_ref().map(|text| uses(text, &account));
            // If there is no such file, it may come back.
            let may_be_used = is_used.unwrap_or(!is_doubtful) || in_projects(&account);
            let deleted = if may_be_used {
                None
            } else {
                let delete = ["delete-generic-password", "-s", SERVICE, "-a", &account];
                Some(run(tool, &delete, "", stop))
            };
            if let Some(Ok(done)) = &deleted
                && matches!(done.code, Some(0 | ITEM_NOT_FOUND))
            {
                let _ = std::fs::remove_file(self.notes.join(&account));
                continue;
            }
            if is_used.is_some() && !was_used {
                let _ = self.note(&account, Note::Used, config);
            }
            match deleted {
                None => {}
                Some(Ok(_)) => result = Deleted::NotAll,
                // The next one would ask again.
                Some(Err(_)) => return Deleted::NoAnswer,
            }
        }
        result
    }
}

fn command(tool: &Path, account: &str) -> String {
    let tool = tool.display();
    format!("!{tool} find-generic-password -s '{SERVICE}' -a '{account}' -w")
}

/// The tool asks the user to unlock the Keychain, and waits.
fn run(tool: &Path, args: &[&str], input: &str, stop: &AtomicBool) -> Result<Finished, String> {
    let mut cmd = Command::new(tool);
    cmd.args(args).stderr(Stdio::null());
    let needless = || stop.load(Ordering::SeqCst);
    process::run_unless(&mut cmd, input, LIMIT, needless, Arc::new(|| false))
        .map_err(|_| "The Keychain did not answer. Unlock it, and try again.".into())
}

fn locked<T>(what: &Mutex<T>) -> MutexGuard<'_, T> {
    what.lock().unwrap_or_else(|e| e.into_inner())
}

/// Of an item that this has made. Nothing in it is special to a shell.
fn is_name(account: &str) -> bool {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-');
    account.starts_with("mcp.") && account.chars().all(plain)
}

fn random() -> std::io::Result<String> {
    let mut bytes = [0; 6];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_a_keychain_pi_reads_the_key_as_it_is() {
        let keychain = Keychain::new(None, "/no/such".into());
        let mut making = keychain.making(Path::new("/no/such"));
        let mut keep = |secret| making.keep("s", secret, &AtomicBool::new(false));
        // See `resolveConfigValue` in Pi.
        for (secret, kept) in [
            ("abc", "abc"),
            ("a$HOME ${B}", "a$$HOME $${B}"),
            ("!rm x", "$!rm x"),
            ("$!x", "$$!x"),
        ] {
            assert_eq!(keep(secret).unwrap(), kept);
        }
        for odd in ["", "a\nb", "ü"] {
            assert!(keep(odd).is_err());
        }
    }

    #[test]
    fn only_its_own_items_are_found() {
        let tool = Path::new("/usr/bin/security");
        let keychain = Keychain::new(Some(tool.into()), "/no/such".into());
        let own = command(tool, "mcp.a.1");
        let found = keychain.items_in(&format!(
            "\"{own}\" \"!security find-generic-password -s 'Mine' -a 'mcp.b.2' -w\" -a 'mcp.../x' -w"
        ));
        assert_eq!(found, ["mcp.a.1"]);
    }

    #[test]
    fn without_an_answer_the_next_item_is_not_tried() {
        let dir = std::env::temp_dir().join(format!("pi-host-tries-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let keychain = Keychain::new(Some("/no/such".into()), dir.join("notes"));
        let config = dir.join("mcp.json");
        let both = ["mcp.a.1", "mcp.b.2"].map(String::from);
        for account in &both {
            keychain.note(account, Note::Doubtful, &config).unwrap();
        }
        std::fs::write(&config, "{}").unwrap();
        let stop = AtomicBool::new(false);
        let deleted = keychain.delete_unused(both.to_vec(), &config, &|| Some(Vec::new()), &stop);
        assert_eq!(deleted, Deleted::NoAnswer);
        // Also not if somebody else has asked for a sweep in the meantime.
        locked(&keychain.sweeping).again = true;
        let looks = std::cell::Cell::new(0);
        keychain.sweep(&config, &|| {
            looks.set(looks.get() + 1);
            Some(Vec::new())
        });
        assert_eq!(looks.get(), 1);
        // The note says that the first one was tried.
        let notes = both.map(|a| std::fs::read_to_string(dir.join("notes").join(a)).unwrap());
        assert_eq!(notes, [Note::Used, Note::Doubtful].map(|n| n.text(&config)));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn what_changes_while_the_user_is_asked_counts() {
        let dir = host_conformance::scratch_dir();
        let project = dir.join("project");
        std::fs::create_dir_all(project.join(".pi")).unwrap();
        // The user is asked about the first item, until the file "go" is there.
        let tool = dir.join("tool");
        let script = "#!/bin/sh\ncd \"${0%/*}\"\necho \"$5\" >> asked\n\
                      while [ ! -e go ]; do sleep 0.02; done\n";
        host_conformance::write_program(&tool, script);
        let asked = || std::fs::read_to_string(dir.join("asked")).unwrap_or_default();
        let keychain = Keychain::new(Some(tool), dir.join("notes"));
        let config = dir.join("mcp.json");
        let using = "{\"b\": \"'mcp.b.2'\"}";
        std::fs::write(&config, using).unwrap();
        for account in ["mcp.a.1", "mcp.b.2"] {
            keychain.note(account, Note::Used, &config).unwrap();
        }
        let folders = Mutex::new(Vec::new());
        let projects = || Some(locked(&folders).clone());
        std::thread::scope(|scope| {
            let first = scope.spawn(|| keychain.sweep(&config, &projects));
            while asked().is_empty() {
                assert!(!first.is_finished());
                std::thread::sleep(Duration::from_millis(5));
            }
            // The user adds a folder and moves a server there, and a third
            // server is removed. The screen is opened again.
            locked(&folders).push(project.clone());
            std::fs::write(project.join(".pi/mcp.json"), using).unwrap();
            std::fs::write(&config, "{}").unwrap();
            keychain.note("mcp.c.3", Note::Used, &config).unwrap();
            keychain.sweep(&config, &projects);
            std::fs::write(dir.join("go"), "").unwrap();
        });
        assert_eq!(asked(), "mcp.a.1\nmcp.c.3\n");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn nobody_reads_half_a_note() {
        let dir = std::env::temp_dir().join(format!("pi-host-notes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let keychain = Keychain::new(Some("/no/such".into()), dir.clone());
        let config = Path::new("/a/mcp.json");
        let write = || keychain.note("mcp.a.1", Note::Used, config).unwrap();
        write();
        std::thread::scope(|scope| {
            let writers = [(); 2].map(|()| scope.spawn(|| (0..2000).for_each(|_| write())));
            while !writers.iter().all(|w| w.is_finished()) {
                let read = std::fs::read_to_string(dir.join("mcp.a.1")).unwrap();
                assert_eq!(read, Note::Used.text(config));
            }
        });
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_item_goes_when_nothing_uses_it() {
        let dir = std::env::temp_dir().join(format!("pi-host-sweep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let project = dir.join("project");
        std::fs::create_dir_all(project.join(".pi")).unwrap();
        let keychain = Keychain::new(Some("true".into()), dir.join("notes"));
        let (config, other) = (dir.join("mcp.json"), dir.join("other.json"));
        let sweep = |config| {
            keychain.sweep(config, &|| Some(vec![project.clone()]));
            dir.join("notes/mcp.a.1").exists()
        };
        keychain.note("mcp.a.1", Note::Doubtful, &config).unwrap();
        let using = "{\"a\": \"'mcp.a.1'\"}";
        std::fs::write(&other, "{}").unwrap();

        // Its server is being added, or the host died before that, and the next
        // one has another file.
        locked(&keychain.making).insert("mcp.a.1".into());
        assert!(sweep(&config));
        locked(&keychain.making).clear();
        assert!(sweep(&other));
        std::fs::write(&config, using).unwrap();
        assert!(sweep(&config) && sweep(&other));
        // The file is away, or half written.
        std::fs::remove_file(&config).unwrap();
        assert!(sweep(&config));
        std::fs::write(&config, "{").unwrap();
        assert!(sweep(&config));
        // The user has moved the server to a project.
        std::fs::write(&config, "{}").unwrap();
        std::fs::write(project.join(".pi/mcp.json"), using).unwrap();
        assert!(sweep(&config));
        // Pi in the terminal has removed it, but the folders can't be read.
        std::fs::remove_file(project.join(".pi/mcp.json")).unwrap();
        keychain.sweep(&config, &|| None);
        assert!(dir.join("notes/mcp.a.1").exists());
        assert!(!sweep(&config));

        // The file could not be made.
        std::fs::remove_file(&config).unwrap();
        keychain.note("mcp.a.1", Note::Doubtful, &config).unwrap();
        assert!(!sweep(&config));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
