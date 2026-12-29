//! The Settings window.

use std::cell::RefCell;
use std::rc::Rc;

use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme, v_flex};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pi_session::{Notices, Wanted};
use pi_update::Updates;

use crate::one_window;
use crate::view::AppView;

const WHEN: &str = if cfg!(windows) {
    "Only while another app is in front. If none come, look in the Settings of Windows, under \
     System > Notifications."
} else {
    "Only while another app is in front. macOS asks once whether Pi Desktop may \
     show notifications. If none come, look in System Settings under Notifications."
};

const WHAT_IS_SENT: &str = "When it starts, and then once a day, or after an hour if that failed, Pi Desktop downloads a small file from its releases on \
     GitHub, which names the newest version. The request says nothing about you, your Mac or \
     your sessions. Nothing is installed before you agree.";

struct SettingsWindow {
    updates: Rc<RefCell<Updates>>,
    notices: Rc<RefCell<Notices>>,
    problem: Option<String>,
}

pub fn show(view: WeakEntity<AppView>, cx: &mut App) {
    let both = view.read_with(cx, |view, _| {
        (view.updates.updates.clone(), view.notices.clone())
    });
    let Ok((updates, notices)) = both else {
        return;
    };
    one_window::show(
        "Settings",
        size(px(460.), px(if cfg!(windows) { 170. } else { 330. })),
        cx,
        |_| SettingsWindow {
            updates,
            notices,
            problem: None,
        },
    );
}

impl Render for SettingsWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (border, muted) = (theme.border, theme.muted_foreground);
        let explained = |text: &'static str| div().text_color(muted).child(text);
        let automatic = self.updates.borrow().is_automatic();
        let wanted = self.notices.borrow().wanted().clone();
        let updates = Switch::new("check-for-updates")
            .label("Look for new versions")
            .checked(automatic)
            .on_click(cx.listener(|this, on: &bool, _, cx| {
                let saved = this.updates.borrow_mut().set_automatic(*on);
                this.saved(saved, cx);
            }));
        let notices =
            |id: &'static str, label: &'static str, kind: fn(&mut Wanted) -> &mut bool| {
                let is_on = *kind(&mut wanted.clone());
                Switch::new(id)
                    .label(label)
                    .checked(is_on)
                    .on_click(cx.listener(move |this, on: &bool, _, cx| {
                        let mut wanted = this.notices.borrow().wanted().clone();
                        *kind(&mut wanted) = *on;
                        let saved = this.notices.borrow_mut().want(wanted);
                        this.saved(saved, cx);
                    }))
            };
        v_flex()
            .size_full()
            .gap_2()
            .p_6()
            .text_sm()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(notices(
                "notify-question",
                "Notify me when Pi has a question",
                |w| &mut w.needs_input,
            ))
            .child(notices("notify-done", "Notify me when Pi is done", |w| {
                &mut w.done
            }))
            .child(explained(WHEN))
            // The app does not update itself on Windows yet.
            .when(!cfg!(windows), |all| {
                all.child(div().my_2().border_t_1().border_color(border))
                    .child(updates)
                    .child(explained(WHAT_IS_SENT))
            })
            .children(self.problem.clone())
    }
}

impl SettingsWindow {
    fn saved(&mut self, saved: std::io::Result<()>, cx: &mut Context<Self>) {
        self.problem = saved.err().map(|e| format!("This could not be saved: {e}"));
        cx.notify();
    }
}
