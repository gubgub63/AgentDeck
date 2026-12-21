//! Design tokens of AgentDeck: Dark / Light / System palettes, radii, type scale.
//!
//! Helpers stay argument-free so existing call sites keep compiling. The active
//! palette is swapped by [`apply`] / [`set_choice`].

use std::sync::RwLock;

use agentdeck_core::AgentKind;
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::*;

use crate::settings::UserBubbleColor;

// ---- metrics ------------------------------------------------------------------------------

pub const RADIUS_SM: f32 = 6.0;
pub const RADIUS_CONTROL: f32 = 8.0;
pub const RADIUS_CARD: f32 = 12.0;
pub const RADIUS_COMPOSER: f32 = 14.0;
pub const RADIUS_USER_BUBBLE: f32 = 14.;
/// Height of the integrated titlebar band (traffic lights live inside it).
pub const TOPBAR_H: f32 = 44.0;
pub const CONTENT_MAX_W: f32 = 760.0;
pub const SIDEBAR_MIN_W: f32 = 220.0;
pub const SIDEBAR_MAX_W: f32 = 420.0;
pub const SIDEBAR_DEFAULT_W: f32 = 276.0;
pub const CHANGES_DEFAULT_W: f32 = 380.0;
pub const CHANGES_MIN_W: f32 = 300.0;
pub const CHAT_MIN_W: f32 = 480.0;
pub const CHAT_MIN_W_TWO: f32 = 680.0;

// ---- fonts / type scale -------------------------------------------------------------------

pub const UI_FONT: &str = ".AppleSystemUIFont";
pub const MONO: &str = "SF Mono";
pub const TEXT_UI: f32 = 13.0;
pub const TEXT_SMALL: f32 = 12.0;
pub const TEXT_TINY: f32 = 11.0;
pub const TEXT_CHAT: f32 = 14.0;
pub const LINE_CHAT: f32 = 1.60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeChoice {
    Dark,
    Light,
    System,
}

#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    pub bg_window: Hsla,
    pub bg_sidebar: Hsla,
    pub bg_pane: Hsla,
    pub bg_chat: Hsla,
    pub bg_surface: Hsla,
    pub bg_elevated: Hsla,
    pub bg_hover: Hsla,
    pub bg_selected: Hsla,
    pub border_subtle: Hsla,
    pub border_strong: Hsla,
    pub text_primary: Hsla,
    pub text_secondary: Hsla,
    pub text_muted: Hsla,
    pub primary: Hsla,
    pub on_primary: Hsla,
    pub agent_claude: Hsla,
    pub agent_codex: Hsla,
    pub status_added: Hsla,
    pub diff_add_bg: Hsla,
    pub status_removed: Hsla,
    pub diff_del_bg: Hsla,
    pub status_warning: Hsla,
    pub status_danger: Hsla,
    /// Activity accents: thinking (violet) and file reads (cyan).
    pub accent_violet: Hsla,
    pub accent_cyan: Hsla,
}

fn hex(v: u32) -> Hsla {
    rgb(v).into()
}

fn rgba(r: u8, g: u8, b: u8, a: f32) -> Hsla {
    let mut c: Hsla = rgb(((r as u32) << 16) | ((g as u32) << 8) | b as u32).into();
    c.a = a;
    c
}

fn dark_palette() -> Palette {
    Palette {
        dark: true,
        bg_window: rgba(24, 23, 21, 0.72),
        bg_sidebar: rgba(14, 14, 13, 0.84),
        bg_pane: rgba(22, 21, 19, 0.96),
        // Chat sits on the native blurred window. Keep it lighter and more
        // transparent than `bg_pane` so the desktop reads through without
        // washing out `text_primary`.
        bg_chat: rgba(46, 44, 40, 0.55),
        bg_surface: hex(0x1E1D1A),
        bg_elevated: hex(0x272622),
        bg_hover: rgba(255, 255, 255, 0.055),
        bg_selected: rgba(255, 255, 255, 0.095),
        border_subtle: rgba(255, 255, 255, 0.075),
        border_strong: rgba(255, 255, 255, 0.16),
        text_primary: hex(0xECEAE4),
        text_secondary: hex(0xA3A098),
        text_muted: hex(0x6E6B64),
        primary: hex(0xF2F0EB),
        on_primary: hex(0x161513),
        agent_claude: hex(0xDA7A56),
        agent_codex: hex(0x5B9DFF),
        status_added: hex(0x3FCB72),
        diff_add_bg: rgba(63, 203, 114, 0.12),
        status_removed: hex(0xFF5C6C),
        diff_del_bg: rgba(255, 92, 108, 0.12),
        status_warning: hex(0xF2A03D),
        status_danger: hex(0xFC4B55),
        accent_violet: hex(0xA48CF5),
        accent_cyan: hex(0x4CC3D6),
    }
}

fn light_palette() -> Palette {
    Palette {
        dark: false,
        bg_window: rgba(244, 243, 240, 0.76),
        bg_sidebar: rgba(238, 236, 231, 0.72),
        bg_pane: rgba(252, 251, 249, 0.98),
        bg_chat: rgba(248, 246, 242, 0.58),
        bg_surface: hex(0xF5F4F0),
        bg_elevated: hex(0xFFFFFF),
        bg_hover: rgba(20, 19, 17, 0.045),
        bg_selected: rgba(20, 19, 17, 0.08),
        border_subtle: rgba(20, 19, 17, 0.08),
        border_strong: rgba(20, 19, 17, 0.16),
        text_primary: hex(0x181715),
        text_secondary: hex(0x5C5953),
        text_muted: hex(0x8C8880),
        primary: hex(0x181715),
        on_primary: hex(0xFCFBF9),
        agent_claude: hex(0xC4623D),
        agent_codex: hex(0x2B6FE8),
        status_added: hex(0x1E8E49),
        diff_add_bg: rgba(30, 142, 73, 0.10),
        status_removed: hex(0xD63344),
        diff_del_bg: rgba(214, 51, 68, 0.10),
        status_warning: hex(0xC97810),
        status_danger: hex(0xD92D38),
        accent_violet: hex(0x6E4FD0),
        accent_cyan: hex(0x0C7F95),
    }
}

static CHOICE: RwLock<ThemeChoice> = RwLock::new(ThemeChoice::System);
static PALETTE: RwLock<Option<Palette>> = RwLock::new(None);

fn current() -> Palette {
    PALETTE.read().ok().and_then(|p| *p).unwrap_or_else(dark_palette)
}

pub fn choice() -> ThemeChoice {
    CHOICE.read().map(|c| *c).unwrap_or(ThemeChoice::System)
}

pub fn set_choice(choice: ThemeChoice) {
    if let Ok(mut c) = CHOICE.write() {
        *c = choice;
    }
}

pub fn cycle_choice() -> ThemeChoice {
    let next = match choice() {
        ThemeChoice::System => ThemeChoice::Dark,
        ThemeChoice::Dark => ThemeChoice::Light,
        ThemeChoice::Light => ThemeChoice::System,
    };
    set_choice(next);
    next
}

fn resolve_dark(cx: &App) -> bool {
    match choice() {
        ThemeChoice::Dark => true,
        ThemeChoice::Light => false,
        ThemeChoice::System => !matches!(
            cx.window_appearance(),
            WindowAppearance::Light | WindowAppearance::VibrantLight
        ),
    }
}

/// White at the given opacity on dark; ink at the given opacity on light.
pub fn white(alpha: f32) -> Hsla {
    if current().dark {
        hsla(0., 0., 1., alpha)
    } else {
        hsla(0., 0., 0.08, alpha)
    }
}

pub fn bg_app() -> Hsla {
    current().bg_sidebar
}
pub fn bg_window() -> Hsla {
    current().bg_window
}
pub fn bg_pane() -> Hsla {
    current().bg_pane
}
pub fn is_dark() -> bool {
    current().dark
}
pub fn bg_chat() -> Hsla {
    let mut c = current().bg_chat;
    if let Some(a) = crate::settings::chat_alpha_override() {
        c.a = crate::settings::clamp_alpha(a);
    }
    c
}

pub fn composer_fill() -> Hsla {
    bg_chat()
}
pub fn bg_field() -> Hsla {
    bg_surface()
}
pub fn bg_surface() -> Hsla {
    current().bg_surface
}
pub fn bg_raised() -> Hsla {
    current().bg_elevated
}
pub fn bg_hover() -> Hsla {
    current().bg_hover
}
pub fn bg_selected() -> Hsla {
    current().bg_selected
}
pub fn popover() -> Hsla {
    current().bg_elevated
}
pub fn border() -> Hsla {
    current().border_subtle
}
pub fn border_faint() -> Hsla {
    current().border_subtle
}
pub fn border_strong() -> Hsla {
    current().border_strong
}
pub fn text() -> Hsla {
    current().text_primary
}
pub fn text_muted() -> Hsla {
    current().text_secondary
}
pub fn text_faint() -> Hsla {
    current().text_muted
}
pub fn primary() -> Hsla {
    current().primary
}
pub fn on_primary() -> Hsla {
    current().on_primary
}
pub fn usage_normal() -> Hsla {
    current().text_secondary
}
pub fn green() -> Hsla {
    current().status_added
}
pub fn amber() -> Hsla {
    current().status_warning
}
pub fn diff_add() -> Hsla {
    current().status_added
}
pub fn diff_del() -> Hsla {
    current().status_removed
}
pub fn diff_add_bg() -> Hsla {
    current().diff_add_bg
}
pub fn diff_del_bg() -> Hsla {
    current().diff_del_bg
}
pub fn red() -> Hsla {
    current().status_danger
}
pub fn blue() -> Hsla {
    current().agent_codex
}
pub fn violet() -> Hsla {
    current().accent_violet
}
pub fn cyan() -> Hsla {
    current().accent_cyan
}
pub fn claude_orange() -> Hsla {
    current().agent_claude
}

// ---- user message bubble ----------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BubbleStyle {
    pub fill: Hsla,   // opaque (α = 1.0)
    pub text: Hsla,   // texte contrasté sur fill
    pub swatch: Hsla, // couleur de pastille dans Réglages
}

/// Solid preset colours `(dark fill, dark text, light fill, light text)`. `None` for « Sans bulle ».
fn bubble_colors(c: UserBubbleColor) -> Option<(u32, u32, u32, u32)> {
    match c {
        UserBubbleColor::None => None,
        UserBubbleColor::Neutral => Some((0x3A3834, 0xECEAE4, 0xE3E1DC, 0x181715)),
        UserBubbleColor::RustRed => Some((0xB83822, 0xFFFFFF, 0xB5331C, 0xFFFFFF)),
        UserBubbleColor::Blue => Some((0x2563EB, 0xFFFFFF, 0x1D5BD6, 0xFFFFFF)),
        UserBubbleColor::Amber => Some((0xAE5E08, 0xFFFFFF, 0xA65A08, 0xFFFFFF)),
        UserBubbleColor::Green => Some((0x1E7E4A, 0xFFFFFF, 0x197543, 0xFFFFFF)),
        UserBubbleColor::Violet => Some((0x6D42C9, 0xFFFFFF, 0x6338BF, 0xFFFFFF)),
    }
}

/// Opaque fill with contrasted text, no border. `None` keeps the bubble-less rendering.
pub fn user_bubble_style(c: UserBubbleColor, dark: bool) -> Option<BubbleStyle> {
    let (df, dt, lf, lt) = bubble_colors(c)?;
    let (fill, text) = if dark { (hex(df), hex(dt)) } else { (hex(lf), hex(lt)) };
    Some(BubbleStyle { fill, text, swatch: fill })
}

pub fn user_bubble_label(c: UserBubbleColor) -> &'static str {
    match c {
        UserBubbleColor::None => "Sans bulle",
        UserBubbleColor::Neutral => "Neutre",
        UserBubbleColor::RustRed => "Rouge Rust",
        UserBubbleColor::Blue => "Bleu",
        UserBubbleColor::Amber => "Ambre",
        UserBubbleColor::Green => "Vert",
        UserBubbleColor::Violet => "Violet",
    }
}

pub fn agent_color(kind: AgentKind) -> Hsla {
    match kind {
        AgentKind::Claude => current().agent_claude,
        AgentKind::Codex => current().agent_codex,
    }
}

pub fn agent_name(kind: AgentKind) -> &'static str {
    match kind {
        AgentKind::Claude => "Claude",
        AgentKind::Codex => "Codex",
    }
}

pub fn agent_letter(kind: AgentKind) -> &'static str {
    match kind {
        AgentKind::Claude => "C",
        AgentKind::Codex => "X",
    }
}

/// Install the AgentDeck palette on top of the component theme.
pub fn apply(cx: &mut App) {
    let dark = resolve_dark(cx);
    let p = if dark { dark_palette() } else { light_palette() };
    if let Ok(mut slot) = PALETTE.write() {
        *slot = Some(p);
    }
    Theme::change(if dark { ThemeMode::Dark } else { ThemeMode::Light }, None, cx);
    Theme::update(cx, |t| {
        t.radius = px(RADIUS_CONTROL);
        t.radius_lg = px(RADIUS_CARD);
        t.font_size = px(TEXT_UI);
        t.font_family = UI_FONT.into();
        t.mono_font_family = MONO.into();
        let c = &mut t.colors;
        // Root paints this behind the whole window. Keep it transparent so the
        // macOS blurred backdrop stays visible; panes paint their own fills.
        c.background = hsla(0., 0., 0., 0.);
        c.foreground = p.text_primary;
        c.border = p.border_subtle;
        c.input = p.border_strong;
        c.muted = p.bg_elevated;
        c.muted_foreground = p.text_secondary;
        c.accent = p.bg_hover;
        c.accent_foreground = p.text_primary;
        c.secondary = p.bg_elevated;
        c.secondary_hover = p.bg_selected;
        c.secondary_active = p.bg_selected;
        c.secondary_foreground = p.text_primary;
        c.primary = p.primary;
        c.primary_hover = p.primary;
        c.primary_active = p.primary;
        c.primary_foreground = p.on_primary;
        c.popover = p.bg_elevated;
        c.popover_foreground = p.text_primary;
        c.sidebar = p.bg_sidebar;
        c.sidebar_foreground = p.text_primary;
        c.sidebar_border = p.border_subtle;
        c.sidebar_accent = p.bg_selected;
        c.sidebar_accent_foreground = p.text_primary;
        c.ring = p.border_strong;
        c.list = p.bg_pane;
        c.list_hover = p.bg_hover;
        c.list_active = p.bg_selected;
        c.selection = hsla(0.6, 0.8, 0.65, 0.3);
        c.caret = p.text_primary;
        c.link = p.agent_codex;
        c.danger = p.status_danger;
        c.danger_foreground = p.on_primary;
        c.success = p.status_added;
        c.warning = p.status_warning;
        c.scrollbar_thumb = p.border_strong;
        c.scrollbar_thumb_hover = p.text_muted;
        c.title_bar = p.bg_sidebar;
        c.title_bar_border = p.border_subtle;
        c.window_border = p.border_subtle;
        c.skeleton = p.bg_elevated;
    });
}

#[cfg(test)]
mod tests {
    use super::{
        bg_surface, composer_fill, dark_palette, hex, is_dark, light_palette, user_bubble_label,
        user_bubble_style,
    };
    use crate::settings::{UserBubbleColor, USER_BUBBLE_ORDER};
    use gpui_kit::Hsla;

    #[test]
    fn composer_fill_tracks_chat_transparency_including_opaque() {
        let _guard = crate::settings::test_lock();
        crate::settings::set_chat_alpha_for_test(Some(1.0));
        let opaque = composer_fill();
        assert_eq!(opaque.a, 1.0);
        assert_ne!(opaque, bg_surface());
        crate::settings::set_chat_alpha_for_test(Some(0.2));
        let glassy = composer_fill();
        assert!((glassy.a - 0.2).abs() < 0.001);
        crate::settings::set_chat_alpha_for_test(None);
        let restored = composer_fill();
        assert!((restored.a - crate::settings::lot_a_alpha(is_dark())).abs() < 0.001);
    }

    fn channels(c: Hsla) -> [f32; 3] {
        let rgb = c.to_rgb();
        [rgb.r, rgb.g, rgb.b]
    }

    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 0.01)
    }

    const COLORED: [UserBubbleColor; 5] = [
        UserBubbleColor::RustRed,
        UserBubbleColor::Blue,
        UserBubbleColor::Amber,
        UserBubbleColor::Green,
        UserBubbleColor::Violet,
    ];

    #[test]
    fn bubble_fills_are_opaque_dark_and_light() {
        for c in USER_BUBBLE_ORDER.into_iter().filter(|c| *c != UserBubbleColor::None) {
            for dark in [true, false] {
                let s = user_bubble_style(c, dark).unwrap();
                assert_eq!(s.fill.a, 1.0, "{c:?} dark={dark} fill a={}", s.fill.a);
                assert_eq!(s.swatch, s.fill, "{c:?} dark={dark} swatch");
                if COLORED.contains(&c) {
                    assert!(close(channels(s.text), [1.0, 1.0, 1.0]), "{c:?} dark={dark} text not white");
                    assert_eq!(s.text.a, 1.0);
                }
            }
        }
        assert!(close(channels(user_bubble_style(UserBubbleColor::RustRed, true).unwrap().fill), channels(hex(0xB83822))));
        assert!(close(channels(user_bubble_style(UserBubbleColor::Blue, false).unwrap().fill), channels(hex(0x1D5BD6))));
    }

    #[test]
    fn none_has_no_bubble() {
        assert_eq!(user_bubble_style(UserBubbleColor::None, true), None);
        assert_eq!(user_bubble_style(UserBubbleColor::None, false), None);
    }

    #[test]
    fn order_and_labels() {
        let labels: Vec<&str> = USER_BUBBLE_ORDER.iter().map(|c| user_bubble_label(*c)).collect();
        assert_eq!(labels, ["Sans bulle", "Neutre", "Rouge Rust", "Bleu", "Ambre", "Vert", "Violet"]);
        assert_eq!(
            USER_BUBBLE_ORDER,
            [
                UserBubbleColor::None,
                UserBubbleColor::Neutral,
                UserBubbleColor::RustRed,
                UserBubbleColor::Blue,
                UserBubbleColor::Amber,
                UserBubbleColor::Green,
                UserBubbleColor::Violet,
            ]
        );
    }

    fn luminance(c: [f32; 3]) -> f32 {
        let lin = |v: f32| if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
        0.2126 * lin(c[0]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[2])
    }

    fn contrast(a: [f32; 3], b: [f32; 3]) -> f32 {
        let (la, lb) = (luminance(a), luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    #[test]
    fn dark_sidebar_is_darker_than_chat_and_preserves_blur() {
        let dark = dark_palette();
        let sidebar = luminance(channels(dark.bg_sidebar));
        let chat = luminance(channels(dark.bg_chat));
        assert!(sidebar < chat, "sidebar {sidebar:.4} >= chat {chat:.4}");
        assert!((0.75..=0.90).contains(&dark.bg_sidebar.a), "a={}", dark.bg_sidebar.a);
        let light = light_palette().bg_sidebar;
        assert!(luminance(channels(light)) > 0.7, "light sidebar not light");
    }

    #[test]
    fn all_bubbles_meet_wcag_aa_contrast() {
        for c in USER_BUBBLE_ORDER.into_iter().filter(|c| *c != UserBubbleColor::None) {
            for dark in [true, false] {
                let s = user_bubble_style(c, dark).unwrap();
                let ratio = contrast(channels(s.text), channels(s.fill));
                let min = if c == UserBubbleColor::Neutral { 7.0 } else { 4.5 };
                assert!(ratio >= min, "{c:?} dark={dark} contrast {ratio:.2} < {min}");
            }
        }
    }
}
