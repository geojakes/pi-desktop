//! Client for Pi's RPC mode.
//!
//! Pi (<https://pi.dev>) is a Node.js program. This crate starts
//! `pi --mode rpc` as a child process and talks to it over JSON lines on
//! stdin and stdout, as described in Pi's `docs/rpc.md`:
//!
//! - [`PiProcess`] starts Pi, writes [`Command`]s and delivers every record
//!   Pi writes as an [`Incoming`] value to a callback, on a reader thread.
//! - [`Transcript`] turns the event stream into a list of chat items a UI
//!   can draw: user prompts, streamed assistant text, and tool calls.
//! - [`Chat`] combines the transcript with Pi's state, for a simple client
//!   that talks to Pi directly (the phase 0 test app).
//! - [`find_pi`] locates the `pi` executable.

mod chat;
mod discover;
mod process;
mod protocol;
mod transcript;

pub use chat::{Chat, ChatStatus};
pub use discover::{PiNotFound, add_login_shell_path, desktop_session_dir, find_pi, find_pi_in};
pub use process::{PiConfig, PiProcess, SpawnError};
pub use protocol::{AssistantEvent, Command, Event, Incoming, Response, parse_record};
pub use transcript::{AssistantBlock, ToolStatus, Transcript, TranscriptItem};
