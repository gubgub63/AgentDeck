//! French and English, side by side where the text is used: `t("Réglages", "Settings")`, or
//! `tr!("{n} fichiers", "{n} files")` for a formatted one.
//!
//! Text made once and kept (a job's reason, a blocked microphone) stays in French and goes
//! through [`relocalize`] when shown.

use std::sync::atomic::{AtomicU8, Ordering};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    #[default]
    Fr,
    En,
}

static CURRENT: AtomicU8 = AtomicU8::new(Language::Fr as u8);

#[cfg(test)]
thread_local! {
    /// Tests run side by side: each thread has its own language.
    static OVERRIDE: std::cell::Cell<Option<Language>> = const { std::cell::Cell::new(None) };
}

/// The language of the app. Read on every render: one atomic load.
pub fn language() -> Language {
    #[cfg(test)]
    if let Some(language) = OVERRIDE.get() {
        return language;
    }
    if CURRENT.load(Ordering::Relaxed) == Language::En as u8 { Language::En } else { Language::Fr }
}

/// Called by the settings, which own the choice.
pub fn set_language(language: Language) {
    #[cfg(test)]
    OVERRIDE.set(Some(language));
    #[cfg(not(test))]
    CURRENT.store(language as u8, Ordering::Relaxed);
}

pub fn is_en() -> bool {
    language() == Language::En
}

pub fn t(fr: &'static str, en: &'static str) -> &'static str {
    let text = if is_en() { en } else { fr };
    #[cfg(windows)]
    let text = native(text);
    text
}

/// Shortcuts are written the Mac way in the texts: each one is translated once, and kept.
#[cfg(windows)]
fn native(text: &'static str) -> &'static str {
    use std::sync::Mutex;
    static SEEN: Mutex<Option<std::collections::HashMap<&str, &str>>> = Mutex::new(None);
    if !text.contains(['⌘', '⇧', '⌥', '⌃']) {
        return text;
    }
    SEEN.lock().unwrap().get_or_insert_default().entry(text).or_insert_with(|| windows_keys(text).leak())
}

/// `⌘⇧D` and `⇧⌘D` read `Ctrl+Shift+D`.
#[cfg(any(windows, test))]
fn windows_keys(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let (mut control, mut alt, mut shift) = (false, false, false);
    for c in text.chars() {
        match c {
            '⌘' | '⌃' => control = true,
            '⌥' => alt = true,
            '⇧' => shift = true,
            c => {
                if control || alt || shift {
                    for (held, name) in [(control, "Ctrl+"), (alt, "Alt+"), (shift, "Shift+")] {
                        if held {
                            out.push_str(name);
                        }
                    }
                    (control, alt, shift) = (false, false, false);
                    match c {
                        '↵' => out.push_str("Enter"),
                        '⇥' => out.push_str("Tab"),
                        c => out.push(c),
                    }
                } else {
                    out.push(c);
                }
            }
        }
    }
    out
}

/// A chat the CLI no longer has, in both languages.
pub const CHAT_NOT_FOUND: (&str, &str) = if cfg!(windows) {
    (
        "Conversation introuvable sur ce PC. Démarre une nouvelle conversation pour continuer.",
        "This chat was not found on this PC. Start a new chat to continue.",
    )
} else {
    (
        "Conversation introuvable sur ce Mac. Démarre une nouvelle conversation pour continuer.",
        "This chat was not found on this Mac. Start a new chat to continue.",
    )
};

/// `format!` in the language of the app. Both texts take the same arguments.
macro_rules! tr {
    ($fr:literal, $en:literal $(, $($arg:tt)*)?) => {
        match $crate::i18n::language() {
            $crate::i18n::Language::Fr => format!($fr $(, $($arg)*)?),
            $crate::i18n::Language::En => format!($en $(, $($arg)*)?),
        }
    };
}

/// Texts that are kept somewhere before being shown, `{}` standing for what varies.
/// The French side is what the code (and the voice engine) produces.
const KEPT: &[(&str, &str)] = &[
    (agentdeck_core::worktree::DIRTY, "Your project has uncommitted changes. Commit them, then try again: nothing is lost here."),
    // Microphone, dictation and audio engine.
    (
        "La reconnaissance vocale est refusée. Autorise-la dans Réglages Système > Confidentialité et sécurité.",
        "Speech recognition is off. Allow it in System Settings > Privacy & Security.",
    ),
    (
        "Le micro n'est pas accessible. Autorise-le dans Réglages Système > Confidentialité et sécurité.",
        "The microphone is not available. Allow it in System Settings > Privacy & Security.",
    ),
    (
        "La reconnaissance vocale est indisponible. Vérifie ta connexion, puis réessaie.",
        "Speech recognition is unavailable. Check your connection, then try again.",
    ),
    ("La dictée a échoué : {}", "Dictation failed: {}"),
    (
        "Le micro ne donne aucun son. Vérifie l'entrée choisie dans Réglages Système > Son. Tu peux continuer par écrit.",
        "The microphone is silent. Check the input selected in System Settings > Sound. You can keep typing.",
    ),
    (
        "Accès au micro refusé. Active AgentDeck dans Réglages Système > Confidentialité et sécurité > Microphone.",
        "Microphone access denied. Turn on AgentDeck in System Settings > Privacy & Security > Microphone.",
    ),
    ("le moteur audio n'a pas démarré (micro indisponible ?)", "the audio engine did not start (microphone unavailable?)"),
    ("le moteur audio n'a pas démarré", "the audio engine did not start"),
    ("callbacks manquants", "missing callbacks"),
    ("chemin invalide", "invalid path"),
    ("fichier audio illisible : {}", "unreadable audio file: {}"),
    ("lecture impossible (code {})", "playback failed (code {})"),
    ("pas de moteur", "no audio engine"),
    ("Appel au modèle annulé.", "Model call cancelled."),
    // Speech synthesis.
    ("rien à dire", "nothing to say"),
    ("say a échoué", "say failed"),
    ("pas un fichier WAV", "not a WAV file"),
    ("WAV sans bloc fmt", "WAV without an fmt block"),
    ("WAV non pris en charge (PCM 16 bits mono ou stéréo)", "unsupported WAV (16-bit PCM, mono or stereo)"),
    ("WAV sans données", "WAV without data"),
    // Why a job of the Master was not merged, or failed.
    ("la vérification est désactivée dans les réglages", "verification is turned off in settings"),
    ("ce projet n'a pas de commande de vérification", "this project has no verification command"),
    ("conflit dans {}", "conflict in {}"),
    ("git a refusé la branche {} : {}", "git refused branch {}: {}"),
    ("git a refusé : {}", "git refused: {}"),
    ("un autre agent travaille dans ce dossier, je ne passe pas sur la branche {}", "another agent is working in this folder, I am not switching to branch {}"),
    ("la branche « {} » n'existe pas", "branch “{}” does not exist"),
    ("le dossier du projet a des modifications non enregistrées, je ne passe pas sur la branche {}", "the project folder has uncommitted changes, I am not switching to branch {}"),
    ("le dossier du projet a des modifications non enregistrées", "the project folder has uncommitted changes"),
    ("la branche {} est déjà ouverte dans {}", "branch {} is already checked out in {}"),
    ("la copie isolée n'a pas pu être créée ({})", "the isolated copy could not be created ({})"),
    ("l'agent n'a pas démarré", "the agent did not start"),
    ("la session s'est arrêtée", "the session stopped"),
    ("la branche du projet change sans arrêt", "the project branch keeps changing"),
    ("« {} » échoue encore", "“{}” still fails"),
    CHAT_NOT_FOUND,
    (
        "L'agent s'est arrêté (code {}). Renvoie ton message pour le relancer.",
        "The agent stopped (code {}). Send your message again to restart it.",
    ),
    (
        "L'agent a rencontré une erreur. Renvoie ton message pour réessayer.",
        "The agent ran into an error. Send your message again to retry.",
    ),
    (
        "L'agent a atteint son nombre maximal d'étapes. Envoie un message pour qu'il continue.",
        "The agent reached its maximum number of steps. Send a message so it keeps going.",
    ),
    // Arena.
    ("Choisis d'abord un projet dans la barre latérale.", "Pick a project in the sidebar first."),
    ("L'Arena a besoin d'un dépôt Git.", "Arena needs a Git repository."),
    ("Décris la tâche pour lancer.", "Describe the task to launch."),
    ("Choisis 2 ou 3 candidats.", "Pick 2 or 3 candidates."),
    ("Arena a besoin d'un dépôt Git : {}", "Arena needs a Git repository: {}"),
    ("Impossible de lancer l'Arena : {}", "Could not launch Arena: {}"),
    ("Conflit : {}", "Conflict: {}"),
    ("Le juge n'a pas tranché : compare les diffs et choisis.", "The judge did not decide: compare the diffs and pick one."),
    ("Sans résultat : {}", "No result: {}"),
    ("Reprise des idées interrompue : relis le diff de {}.", "Porting the ideas was interrupted: review the diff of {}."),
];

/// What `text` says, in the language of the app. Unknown text comes back as it is. Only for the
/// texts of the app: what a user, an agent or a command wrote is shown as written.
pub fn relocalize(text: &str) -> String {
    let en = is_en();
    for (fr, english) in KEPT {
        let (from, to) = if en { (fr, english) } else { (english, fr) };
        if let Some(holes) = fill(from, text) {
            let mut parts = to.split("{}");
            let mut out = parts.next().unwrap_or_default().to_string();
            for (hole, part) in holes.iter().zip(parts) {
                out.push_str(hole);
                out.push_str(part);
            }
            return out;
        }
    }
    text.to_string()
}

/// What fills the `{}` of `template` in `text`, when `text` follows it.
fn fill<'a>(template: &str, text: &'a str) -> Option<Vec<&'a str>> {
    let mut parts = template.split("{}");
    let mut rest = text.strip_prefix(parts.next()?)?;
    let mut holes = Vec::new();
    let mut parts = parts.peekable();
    while let Some(part) = parts.next() {
        let end = match (parts.peek(), part) {
            // The last part closes the text.
            (None, part) => rest.strip_suffix(part)?.len(),
            (Some(_), part) => rest.find(part)?,
        };
        holes.push(&rest[..end]);
        rest = &rest[end + part.len()..];
    }
    (!holes.is_empty() || rest.is_empty()).then_some(holes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_read_the_windows_way() {
        assert_eq!(windows_keys("Modifications  ⌘⇧D"), "Modifications  Ctrl+Shift+D");
        assert_eq!(windows_keys("⇧⌘N, ⌘, réglages, ⌘1–⌘4"), "Ctrl+Shift+N, Ctrl+, réglages, Ctrl+1–Ctrl+4");
        assert_eq!(windows_keys("⇧↵ ⇧⇥"), "Shift+Enter Shift+Tab");
    }

    #[test]
    fn a_switch_changes_labels() {
        assert_eq!((language(), t("Réglages", "Settings")), (Language::Fr, "Réglages"));
        set_language(Language::En);
        let n = 2;
        assert_eq!((t("Réglages", "Settings"), tr!("{n} fichiers", "{n} files")), ("Settings", "2 files".to_string()));
        set_language(Language::Fr);
        assert_eq!(tr!("{n} fichiers", "{n} files"), "2 fichiers");
    }

    #[test]
    fn kept_text_follows_the_language() {
        let fr = "git a refusé la branche dev : boom";
        assert_eq!(relocalize(fr), fr);
        set_language(Language::En);
        assert_eq!(relocalize(fr), "git refused branch dev: boom");
        assert_eq!(relocalize("« cargo test » échoue encore"), "“cargo test” still fails");
        assert_eq!(relocalize("pas de moteur"), "no audio engine");
        assert_eq!(relocalize("something an agent said"), "something an agent said");
    }

    /// Every template keeps what varies, on both sides.
    #[test]
    fn kept_templates_match() {
        for (fr, en) in KEPT {
            assert_eq!(fr.matches("{}").count(), en.matches("{}").count(), "{fr}");
        }
    }
}
