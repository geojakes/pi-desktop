//! The box at the bottom of the window: what the user writes to Pi, what Pi
//! has not read yet, and the lists of commands, models and thinking levels.

use std::path::{Path, PathBuf};

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{
    Enter, Escape, IndentInline, Input, InputEvent, InputState, MoveDown, MoveUp, Textarea,
    TextareaState,
};
use gpui_kit::component::{ActiveTheme, Disableable, IconName, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pi_session::{Finder, Mention, Message, Model, Picture, When, mention};
use serde_json::json;

use crate::look;
use crate::open::OpenSession;
use crate::pictures::{self, Thumbnail};
use crate::view::AppView;

actions!(pi_desktop, [SendLater, StopPi]);

const CONTEXT: &str = "PromptBox";
pub const WINDOW: &str = "PiDesktop";

pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("alt-enter", SendLater, Some(CONTEXT)),
        KeyBinding::new("escape", StopPi, Some(WINDOW)),
    ]);
}

pub struct PromptBox {
    input: Entity<TextareaState>,
    pictures: Vec<Attached>,
    /// Files that are being read.
    reading: usize,
    /// What the user has to know about what they wrote.
    pub hint: Option<String>,
    list: List,
    finder: Finder,
    chosen: usize,
    scroll: ScrollHandle,
    _changes: Subscription,
}

struct Attached {
    picture: Picture,
    shown: Option<Thumbnail>,
}

/// The list above the box.
#[derive(Default)]
enum List {
    /// Slash commands or files, while the user types the name of one.
    #[default]
    Typing,
    /// Not until the text changes.
    Closed,
    Models {
        filter: Entity<InputState>,
        _changes: Subscription,
    },
    Levels,
}

#[derive(Clone)]
struct Row {
    label: String,
    detail: String,
    /// It is set now.
    current: bool,
    pick: Pick,
}

#[derive(Clone)]
enum Pick {
    Command(String),
    Model(Model),
    Level(String),
    File(String),
}

impl PromptBox {
    pub fn new(
        session: &str,
        draft: Message,
        window: &mut Window,
        cx: &mut Context<AppView>,
    ) -> Self {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 12)
                .submit_on_enter(true)
                .placeholder("Ask Pi, for example \"list the files here\"")
        });
        let id = session.to_owned();
        let changes = cx.subscribe_in(
            &input,
            window,
            move |this, _, event: &InputEvent, window, cx| match event {
                // With Shift, the box has just begun a new line.
                InputEvent::PressEnter { shift: false, .. } => this.send(When::Soon, window, cx),
                InputEvent::Change => this.prompt_changed(&id, window, cx),
                _ => {}
            },
        );
        let mut prompt = Self {
            input,
            pictures: Vec::new(),
            reading: 0,
            hint: None,
            list: List::default(),
            finder: Finder::default(),
            chosen: 0,
            scroll: ScrollHandle::new(),
            _changes: changes,
        };
        prompt.attach(draft.pictures);
        prompt.set_text(draft.text, window, cx);
        prompt
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<AppView>) {
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    pub fn is_focused(&self, window: &Window, cx: &App) -> bool {
        self.input.focus_handle(cx).is_focused(window)
    }

    fn text(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    pub fn message(&self, cx: &App) -> Message {
        Message {
            text: self.text(cx),
            pictures: self.pictures.iter().map(|a| a.picture.clone()).collect(),
        }
    }

    fn attach(&mut self, pictures: Vec<Picture>) {
        self.pictures.extend(pictures.into_iter().map(|picture| {
            let shown = Thumbnail::new(&picture);
            Attached { picture, shown }
        }));
    }

    /// Puts a message that did not get to Pi before what the user has
    /// written since.
    pub fn put_before(
        &mut self,
        mut back: Message,
        window: &mut Window,
        cx: &mut Context<AppView>,
    ) {
        back.add(self.message(cx));
        self.pictures.clear();
        self.attach(back.pictures);
        self.set_text(back.text, window, cx);
    }

    fn set_text(&self, text: String, window: &mut Window, cx: &mut Context<AppView>) {
        self.input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            // This leaves the cursor behind it.
            input.insert(text, window, cx);
        });
    }

    pub fn clear(&mut self, window: &mut Window, cx: &mut Context<AppView>) {
        self.pictures.clear();
        self.hint = None;
        self.set_text(String::new(), window, cx);
    }

    /// What the user has typed of a slash command's name.
    fn typed_command(&self, cx: &App) -> Option<String> {
        let text = self.text(cx);
        let name = text.strip_prefix('/')?;
        (!name.contains(char::is_whitespace) && !name.contains('/')).then(|| name.to_lowercase())
    }

    /// The file name that the user is typing.
    fn typed_mention(&self, cx: &App) -> Option<Mention> {
        let input = self.input.read(cx);
        Mention::at(&input.value(), input.cursor())
    }

    fn close_list(&mut self) {
        self.list = List::Closed;
        self.chosen = 0;
    }
}

impl OpenSession {
    /// What the list above the box offers. `None` if there is no list.
    fn rows(&self, cx: &App) -> Option<Vec<Row>> {
        let c = &self.room.chat.controls;
        let fits = |typed: &str, texts: &[&str]| {
            let one = |word: &str| texts.iter().any(|t| t.to_lowercase().contains(word));
            typed.split_whitespace().all(one)
        };
        let rows: Vec<Row> = match &self.prompt.list {
            List::Closed => return None,
            List::Typing => {
                let Some(typed) = self.prompt.typed_command(cx) else {
                    return self.found_files(cx);
                };
                let commands = c.commands.iter().flatten();
                let mut fitting: Vec<_> = commands.filter(|c| fits(&typed, &[&c.name])).collect();
                // Those that begin like it come first.
                fitting.sort_by_key(|c| !c.name.to_lowercase().starts_with(&typed));
                let row = |c: &pi_session::SlashCommand| Row {
                    label: format!("/{}", c.name),
                    detail: c.description.clone(),
                    current: false,
                    pick: Pick::Command(c.name.clone()),
                };
                fitting.into_iter().map(row).collect()
            }
            List::Models { filter, .. } => {
                let typed = filter.read(cx).value().to_lowercase();
                let models = c.models.iter().flatten();
                let same = |m: &Model| {
                    let now = c.model.as_ref();
                    now.is_some_and(|n| (&n.provider, &n.id) == (&m.provider, &m.id))
                };
                models
                    .filter(|m| fits(&typed, &[&m.name, &m.id, &m.provider]))
                    .map(|m| Row {
                        label: m.name.clone(),
                        detail: format!("{}/{}", m.provider, m.id),
                        current: same(m),
                        pick: Pick::Model(m.clone()),
                    })
                    .collect()
            }
            List::Levels => c
                .levels
                .iter()
                .flatten()
                .map(|level| Row {
                    label: level.clone(),
                    detail: String::new(),
                    current: c.level.as_ref() == Some(level),
                    pick: Pick::Level(level.clone()),
                })
                .collect(),
        };
        // Nothing fits, so this is no command: the user writes a path.
        let nothing = rows.is_empty() && c.commands.is_some();
        (!nothing || !matches!(self.prompt.list, List::Typing)).then_some(rows)
    }

    /// Files that fit what is typed. No list if there are none: "@" can be
    /// something else.
    fn found_files(&self, cx: &App) -> Option<Vec<Row>> {
        let mention = self.prompt.typed_mention(cx)?;
        let files = self.prompt.finder.list(&mention.typed)?;
        let row = |path: String| {
            let end = path.trim_end_matches('/').rfind('/').map_or(0, |i| i + 1);
            Row {
                label: path[end..].to_owned(),
                detail: path[..end].to_owned(),
                current: false,
                pick: Pick::File(path),
            }
        };
        Some(files.into_iter().map(row).collect())
    }

    /// The model that Return would choose. `None` if no models are shown.
    pub fn chosen_model(&self, cx: &App) -> Option<String> {
        if !matches!(self.prompt.list, List::Models { .. }) {
            return None;
        }
        let rows = self.rows(cx)?;
        let row = rows.get(self.prompt.chosen.min(rows.len().saturating_sub(1)));
        Some(row.map(|r| r.detail.clone()).unwrap_or_default())
    }

    /// The list of models can change while it is open. The choice stays on its
    /// model, or goes to the one in use.
    pub fn keep_chosen(&mut self, model: &str, cx: &App) {
        let rows = self.rows(cx).unwrap_or_default();
        let kept = rows.iter().position(|r| r.detail == model);
        let kept = kept.or_else(|| rows.iter().position(|r| r.current));
        self.prompt.chosen = kept.unwrap_or(0);
        self.prompt.scroll.scroll_to_item(self.prompt.chosen);
    }

    /// The list is Pi's to tell, and Pi has not yet.
    fn list_is_loading(&self, cx: &App) -> bool {
        let c = &self.room.chat.controls;
        match self.prompt.list {
            List::Typing if self.prompt.typed_command(cx).is_none() => true,
            List::Typing => c.commands.is_none(),
            List::Models { .. } => c.models.is_none(),
            List::Levels => c.levels.is_none(),
            List::Closed => false,
        }
    }

    /// Asks Pi for what the list shows.
    fn fill_list(&mut self, cx: &App) {
        match &self.prompt.list {
            List::Typing if self.prompt.typed_command(cx).is_some() => {
                self.room.ask("get_commands")
            }
            // While Pi starts, it can name models that the account does not
            // have, so its first answer must not stay.
            List::Models { .. } => self.room.ask_again("get_available_models"),
            List::Levels => self.room.ask("get_available_thinking_levels"),
            _ => {}
        }
    }
}

impl AppView {
    fn prompt_changed(&mut self, session: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session_mut(session) else {
            return;
        };
        session.prompt.hint = None;
        session.prompt.chosen = 0;
        session.prompt.list = List::Typing;
        session.fill_list(cx);
        session.save(cx);
        let id = session.room.id.clone();
        self.find_files(&id, window, cx);
        cx.notify();
    }

    /// Asks the host for the files that fit what the user types.
    fn find_files(&mut self, session: &str, window: &mut Window, cx: &mut Context<Self>) {
        let host = self.host();
        let (Some(host), Some(session)) = (host, self.session_mut(session)) else {
            return;
        };
        let Some(mention) = session.prompt.typed_mention(cx) else {
            session.prompt.finder.forget();
            return;
        };
        let Some(text) = session.prompt.finder.want(&mention.typed) else {
            return;
        };
        let id = session.room.id.clone();
        let asked = (id.clone(), text.clone());
        self.in_background(
            move || host.find_files(&asked.0, &asked.1),
            move |view, found, window, cx| {
                if let Some(session) = view.session_mut(&id) {
                    session.prompt.finder.found(text, found.ok());
                    view.find_files(&id, window, cx);
                }
            },
            window,
            cx,
        );
    }

    pub fn send(&mut self, when: When, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &mut self.session else {
            return;
        };
        let mut message = session.prompt.message(cx);
        message.text = message.text.trim().to_owned();
        if message.is_empty() || !session.room.can_send() || session.prompt.reading > 0 {
            return;
        }
        if let Some(name) = session.room.chat.controls.only_in_terminal(&message.text) {
            let instead = match name {
                "model" | "thinking" => " Choose it below the box.",
                "new" | "resume" | "name" => " Use the list of sessions on the left.",
                "login" => " Use Model providers on the left.",
                _ => "",
            };
            let hint = format!("/{name} works only in Pi's terminal, so it was not sent.{instead}");
            session.prompt.hint = Some(hint);
            return cx.notify();
        }
        if session.room.chat.needs_model && !session.room.chat.is_working() {
            // Pi reads the user's sign-ins only when it starts.
            return self.renew_pi(when, window, cx);
        }
        session.room.send(message, when);
        session.prompt.clear(window, cx);
        session.save(cx);
        self.rows.show_the_end();
        cx.notify();
    }

    /// Moves in the list above the box. False if there is none.
    fn move_in_list(&mut self, by: isize, cx: &mut Context<Self>) -> bool {
        let Some(session) = &mut self.session else {
            return false;
        };
        let Some(rows) = session.rows(cx).filter(|r| !r.is_empty()) else {
            return false;
        };
        let prompt = &mut session.prompt;
        let last = rows.len() - 1;
        prompt.chosen = prompt.chosen.min(last).saturating_add_signed(by).min(last);
        prompt.scroll.scroll_to_item(prompt.chosen);
        cx.notify();
        true
    }

    /// Takes the chosen row. False if Enter is for the box instead.
    fn pick_chosen(&mut self, tab: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(session) = &self.session else {
            return false;
        };
        let Some(rows) = session.rows(cx) else {
            return false;
        };
        let chosen = session.prompt.chosen.min(rows.len().saturating_sub(1));
        let Some(row) = rows.get(chosen).cloned() else {
            // Enter in an empty list of models does nothing. Nor does it send
            // half a file name while the host looks for it.
            return !matches!(session.prompt.list, List::Typing)
                || session.prompt.typed_mention(cx).is_some();
        };
        let typed = session.prompt.typed_command(cx);
        if let Pick::Command(name) = &row.pick
            && !tab
            && typed == Some(name.to_lowercase())
        {
            // All of it is there already.
            return false;
        }
        if let Pick::File(path) = &row.pick
            && !tab
            && session
                .prompt
                .typed_mention(cx)
                .is_some_and(|m| m.typed == *path)
        {
            return false;
        }
        self.pick(row.pick, window, cx);
        true
    }

    fn pick(&mut self, pick: Pick, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &mut self.session else {
            return;
        };
        match pick {
            Pick::Command(name) => {
                session.prompt.set_text(format!("/{name} "), window, cx);
                session.prompt.input.update(cx, |input, cx| {
                    input.focus(window, cx);
                });
                let id = session.room.id.clone();
                self.prompt_changed(&id, window, cx);
                return;
            }
            Pick::File(path) => {
                let Some(typed) = session.prompt.typed_mention(cx) else {
                    return;
                };
                session.prompt.input.update(cx, |input, cx| {
                    input.set_selections(vec![(typed.range, false)], cx);
                    input.replace(mention(&path), window, cx);
                    input.focus(window, cx);
                });
                let id = session.room.id.clone();
                self.prompt_changed(&id, window, cx);
                return;
            }
            Pick::Model(m) => session
                .room
                .set(json!({"type": "set_model", "provider": m.provider, "modelId": m.id})),
            Pick::Level(level) => {
                session
                    .room
                    .set(json!({"type": "set_thinking_level", "level": level}));
            }
        }
        session.prompt.close_list();
        session.prompt.focus(window, cx);
        cx.notify();
    }

    /// Closes the list above the box. False if there is none.
    fn close_list(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(session) = &mut self.session else {
            return false;
        };
        if session.rows(cx).is_none() {
            return false;
        }
        session.prompt.close_list();
        session.prompt.focus(window, cx);
        cx.notify();
        true
    }

    fn open_models(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(&self.session, Some(s) if matches!(s.prompt.list, List::Models { .. })) {
            self.close_list(window, cx);
            return;
        }
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Find a model"));
        let changes = cx.subscribe(&filter, |this, _, event: &InputEvent, cx| {
            if let (InputEvent::Change, Some(session)) = (event, &mut this.session) {
                session.prompt.chosen = 0;
                cx.notify();
            }
        });
        filter.update(cx, |filter, cx| filter.focus(window, cx));
        self.show_list(
            List::Models {
                filter,
                _changes: changes,
            },
            cx,
        );
    }

    fn open_levels(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(&self.session, Some(s) if matches!(s.prompt.list, List::Levels)) {
            self.close_list(window, cx);
            return;
        }
        self.show_list(List::Levels, cx);
        if let Some(session) = &self.session {
            session.prompt.focus(window, cx);
        }
    }

    fn show_list(&mut self, list: List, cx: &mut Context<Self>) {
        let Some(session) = &mut self.session else {
            return;
        };
        session.prompt.list = list;
        session.fill_list(cx);
        let rows = session.rows(cx).unwrap_or_default();
        session.prompt.chosen = rows.iter().position(|r| r.current).unwrap_or(0);
        session.prompt.scroll.scroll_to_item(session.prompt.chosen);
        cx.notify();
    }

    /// Takes pictures into the message. Pi reads other files itself, so it
    /// gets their paths.
    pub fn add_files(&mut self, files: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        let (pictures, others): (Vec<_>, Vec<_>) =
            files.iter().cloned().partition(|f| pictures::is_picture(f));
        let Some(session) = &self.session else {
            return;
        };
        if !others.is_empty() {
            let paths: Vec<_> = others.iter().map(|f| written(f)).collect();
            let text = format!("{} ", paths.join(" "));
            session.prompt.input.update(cx, |input, cx| {
                input.insert(text, window, cx);
                input.focus(window, cx);
            });
        }
        for file in pictures {
            let name = file.display().to_string();
            let read = move || {
                let bytes = std::fs::read(&file).map_err(|e| e.to_string())?;
                pictures::prepare(bytes)
            };
            self.add_picture(name, read, window, cx);
        }
    }

    fn add_picture(
        &mut self,
        name: String,
        read: impl FnOnce() -> Result<Picture, String> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = &mut self.session else {
            return;
        };
        session.prompt.reading += 1;
        let id = session.room.id.clone();
        self.in_background(
            read,
            move |view, picture, _, cx| {
                let Some(session) = view.session_mut(&id) else {
                    return;
                };
                session.prompt.reading -= 1;
                match picture {
                    Ok(picture) => session.prompt.attach(vec![picture]),
                    Err(e) => session.prompt.hint = Some(format!("Could not add {name}: {e}")),
                }
                session.save(cx);
            },
            window,
            cx,
        );
        cx.notify();
    }

    /// Takes pictures and files from the clipboard. False if it is for the
    /// box to paste.
    fn paste(&mut self, item: &ClipboardItem, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some((files, images)) = pasted(item) else {
            return false;
        };
        for bytes in images {
            let read = move || pictures::prepare(bytes);
            self.add_picture("the picture".into(), read, window, cx);
        }
        self.add_files(&files, window, cx);
        true
    }

    fn choose_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Add".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(files))) = picked.await {
                let _ = this.update_in(cx, |view, window, cx| view.add_files(&files, window, cx));
            }
        })
        .detach();
    }

    pub fn stop_pi(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = self.session.as_mut().filter(|s| s.room.chat.is_working()) {
            session.room.stop();
            cx.notify();
        }
    }

    pub fn render_prompt(&self, session: &OpenSession, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let prompt = &session.prompt;
        let chat = &session.room.chat;
        let working = chat.is_working();
        let view = cx.entity();
        let blind = !prompt.pictures.is_empty()
            && matches!(&chat.controls.model, Some(m) if m.sees_pictures == Some(false));
        let hint = prompt.hint.clone().or_else(|| {
            blind.then(|| "This model cannot see pictures. Choose another one below.".into())
        });
        // As in the terminal, the frame tells how much Pi thinks.
        let frame = look::thinking(chat.controls.level.as_deref(), &theme);
        v_flex()
            .key_context(CONTEXT)
            .gap_2()
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                if this.move_in_list(-1, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                if this.move_in_list(1, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, enter: &Enter, window, cx| {
                if !enter.shift && this.pick_chosen(false, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                if this.pick_chosen(true, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                if this.close_list(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(|this, _: &SendLater, window, cx| {
                this.send(When::Later, window, cx);
            }))
            .children(self.render_queue(session, cx))
            .children(self.render_list(session, cx))
            .children(hint.map(|hint| div().text_sm().text_color(theme.warning).child(hint)))
            .child(
                v_flex()
                    .gap_2()
                    .p_2()
                    .rounded(px(16.))
                    .border_1()
                    .border_color(frame)
                    .bg(theme.popover)
                    .children(self.render_pictures(session, cx).map(|p| p.px_2().pt_2()))
                    .child(
                        Textarea::new(&prompt.input)
                            .appearance(false)
                            .aria_label("Message to Pi")
                            .on_paste(move |item, window, cx| {
                                view.update(cx, |this, cx| this.paste(item, window, cx))
                            }),
                    )
                    .child(self.render_buttons(session, working, cx)),
            )
    }

    fn render_queue(&self, session: &OpenSession, cx: &mut Context<Self>) -> Option<Div> {
        let theme = cx.theme().clone();
        let queue = &session.room.chat.queue;
        let row = |(i, queued): (usize, pi_session::Queued)| {
            let when = match queued.when {
                When::Soon => "Next",
                When::Later => "When done",
            };
            let text = queued.text.lines().next().unwrap_or_default().to_owned();
            let remove = Button::new(("unqueue", i))
                .icon(IconName::Close)
                .ghost()
                .xsmall()
                .accessibility_label("Remove from the queue")
                .tooltip("Remove from the queue")
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(session) = &mut this.session {
                        session.room.unqueue(queued.clone());
                        cx.notify();
                    }
                }));
            h_flex()
                .gap_2()
                .text_sm()
                .child(
                    div()
                        .flex_none()
                        .w(px(88.))
                        .text_color(theme.muted_foreground)
                        .child(when),
                )
                .child(div().flex_1().min_w_0().truncate().child(text))
                .child(remove)
        };
        let rows: Vec<_> = queue.messages().enumerate().map(row).collect();
        (!queue.is_empty()).then(|| v_flex().gap_1().children(rows))
    }

    fn render_list(&self, session: &OpenSession, cx: &mut Context<Self>) -> Option<Div> {
        let rows = session.rows(cx)?;
        let prompt = &session.prompt;
        let theme = cx.theme().clone();
        let is_files = matches!(rows.first(), Some(row) if matches!(row.pick, Pick::File(_)));
        let note = if is_files {
            let partial = prompt.finder.is_partial();
            partial.then_some("This folder is very large, so some files cannot be found here.")
        } else if session.list_is_loading(cx) {
            Some(match (&prompt.list, prompt.typed_command(cx)) {
                (List::Typing, None) => "Looking for files…",
                _ => "Asking Pi…",
            })
        } else if rows.is_empty() {
            Some("Nothing fits.")
        } else {
            None
        };
        let chosen = prompt.chosen.min(rows.len().saturating_sub(1));
        let rows = rows.into_iter().enumerate().map(|(i, row)| {
            let pick = row.pick;
            h_flex()
                .id(("row", i))
                .flex_none()
                .gap_3()
                .px_2()
                .py_1()
                .rounded_md()
                .text_sm()
                .when(i == chosen, |r| r.bg(theme.accent))
                .hover(|r| r.bg(theme.accent))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.pick(pick.clone(), window, cx);
                }))
                .child(div().flex_none().child(row.label))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(theme.muted_foreground)
                        .child(row.detail),
                )
                .when(row.current, |r| {
                    r.child(div().text_color(theme.muted_foreground).child("in use"))
                })
        });
        let filter = match &prompt.list {
            List::Models { filter, .. } => Some(Input::new(filter).small()),
            _ => None,
        };
        Some(
            v_flex()
                .gap_1()
                .p_1()
                .rounded(theme.radius_lg)
                .border_1()
                .border_color(theme.border)
                .bg(theme.popover)
                .children(filter)
                .children(note.map(|note| {
                    div()
                        .px_2()
                        .py_1()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(note)
                }))
                .child(
                    v_flex()
                        .id("rows")
                        .max_h(px(240.))
                        .overflow_y_scroll()
                        .track_scroll(&prompt.scroll)
                        .children(rows),
                ),
        )
    }

    fn render_pictures(&self, session: &OpenSession, cx: &mut Context<Self>) -> Option<Div> {
        let prompt = &session.prompt;
        let theme = cx.theme().clone();
        if prompt.pictures.is_empty() && prompt.reading == 0 {
            return None;
        }
        let pictures = prompt.pictures.iter().enumerate().map(|(i, attached)| {
            let remove = Button::new(("remove-picture", i))
                .icon(IconName::Close)
                .xsmall()
                .accessibility_label("Remove the picture")
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(session) = &mut this.session
                        && i < session.prompt.pictures.len()
                    {
                        session.prompt.pictures.remove(i);
                        session.save(cx);
                        cx.notify();
                    }
                }));
            h_flex()
                .items_start()
                .gap_1()
                .children(attached.shown.as_ref().map(Thumbnail::render))
                .child(remove)
        });
        let pictures: Vec<_> = pictures.collect();
        Some(
            h_flex()
                .flex_wrap()
                .gap_2()
                .children(pictures)
                .when(prompt.reading > 0, |row| {
                    row.child(
                        div()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child("Reading…"),
                    )
                }),
        )
    }

    fn render_buttons(&self, session: &OpenSession, working: bool, cx: &mut Context<Self>) -> Div {
        let controls = &session.room.chat.controls;
        let can_send = session.room.can_send() && session.prompt.reading == 0;
        let model = controls
            .model
            .as_ref()
            .map_or("Model", |m| &m.name)
            .to_owned();
        let level = controls.level.as_ref().map_or_else(
            || "Thinking".to_owned(),
            |level| format!("Thinking: {level}"),
        );
        let small = |id: &'static str| Button::new(id).ghost().small();
        h_flex()
            .gap_1()
            // In a narrow window, they take two lines.
            .flex_wrap()
            .justify_end()
            .child(
                small("add-files")
                    .icon(IconName::Plus)
                    .accessibility_label("Add pictures or files")
                    .tooltip("Add pictures or files")
                    .on_click(cx.listener(|this, _, window, cx| this.choose_files(window, cx))),
            )
            .child(div().flex_1())
            .child(
                small("model")
                    .label(model)
                    .disabled(!session.room.can_send())
                    .on_click(cx.listener(|this, _, window, cx| this.open_models(window, cx))),
            )
            .child(
                small("level")
                    .label(level)
                    .disabled(!session.room.can_send())
                    .on_click(cx.listener(|this, _, window, cx| this.open_levels(window, cx))),
            )
            .when(working, |row| {
                row.child(
                    Button::new("stop")
                        .label("Stop")
                        .small()
                        .tooltip("Esc")
                        .on_click(cx.listener(|this, _, _, cx| this.stop_pi(cx))),
                )
                .child(
                    Button::new("send-later")
                        .label("Send when done")
                        .small()
                        .tooltip(if cfg!(target_os = "macos") {
                            "Option+Enter"
                        } else {
                            "Alt+Enter"
                        })
                        .disabled(!can_send)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.send(When::Later, window, cx);
                        })),
                )
            })
            .child(
                Button::new("send")
                    .icon(IconName::ArrowUp)
                    .accessibility_label("Send")
                    .tooltip("Send (Enter)")
                    .rounded(px(16.))
                    .primary()
                    .disabled(!can_send)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.send(When::Soon, window, cx);
                    })),
            )
    }
}

/// The files and the pictures in the clipboard. `None` if the box pastes its
/// text.
fn pasted(item: &ClipboardItem) -> Option<(Vec<PathBuf>, Vec<Vec<u8>>)> {
    let mut files = Vec::new();
    let mut images = Vec::new();
    let mut text = false;
    for entry in item.entries() {
        match entry {
            ClipboardEntry::String(s) => text |= !s.text().trim().is_empty(),
            ClipboardEntry::Image(image) => images.push(image.bytes.clone()),
            ClipboardEntry::ExternalPaths(paths) => files.extend_from_slice(paths.paths()),
        }
    }
    // Beside files, the Mac puts their names. Some apps put a picture of the
    // text beside it.
    let any = !files.is_empty() || !images.is_empty() && !text;
    any.then_some((files, images))
}

/// How a path is written in a message, so that Pi can tell where it ends.
fn written(path: &Path) -> String {
    let path = path.display().to_string();
    if path.contains(char::is_whitespace) {
        format!("\"{path}\"")
    } else {
        path
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use gpui_kit::{
        ClipboardEntry, ClipboardItem, ClipboardString, ExternalPaths, Image, ImageFormat,
    };

    use super::{pasted, written};

    #[test]
    fn copied_files_win_over_their_names() {
        let text = |t: &str| ClipboardEntry::String(ClipboardString::new(t.into()));
        let picture = || ClipboardEntry::Image(Image::from_bytes(ImageFormat::Png, vec![1]));
        let file = PathBuf::from("/a/notes.txt");
        let files =
            ClipboardEntry::ExternalPaths(ExternalPaths([file.clone()].into_iter().collect()));
        let pasted = |entries| pasted(&ClipboardItem { entries });

        assert_eq!(
            pasted(vec![files, text("notes.txt")]),
            Some((vec![file], vec![]))
        );
        assert_eq!(pasted(vec![text("a table"), picture()]), None);
        assert_eq!(
            pasted(vec![text(" "), picture()]),
            Some((vec![], vec![vec![1]]))
        );
        assert_eq!(pasted(vec![text("hi")]), None);
    }

    #[test]
    fn a_path_with_a_space_is_quoted() {
        assert_eq!(written(Path::new("/a/b.txt")), "/a/b.txt");
        assert_eq!(written(Path::new("/a/my notes.txt")), "\"/a/my notes.txt\"");
    }
}
