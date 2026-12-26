//! pi-host keeps a Pi session running whether or not anyone is watching.
//!
//! It starts `pi --mode rpc`, writes everything Pi says to a journal, and
//! serves any number of clients with the session protocol
//! (`protocol/schema`). The same program runs on a Mac and, later, beside Pi
//! in a cloud container.

#![cfg(unix)]

pub mod api;
pub mod files;
pub mod fork;
pub mod git;
pub mod index;
pub mod journal;
mod keychain;
pub mod launch;
pub mod manager;
pub mod mcp;
pub mod presence;
pub mod process;
pub mod providers;
pub mod removed;
pub mod serve;
pub mod session;
pub mod start;
pub mod trust;
