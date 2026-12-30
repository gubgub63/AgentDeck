//! Command palette (`⌘K`): sessions, actions, projects.

use crate::i18n::t;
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
        ("new-claude", t("Nouvelle conversation Claude", "New Claude chat"), t("⌘N", "⌘N")),
        ("new-codex", t("Nouvelle conversation Codex", "New Codex chat"), t("⌘⇧N", "⌘⇧N")),
        ("arena", t("Arena : comparer plusieurs agents", "Arena: compare several agents"), ""),
        ("audit-diff", t("Auditer le diff dans une nouvelle session", "Audit the diff in a new session"), ""),
        ("switch-model", t("Changer de modèle", "Switch model"), t("⌘/", "⌘/")),
        ("toggle-changes", t("Afficher ou masquer les modifications", "Show or hide changes"), t("⌘⇧D", "⌘⇧D")),
        ("browser", t("Afficher ou masquer le navigateur", "Show or hide browser"), t("⌘⇧B", "⌘⇧B")),
        ("terminal", t("Afficher ou masquer le terminal", "Show or hide terminal"), t("⌘⇧T", "⌘⇧T")),
        ("files", t("Afficher ou masquer les fichiers", "Show or hide files"), t("⌘⇧E", "⌘⇧E")),
        ("ship", t("Publier : commit, push, pull request", "Publish: commit, push, pull request"), t("⌘⇧P", "⌘⇧P")),
        ("run-verify", t("Lancer la vérification", "Run verification"), ""),
        ("toggle-sidebar", t("Afficher ou masquer la barre latérale", "Show or hide sidebar"), t("⌘B", "⌘B")),
        ("mission-control", "Mission Control", t("⌘⇧J", "⌘⇧J")),
        ("jump-attention", t("Prochaine session à traiter", "Next session to handle"), t("⌘J", "⌘J")),
        ("layout-1", t("Un seul volet", "Single pane"), ""),
        ("layout-2", t("Deux volets", "Two panes"), ""),
        ("layout-4", t("Quatre volets", "Four panes"), ""),
        ("theme", t("Changer de mode : sombre, clair, système", "Change mode: dark, light, system"), ""),
        ("refresh-usage", t("Actualiser les quotas", "Refresh limits"), ""),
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
    let mut list = div().id("palette-list").v_flex().gap_px().max_h(px(360.)).overflow_y_scroll().p_1p5();
    if rows.is_empty() {
        list = list.child(div().px_3().py_4().text_color(theme::text_muted()).child(t("Aucun résultat", "No results")));
    }
    for (i, item) in rows.iter().enumerate() {
        let active = i == sel;
        let row = match item {
            PaletteItem::Action { label, shortcut, .. } => div()
                .h_flex()
                .items_center()
                .justify_between()
                .child(label.to_string())
                .when(!shortcut.is_empty(), |d| d.child(ui::kbd(*shortcut))),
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
                .flex_none()
                .px_2p5()
                .rounded(px(theme::RADIUS_CONTROL))
                .h_flex()
                .items_center()
                .cursor_pointer()
                .when(active, |d| d.bg(theme::bg_selected()))
                .hover(|d| d.bg(theme::bg_hover()))
                .on_click(cx.listener(move |this, _, window, cx| this.run_palette(item.clone(), window, cx)))
                .child(row.w_full()),
        );
    }

    ui::backdrop("palette-backdrop")
        .items_start()
        .pt(relative(0.12))
        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_palette(cx)))
        .child(
            ui::dialog_card("palette", 560.)
                .child(
                    div()
                        .h(px(46.))
                        .pl_4()
                        .pr_2()
                        .flex_none()
                        .h_flex()
                        .items_center()
                        .gap_1()
                        .border_b_1()
                        .border_color(theme::border())
                        .child(icon("search").size_4().text_color(theme::text_faint()))
                        .child(div().flex_1().min_w_0().child(Input::new(&ws.palette_query).appearance(false).bordered(false))),
                )
                .child(list),
        )
}

pub fn run_action(ws: &mut Workspace, id: &str, window: &mut Window, cx: &mut Context<Workspace>) {
    match id {
        "new-claude" => {
            if let Some(pi) = ws.selected {
                ws.new_draft(pi, Some(AgentKind::Claude), window, cx);
            }
        }
        "new-codex" => {
            if let Some(pi) = ws.selected {
                ws.new_draft(pi, Some(AgentKind::Codex), window, cx);
            }
        }
        "arena" => ws.open_arena_setup(window, cx),
        "audit-diff" => {
            let pane = ws.panes[ws.focused].clone();
            ws.begin_interrogate(pane, window, cx);
        }
        "switch-model" => ws.panes[ws.focused].update(cx, |p, cx| p.toggle_model_popover(window, cx)),
        "toggle-changes" => ws.toggle_changes(cx),
        "browser" => ws.toggle_side(crate::side::Tab::Browser, window, cx),
        "terminal" => ws.toggle_side(crate::side::Tab::Terminal, window, cx),
        "files" => ws.toggle_side(crate::side::Tab::Files, window, cx),
        "ship" => ws.toggle_ship(window, cx),
        "run-verify" => {
            ws.ship.open = false;
            ws.verify_drawer = true;
            ws.start_verify(false, cx);
        }
        "toggle-sidebar" => ws.toggle_sidebar(cx),
        "mission-control" => ws.toggle_mission_control(cx),
        "jump-attention" => ws.jump_attention(window, cx),
        "layout-1" => ws.set_layout(Layout::starting_with(ws.focused, 1), cx),
        "layout-2" => ws.set_layout(Layout::starting_with(ws.focused, 2), cx),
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
