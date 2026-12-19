//! Composer autocomplete: token detection, filtering and the popup rows.
//!
//! Pure logic first (testable), then the popup element used by the chat pane.

use agentdeck_core::{CompletionItem, CompletionKind};
use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme;
use crate::ui::icon;

/// Rows visible at once before the list scrolls.
pub const MAX_ROWS: usize = 8;
const ROW_H: f32 = 32.0;

/// The `/foo` or `$foo` token ending at the cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    /// Byte range of the whole token (trigger included) in the composer text.
    pub start: usize,
    pub end: usize,
    pub trigger: char,
    /// What was typed after the trigger.
    pub query: String,
}

/// Token at `cursor`: starts with `/` or `$` at the start of the text or after whitespace,
/// contains no whitespace up to the cursor, and is not a path (`/usr/bin`).
pub fn token_at(text: &str, cursor: usize) -> Option<Token> {
    let cursor = cursor.min(text.len());
    if !text.is_char_boundary(cursor) {
        return None;
    }
    let head = &text[..cursor];
    let start = head.rfind(char::is_whitespace).map(|i| i + head[i..].chars().next().map_or(1, char::len_utf8)).unwrap_or(0);
    let tok = &head[start..];
    let trigger = tok.chars().next().filter(|c| matches!(c, '/' | '$'))?;
    let query = &tok[1..];
    if query.contains('/') {
        return None;
    }
    Some(Token { start, end: cursor, trigger, query: query.to_string() })
}

fn kind_rank(k: CompletionKind) -> u8 {
    match k {
        CompletionKind::Command => 0,
        CompletionKind::Skill => 1,
        CompletionKind::Agent => 2,
        CompletionKind::McpPrompt => 3,
        CompletionKind::McpServer => 4,
    }
}

pub fn kind_label(k: CompletionKind) -> &'static str {
    match k {
        CompletionKind::Command => "Command",
        CompletionKind::Skill => "Skill",
        CompletionKind::Agent => "Agent",
        CompletionKind::McpPrompt => "MCP prompt",
        CompletionKind::McpServer => "MCP",
    }
}

fn kind_icon(k: CompletionKind) -> &'static str {
    match k {
        CompletionKind::Command => "slash",
        CompletionKind::Skill => "sparkles",
        CompletionKind::Agent => "bot",
        CompletionKind::McpPrompt => "plug",
        CompletionKind::McpServer => "server",
    }
}

/// The character shown before the name: the one of `insert` when it has one, else `/`.
pub fn prefix_of(item: &CompletionItem) -> char {
    item.insert.chars().next().filter(|c| matches!(c, '/' | '$')).unwrap_or('/')
}

/// Lower is better; `None` filters the item out.
fn score(item: &CompletionItem, q: &str) -> Option<u8> {
    if q.is_empty() {
        return Some(0);
    }
    let name = item.name.to_lowercase();
    if name == q {
        return Some(0);
    }
    if name.starts_with(q) {
        return Some(1);
    }
    if name.split(['-', '_', ':', '.', ' ']).any(|w| w.starts_with(q)) {
        return Some(2);
    }
    if name.contains(q) {
        return Some(3);
    }
    let mut it = name.chars();
    if q.chars().all(|c| it.any(|n| n == c)) {
        return Some(4);
    }
    item.description.to_lowercase().contains(q).then_some(5)
}

/// Items matching the token, best first (stable within a score: kind, then given order).
pub fn filter(items: &[CompletionItem], token: &Token) -> Vec<CompletionItem> {
    let q = token.query.to_lowercase();
    let mut out: Vec<(u8, u8, usize, &CompletionItem)> = items
        .iter()
        .enumerate()
        // `$` is the Codex skills convention: only show what is invoked with it.
        .filter(|(_, it)| token.trigger != '$' || prefix_of(it) == '$' || it.kind == CompletionKind::Skill)
        .filter_map(|(i, it)| score(it, &q).map(|s| (s, kind_rank(it.kind), i, it)))
        .collect();
    if q.is_empty() {
        out.sort_by_key(|(_, k, i, _)| (*k, *i));
    } else {
        out.sort_by_key(|(s, k, i, _)| (*s, *k, *i));
    }
    out.into_iter().map(|(.., it)| it.clone()).collect()
}

/// Dot color of an MCP server status.
fn status_color(status: &str) -> Hsla {
    match status {
        "connected" => theme::green(),
        "needs-auth" | "pending" | "connecting" => theme::amber(),
        _ => theme::red(),
    }
}

/// What the popup shows.
pub enum Popup {
    Loading,
    Items { items: Vec<CompletionItem>, selected: usize },
}

/// Row click handler: index of the clicked item.
pub type OnPick = std::rc::Rc<dyn Fn(usize, &mut Window, &mut App)>;
/// Hover handler: index of the hovered item.
pub type OnHover = std::rc::Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// The popup, to be placed absolutely above the composer.
pub fn popup(
    state: Popup,
    trigger: char,
    scroll: &ScrollHandle,
    pane: usize,
    pick: OnPick,
    hover: OnHover,
) -> impl IntoElement {
    let shell = div()
        .v_flex()
        .w_full()
        .rounded(px(theme::RADIUS_CARD))
        .bg(theme::popover())
        .border_1()
        .border_color(theme::border_strong())
        .shadow_lg()
        .overflow_hidden()
        .p_1();

    let note = |text: &str| {
        div()
            .h(px(ROW_H))
            .px_2()
            .h_flex()
            .items_center()
            .text_size(px(theme::TEXT_SMALL))
            .text_color(theme::text_faint())
            .child(text.to_string())
    };

    match state {
        Popup::Loading => shell.child(note("Loading commands…")),
        Popup::Items { items, .. } if items.is_empty() => shell.child(note("No match")),
        Popup::Items { items, selected } => {
            let mut list = div().id(("completion-list", pane)).v_flex().gap_px().max_h(px(ROW_H * MAX_ROWS as f32)).overflow_y_scroll().track_scroll(scroll);
            for (i, item) in items.iter().enumerate() {
                let active = i == selected;
                let pick = pick.clone();
                let hover = hover.clone();
                let ch = if trigger == '$' && item.kind == CompletionKind::Skill && prefix_of(item) != '$' { '$' } else { prefix_of(item) };
                let is_server = item.kind == CompletionKind::McpServer;
                list = list.child(
                    div()
                        .id(("completion-row", pane * 10_000 + i))
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .h(px(ROW_H))
                        .flex_none()
                        .px_2()
                        .rounded(px(theme::RADIUS_CONTROL))
                        .cursor_pointer()
                        .when(active, |d| d.bg(theme::bg_selected()))
                        .on_mouse_move(move |_, window, cx| hover(i, window, cx))
                        .on_click(move |_, window, cx| pick(i, window, cx))
                        .child(icon(kind_icon(item.kind)).size_4().text_color(if active { theme::text() } else { theme::text_muted() }))
                        .child(
                            div()
                                .flex_none()
                                .max_w(px(260.))
                                .truncate()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::text())
                                .child(format!("{ch}{}", item.name)),
                        )
                        .when_some(item.argument_hint.clone().filter(|h| !h.is_empty()), |d, h| {
                            d.child(div().flex_none().max_w(px(160.)).truncate().text_color(theme::text_faint()).child(h))
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(theme::TEXT_SMALL))
                                .text_color(theme::text_muted())
                                .child(crate::session::one_line(&item.description, 140)),
                        )
                        .when(is_server, |d| {
                            let status = item.status.clone().unwrap_or_else(|| "unknown".into());
                            d.child(
                                div()
                                    .h_flex()
                                    .items_center()
                                    .gap_1()
                                    .flex_none()
                                    .text_size(px(theme::TEXT_TINY))
                                    .text_color(theme::text_faint())
                                    .child(crate::ui::dot(status_color(&status), 6.))
                                    .child(status),
                            )
                        })
                        .child(
                            div()
                                .flex_none()
                                .px_1p5()
                                .rounded_full()
                                .bg(theme::white(0.06))
                                .text_size(px(theme::TEXT_TINY))
                                .text_color(theme::text_faint())
                                .child(kind_label(item.kind)),
                        ),
                );
            }
            shell.child(list)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(kind: CompletionKind, name: &str, desc: &str, insert: &str) -> CompletionItem {
        CompletionItem { kind, name: name.into(), description: desc.into(), argument_hint: None, insert: insert.into(), status: None }
    }

    #[core::prelude::v1::test]
    fn token_detection() {
        assert_eq!(token_at("/co", 3).unwrap().query, "co");
        assert_eq!(token_at("hello /co", 9).unwrap().start, 6);
        assert_eq!(token_at("line\n$sk", 8).unwrap().trigger, '$');
        assert!(token_at("a/b", 3).is_none());
        assert!(token_at("/usr/bin", 8).is_none());
        assert!(token_at("/compact now", 12).is_none());
        assert!(token_at("", 0).is_none());
    }

    #[core::prelude::v1::test]
    fn filtering_ranks_prefix_first() {
        let items = vec![
            item(CompletionKind::Skill, "my-compact", "x", "/my-compact "),
            item(CompletionKind::Command, "compact", "y", "/compact "),
            item(CompletionKind::Command, "clear", "compact context", "/clear "),
        ];
        let t = token_at("/comp", 5).unwrap();
        let names: Vec<_> = filter(&items, &t).into_iter().map(|i| i.name).collect();
        assert_eq!(names, ["compact", "my-compact", "clear"]);
    }
}
