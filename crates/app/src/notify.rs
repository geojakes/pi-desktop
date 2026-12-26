//! Notifications of the system. macOS asks the user whether it may show them
//! when the first one comes.

use gpui_kit::*;
use pi_session::Notice;
use pi_session_protocol::SessionList;

use crate::view::AppView;

impl AppView {
    /// Tells the user what is new in `list`, if they do something else.
    pub fn tell(&mut self, list: &SessionList, cx: &mut Context<Self>) {
        let in_front = cx.active_window().is_some();
        for notice in self.notices.borrow_mut().look(list, in_front) {
            match notice {
                Notice::Show {
                    session,
                    title,
                    text,
                } => cx.show_system_notification(SystemNotification {
                    tag: session.into(),
                    title: title.into(),
                    body: text.into(),
                    actions: Vec::new(),
                }),
                Notice::Remove(session) => cx.dismiss_system_notification(&session).detach(),
            }
        }
    }

    /// The user looks at a session, so its notification can go.
    pub fn saw(&mut self, session: &str, cx: &mut Context<Self>) {
        self.notices.borrow_mut().seen(session);
        // It can be from before the app was started.
        cx.dismiss_system_notification(session).detach();
    }

    /// A click on a notification opens its session.
    pub fn watch_clicks(&mut self, window: &Window, cx: &mut Context<Self>) {
        let view = cx.weak_entity();
        let window = window.window_handle();
        cx.on_system_notification_response(move |clicked, cx| {
            cx.activate(true);
            let _ = window.update(cx, |_, window, cx| {
                window.activate_window();
                view.update(cx, |view, cx| {
                    let sessions = &view.sidebar.list.sessions;
                    let session = sessions.iter().find(|s| *s.id == *clicked.tag).cloned();
                    match session {
                        Some(session) => view.open(session, window, cx),
                        // They are not listed yet.
                        None if sessions.is_empty() => {
                            view.clicked = Some(clicked.tag.to_string());
                        }
                        None => {}
                    }
                })
            });
        });
    }
}
