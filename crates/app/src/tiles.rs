//! Tiled area: toolbar (layout toggle) + grid of chat panes.

use gpui_kit::component::button::*;
use gpui_kit::component::{ActiveTheme as _, Sizable as _};
use gpui_kit::component::StyledExt as _;
use gpui_kit::*;

use crate::workspace::Workspace;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    One,
    Two,
    Four,
}

impl Layout {
    pub fn count(self) -> usize {
        match self {
            Layout::One => 1,
            Layout::Two => 2,
            Layout::Four => 4,
        }
    }
}

fn layout_button(id: &'static str, label: &'static str, layout: Layout, ws: &Workspace, cx: &mut Context<Workspace>) -> Button {
    let b = Button::new(id).label(label).small().on_click(cx.listener(move |this, _, _, cx| this.set_layout(layout, cx)));
    if ws.layout == layout { b.primary() } else { b.ghost() }
}

pub fn render(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let th = cx.theme().clone();

    let toolbar = div()
        .h_flex()
        .items_center()
        .justify_between()
        .h(px(40.))
        .px_3()
        .flex_none()
        .border_b_1()
        .border_color(th.border)
        .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child("AgentDeck"))
        .child(
            div()
                .h_flex()
                .items_center()
                .gap_1()
                .child(div().text_xs().text_color(th.muted_foreground).mr_1().child("Layout"))
                .child(layout_button("layout-1", "1", Layout::One, ws, cx))
                .child(layout_button("layout-2", "2", Layout::Two, ws, cx))
                .child(layout_button("layout-4", "4", Layout::Four, ws, cx)),
        );

    let cell = |ix: usize| div().flex_1().min_w_0().min_h_0().h_full().flex().child(ws.panes[ix].clone());
    let grid = match ws.layout {
        Layout::One => div().size_full().flex().child(cell(0)),
        Layout::Two => div().size_full().flex().flex_row().gap_px().child(cell(0)).child(cell(1)),
        Layout::Four => div()
            .size_full()
            .v_flex()
            .gap_px()
            .child(div().flex_1().min_h_0().flex().flex_row().gap_px().child(cell(0)).child(cell(1)))
            .child(div().flex_1().min_h_0().flex().flex_row().gap_px().child(cell(2)).child(cell(3))),
    };

    div().flex_1().min_w_0().v_flex().h_full().child(toolbar).child(div().flex_1().min_h_0().flex().bg(th.border).child(grid))
}
