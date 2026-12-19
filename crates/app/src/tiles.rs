//! Main area: minimal top bar (sidebar toggle, layout switcher) + grid of chat panes.

use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme;
use crate::ui::{self, Segment};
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

/// Width reserved for the macOS traffic lights when they are not inside the sidebar.
const TRAFFIC_LIGHTS_W: f32 = 78.0;

fn top_bar(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let layouts = [Layout::One, Layout::Two, Layout::Four];
    let segments = vec![
        Segment { id: "layout-1", icon: "square", tooltip: "Single pane", active: ws.layout == Layout::One },
        Segment { id: "layout-2", icon: "columns-2", tooltip: "Two panes", active: ws.layout == Layout::Two },
        Segment { id: "layout-4", icon: "grid-2x2", tooltip: "Four panes", active: ws.layout == Layout::Four },
    ];
    let this = cx.entity().downgrade();
    let switcher = ui::segmented(segments, move |ix, _, cx| {
        this.update(cx, |ws, cx| ws.set_layout(layouts[ix], cx)).ok();
    });

    div()
        .h_flex()
        .items_center()
        .justify_between()
        .h(px(theme::TOPBAR_H))
        .px_3()
        .flex_none()
        .window_control_area(WindowControlArea::Drag)
        .child(
            div()
                .h_flex()
                .items_center()
                .gap_2()
                .when(!ws.sidebar_visible, |d| d.pl(px(TRAFFIC_LIGHTS_W)))
                .when(!ws.sidebar_visible, |d| {
                    d.child(
                        ui::icon_button("show-sidebar", "panel-left", "Show sidebar  ⌘B")
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))),
                    )
                }),
        )
        .child(switcher)
}

pub fn render(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let multi = ws.layout.count() > 1;
    let cell = |ix: usize| div().flex_1().min_w_0().min_h_0().h_full().flex().child(ws.panes[ix].clone());
    let row = |a: usize, b: usize| {
        div().flex_1().min_h_0().w_full().flex().flex_row().gap_2().child(cell(a)).child(cell(b))
    };
    let grid = match ws.layout {
        Layout::One => div().size_full().flex().child(cell(0)),
        Layout::Two => div().size_full().flex().flex_row().gap_2().child(cell(0)).child(cell(1)),
        Layout::Four => div().size_full().v_flex().gap_2().child(row(0, 1)).child(row(2, 3)),
    };

    div()
        .flex_1()
        .min_w_0()
        .v_flex()
        .h_full()
        .bg(if multi { theme::bg_app() } else { theme::bg_pane() })
        .child(top_bar(ws, cx))
        .child(div().flex_1().min_h_0().flex().when(multi, |d| d.px_2().pb_2()).child(grid))
}
