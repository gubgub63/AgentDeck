//! Pure Arena modal state: candidate count, launch validation, and dismissal.

use crate::i18n::t;
use agentdeck_core::arena::Winner;
use agentdeck_core::AgentKind;

pub const MIN_CANDIDATES: usize = 2;
pub const MAX_CANDIDATES: usize = 3;
/// Wide enough for the Interrogate subtitle to wrap instead of clipping.
pub const INTERROGATE_MODAL_MAX_W: f32 = 520.0;
pub const INTERROGATE_SUBTITLE: &str =
    "Un agent neuf relit ce diff. Tu peux modifier la consigne avant l'envoi.";

/// Why a candidate won without a judge. Shown through `t`.
pub const ONLY_FINISHER: &str = "Seul candidat arrivé au bout.";

/// Whether the Arena sheet is closed, collecting a task, or reviewing a live run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArenaModalPhase {
    Closed,
    Setup,
    Live,
}

pub fn clamp_candidate_count(n: usize) -> usize {
    n.clamp(MIN_CANDIDATES, MAX_CANDIDATES)
}

pub fn candidate_label(ix: usize) -> &'static str {
    match ix {
        0 => "A",
        1 => "B",
        2 => "C",
        _ => "?",
    }
}

pub fn winner_for(ix: usize) -> Option<Winner> {
    Winner::from_index(ix)
}

pub fn modal_phase(open: bool, live: bool) -> ArenaModalPhase {
    match (open, live) {
        (false, _) => ArenaModalPhase::Closed,
        (true, false) => ArenaModalPhase::Setup,
        (true, true) => ArenaModalPhase::Live,
    }
}

/// Why Launch Arena is blocked. `None` means the run may start.
pub fn launch_blocked_reason(prompt: &str, has_project: bool, is_git: bool, candidate_count: usize) -> Option<&'static str> {
    if !has_project {
        return Some(t("Choisis d'abord un projet dans la barre latérale.", "Pick a project in the sidebar first."));
    }
    if !is_git {
        return Some(t("L'Arena a besoin d'un dépôt Git.", "Arena needs a Git repository."));
    }
    if prompt.trim().is_empty() {
        return Some(t("Décris la tâche pour lancer.", "Describe the task to launch."));
    }
    if !(MIN_CANDIDATES..=MAX_CANDIDATES).contains(&candidate_count) {
        return Some(t("Choisis 2 ou 3 candidats.", "Pick 2 or 3 candidates."));
    }
    None
}

pub fn can_launch(prompt: &str, has_project: bool, is_git: bool, candidate_count: usize) -> bool {
    launch_blocked_reason(prompt, has_project, is_git, candidate_count).is_none()
}

pub fn escape_closes_modal(open: bool) -> bool {
    open
}

pub fn outside_click_closes_modal(open: bool) -> bool {
    open
}

pub fn secondary_cli_available(installed: &[AgentKind]) -> bool {
    installed.len() > 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidate_count_clamps_to_two_or_three() {
        assert_eq!(clamp_candidate_count(0), 2);
        assert_eq!(clamp_candidate_count(1), 2);
        assert_eq!(clamp_candidate_count(2), 2);
        assert_eq!(clamp_candidate_count(3), 3);
        assert_eq!(clamp_candidate_count(9), 3);
    }

    #[test]
    fn launch_validation_requires_project_git_prompt_and_count() {
        assert_eq!(launch_blocked_reason("fix parser", false, true, 2), Some("Choisis d'abord un projet dans la barre latérale."));
        assert_eq!(launch_blocked_reason("fix parser", true, false, 2), Some("L'Arena a besoin d'un dépôt Git."));
        assert_eq!(
            launch_blocked_reason("   ", true, true, 2),
            Some("Décris la tâche pour lancer.")
        );
        assert_eq!(launch_blocked_reason("fix parser", true, true, 1), Some("Choisis 2 ou 3 candidats."));
        assert!(can_launch("fix parser", true, true, 2));
        assert!(can_launch("fix parser", true, true, 3));
        assert!(!can_launch("", true, true, 2));
    }

    #[test]
    fn escape_and_outside_click_dismiss_only_when_open() {
        assert!(escape_closes_modal(true));
        assert!(!escape_closes_modal(false));
        assert!(outside_click_closes_modal(true));
        assert!(!outside_click_closes_modal(false));
    }

    #[test]
    fn modal_phase_tracks_open_and_live_run() {
        assert_eq!(modal_phase(false, false), ArenaModalPhase::Closed);
        assert_eq!(modal_phase(false, true), ArenaModalPhase::Closed);
        assert_eq!(modal_phase(true, false), ArenaModalPhase::Setup);
        assert_eq!(modal_phase(true, true), ArenaModalPhase::Live);
    }

    #[test]
    fn secondary_cli_is_optional_and_off_until_two_backends_exist() {
        assert!(!secondary_cli_available(&[AgentKind::Claude]));
        assert!(!secondary_cli_available(&[AgentKind::Codex]));
        assert!(secondary_cli_available(&[AgentKind::Claude, AgentKind::Codex]));
        assert_eq!(candidate_label(0), "A");
        assert_eq!(candidate_label(2), "C");
        assert_eq!(winner_for(1), Some(Winner::B));
        assert_eq!(winner_for(3), None);
    }

    #[test]
    fn interrogate_modal_is_wide_enough_for_the_full_subtitle() {
        assert!(INTERROGATE_MODAL_MAX_W >= 480.0);
        assert_eq!(
            INTERROGATE_SUBTITLE,
            "Un agent neuf relit ce diff. Tu peux modifier la consigne avant l'envoi."
        );
        assert!(!INTERROGATE_SUBTITLE.contains('…'));
        assert!(INTERROGATE_SUBTITLE.ends_with("envoi."));
    }
}
