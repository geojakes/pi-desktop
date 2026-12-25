//! A session that the window shows, or that still has something on its way.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;

use gpui_kit::{Context, Task, Window};
use pi_session::{Changes, Drafts, Picture, Room, Update};
use pi_session_protocol::Position;

use crate::pictures::Thumbnail;
use crate::prompt::PromptBox;
use crate::view::AppView;

type Drawn = HashMap<*const u8, (Picture, Option<Thumbnail>)>;

pub struct OpenSession {
    pub room: Room,
    pub folder: PathBuf,
    /// The end of what a fork has from the original.
    pub forked_at: Option<Position>,
    /// Of the files in the folder.
    pub changes: Changes,
    pub prompt: PromptBox,
    pub drafts: Drafts,
    /// By where their data is. That stays there as long as it is here.
    pub drawn: RefCell<Drawn>,
    /// Applies the client's updates. Goes away with the session, and with it
    /// any late update.
    pub _updates: Task<()>,
}

impl AsRef<Room> for OpenSession {
    fn as_ref(&self) -> &Room {
        &self.room
    }
}

impl OpenSession {
    pub fn apply(&mut self, updates: Vec<Update>, window: &mut Window, cx: &mut Context<AppView>) {
        let chosen = self.chosen_model(cx);
        let outcome = self.room.apply(updates);
        if let Some(model) = chosen.filter(|m| self.chosen_model(cx).as_ref() != Some(m)) {
            self.keep_chosen(&model, cx);
        }
        if !outcome.back.is_empty() {
            self.prompt.put_before(outcome.back, window, cx);
        }
        if outcome.draft_changed {
            self.save(cx);
        }
    }

    /// Keeps what must not be lost.
    pub fn save(&self, cx: &Context<AppView>) {
        let draft = self.room.draft(self.prompt.message(cx));
        self.drafts.save(&self.room.id, draft);
    }

    /// A picture of the conversation, for the window to draw.
    pub fn draw(&self, picture: &Picture) -> Option<Thumbnail> {
        let mut drawn = self.drawn.borrow_mut();
        let new = || (picture.clone(), Thumbnail::new(picture));
        drawn
            .entry(picture.data.as_ptr())
            .or_insert_with(new)
            .1
            .clone()
    }
}
