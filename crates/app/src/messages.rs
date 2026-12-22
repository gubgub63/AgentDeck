//! Transcript rendering: virtualized list, cached markdown, tool steps, approval cards.

use std::collections::HashMap;

use agentdeck_core::ApprovalDecision;
use gpui_kit::component::button::*;
use gpui_kit::component::input::Textarea;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::text::{TextView, TextViewState, TextViewStyle};
use gpui_kit::component::{Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::chat_pane::ChatPane;
use crate::session::{self, ApprovalState, BashStatus, Item, Status, ToolState};
use crate::settings::{self, UserBubbleColor};
use crate::transcript::{self, Row, TranscriptSnapshot};
use crate::ui::{self, icon};
use crate::theme;

/// Bubble around a sent message. The only place the preset style is applied
/// (transcript and the settings preview). « Sans bulle » leaves `el` untouched
/// apart from the default text colour.
pub(crate) fn user_bubble(el: Div, c: UserBubbleColor, dark: bool) -> Div {
    match theme::user_bubble_style(c, dark) {
        Some(s) => el
            .px(px(14.))
            .py(px(10.))
            .rounded(px(theme::RADIUS_USER_BUBBLE))
            .bg(s.fill)
            .text_color(s.text),
        None => el.text_color(theme::text()),
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn tool_group_summary(items: &[Item]) -> String {
    let mut reads = 0;
    let mut cmds = 0;
    let mut edits = 0;
    let mut other = 0;
    for item in items {
        let Item::Tool { name, .. } = item else { continue };
        match tool_icon(name) {
            "file-text" => reads += 1,
            "terminal" => cmds += 1,
            "file-pen" => edits += 1,
            _ => other += 1,
        }
    }
    let mut parts = Vec::new();
    if reads > 0 {
        parts.push(plural(reads, "fichier lu", "fichiers lus"));
    }
    if cmds > 0 {
        parts.push(plural(cmds, "commande", "commandes"));
    }
    if edits > 0 {
        parts.push(plural(edits, "fichier modifié", "fichiers modifiés"));
    }
    if other > 0 {
        parts.push(plural(other, "autre", "autres"));
    }
    format!("{} étapes · {}", items.len(), parts.join(", "))
}

fn markdown_style() -> TextViewStyle {
    TextViewStyle::default()
        .paragraph_gap(rems(0.8))
        .heading_font_size(|level, base| match level {
            1 => px(20.),
            2 => px(17.),
            3 => px(15.),
            _ => base,
        })
        .code_block(
            StyleRefinement::default()
                .bg(theme::bg_field())
                .border_1()
                .border_color(theme::border_faint())
                .rounded(px(10.))
                .px(px(14.))
                .pt(px(12.))
                .pb(px(12.))
                .font_family(theme::MONO)
                .line_height(relative(1.55))
                .text_size(px(12.5)),
        )
}

/// Corner of a fenced code block: language tag and a copy button.
fn code_block_corner(lang: Option<SharedString>, code: SharedString) -> Div {
    let id = crate::avatar::fnv1a64(code.as_bytes()) as usize;
    div()
        .h_flex()
        .items_center()
        .gap_1()
        .when_some(lang.filter(|l| !l.is_empty()), |d, lang| {
            d.child(
                div()
                    .flex_none()
                    .px_1()
                    .font_family(theme::MONO)
                    .text_size(px(theme::TEXT_TINY))
                    .text_color(theme::text_faint())
                    .child(lang),
            )
        })
        .child(
            ui::icon_button(("code-copy", id), "copy", "Copier le code")
                .size(px(22.))
                .text_color(theme::text_faint())
                .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(code.to_string()))),
        )
}

fn inline_code_style() -> StyleRefinement {
    StyleRefinement::default()
        .bg(theme::white(0.09))
        .rounded(px(5.))
        .px(px(5.))
        .font_family(theme::MONO)
        .text_size(px(13.))
}

fn tool_verb(icon: &str, running: bool) -> Option<&'static str> {
    Some(match (icon, running) {
        ("terminal", false) => "Exécuté",
        ("terminal", true) => "Exécute",
        ("file-pen", false) => "Modifié",
        ("file-pen", true) => "Modifie",
        ("file-text", false) => "Lu",
        ("file-text", true) => "Lit",
        ("search", false) => "Recherché",
        ("search", true) => "Recherche",
        ("globe", false) => "Consulté",
        ("globe", true) => "Consulte",
        _ => return None,
    })
}

fn tool_target(icon: &str, summary: &str) -> String {
    if matches!(icon, "file-pen" | "file-text") && !summary.contains(' ') {
        summary.rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or(summary).to_string()
    } else {
        summary.to_string()
    }
}

pub(crate) fn tool_icon(name: &str) -> &'static str {
    let n = name.to_lowercase();
    let has = |keys: &[&str]| keys.iter().any(|k| n.contains(k));
    if has(&["bash", "shell", "command", "exec", "terminal"]) {
        "terminal"
    } else if has(&["edit", "write", "patch", "apply", "notebook", "change"]) {
        "file-pen"
    } else if has(&["read", "view", "cat"]) {
        "file-text"
    } else if has(&["grep", "glob", "search", "find", "list", "ls"]) {
        "search"
    } else if has(&["web", "fetch", "http", "browse", "url"]) {
        "globe"
    } else {
        "wrench"
    }
}

/// Column holding a run of tool steps: a thin left rail, lit while a step runs.
fn tool_rail(running: bool) -> Div {
    div()
        .v_flex()
        .w_full()
        .pl_3()
        .border_l_2()
        .border_color(if running { theme::border_strong() } else { theme::border() })
}

fn delta_label(adds: u32, dels: u32) -> Div {
    div()
        .h_flex()
        .gap_2()
        .flex_none()
        .child(div().text_color(theme::diff_add()).child(format!("+{adds}")))
        .child(div().text_color(theme::diff_del()).child(format!("\u{2212}{dels}")))
}

/// Virtualized transcript. Owns the list state and the markdown cache so ChatPane
/// ticks (composer, hover) do not rebuild historical messages.
pub struct TranscriptView {
    pane: WeakEntity<ChatPane>,
    list: ListState,
    conv_gen: u64,
    rows: Vec<Row>,
    markdown: HashMap<(u64, usize), Entity<TextViewState>>,
    stream: Option<Entity<TextViewState>>,
    stream_text: String,
}

impl TranscriptView {
    pub fn new(pane: WeakEntity<ChatPane>, _cx: &mut Context<Self>) -> Self {
        let list = ListState::new(0, ListAlignment::Bottom, px(400.)).measure_all();
        list.set_follow_mode(FollowMode::Tail);
        Self {
            pane,
            list,
            conv_gen: 0,
            rows: Vec::new(),
            markdown: HashMap::new(),
            stream: None,
            stream_text: String::new(),
        }
    }

    /// Row heights depend on the user bubble preset; drop the cached sizes.
    pub fn remeasure(&mut self, cx: &mut Context<Self>) {
        self.list.remeasure();
        cx.notify();
    }

    pub fn reset_conversation(&mut self, conv_gen: u64, cx: &mut Context<Self>) {
        self.conv_gen = conv_gen;
        self.markdown.clear();
        self.stream = None;
        self.stream_text.clear();
        self.rows.clear();
        self.list.reset(0);
        self.list.set_follow_mode(FollowMode::Tail);
        cx.notify();
    }

    /// Rebuild row layout after the transcript changed. Markdown entities for
    /// unchanged `(conv_gen, ix)` keys are kept.
    ///
    /// Callers must pass the snapshot. Reading `ChatPane` through `cx` here
    /// double-leases the pane whenever sync runs from inside a `ChatPane` update
    /// (`prepend_history`, stream flush, send, approval).
    pub fn sync_from_pane(&mut self, snapshot: TranscriptSnapshot<'_>, cx: &mut Context<Self>) {
        if snapshot.conv_gen != self.conv_gen {
            self.reset_conversation(snapshot.conv_gen, cx);
        }
        let old = self.rows.len();
        transcript::apply_snapshot(&mut self.rows, &snapshot);
        let new = self.rows.len();
        if old != new {
            self.list.reset(new);
            self.list.set_follow_mode(FollowMode::Tail);
        } else if new > 0 {
            self.list.splice(new.saturating_sub(1)..new, 1);
        }
        self.push_stream(snapshot.streaming, cx);
        cx.notify();
    }

    /// Append newly streamed bytes without reparsing historical messages.
    pub fn push_stream(&mut self, full: &str, cx: &mut Context<Self>) {
        if full == self.stream_text {
            return;
        }
        if let Some(state) = &self.stream {
            if full.starts_with(&self.stream_text) {
                let delta = full[self.stream_text.len()..].to_string();
                state.update(cx, |s, cx| s.push_str(&delta, cx));
            } else {
                state.update(cx, |s, cx| s.set_text(full, cx));
            }
        } else if !full.is_empty() {
            let text = full.to_string();
            self.stream = Some(cx.new(|cx| TextViewState::markdown(&text, cx).selectable(true)));
        }
        self.stream_text = full.to_string();
        if full.is_empty() {
            self.stream = None;
        }
        cx.notify();
    }

    fn markdown_entity(&mut self, ix: usize, text: &str, cx: &mut Context<Self>) -> Entity<TextViewState> {
        let key = (self.conv_gen, ix);
        if let Some(existing) = self.markdown.get(&key) {
            return existing.clone();
        }
        let owned = text.to_string();
        let entity = cx.new(|cx| TextViewState::markdown(&owned, cx).selectable(true));
        self.markdown.insert(key, entity.clone());
        entity
    }

    pub fn follow_tail(&self) {
        self.list.set_follow_mode(FollowMode::Tail);
        self.list.scroll_to_end();
    }

    pub fn is_following(&self) -> bool {
        self.list.is_scrolled_to_end().unwrap_or(true)
    }
}

impl Render for TranscriptView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pane = self.pane.clone();
        let rows = self.rows.clone();
        let view = cx.entity().clone();
        div()
            .id("transcript")
            .flex_1()
            .min_h_0()
            .w_full()
            .child(
                list(self.list.clone(), move |ix, _window, cx| {
                    view.update(cx, |this, cx| this.render_row(ix, &rows, &pane, cx))
                })
                .flex_1()
                .size_full(),
            )
    }
}

impl TranscriptView {
    fn render_row(
        &mut self,
        ix: usize,
        rows: &[Row],
        pane: &WeakEntity<ChatPane>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(row) = rows.get(ix).cloned() else {
            return div().into_any_element();
        };
        let Some(pane_ent) = pane.upgrade() else {
            return div().into_any_element();
        };
        let (pad_top, pad_bottom) = match &row {
            Row::Tools { .. } => (4., 4.),
            Row::Item { ix } if matches!(pane_ent.read(cx).transcript.items.get(*ix), Some(Item::User(_))) => {
                (if *ix == 0 { 8. } else { 22. }, 10.)
            }
            _ => (8., 8.),
        };
        let inner = match row {
            Row::Streaming => self.render_stream(cx),
            Row::Tools { start, end } => {
                pane_ent.update(cx, |p, cx| p.render_tool_group(start, end, cx))
            }
            Row::Item { ix: item_ix } => {
                let (is_reply, text) = {
                    let p = pane_ent.read(cx);
                    let reply = transcript::is_final_reply(
                        &p.transcript.items,
                        item_ix,
                        !p.transcript.streaming.is_empty(),
                        p.transcript.status,
                    );
                    let text = match p.transcript.items.get(item_ix) {
                        Some(Item::Assistant(t)) => Some(t.clone()),
                        _ => None,
                    };
                    (reply, text)
                };
                if let Some(text) = text {
                    let state = self.markdown_entity(item_ix, &text, cx);
                    if is_reply {
                        pane_ent.update(cx, |p, cx| p.render_reply_cached(item_ix, state, cx))
                    } else {
                        markdown_block(state)
                    }
                } else {
                    pane_ent.update(cx, |p, cx| p.render_item_plain(item_ix, cx))
                }
            }
        };
        div()
            .w_full()
            .h_flex()
            .justify_center()
            .child(
                div()
                    .w_full()
                    .max_w(px(theme::CONTENT_MAX_W))
                    .px_6()
                    .pt(px(pad_top))
                    .pb(px(pad_bottom))
                    .child(inner),
            )
            .into_any_element()
    }

    fn render_stream(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if let Some(state) = &self.stream {
            markdown_view(state.clone(), true)
        } else {
            let text = self.stream_text.clone();
            if text.is_empty() {
                div().into_any_element()
            } else {
                let state = cx.new(|cx| TextViewState::markdown(&text, cx).selectable(true));
                self.stream = Some(state.clone());
                markdown_view(state, true)
            }
        }
    }
}

pub(crate) fn markdown_block(state: Entity<TextViewState>) -> AnyElement {
    markdown_view(state, false)
}

/// Assistant prose. `streaming` fades new words in (off under reduced motion).
fn markdown_view(state: Entity<TextViewState>, streaming: bool) -> AnyElement {
    div()
        .w_full()
        .text_size(px(theme::TEXT_CHAT))
        .line_height(relative(theme::LINE_CHAT))
        .text_color(theme::text())
        .child(
            TextView::new(&state)
                .style(markdown_style())
                .inline_code_style(inline_code_style())
                .code_block_actions(|block, _, _| code_block_corner(block.lang(), block.code()))
                .stream_fade(streaming)
                .selectable(true),
        )
        .into_any_element()
}

impl ChatPane {
    pub(crate) fn render_messages(&self, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id(("messages", self.index))
            .flex_1()
            .min_h_0()
            .v_flex()
            .child(self.transcript_view.clone())
            .child(div().w_full().h_flex().justify_center().child(self.working.clone()))
    }

    pub(crate) fn render_tool_group(&self, start: usize, end: usize, cx: &mut Context<Self>) -> AnyElement {
        let count = end.saturating_sub(start);
        let tools: Vec<&Item> = self.transcript.items[start..end].iter().collect();
        let running = tools.iter().any(|i| matches!(i, Item::Tool { state: ToolState::Running, .. }));
        let failed = tools.iter().any(|i| matches!(i, Item::Tool { state: ToolState::Failed, .. }));
        let expanded = self.expanded_groups.contains(&start);
        if count >= 3 && !expanded && !running && !failed {
            let summary = tool_group_summary(&self.transcript.items[start..end]);
            return tool_rail(running).child(div()
                .id(("tool-group", self.index * 100_000 + start))
                .h_flex()
                .items_center()
                .gap_2()
                .h(px(28.))
                .px_2()
                .rounded(px(theme::RADIUS_CONTROL))
                .cursor_pointer()
                .hover(|d| d.bg(theme::bg_hover()))
                .text_size(px(theme::TEXT_UI))
                .text_color(theme::text_muted())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.expanded_groups.insert(start);
                    this.sync_transcript_view(cx);
                    cx.notify();
                }))
                .child(icon("chevron-right").size_3())
                .child(summary))
                .into_any_element();
        }
        let show_from = if count >= 3 && running && !expanded { end.saturating_sub(3).max(start) } else { start };
        let mut group = tool_rail(running).gap_0p5();
        if show_from > start {
            group = group.child(
                div()
                    .text_size(px(theme::TEXT_TINY))
                    .text_color(theme::text_faint())
                    .child(format!("+{} earlier", show_from - start)),
            );
        }
        for k in show_from..end {
            if let Some(tool) = self.transcript.items.get(k) {
                group = group.child(self.render_tool(k, tool, cx));
            }
        }
        group.into_any_element()
    }

    pub(crate) fn render_reply_cached(
        &self,
        ix: usize,
        state: Entity<TextViewState>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let items = &self.transcript.items;
        let Item::Assistant(text) = &items[ix] else { return div().into_any_element() };
        let is_last = ix + 1 == items.len();

        let turn_start = items[..ix].iter().rposition(|i| matches!(i, Item::User(_))).map_or(0, |p| p + 1);
        // Images the model pointed at: paths in its reply and image files it read this turn.
        let cwd = self.session_cwd();
        let mut image_paths = crate::images::paths_in(text, cwd.as_deref());
        for item in &items[turn_start..ix] {
            if let Item::Tool { name, summary, .. } = item
                && name == "Read"
            {
                for p in crate::images::paths_in(summary, cwd.as_deref()) {
                    if !image_paths.contains(&p) {
                        image_paths.push(p);
                    }
                }
            }
        }
        let thumbs = crate::images::thumbnails(self.index * 100_000 + ix, &image_paths);
        let mut files: Vec<(String, Option<(u32, u32)>)> = Vec::new();
        for item in &items[turn_start..ix] {
            let Item::Tool { name, summary, delta, .. } = item else { continue };
            if tool_icon(name) != "file-pen" || summary.contains(' ') || summary.is_empty() {
                continue;
            }
            match files.iter_mut().find(|(p, _)| p == summary) {
                Some((_, d)) => {
                    *d = match (*d, delta) {
                        (Some(a), Some(b)) => Some((a.0 + b.0, a.1 + b.1)),
                        (a, b) => a.or(*b),
                    }
                }
                None => files.push((summary.clone(), *delta)),
            }
        }

        let copy_text = text.clone();
        let actions = div()
            .h_flex()
            .items_center()
            .gap_1()
            .child(
                ui::icon_button(("copy", self.index * 100_000 + ix), "copy", "Copier")
                    .size(px(26.))
                    .text_color(theme::text_faint())
                    .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()))),
            )
            .when_some(self.last_activity_ms.filter(|_| is_last), |d, ms| {
                d.child(
                    div()
                        .ml_1()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_faint())
                        .child(crate::data::ago(ms)),
                )
            });

        let card = (!files.is_empty()).then(|| {
            let (adds, dels) = files.iter().filter_map(|f| f.1).fold((0, 0), |a, d| (a.0 + d.0, a.1 + d.1));
            let has_delta = files.iter().any(|f| f.1.is_some());
            let mut card = div()
                .v_flex()
                .w_full()
                .gap_2()
                .px_4()
                .py_3()
                .rounded(px(theme::RADIUS_CARD))
                .bg(theme::bg_field())
                .border_1()
                .border_color(theme::border_faint())
                .text_size(px(theme::TEXT_UI))
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .text_color(theme::text_muted())
                        .child(if files.len() == 1 { "1 fichier modifié".to_string() } else { format!("{} fichiers modifiés", files.len()) })
                        .when(has_delta, |d| d.child(delta_label(adds, dels))),
                );
            for (path, delta) in &files {
                let name = path.rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or(path).to_string();
                let path_open = path.clone();
                card = card.child(
                    div()
                        .id(("changed-file", self.index * 100_000 + ix + name.len()))
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_changed_file(path_open.clone(), cx);
                        }))
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_2()
                                .min_w_0()
                                .text_color(theme::text())
                                .child(icon("file-pen").size_3p5().flex_none().text_color(theme::text_faint()))
                                .child(div().min_w_0().truncate().child(name)),
                        )
                        .when_some(*delta, |d, (a, r)| d.child(delta_label(a, r))),
                );
            }
            card
        });

        div()
            .v_flex()
            .gap_1p5()
            .child(markdown_block(state))
            .children(thumbs)
            .child(actions)
            .children(card.map(|c| div().pt_2().child(c)))
            .into_any_element()
    }

    fn user_action_button(
        id: impl Into<ElementId>,
        name: &str,
        tooltip: &'static str,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .flex_none()
            .size(px(22.))
            .rounded(px(6.))
            .h_flex()
            .items_center()
            .justify_center()
            .text_color(theme::text_faint())
            .cursor_pointer()
            .hover(|d| d.bg(theme::bg_hover()).text_color(theme::text_muted()))
            .active(|d| d.bg(theme::bg_selected()))
            .tooltip(ui::tip(tooltip))
            .child(icon(name).size_3())
    }

    fn render_user_message(&self, ix: usize, text: &str, cx: &mut Context<Self>) -> AnyElement {
        let cwd = self.session_cwd();
        let image_paths = crate::images::paths_in(text, cwd.as_deref());
        let shown_text = crate::images::without_path_lines(text, cwd.as_deref());
        let can_rewind = self.has_checkpoint(ix);
        let editing = self.user_edit.as_ref().is_some_and(|e| e.ix == ix);
        let copied = self.copied_user == Some(ix);
        let pending = self.pending_edit.as_ref().is_some_and(|e| e.ix == ix);
        let group = format!("user-msg-{}-{ix}", self.index);
        let draft_ok = self
            .user_edit
            .as_ref()
            .filter(|e| e.ix == ix)
            .is_some_and(|e| e.can_submit())
            && !pending;

        let bubble: AnyElement = if editing {
            let send = if pending {
                div()
                    .id(("user-edit-send", self.index * 100_000 + ix))
                    .h(px(22.))
                    .px_2()
                    .rounded(px(6.))
                    .h_flex()
                    .items_center()
                    .text_size(px(theme::TEXT_TINY))
                    .text_color(theme::text_faint())
                    .child("Arrêt…")
                    .into_any_element()
            } else if draft_ok {
                div()
                    .id(("user-edit-send", self.index * 100_000 + ix))
                    .h(px(22.))
                    .px_2()
                    .rounded(px(6.))
                    .h_flex()
                    .items_center()
                    .cursor_pointer()
                    .text_size(px(theme::TEXT_TINY))
                    .text_color(theme::text())
                    .bg(theme::bg_selected())
                    .hover(|d| d.bg(theme::bg_hover()))
                    .on_click(cx.listener(|this, _, window, cx| this.submit_user_edit(window, cx)))
                    .child("Envoyer")
                    .into_any_element()
            } else {
                div()
                    .id(("user-edit-send", self.index * 100_000 + ix))
                    .h(px(22.))
                    .px_2()
                    .rounded(px(6.))
                    .h_flex()
                    .items_center()
                    .text_size(px(theme::TEXT_TINY))
                    .text_color(theme::text_faint())
                    .child("Envoyer")
                    .into_any_element()
            };
            user_bubble(div(), settings::user_bubble(), theme::is_dark())
                .w_full()
                .max_w(relative(0.80))
                .min_w(px(220.))
                .v_flex()
                .gap_2()
                .child(
                    div()
                        .w_full()
                        .min_h(px(22.))
                        .child(Textarea::new(&self.edit_input).appearance(false).bordered(false)),
                )
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_end()
                        .gap_1()
                        .child(
                            div()
                                .id(("user-edit-cancel", self.index * 100_000 + ix))
                                .h(px(22.))
                                .px_2()
                                .rounded(px(6.))
                                .h_flex()
                                .items_center()
                                .cursor_pointer()
                                .text_size(px(theme::TEXT_TINY))
                                .text_color(theme::text_muted())
                                .hover(|d| d.bg(theme::bg_hover()).text_color(theme::text()))
                                .on_click(cx.listener(|this, _, window, cx| this.cancel_user_edit(window, cx)))
                                .child("Annuler"),
                        )
                        .child(send),
                )
                .into_any_element()
        } else {
            let thumbs = crate::images::thumbnails(self.index * 100_000 + ix, &image_paths);
            let bubble = (!shown_text.trim().is_empty()).then(|| {
                user_bubble(div(), settings::user_bubble(), theme::is_dark())
                    .max_w(relative(0.80))
                    .min_w_0()
                    .text_size(px(theme::TEXT_CHAT))
                    .line_height(relative(theme::LINE_CHAT))
                    .child(gpui_kit::base::SelectableText::new(
                        ("user-text", self.index * 100_000 + ix),
                        shown_text.clone(),
                    ))
            });
            div().w_full().v_flex().items_end().gap_1().children(thumbs).children(bubble).into_any_element()
        };

        let copy_icon = if copied { "check" } else { "copy" };
        let copy_tip = if copied { "Copié" } else { "Copier" };
        let actions = (!editing).then(|| {
            div()
                .h_flex()
                .items_center()
                .justify_end()
                .gap_0p5()
                .h(px(22.))
                .opacity(if copied { 1. } else { 0. })
                .group_hover(group.clone(), |s| s.opacity(1.))
                .when(copied, |d| {
                    d.child(
                        div()
                            .text_size(px(theme::TEXT_TINY))
                            .text_color(theme::text_faint())
                            .child("Copié"),
                    )
                })
                .child(
                    Self::user_action_button(("user-copy", self.index * 100_000 + ix), copy_icon, copy_tip)
                        .on_click(cx.listener(move |this, _, _, cx| this.copy_user_message(ix, cx))),
                )
                .child(
                    Self::user_action_button(("user-edit", self.index * 100_000 + ix), "pencil", "Modifier")
                        .on_click(cx.listener(move |this, _, window, cx| this.begin_user_edit(ix, window, cx))),
                )
        });

        div()
            .id(("user-msg", self.index * 100_000 + ix))
            .group(group)
            .w_full()
            .v_flex()
            .items_end()
            .gap_1()
            .child(bubble)
            .children(actions)
            .when(can_rewind && !editing, |d| {
                d.child(
                    div()
                        .id(("rewind-turn", ix))
                        .text_size(px(theme::TEXT_TINY))
                        .text_color(theme::text_faint())
                        .cursor_pointer()
                        .hover(|d| d.text_color(theme::text_muted()))
                        .on_click(cx.listener(move |this, _, _, cx| this.rewind_turn(ix, cx)))
                        .child("Restaurer les fichiers avant ce tour"),
                )
            })
            .into_any_element()
    }

    pub(crate) fn render_item_plain(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(item) = self.transcript.items.get(ix) else {
            return div().into_any_element();
        };
        match item {
            Item::User(text) => self.render_user_message(ix, text, cx),
            Item::Assistant(_) => div().into_any_element(),
            Item::Tool { .. } => self.render_tool(ix, item, cx).into_any_element(),
            Item::SystemNotice(text) => div()
                .w_full()
                .h_flex()
                .justify_center()
                .py_1()
                .font_family(theme::MONO)
                .text_size(px(11.5))
                .text_color(theme::text_faint())
                .child(div().min_w_0().text_center().child(text.clone()))
                .into_any_element(),
            Item::Approval { request_id, tool, description, state } => {
                if *state == ApprovalState::Pending {
                    div().into_any_element()
                } else {
                    self.render_approval(ix, request_id, tool, description, *state, cx)
                }
            }
            Item::Error(msg) => {
                let banner = div()
                    .h_flex()
                    .items_start()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .rounded(px(10.))
                    .bg(theme::red().opacity(0.09))
                    .text_size(px(theme::TEXT_UI))
                    .text_color(theme::red())
                    .child(icon("circle-alert").size_4().flex_none().mt(px(3.5)))
                    .child(div().flex_1().min_w_0().child(SharedString::from(session::readable_error(msg))));
                // Auth failure: one click runs the provider login.
                let login = self.kind.filter(|_| {
                    crate::usage::classify_usage_error(msg) == crate::usage_sync::UnavailableKind::NotLoggedIn
                });
                match login {
                    Some(kind) => {
                        let busy = self.usage.read(cx).get(kind).auth_busy;
                        div()
                            .v_flex()
                            .gap_1p5()
                            .child(banner)
                            .child(crate::usage::login_button(("error-login", ix), busy).when(!busy, |d| {
                                d.on_click(cx.listener(move |_, _, _, cx| {
                                    cx.emit(crate::chat_pane::PaneEvent::Login(kind))
                                }))
                            }))
                            .into_any_element()
                    }
                    None => banner.into_any_element(),
                }
            }
            Item::Bash(run) => self.render_bash(ix, run, cx),
        }
    }

    fn render_bash(&self, ix: usize, run: &crate::session::BashRun, cx: &mut Context<Self>) -> AnyElement {
        let running = run.status == BashStatus::Running;
        let id = run.id.clone();
        let meta = crate::bash::status_label(run, crate::usage::now_ms());
        let output = crate::bash::run_output(run);
        let stop_id = id.clone();
        let copy_id = id.clone();
        let rerun_id = id.clone();
        let send_id = id.clone();
        let action = |label: &'static str, eid: (&'static str, usize)| {
            div()
                .id(eid)
                .h_flex()
                .items_center()
                .h(px(24.))
                .px_2()
                .rounded(px(6.))
                .cursor_pointer()
                .text_size(px(theme::TEXT_TINY))
                .text_color(theme::text_muted())
                .hover(|d| d.bg(theme::bg_hover()).text_color(theme::text()))
                .child(label)
        };
        div()
            .w_full()
            .v_flex()
            .gap_1p5()
            .px_3()
            .py_2()
            .rounded(px(10.))
            .bg(theme::bg_field())
            .border_1()
            .border_color(theme::border())
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .min_w_0()
                            .font_family(theme::MONO)
                            .text_size(px(theme::TEXT_SMALL))
                            .text_color(theme::text())
                            .child(format!("!{}", run.command)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .font_family(theme::MONO)
                            .text_size(px(theme::TEXT_TINY))
                            .text_color(if matches!(run.status, BashStatus::Exited { code } if code != 0) {
                                theme::red()
                            } else {
                                theme::text_faint()
                            })
                            .child(meta),
                    ),
            )
            .when(!output.is_empty() || running, |d| {
                d.child(
                    div()
                        .id(("bash-out", self.index * 100_000 + ix))
                        .max_h(px(240.))
                        .overflow_y_scroll()
                        .font_family(theme::MONO)
                        .text_size(px(theme::TEXT_SMALL))
                        .line_height(relative(1.45))
                        .text_color(theme::text_muted())
                        .child(if output.is_empty() { " ".to_string() } else { output }),
                )
            })
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_1()
                    .when(running, |d| {
                        d.child(action("Arrêter", ("bash-stop", self.index * 100_000 + ix)).on_click(
                            cx.listener(move |this, _, _, cx| this.stop_bash(&stop_id, cx)),
                        ))
                    })
                    .child(action("Copier", ("bash-copy", self.index * 100_000 + ix)).on_click(
                        cx.listener(move |this, _, _, cx| this.copy_bash(&copy_id, cx)),
                    ))
                    .child(action("Relancer", ("bash-rerun", self.index * 100_000 + ix)).on_click(
                        cx.listener(move |this, _, _, cx| this.rerun_bash(&rerun_id, cx)),
                    ))
                    .child(
                        action("Envoyer à l'agent", ("bash-send", self.index * 100_000 + ix)).on_click(
                            cx.listener(move |this, _, window, cx| this.send_bash_to_agent(&send_id, window, cx)),
                        ),
                    ),
            )
            .into_any_element()
    }

    fn render_tool(&self, ix: usize, item: &Item, cx: &mut Context<Self>) -> impl IntoElement {
        let Item::Tool { name, summary, state, output, delta, .. } = item else { return div().into_any_element() };
        let can_expand = output.as_ref().is_some_and(|o| !o.trim().is_empty());
        let running = *state == ToolState::Running;
        let open = (running && can_expand) || self.expanded.contains(&ix);
        let failed = *state == ToolState::Failed;
        let ic = tool_icon(name);
        let verb = tool_verb(ic, running);
        let accent = running.then(|| crate::working::phase_color(crate::activity::tool_phase(name)));
        let lead: AnyElement = if let Some(accent) = accent {
            div().size(px(12.)).child(Spinner::new().xsmall().color(accent)).into_any_element()
        } else if failed {
            icon("x").size_3p5().text_color(theme::red()).into_any_element()
        } else {
            icon(ic).size_3p5().text_color(theme::text_faint()).into_any_element()
        };
        let mono = matches!(ic, "terminal" | "file-pen" | "file-text" | "search");
        let target = tool_target(ic, summary);
        let group = format!("tool-{}-{ix}", self.index);
        div()
            .v_flex()
            .gap_1()
            .child(
                div()
                    .id(("tool", self.index * 100_000 + ix))
                    .group(group.clone())
                    .h_flex()
                    .gap_2()
                    .items_center()
                    .h(px(24.))
                    .text_size(px(theme::TEXT_UI))
                    .text_color(theme::text_muted())
                    .tooltip({
                        let full = SharedString::from(summary.clone());
                        move |window, cx| gpui_kit::component::tooltip::Tooltip::new(full.clone()).build(window, cx)
                    })
                    .when(can_expand || (ic == "file-pen" && !summary.contains(' ')), |d| {
                        let path = summary.clone();
                        let open_diff = ic == "file-pen" && !summary.contains(' ');
                        d.cursor_pointer().hover(|d| d.text_color(theme::text())).on_click(cx.listener(
                            move |this, _, _, cx| {
                                if open_diff {
                                    this.open_changed_file(path.clone(), cx);
                                }
                                if can_expand {
                                    if !this.expanded.remove(&ix) {
                                        this.expanded.insert(ix);
                                    }
                                    this.sync_transcript_view(cx);
                                }
                                cx.notify();
                            },
                        ))
                    })
                    .child(div().flex_none().size(px(14.)).h_flex().items_center().justify_center().child(lead))
                    .child(
                        div()
                            .flex_none()
                            .when(running, |d| d.font_weight(FontWeight::MEDIUM))
                            .text_color(if failed { theme::red() } else { accent.unwrap_or(theme::text_muted()) })
                            .child(
                        match verb {
                            Some(v) => v.to_string(),
                            None => name.clone(),
                        }),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(theme::text_faint())
                            .when(mono, |d| d.font_family(theme::MONO).text_size(px(theme::TEXT_SMALL)))
                            .when(ic == "file-pen" && !summary.contains(' '), |d| {
                                d.cursor_pointer()
                            })
                            .child(target),
                    )
                    .when_some(*delta, |d, (a, r)| d.child(delta_label(a, r)))
                    .when(can_expand, |d| {
                        d.child(
                            div()
                                .flex_none()
                                .opacity(if open { 1. } else { 0. })
                                .group_hover(group, |s| s.opacity(1.))
                                .child(
                                    icon(if open { "chevron-up" } else { "chevron-down" })
                                        .size_3()
                                        .text_color(theme::text_faint()),
                                ),
                        )
                    }),
            )
            .when(open, |d| {
                let full = output.clone().unwrap_or_default();
                let (visible, voir_tout) = session::visible_tool_output(&full, self.tool_output_show_all.contains(&ix));
                d.child(
                    div()
                        .id(("tool-out", self.index * 100_000 + ix))
                        .ml(px(22.))
                        .px_3()
                        .py_2()
                        .max_h(px(240.))
                        .overflow_y_scroll()
                        .rounded(px(8.))
                        .bg(theme::bg_field())
                        .border_1()
                        .border_color(theme::border())
                        .font_family(theme::MONO)
                        .text_size(px(theme::TEXT_SMALL))
                        .line_height(relative(1.45))
                        .text_color(theme::text_muted())
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .when(voir_tout, |d| {
                                    d.justify_between().child(
                                        div()
                                            .id(("tool-voir-tout", self.index * 100_000 + ix))
                                            .text_size(px(theme::TEXT_TINY))
                                            .text_color(theme::text_muted())
                                            .cursor_pointer()
                                            .hover(|d| d.text_color(theme::text()))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.tool_output_show_all.insert(ix);
                                                this.sync_transcript_view(cx);
                                                cx.notify();
                                            }))
                                            .child("Voir tout"),
                                    )
                                })
                                .when(!voir_tout, |d| d.justify_end())
                                .child(
                                    ui::icon_button(("copy-out", self.index * 100_000 + ix), "copy", "Copier la sortie")
                                        .size(px(22.))
                                        .on_click({
                                            let full = full.clone();
                                            move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(full.clone()))
                                        }),
                                ),
                        )
                        .child(visible),
                )
            })
            .into_any_element()
    }

    fn render_approval(
        &self,
        ix: usize,
        request_id: &str,
        tool: &str,
        description: &str,
        state: ApprovalState,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pending = state == ApprovalState::Pending;
        if !pending {
            let (word, color, ic) = if state == ApprovalState::Allowed {
                ("Autorisé", theme::green(), "check")
            } else {
                ("Refusé", theme::red(), "x")
            };
            return div()
                .h_flex()
                .items_center()
                .gap_2()
                .h(px(24.))
                .text_size(px(theme::TEXT_UI))
                .text_color(theme::text_faint())
                .child(div().flex_none().size(px(14.)).h_flex().justify_center().child(icon(ic).size_3p5().text_color(color)))
                .child(div().flex_none().text_color(theme::text_muted()).child(word))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(theme::MONO)
                        .text_size(px(theme::TEXT_SMALL))
                        .child(session::one_line(description, 160)),
                )
                .into_any_element();
        }

        let (a, b, c) = (request_id.to_string(), request_id.to_string(), request_id.to_string());
        div()
            .v_flex()
            .gap_2p5()
            .p_3()
            .rounded(px(theme::RADIUS_CARD))
            .bg(theme::bg_field())
            .border_1()
            .border_color(theme::amber().opacity(0.4))
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(theme::TEXT_UI))
                    .text_color(theme::text_muted())
                    .child(icon("shield-alert").size_3p5().text_color(theme::amber()))
                    .child(format!("Autoriser {tool} ?")),
            )
            .child(
                div()
                    .px_2p5()
                    .py_1p5()
                    .rounded(px(8.))
                    .bg(theme::white(0.05))
                    .font_family(theme::MONO)
                    .text_size(px(theme::TEXT_SMALL))
                    .line_height(relative(1.45))
                    .text_color(theme::text())
                    .child(session::one_line(description, 600)),
            )
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new(("allow", ix))
                            .label("Autoriser")
                            .primary()
                            .small()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.approve(a.clone(), ApprovalDecision::Allow, cx)
                            })),
                    )
                    .child(
                        Button::new(("always", ix))
                            .label("Autoriser pour la session")
                            .outline()
                            .small()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.approve(b.clone(), ApprovalDecision::AllowForSession, cx)
                            })),
                    )
                    .child(
                        Button::new(("deny", ix))
                            .label("Refuser")
                            .ghost()
                            .small()
                            .text_color(theme::red())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.approve(c.clone(), ApprovalDecision::Deny { message: None }, cx)
                            })),
                    ),
            )
            .into_any_element()
    }
}

impl ChatPane {
    pub(crate) fn open_changed_file(&mut self, path: String, cx: &mut Context<Self>) {
        cx.emit(crate::chat_pane::PaneEvent::OpenChanges(path));
    }
}

// Silence unused import until Unit 3 wires Status in this file.
#[allow(dead_code)]
fn _status_keep(s: Status) -> Status {
    s
}
