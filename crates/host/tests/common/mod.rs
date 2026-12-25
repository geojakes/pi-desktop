use host_conformance::{Harness, HostUnderTest};

/// pi-host with Fake Pi. Each run keeps its journal in its own folder, which
/// is also where the host starts.
pub fn harness(extra: &[&str]) -> Harness {
    let args = ["session", "--journal", "journal.db"].iter().chain(extra);
    Harness {
        host: HostUnderTest {
            program: env!("CARGO_BIN_EXE_pi-host").into(),
            args: args.map(|a| a.to_string()).collect(),
            api: false,
        },
        fake_pi: fake_pi::binary_path().expect("Fake Pi builds"),
    }
}

/// pi-host with all of a user's sessions, reached through the session API.
#[allow(dead_code)]
pub fn api_harness() -> Harness {
    let mut h = harness(&[]);
    h.host.args = ["serve", "--home", "home"].map(Into::into).to_vec();
    h.host.api = true;
    h
}
