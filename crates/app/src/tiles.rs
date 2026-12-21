//! Main area: minimal top bar (title chip, layout switcher) + grid of chat panes.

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
    // With one pane its title chip lives in the bar; with several, each pane has its own.
    let single = ws.layout == Layout::One;
    let header = single.then(|| ws.panes[0].update(cx, |p, cx| p.header(cx)));

    div()
        .h_flex()
        .items_center()
        .gap_2()
        .h(px(theme::TOPBAR_H))
        .px_3()
        .flex_none()
        .window_control_area(WindowControlArea::Drag)
        .when(!ws.sidebar_visible, |d| {
            d.pl(px(TRAFFIC_LIGHTS_W)).child(
                ui::icon_button("show-sidebar", "panel-left", "Show sidebar  ⌘B")
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))),
            )
        })
        .child(div().flex_1().min_w_0().h_flex().children(header))
        .child(switcher)
        .child({
            let n = ws.changes.snapshot.files.len();
            div()
                .id("toggle-changes")
                .h_flex()
                .items_center()
                .gap_1()
                .child(
                    ui::icon_button("changes-btn", "git-compare", "Changes  ⌘⇧D")
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_changes(cx))),
                )
                .when(n > 0, |d| d.child(ui::badge(n.to_string(), theme::amber())))
        })
        .child({
            let (label, color) = match ws.verify_status {
                crate::verify::VerifyStatus::Idle => ("Verify", theme::text_muted()),
                crate::verify::VerifyStatus::Running => ("Verify…", theme::amber()),
                crate::verify::VerifyStatus::Passed => ("Verify", theme::green()),
                crate::verify::VerifyStatus::Failed => ("Verify", theme::red()),
                crate::verify::VerifyStatus::Disabled => ("Verify off", theme::text_faint()),
                crate::verify::VerifyStatus::Unavailable => ("Verify", theme::text_faint()),
            };
            div()
                .id("verify-badge")
                .cursor_pointer()
                .on_click(cx.listener(|this, _, _, cx| this.toggle_verify_drawer(cx)))
                .child(ui::badge(label, color))
        })
}

pub fn render(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    // Panes are separated by hairlines, not boxed cards.
    let cell = |ix: usize, left: bool, top: bool| {
        div()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .h_full()
            .flex()
            .when(left, |d| d.border_l_1().border_color(theme::border()))
            .when(top, |d| d.border_t_1().border_color(theme::border()))
            .child(ws.panes[ix].clone())
    };
    let row = |a: usize, b: usize, top: bool| {
        div().flex_1().min_h_0().w_full().flex().flex_row().child(cell(a, false, top)).child(cell(b, true, top))
    };
    let grid = match ws.layout {
        Layout::One => div().size_full().flex().child(cell(0, false, false)),
        Layout::Two => div().size_full().flex().flex_row().child(cell(0, false, false)).child(cell(1, true, false)),
        Layout::Four => div().size_full().v_flex().child(row(0, 1, false)).child(row(2, 3, true)),
    };

    div()
        .flex_1()
        .min_w_0()
        .v_flex()
        .h_full()
        .bg(theme::bg_chat())
        .child(top_bar(ws, cx))
        .child(div().flex_1().min_h_0().flex().child(grid))
}
