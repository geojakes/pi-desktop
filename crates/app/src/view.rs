//! The window: one session beside the list of all, and what stands in the way
//! of having one.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use futures::StreamExt;
use futures::channel::mpsc::unbounded;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::menu::AppMenuBar;
use gpui_kit::component::{ActiveTheme, Sizable, Theme, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pi_platform::files::canonical;
use pi_session::{
    ApiFailure, Changes, Diagnostics, Drafts, Effect, Host, Left, ListClient, ListUpdate, Message,
    Notices, Purpose, Reply, Room, SessionClient, SignIns, Starter, Update, When, provider_name,
};
use pi_session_protocol::{
    ChangeSession, CreateSession, ForkSession, PiCheck, Position, SessionInfo, Status, Workspace,
};

use crate::about;
use crate::card::{self, QuestionCard};
use crate::crash;
use crate::dock;
use crate::look;
use crate::mcp::McpScreen;
use crate::open::OpenSession;
use crate::prompt::{self, PromptBox, StopPi};
use crate::providers::ProvidersScreen;
use crate::review::ReviewScreen;
use crate::rows::Rows;
use crate::sidebar::{self, Asking, Fork, Sidebar};
use crate::transcript::{is_shown, render_item, render_message};
use crate::updates::UpdatesView;

const NO_MODEL: &str = "Pi has no model that it can use yet. Connect a provider, then send your \
                        message again.";

const CRASHED: &str = "Pi Desktop crashed the last time. Your sessions were not touched. Nothing \
                       was sent to anyone.";
const COPIED: &str = "The diagnostics are on the clipboard: versions and recent errors. They hold \
                      no keys, prompts, replies or file contents.";

pub struct AppView {
    starter: Starter,
    /// The folder the app was started with.
    folder: Option<PathBuf>,
    /// Names this window to the host.
    client: String,
    made: u32,
    host: HostState,
    /// The installed Pi.
    pi: Option<PiCheck>,
    /// The last run of the app ended in a crash.
    crashed: bool,
    pub updates: UpdatesView,
    pub notices: Rc<RefCell<Notices>>,
    /// The session of a notice that was clicked before the sessions were there.
    pub clicked: Option<String>,
    /// Why the last thing the user asked for did not work.
    pub problem: Option<String>,
    /// A session that is being made.
    making: bool,
    trust: Option<TrustQuestion>,
    pub session: Option<OpenSession>,
    /// Sessions that were open, until Pi has read what was sent to them.
    left: Left<OpenSession>,
    drafts: Drafts,
    pub sidebar: Sidebar,
    /// Keeps the sidebar up to date.
    _list: Option<(ListClient, Task<()>)>,
    card: Option<QuestionCard>,
    /// Shown in place of the session.
    pub providers: Option<ProvidersScreen>,
    /// The same.
    pub mcp: Option<McpScreen>,
    /// The same.
    pub review: Option<ReviewScreen>,
    pub sign_ins: SignIns,
    pub rows: Rows,
    /// Turns while Pi works.
    spinner: Option<Entity<look::Spinner>>,
    /// Where the system has none for all apps.
    pub menu_bar: Option<Entity<AppMenuBar>>,
}

enum HostState {
    Starting,
    Failed(String),
    Ready(Host),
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
        drafts: Drafts,
        folder: Option<PathBuf>,
        crashed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Theme::sync_system_appearance(Some(window), cx);
        cx.observe_window_appearance(window, |_, window, cx| {
            Theme::sync_system_appearance(Some(window), cx);
        })
        .detach();
        let started = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let starter_home = starter.home.clone();
        let mut view = Self {
            starter,
            folder,
            client: format!("app-{}-{}", std::process::id(), started.as_millis()),
            made: 0,
            host: HostState::Starting,
            pi: None,
            crashed,
            updates: UpdatesView::new(&starter_home),
            notices: Rc::new(RefCell::new(Notices::new(&starter_home))),
            clicked: None,
            problem: None,
            making: false,
            trust: None,
            session: None,
            left: Left::default(),
            drafts,
            sidebar: Sidebar::new(),
            _list: None,
            card: None,
            providers: None,
            mcp: None,
            review: None,
            sign_ins: SignIns::default(),
            rows: Rows::new(),
            spinner: None,
            menu_bar: None,
        };
        view.start_host(window, cx);
        view.watch_for_updates(window, cx);
        view.watch_clicks(window, cx);
        cx.observe_window_activation(window, |view, window, cx| {
            if window.is_window_active() {
                if let Some(session) = view.current_session().cloned() {
                    view.saw(&session, cx);
                }
                view.look_at_sign_ins(true, window, cx);
                view.look_at_changes(window, cx);
            }
        })
        .detach();
        // The times in the sidebar go on.
        cx.spawn(async move |this, cx| {
            let minute = std::time::Duration::from_secs(60);
            loop {
                cx.background_executor().timer(minute).await;
                let gone = this.update(cx, |view, cx| {
                    view.replace_old_host(cx);
                    cx.notify();
                });
                if gone.is_err() {
                    break;
                }
            }
        })
        .detach();
        view
    }

    /// Runs `work`, which may block, away from the window; then `then` in it.
    pub fn in_background<T: Send + 'static>(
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
            let mut sessions = host.sessions()?;
            let all = sessions.iter().map(|s| s.id.to_string()).collect();
            sessions.retain(|s| !s.archived);
            Ok((host, all, sessions))
        };
        type Started = Result<(Host, Vec<String>, Vec<SessionInfo>), ApiFailure>;
        let ready =
            |view: &mut Self, result: Started, window: &mut Window, cx: &mut Context<Self>| {
                let (host, all, sessions) = match result {
                    Ok(r) => r,
                    Err(e) => {
                        view.host = HostState::Failed(e.to_string());
                        return;
                    }
                };
                view.watch_list(host.clone(), window, cx);
                view.drafts.keep_only(|id| all.iter().any(|s| s == id));
                view.host = HostState::Ready(host);
                view.check_pi(window, cx);
                // A session that has used a model is asked by its next message.
                if sessions.iter().all(|s| s.provider.is_none()) {
                    view.show_providers(Purpose::Check, window, cx);
                }
                let clicked = view.clicked.take();
                let clicked = sessions.iter().find(|s| Some(&*s.id) == clicked.as_ref());
                if let Some(clicked) = clicked {
                    return view.open(clicked.clone(), window, cx);
                }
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
                    view.tell(&list, cx);
                    view.sidebar.list = list;
                    dock::show_waiting(view.sidebar.waiting());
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

    /// After an update, the host of the version before goes on until no
    /// session is busy.
    fn replace_old_host(&self, cx: &Context<Self>) {
        let Some(host) = self.host().filter(Host::is_outdated) else {
            return;
        };
        let replace = async move {
            if let Err(e) = host.update() {
                pi_session_wire::log!("pi-desktop: the background process was not replaced: {e}");
            }
        };
        cx.background_executor().spawn(replace).detach();
    }

    /// Finds out whether there is a Pi that the host can run.
    fn check_pi(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(host) = self.host() else { return };
        self.in_background(
            move || host.pi(true),
            |view, check, _, _| {
                // If the host does not answer, the session says so.
                if let Ok(check) = check {
                    view.pi = Some(check);
                }
            },
            window,
            cx,
        );
    }

    pub fn pi_version(&self) -> Option<String> {
        self.pi.as_ref()?.version.clone()
    }

    pub fn show_logs(&self, cx: &mut Context<Self>) {
        // The host's log is beside it.
        let log = crash::log_path(&self.starter.home);
        let log = [log, self.starter.log()];
        if let Some(log) = log.iter().find(|log| log.exists()) {
            cx.reveal_path(log);
        }
    }

    /// Puts what helps with a bug report on the clipboard.
    pub fn copy_diagnostics(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (host, starter) = (self.host(), self.starter.clone());
        let gather = move || {
            let host = host.as_ref();
            let diagnostics = Diagnostics {
                app: about::version(),
                system: system(),
                host: host.and_then(|host| host.info().ok()),
                pi: host.and_then(|host| host.pi(false).ok()),
                sessions: host
                    .and_then(|host| host.sessions().ok())
                    .unwrap_or_default(),
            };
            let logs = [crash::log_path(&starter.home), starter.log()];
            let user = std::env::home_dir().unwrap_or_default();
            diagnostics.text(&[&logs[0], &logs[1]], &user)
        };
        let copy = |view: &mut Self, text, _: &mut Window, cx: &mut Context<Self>| {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            view.problem = Some(COPIED.into());
        };
        self.in_background(gather, copy, window, cx);
    }

    /// In the folder of the shown session, or else in the first one.
    pub fn new_session_here(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.session.as_ref().map(|s| s.folder.clone());
        let first = self.sidebar.list.folders.iter().find(|f| !f.missing);
        let folder = shown.or_else(|| first.map(|f| PathBuf::from(&*f.path)));
        match folder {
            Some(folder) => self.new_session(&folder, window, cx),
            None => self.pick_folder(window, cx),
        }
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
                    self.leave();
                }
                self.left.take(&id);
                self.on_host(move |h| h.delete(&id), window, cx);
            }
            Some(Asking::RemoveFolder(folder)) => {
                self.on_host(move |h| h.remove_folder(&folder), window, cx);
            }
            Some(Asking::Fork(fork)) => self.fork(*fork, window, cx),
            None => {}
        }
        cx.notify();
    }

    /// Asks before the shown session is forked at a message of the user.
    pub fn ask_to_fork(&mut self, before: (Position, Message)) {
        let from = self.current_session();
        if let Some(from) = from.and_then(|id| self.sidebar.session(id)).cloned() {
            let before = Some(before);
            self.sidebar.asking = Some(Asking::Fork(Box::new(Fork { from, before })));
        }
    }

    /// Makes a session that goes on from another, and shows it.
    fn fork(&mut self, fork: Fork, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.host() else { return };
        if self.making {
            return;
        }
        self.made += 1;
        let Ok(key) = format!("{}-{}", self.client, self.made).parse() else {
            return;
        };
        self.making = true;
        self.problem = None;
        let (before, message) = fork.before.unzip();
        self.in_background(
            move || host.fork(&fork.from.id, &ForkSession { key, before }),
            |view, made, window, cx| {
                view.making = false;
                match made {
                    Ok(session) => {
                        if let Some(message) = message {
                            view.drafts.save(&session.id, message);
                        }
                        view.open(session, window, cx);
                    }
                    Err(e) => view.problem = Some(e.to_string()),
                }
            },
            window,
            cx,
        );
    }

    pub fn current_session(&self) -> Option<&String> {
        self.session.as_ref().map(|s| &s.room.id)
    }

    pub fn is_making(&self) -> bool {
        self.making || self.host().is_none()
    }

    pub fn focus_prompt(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(session) = &self.session {
            session.prompt.focus(window, cx);
        }
    }

    /// Shows a session. This must not make Pi start or do anything.
    pub fn open(&mut self, info: SessionInfo, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.host() else { return };
        if self.shown_providers().is_some() {
            self.providers = None;
        }
        self.mcp = None;
        self.review = None;
        let id = info.id.to_string();
        self.saw(&id, cx);
        if self.current_session() == Some(&id) {
            return self.focus_prompt(window, cx);
        }
        self.leave();
        self.problem = None;
        self.trust = None;
        self.sidebar.asking = None;
        self.rows = Rows::new();
        if let Some(session) = self.left.take(&id) {
            session.prompt.focus(window, cx);
            self.session = Some(session);
            self.look_at_changes(window, cx);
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
        let prompt = PromptBox::new(&id, self.drafts.load(&id), window, cx);
        prompt.focus(window, cx);
        self.session = Some(OpenSession {
            room: Room::new(id, client),
            folder: info.workspace.folder.as_str().into(),
            forked_at: info.forked_from.map(|from| from.at),
            changes: Changes::default(),
            prompt,
            drafts: self.drafts.clone(),
            drawn: RefCell::default(),
            _updates: updates,
        });
        cx.notify();
    }

    /// Asks the host, if what the session says may not be true any more.
    fn look_at_sign_ins(&mut self, is_back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let chat = self.session.as_ref().map(|s| &s.room.chat);
        let wanted = chat.is_some_and(|c| self.sign_ins.are_wanted(c, is_back));
        if wanted && self.providers.is_none() {
            self.show_providers(Purpose::Look, window, cx);
        }
    }

    /// The host told something about the providers that the session needs.
    pub fn sign_ins_told(&mut self, told: &Effect, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &mut self.session else {
            return;
        };
        if told.connected.is_some() {
            session.room.find_model();
        } else if session.room.is_behind(told) {
            let found = |view: &mut Self, _: &mut Window, _: &mut Context<Self>| {
                if let Some(session) = &mut view.session {
                    session.room.find_model();
                }
            };
            self.end_pi(found, window, cx);
        }
    }

    /// Whether the user is writing something, which must not be interrupted.
    pub fn is_typing(&self, cx: &App) -> bool {
        let typed = |s: &OpenSession| !s.prompt.message(cx).is_empty();
        self.session.as_ref().is_some_and(typed)
            || self.sidebar.is_renaming()
            || self.card.is_some()
            || self.mcp.is_some()
            || self.review.is_some()
    }

    /// The latest run ended because of a sign-in: why, and what helps.
    fn trouble_strip(&self, session: &OpenSession, cx: &mut Context<Self>) -> Option<Div> {
        let chat = &session.room.chat;
        let trouble = chat.trouble.as_ref().filter(|_| !chat.is_working())?;
        let strip = |text: String| look::strip(text, cx);
        if self.sign_ins.have_mended(trouble) {
            let name = provider_name(&trouble.provider);
            return Some(
                strip(format!(
                    "{name} is connected again. Pi had stopped before it was done."
                ))
                .child(
                    Button::new("carry-on")
                        .label("Continue")
                        .primary()
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(session) = &mut this.session {
                                session.room.carry_on();
                                this.rows.show_the_end();
                            }
                            cx.notify();
                        })),
                ),
            );
        }
        let trouble = trouble.clone();
        Some(
            strip(trouble.text()).child(
                Button::new("mend")
                    .label(self.sign_ins.remedy(&trouble))
                    .primary()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.show_providers(Purpose::Mend(trouble.clone()), window, cx);
                    })),
            ),
        )
    }

    /// Lets go of the open session, once all that was sent has arrived: what
    /// has not goes back into its draft.
    fn leave(&mut self) {
        self.card = None;
        if let Some(session) = self.session.take() {
            self.left.add(session);
        }
    }

    pub fn session_mut(&mut self, id: &str) -> Option<&mut OpenSession> {
        let shown = self.session.as_mut().filter(|s| s.room.id == id);
        shown.or_else(|| self.left.get_mut(id))
    }

    fn apply(
        &mut self,
        id: &str,
        updates: Vec<Update>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session_mut(id) else {
            return;
        };
        // What it knows about the folder is old after that.
        let is_done = |s: &OpenSession| s.room.chat.loaded && !s.room.chat.is_working();
        let was_done = is_done(session);
        session.apply(updates, window, cx);
        let ended = !was_done && is_done(session);
        self.left.let_go();
        let Some(session) = self.session.as_ref().filter(|s| s.room.id == id) else {
            return;
        };
        let first = session.room.chat.questions.first().map(|q| &q.dialog);
        if self.card.as_ref().map(|c| c.id()) != first.map(|d| d.id.as_str()) {
            self.card = first.map(|d| QuestionCard::new(d.clone(), window, cx));
        }
        self.look_at_sign_ins(false, window, cx);
        if ended {
            self.look_at_changes(window, cx);
        }
        cx.notify();
    }

    fn row(&mut self, i: usize, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(session) = &self.session else {
            return div().into_any_element();
        };
        let chat = &session.room.chat;
        let info = self.sidebar.session(&session.room.id);
        let can_fork = info.is_some_and(|info| !info.archived);
        let row = div().w_full().pb_4().text_size(px(15.));
        let row = match chat.transcript.items.get(i) {
            Some(item) if is_shown(item) => row.child(render_item(
                i,
                item,
                session,
                can_fork,
                &mut self.rows,
                window,
                cx,
            )),
            Some(_) => div(),
            None => {
                let message = chat.sending().nth(i - chat.transcript.items.len());
                row.opacity(0.6)
                    .children(message.map(|m| render_message(m, None, session, cx.theme())))
            }
        }
        .into_any_element();
        look::column(row).into_any_element()
    }

    /// Stops Pi, and then sends what is in the box to a new one.
    pub fn renew_pi(&mut self, when: When, window: &mut Window, cx: &mut Context<Self>) {
        let send = move |view: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            if let Some(session) = &mut view.session {
                session.room.chat.needs_model = false;
            }
            view.send(when, window, cx);
        };
        self.end_pi(send, window, cx);
    }

    /// Does `then` if the session is still open.
    fn end_pi(
        &mut self,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let host = self.host();
        let (Some(session), Some(host)) = (&mut self.session, host) else {
            return;
        };
        session.room.renewing = true;
        let id = session.room.id.clone();
        self.in_background(
            move || host.stop(&id).map(|_| id),
            move |view, stopped, window, cx| {
                let Some(session) = &mut view.session else {
                    return;
                };
                session.room.renewing = false;
                match stopped {
                    Ok(id) if id == session.room.id => then(view, window, cx),
                    Ok(_) => {}
                    Err(e) => view.problem = Some(e.to_string()),
                }
            },
            window,
            cx,
        );
        cx.notify();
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
        if let Some(answer) = session.room.chat.reply(card.id(), reply) {
            session.room.client.answer(answer);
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
                        let folder = canonical(&folder).unwrap_or(folder);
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
            Some(session) => session.room.doing().unwrap_or_default(),
            None => "No session yet".into(),
        }
    }

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let muted = cx.theme().muted_foreground;
        let mono = cx.theme().mono_font_family.clone();
        let folder = self.session.as_ref().map(|s| s.folder.clone());
        let info = self.current_session();
        let info = info.and_then(|id| self.sidebar.session(id));
        let title = match (info, &folder) {
            (Some(info), _) => sidebar::title(info),
            (None, Some(folder)) => folder.display().to_string(),
            _ => "Pi Desktop".into(),
        };
        // The original can be gone.
        let original = info.and_then(|info| info.forked_from.as_ref());
        let original = original.and_then(|from| self.sidebar.session(&from.session));
        let original = original.cloned().map(|original| {
            Button::new("original")
                .label("Show the original")
                .ghost()
                .small()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open(original.clone(), window, cx);
                }))
        });
        // What the session does stands above its prompt box.
        let line = match &folder {
            Some(folder) if !self.making => folder.display().to_string(),
            _ => self.status_text(),
        };
        look::bar()
            .child(
                div()
                    .flex_none()
                    .max_w(relative(0.5))
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    // The name of the folder is at its end.
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis_start()
                    .font_family(mono)
                    .text_xs()
                    .text_color(muted)
                    .child(line),
            )
            .children(original)
            .children(self.changes_button(cx))
    }

    /// Problems that the user can do something about.
    fn banners(&self, cx: &mut Context<Self>) -> Div {
        let update = self.update_banner(cx);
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
        let pi_problem = self.pi.as_ref().filter(|pi| !pi.ok);
        let pi_problem = pi_problem.and_then(|pi| pi.problem.clone());
        let no_model = self
            .session
            .as_ref()
            .is_some_and(|s| s.room.chat.needs_model && self.shown_providers().is_none());
        v_flex()
            .children(failed.map(|why| {
                row(why).child(
                    again("start-again")
                        .on_click(cx.listener(|this, _, window, cx| this.start_host(window, cx))),
                )
            }))
            .children(self.crashed.then(|| {
                row(CRASHED.into())
                    .child(
                        Button::new("crash-log")
                            .label("Show the log")
                            .on_click(cx.listener(|this, _, _, cx| this.show_logs(cx))),
                    )
                    .child(
                        Button::new("crash-dismiss")
                            .label("Dismiss")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.crashed = false;
                                cx.notify();
                            })),
                    )
            }))
            .children(pi_problem.map(|why| {
                row(why).child(
                    again("check-again")
                        .on_click(cx.listener(|this, _, window, cx| this.check_pi(window, cx))),
                )
            }))
            .children(no_model.then(|| {
                row(NO_MODEL.into()).child(
                    Button::new("connect-model")
                        .label("Connect a model")
                        .primary()
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.show_providers(Purpose::Start, window, cx);
                        })),
                )
            }))
            .children(update)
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
                    .font_family(cx.theme().mono_font_family.clone())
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
        let id = self.session.as_ref().map_or("", |s| s.room.id.as_str());
        let area = v_flex()
            .id(SharedString::from(format!("transcript-{id}")))
            .flex_1()
            .min_h_0();
        // The mark, and what to do first.
        let start = |area: Stateful<Div>, title: &'static str, hint: String| {
            area.items_center()
                .justify_center()
                .gap_3()
                .p_4()
                .child(look::mark(px(50.)))
                .child(
                    div()
                        .pt_2()
                        .font_family(theme.mono_font_family.clone())
                        .text_xl()
                        .child(title),
                )
                .child(
                    div()
                        .max_w_full()
                        .text_sm()
                        .text_center()
                        .text_color(theme.muted_foreground)
                        .child(hint),
                )
        };
        let Some(session) = &self.session else {
            let ready = self.host().is_some() && !self.making && self.trust.is_none();
            return area.when(ready, |area| {
                start(
                    area,
                    "Where should Pi work?",
                    "Choose the folder of a project.".into(),
                )
                .child(
                    Button::new("choose")
                        .label("Choose a folder")
                        .primary()
                        .on_click(cx.listener(|this, _, window, cx| this.pick_folder(window, cx))),
                )
            });
        };
        let chat = &session.room.chat;
        if self.rows.list.item_count() == 0 {
            let hint = format!("It works in {}.", session.folder.display());
            return area.when(chat.loaded, |area| start(area, "What should Pi do?", hint));
        }
        let row = cx.processor(|this, i, window, cx| this.row(i, window, cx));
        area.child(self.rows.draw(row))
    }

    /// Why the session can only be read now, and what may help.
    fn read_only(&self, session: &OpenSession, cx: &mut Context<Self>) -> Option<Div> {
        let row = |text: String| look::strip(text, cx);
        let info = self.sidebar.session(&session.room.id)?;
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

    /// What Pi does, where that is not plain to see.
    fn doing(&self, session: &OpenSession, cx: &App) -> Option<Div> {
        let text = session.room.doing()?;
        let theme = cx.theme();
        let chat = &session.room.chat;
        let asks = !chat.questions.is_empty();
        let color = match chat.status {
            _ if asks => theme.warning,
            Status::Failed => theme.danger,
            _ => theme.muted_foreground,
        };
        let spinner = self.spinner.clone().filter(|_| !asks);
        Some(
            h_flex()
                .gap_2()
                .px_1()
                .pb_2()
                .font_family(theme.mono_font_family.clone())
                .text_size(px(13.))
                .text_color(color)
                .children(spinner)
                .child(div().flex_1().min_w_0().child(text)),
        )
    }

    fn footer(&self, session: &OpenSession, cx: &mut Context<Self>) -> Div {
        let working = session.room.chat.is_working();
        if let Some(why) = self.read_only(session, cx).filter(|_| !working) {
            return why;
        }
        self.render_prompt(session, cx)
    }
}

impl Render for AppView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(session) = &mut self.session {
            let chat = &mut session.room.chat;
            let sending = chat.sending().count();
            self.rows.update(&mut chat.transcript, sending, cx);
            let turns = chat.is_working();
            if turns != self.spinner.is_some() {
                self.spinner = turns.then(|| cx.new(look::Spinner::new));
            }
        }
        let session = self.session.as_ref();
        let question = session.and_then(|s| {
            let first = s.room.chat.questions.first()?;
            let card = self.card.as_ref()?;
            Some(card.render(first, s.room.chat.questions.len(), cx))
        });
        let trust = self.trust.as_ref().map(|q| self.trust_card(q, cx));
        let asking = self.sidebar.asking.as_ref();
        let asking = asking.map(|a| self.render_asking(a, cx));
        let main = v_flex().flex_1().min_w_0().h_full();
        // What the sidebar asks is to be seen beside the providers too.
        let main = match self.shown_providers() {
            Some(screen) => main
                .child(self.banners(cx))
                .child(self.render_providers(screen, cx))
                .child(v_flex().flex_none().px_4().children(trust).children(asking)),
            None if self.mcp.is_some() => main
                .child(self.banners(cx))
                .children(self.mcp.as_ref().map(|screen| self.render_mcp(screen, cx)))
                .child(v_flex().flex_none().px_4().children(trust).children(asking)),
            None if self.review.is_some() => main
                .child(self.banners(cx))
                .children(self.review.as_ref().and_then(|s| self.render_review(s, cx)))
                .child(v_flex().flex_none().px_4().children(trust).children(asking)),
            None => main
                .child(self.header(cx))
                .child(self.banners(cx))
                .child(self.transcript(cx))
                .child(
                    v_flex()
                        .flex_none()
                        .px_4()
                        .pt_2()
                        .children(trust)
                        .children(asking)
                        .children(question)
                        .children(session.map(|s| {
                            let trouble = self.trouble_strip(s, cx);
                            look::column(
                                v_flex()
                                    .pb_4()
                                    .children(self.doing(s, cx))
                                    .children(trouble.map(|t| t.mb_2()))
                                    .child(self.footer(s, cx)),
                            )
                        })),
                ),
        };
        let sidebar = self.render_sidebar(window, cx);
        let theme = cx.theme();
        let menu_bar = self.menu_bar.clone().map(|bar| {
            div()
                .flex_none()
                .w_full()
                .h(px(32.))
                .px_1()
                .bg(theme.title_bar)
                .border_b_1()
                .border_color(theme.border)
                .child(bar)
        });
        v_flex()
            .key_context(prompt::WINDOW)
            .on_action(cx.listener(|this, _: &StopPi, window, cx| {
                // Escape in another field, such as an answer, is not for Pi.
                if this.sidebar.stop_renaming() {
                    return cx.notify();
                }
                if this.leave_providers(window, cx)
                    || this.leave_mcp(window, cx)
                    || this.leave_review(window, cx)
                {
                    return;
                }
                let writing = this.session.as_ref();
                let writing = writing.is_some_and(|s| s.prompt.is_focused(window, cx));
                if writing || this.card.is_none() {
                    this.stop_pi(cx);
                }
            }))
            .on_drop(cx.listener(|this, files: &ExternalPaths, window, cx| {
                let is_chat = this.mcp.is_none() && this.review.is_none();
                if this.shown_providers().is_none() && is_chat {
                    this.add_files(files.paths(), window, cx);
                }
            }))
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .children(menu_bar)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .items_start()
                    .child(sidebar)
                    .child(main),
            )
    }
}

/// What a program of the system prints.
#[cfg(unix)]
fn ask(program: &str, args: &[&str]) -> String {
    let out = std::process::Command::new(program).args(args).output();
    let out = out.map(|out| out.stdout).unwrap_or_default();
    String::from_utf8_lossy(&out).trim().to_owned()
}

/// Such as `10.0.26100.1742`.
#[cfg(windows)]
pub fn system_version() -> String {
    crate::windows::version()
}

/// Such as `15.6`, on macOS.
#[cfg(unix)]
pub fn system_version() -> String {
    if cfg!(target_os = "macos") {
        ask("/usr/bin/sw_vers", &["-productVersion"])
    } else {
        ask("uname", &["-r"])
    }
}

/// The name and version of the system, and the kind of processor.
fn system() -> String {
    let name = if cfg!(target_os = "macos") {
        "macOS"
    } else if cfg!(windows) {
        "Windows"
    } else {
        "Linux"
    };
    format!("{name} {}, {}", system_version(), std::env::consts::ARCH)
}

/// The sessions that are not archived, the latest first.
fn open_sessions(host: &Host) -> Result<Vec<SessionInfo>, ApiFailure> {
    let mut sessions = host.sessions()?;
    sessions.retain(|s| !s.archived);
    Ok(sessions)
}
