//! The app's side of a session, whatever host runs it.
//!
//! - [`Host`] is the session API: list, create, change and delete sessions
//!   and folders.
//! - [`ListClient`] keeps a list of them up to date.
//! - [`SessionClient`] stays connected to one session. It resumes where it
//!   was after a lost connection, and never delivers a command twice.
//! - [`Chat`] turns what the client delivers into what a window shows.
//! - [`Room`] is the two together, with the rules for what the user has sent.
//!   [`Left`] holds the sessions that they have gone away from.
//! - [`Providers`] is what a window shows of the model providers.
//! - [`McpServers`] is what it shows of the MCP servers.
//! - [`Finder`] finds the files that they mention with `@`.
//! - [`Changes`] is what it shows of the files that changed in the folder.
//! - [`Drafts`] keeps what they have not sent.
//!
//! No UI code, so all of it is tested against pi-host and Fake Pi.

#![cfg(unix)]

mod change;
mod changes;
mod chat;
mod client;
mod controls;
mod diagnostics;
mod drafts;
mod events;
mod host;
mod list;
mod live;
mod mcp;
mod mentions;
mod message;
mod notices;
mod providers;
mod room;
mod sent;
mod transcript;
mod trouble;

pub use change::{ChangeKind, FileChange};
pub use changes::{Changes, Review, ReviewedFile, review};
pub use chat::{Chat, Connection, Question, Reply, Todo};
pub use client::{SessionClient, Update};
pub use controls::{Controls, Model, SlashCommand};
pub use diagnostics::Diagnostics;
pub use drafts::Drafts;
pub use events::{AssistantEvent, Event};
pub use host::{ApiFailure, Host, Starter};
pub use list::{Group, ListClient, ListUpdate, ago, groups};
pub use live::{Live, Topic};
pub use mcp::{
    McpClient, McpIntent, McpServers, McpStep, McpUpdate, Typed, describe_server, is_address,
    new_server, server_actions, server_confirmation,
};
pub use mentions::{Finder, Mention, mention};
pub use message::{Message, Picture, When};
pub use notices::{Notice, Notices, Wanted};
pub use providers::{
    Confirmation, Effect, Intent, Note, Page, Providers, ProvidersClient, ProvidersUpdate, Purpose,
    Step, about_key, actions, attention, confirmation, describe, has_saved,
};
pub use room::{Left, Outcome, Room};
pub use sent::{Queue, Queued};
pub use transcript::{AssistantBlock, ToolStatus, Transcript, TranscriptItem};
pub use trouble::{SignIns, Trouble, TroubleKind, now_ms, provider_name};
