//! What happens when the user deletes the app: it has no uninstaller, and
//! macOS would start its host again at every login.

use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::manager::Manager;

/// How often the host looks whether the app is still there.
pub const LOOK: Duration = Duration::from_secs(60);

/// What `pi-host start` leaves for the host that it starts.
#[derive(Serialize, Deserialize)]
struct Installed {
    /// The pi-host inside the app.
    program: PathBuf,
    /// The file that has launchd start the host.
    launch_agent: Option<PathBuf>,
}

fn note_path(home: &Path) -> PathBuf {
    home.join("installed.json")
}

pub fn note(home: &Path, program: &Path, launch_agent: Option<PathBuf>) -> std::io::Result<()> {
    let note = Installed {
        program: program.to_owned(),
        launch_agent,
    };
    let (path, new) = (note_path(home), home.join("installed.new"));
    std::fs::write(&new, serde_json::to_vec(&note)?)?;
    std::fs::rename(new, path)
}

/// Returns when the app has gone, nobody is connected and no session is
/// busy. The host is then to end, and is not started again.
pub fn wait(manager: &Manager, home: &Path, look: Duration) {
    let read = || -> Option<Installed> {
        let note = std::fs::read(note_path(home)).ok()?;
        serde_json::from_slice(&note).ok()
    };
    // An update takes the app away for a moment.
    let mut missing = false;
    loop {
        thread::sleep(look);
        let gone = read().filter(|note| matches!(note.program.try_exists(), Ok(false)));
        let was_missing = std::mem::replace(&mut missing, gone.is_some());
        let Some(note) = gone.filter(|_| was_missing) else {
            continue;
        };
        if manager.has_clients() || !manager.retire() {
            continue;
        }
        eprintln!("pi-host: the app has been removed, so this ends");
        if let Some(file) = note.launch_agent {
            let _ = std::fs::remove_file(file);
        }
        return;
    }
}
