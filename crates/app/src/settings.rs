//! The Settings window.

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme, v_flex};
use gpui_kit::*;
use pi_update::Updates;

use crate::one_window;
use crate::view::AppView;

const WHAT_IS_SENT: &str = "When it starts, and then once a day, Pi Desktop downloads a small file from its releases on \
     GitHub, which names the newest version. The request says nothing about you, your Mac or \
     your sessions. Nothing is installed before you agree.";

struct SettingsWindow {
    updates: Rc<RefCell<Updates>>,
    problem: Option<String>,
}

pub fn show(view: WeakEntity<AppView>, cx: &mut App) {
    let Ok(updates) = view.read_with(cx, |view, _| view.updates.updates.clone()) else {
        return;
    };
    one_window::show("Settings", size(px(460.), px(240.)), cx, |_| {
        SettingsWindow {
            updates,
            problem: None,
        }
    });
}

impl Render for SettingsWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let automatic = self.updates.borrow().is_automatic();
        let switch = Switch::new("check-for-updates")
            .label("Look for new versions")
            .checked(automatic)
            .on_click(cx.listener(|this, automatic: &bool, _, cx| {
                let saved = this.updates.borrow_mut().set_automatic(*automatic);
                this.problem = saved.err().map(|e| format!("This could not be saved: {e}"));
                cx.notify();
            }));
        v_flex()
            .size_full()
            .gap_2()
            .p_6()
            .text_sm()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(switch)
            .child(div().text_color(theme.muted_foreground).child(WHAT_IS_SENT))
            .children(self.problem.clone())
    }
}
