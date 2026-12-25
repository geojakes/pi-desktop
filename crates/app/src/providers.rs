//! The screen where the user connects model providers.

use futures::StreamExt;
use futures::channel::mpsc::unbounded;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme, Disableable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pi_session::{
    Host, Intent, Providers, ProvidersClient, ProvidersUpdate, Step, about_key, confirmation,
    describe, has_saved,
};
use pi_session_protocol::{
    Provider, ProviderFrom, ProviderState, ProvidersClientMessage, ProvidersHostMessage,
};

use crate::view::AppView;

const PI_DOCS: &str =
    "https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/providers.md";

/// Closing it cancels what is being done.
pub struct ProvidersScreen {
    providers: Providers,
    client: Option<ProvidersClient>,
    /// Where the key goes, and the question that asks for it.
    key: Option<(String, Entity<InputState>)>,
    show_all: bool,
    focus: FocusHandle,
    cancel_focus: FocusHandle,
    _updates: Task<()>,
}

impl ProvidersScreen {
    fn new(host: Host, window: &mut Window, cx: &mut Context<AppView>) -> Self {
        let (tx, mut rx) = unbounded::<ProvidersUpdate>();
        let connect = cx.background_executor().spawn(async move {
            ProvidersClient::connect(&host, move |update| {
                let _ = tx.unbounded_send(update);
            })
        });
        let updates = cx.spawn_in(window, async move |this, cx| {
            let connected = connect.await;
            let shown = this.update_in(cx, |view, window, cx| {
                let Some(screen) = &mut view.providers else {
                    return;
                };
                match connected {
                    Ok(client) => screen.client = Some(client),
                    Err(e) => screen.apply(Err(e.to_string()), window, cx),
                }
                cx.notify();
            });
            if shown.is_err() {
                return;
            }
            while let Some(update) = rx.next().await {
                let applied = this.update_in(cx, |view, window, cx| {
                    if matches!(&update, Ok(ProvidersHostMessage::ConnectedMessage(_))) {
                        view.has_model();
                    }
                    if let Some(screen) = &mut view.providers {
                        screen.apply(update, window, cx);
                    }
                    cx.notify();
                });
                if applied.is_err() {
                    break;
                }
            }
        });
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        Self {
            providers: Providers::default(),
            client: None,
            key: None,
            show_all: false,
            focus,
            cancel_focus: cx.focus_handle(),
            _updates: updates,
        }
    }

    fn apply(&mut self, update: ProvidersUpdate, window: &mut Window, cx: &mut Context<AppView>) {
        self.providers.apply(update);
        let asked = match &self.providers.step {
            Some((_, Step::Ask { id, .. })) => Some(id.clone()),
            _ => None,
        };
        if self.key.as_ref().map(|(id, _)| id) == asked.as_ref() {
            return;
        }
        self.key = asked.map(|id| {
            let input = cx.new(|cx| {
                let mut input = InputState::new(window, cx).placeholder("Paste the API key");
                input.set_masked(true, window, cx);
                input
            });
            cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.give_key(cx);
                }
            })
            .detach();
            input.update(cx, |input, cx| input.focus(window, cx));
            (id, input)
        });
        if self.key.is_none() {
            self.focus.focus(window, cx);
        }
    }

    fn send(&mut self, message: Option<ProvidersClientMessage>) {
        if let (Some(message), Some(client)) = (message, &mut self.client) {
            client.send(&message);
        }
    }
}

impl AppView {
    pub fn show_providers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(host) = self.host() else { return };
        // The old one goes first: it has a connection.
        self.providers = None;
        self.providers = Some(ProvidersScreen::new(host, window, cx));
        cx.notify();
    }

    pub fn close_providers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.providers = None;
        self.focus_prompt(window, cx);
        cx.notify();
    }

    /// Escape: gives up one step, or the whole screen. False if it is not open.
    pub fn leave_providers(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match &self.providers {
            None => return false,
            Some(screen) if screen.providers.step.is_some() => self.cancel_step(window, cx),
            Some(_) => self.close_providers(window, cx),
        }
        true
    }

    fn cancel_step(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(screen) = &mut self.providers {
            let message = screen.providers.cancel();
            screen.send(message);
            screen.focus.focus(window, cx);
            cx.notify();
        }
    }

    fn want(&mut self, id: &str, intent: Intent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(screen) = &mut self.providers else {
            return;
        };
        let message = screen.providers.want(id, intent);
        screen.send(message);
        if let Some((_, Step::Confirm(_))) = screen.providers.step {
            // Return answers no.
            screen.cancel_focus.focus(window, cx);
        }
        cx.notify();
    }

    fn give_key(&mut self, cx: &mut Context<Self>) {
        let Some(screen) = &mut self.providers else {
            return;
        };
        let Some((_, input)) = &screen.key else {
            return;
        };
        let key = input.read(cx).value();
        if key.trim().is_empty() {
            return;
        }
        let message = screen.providers.answer(key.trim());
        screen.key = None;
        screen.send(message);
        cx.notify();
    }

    pub fn render_providers(
        &self,
        screen: &ProvidersScreen,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let (border, muted) = (theme.border, theme.muted_foreground);
        let providers = &screen.providers;
        let (first, others) = providers.sorted();
        let first = first
            .into_iter()
            .map(|p| self.render_provider(p, screen, cx));
        let first: Vec<_> = first.collect();
        let others: Vec<_> = if screen.show_all {
            let others = others.into_iter();
            others
                .map(|p| self.render_provider(p, screen, cx))
                .collect()
        } else {
            Vec::new()
        };
        let waiting = providers.list.is_none() && providers.problem.is_none();
        v_flex()
            .track_focus(&screen.focus)
            .flex_1()
            .min_h_0()
            .child(
                h_flex()
                    .gap_3()
                    .px_4()
                    .py_2()
                    .border_b_1()
                    .border_color(border)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Model providers"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child("Pi in the terminal uses the same sign-ins."),
                            ),
                    )
                    .child(Button::new("providers-done").label("Done").on_click(
                        cx.listener(|this, _, window, cx| this.close_providers(window, cx)),
                    )),
            )
            .children(providers.problem.clone().map(|why| {
                h_flex()
                    .gap_3()
                    .px_4()
                    .py_2()
                    .text_sm()
                    .border_b_1()
                    .border_color(border)
                    .child(div().flex_1().min_w_0().child(why))
                    .child(Button::new("providers-again").label("Try again").on_click(
                        cx.listener(|this, _, window, cx| this.show_providers(window, cx)),
                    ))
            }))
            .child(
                v_flex()
                    .id("providers")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .px_4()
                    .when(waiting, |list| {
                        list.py_3()
                            .text_color(muted)
                            .child("Asking Pi which providers it knows…")
                    })
                    .children(first)
                    .when(providers.list.is_some(), |list| {
                        let label = if screen.show_all {
                            "Fewer providers"
                        } else {
                            "More providers"
                        };
                        list.child(
                            div().py_2().child(
                                Button::new("more-providers")
                                    .label(label)
                                    .ghost()
                                    .small()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(screen) = &mut this.providers {
                                            screen.show_all = !screen.show_all;
                                        }
                                        cx.notify();
                                    })),
                            ),
                        )
                    })
                    .children(others),
            )
    }

    fn render_provider(
        &self,
        provider: &Provider,
        screen: &ProvidersScreen,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = cx.theme().clone();
        let id = &provider.id;
        let busy = screen.providers.step.is_some() || screen.client.is_none();
        let mine = screen.providers.step.as_ref().filter(|(of, _)| of == id);
        let note = screen.providers.note.as_ref().filter(|(of, _)| of == id);
        let act = |name: &str, label: &'static str, intent: Intent| {
            let id = id.clone();
            Button::new(SharedString::from(format!("{name}-{id}")))
                .label(label)
                .small()
                .disabled(busy)
                .on_click(
                    cx.listener(move |this, _, window, cx| this.want(&id, intent, window, cx)),
                )
        };
        let color = match provider.state {
            ProviderState::Connected => theme.success,
            ProviderState::Unreadable => theme.danger,
            ProviderState::NotConnected => theme.muted_foreground,
        };
        let saved = has_saved(provider);
        let not_connected = provider.state == ProviderState::NotConnected;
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
                            .child(div().text_sm().child(provider.name.clone()))
                            .child(div().text_xs().text_color(color).child(describe(provider))),
                    )
                    .when(provider.takes_key && not_connected, |row| {
                        row.child(act("connect", "Connect", Intent::Connect))
                    })
                    .when(provider.takes_key && saved, |row| {
                        let label = if provider.from == Some(ProviderFrom::Account) {
                            "Use an API key"
                        } else {
                            "Replace key"
                        };
                        row.child(act("replace", label, Intent::Connect))
                    })
                    .when(saved, |row| {
                        row.child(act("sign-out", "Sign out", Intent::Disconnect))
                    })
                    .when(!provider.takes_key && not_connected, |row| {
                        row.child(
                            Button::new(SharedString::from(format!("docs-{id}")))
                                .label("Set up in Pi")
                                .small()
                                .on_click(|_, _, cx| cx.open_url(PI_DOCS)),
                        )
                    }),
            )
            .children(note.map(|(_, note)| {
                div()
                    .text_sm()
                    .when(note.is_problem, |d| d.text_color(theme.danger))
                    .child(note.text.clone())
            }))
            .children(mine.map(|(_, step)| self.render_step(provider, step, screen, cx)))
    }

    fn render_step(
        &self,
        provider: &Provider,
        step: &Step,
        screen: &ProvidersScreen,
        cx: &mut Context<Self>,
    ) -> Div {
        let cancel = |label: &'static str| {
            Button::new("step-cancel")
                .label(label)
                .track_focus(&screen.cancel_focus)
                .on_click(cx.listener(|this, _, window, cx| this.cancel_step(window, cx)))
        };
        let area = v_flex()
            .gap_2()
            .p_3()
            .rounded_lg()
            .bg(cx.theme().secondary)
            .text_sm();
        match step {
            Step::Busy(doing) => area.child(
                h_flex()
                    .gap_3()
                    .child(div().flex_1().min_w_0().child(doing.clone()))
                    .child(cancel("Cancel")),
            ),
            Step::Confirm(intent) => {
                let text = confirmation(provider, *intent, &self.sidebar.list.sessions);
                area.child(div().font_weight(FontWeight::SEMIBOLD).child(text.question))
                    .children(text.why)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(cancel("Cancel").primary())
                            .child(Button::new("step-yes").label(text.yes).danger().on_click(
                                cx.listener(|this, _, _, cx| {
                                    if let Some(screen) = &mut this.providers {
                                        let message = screen.providers.confirm();
                                        screen.send(message);
                                    }
                                    cx.notify();
                                }),
                            ))
                            .when(*intent == Intent::Disconnect, |row| {
                                row.children(key_page(provider, "Open the page with your keys"))
                            }),
                    )
            }
            Step::Ask { .. } => area
                .children(
                    screen
                        .key
                        .as_ref()
                        .map(|(_, input)| Input::new(input).mask_toggle()),
                )
                .children(about_key(provider))
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("step-save")
                                .label("Check and save")
                                .primary()
                                .on_click(cx.listener(|this, _, _, cx| this.give_key(cx))),
                        )
                        .child(cancel("Cancel"))
                        .children(key_page(provider, "Get a key")),
                ),
        }
    }
}

fn key_page(provider: &Provider, label: &'static str) -> Option<Button> {
    let page = provider.key_page.clone()?;
    let button = Button::new("key-page").label(label).ghost();
    Some(button.on_click(move |_, _, cx| cx.open_url(&page)))
}
