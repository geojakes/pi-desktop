//! The window: one session beside the list of all, and what stands in the way
//! of having one.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use futures::StreamExt;
use futures::channel::mpsc::unbounded;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme, Disableable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pi_session::{
    ApiFailure, Chat, Connection, Host, ListClient, ListUpdate, Reply, SessionClient, Starter,
    Update,
};
use pi_session_protocol::{ChangeSession, CreateSession, SessionInfo, Status, Workspace};
use serde_json::json;

use crate::card::{self, QuestionCard};
use crate::sidebar::{self, Asking, Sidebar};
use crate::transcript::{is_shown, render_item};

const NO_MODEL: &str = "Pi has no model that it can use yet. Run `pi` in a terminal, type /login \
                        and sign in. Then send your message again.";

pub struct AppView {
    starter: Starter,
    /// The folder the app was started with.
    folder: Option<PathBuf>,
    /// Names this window to the host.
    client: String,
    made: u32,
    host: HostState,
    /// What is wrong with the installed Pi.
    pi_problem: Option<String>,
    /// Why the last thing the user asked for did not work.
    problem: Option<String>,
    /// A session that is being made.
    making: bool,
    trust: Option<TrustQuestion>,
    session: Option<OpenSession>,
    /// Sessions that were open, until what was sent to them has arrived.
    leaving: Vec<OpenSession>,
    /// What the user has written and not sent in the other sessions.
    texts: HashMap<String, String>,
    pub sidebar: Sidebar,
    /// Keeps the sidebar up to date.
    _list: Option<(ListClient, Task<()>)>,
    card: Option<QuestionCard>,
    input: Entity<InputState>,
    scroll: ScrollHandle,
}

enum HostState {
    Starting,
    Failed(String),
    Ready(Host),
}

struct OpenSession {
    id: String,
    folder: PathBuf,
    chat: Chat,
    client: SessionClient,
    /// Pi is being stopped, to start with the user's new sign-ins.
    renewing: bool,
    /// Applies the client's updates. Goes away with the session, and with it
    /// any late update.
    _updates: Task<()>,
}

/// A folder with its own Pi settings, which the user has not decided on.
struct TrustQuestion {
    then: AfterTrust,
    folder: String,
    resources: Vec<String>,
}

/// What the user wanted when the question came up.
enum AfterTrust {
    Create(CreateSession),
    Restore(SessionInfo),
}

impl AppView {
    pub fn new(
        starter: Starter,
        folder: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Ask Pi, for example \"list the files here\"")
        });
        cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
            if let InputEvent::PressEnter {
                secondary: false,
                shift: false,
            } = event
            {
                this.send(window, cx);
            }
        })
        .detach();
        let started = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let mut view = Self {
            starter,
            folder,
            client: format!("app-{}-{}", std::process::id(), started.as_millis()),
            made: 0,
            host: HostState::Starting,
            pi_problem: None,
            problem: None,
            making: false,
            trust: None,
            session: None,
            leaving: Vec::new(),
            texts: HashMap::new(),
            sidebar: Sidebar::new(),
            _list: None,
            card: None,
            input,
            scroll: ScrollHandle::new(),
        };
        view.start_host(window, cx);
        // The times in the sidebar go on.
        cx.spawn(async move |this, cx| {
            let minute = std::time::Duration::from_secs(60);
            loop {
                cx.background_executor().timer(minute).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
        view
    }

    /// Runs `work`, which may block, away from the window; then `then` in it.
    fn in_background<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
        then: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let work = cx.background_executor().spawn(async move { work() });
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update_in(cx, |view, window, cx| {
                then(view, result, window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn start_host(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.host = HostState::Starting;
        let starter = self.starter.clone();
        let start = move || {
            let host = Host::start(starter)?;
            let sessions = open_sessions(&host)?;
            Ok((host, sessions))
        };
        type Started = Result<(Host, Vec<SessionInfo>), ApiFailure>;
        let ready =
            |view: &mut Self, result: Started, window: &mut Window, cx: &mut Context<Self>| {
                let (host, sessions) = match result {
                    Ok(r) => r,
                    Err(e) => {
                        view.host = HostState::Failed(e.to_string());
                        return;
                    }
                };
                view.watch_list(host.clone(), window, cx);
                view.host = HostState::Ready(host);
                view.check_pi(window, cx);
                match view.folder.clone() {
                    Some(folder) => view.open_folder(&folder, sessions, window, cx),
                    None => {
                        if let Some(latest) = sessions.into_iter().next() {
                            view.open(latest, window, cx);
                        }
                    }
                }
            };
        self.in_background(start, ready, window, cx);
        cx.notify();
    }

    fn watch_list(&mut self, host: Host, window: &mut Window, cx: &mut Context<Self>) {
        let (tx, mut rx) = unbounded::<ListUpdate>();
        let client = ListClient::connect(host, move |update| {
            let _ = tx.unbounded_send(update);
        });
        let updates = cx.spawn_in(window, async move |this, cx| {
            while let Some(update) = rx.next().await {
                // While the host is away, the open session says so.
                let ListUpdate::List(list) = update else {
                    continue;
                };
                let applied = this.update(cx, |view, cx| {
                    view.sidebar.list = list;
                    cx.notify();
                });
                if applied.is_err() {
                    break;
                }
            }
        });
        self._list = Some((client, updates));
    }

    pub fn host(&self) -> Option<Host> {
        match &self.host {
            HostState::Ready(host) => Some(host.clone()),
            _ => None,
        }
    }

    /// Finds out whether there is a Pi that the host can run.
    fn check_pi(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(host) = self.host() else { return };
        self.in_background(
            move || host.pi(true),
            |view, check, _, _| {
                // If the host does not answer, the session says so.
                if let Ok(check) = check {
                    view.pi_problem = check.problem.filter(|_| !check.ok);
                }
            },
            window,
            cx,
        );
    }

    /// The latest session in `folder`, or its first.
    fn open_folder(
        &mut self,
        folder: &Path,
        sessions: Vec<SessionInfo>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // `sessions` starts with the latest.
        let here = |s: &SessionInfo| Path::new(s.workspace.folder.as_str()) == folder;
        match sessions.into_iter().find(here) {
            Some(latest) => self.open(latest, window, cx),
            None => self.new_session(folder, window, cx),
        }
    }

    pub fn new_session(&mut self, folder: &Path, window: &mut Window, cx: &mut Context<Self>) {
        self.made += 1;
        let key = format!("{}-{}", self.client, self.made);
        let folder = folder.display().to_string();
        match (key.parse(), folder.parse()) {
            (Ok(key), Ok(folder)) => {
                let workspace = Workspace { folder };
                let request = CreateSession {
                    key,
                    workspace,
                    trust: None,
                };
                self.create(request, window, cx);
            }
            _ => self.problem = Some(format!("Pi cannot work in {folder}")),
        }
    }

    fn create(&mut self, request: CreateSession, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.host() else { return };
        if self.making {
            return;
        }
        self.making = true;
        self.trust = None;
        self.problem = None;
        self.in_background(
            move || (host.create(&request), request),
            |view, (made, request), window, cx| {
                view.making = false;
                match made {
                    Ok(session) => view.open(session, window, cx),
                    Err(ApiFailure::Refused(p)) if p.code == "trustNeeded" => {
                        view.trust = Some(TrustQuestion {
                            folder: request.workspace.folder.to_string(),
                            then: AfterTrust::Create(request),
                            resources: p.resources,
                        });
                    }
                    Err(e) => view.problem = Some(e.to_string()),
                }
            },
            window,
            cx,
        );
        cx.notify();
    }

    fn answer_trust(&mut self, trust: bool, window: &mut Window, cx: &mut Context<Self>) {
        let trust = Some(trust);
        match self.trust.take().map(|question| question.then) {
            Some(AfterTrust::Create(request)) => {
                self.create(CreateSession { trust, ..request }, window, cx);
            }
            Some(AfterTrust::Restore(session)) => self.restore(&session, trust, window, cx),
            None => {}
        }
    }

    /// Has the host do something. The sidebar then shows what changed.
    pub fn on_host(
        &mut self,
        work: impl FnOnce(&Host) -> Result<(), ApiFailure> + Send + 'static,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.host() else { return };
        self.problem = None;
        self.in_background(
            move || work(&host),
            |view, done, _, _| {
                if let Err(e) = done {
                    view.problem = Some(e.to_string());
                }
            },
            window,
            cx,
        );
    }

    pub fn rename(&mut self, session: String, name: &str, window: &Window, cx: &mut Context<Self>) {
        // The host shortens it further.
        let name: String = name.chars().take(200).collect();
        let Ok(name) = name.parse() else { return };
        let change = ChangeSession {
            title: Some(name),
            archived: None,
            trust: None,
        };
        self.on_host(move |h| h.change(&session, &change).map(|_| ()), window, cx);
    }

    /// Archives a session, after a question if Pi is at work.
    pub fn archive(&mut self, session: &SessionInfo, window: &Window, cx: &mut Context<Self>) {
        // As it is now, not when the menu was opened.
        let now = self.sidebar.session(&session.id).unwrap_or(session);
        if now.needs_input || now.status == Status::Working {
            self.sidebar.asking = Some(Asking::Archive(now.clone()));
        } else {
            self.archive_now(session.id.to_string(), window, cx);
        }
    }

    fn archive_now(&mut self, id: String, window: &Window, cx: &mut Context<Self>) {
        let change = ChangeSession {
            title: None,
            archived: Some(true),
            trust: None,
        };
        self.on_host(move |h| h.change(&id, &change).map(|_| ()), window, cx);
    }

    /// Restores an archived session and shows it.
    pub fn restore(
        &mut self,
        session: &SessionInfo,
        trust: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(host) = self.host() else { return };
        self.problem = None;
        self.trust = None;
        let id = session.id.to_string();
        let change = ChangeSession {
            title: None,
            archived: Some(false),
            trust,
        };
        let session = session.clone();
        self.in_background(
            move || host.change(&id, &change),
            |view, done, window, cx| match done {
                Ok(session) => {
                    view.sidebar.archived = false;
                    view.open(session, window, cx);
                }
                Err(ApiFailure::Refused(p)) if p.code == "trustNeeded" => {
                    view.trust = Some(TrustQuestion {
                        folder: session.workspace.folder.to_string(),
                        then: AfterTrust::Restore(session),
                        resources: p.resources,
                    });
                }
                Err(e) => view.problem = Some(e.to_string()),
            },
            window,
            cx,
        );
    }

    /// Does what the user was asked about.
    pub fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.sidebar.asking.take() {
            Some(Asking::Archive(s)) => self.archive_now(s.id.to_string(), window, cx),
            Some(Asking::Delete(s)) => {
                let id = s.id.to_string();
                if self.current_session() == Some(&id) {
                    self.leave(window, cx);
                }
                self.leaving.retain(|s| s.id != id);
                self.texts.remove(&id);
                self.on_host(move |h| h.delete(&id), window, cx);
            }
            Some(Asking::RemoveFolder(folder)) => {
                self.on_host(move |h| h.remove_folder(&folder), window, cx);
            }
            None => {}
        }
        cx.notify();
    }

    pub fn current_session(&self) -> Option<&String> {
        self.session.as_ref().map(|s| &s.id)
    }

    pub fn is_making(&self) -> bool {
        self.making || self.host().is_none()
    }

    pub fn focus_prompt(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    /// Shows a session. This must not make Pi start or do anything.
    pub fn open(&mut self, info: SessionInfo, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.host() else { return };
        let id = info.id.to_string();
        if self.current_session() == Some(&id) {
            return self.focus_prompt(window, cx);
        }
        self.leave(window, cx);
        self.problem = None;
        self.trust = None;
        self.sidebar.asking = None;
        self.scroll = ScrollHandle::new();
        let text = self.texts.remove(&id).unwrap_or_default();
        self.set_text(&text, window, cx);
        self.focus_prompt(window, cx);
        if let Some(i) = self.leaving.iter().position(|s| s.id == id) {
            self.session = Some(self.leaving.remove(i));
            // Draws the card, if there is a question.
            return self.apply(&id, Vec::new(), window, cx);
        }
        let (tx, mut rx) = unbounded::<Update>();
        let client = SessionClient::connect(host, &id, &self.client, move |update| {
            let _ = tx.unbounded_send(update);
        });
        // Updates come from the client's thread. All that are there are
        // applied before the window is drawn again.
        let of = id.clone();
        let updates = cx.spawn_in(window, async move |this, cx| {
            while let Some(first) = rx.next().await {
                let mut batch = vec![first];
                while let Ok(more) = rx.try_recv() {
                    batch.push(more);
                }
                let applied =
                    this.update_in(cx, |view, window, cx| view.apply(&of, batch, window, cx));
                if applied.is_err() {
                    break;
                }
            }
        });
        self.session = Some(OpenSession {
            id,
            folder: info.workspace.folder.as_str().into(),
            chat: Chat::new(),
            client,
            renewing: false,
            _updates: updates,
        });
        cx.notify();
    }

    /// Closes the session that is shown, and keeps what was not sent in it.
    fn leave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.card = None;
        let Some(session) = self.session.take() else {
            return;
        };
        let text = self.input.read(cx).value().to_string();
        self.set_text("", window, cx);
        self.texts.insert(session.id.clone(), text);
        if session.chat.sending().is_some() {
            self.leaving.push(session);
        }
    }

    fn set_text(&self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = text.to_owned();
        self.input.update(cx, |input, cx| {
            // `insert` leaves the cursor after the text.
            input.set_value("", window, cx);
            input.insert(text, window, cx);
        });
    }

    fn apply(
        &mut self,
        id: &str,
        updates: Vec<Update>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.current_session().is_none_or(|current| current != id) {
            return self.apply_to_left(id, updates);
        }
        let Some(session) = &mut self.session else {
            return;
        };
        // Someone who scrolled up to read stays there.
        let follow = self.scroll.offset().y <= px(40.) - self.scroll.max_offset().y;
        // The prompts that did not reach Pi: the user gets them back.
        let back: Vec<_> = updates
            .into_iter()
            .filter_map(|u| session.chat.apply(u))
            .collect();
        for text in back {
            let typed = self.input.read(cx).value().to_string();
            self.set_text(&before(&text, &typed), window, cx);
        }
        let Some(session) = &self.session else {
            return;
        };
        let first = session.chat.questions.first().map(|q| &q.dialog);
        if self.card.as_ref().map(|c| c.id()) != first.map(|d| d.id.as_str()) {
            self.card = first.map(|d| QuestionCard::new(d.clone(), window, cx));
        }
        if follow {
            self.scroll.scroll_to_bottom();
        }
        cx.notify();
    }

    /// Updates of a session that the user has left. What did not reach Pi is
    /// there when they come back.
    fn apply_to_left(&mut self, id: &str, updates: Vec<Update>) {
        let Some(session) = self.leaving.iter_mut().find(|s| s.id == id) else {
            return;
        };
        for update in updates {
            if let Some(text) = session.chat.apply(update) {
                let typed = self.texts.entry(id.to_owned()).or_default();
                *typed = before(&text, typed);
            }
        }
        self.leaving.retain(|s| s.chat.sending().is_some());
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().trim().to_owned();
        let host = self.host();
        let (Some(session), Some(host)) = (&mut self.session, host) else {
            return;
        };
        if text.is_empty() || !session.can_send() {
            return;
        }
        if session.chat.needs_model {
            // Pi reads the user's sign-ins only when it starts.
            session.renewing = true;
            let id = session.id.clone();
            self.in_background(
                move || host.stop(&id).map(|_| id),
                |view, stopped, window, cx| {
                    let Some(session) = &mut view.session else {
                        return;
                    };
                    session.renewing = false;
                    match stopped {
                        Ok(id) if id == session.id => {
                            session.chat.needs_model = false;
                            view.send(window, cx);
                        }
                        Ok(_) => {}
                        Err(e) => view.problem = Some(e.to_string()),
                    }
                },
                window,
                cx,
            );
            cx.notify();
            return;
        }
        let prompt = json!({"type": "prompt", "message": text});
        let key = session.client.send(prompt);
        session.chat.prompt_sent(key, text);
        self.scroll.scroll_to_bottom();
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    fn stop(&mut self) {
        if let Some(session) = &self.session {
            session.client.send(json!({"type": "abort"}));
        }
    }

    pub fn answer_with_field(&mut self, cx: &mut Context<Self>) {
        if let Some(reply) = self.card.as_ref().and_then(|c| c.typed(cx)) {
            self.answer(&reply, cx);
        }
    }

    /// Answers the question on the card.
    pub fn answer(&mut self, reply: &Reply, cx: &mut Context<Self>) {
        let (Some(session), Some(card)) = (&mut self.session, &self.card) else {
            return;
        };
        if let Some(answer) = session.chat.reply(card.id(), reply) {
            session.client.answer(answer);
            cx.notify();
        }
    }

    pub fn pick_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(folder) = paths.into_iter().next() else {
                return;
            };
            let _ = this.update_in(cx, |view, window, cx| {
                let Some(host) = view.host() else { return };
                view.in_background(
                    move || {
                        let folder = folder.canonicalize().unwrap_or(folder);
                        open_sessions(&host).map(|sessions| (folder, sessions))
                    },
                    |view, found, window, cx| match found {
                        Ok((folder, sessions)) => view.open_folder(&folder, sessions, window, cx),
                        Err(e) => view.problem = Some(e.to_string()),
                    },
                    window,
                    cx,
                );
            });
        })
        .detach();
    }

    fn status_text(&self) -> String {
        match &self.host {
            HostState::Starting => return "Starting…".into(),
            HostState::Failed(_) => return "Pi Desktop could not start".into(),
            HostState::Ready(_) if self.making => return "Making a session…".into(),
            HostState::Ready(_) => {}
        }
        match &self.session {
            Some(session) => session.status_text(),
            None => "No session yet".into(),
        }
    }

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let folder = self.session.as_ref().map(|s| s.folder.clone());
        let info = self.current_session();
        let info = info.and_then(|id| self.sidebar.session(id));
        let title = match (info, &folder) {
            (Some(info), _) => sidebar::title(info),
            (None, Some(folder)) => folder.display().to_string(),
            _ => "Pi Desktop".into(),
        };
        let mut line = self.status_text();
        if let Some(folder) = &folder {
            line = format!("{line} · {}", folder.display());
        }
        h_flex()
            .gap_3()
            .px_4()
            .py_2()
            .border_b_1()
            .border_color(theme.border)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(line),
                    ),
            )
    }

    /// Problems that the user can do something about.
    fn banners(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let row = |text: String| {
            h_flex()
                .gap_3()
                .px_4()
                .py_2()
                .text_sm()
                .border_b_1()
                .border_color(theme.border)
                .bg(theme.secondary)
                .child(div().flex_1().min_w_0().child(text))
        };
        let again = |id: &'static str| Button::new(id).label("Try again");
        let failed = match &self.host {
            HostState::Failed(why) => Some(why.clone()),
            _ => None,
        };
        let no_model = self.session.as_ref().is_some_and(|s| s.chat.needs_model);
        v_flex()
            .children(failed.map(|why| {
                row(why).child(
                    again("start-again")
                        .on_click(cx.listener(|this, _, window, cx| this.start_host(window, cx))),
                )
            }))
            .children(self.pi_problem.clone().map(|why| {
                row(why).child(
                    again("check-again")
                        .on_click(cx.listener(|this, _, window, cx| this.check_pi(window, cx))),
                )
            }))
            .children(no_model.then(|| row(NO_MODEL.into())))
            .children(self.problem.clone().map(|why| {
                row(why).child(
                    Button::new("dismiss")
                        .label("Dismiss")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.problem = None;
                            cx.notify();
                        })),
                )
            }))
    }

    fn trust_card(&self, question: &TrustQuestion, cx: &mut Context<Self>) -> Stateful<Div> {
        let folder = &question.folder;
        card::frame(cx)
            .id("trust")
            .child(card::title(&format!("Do you trust {folder}?")))
            .child(div().text_sm().child(
                "This project has its own Pi settings. They can run programs on this computer \
                 and change what Pi does, so use them only if you trust who made them:",
            ))
            .child(
                v_flex()
                    .id("trust-files")
                    .max_h(px(160.))
                    .overflow_y_scroll()
                    .text_sm()
                    .font_family("monospace")
                    .children(question.resources.iter().cloned()),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(Button::new("trust-yes").label("Use them").on_click(
                        cx.listener(|this, _, window, cx| this.answer_trust(true, window, cx)),
                    ))
                    .child(Button::new("trust-no").label("Open without them").on_click(
                        cx.listener(|this, _, window, cx| this.answer_trust(false, window, cx)),
                    ))
                    .child(
                        Button::new("trust-cancel")
                            .label("Cancel")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.trust = None;
                                cx.notify();
                            })),
                    ),
            )
    }

    fn transcript(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let theme = cx.theme().clone();
        let id = self.session.as_ref().map_or("", |s| s.id.as_str());
        let area = v_flex()
            .id(SharedString::from(format!("transcript-{id}")))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .p_4()
            .gap_3();
        let hint = |text: &'static str| div().text_color(theme.muted_foreground).child(text);
        let Some(session) = &self.session else {
            let ready = self.host().is_some() && !self.making && self.trust.is_none();
            return area.when(ready, |area| {
                area.items_center()
                    .justify_center()
                    .child(hint("Choose the folder of a project. Pi works in it."))
                    .child(
                        Button::new("choose")
                            .label("Choose a folder")
                            .primary()
                            .on_click(
                                cx.listener(|this, _, window, cx| this.pick_folder(window, cx)),
                            ),
                    )
            });
        };
        let chat = &session.chat;
        let items = chat.transcript.items.iter().enumerate();
        let items = items.filter(|(_, item)| is_shown(item));
        area.when(chat.loaded && chat.transcript.items.is_empty(), |area| {
            area.child(hint(
                "Pi runs in the folder above. Ask it something to start.",
            ))
        })
        .children(items.map(|(i, item)| render_item(i, item, &theme)))
        .children(chat.sending().map(|text| {
            let item = pi_session::TranscriptItem::User(text.to_owned());
            div()
                .opacity(0.6)
                .child(render_item(usize::MAX, &item, &theme))
        }))
    }

    /// Why the session can only be read now, and what may help.
    fn read_only(&self, session: &OpenSession, cx: &mut Context<Self>) -> Option<Div> {
        let row = |text: String| {
            h_flex()
                .gap_3()
                .p_3()
                .border_t_1()
                .border_color(cx.theme().border)
                .text_sm()
                .child(div().flex_1().min_w_0().child(text))
        };
        let info = self.sidebar.session(&session.id)?;
        let folder = info.workspace.folder.as_str();
        if info.archived {
            let info = info.clone();
            let restore = Button::new("restore").label("Restore").on_click(
                cx.listener(move |this, _, window, cx| this.restore(&info, None, window, cx)),
            );
            return Some(row("This session is archived.".into()).child(restore));
        }
        let missing = self.sidebar.is_missing(folder);
        missing.then(|| {
            row(format!(
                "{folder} is not there any more, so Pi cannot work on this. \
                 It goes on if you put the folder back."
            ))
        })
    }

    fn footer(&self, session: &OpenSession, cx: &mut Context<Self>) -> Div {
        let working = session.chat.is_working();
        if let Some(why) = self.read_only(session, cx).filter(|_| !working) {
            return why;
        }
        h_flex()
            .gap_2()
            .p_3()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(div().flex_1().child(Input::new(&self.input)))
            .child(if working {
                Button::new("stop")
                    .label("Stop")
                    .on_click(cx.listener(|this, _, _, _| this.stop()))
            } else {
                Button::new("send")
                    .label("Send")
                    .primary()
                    .disabled(!session.can_send())
                    .on_click(cx.listener(|this, _, window, cx| this.send(window, cx)))
            })
    }
}

impl OpenSession {
    fn can_send(&self) -> bool {
        let gone = matches!(self.chat.connection, Connection::Gone(_));
        // Before it is loaded, it is not known whether Pi is busy.
        self.chat.loaded && !gone && !self.renewing && !self.chat.is_working()
    }

    fn status_text(&self) -> String {
        match &self.chat.connection {
            Connection::Connecting => return "Opening…".into(),
            Connection::Lost(why) => return format!("Connecting again… ({why})"),
            Connection::Gone(why) => return format!("This session cannot be opened: {why}"),
            Connection::Live if !self.chat.loaded => return "Opening…".into(),
            Connection::Live => {}
        }
        match self.chat.status {
            _ if !self.chat.questions.is_empty() => "Pi needs your answer",
            _ if self.chat.is_compacting() => "Pi is compacting the conversation…",
            _ if self.chat.is_working() || self.renewing => "Pi is working…",
            Status::Starting | Status::Restarting => "Starting Pi…",
            Status::Failed => "Pi does not run",
            // A stopped Pi starts by itself with the next message.
            _ => "Ready",
        }
        .into()
    }
}

impl Render for AppView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let session = self.session.as_ref();
        let question = session.and_then(|s| {
            let first = s.chat.questions.first()?;
            let card = self.card.as_ref()?;
            Some(card.render(first, s.chat.questions.len(), cx))
        });
        let trust = self.trust.as_ref().map(|q| self.trust_card(q, cx));
        let asking = self.sidebar.asking.as_ref();
        let asking = asking.map(|a| self.render_asking(a, cx));
        let main = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(self.header(cx))
            .child(self.banners(cx))
            .child(self.transcript(cx))
            .children(trust)
            .children(asking)
            .children(question)
            .children(session.map(|s| self.footer(s, cx)));
        let sidebar = self.render_sidebar(cx);
        let theme = cx.theme();
        h_flex()
            .size_full()
            .items_start()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(sidebar)
            .child(main)
    }
}

/// A prompt that comes back, before what the user has typed since.
fn before(text: &str, typed: &str) -> String {
    format!("{text} {typed}").trim_end().to_owned()
}

/// The sessions that are not archived, the latest first.
fn open_sessions(host: &Host) -> Result<Vec<SessionInfo>, ApiFailure> {
    let mut sessions = host.sessions()?;
    sessions.retain(|s| !s.archived);
    Ok(sessions)
}
