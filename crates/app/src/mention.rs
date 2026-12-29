//! Agents and models named inside a message. The text holds `model:codex/gpt-5.6`, which every agent
//! can read; the app shows the logo and the name instead.

use std::ops::Range;

use agentdeck_core::{AgentKind, CompletionItem, CompletionKind};
use gpui_kit::component::{Icon, StyledExt as _};
use gpui_kit::component::input::{InlineToken, InputContent, Textarea, TextareaState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::t;
use crate::chat_pane::offered_models;
use crate::{theme, ui};

const TAG: &str = "model:";
/// Stands for the model the user set for this agent.
const DEFAULT: &str = "default";
/// Most models offered at once: the files come after them.
const MAX_OFFERED: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mention {
    pub range: Range<usize>,
    pub kind: AgentKind,
    pub model: String,
}

impl Mention {
    /// Name of the model, or of the agent when the choice is left to it.
    pub fn label(&self) -> String {
        if self.model == DEFAULT {
            return theme::agent_name(self.kind).to_string();
        }
        model_name(self.kind, &self.model)
    }

    /// The model to use, when it is not left to the agent.
    pub fn asked_model(&self) -> Option<&str> {
        (self.model != DEFAULT).then_some(self.model.as_str())
    }
}

pub fn model_name(kind: AgentKind, id: &str) -> String {
    offered_models(kind).into_iter().find(|m| m.id == id).map_or_else(|| id.to_string(), |m| m.display_name)
}

/// The mentions of `text`, in order.
pub fn find(text: &str) -> Vec<Mention> {
    let read = |start: usize| {
        let open = text[..start].chars().next_back().is_none_or(|c| c.is_whitespace() || "([\"'«’".contains(c));
        let rest = &text[start + TAG.len()..];
        let (kind, slug) = rest.split_once('/').filter(|_| open)?;
        let kind = AgentKind::ALL.into_iter().find(|k| k.to_string() == kind)?;
        let slug = slug.split(|c: char| c.is_whitespace() || ",\"')»".contains(c)).next()?;
        let mut slug = slug.trim_end_matches(['.', ';', ':', '!', '?']);
        // `opus[1m]` keeps its bracket, `[opus]` does not.
        if !slug.contains('[') {
            slug = slug.trim_end_matches(']');
        }
        let end = start + TAG.len() + kind.to_string().len() + 1 + slug.len();
        (!slug.is_empty()).then(|| Mention { range: start..end, kind, model: slug.to_string() })
    };
    text.match_indices(TAG).filter_map(|(start, _)| read(start)).collect()
}

/// `text` as a person reads it, for the places that show one line of it.
pub fn plain(text: &str) -> String {
    if text == agentdeck_store::UNTITLED {
        return t(agentdeck_store::UNTITLED, "New chat").into();
    }
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for mention in find(text) {
        out.push_str(&text[at..mention.range.start]);
        out.push_str(&mention.label());
        at = mention.range.end;
    }
    out.push_str(&text[at..]);
    out
}

fn item(kind: AgentKind, model: &str, name: String, description: &str) -> CompletionItem {
    CompletionItem {
        kind: CompletionKind::Agent,
        name,
        description: description.into(),
        argument_hint: None,
        insert: format!("{TAG}{kind}/{model} "),
        status: None,
    }
}

/// What `@query` offers among `agents`: them first, their models once something is typed.
pub fn offered(agents: &[AgentKind], query: &str) -> Vec<CompletionItem> {
    let query = query.to_lowercase();
    let words: Vec<&str> = query.split([':', '/', '-']).filter(|w| !w.is_empty()).collect();
    // Every word starts a word of the name: a looser match would push the files out of the menu.
    let matches = |names: String| {
        let names = names.to_lowercase();
        let starts: Vec<&str> = names.split(|c: char| !c.is_alphanumeric() && c != '.').collect();
        words.iter().all(|w| starts.iter().any(|s| s.starts_with(w)))
    };
    let named = agents.iter().filter(|k| matches(theme::agent_name(**k).to_string()));
    let mut out: Vec<_> = named.map(|k| item(*k, DEFAULT, theme::agent_name(*k).to_string(), t("Son modèle par défaut", "Its default model"))).collect();
    if query.chars().count() >= 2 {
        for kind in agents {
            let agent = theme::agent_name(*kind);
            let models = offered_models(*kind).into_iter().filter(|m| m.id != DEFAULT && matches(format!("{} {} {agent}", m.display_name, m.id)));
            out.extend(models.map(|m| item(*kind, &m.id, m.display_name, agent)));
        }
    }
    out.truncate(MAX_OFFERED);
    out
}

/// Agent a completion names, for its logo.
pub fn agent_of(item: &CompletionItem) -> Option<AgentKind> {
    find(&item.insert).first().map(|m| m.kind)
}

/// Turn the mentions of a field into single pieces, that the cursor steps over and one press deletes.
pub fn sync(field: &Entity<TextareaState>, arena: bool, cx: &mut App) {
    let state = field.read(cx);
    let text = state.value();
    let arena = arena.then(|| crate::arena_mention::find(&text)).flatten();
    if arena.is_none() && !text.contains(TAG) && state.tokens().is_empty() {
        return;
    }
    let mut pieces: Vec<(Range<usize>, String)> = find(&text).into_iter().map(|m| (m.range.clone(), m.label())).collect();
    pieces.extend(arena.map(|range| (range, crate::arena_mention::LABEL.to_string())));
    pieces.sort_by_key(|(range, _)| range.start);
    let mut content = InputContent::new(text.clone());
    for (at, label) in pieces {
        // Letters typed right after a piece are not part of it.
        let kept = state.tokens().iter().find(|t| t.range().start == at.start && t.range().end < at.end);
        let (range, token) = match kept {
            Some(span) => (span.range(), span.token().clone()),
            None => {
                let source = text[at.clone()].to_string();
                (at, InlineToken::new(source.clone(), source).with_label(label))
            }
        };
        content = match content.clone().with_token(range, token) {
            Ok(with) => with,
            Err(_) => content,
        };
    }
    // Refused while an accent is being composed: the next draw tries again.
    field.update(cx, |s, cx| {
        let _ = s.set_tokens(content, cx);
    });
}

/// A text field that draws its mentions.
pub fn field(state: &Entity<TextareaState>) -> Textarea {
    Textarea::new(state).appearance(false).bordered(false).token(|t, _, _| {
        let kind = find(t.token().text()).first().map(|m| m.kind);
        let mark = kind.map_or_else(|| ui::icon("swords"), |k| logo(k).text_color(theme::agent_mark(k)));
        chip(mark, t.token().label().clone())
            .h(t.line_height())
            .max_w(t.available_width())
            .when(t.is_selected(), |d| d.bg(theme::primary().opacity(0.35)))
    })
}

fn logo(kind: AgentKind) -> Icon {
    ui::icon(&format!("agent-{kind}"))
}

fn chip(mark: Icon, label: SharedString) -> Div {
    div()
        .h_flex()
        .items_center()
        .gap_1()
        .px(px(5.))
        .rounded(px(6.))
        .bg(theme::white(0.12))
        .child(mark.flex_none().size(px(13.)))
        .child(div().min_w_0().truncate().child(label))
}

/// A sent message that has mentions. Words wrap around them.
pub fn message(text: &str, mentions: &[Mention]) -> Div {
    let words = |part: &str| part.split_inclusive(' ').map(|w| div().min_w_0().child(w.to_string()).into_any_element()).collect::<Vec<_>>();
    let mut lines: Vec<Vec<AnyElement>> = vec![Vec::new()];
    let write = |part: &str, lines: &mut Vec<Vec<AnyElement>>| {
        for (i, line) in part.split('\n').enumerate() {
            if i > 0 {
                lines.push(Vec::new());
            }
            if let Some(last) = lines.last_mut() {
                last.extend(words(line));
            }
        }
    };
    let mut at = 0;
    for mention in mentions {
        write(&text[at..mention.range.start], &mut lines);
        if let Some(last) = lines.last_mut() {
            last.push(chip(logo(mention.kind), mention.label().into()).into_any_element());
        }
        at = mention.range.end;
    }
    write(&text[at..], &mut lines);
    div().v_flex().children(lines.into_iter().map(|line| div().h_flex().flex_wrap().items_center().min_h(px(theme::TEXT_CHAT * theme::LINE_CHAT)).children(line)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[core::prelude::v1::test]
    fn mentions_are_found_in_prose() {
        let text = "Fais relire par model:codex/gpt-5.6, puis (model:cursor/default). model:claude/opus[1m]! model:nobody/x supermodel:codex/y model:codex/";
        let found: Vec<(String, String)> = find(text).into_iter().map(|m| (text[m.range.clone()].to_string(), m.model)).collect();
        let expected = [("model:codex/gpt-5.6", "gpt-5.6"), ("model:cursor/default", "default"), ("model:claude/opus[1m]", "opus[1m]")];
        assert_eq!(found, expected.map(|(a, b)| (a.to_string(), b.to_string())));
        assert_eq!(plain("Demande à model:codex/default et model:codex/inconnu."), "Demande à Codex et inconnu.");
        assert_eq!(plain("rien"), "rien");
    }

    #[core::prelude::v1::test]
    fn agents_come_first_and_models_when_typed() {
        let names = |q: &str| offered(&AgentKind::ALL, q).into_iter().map(|i| i.insert).collect::<Vec<_>>();
        assert_eq!(names("").len(), AgentKind::ALL.len());
        assert!(names("opus").iter().all(|i| i.starts_with("model:claude/") && i.contains("opus")));
        assert!(!names("opus").is_empty());
        assert_eq!(names("codex"), ["model:codex/default "]);
        assert!(names("src").is_empty());
    }
}
