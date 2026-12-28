//! Pi Desktop: a window on the Pi sessions of this device.
//!
//! The sessions belong to pi-host, which runs in the background. The app
//! starts it, lists them, and shows one session at a time. Quitting the app leaves the
//! sessions running.
//!
//! Usage: `pi-desktop [FOLDER]`. Opens the latest session, or the latest one
//! in FOLDER, which gets its first session if it has none.
//!
//! Environment, for tests: `PI_DESKTOP_HOME` keeps the sessions elsewhere,
//! and starts a separate host for them, without a launch agent.
//! `PI_DESKTOP_AGREE_TO_UPDATES` installs a new version without a click.

// No console window beside the app.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod about;
mod card;
mod change;
mod crash;
mod dock;
mod mcp;
mod menu;
mod notify;
mod one_window;
mod open;
mod pictures;
mod prompt;
mod providers;
mod review;
mod rows;
mod settings;
mod sidebar;
mod transcript;
mod updates;
mod view;
#[cfg(windows)]
mod windows;

use std::path::PathBuf;

use gpui_kit::*;
use pi_platform::files::canonical;
use pi_platform::{HOME, program};
use pi_session::{Drafts, Starter};

/// Names the app to Windows, for its notifications and the taskbar.
const APP_ID: &str = "dev.pi-desktop.app";

const LAUNCH_AGENT: &str = "dev.pi-desktop.host";

fn main() {
    let folder = std::env::args_os().nth(1).map(PathBuf::from);
    let folder = folder.map(|f| canonical(&f).unwrap_or(f));
    let starter = starter();
    let crashed = crash::watch(&starter.home);
    let drafts = Drafts::new(starter.home.join("drafts"));

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            if cfg!(windows) {
                cx.set_app_identity(APP_ID, "Pi Desktop");
            }
            prompt::init(cx);
            let unsaved = drafts.clone();
            cx.on_app_quit(move |_| {
                unsaved.flush();
                async {}
            })
            .detach();
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(None, size(px(1080.), px(720.)), cx)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Pi Desktop".into()),
                    ..Default::default()
                }),
                ..Default::default()
            };
            let opened = gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| view::AppView::new(starter, drafts, folder, crashed, window, cx))
            });
            cx.spawn(async move |cx| {
                let (window, view) = match opened.await {
                    Ok(opened) => opened,
                    Err(e) => {
                        // Else the app would go on with nothing to see.
                        pi_session_wire::log!("pi-desktop: cannot open a window: {e:#}");
                        show_alert(&format!("{e:#}"));
                        std::process::exit(1);
                    }
                };
                cx.update(|cx| {
                    menu::init(window, &view, cx);
                    // The About window alone is of no use.
                    cx.on_window_closed(move |cx, closed| {
                        if closed == window.window_id() {
                            cx.quit();
                        }
                    })
                    .detach();
                });
            })
            .detach();
            cx.activate(true);
        });
}

/// Tells why there is no window, to a user who sees no output.
#[cfg(windows)]
fn show_alert(why: &str) {
    windows::alert("Pi Desktop can't open its window", why);
}

/// Tells why there is no window, to a user who started the app in Finder.
#[cfg(not(windows))]
fn show_alert(why: &str) {
    if !cfg!(target_os = "macos") {
        return;
    }
    const SHOW: &str = "on run argv
        display alert \"Pi Desktop can't open its window\" message (item 1 of argv) as critical giving up after 60
    end run";
    let mut cmd = std::process::Command::new("/usr/bin/osascript");
    let _ = cmd.args(["-e", SHOW, why]).status();
}

/// How to start this device's host. The program is next to the app's own.
fn starter() -> Starter {
    let own = std::env::current_exe().unwrap_or_default();
    let other_home = std::env::var_os("PI_DESKTOP_HOME").filter(|h| !h.is_empty());
    let launch_agent = cfg!(target_os = "macos") && other_home.is_none();
    Starter {
        pi_host: own.with_file_name(program("pi-host")),
        home: other_home.map_or_else(default_home, PathBuf::from),
        launch_agent: launch_agent.then(|| LAUNCH_AGENT.to_owned()),
        serve_args: vec!["--login-env".into()],
    }
}

fn default_home() -> PathBuf {
    let dir = |name| std::env::var_os(name).map(PathBuf::from);
    if cfg!(windows) {
        // Not the folder that goes along to the user's other computers.
        let local = dir("LOCALAPPDATA").filter(|d| d.is_absolute());
        let user = || dir(HOME).unwrap_or_default().join(r"AppData\Local");
        return local.unwrap_or_else(user).join("Pi Desktop");
    }
    let user = dir(HOME).unwrap_or_else(|| "/".into());
    if cfg!(target_os = "macos") {
        return user.join("Library/Application Support/Pi Desktop");
    }
    dir("XDG_DATA_HOME")
        .filter(|d| d.is_absolute())
        .unwrap_or_else(|| user.join(".local/share"))
        .join("pi-desktop")
}
