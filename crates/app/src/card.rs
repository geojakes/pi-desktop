//! The card at the bottom of the window that asks the user something.

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::{ActiveTheme, Disableable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pi_session::{Question, Reply};
use pi_session_protocol::{Dialog, DialogMethod};

use crate::look::COLUMN;
use crate::view::AppView;

/// What the user types into the card.
enum Field {
    None,
    Line(Entity<InputState>),
    Text(Entity<TextareaState>),
}

/// The question that is on the card.
pub struct QuestionCard {
    dialog: Dialog,
    field: Field,
}

impl QuestionCard {
    pub fn new(dialog: Dialog, window: &mut Window, cx: &mut Context<AppView>) -> Self {
        let placeholder = dialog.placeholder.clone().unwrap_or_default();
        let prefill = dialog.prefill.clone().unwrap_or_default();
        let field = match dialog.method {
            DialogMethod::Input => {
                let line = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(placeholder)
                        .default_value(prefill)
                });
                cx.subscribe(&line, |this, _, event: &InputEvent, cx| {
                    if let InputEvent::PressEnter { .. } = event {
                        this.answer_with_field(cx);
                    }
                })
                .detach();
                Field::Line(line)
            }
            DialogMethod::Editor => Field::Text(cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(4, 12)
                    .placeholder(placeholder)
                    .default_value(prefill)
            })),
            _ => Field::None,
        };
        Self { dialog, field }
    }

    pub fn id(&self) -> &str {
        &self.dialog.id
    }

    /// What the user typed.
    pub fn typed(&self, cx: &App) -> Option<Reply> {
        let text = match &self.field {
            Field::None => return None,
            Field::Line(line) => line.read(cx).value(),
            Field::Text(text) => text.read(cx).value(),
        };
        Some(Reply::Value(text.to_string()))
    }

    /// `waiting` is how many questions there are, with this one.
    pub fn render(
        &self,
        question: &Question,
        waiting: usize,
        cx: &mut Context<AppView>,
    ) -> impl IntoElement + use<> {
        // The host has not confirmed the answer yet.
        let answered = question.answer.is_some();
        let choice = |id: SharedString, label: String, reply: Reply| {
            Button::new(id)
                .label(label)
                .disabled(answered)
                .on_click(cx.listener(move |this, _, _, cx| this.answer(&reply, cx)))
        };
        let send = || {
            Button::new("answer")
                .label("Answer")
                .primary()
                .disabled(answered)
                .on_click(cx.listener(|this, _, _, cx| this.answer_with_field(cx)))
        };
        let cancel = || choice("cancel".into(), "Cancel".into(), Reply::Cancel);

        let buttons = match self.dialog.method {
            DialogMethod::Confirm => h_flex()
                .gap_2()
                .child(choice("yes".into(), "Yes".into(), Reply::Yes).primary())
                .child(choice("no".into(), "No".into(), Reply::No)),
            DialogMethod::Select => {
                let options = self.dialog.options.iter().enumerate();
                v_flex()
                    .gap_2()
                    .items_start()
                    .children(options.map(|(i, option)| {
                        let id = SharedString::from(format!("option-{i}"));
                        choice(id, option.clone(), Reply::Value(option.clone()))
                    }))
                    .child(cancel())
            }
            DialogMethod::Input | DialogMethod::Editor => {
                h_flex().gap_2().child(send()).child(cancel())
            }
        };
        let message = self.dialog.message.clone().unwrap_or_default();
        frame(cx)
            .id("question")
            .child(
                h_flex()
                    .gap_2()
                    .child(title(&self.dialog.title))
                    .when(waiting > 1, |row| {
                        row.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!("1 of {waiting} questions")),
                        )
                    }),
            )
            .when(!message.is_empty(), |card| {
                card.child(
                    div()
                        .id("question-message")
                        .max_h(px(200.))
                        .overflow_y_scroll()
                        .text_sm()
                        .child(message),
                )
            })
            .map(|card| match &self.field {
                Field::None => card,
                Field::Line(line) => card.child(Input::new(line).disabled(answered)),
                Field::Text(text) => card.child(Textarea::new(text).disabled(answered)),
            })
            .child(buttons)
    }
}

pub fn frame(cx: &App) -> Div {
    let theme = cx.theme();
    v_flex()
        .gap_2()
        .mx_auto()
        .mb_3()
        .p_4()
        .w_full()
        .max_w(COLUMN)
        .rounded(theme.radius_lg)
        .border_1()
        .border_color(theme.warning)
        .bg(theme.popover)
}

pub fn title(text: &str) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.to_owned())
}
