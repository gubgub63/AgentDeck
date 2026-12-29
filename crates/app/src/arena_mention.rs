//! `@arena` in a message: the rest of the message is the task, and a band over the composer says who
//! runs for it.

use std::ops::Range;

use agentdeck_core::cli::ArenaSlot;
use agentdeck_core::{AgentKind, CompletionItem, CompletionKind};
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::Sizable as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::t;
use crate::chat_pane::{ChatPane, offered_models, readable_model};
use crate::pstack::arena::{backends, planet_mark};
use crate::pstack::arena_state::{MAX_CANDIDATES, MIN_CANDIDATES};
use crate::theme;
use crate::ui::{self, icon};

pub const TAG: &str = "@arena";
pub const LABEL: &str = "Arena";

/// The word `@arena`, alone: `@arena.rs` is a file.
pub fn find(text: &str) -> Option<Range<usize>> {
    text.match_indices(TAG).map(|(start, _)| start..start + TAG.len()).find(|r| {
        text[..r.start].chars().next_back().is_none_or(char::is_whitespace) && text[r.end..].chars().next().is_none_or(char::is_whitespace)
    })
}

/// The task of a message that asks for an Arena.
pub fn task(text: &str) -> Option<String> {
    let at = find(text)?;
    let (before, after) = (text[..at.start].trim(), text[at.end..].trim());
    Some(if before.is_empty() || after.is_empty() { format!("{before}{after}") } else { format!("{before} {after}") })
}

pub fn offered(query: &str) -> Option<CompletionItem> {
    TAG[1..].starts_with(&query.to_lowercase()).then(|| CompletionItem {
        kind: CompletionKind::Agent,
        name: LABEL.into(),
        description: t("La même tâche pour plusieurs agents, le meilleur gagne", "The same task for several agents, the best one wins").into(),
        argument_hint: None,
        insert: format!("{TAG} "),
        status: None,
    })
}

/// Who runs, while the message holds `@arena`.
pub struct ArenaDraft {
    pub slots: Vec<ArenaSlot>,
    /// Agents named right after `@arena`: each takes the next place.
    named: usize,
    pub error: Option<String>,
}

impl ArenaDraft {
    /// The agent of the chat, against another one when there is one.
    pub fn new(kind: AgentKind, model: Option<String>, installed: &[AgentKind]) -> Self {
        let other = installed.iter().copied().find(|k| *k != kind).unwrap_or(kind);
        Self { slots: vec![ArenaSlot { kind, model }, ArenaSlot { kind: other, model: None }], named: 0, error: None }
    }

    /// Give the next place to an agent named in the message. The last one is replaced when all are taken.
    pub fn name(&mut self, slot: ArenaSlot) {
        match self.slots.get_mut(self.named) {
            Some(old) => *old = slot,
            None => self.slots.push(slot),
        }
        self.named = (self.named + 1).min(MAX_CANDIDATES - 1);
    }
}

pub(crate) fn model_label(slot: &ArenaSlot) -> String {
    match &slot.model {
        None => theme::agent_name(slot.kind).to_string(),
        Some(id) => offered_models(slot.kind).into_iter().find(|m| m.id == *id).map_or_else(|| readable_model(id), |m| m.display_name),
    }
}

/// The band over the composer: one place per candidate.
pub fn band(draft: &ArenaDraft, pane: usize, cx: &mut Context<ChatPane>) -> impl IntoElement + use<> {
    let count = draft.slots.len();
    let cells: Vec<AnyElement> = draft.slots.iter().enumerate().map(|(ix, slot)| candidate(ix, slot, count > MIN_CANDIDATES, pane, cx)).collect();
    div()
        .debug_selector(|| "arena-band".into())
        .w_full()
        .v_flex()
        .gap_2()
        .p_3()
        .rounded(px(theme::RADIUS_CARD))
        .bg(theme::bg_raised())
        .border_1()
        .border_color(theme::border_strong())
        .text_size(px(theme::TEXT_UI))
        .child(
            div()
                .h_flex()
                .items_center()
                .gap_2()
                .child(icon("swords").size_4().flex_none())
                .child(div().flex_none().font_weight(FontWeight::MEDIUM).child(LABEL))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_muted())
                        .child(t("Chacun fait la tâche dans sa copie, un juge compare.", "Each does the task in its own copy, a judge compares.")),
                )
                .child(
                    ui::icon_button(("arena-band-close", pane), "x", t("Ne pas lancer d'Arena", "Do not start an Arena"))
                        .debug_selector(|| "arena-band-close".into())
                        .on_click(cx.listener(|this, _, window, cx| this.drop_arena(window, cx))),
                ),
        )
        .child(
            div().w_full().flex().flex_wrap().gap_2().children(cells).when(count < MAX_CANDIDATES, |d| {
                d.child(
                    div()
                        .id(("arena-band-add", pane))
                        .debug_selector(|| "arena-band-add".into())
                        .h(px(36.))
                        .px_3()
                        .flex_none()
                        .h_flex()
                        .items_center()
                        .gap_1p5()
                        .rounded(px(theme::RADIUS_CONTROL))
                        .border_1()
                        .border_dashed()
                        .border_color(theme::border_strong())
                        .cursor_pointer()
                        .text_color(theme::text_muted())
                        .hover(|d| d.bg(theme::bg_hover()).text_color(theme::text()))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.edit_arena(|slots| slots.extend(slots.first().cloned()), cx);
                        }))
                        .child(icon("plus").size_3p5())
                        .child(t("Candidat", "Candidate")),
                )
            }),
        )
        .children(draft.error.clone().map(|e| div().debug_selector(|| "arena-band-error".into()).text_size(px(theme::TEXT_SMALL)).text_color(theme::amber()).child(e)))
}

fn candidate(ix: usize, slot: &ArenaSlot, removable: bool, pane: usize, cx: &mut Context<ChatPane>) -> AnyElement {
    let id = pane * 10 + ix;
    let this = cx.entity().downgrade();
    let current = slot.clone();
    let menu = Button::new(("arena-band-pick", id))
        .ghost()
        .small()
        .max_w_full()
        .child(
            div()
                .debug_selector(move || format!("arena-band-pick-{ix}"))
                .min_w_0()
                .h_flex()
                .items_center()
                .gap_1p5()
                .text_size(px(theme::TEXT_UI))
                .child(ui::agent_logo(slot.kind, 14.))
                .child(div().min_w_0().truncate().child(model_label(slot)))
                .child(icon("chevron-down").size_3().flex_none().text_color(theme::text_faint())),
        )
        .dropdown_menu(move |menu, window, cx| {
            backends().into_iter().fold(menu, |menu, kind| {
                let (this, current) = (this.clone(), current.clone());
                menu.submenu_with_icon(Some(icon(&format!("agent-{kind}"))), theme::agent_name(kind), window, cx, move |menu, _, _| {
                    let models = offered_models(kind).into_iter().filter(|m| m.id != "default").map(|m| (m.display_name, Some(m.id)));
                    std::iter::once((t("Modèle par défaut", "Default model").to_string(), None))
                        .chain(models)
                        .fold(menu.scrollable(true).max_h(px(320.)), |menu, (label, model)| {
                            let slot = ArenaSlot { kind, model };
                            let this = this.clone();
                            menu.item(PopupMenuItem::new(label).checked(slot == current).on_click(move |_, _, cx| {
                                let slot = slot.clone();
                                this.update(cx, |pane, cx| {
                                    pane.edit_arena(|slots| if let Some(old) = slots.get_mut(ix) { *old = slot }, cx);
                                })
                                .ok();
                            }))
                        })
                })
            })
        });
    div()
        .debug_selector(move || format!("arena-band-{ix}"))
        .flex_1()
        .min_w(px(150.))
        .h(px(36.))
        .pl_2()
        .pr_1()
        .h_flex()
        .items_center()
        .gap_1()
        .rounded(px(theme::RADIUS_CONTROL))
        .bg(theme::bg_surface())
        .border_1()
        .border_color(theme::border())
        .child(planet_mark(ix, 20.))
        .child(div().flex_1().min_w_0().h_flex().child(menu))
        .when(removable, |d| {
            d.child(
                ui::icon_button(("arena-band-remove", id), "x", t("Retirer ce candidat", "Remove this candidate"))
                    .debug_selector(move || format!("arena-band-remove-{ix}"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.edit_arena(|slots| if ix < slots.len() { slots.remove(ix); }, cx);
                    })),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[core::prelude::v1::test]
    fn the_rest_of_the_message_is_the_task() {
        assert_eq!(task("@arena ajoute un mode").as_deref(), Some("ajoute un mode"));
        assert_eq!(task("Ajoute un mode @arena\nvite").as_deref(), Some("Ajoute un mode vite"));
        assert_eq!(task("@arena").as_deref(), Some(""));
        for text in ["@arena.rs", "a@arena b", "src/@arenas", ""] {
            assert_eq!(task(text), None, "{text}");
        }
        assert!(offered("ar").is_some() && offered("").is_some() && offered("src").is_none());
    }

    #[core::prelude::v1::test]
    fn named_agents_take_the_places_in_order() {
        let all = [AgentKind::Claude, AgentKind::Codex];
        let mut draft = ArenaDraft::new(AgentKind::Claude, None, &all);
        assert_eq!(draft.slots[1].kind, AgentKind::Codex);
        assert_eq!(ArenaDraft::new(AgentKind::Codex, None, &all[1..]).slots[1].kind, AgentKind::Codex, "alone, it runs against itself");
        for model in ["a", "b", "c", "d"] {
            draft.name(ArenaSlot { kind: AgentKind::Cursor, model: Some(model.into()) });
        }
        let models: Vec<_> = draft.slots.iter().map(|s| s.model.clone().unwrap()).collect();
        assert_eq!(models, ["a", "b", "d"]);
    }
}
