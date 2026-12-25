//! What a step changed in a file, on its card.

use gpui_kit::component::diff::{
    Diff, DiffChangeIndicator, DiffFile, DiffHunkSeparator, DiffParseOptions, DiffState,
};
use gpui_kit::component::{ActiveTheme, h_flex};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pi_session::{ChangeKind, FileChange};

/// A longer change is folded to this many lines.
const FOLDED: usize = 12;
/// Hiding fewer lines than this is not worth a click.
const FEW: usize = 5;
/// A change that is shown in full scrolls if it has more.
const TALLEST: usize = 30;

/// Whether it can be folded.
pub fn is_long(change: &FileChange) -> bool {
    change.len() > FOLDED + FEW
}

/// The change as it is drawn. It is read, and coloured, only once.
pub struct Drawn {
    change: FileChange,
    pub open: bool,
    state: Entity<DiffState>,
    parts: usize,
}

impl Drawn {
    pub fn new(change: &FileChange, open: bool, cx: &mut App) -> Self {
        let fold = !open && is_long(change);
        let patch = change.patch(fold.then_some(FOLDED));
        let cut = DiffParseOptions::new().truncated_hunks(true);
        // Nothing is shown of a patch that cannot be read.
        let files = DiffFile::parse_with(&patch, cut).unwrap_or_default();
        let parts = patch.matches("\n@@ ").count();
        let change = change.clone();
        let state = cx.new(|cx| DiffState::new(files, cx).with_context_lines(None));
        Self {
            change,
            open,
            state,
            parts,
        }
    }

    pub fn is_of(&self, change: &FileChange) -> bool {
        self.change == *change
    }

    pub fn render(&self, window: &Window, cx: &App) -> Option<Div> {
        if self.change.is_empty() {
            return None;
        }
        let state = self.state.read(cx);
        let file = state.files().first().filter(|f| f.has_changes())?;
        let theme = cx.theme();
        // As high as its rows, so that the wheel moves the conversation.
        let line = (window.rem_size() * (theme.mono_font_size / px(16.)) * 1.6).ceil();
        let lines = file.source_lines().count().min(TALLEST);
        let height = line * lines as f32 + px(4.) * self.parts as f32 + px(2.);
        let diff = Diff::new(&self.state)
            .header_visible(false)
            .line_number(self.change.kind != ChangeKind::Planned)
            .hunk_separator(DiffHunkSeparator::Simple)
            .when(self.change.is_whole_file(), |diff| {
                // What was there before is not known, so nothing is "added".
                diff.change_indicator(DiffChangeIndicator::None)
                    .change_background(false)
            });
        Some(
            div()
                .w_full()
                .h(height)
                .child(Fitted::new(diff, &self.state)),
        )
    }
}

/// Fills the space that it gets. A `Diff` learns how wide that is only when it
/// is painted, and what it asks for then to be drawn again is not heard.
#[derive(IntoElement)]
pub struct Fitted {
    diff: Diff,
    key: EntityId,
}

impl Fitted {
    pub fn new(diff: Diff, state: &Entity<DiffState>) -> Self {
        let key = state.entity_id();
        Self { diff, key }
    }
}

impl RenderOnce for Fitted {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let known = window.use_keyed_state(("width", self.key), cx, |_, _| Pixels::ZERO);
        let measure = canvas(
            move |space, window, cx| {
                let width = space.size.width;
                if known.update(cx, |known, _| std::mem::replace(known, width)) != width {
                    window.on_next_frame(|window, _| window.refresh());
                }
            },
            |_, _, _, _| {},
        );
        div()
            .relative()
            .size_full()
            .child(self.diff.size_full())
            .child(measure.absolute().size_full())
    }
}

/// `+3 −1`, or how long the file is.
pub fn extent(change: &FileChange, cx: &App) -> Div {
    let theme = cx.theme();
    let row = h_flex().gap_1().text_xs().whitespace_nowrap();
    let muted = |text: String| div().text_color(theme.muted_foreground).child(text);
    let lines = |n: usize| {
        if n == 1 {
            "1 line".into()
        } else {
            format!("{n} lines")
        }
    };
    match change.kind {
        ChangeKind::Created => row.child(muted(format!("new file, {}", lines(change.len())))),
        _ if change.is_whole_file() => row.child(muted(lines(change.len()))),
        _ if change.is_empty() => row.child(muted("no change".into())),
        _ => row
            .child(
                div()
                    .text_color(theme.success)
                    .child(format!("+{}", change.added())),
            )
            .child(
                div()
                    .text_color(theme.danger)
                    .child(format!("−{}", change.removed())),
            ),
    }
}
