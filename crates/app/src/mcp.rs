//! The screen with the MCP servers of the user's Pi.

use futures::StreamExt;
use futures::channel::mpsc::unbounded;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme, Disableable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pi_session::{
    McpClient, McpIntent, McpServers, McpStep, McpUpdate, describe_server, new_server,
    server_actions, server_confirmation,
};
use pi_session_protocol::{McpClientMessage, McpServer, McpServerState};

use crate::providers::STAY;
use crate::view::AppView;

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

    fn open_mcp_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(screen) = &mut self.mcp else { return };
        let mut input = |placeholder: &'static str| {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
            cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.add_mcp(window, cx);
                }
            })
            .detach();
            input
        };
        let name = input("Name, for example docs");
        let target = input("https://… or a command such as npx -y some-server");
        name.update(cx, |input, cx| input.focus(window, cx));
        screen.servers.note = None;
        screen.form = Some(Form {
            name,
            target,
            problem: None,
        });
        cx.notify();
    }

    fn add_mcp(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(screen) = &mut self.mcp else { return };
        let Some(form) = &mut screen.form else { return };
        if screen.client.is_none() || screen.servers.step.is_some() {
            return;
        }
        let new = new_server(&form.name.read(cx).value(), &form.target.read(cx).value());
        form.problem = new.as_ref().err().cloned();
        match new {
            Ok(new) => self.want_mcp(&new.name.clone(), McpIntent::Add(new), window, cx),
            Err(_) => cx.notify(),
        }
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
                bar()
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
                    .children(note.map(|(_, note)| {
                        div()
                            .py_3()
                            .text_sm()
                            .when(note.is_problem, |d| d.text_color(danger))
                            .child(note.text.clone())
                    }))
                    .children(screen.form.as_ref().map(|form| {
                        let busy = servers.step.is_some();
                        v_flex()
                            .gap_2()
                            .py_3()
                            .child(Input::new(&form.name).disabled(busy))
                            .child(Input::new(&form.target).disabled(busy))
                            .children(
                                form.problem
                                    .clone()
                                    .map(|why| div().text_sm().text_color(danger).child(why)),
                            )
                            .when(!busy, |form| {
                                form.child(
                                    h_flex()
                                        .gap_2()
                                        .child(
                                            Button::new("mcp-add").label("Add").primary().on_click(
                                                cx.listener(|this, _, window, cx| {
                                                    this.add_mcp(window, cx)
                                                }),
                                            ),
                                        )
                                        .child(
                                            Button::new("mcp-add-cancel").label("Cancel").on_click(
                                                cx.listener(|this, _, window, cx| {
                                                    this.leave_mcp(window, cx);
                                                }),
                                            ),
                                        ),
                                )
                            })
                    }))
                    .children(step.map(|(name, step)| self.render_mcp_step(name, step, screen, cx)))
                    .when(screen.form.is_none() && servers.list.is_some(), |list| {
                        list.child(
                            h_flex().py_3().child(
                                Button::new("mcp-new")
                                    .label("Add a server")
                                    .disabled(servers.step.is_some() || screen.client.is_none())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_mcp_form(window, cx)
                                    })),
                            ),
                        )
                    }),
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
                    .children(
                        command
                            .flatten()
                            .map(|command| div().font_family("monospace").child(command)),
                    )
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
