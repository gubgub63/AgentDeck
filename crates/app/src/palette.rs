//! Command palette (`⌘K`): sessions, actions, projects.

use gpui_kit::component::input::Input;
use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::data::relative_time;
use crate::theme;
use crate::tiles::Layout;
use crate::ui::{self, icon};
use crate::workspace::Workspace;
use agentdeck_core::AgentKind;

#[derive(Clone)]
pub enum PaletteItem {
    Session { project: usize, conv_id: String, title: String, agent: AgentKind, updated: i64 },
    Action { id: &'static str, label: &'static str, shortcut: &'static str },
    Project { index: usize, name: String },
}

pub fn items(ws: &Workspace, query: &str) -> Vec<PaletteItem> {
    let q = query.trim().to_lowercase();
    let mut out = Vec::new();
    let actions = [
        ("new-claude", "New Claude chat", "⌘N"),
        ("new-codex", "New Codex chat", "⌘⇧N"),
        ("arena", "Arena: compare isolated candidates", ""),
        ("audit-diff", "Audit diff in fresh session", ""),
        ("switch-model", "Switch model", "⌘/"),
        ("toggle-changes", "Toggle Changes panel", "⌘⇧D"),
        ("run-verify", "Run verification", ""),
        ("toggle-sidebar", "Toggle Sidebar", "⌘B"),
        ("mission-control", "Mission Control", "⌘⇧J"),
        ("jump-attention", "Next session needing attention", "⌘J"),
        ("layout-1", "Switch layout 1", ""),
        ("layout-2", "Switch layout 2", ""),
        ("layout-4", "Switch layout 4", ""),
        ("theme", "Toggle Dark/Light/System theme", ""),
        ("refresh-usage", "Refresh usage limits", ""),
    ];
    for (id, label, shortcut) in actions {
        if q.is_empty() || label.to_lowercase().contains(&q) {
            out.push(PaletteItem::Action { id, label, shortcut });
        }
    }
    for (pi, entry) in ws.projects.iter().enumerate() {
        if q.is_empty() || entry.project.name.to_lowercase().contains(&q) {
            out.push(PaletteItem::Project { index: pi, name: entry.project.name.clone() });
        }
        for conv in &entry.conversations {
            if q.is_empty() || conv.title.to_lowercase().contains(&q) || entry.project.name.to_lowercase().contains(&q) {
                out.push(PaletteItem::Session {
                    project: pi,
                    conv_id: conv.id.clone(),
                    title: conv.title.clone(),
                    agent: conv.agent,
                    updated: conv.updated_at_ms,
                });
            }
        }
    }
    out.truncate(40);
    out
}

pub fn render(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let query = ws.palette_query.read(cx).value().to_string();
    let rows = items(ws, &query);
    let sel = ws.palette_sel.min(rows.len().saturating_sub(1));
    let mut list = div().id("palette-list").v_flex().max_h(px(340.)).overflow_y_scroll().py_1();
    for (i, item) in rows.iter().enumerate() {
        let active = i == sel;
        let row = match item {
            PaletteItem::Action { label, shortcut, .. } => div()
                .h_flex()
                .items_center()
                .justify_between()
                .child(label.to_string())
                .child(ui::kbd(*shortcut)),
            PaletteItem::Project { name, .. } => div().h_flex().items_center().gap_2().child(icon("folder").size_3p5()).child(name.clone()),
            PaletteItem::Session { title, agent, updated, .. } => div()
                .h_flex()
                .items_center()
                .gap_2()
                .child(ui::agent_logo(*agent, 14.))
                .child(div().flex_1().min_w_0().truncate().child(title.clone()))
                .child(div().text_size(px(theme::TEXT_TINY)).text_color(theme::text_faint()).child(relative_time(*updated))),
        };
        let item = item.clone();
        list = list.child(
            div()
                .id(("pal", i))
                .h(px(32.))
                .px_3()
                .h_flex()
                .items_center()
                .cursor_pointer()
                .when(active, |d| d.bg(theme::bg_selected()))
                .hover(|d| d.bg(theme::bg_hover()))
                .on_click(cx.listener(move |this, _, window, cx| this.run_palette(item.clone(), window, cx)))
                .child(row),
        );
    }

    div()
        .id("palette-backdrop")
        .absolute()
        .inset_0()
        .bg(theme::white(0.18))
        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_palette(cx)))
        .child(
            div()
                .id("palette")
                .absolute()
                .top(relative(0.14))
                .left_0()
                .right_0()
                .h_flex()
                .justify_center()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .w(px(540.))
                        .max_h(px(420.))
                        .v_flex()
                        .rounded(px(14.))
                        .bg(theme::bg_raised())
                        .border_1()
                        .border_color(theme::border_strong())
                        .shadow_lg()
                        .child(
                            div()
                                .h(px(44.))
                                .px_3()
                                .h_flex()
                                .items_center()
                                .border_b_1()
                                .border_color(theme::border())
                                .child(Input::new(&ws.palette_query).appearance(false).bordered(false)),
                        )
                        .child(list),
                ),
        )
}

pub fn run_action(ws: &mut Workspace, id: &str, window: &mut Window, cx: &mut Context<Workspace>) {
    match id {
        "new-claude" => {
            if let Some(pi) = ws.selected {
                ws.new_session(pi, AgentKind::Claude, window, cx);
            }
        }
        "new-codex" => {
            if let Some(pi) = ws.selected {
                ws.new_session(pi, AgentKind::Codex, window, cx);
            }
        }
        "arena" => ws.open_arena_setup(window, cx),
        "audit-diff" => {
            let pane = ws.panes[ws.focused].clone();
            ws.begin_interrogate(pane, window, cx);
        }
        "switch-model" => ws.panes[ws.focused].update(cx, |p, cx| p.toggle_model_popover(cx)),
        "toggle-changes" => ws.toggle_changes(cx),
        "run-verify" => {
            ws.verify_drawer = true;
            ws.start_verify(false, cx);
        }
        "toggle-sidebar" => ws.toggle_sidebar(cx),
        "mission-control" => ws.toggle_mission_control(cx),
        "jump-attention" => ws.jump_attention(window, cx),
        "layout-1" => ws.set_layout(Layout::one(), cx),
        "layout-2" => ws.set_layout(Layout::row([0, 1]), cx),
        "layout-4" => ws.set_layout(Layout::four(), cx),
        "theme" => {
            theme::cycle_choice();
            theme::apply(cx);
            cx.notify();
        }
        "refresh-usage" => ws.refresh_usage(cx),
        _ => {}
    }
}
