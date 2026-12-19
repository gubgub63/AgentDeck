//! Colors and small style helpers specific to AgentDeck (on top of the component theme).

use agentdeck_core::AgentKind;
use gpui_kit::*;

use crate::session::Status;

pub fn agent_color(kind: AgentKind) -> Hsla {
    match kind {
        AgentKind::Claude => rgb(0xD97757).into(),
        AgentKind::Codex => rgb(0x4C9AFF).into(),
    }
}

pub fn agent_name(kind: AgentKind) -> &'static str {
    match kind {
        AgentKind::Claude => "Claude",
        AgentKind::Codex => "Codex",
    }
}

pub fn status_color(status: Status) -> Hsla {
    match status {
        Status::Empty | Status::Exited => rgb(0x6B7280).into(),
        Status::Starting | Status::Working => rgb(0x60A5FA).into(),
        Status::Idle => rgb(0x34D399).into(),
        Status::WaitingApproval => rgb(0xFBBF24).into(),
        Status::Error => rgb(0xF87171).into(),
    }
}

pub fn red() -> Hsla {
    rgb(0xF87171).into()
}

pub fn green() -> Hsla {
    rgb(0x34D399).into()
}
