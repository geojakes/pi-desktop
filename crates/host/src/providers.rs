//! The model providers of the user's Pi, for `GET /providers/live`.
//!
//! What happens here happens in a Pi of its own, in the extension
//! `assets/providers.ts`: it uses Pi's code to list the providers and to
//! change its `auth.json`. That Pi lives as long as the client's connection.
//! The messages can contain an API key, so none of them is logged.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use nix::unistd::Pid;
use pi_session_protocol::{self as proto, ProvidersClientMessage, ProvidersHostMessage};
use pi_session_wire::{Receiver, Sender};
use serde_json::{Value, json};

use crate::launch::Found;
use crate::process;

/// The name of the extension's command and status. The same is in
/// `assets/providers.ts`.
const CHANNEL: &str = "pi-host:providers";
/// Where the extension finds the tool for the Keychain.
const SECURITY_TOOL: &str = "PI_HOST_SECURITY_TOOL";
/// How long Pi may take to finish what it is saving when the client has gone.
/// Pi itself waits up to 30 seconds for another Pi to let go of `auth.json`.
const STOP_GRACE: Duration = Duration::from_secs(40);

pub struct Providers {
    pub extension: PathBuf,
    /// An empty folder, so that no project's settings are loaded.
    pub folder: PathBuf,
    /// The `security` tool of macOS, if there is one to keep keys with.
    pub security_tool: Option<PathBuf>,
}

impl Providers {
    fn command(&self, pi: &Found) -> Result<Command, String> {
        if let Some(problem) = pi.problem() {
            return Err(problem);
        }
        let mut cmd = Command::new(pi.pi.clone()?);
        // Without extensions, skills and all else that this does not need.
        cmd.args(["--mode", "rpc", "--no-session", "--no-approve"])
            .args(["-ne", "-ns", "-np", "-nc", "-nt", "--no-themes", "--no-mcp"])
            .arg("-e")
            .arg(&self.extension)
            .current_dir(&self.folder)
            .env_clear()
            .envs(&pi.env)
            .env_remove(SECURITY_TOOL);
        if let Some(tool) = &self.security_tool {
            cmd.env(SECURITY_TOOL, tool);
        }
        process::with_umask(&mut cmd, pi.umask);
        Ok(cmd)
    }

    /// Serves one client until it has gone. `changed` is called whenever a
    /// provider may have been connected or disconnected, before the client
    /// hears of it.
    pub fn serve(
        &self,
        pi: &Found,
        mut client: Receiver,
        mut to_client: Sender,
        changed: impl Fn() + Send + 'static,
    ) -> std::io::Result<()> {
        let started = self.command(pi).and_then(|mut cmd| {
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .process_group(0)
                .spawn()
                .map_err(|e| format!("Pi could not start: {e}"))
        });
        let mut pi = match started {
            Ok(pi) => pi,
            Err(message) => {
                to_client.send([&*failed(&message)])?;
                to_client.close();
                return Ok(());
            }
        };
        let mut to_pi = pi.stdin.take().expect("piped");
        let from_pi = pi.stdout.take().expect("piped");
        let closer = to_client.closer()?;
        let leaving = Arc::new(AtomicBool::new(false));
        let left = leaving.clone();
        let relay = thread::spawn(move || {
            let mut listed = false;
            for line in BufReader::new(from_pi).split(b'\n').map_while(Result::ok) {
                let Some(message) = message(&line) else {
                    continue;
                };
                use ProvidersHostMessage as Said;
                let news = match message {
                    // The first one is how things were.
                    Said::ListMessage(_) => std::mem::replace(&mut listed, true),
                    Said::ConnectedMessage(_) | Said::DisconnectedMessage(_) => true,
                    _ => false,
                };
                if news {
                    changed();
                }
                // Read to the end even if nobody listens: Pi is not to wait.
                let _ = to_client.send([&*proto::encode(&message)]);
            }
            if !left.load(Ordering::SeqCst) {
                let _ = to_client.send([&*failed("Pi stopped unexpectedly.")]);
            }
            closer.close();
        });

        let mut give = |message: &Value| -> std::io::Result<()> {
            let command = json!({"type": "prompt", "message": format!("/{CHANNEL} {message}")});
            to_pi.write_all(format!("{command}\n").as_bytes())
        };
        let mut result = give(&json!({"watch": true}));
        while result.is_ok() {
            result = match client.receive() {
                Ok(Some(line)) => match proto::decode::<ProvidersClientMessage>(&line) {
                    Ok(message) => give(&json!(message)),
                    // Without the message, or what serde says about it.
                    Err(_) => Err(std::io::Error::other("not a message about providers")),
                },
                Ok(None) => break,
                Err(e) => Err(e),
            };
        }
        leaving.store(true, Ordering::SeqCst);
        // Pi stops when this closes, once it has saved what it is saving.
        drop(to_pi);
        wait(&mut pi);
        let _ = relay.join();
        result
    }
}

fn failed(message: &str) -> String {
    json!({"failed": {"message": message}}).to_string()
}

/// What the extension says in a line of Pi's output.
fn message(line: &[u8]) -> Option<ProvidersHostMessage> {
    let record: Value = serde_json::from_slice(line).ok()?;
    if record["statusKey"] != CHANNEL {
        return None;
    }
    let message = proto::decode(record["statusText"].as_str()?);
    if message.is_err() {
        pi_session_wire::log!("pi-host: the providers extension sent something unknown");
    }
    message.ok()
}

fn wait(pi: &mut Child) {
    let group = Pid::from_raw(pi.id() as i32);
    let deadline = Instant::now() + STOP_GRACE;
    while let Ok(None) = pi.try_wait() {
        if Instant::now() >= deadline {
            process::kill_tree(group);
            let _ = pi.wait();
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_extension_uses_the_names_that_the_host_knows() {
        let extension = include_str!("../assets/providers.ts");
        assert!(extension.contains(&format!("const CHANNEL = \"{CHANNEL}\";")));
        assert!(extension.contains(&format!("process.env.{SECURITY_TOOL}")));
    }
}
