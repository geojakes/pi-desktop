//! `host-conformance --fake-pi FAKE_PI [--api] [--only TEXT] -- HOST [HOST_ARGS...]`
//!
//! Runs the host conformance suite against any host program that follows the
//! command line contract in the crate docs. Exits with 1 if a case fails.
//! Set CONFORMANCE_HOST_LOGS=1 to see the host's stderr.

use std::path::PathBuf;

use host_conformance::{Harness, HostUnderTest, run_all};

fn main() {
    let mut fake_pi = None;
    let mut only = None;
    let mut api = false;
    let mut host = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--fake-pi" => fake_pi = args.next().map(PathBuf::from),
            "--api" => api = true,
            "--only" => only = args.next(),
            "--" => host.extend(args.by_ref()),
            other => {
                eprintln!("unknown option {other}");
                std::process::exit(2);
            }
        }
    }
    let (Some(fake_pi), Some(program)) = (fake_pi, host.first().cloned()) else {
        eprintln!(
            "usage: host-conformance --fake-pi FAKE_PI [--api] [--only TEXT] -- HOST [HOST_ARGS...]"
        );
        std::process::exit(2);
    };
    // Hosts start in a scratch folder, so relative paths are resolved here.
    let absolute = |p: PathBuf| {
        if p.components().count() > 1 {
            std::fs::canonicalize(&p).unwrap_or(p)
        } else {
            p
        }
    };
    let harness = Harness {
        host: HostUnderTest {
            program: absolute(program.into()),
            args: host[1..].to_vec(),
            api,
        },
        fake_pi: absolute(fake_pi),
    };
    let failed = run_all(&harness, only.as_deref());
    if !failed.is_empty() {
        eprintln!("{} case(s) failed: {}", failed.len(), failed.join(", "));
        std::process::exit(1);
    }
}
