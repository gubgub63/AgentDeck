//! Interactive building blocks: icon button and segmented control.

use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{icon, tip};
use crate::theme;

/// 28px square ghost icon button with hover state and tooltip. Add `.on_click(..)` on the result.
pub fn icon_button(id: impl Into<ElementId>, name: &str, tooltip: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .size(px(28.))
        .rounded(px(theme::RADIUS_CONTROL))
        .h_flex()
        .items_center()
        .justify_center()
        .text_color(theme::text_muted())
        .cursor_pointer()
        .hover(|d| d.bg(theme::bg_hover()).text_color(theme::text()))
        .active(|d| d.bg(theme::bg_selected()))
        .tooltip(tip(tooltip))
        .child(icon(name).size_4())
}

/// One option of a [`segmented`] control.
pub struct Segment {
    pub id: &'static str,
    pub icon: &'static str,
    pub tooltip: &'static str,
    pub active: bool,
}

/// Compact icon-only segmented control. Returns the container and the segment elements are
/// individually clickable: pass `on_click` to attach behaviour per segment index.
pub fn segmented<F>(segments: Vec<Segment>, on_click: F) -> Div
where
    F: Fn(usize, &mut Window, &mut App) + Clone + 'static,
{
    let mut row = div()
        .h_flex()
        .items_center()
        .gap(px(2.));
    for (ix, seg) in segments.into_iter().enumerate() {
        let handler = on_click.clone();
        let active = seg.active;
        row = row.child(
            div()
                .id(seg.id)
                .size(px(26.))
                .rounded(px(7.))
                .h_flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_color(if active { theme::text() } else { theme::text_muted() })
                .when(active, |d| d.bg(theme::bg_selected()))
                .when(!active, |d| d.hover(|d| d.bg(theme::bg_hover()).text_color(theme::text())))
                .tooltip(tip(seg.tooltip))
                .on_click(move |_, window, cx| handler(ix, window, cx))
                .child(icon(seg.icon).size_4()),
        );
    }
    row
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
        .h_flex()
        .items_center()
        .gap(px(2.))
        .p(px(2.))
        .rounded(px(theme::RADIUS_CONTROL))
        .bg(theme::bg_field());
    for (ix, seg) in segments.into_iter().enumerate() {
        let handler = on_click.clone();
        let active = seg.active;
        row = row.child(
            div()
                .id(seg.id)
                .h(px(22.))
                .px_2()
                .rounded(px(6.))
                .h_flex()
                .items_center()
                .cursor_pointer()
                .text_size(px(theme::TEXT_TINY))
                .text_color(if active { theme::text() } else { theme::text_muted() })
                .when(active, |d| d.bg(theme::bg_selected()))
                .when(!active, |d| d.hover(|d| d.bg(theme::bg_hover())))
                .on_click(move |_, window, cx| handler(ix, window, cx))
                .child(seg.label),
        );
    }
    row
}

pub fn kbd(label: impl Into<SharedString>) -> Div {
    div()
        .h(px(18.))
        .px_1()
        .rounded(px(theme::RADIUS_SM))
        .border_1()
        .border_color(theme::border())
        .font_family(theme::MONO)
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
