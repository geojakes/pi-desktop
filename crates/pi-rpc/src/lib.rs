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
//! - [`find_pi`] locates the `pi` executable.

mod discover;
mod process;
mod protocol;
mod transcript;

pub use discover::{PiNotFound, find_pi};
pub use process::{PiConfig, PiProcess, SpawnError};
pub use protocol::{AssistantEvent, Command, Event, Incoming, Response, parse_record};
pub use transcript::{AssistantBlock, ToolStatus, Transcript, TranscriptItem};
