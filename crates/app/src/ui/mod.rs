//! Small reusable UI pieces: icons, monograms, status dots, icon buttons, segmented control.

mod controls;

pub use controls::{icon_button, segmented, Segment};

use agentdeck_core::AgentKind;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::component::StyledExt as _;
use gpui_kit::*;

use crate::session::Status;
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

/// Status as a dot (or a spinner while the agent is working).
pub fn status_indicator(status: Status) -> AnyElement {
    let color = theme::status_color(status);
    if matches!(status, Status::Working | Status::Starting) {
        div()
            .size(px(10.))
            .flex_none()
            .child(Spinner::new().xsmall().color(color))
            .into_any_element()
    } else {
        dot(color, 7.).into_any_element()
    }
}

/// Dot + word, e.g. "● idle".
pub fn status_badge(status: Status) -> Div {
    div()
        .h_flex()
        .items_center()
        .gap(px(6.))
        .text_size(px(theme::TEXT_SMALL))
        .text_color(theme::text_muted())
        .child(status_indicator(status))
        .child(theme::status_label(status))
}

/// Tooltip builder usable with `.tooltip(...)` on any stateful element.
pub fn tip(text: &'static str) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    move |window, cx| Tooltip::new(text).build(window, cx)
}

/// Keyboard hint chip, e.g. `kbd("⏎")`.
pub fn kbd(label: &'static str) -> Div {
    div()
        .px(px(5.))
        .h(px(16.))
        .rounded(px(4.))
        .border_1()
        .border_color(theme::border_strong())
        .text_size(px(10.))
        .text_color(theme::text_muted())
        .h_flex()
        .items_center()
        .child(label)
}
