//! The screen with the MCP servers of the user's Pi.

use futures::StreamExt;
use futures::channel::mpsc::unbounded;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme, Disableable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pi_session::{
    McpClient, McpIntent, McpServers, McpStep, McpUpdate, Typed, describe_server, is_address,
    new_server, server_actions, server_confirmation,
};
use pi_session_protocol::{McpClientMessage, McpServer, McpServerState};

use crate::look::{self, COLUMN};
use crate::providers::STAY;
use crate::view::AppView;

const WHERE_KEYS_ARE: &str = if cfg!(target_os = "macos") {
    "is kept in your Keychain."
} else {
    "is kept in Pi's settings, which only you can read, and is not shown."
};

/// Closing it cancels what is being done.
pub struct McpScreen {
    servers: McpServers,
    client: Option<McpClient>,
    form: Option<Form>,
    focus: FocusHandle,
    cancel_focus: FocusHandle,
    /// Its items are the servers.
    scroll: ScrollHandle,
    _updates: Task<()>,
}

/// A server that the user is adding.
struct Form {
    name: Entity<InputState>,
    target: Entity<InputState>,
    /// For an address.
    token: Entity<InputState>,
    /// The names and values of headers or variables.
    more: Vec<(Entity<InputState>, Entity<InputState>)>,
    /// What is wrong with it.
    problem: Option<String>,
}

impl McpScreen {
    fn send(&mut self, message: Option<McpClientMessage>) {
        if let (Some(message), Some(client)) = (message, &mut self.client) {
            client.send(&message);
        }
    }

    /// A question or a page below its server can be out of sight.
    fn scroll_to_step(&self) {
        let mut list = self.servers.list.iter().flatten();
        if let Some((name, _)) = &self.servers.step
            && let Some(row) = list.position(|s| *s.name == **name)
        {
            self.scroll.scroll_to_item(row);
        }
    }
}

impl AppView {
    pub fn show_mcp(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.host() else { return };
        // The old one goes first: it has a connection.
        self.mcp = None;
        self.providers = None;
        self.review = None;
        let (tx, mut rx) = unbounded::<McpUpdate>();
        let connect = cx.background_executor().spawn(async move {
            McpClient::connect(&host, move |update| {
                let _ = tx.unbounded_send(update);
            })
        });
        let updates = cx.spawn_in(window, async move |this, cx| {
            let connected = connect.await;
            let shown = this.update_in(cx, |view, window, cx| match connected {
                Ok(client) => {
                    if let Some(screen) = &mut view.mcp {
                        screen.client = Some(client);
                    }
                    view.look_at_mcp(cx);
                }
                Err(e) => view.apply_mcp(Err(e.to_string()), window, cx),
            });
            if shown.is_err() {
                return;
            }
            while let Some(update) = rx.next().await {
                let applied = this.update_in(cx, |view, window, cx| {
                    view.apply_mcp(update, window, cx);
                });
                if applied.is_err() {
                    break;
                }
            }
        });
        let screen = McpScreen {
            servers: McpServers::default(),
            client: None,
            form: None,
            focus: cx.focus_handle(),
            cancel_focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            _updates: updates,
        };
        screen.focus.focus(window, cx);
        self.mcp = Some(screen);
        cx.notify();
    }

    fn look_at_mcp(&mut self, cx: &mut Context<Self>) {
        let folder = self.session.as_ref().map(|s| s.folder.clone());
        if let Some(screen) = &mut self.mcp {
            screen.send(Some(McpServers::look(
                folder.as_deref().and_then(|f| f.to_str()),
            )));
            cx.notify();
        }
    }

    fn apply_mcp(&mut self, update: McpUpdate, window: &mut Window, cx: &mut Context<Self>) {
        let Some(screen) = &mut self.mcp else { return };
        let was_busy = screen.servers.step.is_some();
        screen.servers.apply(update);
        if let Some((_, McpStep::Browser(_))) = screen.servers.step {
            screen.scroll_to_step();
        }
        if was_busy && screen.servers.step.is_none() {
            let done = matches!(&screen.servers.note, Some((_, note)) if !note.is_problem);
            if done && screen.form.is_some() {
                screen.form = None;
            }
            if screen.form.is_none() {
                screen.focus.focus(window, cx);
            }
        }
        cx.notify();
    }

    pub fn close_mcp(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mcp = None;
        self.focus_prompt(window, cx);
        cx.notify();
    }

    /// Escape: gives up one step, or the whole screen. False if it is not open.
    pub fn leave_mcp(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(screen) = &mut self.mcp else {
            return false;
        };
        if screen.servers.step.is_some() {
            self.cancel_mcp(window, cx);
        } else if screen.form.take().is_some() {
            screen.focus.focus(window, cx);
        } else {
            self.close_mcp(window, cx);
        }
        cx.notify();
        true
    }

    fn cancel_mcp(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(screen) = &mut self.mcp {
            let message = screen.servers.cancel();
            screen.send(message);
            screen.focus.focus(window, cx);
            cx.notify();
        }
    }

    fn want_mcp(
        &mut self,
        name: &str,
        intent: McpIntent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(screen) = &mut self.mcp else { return };
        let message = screen.servers.want(name, intent);
        screen.send(message);
        if let Some((_, McpStep::Confirm(_))) = screen.servers.step {
            screen.scroll_to_step();
            // Return answers no.
            screen.cancel_focus.focus(window, cx);
        }
        cx.notify();
    }

    fn mcp_field(
        &mut self,
        placeholder: &'static str,
        is_secret: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder(placeholder);
            input.set_masked(is_secret, window, cx);
            input
        });
        cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
            match event {
                InputEvent::PressEnter { .. } => this.add_mcp(window, cx),
                // An address has other fields than a command.
                InputEvent::Change => cx.notify(),
                _ => {}
            }
        })
        .detach();
        input
    }

    fn open_mcp_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let form = Form {
            name: self.mcp_field("Name, for example docs", false, window, cx),
            target: self.mcp_field(
                "https://… or a command such as npx -y some-server",
                false,
                window,
                cx,
            ),
            token: self.mcp_field("Access token, if the server gave you one", true, window, cx),
            more: Vec::new(),
            problem: None,
        };
        form.name.update(cx, |input, cx| input.focus(window, cx));
        if let Some(screen) = &mut self.mcp {
            screen.servers.note = None;
            screen.form = Some(form);
        }
        cx.notify();
    }

    /// One more header or variable.
    fn add_mcp_value(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.mcp_field("Name", false, window, cx);
        let value = self.mcp_field("Value", true, window, cx);
        name.update(cx, |input, cx| input.focus(window, cx));
        if let Some(form) = self.mcp.as_mut().and_then(|s| s.form.as_mut()) {
            form.more.push((name, value));
        }
        cx.notify();
    }

    fn add_mcp(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(screen) = &mut self.mcp else { return };
        let Some(form) = &mut screen.form else { return };
        if screen.client.is_none() || screen.servers.step.is_some() {
            return;
        }
        let read = |input: &Entity<InputState>| input.read(cx).value().to_string();
        let new = new_server(&Typed {
            name: read(&form.name),
            target: read(&form.target),
            token: read(&form.token),
            more: form.more.iter().map(|(n, v)| (read(n), read(v))).collect(),
        });
        form.problem = new.as_ref().err().cloned();
        match new {
            Ok(new) => {
                let name = new.name.clone();
                self.want_mcp(&name, McpIntent::Add(Box::new(new)), window, cx);
            }
            Err(_) => cx.notify(),
        }
    }

    fn render_mcp_form(&self, form: &Form, busy: bool, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme();
        let (danger, muted) = (theme.danger, theme.muted_foreground);
        let target = form.target.read(cx).value();
        let is_address = is_address(&target);
        let (one_more, hint) = if is_address {
            let hint = "The address is saved and shown as plain text, so don't put a key in it. \
                        An access token or a header";
            ("Add a header", hint)
        } else {
            let hint = "The command is saved and shown as plain text, so don't put a key in it. \
                        The value of a variable";
            ("Add a variable", hint)
        };
        let hint = format!("{hint} {WHERE_KEYS_ARE}");
        let rows = form.more.iter().map(|(name, value)| {
            h_flex()
                .gap_2()
                .child(div().w_1_3().child(Input::new(name).disabled(busy)))
                .child(
                    div()
                        .flex_1()
                        .child(Input::new(value).mask_toggle().disabled(busy)),
                )
        });
        v_flex()
            .gap_2()
            .py_3()
            .child(Input::new(&form.name).disabled(busy))
            .child(Input::new(&form.target).disabled(busy))
            .when(is_address, |f| {
                f.child(Input::new(&form.token).mask_toggle().disabled(busy))
            })
            .children(rows)
            .when(!target.trim().is_empty(), |f| {
                f.child(div().text_xs().text_color(muted).child(hint))
            })
            .children(
                form.problem
                    .clone()
                    .map(|why| div().text_sm().text_color(danger).child(why)),
            )
            .when(!busy, |f| {
                f.child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("mcp-add").label("Add").primary().on_click(
                                cx.listener(|this, _, window, cx| this.add_mcp(window, cx)),
                            ),
                        )
                        .child(
                            Button::new("mcp-add-cancel")
                                .label("Cancel")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.leave_mcp(window, cx);
                                })),
                        )
                        .when(!target.trim().is_empty(), |row| {
                            row.child(Button::new("mcp-value").label(one_more).ghost().on_click(
                                cx.listener(|this, _, window, cx| this.add_mcp_value(window, cx)),
                            ))
                        }),
                )
            })
    }

    pub fn render_mcp(
        &self,
        screen: &McpScreen,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let (border, muted) = (theme.border, theme.muted_foreground);
        let (danger, warning) = (theme.danger, theme.warning);
        let servers = &screen.servers;
        let list = servers.list.as_deref().unwrap_or_default();
        let is_listed = |name: &String| list.iter().any(|s| *s.name == **name);
        let checking = list.iter().any(|s| s.state == McpServerState::Checking)
            || servers.list.is_none() && servers.problem.is_none();
        let bar = || {
            h_flex()
                .gap_3()
                .px_4()
                .py_2()
                .border_b_1()
                .border_color(border)
        };
        // About a server that is not in the list, or not any more.
        let note = servers.note.as_ref().filter(|(of, _)| !is_listed(of));
        let step = servers.step.as_ref().filter(|(of, step)| {
            !is_listed(of) || matches!(step, McpStep::Confirm(McpIntent::Add(_)))
        });
        let still_without = servers.still_without(&self.sidebar.list.sessions);
        let rows = list.iter().map(|s| self.render_mcp_row(s, screen, cx));
        let rows: Vec<_> = rows.collect();
        v_flex()
            .track_focus(&screen.focus)
            .flex_1()
            .min_h_0()
            .child(
                look::bar()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("MCP servers"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child("Tools for Pi. Pi in the terminal uses the same ones."),
                            ),
                    )
                    .child(
                        Button::new("mcp-refresh")
                            .label(if checking { "Checking…" } else { "Refresh" })
                            .disabled(checking || screen.client.is_none())
                            .on_click(cx.listener(|this, _, _, cx| this.look_at_mcp(cx))),
                    )
                    .child(
                        Button::new("mcp-done").label("Done").on_click(
                            cx.listener(|this, _, window, cx| this.close_mcp(window, cx)),
                        ),
                    ),
            )
            .children(servers.problem.clone().map(|why| {
                bar()
                    .text_sm()
                    .child(div().flex_1().min_w_0().child(why))
                    .child(
                        Button::new("mcp-again")
                            .label("Try again")
                            .on_click(cx.listener(|this, _, window, cx| this.show_mcp(window, cx))),
                    )
            }))
            .children(
                servers
                    .problems
                    .iter()
                    .map(|why| bar().text_sm().text_color(warning).child(why.clone())),
            )
            .children(still_without.map(|text| bar().text_sm().child(text)))
            .child(
                v_flex()
                    .id("mcp")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&screen.scroll)
                    .px_4()
                    .child(
                        v_flex()
                            .flex_none()
                            .w_full()
                            .max_w(COLUMN)
                            .mx_auto()
                            .when(
                                servers.list.is_none() && servers.problem.is_none(),
                                |list| {
                                    list.child(
                                        div()
                                            .py_3()
                                            .text_color(muted)
                                            .child("Asking Pi which servers it has…"),
                                    )
                                },
                            )
                            .when(servers.list.is_some() && rows.is_empty(), |list| {
                                list.child(div().py_3().text_sm().text_color(muted).child(
                            "Pi has no MCP servers yet. One gives Pi more tools, for example for \
                             your issue tracker or your documents.",
                        ))
                            })
                            .children(rows),
                    ),
            )
            // Not in the list: with many servers, nobody would see it there. It
            // takes the room that it needs. If a command is even longer, the
            // buttons come after all of it.
            .child(
                v_flex()
                    .id("mcp-form")
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_4()
                    .border_t_1()
                    .border_color(border)
                    .child(
                        v_flex()
                            .flex_none()
                            .w_full()
                            .max_w(COLUMN)
                            .mx_auto()
                            .children(note.map(|(_, note)| {
                                div()
                                    .py_3()
                                    .text_sm()
                                    .when(note.is_problem, |d| d.text_color(danger))
                                    .child(note.text.clone())
                            }))
                            .children(
                                screen.form.as_ref().map(|form| {
                                    self.render_mcp_form(form, servers.step.is_some(), cx)
                                }),
                            )
                            .children(
                                step.map(|(name, step)| {
                                    self.render_mcp_step(name, step, screen, cx)
                                }),
                            )
                            .when(screen.form.is_none() && servers.list.is_some(), |list| {
                                list.child(
                                    h_flex().py_3().child(
                                        Button::new("mcp-new")
                                            .label("Add a server")
                                            .disabled(
                                                servers.step.is_some() || screen.client.is_none(),
                                            )
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.open_mcp_form(window, cx)
                                            })),
                                    ),
                                )
                            }),
                    ),
            )
    }

    fn render_mcp_row(
        &self,
        server: &McpServer,
        screen: &McpScreen,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = cx.theme().clone();
        let name = &server.name;
        let busy = screen.servers.step.is_some() || screen.client.is_none();
        let note = screen.servers.note.as_ref().filter(|(of, _)| of == &**name);
        let mine = screen.servers.step.as_ref().filter(|(of, step)| {
            of == &**name && !matches!(step, McpStep::Confirm(McpIntent::Add(_)))
        });
        let buttons = server_actions(server).into_iter().map(|(label, intent)| {
            let name = name.to_string();
            Button::new(SharedString::from(format!("{label}-{name}")))
                .label(label)
                .small()
                .disabled(busy)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.want_mcp(&name, intent.clone(), window, cx)
                }))
        });
        let buttons: Vec<_> = buttons.collect();
        let color = match server.state {
            McpServerState::Connected => theme.success,
            McpServerState::Failed => theme.danger,
            McpServerState::NeedsSignIn => theme.warning,
            _ => theme.muted_foreground,
        };
        let small = |text: String| {
            div()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(text)
        };
        v_flex()
            .gap_2()
            .py_3()
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().child(name.to_string()))
                            .child(small(server.target.clone()).truncate())
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(color)
                                    .child(describe_server(server)),
                            )
                            .when(!server.tools.is_empty(), |row| {
                                row.child(small(server.tools.join(", ")).truncate())
                            }),
                    )
                    .children(buttons),
            )
            .children(server.error.clone().map(|why| {
                div()
                    .text_sm()
                    .text_color(theme.danger)
                    .line_clamp(6)
                    .child(why)
            }))
            .children(note.map(|(_, note)| {
                div()
                    .text_sm()
                    .when(note.is_problem, |d| d.text_color(theme.danger))
                    .child(note.text.clone())
            }))
            .children(mine.map(|(_, step)| self.render_mcp_step(name, step, screen, cx)))
    }

    fn render_mcp_step(
        &self,
        name: &str,
        step: &McpStep,
        screen: &McpScreen,
        cx: &mut Context<Self>,
    ) -> Div {
        let cancel = || {
            Button::new("mcp-cancel")
                .label("Cancel")
                .track_focus(&screen.cancel_focus)
                .on_click(cx.listener(|this, _, window, cx| this.cancel_mcp(window, cx)))
        };
        let area = v_flex()
            .gap_2()
            .p_3()
            .rounded_lg()
            .bg(cx.theme().secondary)
            .text_sm();
        match step {
            McpStep::Confirm(intent) => {
                let text = server_confirmation(name, intent);
                let mut why = text.why.into_iter();
                // Exactly what will run.
                let command = matches!(intent, McpIntent::Add(_)).then(|| why.next());
                area.child(div().font_weight(FontWeight::SEMIBOLD).child(text.question))
                    .children(command.flatten().map(|command| {
                        div()
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(command)
                    }))
                    .children(why)
                    .child(
                        h_flex().gap_2().child(cancel().primary()).child(
                            Button::new("mcp-yes")
                                .label(text.yes)
                                .danger()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(screen) = &mut this.mcp {
                                        let message = screen.servers.confirm();
                                        screen.send(message);
                                    }
                                    cx.notify();
                                })),
                        ),
                    )
            }
            McpStep::Busy(_) => area.child(
                h_flex()
                    .gap_3()
                    .child(div().flex_1().child("One moment…"))
                    .child(cancel()),
            ),
            McpStep::Browser(url) => {
                let url = url.clone();
                area.child("Finish the sign-in in your browser.")
                    .child(STAY)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("mcp-page")
                                    .label("Open the page again")
                                    .primary()
                                    .on_click(move |_, _, cx| cx.open_url(&url)),
                            )
                            .child(cancel()),
                    )
            }
        }
    }
}
