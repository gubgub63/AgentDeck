//! Small reusable UI pieces: icons, monograms, dots, icon buttons, segmented control.

mod controls;
mod dialog;

pub use controls::{badge, composer_action, composer_card, icon_button, kbd, pill_button, progress_bar, segmented_text, stop_glyph, switch, TextSegment};
pub use dialog::{
    backdrop, dialog_card, dialog_footer, dialog_header, field_label, floating, ghost_button, outline_button,
    primary_button, row_group,
};

use agentdeck_core::AgentKind;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::Icon;
use gpui_kit::component::StyledExt as _;
use gpui_kit::*;

use crate::theme;

/// A Lucide icon by file name (`"square-pen"`), drawn from the bundled asset set.
pub fn icon(name: &str) -> Icon {
    Icon::empty().path(format!("icons/{name}.svg"))
}

/// Letter monogram of an agent in a tinted rounded square (stands in for a logo).
pub fn monogram(kind: AgentKind, size: f32) -> Div {
    let color = theme::agent_color(kind);
    div()
        .flex_none()
        .size(px(size))
        .rounded(px((size * 0.3).max(4.)))
        .bg(color.opacity(0.16))
        .text_color(color)
        .text_size(px((size * 0.52).max(9.)))
        .font_weight(FontWeight::BOLD)
        .h_flex()
        .items_center()
        .justify_center()
        .child(theme::agent_letter(kind))
}

/// The agent's real logo when its app is installed (see `logos`), else the monogram.
pub fn agent_logo(kind: AgentKind, size: f32) -> AnyElement {
    match crate::logos::path(kind) {
        Some(path) => img(path.to_path_buf())
            .flex_none()
            .size(px(size))
            .rounded(px((size * 0.22).max(4.)))
            .into_any_element(),
        None => monogram(kind, size).into_any_element(),
    }
}

/// Small colored dot.
pub fn dot(color: Hsla, size: f32) -> Div {
    div().flex_none().size(px(size)).rounded_full().bg(color)
}

/// Tooltip builder usable with `.tooltip(...)` on any stateful element.
pub fn tip(text: &'static str) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    move |window, cx| Tooltip::new(text).build(window, cx)
}
