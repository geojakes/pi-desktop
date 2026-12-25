//! The transcript as a list that lays out only what is in view, so that a long
//! conversation is as fast as a short one.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::component::text::TextViewState;
use gpui_kit::*;
use pi_session::{AssistantBlock, Transcript, TranscriptItem};

/// What a row that was never drawn is taken for. Without a guess such rows have
/// no height, and scrolling back would jump over hundreds of them.
const USUAL_HEIGHT: Pixels = px(100.);
/// A longer text is read in the background and has no height until then, so it
/// is read before its row comes into view.
const LONG_TEXT: usize = 4 * 1024;

/// One row for each item of the transcript, then one for each message on its
/// way. Shows the end, and stays there until the user scrolls up.
pub struct Rows {
    pub list: ListState,
    /// The width that the heights are for.
    width: Rc<Cell<Pixels>>,
    /// The answers that were drawn or are long, by item and block.
    texts: HashMap<(usize, usize), (Entity<TextViewState>, Subscription)>,
}

impl Rows {
    pub fn new() -> Self {
        let list = ListState::new(0, ListAlignment::Top, px(400.));
        list.set_follow_mode(FollowMode::Tail);
        let texts = HashMap::new();
        let width = Rc::default();
        Self { list, width, texts }
    }

    pub fn show_the_end(&self) {
        self.list.set_follow_mode(FollowMode::Tail);
    }

    /// Call before drawing. `sending` is how many messages are on their way.
    pub fn update<V: 'static>(
        &mut self,
        transcript: &mut Transcript,
        sending: usize,
        cx: &mut Context<V>,
    ) {
        let changed = transcript.take_changed();
        let items = &transcript.items;
        for (i, item) in items.iter().enumerate().skip(changed) {
            let TranscriptItem::Assistant { blocks, .. } = item else {
                continue;
            };
            for (j, block) in blocks.iter().enumerate() {
                let AssistantBlock::Text(text) = block else {
                    continue;
                };
                match self.texts.get(&(i, j)) {
                    Some((state, _)) => state.update(cx, |state, cx| state.set_text(text, cx)),
                    None if text.len() > LONG_TEXT => drop(self.text(i, j, text, cx)),
                    None => {}
                }
            }
        }
        let (old, new) = (self.list.item_count(), items.len() + sending);
        if new < old {
            self.list.splice(new..old, 0);
        }
        let kept = new.min(old);
        if changed < kept {
            self.list.remeasure_items(changed..kept);
        }
        if new > old {
            self.list.splice(old..old, new - old);
            guess_heights(&self.list);
        }
    }

    /// Draws the rows in view with `row`.
    pub fn draw(
        &self,
        row: impl FnMut(usize, &mut Window, &mut App) -> AnyElement + 'static,
    ) -> Div {
        let (state, width) = (self.list.clone(), self.width.clone());
        // With another width, the list has just forgotten every height.
        let after = move |_, _, _: &mut Window, _: &mut App| {
            let now = state.viewport_bounds().size.width;
            if width.replace(now) != now {
                guess_heights(&state);
            }
        };
        div()
            .size_full()
            .child(list(self.list.clone(), row).size_full().px_4().pt_4())
            .child(canvas(|_, _, _| (), after).absolute().size_0())
    }

    /// The text of block `j` of item `i`, ready to draw.
    pub fn text<V: 'static>(
        &mut self,
        i: usize,
        j: usize,
        text: &str,
        cx: &mut Context<V>,
    ) -> Entity<TextViewState> {
        let (state, _) = self.texts.entry((i, j)).or_insert_with(|| {
            let state = cx.new(|cx| TextViewState::markdown(text, cx));
            let list = self.list.clone();
            // Its height is known only once it has been read.
            let read = cx.observe(&state, move |_, _, cx| {
                if i < list.item_count() {
                    list.remeasure_items(i..i + 1);
                    cx.notify();
                }
            });
            (state, read)
        });
        state.clone()
    }
}

/// Fills in only what has no height yet.
fn guess_heights(list: &ListState) {
    list.clone().with_uniform_item_height(USUAL_HEIGHT);
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::component::text::TextView;
    use pi_session::Message;
    // Not the macro of the same name from `gpui_kit::*`.
    use std::prelude::v1::test;

    struct TestWindow {
        transcript: Transcript,
        rows: Rows,
    }

    impl Render for TestWindow {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.rows.update(&mut self.transcript, 0, cx);
            let row = cx.processor(|this, i, _, cx| {
                let row = div().w_full().pb_3();
                match &this.transcript.items[i] {
                    TranscriptItem::Assistant { blocks, .. } => {
                        let AssistantBlock::Text(text) = &blocks[0] else {
                            unreachable!()
                        };
                        row.child(TextView::new(&this.rows.text(i, 0, text, cx)))
                    }
                    _ => row.h(px(60.)),
                }
                .into_any_element()
            });
            self.rows.draw(row)
        }
    }

    fn answer(text: &str) -> TranscriptItem {
        TranscriptItem::Assistant {
            blocks: vec![AssistantBlock::Text(text.into())],
            streaming: false,
        }
    }

    fn open(
        items: Vec<TranscriptItem>,
        cx: &mut TestAppContext,
    ) -> (Entity<TestWindow>, &mut VisualTestContext) {
        cx.update(gpui_kit::component::init);
        let mut transcript = Transcript::default();
        transcript.items = items;
        let rows = Rows::new();
        let (view, cx) = cx.add_window_view(|_, _| TestWindow { transcript, rows });
        cx.simulate_resize(size(px(600.), px(400.)));
        cx.run_until_parked();
        (view, cx)
    }

    /// Turns the wheel by `times` lines before the window draws again.
    fn wheel(times: usize, lines: f32, cx: &mut VisualTestContext) {
        cx.update(|window, cx| {
            for _ in 0..times {
                let event = ScrollEvent {
                    position: point(px(100.), px(100.)),
                    delta: ScrollDelta::Pixels(point(px(0.), px(lines * 20.))),
                    ..Default::default()
                };
                window.dispatch_event(PlatformInput::Scroll(event), cx);
            }
        });
        cx.run_until_parked();
    }

    fn top(view: &Entity<TestWindow>, cx: &mut VisualTestContext) -> (usize, Pixels) {
        let top = view.read_with(cx, |v, _| v.rows.list.logical_scroll_top());
        (top.item_ix, top.offset_in_item)
    }

    #[gpui::test]
    fn scrolling_back_fast_does_not_jump_over_messages(cx: &mut TestAppContext) {
        let items = (0..5000).map(|i| match i % 2 {
            0 => TranscriptItem::User(Message::from("Why?")),
            _ => answer("Because."),
        });
        let (view, cx) = open(vec![answer("Hello.")], cx);
        view.update(cx, |v, cx| {
            v.transcript = Transcript::new();
            v.transcript.items = items.collect();
            cx.notify();
        });
        cx.run_until_parked();
        // 2000 pixels, in rows of about 60, or 100 where that is not known.
        let scroll_back = |cx: &mut VisualTestContext| {
            let (before, _) = top(&view, cx);
            wheel(100, 1., cx);
            let (now, _) = top(&view, cx);
            assert!((15..70).contains(&(before - now)), "{before} to {now}");
            before
        };
        let end = scroll_back(cx);
        assert!(end > 4980, "the end is shown first, not {end}");
        // With another width, no height is known.
        cx.simulate_resize(size(px(500.), px(400.)));
        cx.run_until_parked();
        scroll_back(cx);
    }

    #[gpui::test]
    fn a_long_answer_has_its_height_when_it_is_first_drawn(cx: &mut TestAppContext) {
        let long = "It reads the file.\n\n".repeat(1000);
        let mut items = vec![answer(&long)];
        items.extend((0..100).map(|_| answer("Because.")));
        let (view, cx) = open(items, cx);
        view.read_with(cx, |v, _| {
            v.rows.list.scroll_to(ListOffset::default());
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let drawn = view.read_with(cx, |v, _| v.rows.list.bounds_for_item(0));
        assert!(drawn.unwrap().size.height > px(10_000.), "{drawn:?}");
    }

    #[gpui::test]
    fn a_long_answer_just_above_the_end_is_not_jumped_over(cx: &mut TestAppContext) {
        let long = "It reads the file.\n\n".repeat(1000);
        let mut items = vec![answer("Because."), answer(&long)];
        items.extend((0..15).map(|_| answer("Because.")));
        let (view, cx) = open(vec![], cx);
        view.update(cx, |v, _| v.transcript = Transcript::new());
        view.update(cx, |v, _| v.transcript.items = items);
        // The first time, the long answer has not been read yet.
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        assert!(top(&view, cx).0 > 1);
        wheel(1, 20., cx);
        let (row, offset) = top(&view, cx);
        assert_eq!(row, 1);
        assert!(offset > px(10_000.), "near its end: {offset:?}");
    }

    #[gpui::test]
    fn an_answer_grows_on_the_screen_while_it_streams(cx: &mut TestAppContext) {
        let blocks = vec![AssistantBlock::Text("Because.".into())];
        let streaming = true;
        let (view, cx) = open(vec![TranscriptItem::Assistant { blocks, streaming }], cx);
        let height = |cx: &mut VisualTestContext| {
            // Heights that were only guessed are not told.
            view.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
            let drawn = view.read_with(cx, |v, _| v.rows.list.bounds_for_item(0));
            drawn.unwrap().size.height
        };
        let before = height(cx);
        let delta = serde_json::json!({"type": "message_update", "assistantMessageEvent":
            {"type": "text_delta", "contentIndex": 0, "delta": "\n\nAnd also.".repeat(5)}});
        view.update(cx, |v, cx| {
            v.transcript.apply(&delta.into());
            cx.notify();
        });
        cx.run_until_parked();
        assert!(
            height(cx) > before * 3.,
            "{:?}, before {before:?}",
            height(cx)
        );
    }

    #[gpui::test]
    fn stays_at_the_end_until_the_user_scrolls_up(cx: &mut TestAppContext) {
        let items = (0..100).map(|_| answer("Because.")).collect();
        let (view, cx) = open(items, cx);
        let more = |text: &str, cx: &mut VisualTestContext| {
            view.update(cx, |v, cx| {
                v.transcript.push_notice(text);
                cx.notify();
            });
            cx.run_until_parked();
        };
        let before = top(&view, cx);
        more("one", cx);
        assert!(top(&view, cx) > before);
        wheel(1, 3., cx);
        let reading = top(&view, cx);
        more("two", cx);
        assert_eq!(top(&view, cx), reading);
        view.read_with(cx, |v, _| v.rows.show_the_end());
        more("three", cx);
        assert!(top(&view, cx) > reading);
    }
}
