//! Runs the host conformance suite against the reference host, one test per
//! case, with Fake Pi in place of Pi.

use std::path::PathBuf;

use host_conformance::{Harness, HostUnderTest};

fn harness() -> Harness {
    Harness {
        host: HostUnderTest {
            program: PathBuf::from(env!("CARGO_BIN_EXE_reference-host")),
            args: Vec::new(),
            api: false,
        },
        fake_pi: fake_pi(),
    }
}

fn fake_pi() -> PathBuf {
    fake_pi::binary_path()
        .expect("fake-pi not found: run `cargo build -p fake-pi`, or set FAKE_PI_BIN")
}

host_conformance::conformance_tests!(harness());
