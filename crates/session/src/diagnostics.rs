//! What a user can send with a bug report.

use std::path::Path;

use pi_session_protocol::{HostInfo, PiCheck, SessionInfo, Status};

/// How many of the latest lines of each log.
const LINES: usize = 30;

/// Versions and recent errors. No keys, prompts, replies or file contents:
/// the logs do not hold any, and lines that this program and pi-host did not
/// write are left out.
pub struct Diagnostics {
    pub app: String,
    pub system: String,
    pub host: Option<HostInfo>,
    pub pi: Option<PiCheck>,
    pub sessions: Vec<SessionInfo>,
}

impl Diagnostics {
    /// `logs` are the paths of the logs. `user` is the user's home folder,
    /// whose name can be theirs.
    pub fn text(&self, logs: &[&Path], user: &Path) -> String {
        let none = || "does not answer".to_owned();
        let host = self.host.as_ref();
        let host = host.map_or_else(none, |h| format!("{}, build {}", h.host, h.build));
        let pi = self.pi.as_ref().map_or_else(none, |pi| {
            let version = pi.version.as_deref().unwrap_or("not known");
            let problem = pi.problem.as_deref().unwrap_or("works");
            format!("{version}, {problem}")
        });
        let count = |status| self.sessions.iter().filter(|s| s.status == status).count();
        let mut text = format!(
            "Pi Desktop: {}\nSystem: {}\npi-host: {host}\nPi: {pi}\n\
             Sessions: {} ({} at work, {} failed)\n",
            self.app,
            self.system,
            self.sessions.len(),
            count(Status::Working),
            count(Status::Failed),
        );
        for log in logs {
            let content = std::fs::read(log).unwrap_or_default();
            let content = String::from_utf8_lossy(&content);
            let ours = |l: &&str| l.starts_with("pi-host: ") || l.starts_with("pi-desktop: ");
            let lines: Vec<_> = content.lines().filter(ours).collect();
            let name = log.file_name().unwrap_or_default().display();
            text += &format!("\n{name}:\n");
            for line in &lines[lines.len().saturating_sub(LINES)..] {
                text += &format!("{line}\n");
            }
        }
        match user.to_str().filter(|user| user.len() > 1) {
            Some(user) => text.replace(user, "~"),
            None => text,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_holds_versions_and_our_own_errors() {
        let dir = std::env::temp_dir().join(format!("pi-diagnostics-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (app, host) = (dir.join("app.log"), dir.join("host.log"));
        std::fs::write(&app, "somebody else: my prompt\n").unwrap();
        let old = "pi-host: old\n".repeat(LINES);
        let new = "sk-key\npi: a reply\npi-host: /Users/ann/x is not there\n";
        std::fs::write(&host, old + new).unwrap();
        let read = |json| serde_json::from_value(json).unwrap();
        let session = serde_json::from_value(serde_json::json!({
            "id": "s", "title": "a prompt", "workspace": {"folder": "/Users/ann/secret"},
            "status": "working", "needsInput": false, "archived": false,
            "createdAt": 1, "updatedAt": 1
        }));
        let diagnostics = Diagnostics {
            app: "1.0.0".into(),
            system: "macOS 26.1".into(),
            host: None,
            pi: Some(read(serde_json::json!({
                "ok": true, "version": "1.10.0", "supported": {"from": "1.10", "before": "2"}
            }))),
            sessions: vec![session.unwrap()],
        };
        let text = diagnostics.text(&[&app, &host], Path::new("/Users/ann"));
        std::fs::remove_dir_all(&dir).unwrap();
        let head = "Pi Desktop: 1.0.0\nSystem: macOS 26.1\npi-host: does not answer\n\
                    Pi: 1.10.0, works\nSessions: 1 (1 at work, 0 failed)\n\napp.log:\n\nhost.log:\n";
        let old = "pi-host: old\n".repeat(LINES - 1);
        assert_eq!(text, format!("{head}{old}pi-host: ~/x is not there\n"));
    }
}
