//! The About window.

use std::path::PathBuf;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{ActiveTheme, v_flex};
use gpui_kit::*;
use pi_session::Host;

use crate::menu::REPOSITORY;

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

/// The one that is open.
struct Open(AnyWindowHandle);

impl Global for Open {}

pub fn show(pi: Option<String>, host: Option<Host>, cx: &mut App) {
    let open = cx.try_global::<Open>().map(|open| open.0);
    let there = open.map(|w| w.update(cx, |_, window, _| window.activate_window()));
    if matches!(there, Some(Ok(()))) {
        return;
    }
    let size = size(px(380.), px(300.));
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::centered(None, size, cx)),
        titlebar: Some(TitlebarOptions {
            title: Some("About Pi Desktop".into()),
            ..Default::default()
        }),
        is_resizable: false,
        is_minimizable: false,
        ..Default::default()
    };
    let window = gpui_kit::open_window(options, cx, move |_, cx| {
        let licences = licences();
        cx.new(|cx| {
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
                licences,
            }
        })
    });
    cx.spawn(async move |cx| {
        if let Ok((window, _)) = window.await {
            cx.update(|cx| cx.set_global(Open(window)));
        }
    })
    .detach();
}

/// Of the open-source parts. `scripts/macos-app.sh` puts them in the app.
fn licences() -> Option<PathBuf> {
    let program = std::env::current_exe().ok()?;
    let contents = program.parent()?.parent()?;
    let file = contents.join("Resources/Licences.txt");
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
            .child(
                div()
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
