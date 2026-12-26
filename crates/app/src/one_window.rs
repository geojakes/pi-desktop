//! Small windows beside the main one, such as About. There is at most one of
//! each.

use std::collections::HashMap;

use gpui_kit::*;

/// Those that were opened, by their titles.
#[derive(Default)]
struct Open(HashMap<&'static str, AnyWindowHandle>);

impl Global for Open {}

/// Brings the window to the front, or opens it.
pub fn show<V: Render>(
    title: &'static str,
    size: Size<Pixels>,
    cx: &mut App,
    make: impl FnOnce(&mut Context<V>) -> V + 'static,
) {
    let open = cx.default_global::<Open>().0.get(title).copied();
    let there = open.map(|w| w.update(cx, |_, window, _| window.activate_window()));
    if matches!(there, Some(Ok(()))) {
        return;
    }
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::centered(None, size, cx)),
        titlebar: Some(TitlebarOptions {
            title: Some(title.into()),
            ..Default::default()
        }),
        is_resizable: false,
        is_minimizable: false,
        ..Default::default()
    };
    let window = gpui_kit::open_window(options, cx, move |_, cx| cx.new(make));
    cx.spawn(async move |cx| {
        if let Ok((window, _)) = window.await {
            cx.update(|cx| cx.default_global::<Open>().0.insert(title, window));
        }
    })
    .detach();
}
