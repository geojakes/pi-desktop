//! What the user has chosen about updates.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use semver::Version;
use serde::{Deserialize, Serialize};

/// How long "Later" is heard.
const LATER: Duration = Duration::from_secs(7 * 24 * 60 * 60);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// Looks for new versions by itself.
    pub check_for_updates: bool,
    /// The version that the user wants to hear of later, and when they said so.
    later: Option<(Version, u64)>,
    #[serde(skip)]
    file: PathBuf,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            check_for_updates: true,
            later: None,
            file: PathBuf::new(),
        }
    }
}

impl Settings {
    pub fn read(home: &Path) -> Self {
        let file = home.join("settings.json");
        let text = std::fs::read(&file).unwrap_or_default();
        let read: Self = serde_json::from_slice(&text).unwrap_or_default();
        Self { file, ..read }
    }

    pub fn save(&self) -> std::io::Result<()> {
        let new = self.file.with_extension("new");
        std::fs::write(&new, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(new, &self.file)
    }

    pub fn later(&mut self, version: &Version, now: SystemTime) {
        self.later = Some((version.clone(), seconds(now)));
    }

    /// Whether to say by itself that there is this version.
    pub fn wants_to_hear_of(&self, version: &Version, now: SystemTime) -> bool {
        self.later.as_ref().is_none_or(|(later, since)| {
            let waited = seconds(now).checked_sub(*since);
            // A clock that was set back does not make it a longer wait.
            version > later || waited.is_none_or(|waited| waited >= LATER.as_secs())
        })
    }
}

fn seconds(time: SystemTime) -> u64 {
    let since = time.duration_since(UNIX_EPOCH);
    since.unwrap_or_default().as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn later_is_a_week_for_one_version() {
        let home = std::env::temp_dir().join(format!("pi-settings-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        let mut settings = Settings::read(&home);
        assert!(settings.check_for_updates);
        let now = SystemTime::now();
        let [old, new] = ["1.1.0", "1.2.0"].map(|v| v.parse().unwrap());
        assert!(settings.wants_to_hear_of(&old, now));
        settings.later(&old, now);
        settings.check_for_updates = false;
        settings.save().unwrap();
        let settings = Settings::read(&home);
        std::fs::remove_dir_all(&home).unwrap();
        assert!(!settings.check_for_updates);
        let day = Duration::from_secs(24 * 60 * 60);
        assert!(!settings.wants_to_hear_of(&old, now + 6 * day));
        assert!(settings.wants_to_hear_of(&old, now + 7 * day));
        assert!(settings.wants_to_hear_of(&new, now));
        assert!(settings.wants_to_hear_of(&old, now - day));
    }
}
