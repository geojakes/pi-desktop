//! The app's side of a session, whatever host runs it.
//!
//! - [`Host`] is the session API: list, create, change and delete sessions
//!   and folders.
//! - [`ListClient`] keeps a list of them up to date.
//! - [`SessionClient`] stays connected to one session. It resumes where it
//!   was after a lost connection, and never delivers a command twice.
//! - [`Chat`] turns what the client delivers into what a window shows.
//!
//! No UI code, so all of it is tested against pi-host and Fake Pi.

#![cfg(unix)]

mod chat;
mod client;
mod events;
mod host;
mod list;
mod transcript;

pub use chat::{Chat, Connection, Question, Reply};
pub use client::{SessionClient, Update};
pub use events::{AssistantEvent, Event};
pub use host::{ApiFailure, Host, Starter};
pub use list::{Group, ListClient, ListUpdate, ago, groups};
pub use transcript::{AssistantBlock, ToolStatus, Transcript, TranscriptItem};
