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
        .gap(px(2.))
        .p(px(2.))
        .rounded(px(theme::RADIUS_CONTROL))
        .bg(theme::white(0.05))
        .border_1()
        .border_color(theme::border());
    for (ix, seg) in segments.into_iter().enumerate() {
        let handler = on_click.clone();
        let active = seg.active;
        row = row.child(
            div()
                .id(seg.id)
                .size(px(26.))
                .rounded(px(6.))
                .h_flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_color(if active { theme::text() } else { theme::text_muted() })
                .when(active, |d| d.bg(theme::bg_raised_hover()))
                .when(!active, |d| d.hover(|d| d.bg(theme::bg_hover()).text_color(theme::text())))
                .tooltip(tip(seg.tooltip))
                .on_click(move |_, window, cx| handler(ix, window, cx))
                .child(icon(seg.icon).size_4()),
        );
    }
    row
}
