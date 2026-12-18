//! The chat window: transcript, prompt box, and the Pi process behind them.

use std::path::PathBuf;
use std::sync::Arc;

use futures::StreamExt;
use futures::channel::mpsc::{UnboundedSender, unbounded};
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::text::TextView;
use gpui_kit::component::{ActiveTheme, Disableable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::*;
use pi_rpc::{
    AssistantBlock, Chat, ChatStatus, Incoming, PiConfig, PiProcess, ToolStatus, TranscriptItem,
    find_pi,
};

pub struct ChatView {
    folder: PathBuf,
    chat: Chat,
    pi: Option<Arc<PiProcess>>,
    /// Shown instead of the transcript when Pi cannot start.
    problem: Option<String>,
    input: Entity<InputState>,
    scroll: ScrollHandle,
    /// Records from the current Pi process. Replaced on restart, so a late
    /// record from an old process is dropped with its channel.
    _pump: Option<Task<()>>,
    _quit: Option<Subscription>,
}

/// How long Pi gets to exit on its own when the app quits.
const QUIT_GRACE: std::time::Duration = std::time::Duration::from_secs(1);

impl Drop for ChatView {
    fn drop(&mut self) {
        if let Some(pi) = self.pi.take() {
            pi.stop_blocking(QUIT_GRACE);
        }
    }
}

impl ChatView {
    pub fn new(folder: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Ask Pi, for example \"list the files here\"")
        });
        cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
            if let InputEvent::PressEnter {
                secondary: false,
                shift: false,
            } = event
            {
                this.send(window, cx);
            }
        })
        .detach();
        let mut view = Self {
            folder,
            chat: Chat::new(),
            pi: None,
            problem: None,
            input,
            scroll: ScrollHandle::new(),
            _pump: None,
            _quit: None,
        };
        // Quitting must not leave Pi running a tool in the background.
        view._quit = Some(cx.on_app_quit(|view, _| {
            if let Some(pi) = view.pi.take() {
                pi.stop_blocking(QUIT_GRACE);
            }
            async {}
        }));
        view.start_pi(cx);
        view
    }

    fn start_pi(&mut self, cx: &mut Context<Self>) {
        if let Some(old) = self.pi.take() {
            // Pi in the middle of a tool may ignore a closed stdin.
            old.shutdown_then_kill(std::time::Duration::from_secs(3));
        }
        self.chat = Chat::new();
        self.problem = None;
        let program = match find_pi() {
            Ok(p) => p,
            Err(e) => {
                self.problem = Some(e.to_string());
                return;
            }
        };
        let mut config = PiConfig::new(program, self.folder.clone());
        // Desktop sessions are kept apart from terminal Pi's, so test chats
        // never show up in `pi -r`.
        match pi_rpc::desktop_session_dir() {
            Some(dir) if std::fs::create_dir_all(&dir).is_ok() => {
                config.extra_args = vec!["--session-dir".into(), dir.display().to_string()];
            }
            _ => config.extra_args = vec!["--no-session".into()],
        }
        let (tx, mut rx) = unbounded::<Incoming>();
        let sender: UnboundedSender<Incoming> = tx;
        match PiProcess::spawn(&config, move |rec| {
            let _ = sender.unbounded_send(rec);
        }) {
            Ok(pi) => self.pi = Some(Arc::new(pi)),
            Err(e) => {
                self.problem = Some(e.to_string());
                return;
            }
        }
        // Ask for Pi's state once, so the window shows Pi is ready.
        if let Some(pi) = &self.pi {
            let _ = pi.send(&pi_rpc::Command::GetState {
                id: Some(pi.next_id()),
            });
        }
        // Records arrive on Pi's reader thread; apply them here in batches
        // and repaint once per batch.
        self._pump = Some(cx.spawn(async move |this, cx| {
            while let Some(first) = rx.next().await {
                let mut batch = vec![first];
                while let Ok(Some(more)) = rx.try_recv().map(Some) {
                    batch.push(more);
                }
                let alive = this.update(cx, |view, cx| {
                    let mut changed = false;
                    for rec in batch {
                        let out = view.chat.apply(rec);
                        changed |= out.changed;
                        if let (Some(reply), Some(pi)) = (out.reply, &view.pi) {
                            let _ = pi.send(&reply);
                        }
                    }
                    if changed {
                        view.scroll.scroll_to_bottom();
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        }));
        cx.notify();
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().trim().to_owned();
        if text.is_empty() || self.chat.is_working() {
            return;
        }
        let Some(pi) = self.pi.clone() else { return };
        if pi.prompt(text).is_err() {
            self.chat
                .transcript
                .push_notice("Could not send the prompt: Pi is not running.");
        } else {
            self.chat.prompt_sent();
        }
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        if let Some(pi) = &self.pi {
            let _ = pi.abort();
        }
        cx.notify();
    }

    fn change_folder(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Run Pi here".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = picked.await
                && let Some(folder) = paths.into_iter().next()
            {
                let _ = this.update(cx, |view, cx| {
                    view.folder = folder;
                    view.start_pi(cx);
                });
            }
        })
        .detach();
    }

    fn status_text(&self) -> &'static str {
        if self.problem.is_some() {
            return "Pi is not available";
        }
        match self.chat.status {
            ChatStatus::Starting => "Starting Pi…",
            ChatStatus::Idle => "Ready",
            ChatStatus::Working => "Pi is working…",
            ChatStatus::Compacting => "Pi is compacting the conversation…",
            ChatStatus::Exited(_) => "Pi stopped",
        }
    }
}

impl Render for ChatView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let working = self.chat.is_working();
        let exited = matches!(self.chat.status, ChatStatus::Exited(_)) || self.problem.is_some();

        let header = h_flex()
            .gap_3()
            .px_4()
            .py_2()
            .border_b_1()
            .border_color(theme.border)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.folder.display().to_string()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(self.status_text()),
                    ),
            )
            .when(exited, |row| {
                row.child(
                    Button::new("restart")
                        .label("Restart Pi")
                        .on_click(cx.listener(|this, _, _, cx| this.start_pi(cx))),
                )
            })
            .child(
                Button::new("folder")
                    .label("Change folder")
                    .on_click(cx.listener(|this, _, _, cx| this.change_folder(cx))),
            );

        let mut transcript = v_flex()
            .id("transcript")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .p_4()
            .gap_3();
        if let Some(problem) = &self.problem {
            transcript = transcript.child(div().text_color(theme.danger).child(problem.clone()));
        } else if self.chat.transcript.items.is_empty() {
            transcript = transcript.child(
                div()
                    .text_color(theme.muted_foreground)
                    .child("Pi runs in the folder above. Ask it something to start."),
            );
        }
        for (i, item) in self.chat.transcript.items.iter().enumerate() {
            transcript = transcript.child(render_item(i, item, &theme));
        }

        let footer = h_flex()
            .gap_2()
            .p_3()
            .border_t_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex_1()
                    .child(Input::new(&self.input).disabled(exited)),
            )
            .child(if working {
                Button::new("stop")
                    .label("Stop")
                    .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
            } else {
                Button::new("send")
                    .label("Send")
                    .primary()
                    .disabled(exited)
                    .on_click(cx.listener(|this, _, window, cx| this.send(window, cx)))
            });

        v_flex()
            .size_full()
            .bg(theme.background)
            .text_color(theme.foreground)
            .child(header)
            .child(transcript)
            .child(footer)
    }
}

fn render_item(i: usize, item: &TranscriptItem, theme: &gpui_kit::component::Theme) -> AnyElement {
    match item {
        TranscriptItem::User(text) => h_flex()
            .justify_end()
            .child(
                div()
                    .max_w(relative(0.8))
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .bg(theme.secondary)
                    .child(text.clone()),
            )
            .into_any_element(),
        TranscriptItem::Assistant { blocks, streaming } => {
            let mut col = v_flex().gap_2();
            for (j, block) in blocks.iter().enumerate() {
                col = col.child(match block {
                    AssistantBlock::Text(text) => {
                        TextView::markdown(SharedString::from(format!("a-{i}-{j}")), text.clone())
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
            if *streaming {
                col = col.child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("…"),
                );
            }
            col.into_any_element()
        }
        TranscriptItem::Tool {
            name,
            summary,
            output,
            status,
            ..
        } => {
            let (label, color) = match status {
                ToolStatus::Running => ("running", theme.muted_foreground),
                ToolStatus::Done => ("done", theme.success),
                ToolStatus::Failed => ("failed", theme.danger),
            };
            let shown: String = output.lines().take(12).collect::<Vec<_>>().join("\n");
            let more = output.lines().count().saturating_sub(12);
            v_flex()
                .gap_1()
                .p_2()
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .child(
                    h_flex()
                        .gap_2()
                        .text_sm()
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(name.clone()))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_family("monospace")
                                .child(summary.clone()),
                        )
                        .child(div().text_xs().text_color(color).child(label)),
                )
                .when(!shown.is_empty(), |card| {
                    card.child(
                        div()
                            .text_xs()
                            .font_family("monospace")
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
        TranscriptItem::Notice(text) => div()
            .text_sm()
            .text_color(theme.muted_foreground)
            .child(text.clone())
            .into_any_element(),
    }
}
