//! AgentDeck: drive Claude Code and Codex sessions side by side (GPUI).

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
mod changes;
mod chime;
mod card;
mod chat_pane;
mod checkpoint;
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
#[cfg(test)]
mod master_trial;
mod media_viewer;
mod mention;
mod messages;
mod mission;
mod notify;
mod palette;
mod remote;
mod running;
mod session;
mod settings;
mod settings_page;
mod ship;
mod ship_panel;
#[cfg(not(target_os = "macos"))]
mod speech_stub;
mod side;
mod sidebar;
mod slash;
mod summary;
mod terminal;
mod theme;
mod transcript;
mod user_message;
mod working;
mod pstack;
mod tiles;
mod ui;
mod turn;
mod tts;
mod usage;
mod usage_sync;
mod verify;
mod verify_panel;
mod voice;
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
            KeyBinding::new("cmd-1", FocusPane1, None),
            KeyBinding::new("cmd-2", FocusPane2, None),
            KeyBinding::new("cmd-3", FocusPane3, None),
            KeyBinding::new("cmd-4", FocusPane4, None),
            KeyBinding::new("cmd-b", ToggleSidebar, None),
            KeyBinding::new("cmd-shift-d", ToggleChanges, None),
            KeyBinding::new("cmd-shift-b", ToggleBrowser, None),
            KeyBinding::new("cmd-shift-e", ToggleFiles, None),
            KeyBinding::new("cmd-shift-t", ToggleTerminal, None),
            KeyBinding::new("cmd-l", browser::FocusAddress, Some("Browser")),
            KeyBinding::new("cmd-r", browser::ReloadPage, Some("Browser")),
            KeyBinding::new("cmd-k", TogglePalette, None),
            KeyBinding::new("cmd-shift-p", ToggleShip, None),
            KeyBinding::new("cmd-j", JumpAttention, None),
            KeyBinding::new("cmd-shift-j", ToggleMissionControl, None),
            KeyBinding::new("cmd-shift-m", ToggleMaster, None),
            KeyBinding::new("cmd-n", NewClaude, None),
            KeyBinding::new("cmd-shift-n", NewCodex, None),
            KeyBinding::new("cmd-/", OpenModelSwitcher, None),
            KeyBinding::new("cmd-.", CycleEffort, None),
            KeyBinding::new("cmd-,", OpenSettings, None),
            KeyBinding::new("cmd-q", Quit, None),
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
            titlebar: Some(TitlebarOptions {
                title: None,
                appears_transparent: true,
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
