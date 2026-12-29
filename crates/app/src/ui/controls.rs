//! Interactive building blocks: icon button and segmented control.

use gpui_kit::component::StyledExt as _;
use gpui_kit::component::input::TextareaState;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{icon, tip};
use crate::i18n::t;
use crate::theme;

/// 28px square ghost icon button with hover state and tooltip. Add `.on_click(..)` on the result.
pub fn icon_button(id: impl Into<ElementId>, name: &str, tooltip: &'static str) -> Stateful<Div> {
    icon_square(id, icon(name).size_4(), tooltip)
        .text_color(theme::text_muted())
        .cursor_pointer()
        .hover(|d| d.bg(theme::bg_hover()).text_color(theme::text()))
        .active(|d| d.bg(theme::bg_selected()))
}

/// Shape shared by the icon buttons. No hover here: gpui panics when an element sets it twice.
fn icon_square(id: impl Into<ElementId>, glyph: impl IntoElement, tooltip: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .size(px(28.))
        .rounded(px(theme::RADIUS_CONTROL))
        .h_flex()
        .items_center()
        .justify_center()
        .tooltip(tip(tooltip))
        .child(glyph)
}

/// Pill over the bottom of a conversation that leads back to its end. `lit`: something new is there.
/// It centers itself: the parent only has to be `relative`.
pub fn to_latest(id: &'static str, label: &'static str, lit: bool) -> Stateful<Div> {
    div()
        .id(id)
        .absolute()
        .bottom(px(10.))
        .left(relative(0.5))
        .ml(px(-LATEST_W / 2.))
        .w(px(LATEST_W))
        .debug_selector(move || id.into())
        .occlude()
        .h(px(30.))
        .rounded_full()
        .h_flex()
        .items_center()
        .justify_center()
        .gap_1p5()
        .cursor_pointer()
        .bg(theme::bg_raised())
        .border_1()
        .border_color(theme::border_strong())
        .shadow_md()
        .text_size(px(theme::TEXT_SMALL))
        .text_color(if lit { theme::text() } else { theme::text_muted() })
        .hover(|d| d.text_color(theme::text()))
        .child(icon("arrow-down").size_3p5())
        .child(label)
}

const LATEST_W: f32 = 166.0;

/// Filled "stop" square: the outlined icon reads as an unchecked box.
pub fn stop_glyph(size: f32, color: Hsla) -> Div {
    div().flex_none().size(px(size)).rounded(px(2.)).bg(color)
}

/// Card of a message composer: text on top, one toolbar row below.
pub fn composer_card(focused: bool) -> Div {
    div()
        .w_full()
        .v_flex()
        .gap_1()
        .p_2()
        .rounded(px(theme::RADIUS_COMPOSER))
        .bg(theme::composer_fill())
        .border_1()
        .border_color(if focused { theme::border_strong() } else { theme::border() })
}

/// Text of a composer: room for two lines before it grows, a step larger than the interface.
pub fn composer_text(state: &Entity<TextareaState>) -> Div {
    div()
        .w_full()
        .min_h(px(52.))
        .pt_1()
        .child(crate::mention::field(state).text_size(px(theme::TEXT_COMPOSER)))
}

/// Send button of an empty composer: same shape, nothing to press yet.
pub fn composer_idle(id: impl Into<ElementId>) -> Stateful<Div> {
    icon_square(id, icon("arrow-up").size_4(), t("Écris un message pour l'envoyer", "Type a message to send"))
        .rounded_full()
        .cursor_default()
        .bg(theme::white(0.08))
        .text_color(theme::text_faint())
}

/// Main action of a composer (send, stop, call), last in its toolbar.
pub fn composer_action(id: impl Into<ElementId>, name: &str, tooltip: &'static str, fill: Hsla) -> Stateful<Div> {
    let glyph = match name {
        "square" => stop_glyph(10., theme::on_primary()).into_any_element(),
        _ => icon(name).size_4().into_any_element(),
    };
    icon_square(id, glyph, tooltip)
        .rounded_full()
        .bg(fill)
        .text_color(theme::on_primary())
        .cursor_pointer()
        .hover(move |d| d.bg(fill.opacity(0.85)))
        .active(move |d| d.bg(fill.opacity(0.7)))
}

/// Compact pill used by the model / permission switchers.
pub fn pill_button(id: impl Into<ElementId>, active: bool) -> Stateful<Div> {
    div()
        .id(id)
        .h_flex()
        .items_center()
        .gap_1()
        .h(px(22.))
        .px_1p5()
        .rounded(px(theme::RADIUS_CONTROL))
        .cursor_pointer()
        .text_size(px(theme::TEXT_SMALL))
        .text_color(theme::text_muted())
        .when(active, |d| d.bg(theme::bg_selected()).border_1().border_color(theme::border()))
        .when(!active, |d| d.hover(|d| d.bg(theme::bg_hover()).text_color(theme::text())))
}

pub struct TextSegment {
    pub id: &'static str,
    pub label: &'static str,
    pub active: bool,
}

/// Text segmented control (`Low | Medium | High`).
pub fn segmented_text<F>(segments: Vec<TextSegment>, on_click: F) -> Div
where
    F: Fn(usize, &mut Window, &mut App) + Clone + 'static,
{
    let mut row = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(2.))
        .p(px(2.))
        .rounded(px(theme::RADIUS_CONTROL))
        .bg(theme::white(0.06));
    for (ix, seg) in segments.into_iter().enumerate() {
        let handler = on_click.clone();
        let active = seg.active;
        row = row.child(
            div()
                .id(seg.id)
                .debug_selector(|| format!("segment-{}", seg.id))
                .h(px(22.))
                .px_2()
                .rounded(px(6.))
                .h_flex()
                .items_center()
                .cursor_pointer()
                .text_size(px(theme::TEXT_SMALL))
                .text_color(if active { theme::text() } else { theme::text_muted() })
                .when(active, |d| d.bg(theme::white(0.14)).font_weight(FontWeight::MEDIUM))
                .when(!active, |d| d.hover(|d| d.bg(theme::bg_hover())))
                .on_click(move |_, window, cx| handler(ix, window, cx))
                .child(seg.label),
        );
    }
    row
}

/// On/off switch. The clickable row around it owns the handler.
pub fn switch(on: bool) -> Div {
    div()
        .flex_none()
        .w(px(34.))
        .h(px(20.))
        .p(px(2.))
        .rounded_full()
        .flex()
        .when(on, |d| d.justify_end().bg(theme::primary()))
        .when(!on, |d| d.bg(theme::border_strong()))
        .child(div().size(px(16.)).rounded_full().bg(if on { theme::on_primary() } else { theme::text_muted() }))
}

pub fn kbd(label: impl Into<SharedString>) -> Div {
    div()
        .h(px(18.))
        .px_1()
        .rounded(px(theme::RADIUS_SM))
        .border_1()
        .border_color(theme::border())
        .text_size(px(theme::TEXT_TINY))
        .text_color(theme::text_faint())
        .h_flex()
        .items_center()
        .child(label.into())
}

pub fn badge(label: impl Into<SharedString>, color: Hsla) -> Div {
    div()
        .h(px(16.))
        .px_1()
        .rounded(px(theme::RADIUS_SM))
        .bg(color.opacity(0.14))
        .text_color(color)
        .font_family(theme::MONO)
        .text_size(px(theme::TEXT_TINY))
        .font_weight(FontWeight::MEDIUM)
        .h_flex()
        .items_center()
        .child(label.into())
}

pub fn progress_bar(percent: f32, color: Hsla, height: f32) -> Div {
    let pct = (percent / 100.0).clamp(0.0, 1.0);
    div()
        .h(px(height))
        .w_full()
        .rounded_full()
        .bg(theme::border())
        .overflow_hidden()
        .child(div().h_full().w(relative(pct)).rounded_full().bg(color))
}
