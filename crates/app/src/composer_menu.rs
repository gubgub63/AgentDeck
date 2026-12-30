//! The composer's model and permission menus: which overlay is open and the four permission
//! choices (icon, label, hint) shown in the permission menu.

use crate::i18n::is_en;
use agentdeck_core::PermissionLevel;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ComposerOverlay {
    #[default]
    Closed,
    Model,
    Permission,
}

pub(crate) struct PermissionChoice {
    pub level: PermissionLevel,
    pub icon: &'static str,
    pub label: &'static str,
    pub hint: &'static str,
}

const CHOICES: [PermissionChoice; 4] = [
    PermissionChoice {
        level: PermissionLevel::Ask,
        icon: "hand",
        label: "Demander",
        hint: "Tu valides chaque action",
    },
    PermissionChoice {
        level: PermissionLevel::AcceptEdits,
        icon: "pencil",
        label: "Édition auto",
        hint: "Les commandes restent à valider",
    },
    PermissionChoice {
        level: PermissionLevel::Plan,
        icon: "list-checks",
        label: "Plan",
        hint: "Propose un plan, ne modifie rien",
    },
    PermissionChoice {
        level: PermissionLevel::AllowAll,
        icon: "zap",
        label: "Tout autoriser",
        hint: "Fichiers et commandes, sans demander",
    },
];

const CHOICES_EN: [PermissionChoice; 4] = [
    PermissionChoice {
        level: PermissionLevel::Ask,
        icon: "hand",
        label: "Ask",
        hint: "You approve every action",
    },
    PermissionChoice {
        level: PermissionLevel::AcceptEdits,
        icon: "pencil",
        label: "Auto edit",
        hint: "Commands still need approval",
    },
    PermissionChoice {
        level: PermissionLevel::Plan,
        icon: "list-checks",
        label: "Plan",
        hint: "Suggests a plan, changes nothing",
    },
    PermissionChoice {
        level: PermissionLevel::AllowAll,
        icon: "zap",
        label: "Allow all",
        hint: "Files and commands, without asking",
    },
];

pub(crate) fn permission_choices() -> &'static [PermissionChoice] {
    if is_en() { &CHOICES_EN } else { &CHOICES }
}

pub(crate) fn permission_choice(level: PermissionLevel) -> &'static PermissionChoice {
    let choices = permission_choices();
    choices.iter().find(|choice| choice.level == level).unwrap_or(&choices[0])
}

pub(crate) fn toggle_overlay(current: ComposerOverlay, target: ComposerOverlay) -> ComposerOverlay {
    if current == target {
        ComposerOverlay::Closed
    } else {
        target
    }
}

pub(crate) fn overlay_after_escape(current: ComposerOverlay) -> Option<ComposerOverlay> {
    match current {
        ComposerOverlay::Closed => None,
        _ => Some(ComposerOverlay::Closed),
    }
}

pub(crate) fn overlay_after_outside_click(current: ComposerOverlay) -> ComposerOverlay {
    match current {
        ComposerOverlay::Closed | ComposerOverlay::Model | ComposerOverlay::Permission => {
            ComposerOverlay::Closed
        }
    }
}

pub(crate) fn choose_permission(level: PermissionLevel) -> (PermissionLevel, ComposerOverlay) {
    (level, ComposerOverlay::Closed)
}

pub(crate) fn shift_tab_cycles(current: ComposerOverlay) -> bool {
    current == ComposerOverlay::Closed
}

pub(crate) fn next_permission(level: PermissionLevel) -> PermissionLevel {
    match level {
        PermissionLevel::Ask => PermissionLevel::AcceptEdits,
        PermissionLevel::AcceptEdits => PermissionLevel::Plan,
        PermissionLevel::Plan => PermissionLevel::AllowAll,
        PermissionLevel::AllowAll => PermissionLevel::Ask,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_permission_selects_level_and_closes_menu() {
        for level in [
            PermissionLevel::Ask,
            PermissionLevel::AcceptEdits,
            PermissionLevel::Plan,
            PermissionLevel::AllowAll,
        ] {
            let (chosen, overlay) = choose_permission(level);
            assert_eq!(chosen, level);
            assert_eq!(overlay, ComposerOverlay::Closed);
        }
    }

    #[test]
    fn model_and_permission_menus_exclude_each_other() {
        let model = toggle_overlay(ComposerOverlay::Closed, ComposerOverlay::Model);
        assert_eq!(model, ComposerOverlay::Model);
        let permission = toggle_overlay(model, ComposerOverlay::Permission);
        assert_eq!(permission, ComposerOverlay::Permission);
        let model_again = toggle_overlay(permission, ComposerOverlay::Model);
        assert_eq!(model_again, ComposerOverlay::Model);
        assert_eq!(
            toggle_overlay(model_again, ComposerOverlay::Model),
            ComposerOverlay::Closed
        );
    }

    #[test]
    fn escape_closes_composer_menu() {
        assert_eq!(
            overlay_after_escape(ComposerOverlay::Model),
            Some(ComposerOverlay::Closed)
        );
        assert_eq!(
            overlay_after_escape(ComposerOverlay::Permission),
            Some(ComposerOverlay::Closed)
        );
        assert_eq!(overlay_after_escape(ComposerOverlay::Closed), None);
    }

    #[test]
    fn outside_click_closes_composer_menu() {
        assert_eq!(
            overlay_after_outside_click(ComposerOverlay::Model),
            ComposerOverlay::Closed
        );
        assert_eq!(
            overlay_after_outside_click(ComposerOverlay::Permission),
            ComposerOverlay::Closed
        );
        assert_eq!(
            overlay_after_outside_click(ComposerOverlay::Closed),
            ComposerOverlay::Closed
        );
    }

    #[test]
    fn shift_tab_cycles_permission_only_while_menu_closed() {
        assert!(shift_tab_cycles(ComposerOverlay::Closed));
        assert!(!shift_tab_cycles(ComposerOverlay::Model));
        assert!(!shift_tab_cycles(ComposerOverlay::Permission));
        assert_eq!(
            next_permission(PermissionLevel::Ask),
            PermissionLevel::AcceptEdits
        );
        assert_eq!(
            next_permission(PermissionLevel::AcceptEdits),
            PermissionLevel::Plan
        );
        assert_eq!(
            next_permission(PermissionLevel::Plan),
            PermissionLevel::AllowAll
        );
        assert_eq!(
            next_permission(PermissionLevel::AllowAll),
            PermissionLevel::Ask
        );
        assert_eq!(permission_choices().len(), 4);
        let allow_all = permission_choice(PermissionLevel::AllowAll);
        assert_eq!(allow_all.label, "Tout autoriser");
        assert_eq!(allow_all.icon, "zap");
    }
}
