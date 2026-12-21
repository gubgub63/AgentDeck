//! Main area: minimal top bar (title chip, layout switcher) + grid of chat panes.

use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme;
use crate::ui;
use crate::workspace::Workspace;

/// Maximum chat panes on screen.
pub const MAX_PANES: usize = 4;

/// Direction of a split: `Row` puts panes side by side, `Column` stacks them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Row,
    Column,
}

/// Split tree of the visible panes; a leaf is a pane index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Layout {
    Leaf(usize),
    Split(Dir, Vec<Layout>),
}

impl Layout {
    pub fn one() -> Self {
        Layout::Leaf(0)
    }

    /// Panes `ixs` side by side.
    pub fn row(ixs: impl IntoIterator<Item = usize>) -> Self {
        Layout::Split(Dir::Row, ixs.into_iter().map(Layout::Leaf).collect()).normalized()
    }

    /// 2×2 grid.
    pub fn four() -> Self {
        Layout::Split(Dir::Column, vec![Layout::row([0, 1]), Layout::row([2, 3])])
    }

    /// Visible pane indices, in reading order.
    pub fn leaves(&self) -> Vec<usize> {
        match self {
            Layout::Leaf(ix) => vec![*ix],
            Layout::Split(_, kids) => kids.iter().flat_map(Layout::leaves).collect(),
        }
    }

    pub fn count(&self) -> usize {
        self.leaves().len()
    }

    pub fn contains(&self, ix: usize) -> bool {
        self.leaves().contains(&ix)
    }

    /// Put pane `new` next to pane `target` (after it), in direction `dir`.
    pub fn split(&mut self, target: usize, new: usize, dir: Dir) -> bool {
        let done = self.split_in(target, new, dir);
        *self = std::mem::replace(self, Layout::Leaf(0)).normalized();
        done
    }

    fn split_in(&mut self, target: usize, new: usize, dir: Dir) -> bool {
        match self {
            Layout::Leaf(ix) if *ix == target => {
                *self = Layout::Split(dir, vec![Layout::Leaf(target), Layout::Leaf(new)]);
                true
            }
            Layout::Leaf(_) => false,
            Layout::Split(d, kids) => {
                // Same direction: add a sibling instead of nesting.
                if *d == dir
                    && let Some(pos) = kids.iter().position(|k| *k == Layout::Leaf(target))
                {
                    kids.insert(pos + 1, Layout::Leaf(new));
                    return true;
                }
                kids.iter_mut().any(|k| k.split_in(target, new, dir))
            }
        }
    }

    /// Take pane `ix` out of the tree. Never removes the last pane.
    pub fn remove(&mut self, ix: usize) -> bool {
        if self.count() <= 1 || !self.contains(ix) {
            return false;
        }
        fn go(node: &mut Layout, ix: usize) {
            if let Layout::Split(_, kids) = node {
                kids.retain(|k| *k != Layout::Leaf(ix));
                for k in kids.iter_mut() {
                    go(k, ix);
                }
            }
        }
        go(self, ix);
        *self = std::mem::replace(self, Layout::Leaf(0)).normalized();
        true
    }

    /// Drop empty splits, unwrap single-child splits, merge same-direction nesting.
    fn normalized(self) -> Self {
        match self {
            Layout::Leaf(_) => self,
            Layout::Split(dir, kids) => {
                let mut out = Vec::new();
                for k in kids.into_iter().map(Layout::normalized) {
                    match k {
                        Layout::Split(d, inner) if d == dir => out.extend(inner),
                        Layout::Split(_, ref inner) if inner.is_empty() => {}
                        k => out.push(k),
                    }
                }
                if out.len() == 1 { out.pop().unwrap() } else { Layout::Split(dir, out) }
            }
        }
    }
}

/// Width reserved for the macOS traffic lights when they are not inside the sidebar.
const TRAFFIC_LIGHTS_W: f32 = 78.0;

fn top_bar(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    // Split buttons: each click adds a conversation next to (or below) the focused one.
    let can_split = ws.layout.count() < MAX_PANES;
    let split = |id: &'static str, icon: &'static str, tip: &'static str, dir: Dir, cx: &mut Context<Workspace>| {
        ui::icon_button(id, icon, tip)
            .when(!can_split, |b| b.opacity(0.4))
            .on_click(cx.listener(move |this, _, window, cx| this.add_split(dir, window, cx)))
    };
    let switcher = div()
        .h_flex()
        .gap_0p5()
        .child(split("split-right", "columns-2", "Split côte à côte", Dir::Row, cx))
        .child(split("split-down", "rows-2", "Split haut / bas", Dir::Column, cx));
    // With one pane its title chip lives in the bar; with several, each pane has its own.
    let single = ws.layout.count() == 1;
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
        .child(
            ui::icon_button("open-master", "audio-lines", "Master  ⌘⇧M")
                .on_click(cx.listener(|this, _, window, cx| this.toggle_master(window, cx))),
        )
        .child(
            ui::icon_button("open-arena", "columns-2", "Arena")
                .on_click(cx.listener(|this, _, window, cx| this.open_arena_setup(window, cx))),
        )
        .when(
            ws.panes.get(ws.focused).is_some_and(|p| p.read(cx).can_interrogate()),
            |d| {
                d.child(
                    ui::icon_button("audit-diff", "scan-search", "Audit diff in fresh session")
                        .on_click(cx.listener(|this, _, window, cx| {
                            let pane = this.panes[this.focused].clone();
                            this.begin_interrogate(pane, window, cx);
                        })),
                )
            },
        )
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
    let grid = render_node(ws, &ws.layout, false, false);

    let sessions = ws.session_snapshots(cx);
    let running = ws.running_entries(cx);
    div()
        .flex_1()
        .min_w_0()
        .v_flex()
        .h_full()
        .bg(theme::bg_chat())
        .child(top_bar(ws, cx))
        .children(running_strip(&running, cx))
        .children(crate::pstack::arena::status_bar(ws, cx))
        .child(if ws.mission_control {
            crate::mission::render(ws, &sessions, &running, cx).into_any_element()
        } else {
            div()
                .flex_1()
                .min_h_0()
                .relative()
                .flex()
                .child(grid)
                .children(crate::pstack::arena::compare_overlay(ws, cx))
                .into_any_element()
        })
}

/// Compact live strip of working sessions and Claude subagents.
fn running_strip(running: &[crate::running::RunningEntry], cx: &mut Context<Workspace>) -> Option<impl IntoElement> {
    if running.is_empty() {
        return None;
    }
    let now = crate::usage::now_ms();
    let mut row = div()
        .id("running-agents-strip")
        .h_flex()
        .items_center()
        .gap_2()
        .px_3()
        .py_1p5()
        .flex_none()
        .border_b_1()
        .border_color(theme::border())
        .child(
            div()
                .flex_none()
                .text_size(px(theme::TEXT_TINY))
                .text_color(theme::text_muted())
                .child(format!("Running agents · {}", running.len())),
        );
    for (ix, entry) in running.iter().take(8).enumerate() {
        let pane = entry.pane;
        let elapsed = crate::running::elapsed_label(entry.started_at_ms, now);
        let label = if entry.is_session {
            entry.label.clone()
        } else if entry.subagent_type.is_empty() {
            entry.label.clone()
        } else {
            format!("{} · {}", entry.subagent_type, entry.label)
        };
        row = row.child(
            div()
                .id(("running-pill", ix))
                .h_flex()
                .items_center()
                .gap_1()
                .h(px(22.))
                .px_2()
                .rounded(px(theme::RADIUS_CONTROL))
                .bg(theme::bg_hover())
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, window, cx| this.jump_to_pane(pane, window, cx)))
                .child(ui::dot(theme::blue(), 6.))
                .child(
                    div()
                        .max_w(px(180.))
                        .truncate()
                        .text_size(px(theme::TEXT_TINY))
                        .text_color(theme::text())
                        .child(label),
                )
                .when(!elapsed.is_empty(), |d| {
                    d.child(
                        div()
                            .text_size(px(theme::TEXT_TINY))
                            .text_color(theme::text_faint())
                            .child(elapsed),
                    )
                }),
        );
    }
    Some(row)
}

/// One node of the split tree. `left` / `top`: draw the hairline before it.
fn render_node(ws: &Workspace, node: &Layout, left: bool, top: bool) -> Div {
    let base = div()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .size_full()
        .flex()
        .when(left, |d| d.border_l_1().border_color(theme::border()))
        .when(top, |d| d.border_t_1().border_color(theme::border()));
    match node {
        Layout::Leaf(ix) => base.child(ws.panes[*ix].clone()),
        Layout::Split(dir, kids) => {
            let base = if *dir == Dir::Row { base.flex_row() } else { base.flex_col() };
            base.children(kids.iter().enumerate().map(|(i, k)| {
                render_node(ws, k, i > 0 && *dir == Dir::Row, i > 0 && *dir == Dir::Column)
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Dir, Layout};

    #[test]
    fn same_split_twice_gives_three_panes_in_a_row() {
        let mut l = Layout::one();
        assert!(l.split(0, 1, Dir::Row));
        assert!(l.split(1, 2, Dir::Row));
        assert_eq!(l, Layout::row([0, 1, 2]));
    }

    #[test]
    fn mixed_splits_nest_and_remove_collapses() {
        let mut l = Layout::one();
        l.split(0, 1, Dir::Row);
        l.split(1, 2, Dir::Column);
        assert_eq!(l.leaves(), vec![0, 1, 2]);
        assert!(matches!(&l, Layout::Split(Dir::Row, kids) if matches!(&kids[1], Layout::Split(Dir::Column, _))));
        assert!(l.remove(2));
        assert_eq!(l, Layout::row([0, 1]));
        assert!(l.remove(0));
        assert_eq!(l, Layout::Leaf(1));
        assert!(!l.remove(1));
        assert_eq!(Layout::four().leaves(), vec![0, 1, 2, 3]);
    }
}
