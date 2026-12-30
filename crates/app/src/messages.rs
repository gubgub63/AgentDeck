//! Transcript rendering: virtualized list, cached markdown, tool steps, approval cards.

use crate::i18n::t;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use agentdeck_core::ApprovalDecision;
use gpui_kit::component::button::*;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::text::{TextView, TextViewState, TextViewStyle};
use gpui_kit::component::{Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::chat_pane::ChatPane;
use crate::session::{self, ApprovalState, Ask, BashStatus, Item, Status, ToolState};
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
    let mut searches = 0;
    let mut other = 0;
    for item in items {
        let Item::Tool { name, .. } = item else { continue };
        match tool_icon(name) {
            "file-text" => reads += 1,
            "terminal" => cmds += 1,
            "file-pen" => edits += 1,
            "search" => searches += 1,
            _ => other += 1,
        }
    }
    let mut parts = Vec::new();
    if reads > 0 {
        parts.push(plural(reads, t("fichier lu", "file read"), t("fichiers lus", "files read")));
    }
    if cmds > 0 {
        parts.push(plural(cmds, t("commande", "command"), t("commandes", "commands")));
    }
    if edits > 0 {
        parts.push(plural(edits, t("fichier modifié", "file edited"), t("fichiers modifiés", "files edited")));
    }
    if searches > 0 {
        parts.push(plural(searches, t("recherche", "search"), t("recherches", "searches")));
    }
    if other > 0 {
        parts.push(plural(other, t("autre", "other"), t("autres", "others")));
    }
    format!("{} · {}", plural(items.len(), t("étape", "step"), t("étapes", "steps")), parts.join(", "))
}

/// What a folded turn holds: "12 étapes · 3 fichiers lus, 2 commandes · 2 messages".
fn turn_summary(items: &[Item]) -> String {
    let steps: Vec<Item> = items.iter().filter(|i| matches!(i, Item::Tool { .. })).cloned().collect();
    let messages = items.iter().filter(|i| matches!(i, Item::Assistant(_))).count();
    let mut parts = Vec::new();
    if !steps.is_empty() {
        parts.push(tool_group_summary(&steps));
    }
    if messages > 0 {
        parts.push(plural(messages, t("message", "message"), t("messages", "messages")));
    }
    parts.join(" · ")
}

/// A plan the agent submitted, and what became of it.
fn plan_card(state: ApprovalState, body: AnyElement) -> AnyElement {
    let (word, color) = match state {
        ApprovalState::Pending => (t("À valider", "To approve"), theme::amber()),
        ApprovalState::Allowed => (t("Validé", "Approved"), theme::green()),
        ApprovalState::Denied => (t("Refusé", "Denied"), theme::red()),
    };
    div()
        .v_flex()
        .w_full()
        .rounded(px(theme::RADIUS_CARD))
        .border_1()
        .border_color(theme::border())
        .bg(theme::bg_surface())
        .child(
            div()
                .h_flex()
                .items_center()
                .gap_2()
                .h(px(38.))
                .px_4()
                .border_b_1()
                .border_color(theme::border())
                .text_size(px(theme::TEXT_UI))
                .child(icon("list-checks").size_3p5().text_color(theme::text_muted()))
                .child(div().flex_1().child("Plan"))
                .child(div().text_color(color).child(word)),
        )
        .child(div().px_4().py_3().child(body))
        .into_any_element()
}

/// From this many steps in a row, they share a heading that folds them.
const GROUPED: usize = 3;

/// Steps of the group `[start, end)` on screen: all of them once unfolded, else the latest
/// ones while the agent works and none afterwards.
fn shown_steps(start: usize, end: usize, expanded: bool, running: bool) -> std::ops::Range<usize> {
    if expanded || end - start < GROUPED {
        start..end
    } else if running {
        end - GROUPED..end
    } else {
        end..end
    }
}

fn markdown_style() -> TextViewStyle {
    TextViewStyle::default()
        .paragraph_gap(rems(0.8))
        .heading_font_size(|level, base| match level {
            1 => px(17.),
            2 => px(15.),
            3 => px(13.5),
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
                .text_size(px(11.5)),
        )
        // Rules between the rows only: a boxed grid weighs more than the text around it.
        .table(StyleRefinement::default().bg(transparent_black()).border_0().rounded(px(0.)))
        .table_head(StyleRefinement::default().bg(transparent_black()).text_color(theme::text_muted()))
        .table_cell(StyleRefinement::default().border_color(transparent_black()))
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
            ui::icon_button(("code-copy", id), "copy", t("Copier le code", "Copy code"))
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

pub(crate) fn tool_verb(icon: &str, running: bool) -> Option<&'static str> {
    Some(match (icon, running) {
        ("terminal", false) => t("Exécuté", "Ran"),
        ("terminal", true) => t("Exécute", "Running"),
        ("file-pen", false) => t("Modifié", "Edited"),
        ("file-pen", true) => t("Modifie", "Editing"),
        ("file-text", false) => t("Lu", "Read"),
        ("file-text", true) => t("Lit", "Reading"),
        ("search", false) => t("Recherché", "Searched"),
        ("search", true) => t("Recherche", "Searching"),
        ("globe", false) => t("Consulté", "Fetched"),
        ("globe", true) => t("Consulte", "Fetching"),
        ("message-square", _) => "Question",
        _ => return None,
    })
}

pub(crate) fn tool_target(icon: &str, summary: &str) -> String {
    if matches!(icon, "file-pen" | "file-text") && !summary.contains(' ') {
        summary.rsplit(std::path::is_separator).next().filter(|n| !n.is_empty()).unwrap_or(summary).to_string()
    } else {
        summary.to_string()
    }
}

pub(crate) fn tool_icon(name: &str) -> &'static str {
    if agentdeck_core::browser_tool(name).is_some() {
        return "globe";
    }
    if agentdeck_core::agents_tool(name).is_some() {
        return "users";
    }
    let n = name.to_lowercase();
    let has = |keys: &[&str]| keys.iter().any(|k| n.contains(k));
    if has(&["askuser"]) {
        "message-square"
    } else if has(&["todo", "planmode"]) {
        "list-checks"
    } else if has(&["bash", "shell", "command", "exec", "terminal"]) {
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

/// Quiet text button of a tool output's bar.
fn output_button(id: (&'static str, usize), label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .h(px(22.))
        .px_2()
        .rounded(px(theme::RADIUS_CONTROL))
        .h_flex()
        .items_center()
        .cursor_pointer()
        .text_color(theme::text_muted())
        .hover(|d| d.bg(theme::bg_hover()).text_color(theme::text()))
        .child(label)
}

fn delta_label(adds: u32, dels: u32) -> Div {
    div()
        .h_flex()
        .gap_2()
        .flex_none()
        .when(adds > 0 || dels == 0, |d| d.child(div().text_color(theme::diff_add()).child(format!("+{adds}"))))
        .when(dels > 0, |d| d.child(div().text_color(theme::diff_del()).child(format!("\u{2212}{dels}"))))
}

/// What a message shows besides its text. Looking for it reads the disk, so it is done once per
/// message and not on every frame of a scroll.
pub(crate) struct MessageFacts {
    /// Images the message points at.
    images: Vec<std::path::PathBuf>,
    /// Files changed in the turn, with their added and removed lines.
    files: Vec<(String, Option<(u32, u32)>)>,
    /// Text of the bubble, without the lines shown as images.
    shown: SharedString,
}

/// Images the model pointed at (paths in its reply, image files it read this turn), and the
/// files the turn changed.
fn reply_facts(items: &[Item], ix: usize, text: &str, cwd: Option<&std::path::Path>) -> MessageFacts {
    let turn_start = items[..ix].iter().rposition(|i| matches!(i, Item::User(_))).map_or(0, |p| p + 1);
    let mut images = crate::images::paths_in(text, cwd);
    let mut files: Vec<(String, Option<(u32, u32)>)> = Vec::new();
    for item in &items[turn_start..ix] {
        let Item::Tool { name, summary, delta, .. } = item else { continue };
        if name == "Read" {
            for p in crate::images::paths_in(summary, cwd) {
                if !images.contains(&p) {
                    images.push(p);
                }
            }
        }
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
    MessageFacts { images, files, shown: SharedString::default() }
}

/// Virtualized transcript. Owns the list state and the markdown cache so ChatPane
/// ticks (composer, hover) do not rebuild historical messages.
pub struct TranscriptView {
    pane: WeakEntity<ChatPane>,
    list: ListState,
    conv_gen: u64,
    rows: Rc<[Row]>,
    /// Parsed replies by item, with the text each was made from: an edited turn reuses the index.
    markdown: HashMap<usize, (SharedString, Entity<TextViewState>)>,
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
            rows: Rc::from([]),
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
        self.rows = Rc::from([]);
        self.list.reset(0);
        self.list.set_follow_mode(FollowMode::Tail);
        cx.notify();
    }

    /// Rebuild row layout after the transcript changed. Parsed replies whose text is the same
    /// are kept.
    ///
    /// Callers must pass the snapshot. Reading `ChatPane` through `cx` here
    /// double-leases the pane whenever sync runs from inside a `ChatPane` update
    /// (`prepend_history`, stream flush, send, approval).
    pub fn sync_from_pane(&mut self, snapshot: TranscriptSnapshot<'_>, cx: &mut Context<Self>) {
        if snapshot.conv_gen != self.conv_gen {
            self.reset_conversation(snapshot.conv_gen, cx);
        }
        let next = snapshot.rows();
        if self.rows.is_empty() {
            // First load: every row is measured once, so the scroll range is right from the start.
            self.list.reset(next.len());
            self.list.set_follow_mode(FollowMode::Tail);
        } else if let Some((old, count)) = transcript::changed_rows(&self.rows, &next) {
            // Only what changed is measured again, and whoever scrolled up to read stays there.
            self.list.splice(old, count);
        }
        self.rows = next.into();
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

    /// The parsed reply at `item_ix`, or `None` when that item is not a reply.
    fn reply_state(&mut self, item_ix: usize, pane: &Entity<ChatPane>, cx: &mut Context<Self>) -> Option<Entity<TextViewState>> {
        let text = match pane.read(cx).transcript.items.get(item_ix) {
            Some(Item::Assistant(text)) => text,
            Some(Item::Approval { ask: Ask::Plan(plan), .. }) if !plan.is_empty() => plan,
            _ => return None,
        };
        if let Some((_, state)) = self.markdown.get(&item_ix).filter(|(made_from, _)| made_from.as_ref() == text) {
            return Some(state.clone());
        }
        let text = SharedString::from(text.clone());
        let state = cx.new(|cx| TextViewState::markdown(&text, cx).selectable(true));
        self.markdown.insert(item_ix, (text, state.clone()));
        Some(state)
    }

    pub fn follow_tail(&self) {
        self.list.set_follow_mode(FollowMode::Tail);
        self.list.scroll_to_end();
    }

    /// The user opened or closed something: what they clicked stays under the pointer instead of
    /// being pushed away by the end of the chat.
    pub fn hold_position(&self) {
        self.list.pause_following_tail();
    }

    #[cfg(test)]
    pub(crate) fn shown_reply(&self, item_ix: usize) -> Option<&str> {
        self.markdown.get(&item_ix).map(|(text, _)| text.as_ref())
    }

    #[cfg(test)]
    pub(crate) fn scroll_top(&self) -> (usize, Pixels) {
        let top = self.list.logical_scroll_top();
        (top.item_ix, top.offset_in_item)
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
        let away = !self.is_following();
        div()
            .id("transcript")
            .relative()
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
            .when(away, |d| {
                d.child(
                    ui::to_latest("chat-latest", t("Derniers messages", "Latest messages"), false).on_click(cx.listener(|this, _, _, cx| {
                        this.follow_tail();
                        cx.notify();
                    })),
                )
            })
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
            Row::Fold { start, end } => pane_ent.update(cx, |p, cx| p.render_fold(start, end, cx)),
            Row::Tools { start, end } => {
                pane_ent.update(cx, |p, cx| p.render_tool_group(start, end, cx))
            }
            Row::Item { ix: item_ix } => {
                if let Some(state) = self.reply_state(item_ix, &pane_ent, cx) {
                    let p = pane_ent.read(cx);
                    let is_reply = transcript::is_final_reply(
                        &p.transcript.items,
                        item_ix,
                        !p.transcript.streaming.is_empty(),
                        p.transcript.status,
                    );
                    if let Some(Item::Approval { state: approval, .. }) = p.transcript.items.get(item_ix) {
                        plan_card(*approval, markdown_block(state, p.session_cwd()))
                    } else if is_reply {
                        pane_ent.update(cx, |p, cx| p.render_reply_cached(item_ix, state, cx))
                    } else {
                        let cwd = p.session_cwd();
                        markdown_block(state, cwd)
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
        let cwd = self.pane.upgrade().and_then(|p| p.read(cx).session_cwd());
        if let Some(state) = &self.stream {
            markdown_view(state.clone(), true, cwd)
        } else {
            let text = self.stream_text.clone();
            if text.is_empty() {
                div().into_any_element()
            } else {
                let state = cx.new(|cx| TextViewState::markdown(&text, cx).selectable(true));
                self.stream = Some(state.clone());
                markdown_view(state, true, cwd)
            }
        }
    }
}

/// `cwd` is the folder that relative links start from.
pub(crate) fn markdown_block(state: Entity<TextViewState>, cwd: Option<PathBuf>) -> AnyElement {
    markdown_view(state, false, cwd)
}

/// Images and videos open in the app, everything else where macOS wants.
fn open_link(url: &str, event: &ClickEvent, cwd: Option<&Path>, window: &mut Window, cx: &mut App) {
    if event.is_right_click() {
        return;
    }
    match crate::images::link_target(url, cwd) {
        Some(path) => crate::media_viewer::open(&path, window, cx),
        None => cx.open_url(url),
    }
}

/// Assistant prose. `streaming` fades new words in (off under reduced motion).
fn markdown_view(state: Entity<TextViewState>, streaming: bool, cwd: Option<PathBuf>) -> AnyElement {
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
                .on_link_click(move |url, event, window, cx| open_link(url, event, cwd.as_deref(), window, cx))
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

    /// Open or close the output of the tool at `ix`.
    pub(crate) fn toggle_tool(&mut self, ix: usize, cx: &mut Context<Self>) {
        if !self.expanded.remove(&ix) {
            self.expanded.insert(ix);
        } else {
            self.tool_output_show_all.remove(&ix);
        }
        self.tool_layout_changed(cx);
    }

    /// Open or close the steps `[start, end)`. Closing folds their outputs too.
    pub(crate) fn toggle_tool_group(&mut self, start: usize, end: usize, cx: &mut Context<Self>) {
        if !self.expanded_groups.insert(start) {
            self.expanded_groups.remove(&start);
            self.expanded.retain(|i| !(start..end).contains(i));
            self.tool_output_show_all.retain(|i| !(start..end).contains(i));
        }
        self.tool_layout_changed(cx);
    }

    fn tool_layout_changed(&mut self, cx: &mut Context<Self>) {
        self.transcript_view.update(cx, |t, cx| {
            t.hold_position();
            cx.notify();
        });
        cx.notify();
    }

    /// Open or close the work of the finished turn that starts at `start`.
    fn toggle_turn(&mut self, start: usize, cx: &mut Context<Self>) {
        if !self.open_turns.remove(&start) {
            self.open_turns.insert(start);
        }
        self.sync_transcript_view(cx);
        self.tool_layout_changed(cx);
    }

    /// One line in place of what the agent did before its reply.
    pub(crate) fn render_fold(&self, start: usize, end: usize, cx: &mut Context<Self>) -> AnyElement {
        let open = self.open_turns.contains(&start);
        div()
            .id(("turn-fold", self.index * 100_000 + start))
            .debug_selector(|| format!("turn-fold-{start}"))
            .h_flex()
            .items_center()
            .gap_2()
            .h(px(30.))
            .border_b_1()
            .border_color(theme::border())
            .cursor_pointer()
            .text_size(px(theme::TEXT_UI))
            .text_color(theme::text_muted())
            .hover(|d| d.text_color(theme::text()))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_turn(start, cx)))
            .child(icon(if open { "chevron-down" } else { "chevron-right" }).size_3().flex_none())
            .child(div().min_w_0().truncate().child(turn_summary(&self.transcript.items[start..end])))
            .into_any_element()
    }

    pub(crate) fn render_tool_group(&self, start: usize, end: usize, cx: &mut Context<Self>) -> AnyElement {
        let items = &self.transcript.items[start..end];
        let count = |wanted: ToolState| items.iter().filter(|i| matches!(i, Item::Tool { state, .. } if *state == wanted)).count();
        let running = count(ToolState::Running) > 0;
        let expanded = self.expanded_groups.contains(&start);
        let shown = shown_steps(start, end, expanded, running);
        let mut group = tool_rail(running).gap_0p5();
        if items.len() >= GROUPED {
            let failed = count(ToolState::Failed);
            group = group.child(
                div()
                    .id(("tool-group", self.index * 100_000 + start))
                    .debug_selector(|| format!("tool-group-{start}"))
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .h(px(28.))
                    .px_2()
                    .ml(px(-8.))
                    .rounded(px(theme::RADIUS_CONTROL))
                    .cursor_pointer()
                    .hover(|d| d.bg(theme::bg_hover()).text_color(theme::text()))
                    .text_size(px(theme::TEXT_UI))
                    .text_color(theme::text_muted())
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_tool_group(start, end, cx)))
                    .child(icon(if expanded { "chevron-down" } else { "chevron-right" }).size_3().flex_none())
                    .child(div().min_w_0().truncate().child(tool_group_summary(items)))
                    .when(failed > 0, |d| {
                        d.child(div().flex_none().text_color(theme::red()).child(plural(failed, t("échec", "failed"), t("échecs", "failed"))))
                    }),
            );
        }
        for k in shown {
            if let Some(tool) = self.transcript.items.get(k) {
                group = group.child(self.render_tool(k, tool, cx));
            }
        }
        group.into_any_element()
    }

    fn facts(&self, ix: usize, text: &str, find: impl FnOnce(Option<&std::path::Path>) -> MessageFacts) -> Rc<MessageFacts> {
        let key = (self.conv_gen, ix, text.len());
        if let Some(known) = self.message_facts.borrow().get(&key) {
            return known.clone();
        }
        let found = Rc::new(find(self.session_cwd().as_deref()));
        self.message_facts.borrow_mut().insert(key, found.clone());
        found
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

        let facts = self.facts(ix, text, |cwd| reply_facts(items, ix, text, cwd));
        let thumbs = crate::images::thumbnails(self.index * 100_000 + ix, &facts.images);
        let files = &facts.files;

        let copy_text = text.clone();
        let actions = div()
            .h_flex()
            .items_center()
            .gap_1()
            .child(
                ui::icon_button(("copy", self.index * 100_000 + ix), "copy", t("Copier", "Copy"))
                    .size(px(26.))
                    // The glyph, not its hover square, lines up with the text.
                    .ml(px(-5.))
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
                .gap_1()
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
                        .child(plural(files.len(), t("fichier modifié", "file edited"), t("fichiers modifiés", "files edited")))
                        .when(has_delta, |d| d.child(delta_label(adds, dels))),
                );
            for (path, delta) in files {
                let name = path.rsplit(std::path::is_separator).next().filter(|n| !n.is_empty()).unwrap_or(path).to_string();
                let path_open = path.clone();
                card = card.child(
                    div()
                        .id(SharedString::from(format!("changed-file-{}-{ix}-{path}", self.index)))
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .h(px(28.))
                        .px_2()
                        .mx(px(-8.))
                        .rounded(px(theme::RADIUS_CONTROL))
                        .cursor_pointer()
                        .hover(|d| d.bg(theme::bg_hover()))
                        .tooltip({
                            let full = SharedString::from(path.clone());
                            move |window, cx| gpui_kit::component::tooltip::Tooltip::new(full.clone()).build(window, cx)
                        })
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
            .child(markdown_block(state, self.session_cwd()))
            .children(thumbs)
            .children(card.map(|c| div().pt_2().child(c)))
            .child(actions)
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
        // Not written by the user: the reports of the agents this one had at work.
        if let Some(tasks) = crate::delegate::reported(text) {
            let names = tasks.iter().map(|t| format!("« {t} »")).collect::<Vec<_>>().join(", ");
            let word = if tasks.len() > 1 { t("Rapports reçus", "Reports received") } else { t("Rapport reçu", "Report received") };
            return div()
                .h_flex()
                .items_center()
                .gap_2()
                .py_1()
                .text_size(px(theme::TEXT_SMALL))
                .text_color(theme::text_muted())
                .child(icon("users").size_3p5().flex_none())
                .child(div().min_w_0().truncate().child(tr!("{word} : {names}", "{word}: {names}")))
                .into_any_element();
        }
        let facts = self.facts(ix, text, |cwd| MessageFacts {
            images: crate::images::paths_in(text, cwd),
            files: Vec::new(),
            shown: crate::images::without_path_lines(agentdeck_core::arena::task_of(text), cwd).into(),
        });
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
                    .child(t("Arrêt…", "Stopping…"))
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
                    .child(t("Envoyer", "Send"))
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
                    .child(t("Envoyer", "Send"))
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
                        .child(crate::mention::field(&self.edit_input)),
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
                                .child(t("Annuler", "Cancel")),
                        )
                        .child(send),
                )
                .into_any_element()
        } else {
            let thumbs = crate::images::thumbnails(self.index * 100_000 + ix, &facts.images);
            let bubble = (!facts.shown.trim().is_empty()).then(|| {
                user_bubble(div(), settings::user_bubble(), theme::is_dark())
                    .max_w(relative(0.80))
                    .min_w_0()
                    .text_size(px(theme::TEXT_CHAT))
                    .line_height(relative(theme::LINE_CHAT))
                    .child(match crate::mention::find(&facts.shown) {
                        mentions if mentions.is_empty() => {
                            gpui_kit::base::SelectableText::new(("user-text", self.index * 100_000 + ix), facts.shown.clone()).into_any_element()
                        }
                        mentions => crate::mention::message(&facts.shown, &mentions).into_any_element(),
                    })
            });
            div().w_full().v_flex().items_end().gap_1().children(thumbs).children(bubble).into_any_element()
        };

        let copy_icon = if copied { "check" } else { "copy" };
        let copy_tip = if copied { t("Copié", "Copied") } else { t("Copier", "Copy") };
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
                            .child(t("Copié", "Copied")),
                    )
                })
                .child(
                    Self::user_action_button(("user-copy", self.index * 100_000 + ix), copy_icon, copy_tip)
                        .on_click(cx.listener(move |this, _, _, cx| this.copy_user_message(ix, cx))),
                )
                .child(
                    Self::user_action_button(("user-edit", self.index * 100_000 + ix), "pencil", t("Modifier", "Edit"))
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
                        .child(t("Restaurer les fichiers avant ce tour", "Restore files from before this turn")),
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
            Item::Approval { request_id, tool, description, state, ask, .. } => {
                if *state == ApprovalState::Pending {
                    div().into_any_element()
                } else if let (Ask::Questions { questions, answers }, ApprovalState::Allowed) = (ask, *state) {
                    crate::ask::answered(questions, answers).into_any_element()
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
                        d.child(action(t("Arrêter", "Stop"), ("bash-stop", self.index * 100_000 + ix)).on_click(
                            cx.listener(move |this, _, _, cx| this.stop_bash(&stop_id, cx)),
                        ))
                    })
                    .child(action(t("Copier", "Copy"), ("bash-copy", self.index * 100_000 + ix)).on_click(
                        cx.listener(move |this, _, _, cx| this.copy_bash(&copy_id, cx)),
                    ))
                    .child(action(t("Relancer", "Run again"), ("bash-rerun", self.index * 100_000 + ix)).on_click(
                        cx.listener(move |this, _, _, cx| this.rerun_bash(&rerun_id, cx)),
                    ))
                    .child(
                        action(t("Envoyer à l'agent", "Send to agent"), ("bash-send", self.index * 100_000 + ix)).on_click(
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
        let open = can_expand && self.expanded.contains(&ix);
        let failed = *state == ToolState::Failed;
        let ic = tool_icon(name);
        let verb = match agentdeck_core::browser_tool(name) {
            Some("open") => Some(if running { t("Ouvre", "Opening") } else { t("Ouvert", "Opened") }),
            Some(_) => Some(t("Navigateur", "Browser")),
            None if agentdeck_core::agents_tool(name).is_some() => Some(t("Agents", "Agents")),
            None => tool_verb(ic, running),
        };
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
                    .debug_selector(|| format!("tool-{ix}"))
                    .group(group.clone())
                    .h_flex()
                    .gap_2()
                    .items_center()
                    .h(px(26.))
                    .px_2()
                    .ml(px(-8.))
                    .rounded(px(theme::RADIUS_CONTROL))
                    .text_size(px(theme::TEXT_UI))
                    .text_color(theme::text_muted())
                    .tooltip({
                        let full = SharedString::from(summary.clone());
                        move |window, cx| gpui_kit::component::tooltip::Tooltip::new(full.clone()).build(window, cx)
                    })
                    .when(can_expand || (ic == "file-pen" && !summary.contains(' ')), |d| {
                        let path = summary.clone();
                        let open_diff = ic == "file-pen" && !summary.contains(' ');
                        d.cursor_pointer().hover(|d| d.bg(theme::bg_hover()).text_color(theme::text())).on_click(cx.listener(
                            move |this, _, _, cx| {
                                if open_diff {
                                    this.open_changed_file(path.clone(), cx);
                                } else {
                                    this.toggle_tool(ix, cx);
                                }
                            },
                        ))
                    })
                    .child(div().flex_none().size(px(14.)).h_flex().items_center().justify_center().child(lead))
                    .child(
                        div()
                            .flex_none()
                            .text_color(accent.unwrap_or(theme::text_muted()))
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
                            .text_color(theme::text_muted())
                            .when(mono, |d| d.font_family(theme::MONO).text_size(px(theme::TEXT_SMALL)))
                            .when(ic == "file-pen" && !summary.contains(' '), |d| {
                                d.cursor_pointer()
                            })
                            .child(target),
                    )
                    .when_some(*delta, |d, (a, r)| d.child(delta_label(a, r)))
                    .when(failed, |d| {
                        d.child(div().flex_none().text_size(px(theme::TEXT_SMALL)).text_color(theme::red()).child(t("échec", "failed")))
                    })
                    .when(can_expand, |d| {
                        // Its own target: on a modified file the row itself opens the diff.
                        d.child(
                            div()
                                .id(("tool-toggle", self.index * 100_000 + ix))
                                .flex_none()
                                .size(px(18.))
                                .h_flex()
                                .items_center()
                                .justify_center()
                                .text_color(theme::text_faint())
                                .group_hover(group, |s| s.text_color(theme::text()))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_tool(ix, cx);
                                }))
                                .child(icon(if open { "chevron-down" } else { "chevron-right" }).size_3()),
                        )
                    }),
            )
            .when(open, |d| d.child(self.render_tool_output(ix, output.as_deref().unwrap_or_default(), cx)))
            .into_any_element()
    }

    /// Output of an opened tool. Its bar does not scroll away, so it can always be closed.
    fn render_tool_output(&self, ix: usize, full: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let key = self.index * 100_000 + ix;
        let all = self.tool_output_show_all.contains(&ix);
        let (visible, cut) = session::visible_tool_output(full, all);
        let copy = full.to_string();
        div()
            .v_flex()
            .ml(px(22.))
            .mb_1()
            .rounded(px(8.))
            .overflow_hidden()
            .bg(theme::bg_field())
            .border_1()
            .border_color(theme::border())
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_1()
                    .h(px(30.))
                    .pl_3()
                    .pr_1()
                    .text_size(px(theme::TEXT_SMALL))
                    .text_color(theme::text_faint())
                    .child(div().flex_1().child(t("Sortie", "Output")))
                    .when(cut || all, |d| {
                        d.child(output_button(("tool-voir-tout", key), if all { t("Voir moins", "Show less") } else { t("Voir tout", "Show all") }).on_click(
                            cx.listener(move |this, _, _, cx| {
                                if !this.tool_output_show_all.remove(&ix) {
                                    this.tool_output_show_all.insert(ix);
                                }
                                this.tool_layout_changed(cx);
                            }),
                        ))
                    })
                    .child(
                        ui::icon_button(("copy-out", key), "copy", t("Copier la sortie", "Copy output"))
                            .size(px(24.))
                            .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))),
                    )
                    .child(
                        output_button(("tool-close", key), t("Fermer", "Close"))
                            .debug_selector(|| format!("tool-close-{ix}"))
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle_tool(ix, cx))),
                    ),
            )
            .child(
                div()
                    .id(("tool-out", key))
                    .max_h(px(240.))
                    .overflow_y_scroll()
                    .px_3()
                    .pb_2()
                    .font_family(theme::MONO)
                    .text_size(px(theme::TEXT_SMALL))
                    .line_height(relative(1.45))
                    .text_color(theme::text_muted())
                    .child(visible),
            )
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
                (t("Autorisé", "Allowed"), theme::green(), "check")
            } else {
                (t("Refusé", "Denied"), theme::red(), "x")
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
                    .child(tr!("Autoriser {} ?", "Allow {}?", crate::ask::request_name(tool))),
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
                            .label(t("Autoriser", "Allow"))
                            .primary()
                            .small()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.approve(a.clone(), ApprovalDecision::Allow, cx)
                            })),
                    )
                    .child(
                        Button::new(("always", ix))
                            .label(t("Autoriser pour la session", "Allow for this session"))
                            .outline()
                            .small()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.approve(b.clone(), ApprovalDecision::AllowForSession, cx)
                            })),
                    )
                    .child(
                        Button::new(("deny", ix))
                            .label(t("Refuser", "Deny"))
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
