//! The sidebar: every folder with its sessions, and what can be done to them.

use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{ActiveTheme, Disableable, Icon, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pi_session::{Group, Message, Purpose, ago, groups};
use pi_session_protocol::{Position, SessionInfo, SessionList, Status};

use crate::card;
use crate::look;
use crate::view::AppView;

const UNTITLED: &str = "New session";

pub struct Sidebar {
    pub list: SessionList,
    /// The archived sessions are shown in place of the others.
    pub archived: bool,
    renaming: Option<Renaming>,
    /// What the user must confirm first.
    pub asking: Option<Asking>,
}

struct Renaming {
    session: String,
    input: Entity<InputState>,
}

/// Something that is not done without a question: it ends work, loses
/// something, or can surprise.
#[derive(Clone)]
pub enum Asking {
    Archive(SessionInfo),
    Delete(SessionInfo),
    RemoveFolder(String),
    Fork(Box<Fork>),
}

/// A session that goes on from another one.
#[derive(Clone)]
pub struct Fork {
    pub from: SessionInfo,
    /// The message of the user before which it ends, and where that is. Or it
    /// has the whole conversation.
    pub before: Option<(Position, Message)>,
}

impl Sidebar {
    pub fn new() -> Self {
        Self {
            list: SessionList {
                sessions: Vec::new(),
                folders: Vec::new(),
            },
            archived: false,
            renaming: None,
            asking: None,
        }
    }

    pub fn is_renaming(&self) -> bool {
        self.renaming.is_some()
    }

    pub fn session(&self, id: &str) -> Option<&SessionInfo> {
        self.list.sessions.iter().find(|s| *s.id == *id)
    }

    /// How many sessions need the user.
    pub fn waiting(&self) -> usize {
        let sessions = self.list.sessions.iter();
        sessions.filter(|s| s.needs_input && !s.archived).count()
    }

    /// Whether the folder was listed the last time, and is gone.
    pub fn is_missing(&self, folder: &str) -> bool {
        let mut folders = self.list.folders.iter();
        folders.any(|f| *f.path == *folder && f.missing)
    }
}

pub fn title(session: &SessionInfo) -> String {
    session.title.clone().unwrap_or_else(|| UNTITLED.into())
}

/// What the user can do to one session or folder. `view` is the window's.
fn item(
    label: &str,
    view: &Entity<AppView>,
    act: impl Fn(&mut AppView, &mut Window, &mut Context<AppView>) + 'static,
) -> PopupMenuItem {
    let view = view.clone();
    PopupMenuItem::new(label.to_owned()).on_click(move |_, window, cx| {
        view.update(cx, |view, cx| {
            act(view, window, cx);
            cx.notify();
        });
    })
}

impl Sidebar {
    /// Keeps the old name. False if no session is being renamed.
    pub fn stop_renaming(&mut self) -> bool {
        self.renaming.take().is_some()
    }
}

impl AppView {
    pub fn render_sidebar(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let (border, bg, muted) = (theme.border, theme.sidebar, theme.muted_foreground);
        let mono = theme.mono_font_family.clone();
        let bar = &self.sidebar;
        let groups = groups(&bar.list, bar.archived);
        let archived = bar.list.sessions.iter().filter(|s| s.archived).count();
        let hint = |text: &'static str| div().px_2().text_sm().text_color(muted).child(text);
        let empty = groups.is_empty() && self.host().is_some();
        let ready = self.host().is_some();
        // One thing to do or to open, as wide as the sidebar.
        let entry = |id: &'static str, icon: IconName, label: String| {
            Button::new(id)
                .ghost()
                .w_full()
                .justify_start()
                .disabled(!ready)
                .accessibility_label(label.clone())
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .child(Icon::new(icon).small().text_color(muted))
                        .child(label),
                )
        };
        v_flex()
            .w(px(270.))
            .flex_none()
            .h_full()
            .bg(bg)
            .border_r_1()
            .border_color(border)
            .pt(look::window_buttons(window))
            .child(
                h_flex()
                    .gap_2()
                    .px_4()
                    .py_2()
                    .child(look::mark(px(20.)))
                    .child(
                        div()
                            .font_family(mono)
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("pi desktop"),
                    ),
            )
            .child(
                v_flex()
                    .px_2()
                    .pb_3()
                    .child(
                        entry("new-session", IconName::Plus, "New session".into())
                            .disabled(!ready || self.is_making())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.new_session_here(window, cx);
                            })),
                    )
                    .child(
                        entry("add-folder", IconName::Folder, "Add folder".into()).on_click(
                            cx.listener(|this, _, window, cx| this.pick_folder(window, cx)),
                        ),
                    ),
            )
            .child(
                v_flex()
                    .id("sessions")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_2()
                    .gap_3()
                    .when(bar.archived, |list| {
                        list.child(card::title("Archived").flex_none().px_2().text_sm())
                    })
                    .when(empty, |list| {
                        list.child(hint(if bar.archived {
                            "Nothing is archived."
                        } else {
                            "Add the folder of a project to begin."
                        }))
                    })
                    .children(groups.iter().map(|g| self.render_group(g, cx))),
            )
            .child(
                v_flex()
                    .p_2()
                    .border_t_1()
                    .border_color(border)
                    .when(archived > 0 || bar.archived, |side| {
                        let (icon, label) = if bar.archived {
                            (IconName::ArrowLeft, "Back to sessions".to_owned())
                        } else {
                            (IconName::Inbox, format!("Archived ({archived})"))
                        };
                        side.child(entry("archived", icon, label).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.sidebar.archived = !this.sidebar.archived;
                                cx.notify();
                            },
                        )))
                    })
                    .child(
                        entry("model-providers", IconName::Cpu, "Model providers".into()).on_click(
                            cx.listener(|this, _, window, cx| {
                                this.show_providers(Purpose::Browse, window, cx);
                            }),
                        ),
                    )
                    .child(
                        entry("mcp-servers", IconName::Network, "MCP servers".into())
                            .on_click(cx.listener(|this, _, window, cx| this.show_mcp(window, cx))),
                    ),
            )
    }

    fn render_group(&self, group: &Group, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let (heading, mono) = (theme.warning, theme.mono_font_family.clone());
        let folder = group.folder.clone();
        let mut name = group.name.clone();
        if group.missing {
            name.push_str(" (missing)");
        }
        let path = SharedString::from(folder.clone());
        let id = |what: &str| SharedString::from(format!("{what}-{folder}"));
        let view = cx.entity();
        let menu = {
            let (folder, trust) = (folder.clone(), group.trust);
            Button::new(id("folder"))
                .icon(IconName::Ellipsis)
                .ghost()
                .xsmall()
                .accessibility_label("Folder options")
                .dropdown_menu(move |menu, _, _| {
                    let (a, b) = (folder.clone(), folder.clone());
                    // Only where the question came up before.
                    let trust = trust.map(|trusted| {
                        let label = if trusted {
                            "Stop using its Pi settings"
                        } else {
                            "Use its Pi settings"
                        };
                        item(label, &view, move |v, w, cx| {
                            let folder = a.clone();
                            v.on_host(
                                move |h| h.trust_folder(&folder, !trusted).map(|_| ()),
                                w,
                                cx,
                            );
                        })
                    });
                    let menu = match trust {
                        Some(trust) => menu.item(trust),
                        None => menu,
                    };
                    menu.item(item("Remove from the sidebar", &view, move |v, _, _| {
                        v.sidebar.asking = Some(Asking::RemoveFolder(b.clone()));
                    }))
                })
        };
        let add = {
            let folder = folder.clone();
            Button::new(id("new"))
                .icon(IconName::Plus)
                .ghost()
                .xsmall()
                .accessibility_label("New session")
                .tooltip("New session")
                .disabled(group.missing || self.is_making())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.new_session(folder.as_ref(), window, cx);
                }))
        };
        v_flex()
            .gap_0p5()
            .child(
                h_flex()
                    .px_2()
                    .gap_1()
                    .child(
                        div()
                            .id(id("name"))
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_family(mono)
                            .text_color(heading)
                            .tooltip(move |window, cx| Tooltip::new(path.clone()).build(window, cx))
                            // As Pi heads a list in the terminal.
                            .child(format!("[{name}]")),
                    )
                    .when(!self.sidebar.archived, |row| row.child(add).child(menu)),
            )
            .children(group.sessions.iter().map(|s| self.render_row(s, cx)))
    }

    fn render_row(&self, session: &SessionInfo, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let id = session.id.to_string();
        if let Some(renaming) = self.sidebar.renaming.as_ref().filter(|r| r.session == id) {
            return Input::new(&renaming.input).small().into_any_element();
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now = now.map_or(0, |d| d.as_millis() as u64);
        let (state, color) = match session.status {
            _ if session.archived => (ago(session.updated_at, now), theme.muted_foreground),
            _ if session.needs_input => ("Needs you".into(), theme.warning),
            Status::Working => ("Working…".into(), theme.primary),
            Status::Failed => ("Pi does not run".into(), theme.danger),
            _ => (ago(session.updated_at, now), theme.muted_foreground),
        };
        let current = self.current_session() == Some(&id);
        let view = cx.entity();
        let menu = {
            let session = session.clone();
            Button::new(SharedString::from(format!("options-{id}")))
                .icon(IconName::Ellipsis)
                .ghost()
                .xsmall()
                .accessibility_label("Session options")
                .dropdown_menu(move |menu, _, _| {
                    let one = || session.clone();
                    let (a, b, c, d) = (one(), one(), one(), one());
                    let rests = !session.needs_input && session.status != Status::Working;
                    let archive = if session.archived {
                        item("Restore", &view, move |v, w, cx| v.restore(&a, None, w, cx))
                    } else {
                        item("Archive", &view, move |v, w, cx| v.archive(&a, w, cx))
                    };
                    menu.item(item("Rename", &view, move |v, w, cx| {
                        v.start_renaming(&b, w, cx)
                    }))
                    .when(!session.archived, |menu| {
                        let fork = item("Fork…", &view, move |v, _, _| {
                            let from = d.clone();
                            let fork = Fork { from, before: None };
                            v.sidebar.asking = Some(Asking::Fork(Box::new(fork)));
                        });
                        menu.item(fork.disabled(!rests))
                    })
                    .item(archive)
                    .separator()
                    .item(
                        item("Delete…", &view, move |v, _, _| {
                            v.sidebar.asking = Some(Asking::Delete(c.clone()));
                        })
                        .danger(),
                    )
                })
        };
        let open = session.clone();
        h_flex()
            .id(SharedString::from(format!("session-{id}")))
            .gap_1()
            .px_2()
            .py_1()
            .rounded(theme.radius)
            .when(current, |row| row.bg(theme.sidebar_accent))
            .hover(|row| row.bg(theme.sidebar_accent))
            .on_click(cx.listener(move |this, _, window, cx| this.open(open.clone(), window, cx)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .child(title(session)),
            )
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(color)
                    .when(session.needs_input && !session.archived, |s| {
                        s.font_weight(FontWeight::BOLD)
                    })
                    .child(state),
            )
            .child(menu)
            .into_any_element()
    }

    fn start_renaming(
        &mut self,
        session: &SessionInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = session.title.clone().unwrap_or_default();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Empty: name it after its first message")
                .default_value(now)
        });
        cx.subscribe_in(
            &input,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => this.finish_renaming(window, cx),
                InputEvent::Blur => {
                    this.sidebar.renaming = None;
                    cx.notify();
                }
                _ => {}
            },
        )
        .detach();
        input.update(cx, |input, cx| input.focus(window, cx));
        self.sidebar.renaming = Some(Renaming {
            session: session.id.to_string(),
            input,
        });
    }

    fn finish_renaming(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(renaming) = self.sidebar.renaming.take() else {
            return;
        };
        let name = renaming.input.read(cx).value().to_string();
        self.rename(renaming.session, &name, window, cx);
        self.focus_prompt(window, cx);
        cx.notify();
    }

    /// The question before something that cannot simply be undone.
    pub fn render_asking(&self, asking: &Asking, cx: &mut Context<Self>) -> Stateful<Div> {
        let (question, why, yes) = match asking {
            Asking::Archive(s) => (
                format!("Archive “{}” while Pi works on it?", title(s)),
                "Pi stops what it is doing.".to_owned(),
                "Stop and archive",
            ),
            Asking::Delete(s) => (
                format!("Delete “{}”?", title(s)),
                format!(
                    "This deletes the conversation. Nothing in {} is touched.",
                    s.workspace.folder.as_str()
                ),
                "Delete",
            ),
            Asking::RemoveFolder(folder) => (
                format!("Remove {folder} from the sidebar?"),
                "Its sessions go to Archived, and Pi stops working on them. \
                 Nothing in the folder is touched."
                    .to_owned(),
                "Remove",
            ),
            Asking::Fork(fork) => {
                let (question, what) = match &fork.before {
                    Some(_) => (
                        "Fork from this message?".to_owned(),
                        "A new session gets everything before this message, and the message goes \
                         into its prompt box. The conversation goes back.",
                    ),
                    None => (
                        format!("Fork “{}”?", title(&fork.from)),
                        "A new session gets the whole conversation.",
                    ),
                };
                let files = "The files in the folder stay as they are now, and both sessions work \
                             on them.";
                (question, format!("{what} {files}"), "Fork")
            }
        };
        let is_loss = !matches!(asking, Asking::Fork(_));
        card::frame(cx)
            .id("asking")
            .child(card::title(&question))
            .child(div().text_sm().child(why))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("asking-yes")
                            .label(yes)
                            .map(|yes| if is_loss { yes.danger() } else { yes.primary() })
                            .on_click(cx.listener(|this, _, window, cx| this.confirm(window, cx))),
                    )
                    .child(
                        Button::new("asking-no")
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.sidebar.asking = None;
                                cx.notify();
                            })),
                    ),
            )
    }
}
