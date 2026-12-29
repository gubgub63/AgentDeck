//! What a phone is shown, as JSON. The app writes the words and picks the colors: the phone draws them.

use std::hash::{Hash as _, Hasher as _};

use agentdeck_core::{AgentKind, PermissionLevel, TaskState};
use serde_json::{Value, json};

use crate::activity;
use crate::attention::AttentionState;
use crate::avatar::AvatarKind;
use crate::composer_menu::permission_choices;
use crate::delegate::{Member, Place};
use crate::session::{ApprovalState, Ask, BashStatus, Item, ToolState, Transcript, one_line};
use crate::theme;

/// Items of a chat a phone gets at first, and how many more each time it asks.
pub const SHOWN: usize = 80;
/// The first item shown moves by this many: a phone keeps its list between two moves.
const STEP: usize = 40;
const MAX_TEXT: usize = 40_000;
const MAX_OUTPUT: usize = 6_000;

pub fn planet(kind: AvatarKind) -> &'static str {
    match kind {
        AvatarKind::Mars => "mars",
        AvatarKind::Saturn => "saturn",
        AvatarKind::Venus => "venus",
        AvatarKind::Earth => "earth",
        AvatarKind::Uranus => "uranus",
        AvatarKind::Jupiter => "jupiter",
    }
}

pub fn state(state: AttentionState) -> &'static str {
    match state {
        AttentionState::Idle => "idle",
        AttentionState::Working => "working",
        AttentionState::NeedsApproval => "asking",
        AttentionState::Error => "error",
        AttentionState::DoneUnread => "done",
    }
}

pub fn permission_id(level: PermissionLevel) -> &'static str {
    match level {
        PermissionLevel::Ask => "ask",
        PermissionLevel::AcceptEdits => "edits",
        PermissionLevel::Plan => "plan",
        PermissionLevel::AllowAll => "all",
    }
}

pub fn permission_of(id: &str) -> Option<PermissionLevel> {
    use PermissionLevel::*;
    [Ask, AcceptEdits, Plan, AllowAll].into_iter().find(|level| permission_id(*level) == id)
}

pub fn permissions() -> Value {
    permission_choices()
        .iter()
        .map(|c| json!({"id": permission_id(c.level), "icon": c.icon, "name": c.label, "note": c.hint}))
        .collect()
}

fn color(c: gpui_kit::Hsla) -> String {
    let c = gpui_kit::Rgba::from(c);
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    format!("{:02x}{:02x}{:02x}{:02x}", byte(c.r), byte(c.g), byte(c.b), byte(c.a))
}

/// The colors of the app. A phone has no desktop to let through: its backgrounds are opaque.
fn palette(dark: bool) -> Value {
    let settings = crate::settings::current();
    let p = theme::palette_for(settings.color_theme, dark);
    let solid = |mut c: gpui_kit::Hsla| {
        c.a = 1.;
        c
    };
    let sidebar = solid(p.bg_sidebar);
    let bubble = theme::user_bubble_style(settings.user_bubble, dark);
    json!({
        "sidebar": color(sidebar),
        "chat": color(sidebar.blend(p.bg_chat)),
        "surface": color(p.bg_surface),
        "raised": color(p.bg_elevated),
        "hover": color(p.bg_hover),
        "selected": color(p.bg_selected),
        "border": color(p.border_subtle),
        "borderStrong": color(p.border_strong),
        "text": color(p.text_primary),
        "textMuted": color(p.text_secondary),
        "textFaint": color(p.text_muted),
        "primary": color(p.primary),
        "onPrimary": color(p.on_primary),
        "blue": color(p.agent_codex),
        "green": color(p.status_added),
        "red": color(p.status_danger),
        "amber": color(p.status_warning),
        "violet": color(p.accent_violet),
        "cyan": color(p.accent_cyan),
        "bubble": bubble.map(|b| color(b.fill)),
        "bubbleText": bubble.map(|b| color(b.text)),
    })
}

pub fn colors() -> Value {
    json!({"dark": palette(true), "light": palette(false)})
}

/// `text`, cut when it is too long to send.
fn clip(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_string(),
    }
}

/// A command shows its result at the end.
fn clip_start(text: &str, max: usize) -> String {
    match text.char_indices().rev().nth(max.saturating_sub(1)) {
        Some((at, _)) if at > 0 => format!("…{}", &text[at..]),
        _ => text.to_string(),
    }
}

pub fn members(members: &[Member], id_of: impl Fn(&Place) -> Option<String>) -> Value {
    use crate::delegate::TaskPhase::*;
    members
        .iter()
        .map(|m| {
            let state = match m.phase {
                Waiting => "waiting",
                Working => "working",
                Asking => "asking",
                Done => "done",
                Failed => "error",
                Stopped => "stopped",
            };
            json!({
                "agent": m.kind.to_string(),
                "model": m.model.as_deref().map(crate::chat_pane::readable_model),
                "name": m.label,
                "state": state,
                "since": m.started_at_ms,
                "chat": id_of(&m.place),
            })
        })
        .collect()
}

/// What the agent is doing, for the line with its planet.
pub fn doing(transcript: &Transcript) -> Value {
    let Some(a) = activity::activity_for(transcript) else { return Value::Null };
    json!({
        "label": a.label.trim_end_matches('…'),
        "detail": a.detail,
        "live": a.phase.is_live(),
        "color": match a.phase {
            activity::Phase::Thinking => "violet",
            activity::Phase::Reading => "cyan",
            activity::Phase::Coding => "green",
            activity::Phase::Running => "amber",
            activity::Phase::Writing => "blue",
            activity::Phase::Waiting => "amber",
            activity::Phase::Done => "green",
            activity::Phase::Error => "red",
        },
    })
}

pub fn tasks(transcript: &Transcript) -> Value {
    let word = |state| match state {
        TaskState::Pending => "pending",
        TaskState::Active => "active",
        TaskState::Done => "done",
    };
    transcript.tasks.iter().map(|t| json!({"text": t.text, "state": word(t.state)})).collect()
}

/// The request the agent waits on, with what it takes to answer it.
pub fn request(items: &[Item]) -> Value {
    let pending = items.iter().rev().find(|i| matches!(i, Item::Approval { state: ApprovalState::Pending, .. }));
    pending.map_or(Value::Null, item)
}

fn item(item: &Item) -> Value {
    match item {
        Item::User(text) => match crate::delegate::reported(text) {
            Some(from) => json!({"kind": "notice", "text": tr!("Rapport reçu : {}", "Report received: {}", from.join(", "))}),
            None => json!({"kind": "user", "text": clip(&crate::mention::plain(text), MAX_TEXT)}),
        },
        Item::Assistant(text) => json!({"kind": "agent", "text": clip(text, MAX_TEXT)}),
        Item::Tool { name, summary, state, output, delta, .. } => json!({
            "kind": "tool",
            "icon": crate::messages::tool_icon(name),
            "name": name.rsplit("__").next().unwrap_or(name),
            "text": one_line(summary, 400),
            "state": match state {
                ToolState::Running => "working",
                ToolState::Ok | ToolState::History => "done",
                ToolState::Failed => "error",
            },
            "output": output.as_deref().filter(|o| !o.trim().is_empty()).map(|o| clip(o, MAX_OUTPUT)),
            "added": delta.map(|d| d.0),
            "removed": delta.map(|d| d.1),
        }),
        Item::Approval { request_id, tool, description, why, state, ask } => {
            let mut out = json!({
                "kind": "request",
                "request": request_id,
                "icon": crate::ask::request_icon(tool),
                "label": crate::ask::request_label(tool),
                "text": clip(description, MAX_OUTPUT),
                "why": why,
                "state": match state {
                    ApprovalState::Pending => "asking",
                    ApprovalState::Allowed => "done",
                    ApprovalState::Denied => "stopped",
                },
            });
            match ask {
                Ask::Tool => {}
                Ask::Plan(plan) => out["plan"] = json!(clip(plan, MAX_TEXT)),
                Ask::Questions { questions, answers } => {
                    out["questions"] = questions
                        .iter()
                        .enumerate()
                        .map(|(i, q)| {
                            let given = answers.get(i).map(|a| if q.secret { vec!["••••••".to_string()] } else { a.clone() });
                            let options: Value = q.options.iter().map(|o| json!({"name": o.label, "note": o.description})).collect();
                            json!({"text": q.text, "options": options, "multi": q.multi, "secret": q.secret, "answers": given})
                        })
                        .collect();
                }
            }
            out
        }
        Item::Error(text) => json!({"kind": "error", "text": clip(&crate::session::readable_error(text), MAX_OUTPUT)}),
        Item::SystemNotice(text) => json!({"kind": "notice", "text": clip(&crate::i18n::relocalize(text), MAX_OUTPUT)}),
        Item::Bash(run) => json!({
            "kind": "tool",
            "icon": "terminal",
            "name": "!",
            "text": one_line(&run.command, 400),
            "state": match run.status {
                BashStatus::Running => "working",
                BashStatus::Exited { code: 0 } => "done",
                BashStatus::Exited { .. } | BashStatus::Stopped => "error",
            },
            "output": Some(clip_start(format!("{}{}", run.stdout, run.stderr).trim(), MAX_OUTPUT)).filter(|o| !o.is_empty()),
        }),
    }
}

/// What a phone already has of the chat it shows.
#[derive(Debug, Default)]
pub struct Sent {
    /// Another conversation, or the same one read again, starts over. `None`: nothing sent yet, not
    /// even that the chat is empty.
    generation: Option<u64>,
    first: usize,
    seen: Vec<u64>,
}

fn print(value: &str) -> u64 {
    let mut hasher = std::hash::DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// The part of the chat that changed since `sent`: the phone keeps its first `keep` items and puts
/// `items` after them. `None` when it is up to date.
pub fn changes(generation: u64, items: &[Item], streaming: &str, shown: usize, sent: &mut Sent) -> Option<Value> {
    let first = items.len().saturating_sub(shown).next_multiple_of(STEP).min(items.len() / STEP * STEP);
    let mut lines: Vec<Value> = items[first..].iter().map(item).collect();
    if !streaming.trim().is_empty() {
        lines.push(json!({"kind": "agent", "text": clip(streaming, MAX_TEXT), "writing": true}));
    }
    let seen: Vec<u64> = lines.iter().map(|l| print(&l.to_string())).collect();
    let fresh = sent.generation != Some(generation) || sent.first != first;
    let keep = if fresh { 0 } else { seen.iter().zip(&sent.seen).take_while(|(a, b)| a == b).count() };
    if !fresh && keep == seen.len() && keep == sent.seen.len() {
        return None;
    }
    *sent = Sent { generation: Some(generation), first, seen };
    Some(json!({"keep": keep, "items": lines.split_off(keep), "earlier": first > 0}))
}

pub fn agent(kind: AgentKind) -> Value {
    let models: Value = crate::chat_pane::offered_models(kind)
        .iter()
        .map(|m| json!({"id": m.id, "name": m.display_name, "default": m.is_default}))
        .collect();
    json!({"id": kind.to_string(), "name": theme::agent_name(kind), "model": crate::settings::default_model_for(kind), "models": models})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn says(n: usize) -> Vec<Item> {
        (0..n).map(|i| Item::Assistant(format!("reply {i}"))).collect()
    }

    #[test]
    fn a_phone_only_gets_what_changed() {
        let mut sent = Sent::default();
        assert!(changes(0, &[], "", SHOWN, &mut sent).is_some(), "an empty chat is said to be empty");
        assert_eq!(changes(0, &[], "", SHOWN, &mut sent), None);
        let mut items = says(3);
        let all = changes(1, &items, "", SHOWN, &mut sent).unwrap();
        assert_eq!((all["keep"].as_u64(), all["items"].as_array().unwrap().len()), (Some(0), 3));
        assert_eq!(changes(1, &items, "", SHOWN, &mut sent), None);
        let writing = changes(1, &items, "Bon", SHOWN, &mut sent).unwrap();
        assert_eq!((writing["keep"].as_u64(), writing["items"][0]["writing"].as_bool()), (Some(3), Some(true)));
        items.push(Item::Assistant("Bonjour".into()));
        let said = changes(1, &items, "", SHOWN, &mut sent).unwrap();
        assert_eq!((said["keep"].as_u64(), said["items"][0]["text"].as_str()), (Some(3), Some("Bonjour")));
        // The user took a message back.
        items.truncate(1);
        let back = changes(1, &items, "", SHOWN, &mut sent).unwrap();
        assert_eq!((back["keep"].as_u64(), back["items"].as_array().unwrap().len()), (Some(1), 0));
        assert_eq!(changes(2, &items, "", SHOWN, &mut sent).unwrap()["keep"], 0);
    }

    #[test]
    fn a_long_chat_is_sent_from_near_its_end() {
        let mut sent = Sent::default();
        let mut starts = Vec::new();
        for n in 0..400 {
            let items = says(n);
            changes(1, &items, "", SHOWN, &mut sent);
            assert!(sent.seen.len() >= n.min(SHOWN - STEP) && sent.seen.len() <= SHOWN + STEP, "{n}: {}", sent.seen.len());
            starts.push(sent.first);
        }
        starts.dedup();
        assert!(starts.len() < 12, "the list is sent again too often: {starts:?}");
        assert!(changes(1, &says(399), "", 1000, &mut sent).unwrap()["earlier"] == false);
    }

    #[test]
    fn permissions_go_both_ways() {
        for choice in permission_choices() {
            assert_eq!(permission_of(permission_id(choice.level)), Some(choice.level));
        }
        assert_eq!(permission_of("root"), None);
    }

    #[test]
    fn long_text_is_cut_between_letters() {
        assert_eq!(clip("éàü", 2), "éà…");
        assert_eq!(clip("éàü", 3), "éàü");
        assert_eq!(clip_start("éàü", 2), "…àü");
        assert_eq!(clip_start("éàü", 9), "éàü");
    }
}
