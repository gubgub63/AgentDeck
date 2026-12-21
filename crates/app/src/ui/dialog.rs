//! Shared popup chrome: modal backdrop and card, floating panels, dialog buttons.

use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme;

/// Full-window dimming layer that centers its card and blocks everything below it.
/// Add the dismiss handler with `.on_mouse_down(..)`; the card swallows its own clicks.
pub fn backdrop(id: impl Into<ElementId>) -> Stateful<Div> {
    div().id(id).absolute().inset_0().occlude().bg(theme::scrim()).p_6().h_flex().items_center().justify_center()
}

/// Surface shared by every floating element (modals, popovers, drawers).
pub fn floating<E: Styled>(el: E) -> E {
    el.rounded(px(theme::RADIUS_CARD)).bg(theme::popover()).border_1().border_color(theme::border_strong()).shadow_xl()
}

pub fn dialog_card(id: impl Into<ElementId>, max_w: f32) -> Stateful<Div> {
    floating(div().id(id).w_full().max_w(px(max_w)).max_h(relative(0.92)).v_flex().overflow_hidden())
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

pub fn dialog_header(title: &'static str, subtitle: &'static str, close: Stateful<Div>) -> Div {
    div()
        .flex_none()
        .flex()
        .items_start()
        .gap_3()
        .pl_5()
        .pr_3()
        .pt_4()
        .pb_2()
        .child(
            div()
                .v_flex()
                .gap_1()
                .flex_1()
                .min_w_0()
                .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).text_color(theme::text()).child(title))
                .child(div().w_full().text_size(px(theme::TEXT_SMALL)).text_color(theme::text_muted()).child(subtitle)),
        )
        .child(close)
}

pub fn dialog_footer() -> Div {
    div().flex_none().h_flex().items_center().gap_2().px_5().py_3().border_t_1().border_color(theme::border())
}

/// Heading above a field or a list inside a popup.
pub fn field_label(text: impl Into<SharedString>) -> Div {
    div().text_size(px(theme::TEXT_SMALL)).font_weight(FontWeight::MEDIUM).text_color(theme::text_muted()).child(text.into())
}

/// One bordered container whose children are rows separated by hairlines.
pub fn row_group(rows: Vec<AnyElement>) -> Div {
    div()
        .v_flex()
        .rounded(px(theme::RADIUS_CONTROL))
        .bg(theme::bg_surface())
        .border_1()
        .border_color(theme::border())
        .overflow_hidden()
        .children(rows.into_iter().enumerate().map(|(ix, row)| {
            div().w_full().when(ix > 0, |d| d.border_t_1().border_color(theme::border())).child(row)
        }))
}

fn button(id: impl Into<ElementId>, label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .h(px(30.))
        .px_3()
        .rounded(px(theme::RADIUS_CONTROL))
        .h_flex()
        .items_center()
        .text_size(px(theme::TEXT_UI))
        .font_weight(FontWeight::MEDIUM)
        .child(label)
}

pub fn ghost_button(id: impl Into<ElementId>, label: &'static str) -> Stateful<Div> {
    button(id, label)
        .cursor_pointer()
        .text_color(theme::text_muted())
        .hover(|d| d.bg(theme::bg_hover()).text_color(theme::text()))
        .active(|d| d.bg(theme::bg_selected()))
}

pub fn outline_button(id: impl Into<ElementId>, label: &'static str) -> Stateful<Div> {
    button(id, label)
        .cursor_pointer()
        .text_color(theme::text())
        .border_1()
        .border_color(theme::border_strong())
        .hover(|d| d.bg(theme::bg_hover()))
        .active(|d| d.bg(theme::bg_selected()))
}

pub fn primary_button(id: impl Into<ElementId>, label: &'static str, enabled: bool) -> Stateful<Div> {
    button(id, label)
        .when(enabled, |d| {
            d.cursor_pointer()
                .bg(theme::primary())
                .text_color(theme::on_primary())
                .hover(|d| d.opacity(0.9))
                .active(|d| d.opacity(0.8))
        })
        .when(!enabled, |d| d.bg(theme::bg_selected()).text_color(theme::text_faint()).cursor_default())
}
