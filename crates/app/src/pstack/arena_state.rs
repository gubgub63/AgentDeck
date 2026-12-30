//! Pure Arena state: candidate count, letters and launch validation.

use crate::i18n::t;
use agentdeck_core::arena::Winner;

pub const MIN_CANDIDATES: usize = 2;
pub const MAX_CANDIDATES: usize = 3;
/// Wide enough for the Interrogate subtitle to wrap instead of clipping.
pub const INTERROGATE_MODAL_MAX_W: f32 = 520.0;
pub const INTERROGATE_SUBTITLE: &str =
    "Un agent neuf relit ce diff. Tu peux modifier la consigne avant l'envoi.";

pub fn clamp_candidate_count(n: usize) -> usize {
    n.clamp(MIN_CANDIDATES, MAX_CANDIDATES)
}

/// Why a candidate won without a judge. Shown through `t`.
pub const ONLY_FINISHER: &str = "Seul candidat arrivé au bout.";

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

/// Why Launch Arena is blocked. `None` means the run may start.
pub fn launch_blocked_reason(prompt: &str, has_project: bool, is_git: bool) -> Option<&'static str> {
    if !has_project {
        return Some(t("Choisis d'abord un projet dans la barre latérale.", "Pick a project in the sidebar first."));
    }
    if !is_git {
        return Some(t("L'Arena a besoin d'un dépôt Git.", "Arena needs a Git repository."));
    }
    if prompt.trim().is_empty() {
        return Some(t("Décris la tâche pour lancer.", "Describe the task to launch."));
    }
    None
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
    fn launch_needs_a_project_git_and_a_task() {
        assert_eq!(launch_blocked_reason("fix parser", false, true), Some("Choisis d'abord un projet dans la barre latérale."));
        assert_eq!(launch_blocked_reason("fix parser", true, false), Some("L'Arena a besoin d'un dépôt Git."));
        assert_eq!(launch_blocked_reason("   ", true, true), Some("Décris la tâche pour lancer."));
        assert_eq!(launch_blocked_reason("fix parser", true, true), None);
    }

    #[test]
    fn candidates_have_letters() {
        assert_eq!((candidate_label(0), candidate_label(2)), ("A", "C"));
        assert_eq!(winner_for(1), Some(Winner::B));
        assert_eq!(winner_for(3), None);
    }

    #[test]
    fn interrogate_modal_is_wide_enough_for_the_full_subtitle() {
        const { assert!(INTERROGATE_MODAL_MAX_W >= 480.0) };
        assert_eq!(
            INTERROGATE_SUBTITLE,
            "Un agent neuf relit ce diff. Tu peux modifier la consigne avant l'envoi."
        );
        assert!(!INTERROGATE_SUBTITLE.contains('…'));
        assert!(INTERROGATE_SUBTITLE.ends_with("envoi."));
    }
}
