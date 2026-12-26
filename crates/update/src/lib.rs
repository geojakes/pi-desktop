//! Finds, checks and installs new versions of the app.
//!
//! - [`Feed`] is where a build looks for new versions, and the key that they
//!   must be signed with. A build without one does not update itself.
//! - [`Release`] is a newer version, from a signed note. [`download`] gets its
//!   archive, compares it with the note and unpacks it.
//! - [`Staged`] is one that is ready. [`Staged::install`] swaps it with the
//!   app in one step, so there is a whole app at every moment.
//!
//! [`Updates`] is what the window shows, and when it does what.
//!
//! `curl` and `tar` do the work: macOS has both. A request says nothing but
//! what an ordinary download does.

#![cfg(unix)]

mod bundle;
mod feed;
mod settings;
mod updates;

pub use bundle::{Place, Staged, There, applications, bundle_of, copy_app, place, there};
pub use feed::{Archive, Feed, Release, check, download, make_key, open, sign};
pub use settings::Settings;
pub use updates::{Check, Download, Installation, Notice, Updates};
