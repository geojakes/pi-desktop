//! How the items of a transcript look.

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::text::TextView;
use gpui_kit::component::{ActiveTheme, Icon, IconName, Sizable, Theme, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pi_session::{AssistantBlock, Message, ToolStatus, TranscriptItem};
use pi_session_protocol::Position;

use crate::change;
use crate::look::Ground;
use crate::open::OpenSession;
use crate::rows::Rows;
use crate::view::AppView;

/// Leaves out what the window shows elsewhere: a tool call has an item of its
/// own, and an open question is on the card.
pub fn is_shown(item: &TranscriptItem) -> bool {
    match item {
        TranscriptItem::Assistant { blocks, streaming } => {
            let tool_call = |b: &AssistantBlock| matches!(b, AssistantBlock::ToolCall { .. });
            *streaming || !blocks.iter().all(tool_call)
        }
        TranscriptItem::Question { outcome, .. } => outcome.is_some(),
        _ => true,
    }
}

/// `beside` is what stands in front of the message.
pub fn render_message(
    message: &Message,
    beside: Option<AnyElement>,
    session: &OpenSession,
    theme: &Theme,
) -> AnyElement {
    h_flex()
        .group("message")
        .gap_1()
        .justify_end()
        .children(beside)
        .child(
            v_flex()
                .gap_2()
                .max_w(relative(0.8))
                .px_4()
                .py_2()
                .rounded(px(16.))
                .bg(Ground::Mine.color(theme))
                .when(!message.text.is_empty(), |bubble| {
                    bubble.child(message.text.clone())
                })
                .children(message.pictures.iter().map(|p| match session.draw(p) {
                    Some(image) => image.render().into_any_element(),
                    None => div().text_sm().child("(a picture)").into_any_element(),
                })),
        )
        .into_any_element()
}

/// `i` is the place of the item in the transcript.
pub fn render_item(
    i: usize,
    item: &TranscriptItem,
    session: &OpenSession,
    can_fork: bool,
    rows: &mut Rows,
    window: &Window,
    cx: &mut Context<AppView>,
) -> AnyElement {
    let theme = &cx.theme().clone();
    match item {
        TranscriptItem::User(message) => {
            let point = session.room.chat.fork_point(i).filter(|_| can_fork);
            let Some((epoch, seq)) = point else {
                return render_message(message, None, session, theme);
            };
            let before = (Position { epoch, seq }, message.clone());
            let fork = Button::new(("fork", i))
                .label("Fork")
                .ghost()
                .xsmall()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.ask_to_fork(before.clone());
                    cx.notify();
                }));
            let fork = div()
                .invisible()
                .group_hover("message", |button| button.visible())
                .child(fork);
            render_message(message, Some(fork.into_any_element()), session, theme)
        }
        TranscriptItem::Assistant { blocks, .. } => {
            let mut col = v_flex().gap_2();
            for (j, block) in blocks.iter().enumerate() {
                col = col.child(match block {
                    AssistantBlock::Text(text) => {
                        // As in Pi: coloured, not on a ground of its own.
                        let code = StyleRefinement::default()
                            .text_color(theme.primary)
                            .bg(theme.transparent);
                        TextView::new(&rows.text(i, j, text, cx))
                            .inline_code_style(code)
                            .into_any_element()
                    }
                    AssistantBlock::Thinking(text) => div()
                        .text_sm()
                        .italic()
                        .text_color(theme.muted_foreground)
                        .child(text.clone())
                        .into_any_element(),
                    AssistantBlock::ToolCall { .. } => div().into_any_element(),
                });
            }
            col.into_any_element()
        }
        TranscriptItem::Tool {
            name,
            summary,
            output,
            change,
            status,
            ..
        } => {
            let (label, color, ground) = match status {
                ToolStatus::Running => ("running", theme.muted_foreground, Ground::Running),
                ToolStatus::Done => ("done", theme.success, Ground::Done),
                ToolStatus::Failed => ("failed", theme.danger, Ground::Failed),
                ToolStatus::CutOff => ("interrupted", theme.warning, Ground::Running),
            };
            // The usual outcome needs no word.
            let outcome = match status {
                ToolStatus::Done => Icon::new(IconName::Check)
                    .xsmall()
                    .text_color(color)
                    .into_any_element(),
                _ => div()
                    .text_xs()
                    .text_color(color)
                    .child(label)
                    .into_any_element(),
            };
            let mono = theme.mono_font_family.clone();
            // As Pi writes it in the terminal.
            let name = if name == "bash" { "$" } else { name.as_str() };
            // "Successfully replaced 1 block(s)" says less than the change.
            let output = match change {
                Some(_) if *status == ToolStatus::Done => "",
                _ => output,
            };
            let shown: String = output.lines().take(12).collect::<Vec<_>>().join("\n");
            let more = output.lines().count().saturating_sub(12);
            v_flex()
                .gap_2()
                .px_3()
                .py_2()
                .rounded(theme.radius)
                .bg(ground.color(theme))
                .child(
                    h_flex()
                        .gap_2()
                        .text_size(px(13.))
                        .font_family(mono.clone())
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(name.to_owned()),
                        )
                        .child(div().flex_1().min_w_0().child(summary.clone()))
                        .children(change.as_ref().map(|c| change::extent(c, cx)))
                        .child(outcome),
                )
                .when_some(change.as_ref(), |card, change| {
                    let drawn = rows.change(i, change, cx);
                    let label = match drawn.open {
                        true => "Show less".into(),
                        false => format!("Show all {} lines", change.len()),
                    };
                    card.children(drawn.render(window, cx))
                        .when(change::is_long(change), |card| {
                            let change = change.clone();
                            card.child(
                                h_flex().child(
                                    Button::new(("fold", i))
                                        .label(label)
                                        .ghost()
                                        .xsmall()
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            view.rows.fold(i, &change, cx);
                                            cx.notify();
                                        })),
                                ),
                            )
                        })
                })
                .when(!shown.is_empty(), |card| {
                    card.child(
                        div()
                            .text_xs()
                            .font_family(mono)
                            .text_color(theme.muted_foreground)
                            .child(shown),
                    )
                })
                .when(more > 0, |card| {
                    card.child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!("… {more} more lines")),
                    )
                })
                .into_any_element()
        }
        TranscriptItem::Question {
            title,
            message,
            outcome,
            ..
        } => v_flex()
            .gap_1()
            .px_3()
            .py_2()
            .rounded(theme.radius)
            .bg(theme.secondary)
            .text_sm()
            .child(div().font_weight(FontWeight::SEMIBOLD).child(title.clone()))
            .when(!message.is_empty(), |card| card.child(message.clone()))
            .child(
                div()
                    .text_color(theme.muted_foreground)
                    .children(outcome.clone()),
            )
            .into_any_element(),
        TranscriptItem::Notice(text) => div()
            .text_sm()
            .text_color(theme.muted_foreground)
            .child(text.clone())
            .into_any_element(),
    }
}
