//! Pi Desktop, phase 0 test app.
//!
//! One window that talks straight to your installed Pi (`pi --mode rpc`)
//! in one folder: type a prompt, watch the reply stream, see tool calls.
//! pi-host, the sidebar and saved sessions come in L1.
//!
//! Usage: `pi-desktop [FOLDER]`. Without a folder it uses the current one,
//! or your home folder when started from Finder; "Change folder" picks
//! another and restarts Pi there.

mod view;

use std::path::PathBuf;

use gpui_kit::*;

fn main() {
    // Before any thread starts: Finder gives apps a short PATH.
    pi_rpc::add_login_shell_path();
    let folder = std::env::args_os()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(default_folder);
    let folder = folder.canonicalize().unwrap_or(folder);

    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(None, size(px(820.), px(720.)), cx)),
                titlebar: Some(TitlebarOptions {
                    title: Some("Pi Desktop (test app)".into()),
                    ..Default::default()
                }),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| view::ChatView::new(folder, window, cx))
            })
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}

/// The current folder, unless the app was started from Finder (which starts
/// apps in `/`), in which case the home folder.
fn default_folder() -> PathBuf {
    let cwd = std::env::current_dir().unwrap_or_else(|_| "/".into());
    if cwd.parent().is_none() {
        std::env::var_os("HOME").map(PathBuf::from).unwrap_or(cwd)
    } else {
        cwd
    }
}
