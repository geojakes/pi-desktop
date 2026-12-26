//! New versions of the app: the notice in the window, and what its buttons do.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::{ActiveTheme, h_flex, v_flex};
use gpui_kit::*;
use pi_session_protocol::Status;
use pi_update::{Feed, Installation, Notice, Place, There, Updates, applications, bundle_of};
use semver::Version;

use crate::view::{AppView, system_version};

/// The window has something better to do right after the start.
const FIRST_CHECK: Duration = Duration::from_secs(10);
/// How often to see whether a day has passed. A timer does not count the time
/// that a Mac sleeps.
const LOOK: Duration = Duration::from_secs(15 * 60);

/// For tests: agrees to an update and to the restart, without a click.
const AGREE: &str = "PI_DESKTOP_AGREE_TO_UPDATES";

pub struct UpdatesView {
    pub updates: Rc<RefCell<Updates>>,
    /// What to tell the user about where the app is, if anything.
    offer: Option<Offer>,
    moving: bool,
    agrees: bool,
}

/// The app should be in Applications.
#[derive(PartialEq)]
struct Offer {
    why: Place,
    to: PathBuf,
    there: There,
}

impl Offer {
    fn new(app: &Path, why: Place) -> Option<Self> {
        let to = applications().join(app.file_name()?);
        let there = pi_update::there(app, &this_version(), &to);
        Some(Self { why, to, there })
    }
}

fn this_version() -> Version {
    env!("CARGO_PKG_VERSION").parse().expect("a version")
}

impl UpdatesView {
    pub fn new(home: &Path) -> Self {
        let program = std::env::current_exe().unwrap_or_default();
        let app = bundle_of(&program);
        let offer = app.as_deref().and_then(|app| {
            let why = Some(pi_update::place(app)).filter(|p| *p == Place::NotInstalled)?;
            Offer::new(app, why)
        });
        let updates = Updates::new(Installation {
            feed: Feed::of_this_build(),
            version: this_version(),
            system: system_version(),
            app,
            home: home.to_owned(),
        });
        Self {
            updates: Rc::new(RefCell::new(updates)),
            offer,
            moving: false,
            agrees: std::env::var_os(AGREE).is_some(),
        }
    }

    /// Installs a version that waits for the end of the app.
    pub fn install_at_quit(&self, cx: &mut App) {
        let updates = self.updates.clone();
        cx.on_app_quit(move |_| {
            match updates.borrow_mut().install() {
                Ok(true) => pi_session_wire::log!("pi-desktop: installed the new version"),
                Ok(false) => {}
                Err(why) => pi_session_wire::log!("pi-desktop: {why}"),
            }
            async {}
        })
        .detach();
    }
}

impl AppView {
    /// Looks for new versions by itself, for as long as the window is there.
    pub fn watch_for_updates(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.updates.install_at_quit(cx);
        let clear_up = self.updates.updates.borrow().clear_up();
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .spawn(async move { clear_up() })
                .await;
            cx.background_executor().timer(FIRST_CHECK).await;
            loop {
                let checked = this.update_in(cx, |view, window, cx| {
                    view.check_for_updates(false, window, cx);
                });
                if checked.is_err() {
                    break;
                }
                cx.background_executor().timer(LOOK).await;
            }
        })
        .detach();
    }

    pub fn check_for_updates(&mut self, asked: bool, window: &Window, cx: &mut Context<Self>) {
        let check = self
            .updates
            .updates
            .borrow_mut()
            .check(asked, SystemTime::now());
        if let Some(check) = check {
            self.in_background(
                || check.run(),
                |view, found, window, cx| {
                    let mut updates = view.updates.updates.borrow_mut();
                    updates.checked(found, SystemTime::now());
                    drop(updates);
                    if view.updates.agrees {
                        view.download_update(window, cx);
                    }
                },
                window,
                cx,
            );
        }
        cx.notify();
    }

    fn download_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let app = self.updates.updates.borrow().app().cloned();
        if let Some(app) = app {
            let place = pi_update::place(&app);
            if place != Place::Fine {
                self.updates.offer = Offer::new(&app, place);
                return cx.notify();
            }
        }
        let download = self.updates.updates.borrow_mut().download();
        if let Some(download) = download {
            self.in_background(
                || download.run(),
                |view, result, _, cx| {
                    view.updates.updates.borrow_mut().downloaded(result);
                    if view.updates.agrees {
                        view.restart_into_update(cx);
                    }
                },
                window,
                cx,
            );
        }
        cx.notify();
    }

    fn restart_into_update(&mut self, cx: &mut Context<Self>) {
        let mut updates = self.updates.updates.borrow_mut();
        let app = updates.app().cloned();
        let installed = updates.install();
        drop(updates);
        if let (Ok(true), Some(app)) = (installed, app) {
            restart(&app, cx);
        }
        cx.notify();
    }

    fn move_to_applications(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let app = self.updates.updates.borrow().app().cloned();
        let (Some(app), Some(offer)) = (app, &self.updates.offer) else {
            return;
        };
        // Something else may be there since the user was asked.
        let now = Offer::new(&app, offer.why);
        if now.as_ref() != Some(offer) {
            self.updates.offer = now;
            return cx.notify();
        }
        let to = offer.to.clone();
        if let There::Newer(_) = offer.there {
            return restart(&to, cx);
        }
        self.updates.moving = true;
        let there = to.clone();
        self.in_background(
            move || pi_update::copy_app(&app, &there),
            move |view, copied, _, cx| {
                view.updates.moving = false;
                match copied {
                    Ok(()) => restart(&to, cx),
                    Err(why) => {
                        view.problem = Some(format!("Pi Desktop could not be moved. {why}"));
                    }
                }
            },
            window,
            cx,
        );
        cx.notify();
    }

    fn later(&mut self, cx: &mut Context<Self>) {
        let saved = self.updates.updates.borrow_mut().later(SystemTime::now());
        if let Err(e) = saved {
            self.problem = Some(format!("Your choice could not be saved: {e}"));
        }
        cx.notify();
    }

    pub fn update_banner(&self, cx: &mut Context<Self>) -> Option<Div> {
        if let Some(offer) = &self.updates.offer {
            return Some(self.move_banner(offer, cx));
        }
        let updates = self.updates.updates.borrow();
        let update = |label: &'static str, cx: &mut Context<Self>| {
            Button::new("update")
                .label(label)
                .primary()
                .on_click(cx.listener(|this, _, window, cx| this.download_update(window, cx)))
        };
        let later = |cx: &mut Context<Self>| {
            Button::new("update-later")
                .label("Later")
                .on_click(cx.listener(|this, _, _, cx| this.later(cx)))
        };
        let dismiss = |cx: &mut Context<Self>| {
            Button::new("update-dismiss")
                .label("Dismiss")
                .on_click(cx.listener(|this, _, _, cx| {
                    this.updates.updates.borrow_mut().dismiss();
                    cx.notify();
                }))
        };
        let row = notice_row(cx);
        let banner = match updates.notice() {
            Notice::None => return None,
            Notice::Checking => row.child(text("Looking for a new version…")),
            Notice::Latest => row
                .child(text(format!(
                    "Pi Desktop {} is the latest version.",
                    env!("CARGO_PKG_VERSION")
                )))
                .child(dismiss(cx)),
            Notice::NotChecked(why) | Notice::NotInstalled(why) => {
                row.child(text(why.clone())).child(dismiss(cx))
            }
            Notice::Available(release) => row
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(format!("Pi Desktop {} is available.", release.version))
                        .child(
                            div()
                                .id("release-notes")
                                .max_h(px(120.))
                                .overflow_y_scroll()
                                .text_color(cx.theme().muted_foreground)
                                .child(release.notes.clone()),
                        ),
                )
                .child(update("Update", cx))
                .child(later(cx)),
            Notice::Downloading(release) => row.child(text(format!(
                "Downloading Pi Desktop {}. You can go on working.",
                release.version
            ))),
            Notice::NotDownloaded(_, why) => row
                .child(text(why.clone()))
                .child(update("Try again", cx))
                .child(later(cx)),
            Notice::Ready(version) => {
                let mut sessions = self.sidebar.list.sessions.iter();
                let works = sessions.any(|s| s.status == Status::Working);
                let go_on = if works {
                    " The sessions that work go on."
                } else {
                    ""
                };
                row.child(text(format!(
                    "Pi Desktop {version} is ready. Restart Pi Desktop to finish, or it is installed when you quit.{go_on}"
                )))
                .child(
                    Button::new("restart")
                        .label("Restart now")
                        .primary()
                        .on_click(cx.listener(|this, _, _, cx| this.restart_into_update(cx))),
                )
                .child(later(cx))
            }
        };
        Some(banner)
    }

    fn move_banner(&self, offer: &Offer, cx: &mut Context<Self>) -> Div {
        let row = notice_row(cx);
        if self.updates.moving {
            return row.child(text("Copying Pi Desktop to the Applications folder…"));
        }
        let why = match offer.why {
            Place::NotInstalled => "Pi Desktop is not in your Applications folder yet.",
            _ => "Pi Desktop cannot update itself in the folder where it is now.",
        };
        let this = this_version();
        let (says, button) = match &offer.there {
            There::Nothing => (
                format!("{why} It can move there by itself."),
                Some("Move and restart"),
            ),
            There::Newer(other) => (
                format!("This is Pi Desktop {this}. The newer version {other} is in your Applications folder."),
                Some("Open the newer one"),
            ),
            There::Replaceable(other) => {
                let other = match other {
                    Some(other) => format!("version {other} of Pi Desktop"),
                    None => "another copy of Pi Desktop".into(),
                };
                (
                    format!("Your Applications folder has {other}. This is version {this}, and can take its place."),
                    Some("Replace and restart"),
                )
            }
            There::Itself => (
                "Pi Desktop cannot update itself, because another user of this Mac installed it. Ask them to update it.".into(),
                None,
            ),
        };
        row.child(text(says))
            .children(button.map(|button| {
                Button::new("move")
                    .label(button)
                    .primary()
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.move_to_applications(window, cx);
                    }))
            }))
            .child(
                Button::new("move-later")
                    .label("Not now")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.updates.offer = None;
                        cx.notify();
                    })),
            )
    }
}

/// Ends the app and starts the one at `app`. Drafts are saved on the way.
fn restart(app: &Path, cx: &mut App) {
    let start = if cfg!(target_os = "macos") {
        app.to_owned()
    } else {
        app.join("Contents/MacOS/pi-desktop")
    };
    cx.set_restart_path(start);
    cx.restart();
}

fn text(text: impl Into<SharedString>) -> Div {
    div().flex_1().min_w_0().child(text.into())
}

fn notice_row(cx: &App) -> Div {
    let theme = cx.theme();
    h_flex()
        .gap_3()
        .px_4()
        .py_2()
        .text_sm()
        .border_b_1()
        .border_color(theme.border)
        .bg(theme.secondary)
}
