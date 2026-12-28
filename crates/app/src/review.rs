//! The screen with all files that changed in the session's folder.

use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::diff::{
    Diff, DiffFile, DiffHunkSeparator, DiffLinePosition, DiffSide, DiffState,
};
use gpui_kit::component::{ActiveTheme, Disableable, Sizable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pi_session::{Review, ReviewedFile, review};

use crate::change::Fitted;
use crate::view::AppView;

/// What is to be shown, or why it cannot be read.
type Read = Result<(Review, Vec<DiffFile>), String>;

/// The files as they are drawn.
pub struct ReviewScreen {
    review: Review,
    files: Rc<HashMap<String, ReviewedFile>>,
    state: Entity<DiffState>,
    folded: bool,
    focus: FocusHandle,
}

impl ReviewScreen {
    fn new(cx: &mut App) -> Self {
        Self {
            review: Review::default(),
            files: Rc::default(),
            state: cx.new(|cx| DiffState::new([], cx).with_context_lines(None)),
            folded: false,
            focus: cx.focus_handle(),
        }
    }

    /// Shows another review where the user was in this one.
    fn show(&mut self, review: Review, files: Vec<DiffFile>, cx: &mut App) {
        if self.review == review {
            return;
        }
        let by_key = |f: &ReviewedFile| (f.key.clone(), f.clone());
        self.files = Rc::new(review.files.iter().map(by_key).collect());
        self.review = review;
        let folded = self.folded;
        self.state.update(cx, |state, cx| {
            let sides = [DiffSide::Modified, DiffSide::Original];
            let at = sides.into_iter().find_map(|s| state.top_visible_line(s));
            state.set_files(files, cx);
            if folded {
                state.set_all_files_collapsed(true, cx);
            }
            if let Some(at) = at {
                go_back(state, at, cx);
            }
        });
    }

    fn fold(&mut self, cx: &mut App) {
        self.folded = !self.folded;
        let folded = self.folded;
        self.state.update(cx, |state, cx| {
            state.set_all_files_collapsed(folded, cx);
        });
    }

    fn diff(&self) -> Fitted {
        let (files, noted) = (self.files.clone(), self.files.clone());
        let diff = Diff::new(&self.state)
            .hunk_separator(DiffHunkSeparator::Simple)
            .render_header(move |file, _, cx| {
                let known = files.get(file.path().as_str());
                div().children(known.map(|known| heading(known, file, cx)))
            })
            .notice(move |file, _, cx| {
                let known = noted.get(file.path().as_str())?;
                let muted = cx.theme().muted_foreground;
                let note = div().px_3().py_2().text_sm().text_color(muted);
                Some(note.child(known.note))
            });
        Fitted::new(diff, &self.state)
    }
}

/// To the line that was at the top, or to its file.
fn go_back(state: &mut DiffState, at: DiffLinePosition, cx: &mut Context<DiffState>) {
    if state.has_line(&at) {
        state.scroll_to_line(at, cx);
    } else {
        state.scroll_to_file(at.path(), cx);
    }
}

fn heading(known: &ReviewedFile, file: &DiffFile, cx: &App) -> Div {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let small = || div().flex_shrink_0().text_xs().whitespace_nowrap();
    let lines = (file.additions() + file.deletions() > 0).then(|| {
        h_flex()
            .gap_1()
            .child(
                small()
                    .text_color(theme.success)
                    .child(format!("+{}", file.additions())),
            )
            .child(
                small()
                    .text_color(theme.danger)
                    .child(format!("−{}", file.deletions())),
            )
    });
    let full = known.full.clone();
    let (is_there, is_text) = (known.is_there, known.is_text);
    let id = |what: &str| SharedString::from(format!("{what}-{}", known.key));
    let copied = full.display().to_string();
    h_flex()
        .w_full()
        .min_w_0()
        .gap_2()
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::MEDIUM)
                // One line, whatever is in the name.
                .child(known.path.replace(char::is_control, "�")),
        )
        .when(!known.what.is_empty(), |row| {
            row.child(small().text_color(muted).child(known.what.clone()))
        })
        .when(known.by_session, |row| {
            row.child(
                small()
                    .px_1()
                    .rounded_sm()
                    .bg(theme.secondary)
                    .child("edited in this session"),
            )
        })
        .children(lines)
        .child(div().flex_1())
        .when(is_there, |row| {
            let label = if is_text {
                "Open in editor"
            } else if cfg!(target_os = "macos") {
                "Show in Finder"
            } else {
                "Show in folder"
            };
            row.child(
                Button::new(id("open"))
                    .label(label)
                    .ghost()
                    .xsmall()
                    .on_click(move |_, _, cx| {
                        if is_text {
                            open_in_editor(&full, cx);
                        } else {
                            cx.reveal_path(&full);
                        }
                    }),
            )
        })
        .child(
            Button::new(id("copy"))
                .label("Copy path")
                .ghost()
                .xsmall()
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()));
                }),
        )
}

/// Opens a file to read or change it. A script must not run instead, as it
/// would if it was opened like a document.
#[cfg(windows)]
fn open_in_editor(file: &Path, cx: &App) {
    let file = file.to_owned();
    let open = async move { crate::windows::edit(&file) };
    cx.background_executor().spawn(open).detach();
}

/// Opens a file to read or change it. A script must not run instead, as it
/// would if it was opened like a document.
#[cfg(unix)]
fn open_in_editor(file: &Path, cx: &App) {
    if !cfg!(target_os = "macos") {
        return cx.open_with_system(file);
    }
    let file = file.to_owned();
    let open = async move {
        // `-t` is the user's editor for plain text.
        let mut open = std::process::Command::new("/usr/bin/open");
        let _ = open.arg("-t").arg(file).status();
    };
    cx.background_executor().spawn(open).detach();
}

impl AppView {
    /// Finds out what changed in the folder of the open session.
    pub fn look_at_changes(&mut self, window: &Window, cx: &mut Context<Self>) {
        let Some(host) = self.host() else { return };
        let is_shown = self.review.is_some();
        let Some(session) = &mut self.session else {
            return;
        };
        if !session.changes.look() {
            return;
        }
        let id = session.room.id.clone();
        let chat = &session.room.chat;
        // The original's steps are from before the fork.
        let own = session.forked_at.as_ref();
        let own = own.map_or(0, |at| chat.items_until((at.epoch, at.seq)));
        let steps = chat.transcript.changes(own);
        let folder = session.folder.clone();
        let of = id.clone();
        let read = move || -> Read {
            let told = host.changes(&id).map_err(|e| e.to_string())?;
            let home = std::env::home_dir();
            let review = review(&told, &steps, &folder, home.as_deref());
            let files = if is_shown { parse(&review) } else { Vec::new() };
            Ok((review, files))
        };
        let show =
            move |view: &mut Self, read: Read, window: &mut Window, cx: &mut Context<Self>| {
                let Some(session) = view.session_mut(&of) else {
                    return;
                };
                let (told, files) = match read {
                    Ok((review, files)) => (Ok(review), files),
                    Err(why) => (Err(why), Vec::new()),
                };
                let new = told.as_ref().ok().cloned();
                let again = session.changes.told(told);
                if view.current_session() != Some(&of) {
                    return;
                }
                if let (Some(screen), Some(new), true) = (&mut view.review, new, is_shown) {
                    screen.show(new, files, cx);
                }
                if again {
                    view.look_at_changes(window, cx);
                }
            };
        self.in_background(read, show, window, cx);
    }

    pub fn show_review(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let screen = ReviewScreen::new(cx);
        screen.focus.focus(window, cx);
        self.review = Some(screen);
        self.look_at_changes(window, cx);
        cx.notify();
    }

    /// False if it is not open.
    pub fn leave_review(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let was_open = self.review.take().is_some();
        if was_open {
            self.focus_prompt(window, cx);
            cx.notify();
        }
        was_open
    }

    /// Opens the screen. Says how many files there are, once that is known.
    pub fn changes_button(&self, cx: &mut Context<Self>) -> Option<Button> {
        let changes = &self.session.as_ref()?.changes;
        let label = match &changes.review {
            Some(review) if review.count > 0 => {
                let more = if review.partial { "+" } else { "" };
                format!("Changes ({}{more})", review.count)
            }
            _ => "Changes".into(),
        };
        Some(
            Button::new("changes")
                .label(label)
                .small()
                .on_click(cx.listener(|this, _, window, cx| this.show_review(window, cx))),
        )
    }

    pub fn render_review(&self, screen: &ReviewScreen, cx: &mut Context<Self>) -> Option<Div> {
        let changes = &self.session.as_ref()?.changes;
        let theme = cx.theme();
        let (border, muted) = (theme.border, theme.muted_foreground);
        let review = &screen.review;
        let is_read = !review.title.is_empty();
        let bar = h_flex()
            .gap_3()
            .px_4()
            .py_2()
            .border_b_1()
            .border_color(border);
        let hint = |text: &'static str| div().p_4().text_color(muted).child(text);
        let notes = review.notes.join(" ");
        Some(
            v_flex()
                .track_focus(&screen.focus)
                .flex_1()
                .min_h_0()
                .child(
                    bar.child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(if is_read { review.title } else { "Changes" }),
                            )
                            .child(div().text_xs().text_color(muted).child(notes)),
                    )
                    .when(!review.files.is_empty(), |bar| {
                        let label = if screen.folded {
                            "Unfold all"
                        } else {
                            "Fold all"
                        };
                        bar.child(
                            Button::new("fold")
                                .label(label)
                                .small()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(screen) = &mut this.review {
                                        screen.fold(cx);
                                    }
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        Button::new("review-refresh")
                            .label("Refresh")
                            .small()
                            .disabled(changes.is_looking())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.look_at_changes(window, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("review-done")
                            .label("Done")
                            .small()
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.leave_review(window, cx);
                            })),
                    ),
                )
                .children(changes.problem.clone().map(|why| {
                    let warning = cx.theme().warning;
                    div().px_4().py_2().text_sm().text_color(warning).child(why)
                }))
                .map(|main| match is_read {
                    false if changes.problem.is_some() => main,
                    false => main.child(hint("Looking for changes…")),
                    true if review.files.is_empty() => main.child(hint("Nothing has changed.")),
                    true => main.child(div().flex_1().min_h_0().child(screen.diff())),
                }),
        )
    }
}

/// One at a time, so that one which cannot be read does not hide the others.
fn parse(review: &Review) -> Vec<DiffFile> {
    let files = review.files.iter();
    let read = files.flat_map(|f| {
        DiffFile::parse(&f.patch).unwrap_or_else(|e| {
            pi_session_wire::log!("pi-desktop: a diff cannot be read: {e}");
            Vec::new()
        })
    });
    read.collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::component::diff::DiffFileStatus;
    use pi_session_protocol::SessionChanges;
    use serde_json::json;
    // Not the macro of the same name from `gpui_kit::*`.
    use std::prelude::v1::test;

    struct TestWindow(ReviewScreen);

    impl Render for TestWindow {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.0.diff())
        }
    }

    fn read(files: serde_json::Value) -> Review {
        let told: SessionChanges =
            serde_json::from_value(json!({"since": "start", "files": files})).unwrap();
        review(&told, &[], Path::new("/work"), None)
    }

    /// `n` files with 21 lines each, of which the first is `first`.
    fn many(n: usize, first: &str) -> Review {
        let file = |i: usize| {
            let lines = "+line\n".repeat(20);
            let hunks = format!("@@ -0,0 +1,21 @@\n+{first}\n{lines}");
            json!({"path": format!("src/file-{i:04}.rs"), "status": "added", "hunks": hunks})
        };
        read((0..n).map(file).collect())
    }

    #[test]
    fn every_kind_of_change_can_be_read() {
        let review = read(json!([
            {"path": "my notes.md", "status": "modified", "hunks":
                "@@ -1,2 +1,2 @@\n a\n-b\n+c\r\n\\ No newline at end of file\n@@ -9 +9,0 @@\n--- x\n"},
            {"path": "new \"ä\"", "status": "added", "hunks": "@@ -0,0 +1 @@\n+++ x\n"},
            {"path": "gone", "status": "deleted", "hunks": "@@ -1 +0,0 @@\n-x\n"},
            {"path": "b/ b/c", "status": "renamed", "oldPath": "a b/d"},
            {"path": "empty", "status": "added"},
            {"path": "picture.png", "status": "modified", "notShown": "binary"},
            {"path": "another/", "status": "added", "notShown": "kind"},
        ]));
        let files = parse(&review);
        let paths: Vec<_> = files.iter().map(|f| f.path().to_string()).collect();
        let keys: Vec<_> = review.files.iter().map(|f| f.key.clone()).collect();
        assert_eq!(paths, keys);
        let lines: Vec<_> = files
            .iter()
            .map(|f| (f.additions(), f.deletions()))
            .collect();
        let none = (0, 0);
        assert_eq!(lines, [(1, 2), (1, 0), (0, 1), none, none, none, none]);
        assert_eq!(files[1].status(), DiffFileStatus::Added);
        assert_eq!(files[2].status(), DiffFileStatus::Deleted);
    }

    #[gpui::test]
    fn a_new_list_does_not_take_the_user_elsewhere(cx: &mut TestAppContext) {
        cx.update(gpui_kit::component::init);
        let (view, cx) = cx.add_window_view(|_, cx| TestWindow(ReviewScreen::new(cx)));
        cx.simulate_resize(size(px(800.), px(400.)));
        let show = |review: Review, cx: &mut VisualTestContext| {
            let files = parse(&review);
            view.update(cx, |v, cx| {
                v.0.show(review, files, cx);
                cx.notify();
            });
            cx.run_until_parked();
        };
        let top = |cx: &mut VisualTestContext| {
            let state = view.read_with(cx, |v, _| v.0.state.clone());
            state.read_with(cx, |s, _| {
                let at = s.top_visible_line(DiffSide::Modified).unwrap();
                (at.path().to_string(), at.line())
            })
        };
        show(many(100, "one"), cx);
        assert_eq!(top(cx).0, "src/file-0000.rs");
        view.update(cx, |v, cx| {
            v.0.state.update(cx, |s, cx| {
                let at = DiffLinePosition::new("src/file-0050.rs", DiffSide::Modified, 9);
                s.scroll_to_line(at, cx);
            });
        });
        cx.run_until_parked();
        let before = top(cx);
        assert_eq!(before.0, "src/file-0050.rs");
        show(many(100, "two"), cx);
        let after = top(cx);
        assert!(
            after.0 == before.0 && after.1.abs_diff(before.1) <= 2,
            "{after:?}"
        );

        view.update(cx, |v, cx| v.0.fold(cx));
        show(many(101, "two"), cx);
        let state = view.read_with(cx, |v, _| v.0.state.clone());
        assert!(state.read_with(cx, |s, _| s.is_file_collapsed("src/file-0100.rs")));
    }
}
