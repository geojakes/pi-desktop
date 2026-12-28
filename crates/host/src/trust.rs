//! Pi's project trust: which folders bring along settings and extensions
//! that Pi loads only with the user's consent. See Pi's `docs/security.md`.
//!
//! In a terminal, Pi asks. In RPC mode it cannot, and skips those files. So
//! pi-host finds out whether there is a question to ask, and the app asks.

use std::path::{Path, PathBuf};

use pi_platform::HOME;
use pi_platform::files::canonical;
use serde_json::Value;

use crate::launch::Env;

/// What Pi gates in a folder's `.pi`.
const GATED: [&str; 8] = [
    "settings.json",
    "mcp.json",
    "extensions",
    "skills",
    "prompts",
    "themes",
    "SYSTEM.md",
    "APPEND_SYSTEM.md",
];

/// The files and folders that Pi would load only if it trusts `folder`,
/// which must be a canonical path.
pub fn gated(folder: &Path, env: &Env) -> Vec<PathBuf> {
    let pi = folder.join(".pi");
    let mut found: Vec<PathBuf> = GATED
        .iter()
        .map(|name| pi.join(name))
        .filter(|p| p.exists())
        .collect();
    // The user's own skills, not a project's.
    // Pi asks for `HOME` first, on Windows too.
    let set = |name: &str| env.get(name).filter(|v| !v.is_empty());
    let own = set("HOME")
        .or_else(|| set(HOME))
        .and_then(|home| canonical(Path::new(home)).ok())
        .map(|home| home.join(".agents/skills"));
    found.extend(
        folder
            .ancestors()
            .map(|dir| dir.join(".agents/skills"))
            .filter(|p| Some(p) != own.as_ref() && p.exists()),
    );
    found
}

/// Whether Pi will decide by itself: the user trusted or refused this folder
/// or one above it in terminal Pi, or has a rule for all folders.
pub fn pi_decides(folder: &Path, env: &Env) -> bool {
    decision(folder, env).is_some()
}

/// Whether Pi will load what the folder brings along, if the user has not
/// answered in the app.
pub fn pi_trusts(folder: &Path, env: &Env) -> bool {
    decision(folder, env) == Some(true)
}

fn decision(folder: &Path, env: &Env) -> Option<bool> {
    let agent = agent_dir(env)?;
    let read = |name: &str| -> Option<Value> {
        let text = std::fs::read_to_string(agent.join(name)).ok()?;
        serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()
    };
    let saved = read("trust.json").and_then(|trust| {
        let mut dirs = folder.ancestors().filter_map(Path::to_str);
        dirs.find_map(|dir| {
            if !cfg!(windows) {
                return trust.get(dir)?.as_bool();
            }
            // There, as for Pi, `c:\a` and `C:\A` are one folder.
            let is_dir = |name: &str| name.to_lowercase() == dir.to_lowercase();
            let mut all = trust.as_object()?.iter();
            all.find_map(|(name, trusted)| trusted.as_bool().filter(|_| is_dir(name)))
        })
    });
    saved.or_else(
        || match read("settings.json")?["defaultProjectTrust"].as_str() {
            Some("always") => Some(true),
            Some("never") => Some(false),
            _ => None,
        },
    )
}

/// Where Pi keeps the user's settings and sign-ins.
pub fn agent_dir(env: &Env) -> Option<PathBuf> {
    let home = env.get(HOME).map(PathBuf::from);
    match env.get("PI_CODING_AGENT_DIR").filter(|d| !d.is_empty()) {
        Some(dir) => match dir.strip_prefix('~') {
            Some(rest) => Some(home?.join(rest.trim_start_matches(std::path::is_separator))),
            None => Some(dir.into()),
        },
        None => Some(home?.join(".pi/agent")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn asks_only_when_there_is_something_to_decide() {
        let root = std::env::temp_dir().join(format!("pi-host-trust-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("home/.agents/skills")).unwrap();
        fs::create_dir_all(root.join("home/code/app/.pi")).unwrap();
        let root = canonical(&root).unwrap();
        let home = root.join("home");
        let app = home.join("code/app");
        let mut env = Env::from([(HOME.to_owned(), home.display().to_string())]);

        // An empty .pi, and the user's own skills.
        assert_eq!(gated(&app, &env), Vec::<PathBuf>::new());
        fs::write(app.join(".pi/settings.json"), "{}").unwrap();
        fs::create_dir_all(home.join("code/.agents/skills")).unwrap();
        let expected = [
            app.join(".pi/settings.json"),
            home.join("code/.agents/skills"),
        ];
        assert_eq!(gated(&app, &env), expected);
        assert!(!pi_decides(&app, &env));

        // An answer given in terminal Pi for a folder above.
        let agent = home.join(".pi/agent");
        fs::create_dir_all(&agent).unwrap();
        let trust = |dir: &Path, value: &str| {
            fs::write(
                agent.join("trust.json"),
                // With the backslashes of Windows written as JSON has them.
                format!("{{{:?}: {value}}}", dir.to_str().unwrap()),
            )
            .unwrap()
        };
        trust(&home.join("code"), "null");
        assert!(!pi_decides(&app, &env));
        trust(&home.join("code"), "false");
        assert!(pi_decides(&app, &env) && !pi_trusts(&app, &env));
        trust(&home.join("code"), "true");
        assert!(pi_trusts(&app, &env));
        trust(&home.join("co"), "true");
        assert!(!pi_decides(&app, &env) && !pi_trusts(&app, &env));

        // A rule for all folders, in an agent folder of the user's choice.
        env.insert("PI_CODING_AGENT_DIR".into(), "~/agent".into());
        fs::create_dir_all(home.join("agent")).unwrap();
        for (rule, decides) in [("ask", false), ("never", true), ("always", true)] {
            let text = format!("{{\"defaultProjectTrust\": \"{rule}\"}}");
            fs::write(home.join("agent/settings.json"), text).unwrap();
            assert_eq!(pi_decides(&app, &env), decides, "{rule}");
            assert_eq!(pi_trusts(&app, &env), rule == "always");
        }
        fs::remove_dir_all(root).unwrap();
    }
}
