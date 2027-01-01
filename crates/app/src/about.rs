//! The About window.

use std::path::PathBuf;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{ActiveTheme, v_flex};
use gpui_kit::*;
use pi_session::Host;

use crate::look;
use crate::menu::REPOSITORY;
use crate::one_window;

/// The version, and which build of it this is.
pub fn version() -> String {
    let build = option_env!("PI_DESKTOP_BUILD").unwrap_or("not a release");
    format!("{} ({build})", env!("CARGO_PKG_VERSION"))
}

struct AboutWindow {
    pi: Option<String>,
    /// The pi-host that runs, and its version. It is another one while a
    /// session that began before an update is still at work.
    host: String,
    licences: Option<PathBuf>,
}

pub fn show(pi: Option<String>, host: Option<Host>, cx: &mut App) {
    let size = size(px(380.), px(370.));
    one_window::show("About Pi Desktop", size, cx, |cx| {
        let ask = cx
            .background_executor()
            .spawn(async move { host?.info().ok().map(|host| host.host) });
        cx.spawn(async move |this: WeakEntity<AboutWindow>, cx| {
            let host = ask.await;
            let _ = this.update(cx, |about, cx| {
                about.host = host.unwrap_or_else(|| "pi-host does not answer".into());
                cx.notify();
            });
        })
        .detach();
        AboutWindow {
            pi,
            host: "pi-host …".into(),
            licences: licences(),
        }
    });
}

/// Of the open-source parts. `scripts/macos-app.sh` puts them in the app, and
/// `scripts/windows-app.sh` beside it.
fn licences() -> Option<PathBuf> {
    let program = std::env::current_exe().ok()?;
    let folder = program.parent()?;
    let file = if cfg!(windows) {
        folder.join("Licences.txt")
    } else {
        folder.parent()?.join("Resources/Licences.txt")
    };
    file.exists().then_some(file)
}

impl Render for AboutWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let pi = self.pi.clone().unwrap_or_else(|| "not found".into());
        let line = |text: String| div().text_sm().child(text);
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_2()
            .p_4()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(div().pb_2().child(look::mark(px(50.))))
            .child(
                div()
                    .font_family(theme.mono_font_family.clone())
                    .text_xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Pi Desktop"),
            )
            .child(line(format!("Version {}", version())))
            .child(line(self.host.clone()))
            .child(line(format!("Pi: {pi}")))
            .child(
                div()
                    .text_xs()
                    .text_center()
                    .text_color(theme.muted_foreground)
                    .child("An app for the Pi coding agent. Not made by the authors of Pi."),
            )
            .child(
                Button::new("repository")
                    .label("Source code")
                    .link()
                    .on_click(|_, _, cx| cx.open_url(REPOSITORY)),
            )
            .children(self.licences.clone().map(|file| {
                Button::new("licences")
                    .label("Licences of the open-source parts")
                    .link()
                    .on_click(move |_, _, cx| cx.open_with_system(&file))
            }))
    }
}
