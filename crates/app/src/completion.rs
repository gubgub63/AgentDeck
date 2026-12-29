//! Composer autocomplete: token detection, filtering and the popup rows.
//!
//! Pure logic first (testable), then the popup element used by the chat pane.

use crate::i18n::t;
use std::path::Path;

use agentdeck_core::{CompletionItem, CompletionKind};
use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme;
use crate::ui::icon;

/// Rows visible at once before the list scrolls.
pub const MAX_ROWS: usize = 8;
const ROW_H: f32 = 32.0;

/// Most project files offered to `@` mentions.
pub const MAX_PROJECT_FILES: usize = 2000;

/// Directories and files never offered to `@` mentions.
const IGNORED_NAMES: &[&str] = &[".git", "target", "node_modules", "graphify-out", ".DS_Store", ".next", "dist", "build"];

/// The `/foo`, `$foo` or `@path` token ending at the cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    /// Byte range of the whole token (trigger included) in the composer text.
    pub start: usize,
    pub end: usize,
    pub trigger: char,
    /// What was typed after the trigger.
    pub query: String,
}

/// Token at `cursor`: starts with `/`, `$` or `@` at the start of the text or after
/// whitespace and contains no whitespace up to the cursor. A `/` token is not a path
/// (`/usr/bin`); an `@` token may be one (`@crates/app/src`).
pub fn token_at(text: &str, cursor: usize) -> Option<Token> {
    let cursor = cursor.min(text.len());
    if !text.is_char_boundary(cursor) {
        return None;
    }
    let head = &text[..cursor];
    let start = head.rfind(char::is_whitespace).map(|i| i + head[i..].chars().next().map_or(1, char::len_utf8)).unwrap_or(0);
    let tok = &head[start..];
    let trigger = tok.chars().next().filter(|c| matches!(c, '/' | '$' | '@'))?;
    let query = &tok[1..];
    if trigger == '/' && query.contains('/') {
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
        CompletionKind::File => 5,
    }
}

pub fn kind_label(k: CompletionKind) -> &'static str {
    match k {
        CompletionKind::Command => t("Commande", "Command"),
        CompletionKind::Skill => "Skill",
        CompletionKind::Agent => "Agent",
        CompletionKind::McpPrompt => "MCP prompt",
        CompletionKind::McpServer => "MCP",
        CompletionKind::File => t("Fichier", "File"),
    }
}

fn kind_icon(k: CompletionKind) -> &'static str {
    match k {
        CompletionKind::Command => "slash",
        CompletionKind::Skill => "sparkles",
        CompletionKind::Agent => "bot",
        CompletionKind::McpPrompt => "plug",
        CompletionKind::McpServer => "server",
        CompletionKind::File => "file",
    }
}

/// The character shown before the name: the one of `insert` when it has one, else `/`.
pub fn prefix_of(item: &CompletionItem) -> char {
    item.insert.chars().next().filter(|c| matches!(c, '/' | '$' | '@')).unwrap_or('/')
}

/// Lower is better; `None` filters the item out.
fn score(item: &CompletionItem, q: &str) -> Option<u8> {
    if q.is_empty() {
        return Some(0);
    }
    let by_name = score_name(&item.name.to_lowercase(), q);
    // Files also match on their last segment, so `@chat_pane` finds `crates/app/src/chat_pane.rs`.
    let by_file = (item.kind == CompletionKind::File)
        .then(|| item.name.rsplit('/').next().map(|f| score_name(&f.to_lowercase(), q)))
        .flatten()
        .flatten();
    let best = match (by_name, by_file) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    best.or_else(|| item.description.to_lowercase().contains(q).then_some(5))
}

fn score_name(name: &str, q: &str) -> Option<u8> {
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
    q.chars().all(|c| it.any(|n| n == c)).then_some(4)
}

/// Items matching the token, best first (stable within a score: kind, then given order).
pub fn filter(items: &[CompletionItem], token: &Token) -> Vec<CompletionItem> {
    let q = token.query.to_lowercase();
    let mut out: Vec<(u8, u8, usize, &CompletionItem)> = items
        .iter()
        .enumerate()
        // `@` only mentions files; files never show for `/` or `$`.
        .filter(|(_, it)| (token.trigger == '@') == (it.kind == CompletionKind::File))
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

/// Project files under `root` as `/`-separated relative paths, sorted. Breadth first so a
/// capped scan keeps the shallow files; skips symlinks and [`IGNORED_NAMES`].
pub fn scan_project_files(root: &Path, limit: usize) -> Vec<String> {
    let limit = limit.min(MAX_PROJECT_FILES);
    let mut out = Vec::new();
    let mut queue = std::collections::VecDeque::from([String::new()]);
    'walk: while let Some(rel_dir) = queue.pop_front() {
        let dir = if rel_dir.is_empty() { root.to_path_buf() } else { root.join(&rel_dir) };
        let Ok(read) = std::fs::read_dir(&dir) else { continue };
        let mut entries: Vec<(String, std::fs::FileType)> = read
            .filter_map(Result::ok)
            .filter_map(|e| Some((e.file_name().into_string().ok()?, e.file_type().ok()?)))
            .filter(|(name, _)| !IGNORED_NAMES.contains(&name.as_str()))
            .collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, ty) in entries {
            let rel = if rel_dir.is_empty() { name } else { format!("{rel_dir}/{name}") };
            if ty.is_dir() {
                queue.push_back(rel);
            } else if ty.is_file() {
                if out.len() >= limit {
                    break 'walk;
                }
                out.push(rel);
            }
        }
    }
    out.sort();
    out
}

/// Autocomplete item mentioning a project file.
pub fn file_item(rel: String) -> CompletionItem {
    CompletionItem { kind: CompletionKind::File, insert: format!("@{rel} "), name: rel, description: String::new(), argument_hint: None, status: None }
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
        .map(crate::ui::floating)
        .occlude()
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
        Popup::Items { items, .. } if items.is_empty() => shell.child(note(t("Aucun résultat", "No results"))),
        Popup::Items { items, selected } => {
            let mut list = div().id(("completion-list", pane)).v_flex().gap_px().max_h(px(ROW_H * MAX_ROWS as f32)).overflow_y_scroll().track_scroll(scroll);
            for (i, item) in items.iter().enumerate() {
                let active = i == selected;
                let pick = pick.clone();
                let hover = hover.clone();
                let ch = if trigger == '$' && item.kind == CompletionKind::Skill && prefix_of(item) != '$' { '$' } else { prefix_of(item) };
                let named = crate::mention::agent_of(item);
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
                        .child(match named {
                            Some(agent) => crate::ui::agent_logo(agent, 16.),
                            None => icon(if item.insert.trim_end() == crate::arena_mention::TAG { "swords" } else { kind_icon(item.kind) }).size_4().text_color(if active { theme::text() } else { theme::text_muted() }).into_any_element(),
                        })
                        .child(
                            div()
                                .flex_none()
                                .max_w(px(260.))
                                .truncate()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::text())
                                .child(if named.is_some() { item.name.clone() } else { format!("{ch}{}", item.name) }),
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
                                .rounded(px(theme::RADIUS_SM))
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

    #[core::prelude::v1::test]
    fn at_trigger_allows_slashes_and_filters_project_files() {
        let t = token_at("see @crates/app/chat", 20).unwrap();
        assert_eq!(t.trigger, '@');
        assert_eq!(t.start, 4);
        assert_eq!(t.query, "crates/app/chat");
        assert!(token_at("mail me@host", 12).is_none());
        // `/` keeps rejecting paths
        assert!(token_at("/usr/bin", 8).is_none());

        let items = vec![
            item(CompletionKind::Command, "chat", "", "/chat "),
            item(CompletionKind::Skill, "chat-skill", "", "$chat-skill "),
            file_item("crates/app/src/chat_pane.rs".into()),
            file_item("crates/app/src/completion.rs".into()),
            file_item("docs/chat.txt".into()),
        ];
        assert_eq!(prefix_of(&items[2]), '@');
        assert_eq!(items[2].insert, "@crates/app/src/chat_pane.rs ");

        let names = |t: &Token| filter(&items, t).into_iter().map(|i| i.name).collect::<Vec<_>>();
        let found = names(&t);
        assert_eq!(found, ["crates/app/src/chat_pane.rs"]);
        // basename match ranks the file first
        let found = names(&token_at("@chat_pane", 10).unwrap());
        assert_eq!(found[0], "crates/app/src/chat_pane.rs");
        assert!(filter(&items, &token_at("@chat", 5).unwrap()).iter().all(|i| i.kind == CompletionKind::File));
        // `/` and `$` never list files
        assert!(filter(&items, &token_at("/chat", 5).unwrap()).iter().all(|i| i.kind != CompletionKind::File));
        assert!(filter(&items, &token_at("$chat", 5).unwrap()).iter().all(|i| i.kind != CompletionKind::File));
        assert_eq!(names(&token_at("/chat", 5).unwrap())[0], "chat");
    }

    #[core::prelude::v1::test]
    fn scan_project_files_ignores_noise_dirs_and_respects_cap() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("agentdeck-scan-{}-{nanos}", std::process::id()));
        let touch = |rel: &str| {
            let p = root.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"x").unwrap();
        };
        for rel in [
            "README.txt",
            "src/main.rs",
            "src/lib/a.rs",
            ".git/HEAD",
            "target/debug/app",
            "graphify-out/graph.json",
            "node_modules/x/index.js",
            "web/dist/bundle.js",
            ".DS_Store",
        ] {
            touch(rel);
        }
        let all = scan_project_files(&root, MAX_PROJECT_FILES);
        assert_eq!(all, ["README.txt", "src/lib/a.rs", "src/main.rs"]);
        let capped = scan_project_files(&root, 2);
        assert_eq!(capped.len(), 2);
        // breadth first: the shallow files survive the cap
        assert_eq!(capped, ["README.txt", "src/main.rs"]);
        assert!(scan_project_files(&root, usize::MAX).len() <= MAX_PROJECT_FILES);
        assert!(scan_project_files(&root.join("missing"), 10).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }
}
