//! The note about the newest version, and its archive.

use std::collections::BTreeMap;
use std::env::consts::ARCH;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use ring::digest;
use ring::signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use semver::Version;
use serde::{Deserialize, Serialize};

use crate::bundle::Staged;

/// The note is a few hundred bytes.
const MAX_NOTE: u64 = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Feed {
    pub url: String,
    /// An Ed25519 public key, base64.
    pub key: String,
}

impl Feed {
    /// Of this build, if it was made to update itself.
    pub fn of_this_build() -> Option<Self> {
        let key = option_env!("PI_DESKTOP_UPDATE_KEY").filter(|key| !key.is_empty())?;
        let url = option_env!("PI_DESKTOP_UPDATE_FEED").filter(|url| !url.is_empty());
        let releases = concat!(
            env!("CARGO_PKG_REPOSITORY"),
            "/releases/latest/download/update.json"
        );
        Some(Self {
            url: url.unwrap_or(releases).to_owned(),
            key: key.to_owned(),
        })
    }

    /// Only a feed on this computer, for tests, may do without TLS.
    fn protocols(&self) -> &'static str {
        if self.url.starts_with("http://127.0.0.1:") {
            "=http"
        } else {
            "=https"
        }
    }
}

/// What the signed note says.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Release {
    pub version: Version,
    /// What is new, for people to read.
    pub notes: String,
    /// The oldest macOS that it runs on, such as `15.0`.
    pub minimum_system: String,
    /// By the name that Rust has for a kind of processor, such as `aarch64`.
    pub archives: BTreeMap<String, Archive>,
}

/// A `tar.gz` with the app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Archive {
    pub url: String,
    pub size: u64,
    /// In hexadecimal digits.
    pub sha256: String,
}

/// The note as it is published. The signature is over the text as it stands,
/// so that nobody has to agree on how to write JSON.
#[derive(Serialize, Deserialize)]
struct Envelope {
    release: String,
    signature: String,
}

/// The newer version, if there is one. `system` is the version of macOS.
pub fn check(feed: &Feed, current: &Version, system: &str) -> Result<Option<Release>, String> {
    let note = fetch(feed)?;
    let release = open(&note, &feed.key)?;
    // Whoever controls the feed can offer an old, signed note again.
    if release.version <= *current {
        return Ok(None);
    }
    if parts(system) < parts(&release.minimum_system) {
        return Err(format!(
            "Pi Desktop {} is available, but it needs macOS {}. This Mac has {system}.",
            release.version, release.minimum_system
        ));
    }
    if !release.archives.contains_key(ARCH) {
        return Err(format!(
            "Pi Desktop {} is available, but not for this kind of Mac.",
            release.version
        ));
    }
    Ok(Some(release))
}

fn parts(system: &str) -> Vec<u32> {
    let mut parts: Vec<u32> = system.split('.').map_while(|p| p.parse().ok()).collect();
    parts.resize(3, 0);
    parts
}

/// The release that a published note is about, if `key` belongs to its
/// signature.
pub fn open(note: &[u8], key: &str) -> Result<Release, String> {
    let strange = |_| "The answer about new versions cannot be read.".to_owned();
    let envelope: Envelope = serde_json::from_slice(note).map_err(strange)?;
    let forged = || "The note about a new version is not signed by Pi Desktop.".to_owned();
    let key = BASE64.decode(key).map_err(|_| forged())?;
    let signature = BASE64.decode(&envelope.signature).map_err(|_| forged())?;
    UnparsedPublicKey::new(&ED25519, key)
        .verify(envelope.release.as_bytes(), &signature)
        .map_err(|_| forged())?;
    serde_json::from_str(&envelope.release).map_err(strange)
}

/// The published form of a note, for tests. `scripts/update-note.mjs` makes
/// the real one, without the code of any dependency beside the key.
pub fn sign(release: &Release, private_key: &str) -> Result<String, String> {
    let key = BASE64
        .decode(private_key.trim())
        .map_err(|_| "the key is not base64")?;
    let key = Ed25519KeyPair::from_pkcs8(&key).map_err(|e| format!("the key: {e}"))?;
    let release = serde_json::to_string(release).map_err(|e| e.to_string())?;
    let signature = BASE64.encode(key.sign(release.as_bytes()));
    serde_json::to_string(&Envelope { release, signature }).map_err(|e| e.to_string())
}

/// A new private key and its public one, both base64. For tests, too.
pub fn make_key() -> Result<(String, String), String> {
    let failed = |_| "no key could be made".to_owned();
    let random = ring::rand::SystemRandom::new();
    let private = Ed25519KeyPair::generate_pkcs8(&random).map_err(failed)?;
    let pair = Ed25519KeyPair::from_pkcs8(private.as_ref()).map_err(|e| e.to_string())?;
    let public = pair.public_key().as_ref();
    Ok((BASE64.encode(private), BASE64.encode(public)))
}

fn curl(feed: &Feed, url: &str, most: u64) -> Command {
    let mut cmd = Command::new("curl");
    // -q: not with the user's own settings, which could add headers.
    cmd.args(["-q", "--silent", "--show-error", "--fail", "--location"])
        .args(["--proto", feed.protocols()])
        .args(["--max-redirs", "5", "--connect-timeout", "20"])
        // Slower than this for a minute is as good as nothing.
        .args(["--speed-limit", "1000", "--speed-time", "60"])
        .args(["--max-filesize", &most.to_string()])
        .args(["--user-agent", "Pi Desktop"])
        .args(["--", url])
        .stdin(Stdio::null())
        .stderr(Stdio::piped());
    cmd
}

fn fetch(feed: &Feed) -> Result<Vec<u8>, String> {
    let out = curl(feed, &feed.url, MAX_NOTE).output();
    let out = out.map_err(|e| format!("curl: {e}"))?;
    if !out.status.success() {
        return Err(no_answer(&out.stderr));
    }
    if out.stdout.len() as u64 > MAX_NOTE {
        return Err("The answer about new versions is too long.".into());
    }
    Ok(out.stdout)
}

fn no_answer(said: &[u8]) -> String {
    let said = String::from_utf8_lossy(said);
    let said = said.trim().trim_start_matches("curl: ");
    format!("New versions could not be looked up. {said}")
}

/// Gets the archive, checks it and unpacks it in `dir`, which it empties.
/// `app` is the one that is to be replaced.
pub fn download(feed: &Feed, release: &Release, dir: &Path, app: &Path) -> Result<Staged, String> {
    let at = |e: std::io::Error| format!("{}: {e}", dir.display());
    clear(dir).map_err(at)?;
    fs::create_dir_all(dir).map_err(at)?;
    let about = release.archives.get(ARCH);
    let about = about.ok_or("There is no archive for this kind of Mac.")?;
    let archive = dir.join("app.tar.gz");
    let mut get = curl(feed, &about.url, about.size);
    let to = File::create(&archive).map_err(at)?;
    let got = get.stdout(to).output().map_err(|e| format!("curl: {e}"))?;
    if !got.status.success() {
        let said = String::from_utf8_lossy(&got.stderr);
        let said = said.trim().trim_start_matches("curl: ");
        return Err(format!("The download did not finish. {said}"));
    }
    if hash(&archive).map_err(at)? != about.sha256.to_ascii_lowercase() {
        return Err("The download is not what Pi Desktop has signed. It was not installed.".into());
    }
    let staged = Staged::unpack(&archive, &dir.join("new"), release, app)?;
    let _ = fs::remove_file(archive);
    Ok(staged)
}

/// Removes what an earlier download has left.
fn clear(dir: &Path) -> std::io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// SHA-256, in hexadecimal digits.
fn hash(file: &Path) -> std::io::Result<String> {
    let mut file = File::open(file)?;
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut buffer = vec![0; 1 << 16];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    let digits = hash.finish();
    Ok(digits.as_ref().iter().map(|b| format!("{b:02x}")).collect())
}

impl Archive {
    pub fn of(file: &Path, url: String) -> std::io::Result<Self> {
        Ok(Self {
            url,
            size: file.metadata()?.len(),
            sha256: hash(file)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release() -> Release {
        Release {
            version: "1.1.0".parse().unwrap(),
            notes: "New \"things\"\n".into(),
            minimum_system: "15.0".into(),
            archives: BTreeMap::from([(
                "aarch64".into(),
                Archive {
                    url: "https://example.com/a".into(),
                    size: 1,
                    sha256: "00".into(),
                },
            )]),
        }
    }

    #[test]
    fn only_a_note_with_our_signature_is_read() {
        let (private, public) = make_key().unwrap();
        let note = sign(&release(), &private).unwrap();
        assert_eq!(open(note.as_bytes(), &public), Ok(release()));
        let changed = note.replace("example.com", "example.org");
        assert_ne!(changed, note);
        for (note, key) in [
            (&changed, &public),
            (&note, &make_key().unwrap().1),
            (&note, &String::new()),
        ] {
            assert!(open(note.as_bytes(), key).unwrap_err().contains("signed"));
        }
        assert!(open(b"<html>", &public).is_err());
        assert!(open(br#"{"release":"{}","signature":""}"#, &public).is_err());
    }

    #[test]
    fn versions_of_macos_are_compared_as_numbers() {
        assert!(parts("9.10") < parts("15"));
        assert!(parts("15.0.0") == parts("15"));
        assert!(parts("26.1") > parts("15.6.1"));
    }
}
