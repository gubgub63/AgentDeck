//! AgentDeck: drive Claude Code and Codex sessions side by side (GPUI).

mod chat_pane;
mod data;
mod session;
mod sidebar;
mod theme;
mod tiles;
mod workspace;

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::*;

use workspace::{FocusPane1, FocusPane2, FocusPane3, FocusPane4, Quit, Workspace};

fn main() {
    // Create the runtime up front: backends need it, and a failure should be immediate.
    session::runtime();

    gpui_kit::application().with_assets(gpui_kit::assets::Assets).run(|cx| {
        gpui_kit::init(cx);
        Theme::change(ThemeMode::Dark, None, cx);

        cx.bind_keys([
            KeyBinding::new("cmd-1", FocusPane1, None),
            KeyBinding::new("cmd-2", FocusPane2, None),
            KeyBinding::new("cmd-3", FocusPane3, None),
            KeyBinding::new("cmd-4", FocusPane4, None),
            KeyBinding::new("cmd-q", Quit, None),
        ]);
        cx.on_action(|_: &Quit, cx| cx.quit());
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let bounds = Bounds::centered(None, size(px(1440.), px(900.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(960.), px(600.))),
            titlebar: Some(TitlebarOptions { title: Some("AgentDeck".into()), ..Default::default() }),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, |window, cx| {
            let view = cx.new(|cx| Workspace::new(window, cx));
            cx.activate(true);
            view
        })
        .detach_and_log_err(cx);
    });
}
