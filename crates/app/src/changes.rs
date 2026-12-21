//! Right-side Changes / Diff panel: blast radius, revert, inline comments.

use std::collections::HashSet;
use std::path::PathBuf;

use gpui_kit::component::input::Input;
use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::diff_notes::{self, DiffLineKind, DiffNote};
use crate::git::{self, BlastRadius, FileStatus, GitFile, GitSnapshot};
use crate::theme;
use crate::ui::{self, icon, TextSegment};
use crate::workspace::{DragChanges, Workspace};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangesFilter {
    Session,
    Unstaged,
    Staged,
    All,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommentTarget {
    pub path: String,
    pub line: u32,
}

pub struct ChangesState {
    pub visible: bool,
    pub width: f32,
    pub overlay: bool,
    pub filter: ChangesFilter,
    pub selected: Option<String>,
    pub expanded: HashSet<String>,
    pub expand_all: bool,
    pub snapshot: GitSnapshot,
    pub diff: String,
    pub session_paths: HashSet<String>,
    pub notes: Vec<DiffNote>,
    pub comment_target: Option<CommentTarget>,
}

impl Default for ChangesState {
    fn default() -> Self {
        Self {
            visible: false,
            width: theme::CHANGES_DEFAULT_W,
            overlay: false,
            filter: ChangesFilter::Session,
            selected: None,
            expanded: HashSet::new(),
            expand_all: false,
            snapshot: GitSnapshot::default(),
            diff: String::new(),
            session_paths: HashSet::new(),
            notes: Vec::new(),
            comment_target: None,
        }
    }
}

impl ChangesState {
    pub fn visible_files(&self) -> Vec<GitFile> {
        self.snapshot
            .files
            .iter()
            .filter(|f| match self.filter {
                ChangesFilter::All => true,
                ChangesFilter::Staged => f.staged,
                ChangesFilter::Unstaged => !f.staged,
                ChangesFilter::Session => {
                    self.session_paths.is_empty()
                        || self.session_paths.iter().any(|p| f.path.ends_with(p) || p.ends_with(&f.path))
                }
            })
            .cloned()
            .collect()
    }

    pub fn blast(&self) -> BlastRadius {
        git::blast_radius(&self.snapshot)
    }
}

pub fn load_diff(cwd: PathBuf, path: String, staged: bool) -> String {
    git::diff(&cwd, &path, staged)
}

fn status_color(s: FileStatus) -> Hsla {
    match s {
        FileStatus::Modified => theme::amber(),
        FileStatus::Added | FileStatus::Untracked => theme::green(),
        FileStatus::Deleted => theme::red(),
        FileStatus::Renamed => theme::blue(),
    }
}

pub fn render(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let st = &ws.changes;
    let files = st.visible_files();
    let count = files.len();
    let overlay = st.overlay;
    let width = st.width;
    let split = width >= 560.0;
    let blast = st.blast();
    let selected_path = st.selected.clone().unwrap_or_default();

    let filters = [
        (ChangesFilter::Session, "Session", "flt-session"),
        (ChangesFilter::Unstaged, "Unstaged", "flt-unstaged"),
        (ChangesFilter::Staged, "Staged", "flt-staged"),
        (ChangesFilter::All, "All", "flt-all"),
    ];
    let segs = filters
        .iter()
        .map(|(f, label, id)| TextSegment { id, label, active: st.filter == *f })
        .collect();
    let this = cx.entity().downgrade();
    let filter_bar = ui::segmented_text(segs, move |ix, _, cx| {
        this.update(cx, |ws, cx| {
            ws.changes.filter = filters[ix].0;
            cx.notify();
        })
        .ok();
    });

    let mut list = div().id("changes-list").v_flex().flex_1().min_h_0().overflow_y_scroll();
    if files.is_empty() {
        list = list.child(
            div()
                .p_3()
                .text_size(px(theme::TEXT_SMALL))
                .text_color(theme::text_faint())
                .child("No changes"),
        );
    }
    for (i, file) in files.iter().enumerate() {
        let path = file.path.clone();
        let staged = file.staged;
        let open = st.expand_all || st.expanded.contains(&file.path) || st.selected.as_deref() == Some(&file.path);
        let name = file.path.rsplit('/').next().unwrap_or(&file.path).to_string();
        let parent = file.path.rsplit_once('/').map(|(p, _)| p.to_string()).unwrap_or_default();
        let selected = st.selected.as_deref() == Some(file.path.as_str());
        list = list.child(
            div()
                .id(("chg-file", i))
                .v_flex()
                .child(
                    div()
                        .id(("chg-row", i))
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .h(px(32.))
                        .px_2()
                        .cursor_pointer()
                        .when(selected, |d| d.bg(theme::bg_selected()))
                        .hover(|d| d.bg(theme::bg_hover()))
                        .on_click(cx.listener({
                            let path = path.clone();
                            move |this, _, _, cx| this.select_change(path.clone(), staged, cx)
                        }))
                        .child(icon(if open { "chevron-down" } else { "chevron-right" }).size_3().text_color(theme::text_faint()))
                        .child(ui::badge(file.status.badge(), status_color(file.status)))
                        .child(div().min_w_0().truncate().text_size(px(12.5)).child(name))
                        .child(div().flex_1().min_w_0().truncate().text_size(px(11.5)).text_color(theme::text_faint()).child(parent))
                        .child(
                            div()
                                .font_family(theme::MONO)
                                .text_size(px(11.5))
                                .child(format!("+{} −{}", file.adds, file.dels)),
                        )
                        .child(
                            div()
                                .id(("chg-revert", i))
                                .px_1()
                                .text_size(px(theme::TEXT_TINY))
                                .text_color(theme::text_faint())
                                .cursor_pointer()
                                .hover(|d| d.text_color(theme::red()))
                                .on_click(cx.listener({
                                    let path = path.clone();
                                    move |this, _, _, cx| this.revert_change(path.clone(), cx)
                                }))
                                .child("Revert"),
                        ),
                )
                .when(open && !split, |d| d.child(diff_view(ws, &selected_path, &st.diff, i, cx))),
        );
    }

    let body = if split {
        div()
            .flex_1()
            .min_h_0()
            .v_flex()
            .child(div().max_h(relative(0.35)).child(list))
            .child(div().flex_1().min_h_0().child(diff_view(ws, &selected_path, &st.diff, 0, cx)))
    } else {
        div().flex_1().min_h_0().child(list)
    };

    let note_count = st.notes.len();
    let panel = div()
        .id("changes-panel")
        .v_flex()
        .h_full()
        .w(px(width))
        .flex_none()
        .bg(if overlay { theme::bg_raised() } else { theme::bg_pane() })
        .border_l_1()
        .border_color(theme::border())
        .when(overlay, |d| d.shadow_lg())
        .child(
            div()
                .h_flex()
                .items_center()
                .gap_2()
                .h(px(theme::TOPBAR_H))
                .px_3()
                .flex_none()
                .child(div().font_weight(FontWeight::MEDIUM).child("Changes"))
                .child(
                    div()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_faint())
                        .child(format!("{count} files")),
                )
                .child(div().flex_1())
                .child(
                    ui::icon_button("chg-audit", "git-compare", "Audit diff in fresh session")
                        .on_click(cx.listener(|this, _, window, cx| {
                            let pane = this.panes[this.focused].clone();
                            this.begin_interrogate(pane, window, cx);
                        })),
                )
                .child(
                    ui::icon_button("chg-refresh", "refresh-cw", "Refresh changes")
                        .on_click(cx.listener(|this, _, _, cx| this.reload_changes(cx))),
                )
                .child(
                    ui::icon_button("chg-expand", "chevrons-down-up", "Expand or collapse all")
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_expand_all(cx))),
                )
                .child(
                    ui::icon_button("chg-close", "x", "Close  ⌘⇧D")
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_changes(cx))),
                ),
        )
        .child(blast_header(&blast))
        .child(div().h(px(34.)).px_2p5().flex_none().border_b_1().border_color(theme::border()).child(filter_bar))
        .child(body)
        .when(st.comment_target.is_some(), |d| d.child(comment_editor(ws, cx)))
        .child(
            div()
                .h_flex()
                .items_center()
                .gap_2()
                .h(px(34.))
                .px_3()
                .flex_none()
                .border_t_1()
                .border_color(theme::border())
                .child(
                    ui::icon_button("chg-audit-footer", "scan-search", "Audit diff in fresh session")
                        .on_click(cx.listener(|this, _, window, cx| {
                            let pane = this.panes[this.focused].clone();
                            this.begin_interrogate(pane, window, cx);
                        })),
                )
                .child(
                    div()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_muted())
                        .child("Audit diff in fresh session"),
                ),
        )
        .when(note_count > 0, |d| {
            d.child(
                div()
                    .id("send-diff-comments")
                    .h(px(36.))
                    .px_3()
                    .flex_none()
                    .border_t_1()
                    .border_color(theme::border())
                    .h_flex()
                    .items_center()
                    .cursor_pointer()
                    .text_size(px(theme::TEXT_SMALL))
                    .text_color(theme::text())
                    .hover(|d| d.bg(theme::bg_hover()))
                    .on_click(cx.listener(|this, _, window, cx| this.send_diff_comments(window, cx)))
                    .child(diff_notes::send_label(note_count)),
            )
        });

    div()
        .h_flex()
        .h_full()
        .flex_none()
        .when(overlay, |d| d.absolute().right_0().top_0().bottom_0().shadow_lg())
        .child(
            div()
                .id("changes-resize")
                .w(px(6.))
                .h_full()
                .cursor_col_resize()
                .on_drag(DragChanges, |_, _, _, cx| cx.new(|_| crate::workspace::DragGhost)),
        )
        .child(panel)
}

fn blast_header(blast: &BlastRadius) -> impl IntoElement {
    div()
        .v_flex()
        .gap_1()
        .px_3()
        .py_2()
        .flex_none()
        .border_b_1()
        .border_color(theme::border())
        .child(
            div()
                .h_flex()
                .items_center()
                .gap_2()
                .child(div().text_size(px(theme::TEXT_SMALL)).font_weight(FontWeight::MEDIUM).child("Blast radius"))
                .child(
                    div()
                        .text_size(px(theme::TEXT_TINY))
                        .text_color(theme::text_faint())
                        .child(format!("{} modified · {} added · {} deleted", blast.modified, blast.added, blast.deleted)),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .font_family(theme::MONO)
                        .text_size(px(theme::TEXT_TINY))
                        .child(format!("+{} / −{}", blast.insertions, blast.deletions)),
                ),
        )
        .when(blast.missing_tests(), |d| {
            d.child(ui::badge("Source changed · 0 test files touched", theme::amber()))
        })
}

fn comment_editor(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let target = ws.changes.comment_target.clone();
    let label = target
        .as_ref()
        .map(|t| format!("{}:{}", t.path, t.line))
        .unwrap_or_default();
    div()
        .v_flex()
        .gap_1()
        .px_3()
        .py_2()
        .flex_none()
        .border_t_1()
        .border_color(theme::border())
        .child(div().font_family(theme::MONO).text_size(px(theme::TEXT_TINY)).text_color(theme::text_faint()).child(label))
        .child(Input::new(&ws.comment_input).appearance(true))
        .child(
            div()
                .h_flex()
                .gap_2()
                .child(
                    div()
                        .id("queue-diff-comment")
                        .px_2()
                        .py_1()
                        .rounded(px(theme::RADIUS_SM))
                        .bg(theme::bg_selected())
                        .cursor_pointer()
                        .text_size(px(theme::TEXT_SMALL))
                        .on_click(cx.listener(|this, _, window, cx| this.queue_diff_comment(window, cx)))
                        .child("Add comment"),
                )
                .child(
                    div()
                        .id("cancel-diff-comment")
                        .px_2()
                        .py_1()
                        .cursor_pointer()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_muted())
                        .on_click(cx.listener(|this, _, window, cx| this.cancel_diff_comment(window, cx)))
                        .child("Cancel"),
                ),
        )
}

fn diff_view(
    ws: &Workspace,
    path: &str,
    diff: &str,
    salt: usize,
    cx: &mut Context<Workspace>,
) -> impl IntoElement {
    let mut col = div()
        .id(("diff-body", salt))
        .v_flex()
        .px_2()
        .py_1()
        .max_h(px(420.))
        .overflow_y_scroll()
        .font_family(theme::MONO)
        .text_size(px(12.))
        .line_height(relative(1.45));
    let parsed = diff_notes::parse_unified(diff);
    let truncated = parsed.len() > 400;
    let path = path.to_string();
    for (i, line) in parsed.iter().take(400).enumerate() {
        let (bg, color) = match line.kind {
            DiffLineKind::Add => (theme::diff_add_bg(), theme::green()),
            DiffLineKind::Del => (theme::diff_del_bg(), theme::red()),
            DiffLineKind::Hunk => (theme::bg_field(), theme::text_faint()),
            _ => (theme::bg_pane(), theme::text_muted()),
        };
        let comment_line = line.comment_line();
        let clickable = comment_line.is_some() && !path.is_empty();
        let path_click = path.clone();
        col = col.child(
            div()
                .id(("diff-line", salt * 1000 + i))
                .bg(bg)
                .text_color(color)
                .px_1()
                .when(clickable, |d| d.cursor_pointer().hover(|d| d.bg(theme::bg_hover())))
                .when(clickable, |d| {
                    d.on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(line) = comment_line {
                            this.begin_diff_comment(path_click.clone(), line, window, cx);
                        }
                    }))
                })
                .child(line.text.clone()),
        );
    }
    if truncated {
        col = col.child(
            div()
                .px_1()
                .text_color(theme::text_faint())
                .child("Show full diff — truncated at 400 lines"),
        );
    }
    if diff.is_empty() {
        col = col.child(div().text_color(theme::text_faint()).child("Select a file"));
    }
    let _ = ws;
    col
}
