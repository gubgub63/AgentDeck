//! Small reusable UI pieces: icons, agent marks, dots, icon buttons, segmented control.

mod controls;
mod dialog;

pub use controls::{badge, composer_action, composer_card, composer_idle, composer_text, icon_button, kbd, pill_button, progress_bar, segmented_text, stop_glyph, switch, to_latest, TextSegment};
pub use dialog::{
    backdrop, dialog_card, dialog_footer, dialog_header, floating, ghost_button, outline_button,
    primary_button, row_group,
};

use agentdeck_core::AgentKind;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::Icon;
use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme;

/// An icon of `icons.rs` by name (`"square-pen"`).
pub fn icon(name: &str) -> Icon {
    Icon::empty().path(format!("icons/{name}.svg"))
}

/// Mark of the company behind the agent.
pub fn agent_logo(kind: AgentKind, size: f32) -> AnyElement {
    icon(&format!("agent-{kind}")).flex_none().size(px(size)).text_color(theme::agent_mark(kind)).into_any_element()
}

/// Marks of the agents at work, one over the next, as many as `max`, then how many more. Each
/// provider shows before one shows twice.
pub fn agent_stack(all: &[AgentKind], max: usize, size: f32) -> Div {
    let mut kinds: Vec<AgentKind> = Vec::new();
    let mut again = Vec::new();
    for kind in all {
        if kinds.contains(kind) { again.push(*kind) } else { kinds.push(*kind) }
    }
    kinds.append(&mut again);
    let more = kinds.len().saturating_sub(max);
    let ring = move || {
        div()
            .flex_none()
            .size(px(size))
            .rounded_full()
            .h_flex()
            .items_center()
            .justify_center()
            .bg(theme::bg_raised())
            .border_1()
            .border_color(theme::border())
    };
    let over = px(-size * 0.28);
    div()
        .flex_none()
        .h_flex()
        .children(kinds.iter().take(max).enumerate().map(|(i, k)| ring().when(i > 0, |d| d.ml(over)).child(agent_logo(*k, size * 0.55))))
        .when(more > 0, |d| {
            d.child(ring().ml(over).text_size(px(size * 0.4)).text_color(theme::text_muted()).child(format!("+{more}")))
        })
}

/// Small colored dot.
pub fn dot(color: Hsla, size: f32) -> Div {
    div().flex_none().size(px(size)).rounded_full().bg(color)
}

/// Tooltip builder usable with `.tooltip(...)` on any stateful element.
pub fn tip(text: &'static str) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    move |window, cx| Tooltip::new(text).build(window, cx)
}
