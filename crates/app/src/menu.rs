//! The menu bar, and the shortcuts that go with it.

use gpui_kit::component::GlobalState;
use gpui_kit::component::input::{Copy, Cut, Paste, Redo, SelectAll, Undo};
use gpui_kit::component::menu::AppMenuBar;
use gpui_kit::*;

use crate::about;
use crate::settings;
use crate::view::AppView;

pub const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");

actions!(
    pi_desktop,
    [
        About,
        AddFolder,
        CheckForUpdates,
        CloseWindow,
        CopyDiagnostics,
        Help,
        Hide,
        HideOthers,
        Minimize,
        NewSession,
        Quit,
        Settings,
        ReportProblem,
        ShowAll,
        ShowLogs,
        Zoom,
    ]
);

/// The menus act on `window`, also while another one is in front.
pub fn init(window: AnyWindowHandle, view: &Entity<AppView>, cx: &mut App) {
    #[cfg(not(windows))]
    cx.bind_keys([
        KeyBinding::new("cmd-n", NewSession, None),
        KeyBinding::new("cmd-o", AddFolder, None),
        KeyBinding::new("cmd-,", Settings, None),
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-w", CloseWindow, None),
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("alt-cmd-h", HideOthers, None),
        KeyBinding::new("cmd-m", Minimize, None),
    ]);
    if !cfg!(target_os = "macos") {
        cx.bind_keys([
            KeyBinding::new("ctrl-n", NewSession, None),
            KeyBinding::new("ctrl-o", AddFolder, None),
            KeyBinding::new("ctrl-q", Quit, None),
            KeyBinding::new("ctrl-w", CloseWindow, None),
            KeyBinding::new("ctrl-,", Settings, None),
        ]);
    }
    cx.on_action(|_: &Quit, cx| cx.quit());
    if cfg!(target_os = "macos") {
        cx.on_action(|_: &Hide, cx| cx.hide());
        cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
        cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    }
    cx.on_action(|_: &CloseWindow, cx| in_front(cx, Window::remove_window));
    cx.on_action(|_: &Minimize, cx| in_front(cx, |w| w.minimize_window()));
    cx.on_action(|_: &Zoom, cx| in_front(cx, |w| w.zoom_window()));
    cx.on_action(|_: &Help, cx| cx.open_url(&format!("{REPOSITORY}#readme")));
    cx.on_action(|_: &ReportProblem, cx| cx.open_url(&format!("{REPOSITORY}/issues")));

    let on = |view: &Entity<AppView>,
              then: fn(&mut AppView, &mut Window, &mut Context<AppView>)| {
        let view = view.downgrade();
        move |cx: &mut App| {
            let view = view.clone();
            // Not at once: the window can be the one that sent the action.
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, cx| {
                    view.update(cx, |view, cx| then(view, window, cx))
                });
            });
        }
    };
    let new_session = on(view, |view, window, cx| {
        window.activate_window();
        view.new_session_here(window, cx);
    });
    let add_folder = on(view, |view, window, cx| {
        window.activate_window();
        view.pick_folder(window, cx);
    });
    let copy = on(view, AppView::copy_diagnostics);
    let show = on(view, |view, _, cx| view.show_logs(cx));
    let check = on(view, |view, window, cx| {
        window.activate_window();
        view.check_for_updates(true, window, cx);
    });
    let settings_view = view.downgrade();
    let about_view = view.downgrade();
    cx.on_action(move |_: &NewSession, cx| new_session(cx));
    cx.on_action(move |_: &AddFolder, cx| add_folder(cx));
    cx.on_action(move |_: &CopyDiagnostics, cx| copy(cx));
    cx.on_action(move |_: &ShowLogs, cx| show(cx));
    cx.on_action(move |_: &CheckForUpdates, cx| check(cx));
    cx.on_action(move |_: &Settings, cx| settings::show(settings_view.clone(), cx));
    cx.on_action(move |_: &About, cx| {
        let known = about_view.read_with(cx, |view, _| (view.pi_version(), view.host()));
        let (pi, host) = known.unwrap_or_default();
        about::show(pi, host, cx);
    });
    if cfg!(target_os = "macos") {
        return cx.set_menus(menus());
    }
    // The window has its own.
    let menus = menus_in_window().into_iter().map(Menu::owned).collect();
    GlobalState::global_mut(cx).set_app_menus(menus);
    let bar = AppMenuBar::new(cx);
    view.update(cx, |view, cx| {
        view.menu_bar = Some(bar);
        cx.notify();
    });
}

fn in_front(cx: &mut App, then: fn(&mut Window)) {
    if let Some(window) = cx.active_window() {
        cx.defer(move |cx| {
            let _ = window.update(cx, |_, window, _| then(window));
        });
    }
}

fn edit_menu() -> Menu {
    Menu::new("Edit").items([
        MenuItem::os_action("Undo", Undo, OsAction::Undo),
        MenuItem::os_action("Redo", Redo, OsAction::Redo),
        MenuItem::separator(),
        MenuItem::os_action("Cut", Cut, OsAction::Cut),
        MenuItem::os_action("Copy", Copy, OsAction::Copy),
        MenuItem::os_action("Paste", Paste, OsAction::Paste),
        MenuItem::os_action("Select All", SelectAll, OsAction::SelectAll),
    ])
}

/// In the order that is usual on Windows. The window's own buttons do what the
/// menu "Window" does on a Mac.
fn menus_in_window() -> [Menu; 3] {
    let mut help = vec![
        MenuItem::action("Pi Desktop Help", Help),
        MenuItem::action("Report a Problem", ReportProblem),
        MenuItem::separator(),
        MenuItem::action("Show Logs", ShowLogs),
        MenuItem::action("Copy Diagnostics", CopyDiagnostics),
        MenuItem::separator(),
    ];
    // It does not update itself on Windows yet.
    if !cfg!(windows) {
        help.push(MenuItem::action("Check for Updates…", CheckForUpdates));
    }
    help.push(MenuItem::action("About Pi Desktop", About));
    [
        Menu::new("File").items([
            MenuItem::action("New Session", NewSession),
            MenuItem::action("Add Folder…", AddFolder),
            MenuItem::separator(),
            MenuItem::action("Settings…", Settings),
            MenuItem::separator(),
            MenuItem::action("Exit", Quit),
        ]),
        edit_menu(),
        Menu::new("Help").items(help),
    ]
}

fn menus() -> [Menu; 5] {
    [
        Menu::new("Pi Desktop").items([
            MenuItem::action("About Pi Desktop", About),
            MenuItem::action("Check for Updates…", CheckForUpdates),
            MenuItem::separator(),
            MenuItem::action("Settings…", Settings),
            MenuItem::separator(),
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Hide Pi Desktop", Hide),
            MenuItem::action("Hide Others", HideOthers),
            MenuItem::action("Show All", ShowAll),
            MenuItem::separator(),
            MenuItem::action("Quit Pi Desktop", Quit),
        ]),
        Menu::new("File").items([
            MenuItem::action("New Session", NewSession),
            MenuItem::action("Add Folder…", AddFolder),
            MenuItem::separator(),
            MenuItem::action("Close Window", CloseWindow),
        ]),
        edit_menu(),
        Menu::new("Window").items([
            MenuItem::action("Minimize", Minimize),
            MenuItem::action("Zoom", Zoom),
        ]),
        Menu::new("Help").items([
            MenuItem::action("Pi Desktop Help", Help),
            MenuItem::action("Report a Problem", ReportProblem),
            MenuItem::separator(),
            MenuItem::action("Show Logs", ShowLogs),
            MenuItem::action("Copy Diagnostics", CopyDiagnostics),
        ]),
    ]
}
