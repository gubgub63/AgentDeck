//! AgentDeck: drive Claude Code, Codex, Cursor and Copilot sessions side by side (GPUI).
//!
//! `main` sets up the environment, loads the settings, binds the shortcuts and opens the `Workspace`
//! window. See `docs/ARCHITECTURE.md` for how the modules fit together.

// No console behind the window. The MCP helper still has the pipes its agent gave it.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

// First: its `tr!` macro is used by the modules below.
#[macro_use]
mod i18n;
mod activity;
mod arena_mention;
mod ask;
mod attention;
mod audio_dsp;
mod auth;
mod avatar;
mod bash;
mod browser;
mod call;
mod call_audio;
mod call_view;
mod card;
mod changes;
mod chat_pane;
mod checkpoint;
mod chime;
mod completion;
mod composer_menu;
mod crew;
mod crew_view;
mod data;
mod delegate;
mod dictation;
mod diff_notes;
mod effort_slider;
mod env;
mod files;
mod git;
mod history;
mod icons;
mod images;
mod listen;
mod master;
mod master_call;
mod master_jobs;
mod master_memory;
mod master_panel;
mod master_run;
// Its fake agents are shell scripts.
#[cfg(all(test, unix))]
mod master_trial;
mod media_viewer;
mod mention;
mod messages;
mod mission;
mod notify;
mod palette;
mod pstack;
mod remote;
mod running;
mod session;
mod settings;
mod settings_page;
mod ship;
mod ship_panel;
mod side;
mod sidebar;
mod slash;
#[cfg(not(target_os = "macos"))]
mod speech_stub;
mod summary;
mod terminal;
mod theme;
mod tiles;
mod transcript;
mod tts;
mod turn;
mod ui;
mod usage;
mod usage_sync;
mod user_message;
mod verify;
mod verify_panel;
mod voice;
#[cfg(all(windows, not(test)))]
mod webview;
mod working;
mod workspace;

use crate::i18n::t;
use gpui_kit::*;

use workspace::{
    CycleEffort, FocusPane1, FocusPane2, FocusPane3, FocusPane4, JumpAttention, NewClaude, NewCodex, OpenModelSwitcher,
    OpenSettings, Quit, ToggleBrowser, ToggleFiles, ToggleTerminal, ToggleChanges, ToggleMaster, ToggleMissionControl, TogglePalette, ToggleShip, ToggleSidebar, Workspace,
};

/// macOS thickens letters, light ones on dark most of all, unless `AppleFontSmoothing` is 0.
/// Set it for this app only, before the first letter is drawn: text gets the thin look of
/// `-webkit-font-smoothing: antialiased`.
#[cfg(target_os = "macos")]
fn draw_thin_text() {
    use core_foundation::{base::TCFType, number::CFNumber, string::CFString};
    use core_foundation_sys::preferences as prefs;
    let (key, off) = (CFString::new("AppleFontSmoothing"), CFNumber::from(0));
    // SAFETY: both objects outlive the call, and the last argument is a system constant.
    unsafe {
        prefs::CFPreferencesSetAppValue(
            key.as_concrete_TypeRef(),
            off.as_CFTypeRef(),
            prefs::kCFPreferencesCurrentApplication,
        );
    }
}

/// A shortcut written the Mac way, for this system.
fn shortcut<A: Action>(keys: &'static str, action: A, context: Option<&'static str>) -> KeyBinding {
    if cfg!(windows) {
        let (keys, context) = windows_shortcut(keys, context);
        // Kept for the life of the app, like the bindings themselves.
        KeyBinding::new(keys.leak(), action, context)
    } else {
        KeyBinding::new(keys, action, context)
    }
}

/// Control instead of Command. Without Shift, a Control key belongs to the shell of a terminal that
/// has the keyboard.
fn windows_shortcut<'a>(keys: &str, context: Option<&'a str>) -> (String, Option<&'a str>) {
    let keys = keys.replace("cmd-", "ctrl-");
    let context = context.or_else(|| (!keys.contains("shift-")).then_some("!Terminal"));
    (keys, context)
}

/// The shortcuts below, without `cmd-`: a web page that has the keyboard gives these back.
#[cfg(any(windows, test))]
pub(crate) const PAGE_KEYS: [&str; 22] = [
    "1", "2", "3", "4", "b", "shift-d", "shift-b", "shift-e", "shift-t", "l", "r", "k", "shift-p", "j", "shift-j", "shift-m", "n", "shift-n", "/", ".", ",", "q",
];

/// The menu bar, in the language of the app.
pub(crate) fn set_menus(cx: &mut App) {
    use gpui_kit::component::input;
    // Without an « Édition » menu, macOS does not give ⌘C and ⌘V to a web page.
    cx.set_menus([
        Menu::new("AgentDeck").items([
            MenuItem::action(t("Réglages…", "Settings…"), OpenSettings),
            MenuItem::separator(),
            MenuItem::action(t("Quitter AgentDeck", "Quit AgentDeck"), Quit),
        ]),
        Menu::new(t("Édition", "Edit")).items([
            MenuItem::os_action(t("Annuler", "Undo"), input::Undo, OsAction::Undo),
            MenuItem::os_action(t("Rétablir", "Redo"), input::Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action(t("Couper", "Cut"), input::Cut, OsAction::Cut),
            MenuItem::os_action(t("Copier", "Copy"), input::Copy, OsAction::Copy),
            MenuItem::os_action(t("Coller", "Paste"), input::Paste, OsAction::Paste),
            MenuItem::os_action(t("Tout sélectionner", "Select All"), input::SelectAll, OsAction::SelectAll),
        ]),
    ]);
}

fn main() {
    // An agent started this copy of the program to reach the app.
    if let Some(service) = browser::bridge::Service::asked() {
        return browser::bridge::run_server(service);
    }
    // First: later threads and child processes must see the login shell's PATH.
    env::hydrate();
    #[cfg(target_os = "macos")]
    draw_thin_text();
    settings::load_startup();
    // Create the runtime up front: backends need it, and a failure should be immediate.
    session::runtime();

    gpui_kit::application().with_assets(icons::Assets).run(|cx| {
        gpui_kit::init(cx);
        theme::apply(cx);
        notify::listen(cx);
        #[cfg(target_os = "macos")]
        if settings::notifications_enabled() {
            notify::authorize();
        }

        cx.bind_keys([
            shortcut("cmd-1", FocusPane1, None),
            shortcut("cmd-2", FocusPane2, None),
            shortcut("cmd-3", FocusPane3, None),
            shortcut("cmd-4", FocusPane4, None),
            shortcut("cmd-b", ToggleSidebar, None),
            shortcut("cmd-shift-d", ToggleChanges, None),
            shortcut("cmd-shift-b", ToggleBrowser, None),
            shortcut("cmd-shift-e", ToggleFiles, None),
            shortcut("cmd-shift-t", ToggleTerminal, None),
            shortcut("cmd-l", browser::FocusAddress, Some("Browser")),
            shortcut("cmd-r", browser::ReloadPage, Some("Browser")),
            shortcut("cmd-k", TogglePalette, None),
            shortcut("cmd-shift-p", ToggleShip, None),
            shortcut("cmd-j", JumpAttention, None),
            shortcut("cmd-shift-j", ToggleMissionControl, None),
            shortcut("cmd-shift-m", ToggleMaster, None),
            shortcut("cmd-n", NewClaude, None),
            shortcut("cmd-shift-n", NewCodex, None),
            shortcut("cmd-/", OpenModelSwitcher, None),
            shortcut("cmd-.", CycleEffort, None),
            shortcut("cmd-,", OpenSettings, None),
            shortcut("cmd-q", Quit, None),
        ]);
        cx.on_action(|_: &Quit, cx| cx.quit());
        set_menus(cx);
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
            // Windows keeps its own title bar, with its buttons; macOS draws the traffic lights over the app.
            titlebar: Some(TitlebarOptions {
                title: cfg!(windows).then(|| "AgentDeck".into()),
                appears_transparent: !cfg!(windows),
                traffic_light_position: Some(point(px(16.), px(15.))),
            }),
            window_background: WindowBackgroundAppearance::Blurred,
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, |window, cx| {
            window.set_background_appearance(WindowBackgroundAppearance::Blurred);
            let view = cx.new(|cx| Workspace::new(window, cx));
            cx.activate(true);
            view
        })
        .detach_and_log_err(cx);
    });
}

#[cfg(test)]
mod tests {
    #[core::prelude::v1::test]
    fn a_web_page_gives_back_every_shortcut() {
        let bound: Vec<&str> = include_str!("main.rs").split("shortcut(\"cmd-").skip(1).filter_map(|s| s.split_once("\", ").map(|(k, _)| k)).collect();
        assert!(bound.iter().all(|k| super::PAGE_KEYS.contains(k)), "{bound:?}");
        assert!(super::PAGE_KEYS.iter().all(|k| bound.contains(k)), "{bound:?}");
    }

    #[core::prelude::v1::test]
    fn windows_shortcuts_leave_control_keys_to_the_terminal() {
        assert_eq!(super::windows_shortcut("cmd-k", None), ("ctrl-k".into(), Some("!Terminal")));
        assert_eq!(super::windows_shortcut("cmd-shift-t", None), ("ctrl-shift-t".into(), None));
        assert_eq!(super::windows_shortcut("cmd-r", Some("Browser")), ("ctrl-r".into(), Some("Browser")));
    }
}
