//! Design tokens of AgentDeck: every color, radius and metric lives here.
//!
//! The palette is a warm near-black theme (Grok Build inspired) in four layers (sidebar/app, pane, raised card,
//! hover), subtle translucent borders, one neutral "ink" accent for primary actions, and agent
//! colors reserved for small accents (dot, monogram, focus ring).

use agentdeck_core::AgentKind;
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::*;


// ---- metrics ------------------------------------------------------------------------------

pub const RADIUS_CONTROL: f32 = 8.0;
pub const RADIUS_CARD: f32 = 12.0;
pub const RADIUS_COMPOSER: f32 = 22.0;
/// Height of the integrated titlebar band (traffic lights live inside it).
pub const TOPBAR_H: f32 = 44.0;
pub const CONTENT_MAX_W: f32 = 720.0;
pub const SIDEBAR_MIN_W: f32 = 220.0;
pub const SIDEBAR_MAX_W: f32 = 420.0;
pub const SIDEBAR_DEFAULT_W: f32 = 276.0;

// ---- fonts / type scale -------------------------------------------------------------------

pub const MONO: &str = "Menlo";
pub const TEXT_UI: f32 = 13.0;
pub const TEXT_SMALL: f32 = 12.0;
pub const TEXT_TINY: f32 = 11.0;
pub const TEXT_CHAT: f32 = 14.5;
pub const LINE_CHAT: f32 = 1.62;

// ---- palette ------------------------------------------------------------------------------

fn hex(v: u32) -> Hsla {
    rgb(v).into()
}

/// White at the given opacity: used for hover/selected overlays and hairlines on graphite.
pub fn white(alpha: f32) -> Hsla {
    hsla(0., 0., 1., alpha)
}

/// Sidebar background: one step lighter than the content area.
pub fn bg_app() -> Hsla {
    hex(0x22211E)
}
/// Content area background (near-black, no card chrome around it).
pub fn bg_pane() -> Hsla {
    hex(0x1B1A17)
}
/// Composer field fill.
pub fn bg_field() -> Hsla {
    hex(0x212120)
}
/// Raised cards, composer, user bubbles.
pub fn bg_raised() -> Hsla {
    hex(0x262522)
}
pub fn bg_raised_hover() -> Hsla {
    hex(0x302F2B)
}
pub fn bg_hover() -> Hsla {
    white(0.055)
}
pub fn bg_selected() -> Hsla {
    hex(0x373530)
}
/// Floating menus (autocomplete).
pub fn popover() -> Hsla {
    hex(0x262522)
}
pub fn border() -> Hsla {
    white(0.07)
}
/// Faint 1px outline of user messages and the composer.
pub fn border_faint() -> Hsla {
    white(0.09)
}
pub fn border_strong() -> Hsla {
    white(0.16)
}
pub fn text() -> Hsla {
    hex(0xE9E7E2)
}
pub fn text_muted() -> Hsla {
    hex(0x9C9992)
}
pub fn text_faint() -> Hsla {
    hex(0x65625C)
}
/// The accent: ink-white fill for primary actions (send, Allow).
pub fn primary() -> Hsla {
    hex(0xF2F0EB)
}
pub fn on_primary() -> Hsla {
    hex(0x171614)
}

/// Usage ring at normal severity: a muted light accent.
pub fn usage_normal() -> Hsla {
    hex(0xB4B0A8)
}

pub fn green() -> Hsla {
    hex(0x3FCB72)
}
pub fn amber() -> Hsla {
    hex(0xF69412)
}
/// Diff additions / deletions.
pub fn diff_add() -> Hsla {
    hex(0x3FCB72)
}
pub fn diff_del() -> Hsla {
    hex(0xFF4D5E)
}
pub fn red() -> Hsla {
    hex(0xFC3F48)
}
pub fn blue() -> Hsla {
    hex(0x5B9CFF)
}

pub fn agent_color(kind: AgentKind) -> Hsla {
    match kind {
        AgentKind::Claude => hex(0xDA7A56),
        AgentKind::Codex => hex(0x5B9DFF),
    }
}

pub fn agent_name(kind: AgentKind) -> &'static str {
    match kind {
        AgentKind::Claude => "Claude",
        AgentKind::Codex => "Codex",
    }
}

/// One-letter monogram used instead of brand logos.
pub fn agent_letter(kind: AgentKind) -> &'static str {
    match kind {
        AgentKind::Claude => "C",
        AgentKind::Codex => "X",
    }
}

/// Install the AgentDeck palette on top of the component theme.
pub fn apply(cx: &mut App) {
    Theme::change(ThemeMode::Dark, None, cx);
    Theme::update(cx, |t| {
        t.radius = px(RADIUS_CONTROL);
        t.radius_lg = px(RADIUS_CARD);
        t.font_size = px(TEXT_UI);
        t.mono_font_family = MONO.into();
        let c = &mut t.colors;
        c.background = bg_pane();
        c.foreground = text();
        c.border = border();
        c.input = border_strong();
        c.muted = bg_raised();
        c.muted_foreground = text_muted();
        c.accent = bg_hover();
        c.accent_foreground = text();
        c.secondary = bg_raised();
        c.secondary_hover = bg_raised_hover();
        c.secondary_active = bg_raised_hover();
        c.secondary_foreground = text();
        c.primary = primary();
        c.primary_hover = hex(0xFFFFFF);
        c.primary_active = hex(0xD8D5CF);
        c.primary_foreground = on_primary();
        c.popover = hex(0x262522);
        c.popover_foreground = text();
        c.sidebar = bg_app();
        c.sidebar_foreground = text();
        c.sidebar_border = border();
        c.sidebar_accent = bg_selected();
        c.sidebar_accent_foreground = text();
        c.ring = white(0.28);
        c.list = bg_pane();
        c.list_hover = bg_hover();
        c.list_active = bg_selected();
        c.selection = hsla(0.6, 0.8, 0.65, 0.3);
        c.caret = text();
        c.link = blue();
        c.danger = red();
        c.danger_foreground = hex(0x1B0C0C);
        c.success = green();
        c.warning = amber();
        c.scrollbar_thumb = white(0.18);
        c.scrollbar_thumb_hover = white(0.3);
        c.title_bar = bg_app();
        c.title_bar_border = border();
        c.window_border = border();
        c.skeleton = bg_raised();
    });
}
