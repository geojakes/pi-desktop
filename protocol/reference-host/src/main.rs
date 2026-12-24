//! `reference-host --socket PATH [--pi-bin PI] [--cwd DIR] [--idle-timeout-ms N]
//!                 [--max-restarts N] [-- PI_ARGS...]`
//!
//! Serves one Pi session over a Unix socket with the session protocol. This
//! command line is also the contract the host conformance suite uses to
//! start any host.

use std::path::PathBuf;
use std::time::Duration;

use reference_host::{Config, Host};

fn main() {
    let mut socket = None;
    let mut pi_bin = std::env::var_os("PI_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| "pi".into());
    let mut cwd = None;
    let mut idle = None;
    let mut max_restarts = 5;
    let mut pi_args = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .unwrap_or_else(|| usage(&format!("{arg} needs a value")))
        };
        match arg.as_str() {
            "--socket" => socket = Some(PathBuf::from(value())),
            "--pi-bin" => pi_bin = value().into(),
            "--cwd" => cwd = Some(PathBuf::from(value())),
            "--idle-timeout-ms" => {
                idle = Some(Duration::from_millis(
                    value()
                        .parse()
                        .unwrap_or_else(|_| usage("bad --idle-timeout-ms")),
                ))
            }
            "--max-restarts" => {
                max_restarts = value()
                    .parse()
                    .unwrap_or_else(|_| usage("bad --max-restarts"))
            }
            "--" => pi_args.extend(args.by_ref()),
            "-h" | "--help" => usage(""),
            other => usage(&format!("unknown option {other}")),
        }
    }
    let socket = socket.unwrap_or_else(|| usage("--socket is required"));
    let mut config = Config::new(socket, pi_bin);
    config.cwd = cwd;
    config.idle_timeout = idle;
    config.max_restarts = max_restarts;
    config.pi_args = pi_args;
    if let Err(e) = Host::new(config).run() {
        eprintln!("reference-host: {e}");
        std::process::exit(1);
    }
}

fn usage(problem: &str) -> ! {
    if !problem.is_empty() {
        eprintln!("reference-host: {problem}");
    }
    eprintln!(
        "usage: reference-host --socket PATH [--pi-bin PI] [--cwd DIR] [--idle-timeout-ms N] [--max-restarts N] [-- PI_ARGS...]"
    );
    std::process::exit(2);
}
