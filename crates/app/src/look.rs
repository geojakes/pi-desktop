//! How the app looks: the colours of Pi's own themes, its mark, and the parts
//! that several screens have in common.
//!
//! `look.json` has the colours for the parts of gpui-component. They are those
//! of `light.json` and `dark.json` in `@earendil-works/pi-coding-agent` 1.12,
//! which are written in OKHSL there. The greys between them are of the same
//! hues, and some light ones are a little darker, so that small text can be
//! read on the sidebar too. What only Pi has, such as the colour of a level of thinking, is here.

use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::{ActiveTheme, Theme, ThemeMode, ThemeSet, h_flex};
use gpui_kit::*;

const THEMES: &str = include_str!("look.json");

/// How wide the conversation gets, and all that stands in line with it.
pub const COLUMN: Pixels = px(760.);
/// Of the bar on top of each screen.
const BAR: Pixels = px(48.);
/// The sidebar leaves this to the buttons of the window, which are in it on a
/// Mac.
pub fn window_buttons(window: &Window) -> Pixels {
    let there = cfg!(target_os = "macos") && !window.is_fullscreen();
    px(if there { 40. } else { 8. })
}

/// Call once, before a window opens.
pub fn init(cx: &mut App) {
    let set: ThemeSet = serde_json::from_str(THEMES).expect("look.json is a set of themes");
    Theme::update(cx, |theme| {
        for config in set.themes {
            match config.mode {
                ThemeMode::Light => theme.light_theme = Rc::new(config),
                ThemeMode::Dark => theme.dark_theme = Rc::new(config),
            }
        }
    });
    // Only this reads them.
    Theme::change(cx.window_appearance(), None, cx);
}

/// The title bar of the main window. On a Mac, the app draws below its buttons.
pub fn title_bar() -> TitlebarOptions {
    let mac = cfg!(target_os = "macos");
    TitlebarOptions {
        title: Some("Pi Desktop".into()),
        appears_transparent: mac,
        traffic_light_position: mac.then(|| point(px(14.), px(14.))),
    }
}

/// What a step or a message stands on. Pi's terminal app has the same.
#[derive(Clone, Copy)]
pub enum Ground {
    Mine,
    Running,
    Done,
    Failed,
}

impl Ground {
    pub fn color(self, theme: &Theme) -> Hsla {
        let (light, dark) = match self {
            Self::Mine => (0xdfe7ec, 0x213b49),
            Self::Running => (0xe4e5e6, 0x34383a),
            Self::Done => (0xdee9e1, 0x254131),
            Self::Failed => (0xeee2e1, 0x5b282a),
        };
        let color = pick(theme, light, dark);
        match self {
            Self::Mine => color,
            // Many of them stand below each other, so they are quieter here.
            _ => theme.background.blend(color.opacity(0.55)),
        }
    }
}

/// The frame of the prompt box tells how much Pi thinks, as in the terminal.
pub fn thinking(level: Option<&str>, theme: &Theme) -> Hsla {
    let (light, dark) = match level {
        Some("minimal") => (0xb5c4cb, 0x68808d),
        Some("low") => (0x9fc2d5, 0x5489a4),
        Some("medium") => (0xa2b7e0, 0x6185cc),
        Some("high") => (0xb5a5e8, 0x9776e5),
        Some("xhigh") => (0xe585cd, 0xde54c1),
        Some("max") => (0xfe7479, 0xfe5462),
        _ => return theme.input,
    };
    pick(theme, light, dark)
}

fn pick(theme: &Theme, light: u32, dark: u32) -> Hsla {
    rgb(if theme.is_dark() { dark } else { light }).into()
}

/// The app's mark: the letter π of square blocks, in the three colours of Pi's
/// logo. It is not that logo.
pub fn mark(size: Pixels) -> Div {
    let unit = size / 5.;
    // Whole pixels, so that no gaps show between the blocks.
    let at = |n: f32| (unit * n).round();
    let block = |x: f32, y: f32, w: f32, h: f32, color: u32| {
        div()
            .absolute()
            .left(at(x))
            .top(at(y))
            .w(at(x + w) - at(x))
            .h(at(y + h) - at(y))
            .bg(rgb(color))
    };
    const CORAL: u32 = 0xf09082;
    const BLUE: u32 = 0x4d9abf;
    const YELLOW: u32 = 0xf1be58;
    div()
        .relative()
        .flex_none()
        .size(size)
        .child(block(0., 0., 5., 1., CORAL))
        .child(block(1., 1., 1., 4., BLUE))
        .child(block(3., 1., 1., 4., YELLOW))
        .child(block(4., 4., 1., 1., YELLOW))
}

/// The bar on top of a screen.
pub fn bar() -> Div {
    h_flex().flex_none().gap_2().px_4().min_h(BAR).py_1()
}

/// Puts something in line with the conversation.
pub fn column(content: impl IntoElement) -> Div {
    h_flex()
        .w_full()
        .flex_none()
        .justify_center()
        .child(div().w_full().min_w_0().max_w(COLUMN).child(content))
}

/// A note in line with the conversation, such as why Pi has stopped.
pub fn strip(text: impl Into<SharedString>, cx: &App) -> Div {
    let theme = cx.theme();
    h_flex()
        .gap_3()
        .p_3()
        .rounded(theme.radius_lg)
        .bg(theme.secondary)
        .text_sm()
        .child(div().flex_1().min_w_0().child(text.into()))
}

/// Turns while Pi is at work, as in the terminal.
pub struct Spinner {
    frame: usize,
    _turning: Task<()>,
}

impl Spinner {
    const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

    pub fn new(cx: &mut Context<Self>) -> Self {
        let turning = cx.spawn(async move |this, cx| {
            loop {
                let frame = Duration::from_millis(120);
                cx.background_executor().timer(frame).await;
                let turned = this.update(cx, |this, cx| {
                    this.frame = (this.frame + 1) % Self::FRAMES.len();
                    cx.notify();
                });
                if turned.is_err() {
                    break;
                }
            }
        });
        Self {
            frame: 0,
            _turning: turning,
        }
    }
}

impl Render for Spinner {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .w(px(14.))
            .font_family(theme.mono_font_family.clone())
            .text_color(theme.primary)
            .child(Self::FRAMES[self.frame])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // Not the macro of the same name from `gpui_kit::*`.
    use std::prelude::v1::test;

    /// The contrast of WCAG.
    fn contrast(a: Hsla, b: Hsla) -> f32 {
        let light = |c: Hsla| {
            let c = c.to_rgb();
            let part = |v: f32| match v {
                v if v <= 0.04045 => v / 12.92,
                v => ((v + 0.055) / 1.055).powf(2.4),
            };
            0.2126 * part(c.r) + 0.7152 * part(c.g) + 0.0722 * part(c.b) + 0.05
        };
        let (a, b) = (light(a), light(b));
        a.max(b) / a.min(b)
    }

    #[gpui::test]
    fn the_apps_own_text_can_be_read_where_it_stands(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::component::init(cx);
            init(cx);
            for mode in [ThemeMode::Light, ThemeMode::Dark] {
                Theme::change(mode, None, cx);
                let t = cx.theme();
                // That the file was used, not the themes of the component.
                assert!(t.theme_name().starts_with("Pi "), "{}", t.theme_name());
                let grounds = [Ground::Mine, Ground::Running, Ground::Done, Ground::Failed];
                let grounds = grounds.map(|g| g.color(t));
                let plain = [t.background, t.sidebar, t.secondary, t.popover];
                let on = |what: &str, text: Hsla, under: &[Hsla], least: f32| {
                    for under in under {
                        let c = contrast(text, *under);
                        assert!(c >= least, "{mode:?}: {what} on {under:?} is {c}");
                    }
                };
                on("text", t.foreground, &plain, 7.);
                on("text", t.foreground, &grounds, 7.);
                on("muted", t.muted_foreground, &plain, 4.5);
                on("muted", t.muted_foreground, &grounds[1..], 4.5);
                for (what, color) in [
                    ("warning", t.warning),
                    ("danger", t.danger),
                    ("success", t.success),
                    ("violet", t.primary),
                ] {
                    on(what, color, &plain, 4.5);
                }
                on("button", t.primary_foreground, &[t.primary], 4.5);
                let danger = [t.button_danger, t.button_danger_hover];
                on("danger button", t.button_danger_foreground, &danger, 4.5);
                // What a row of the sidebar says, when it is the chosen one.
                for (what, color) in [
                    ("title", t.foreground),
                    ("time", t.muted_foreground),
                    ("working", t.primary),
                    ("needs you", t.warning),
                    ("does not run", t.danger),
                ] {
                    on(what, color, &[t.sidebar_accent], 4.5);
                }
            }
        });
    }
}
