//! Keys for MCP servers in the macOS Keychain. Pi's `mcp.json` has the
//! command that reads each one, with the system's own tool, so Pi in the
//! terminal works without the app. `assets/providers.ts` does the same for
//! the model providers.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use crate::process;

const SERVICE: &str = "Pi Desktop";
/// The user may have to unlock the Keychain first.
const LIMIT: Duration = Duration::from_secs(60);
const ITEM_NOT_FOUND: i32 = 44;

pub struct Keychain {
    /// Elsewhere than on macOS there is none, and Pi's file has the keys.
    pub tool: Option<PathBuf>,
    /// A file here for each item that this has made, with its [`Note`].
    pub notes: PathBuf,
    /// Held from before an item is made until `mcp.json` has it.
    pub changing: Mutex<()>,
}

/// What is known of an item. After it comes the `mcp.json` that the item is for.
#[derive(Clone, Copy, PartialEq)]
enum Note {
    /// It is being made or taken out.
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

impl Keychain {
    pub fn lock(&self) -> MutexGuard<'_, ()> {
        self.changing.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Returns what goes into `config` for the secret. [`Keychain::sweep`] has
    /// to follow, once the file is written or not.
    pub fn keep(&self, config: &Path, server: &str, secret: &str) -> Result<String, String> {
        // The tool shows any other as hex.
        if secret.is_empty() || !secret.chars().all(|c| matches!(c, ' '..='~')) {
            return Err("A key can have only letters, digits and signs in it.".into());
        }
        let Some(tool) = &self.tool else {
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
        self.note(&account, Note::Doubtful, config)
            .map_err(|e| e.to_string())?;
        let hex: String = secret.bytes().map(|b| format!("{b:02x}")).collect();
        // On stdin, because every program can see the arguments of others.
        let line = format!(
            "add-generic-password -s \"{SERVICE}\" -a \"{account}\" \
             -l \"{SERVICE}: MCP {server}\" -X {hex}\n"
        );
        if line.len() > 4000 {
            return Err("This key is too long.".into());
        }
        let mut adding = Command::new(tool)
            .arg("-i")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("The Keychain cannot be used: {e}"))?;
        let _ = adding
            .stdin
            .take()
            .expect("piped")
            .write_all(line.as_bytes());
        let _ = adding.wait();
        // The tool does not say whether that worked. This is what Pi will do.
        let mut find = Command::new(tool);
        find.args(["find-generic-password", "-s", SERVICE, "-a", &account, "-w"]);
        let found = process::run(find.stderr(Stdio::null()), LIMIT)?;
        if found.stdout.trim_end_matches('\n') != secret {
            return Err("The key could not be saved in the Keychain. Is it locked?".into());
        }
        Ok(self.command(tool, &account))
    }

    fn command(&self, tool: &Path, account: &str) -> String {
        let tool = tool.display();
        format!("!{tool} find-generic-password -s '{SERVICE}' -a '{account}' -w")
    }

    /// Notes the items that this text of `config` uses, before they are taken
    /// out of it.
    pub fn doubt_all(&self, config: &Path, text: &str) {
        for part in text.split(" -a 'mcp.").skip(1) {
            let Some((rest, _)) = part.split_once("' -w") else {
                continue;
            };
            let account = format!("mcp.{rest}");
            if let Some(tool) = &self.tool
                && is_name(&account)
                && text.contains(&self.command(tool, &account))
            {
                let _ = self.note(&account, Note::Doubtful, config);
            }
        }
    }

    fn note(&self, account: &str, note: Note, config: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.notes)?;
        std::fs::write(self.notes.join(account), note.text(config))
    }

    /// Deletes the items for `config` that it does not use, also because Pi in
    /// the terminal has removed their server. If there is no such file, it may
    /// come back, so what it has used stays. What cannot be deleted is tried
    /// again the next time. False if something is left.
    pub fn sweep(&self, config: &Path) -> bool {
        let Some(tool) = &self.tool else { return true };
        let Ok(noted) = std::fs::read_dir(&self.notes) else {
            return true;
        };
        let in_use = match std::fs::read_to_string(config) {
            // Only a file that says all.
            Ok(text) if serde_json::from_str::<serde_json::Value>(&text).is_ok() => Some(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            _ => return false,
        };
        let mut all_gone = true;
        for note in noted.flatten() {
            let account = note.file_name().to_string_lossy().into_owned();
            if !is_name(&account) {
                continue;
            }
            let known = std::fs::read_to_string(note.path()).unwrap_or_default();
            let was_used = known == Note::Used.text(config);
            if !was_used && known != Note::Doubtful.text(config) {
                // For another file.
                continue;
            }
            let is_used = in_use.as_ref().map(|t| t.contains(&format!("'{account}'")));
            if is_used == Some(true) {
                if !was_used {
                    let _ = self.note(&account, Note::Used, config);
                }
                continue;
            }
            if is_used.is_some() || !was_used {
                let mut delete = Command::new(tool);
                delete.args(["delete-generic-password", "-s", SERVICE, "-a", &account]);
                let deleted = process::run(delete.stderr(Stdio::null()), LIMIT);
                let code = deleted.ok().and_then(|d| d.code);
                if !matches!(code, Some(0 | ITEM_NOT_FOUND)) {
                    all_gone = false;
                    continue;
                }
                let _ = std::fs::remove_file(note.path());
            }
        }
        all_gone
    }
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
        let keychain = Keychain {
            tool: None,
            notes: "/no/such".into(),
            changing: Mutex::new(()),
        };
        let config = Path::new("/no/such");
        // See `resolveConfigValue` in Pi.
        for (secret, kept) in [
            ("abc", "abc"),
            ("a$HOME ${B}", "a$$HOME $${B}"),
            ("!rm x", "$!rm x"),
            ("$!x", "$$!x"),
        ] {
            assert_eq!(keychain.keep(config, "s", secret).unwrap(), kept);
        }
        for odd in ["", "a\nb", "ü"] {
            assert!(keychain.keep(config, "s", odd).is_err());
        }
        assert!(keychain.sweep(config));
    }

    #[test]
    fn only_its_own_items_are_noted() {
        let dir = std::env::temp_dir().join(format!("pi-host-keychain-{}", std::process::id()));
        let keychain = Keychain {
            tool: Some("/usr/bin/security".into()),
            notes: dir.clone(),
            changing: Mutex::new(()),
        };
        let own = keychain.command(Path::new("/usr/bin/security"), "mcp.a.1");
        keychain.doubt_all(Path::new("/a"), &format!(
            "\"{own}\" \"!security find-generic-password -s 'Mine' -a 'mcp.b.2' -w\" -a 'mcp.../x' -w"
        ));
        let noted = std::fs::read_dir(&dir).unwrap().flatten();
        let noted: Vec<_> = noted.map(|n| n.file_name()).collect();
        assert_eq!(noted, ["mcp.a.1"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_item_goes_when_its_own_file_does_not_use_it() {
        let dir = std::env::temp_dir().join(format!("pi-host-sweep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let keychain = Keychain {
            tool: Some("true".into()),
            notes: dir.join("notes"),
            changing: Mutex::new(()),
        };
        let (config, other) = (dir.join("mcp.json"), dir.join("other.json"));
        let is_noted = || dir.join("notes/mcp.a.1").exists();
        keychain.note("mcp.a.1", Note::Doubtful, &config).unwrap();
        let using = "{\"a\": \"'mcp.a.1'\"}";
        std::fs::write(&other, "{}").unwrap();

        // The host died before the sweep, and the next one has another file.
        assert!(keychain.sweep(&other) && is_noted());
        std::fs::write(&config, using).unwrap();
        assert!(keychain.sweep(&config) && is_noted());
        assert!(keychain.sweep(&other) && is_noted());
        // The file is away, or half written.
        std::fs::remove_file(&config).unwrap();
        assert!(keychain.sweep(&config) && is_noted());
        std::fs::write(&config, "{").unwrap();
        assert!(!keychain.sweep(&config) && is_noted());
        // The server was removed in the terminal.
        std::fs::write(&config, "{}").unwrap();
        assert!(keychain.sweep(&config) && !is_noted());

        // The file could not be made.
        std::fs::remove_file(&config).unwrap();
        keychain.note("mcp.a.1", Note::Doubtful, &config).unwrap();
        assert!(keychain.sweep(&config) && !is_noted());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
