//! Slash commands: catalog, autocomplete merge and routing. No GPUI, so tests stay cheap.
//!
//! Three families:
//! - AgentDeck natives (`/login`, `/usage`, `/model`...) run locally and never reach the CLI.
//! - Headless CLI commands (`/compact`, `/review`...) and dynamic ones (custom commands,
//!   skills, MCP prompts) are forwarded to the CLI.
//! - Interactive TUI-only commands (`/vim`, `/config`...) are hidden and answered locally.

use agentdeck_core::{AgentKind, CompletionItem, CompletionKind};

use crate::completion::prefix_of;

/// A command AgentDeck runs itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeCommand {
    Login,
    Logout,
    Usage,
    Status,
    /// `/clear` and `/new`.
    NewChat,
    /// `/model [name]`.
    Model(Option<String>),
    /// `/permissions [ask|auto-edit|plan]`.
    Permissions(Option<String>),
    Plan,
    /// `/settings` and `/theme`.
    Settings,
    Diff,
    Help,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlashRoute {
    /// Plain text (or a path such as `/tmp/a.txt`): send as is.
    NotSlash,
    Native(NativeCommand),
    /// TUI-only command: never sent, `hint` explains the AgentDeck equivalent.
    UnsupportedInteractive { command: String, hint: String },
    /// Headless, custom, skill or MCP command: send verbatim.
    ForwardToCli,
}

/// Natives: (name, argument hint, description).
const NATIVES: [(&str, Option<&str>, &str); 13] = [
    ("login", None, "Se connecter au compte de l'agent (navigateur)"),
    ("logout", None, "Se déconnecter du compte de l'agent"),
    ("usage", None, "Afficher les quotas d'abonnement (5h, 7d)"),
    ("status", None, "Agent, connexion, modèle, permission, session et dossier"),
    ("clear", None, "Nouvelle conversation vierge"),
    ("new", None, "Nouvelle conversation vierge"),
    ("model", Some("[nom]"), "Changer de modèle"),
    ("permissions", Some("[ask|auto-edit|plan]"), "Changer le mode de permission"),
    ("plan", None, "Passer en mode Plan"),
    ("settings", None, "Ouvrir les Réglages"),
    ("theme", None, "Ouvrir les Réglages"),
    ("diff", None, "Afficher ou masquer le panneau Changes"),
    ("help", None, "Lister les commandes disponibles"),
];

/// Headless commands the Claude CLI runs in `-p` mode.
const CLAUDE_CLI: [(&str, Option<&str>, &str); 8] = [
    ("compact", Some("[instructions]"), "Résumer l'historique pour libérer du contexte"),
    ("init", None, "Créer un CLAUDE.md pour ce projet"),
    ("review", None, "Relire les changements"),
    ("security-review", None, "Revue de sécurité des changements"),
    ("simplify", None, "Simplifier le code modifié"),
    ("context", None, "Afficher l'usage du contexte"),
    ("cost", None, "Coût de la session"),
    ("btw", Some("<question>"), "Question rapide sans interrompre"),
];

/// Headless commands Codex maps to dedicated `app-server` RPCs.
const CODEX_CLI: [(&str, Option<&str>, &str); 2] = [
    ("compact", None, "Résumer l'historique pour libérer du contexte"),
    ("review", Some("[instructions]"), "Relire les changements non commités"),
];

/// Interactive terminal-only commands: never listed, never sent.
const TUI_ONLY: [&str; 33] = [
    "vim",
    "terminal-setup",
    "keybindings",
    "statusline",
    "ide",
    "chrome",
    "desktop",
    "mobile",
    "ios",
    "android",
    "voice",
    "config",
    "resume",
    "fork",
    "rewind",
    "undo",
    "teleport",
    "remote-control",
    "doctor",
    "bug",
    "feedback",
    "upgrade",
    "hooks",
    "agents",
    "mcp",
    "memory",
    "add-dir",
    "sandbox",
    "copy",
    "export",
    "fast",
    "quit",
    "exit",
];

fn agent_name(kind: AgentKind) -> &'static str {
    match kind {
        AgentKind::Claude => "Claude Code",
        AgentKind::Codex => "Codex",
    }
}

fn cli_commands(kind: AgentKind) -> &'static [(&'static str, Option<&'static str>, &'static str)] {
    match kind {
        AgentKind::Claude => &CLAUDE_CLI,
        AgentKind::Codex => &CODEX_CLI,
    }
}

fn is_tui_only(name: &str) -> bool {
    TUI_ONLY.contains(&name)
}

/// French hint for a TUI-only command, pointing at the AgentDeck equivalent when there is one.
fn tui_hint(name: &str, kind: AgentKind) -> String {
    let specific = match name {
        "voice" => Some("Pour dicter, utilisez le bouton micro du composer."),
        "config" => Some("Ouvrez les Réglages avec /settings ou ⌘,."),
        "resume" => Some("Reprenez une conversation depuis la liste latérale ou la palette ⌘K."),
        "quit" | "exit" => Some("Quittez AgentDeck avec ⌘Q."),
        "vim" => Some("Le mode Vim n'existe que dans le terminal ; le composer AgentDeck reste un éditeur standard."),
        "terminal-setup" => Some("Rien à configurer : Entrée envoie, Maj+Entrée insère une ligne."),
        "keybindings" => {
            Some("Raccourcis AgentDeck : ⌘K palette, ⌘N Claude, ⇧⌘N Codex, ⌘/ modèle, ⌘. effort, ⌘, réglages, ⇧⌘D changes.")
        }
        "statusline" => Some("Les quotas sont affichés en bas de la barre latérale (/usage pour le détail)."),
        "ide" => Some("Les fichiers modifiés sont dans le panneau Changes (/diff ou ⇧⌘D)."),
        "mcp" => Some("Les serveurs MCP et leur statut sont listés dans le menu / du composer."),
        "doctor" => Some("Lancez le diagnostic dans un terminal, ou tapez !claude doctor ici."),
        _ => None,
    };
    let lead = format!("/{name} n'est disponible que dans le terminal interactif {}.", agent_name(kind));
    match specific {
        Some(s) => format!("{lead} {s}"),
        None => format!("{lead} AgentDeck ne l'envoie pas au CLI."),
    }
}

fn item(name: &str, hint: Option<&str>, desc: &str) -> CompletionItem {
    CompletionItem {
        kind: CompletionKind::Command,
        name: name.into(),
        description: desc.into(),
        argument_hint: hint.map(Into::into),
        insert: format!("/{name} "),
        status: None,
    }
}

/// Autocomplete list: AgentDeck natives and supported headless commands first, then the
/// backend items (skills, custom commands, MCP...), deduplicated by name with the native
/// definition winning, TUI-only commands removed. Works before the CLI answered (`None`).
pub fn merge_completions(kind: AgentKind, backend: Option<&[CompletionItem]>) -> Vec<CompletionItem> {
    let mut out: Vec<CompletionItem> = NATIVES.iter().map(|(n, h, d)| item(n, *h, d)).collect();
    for (n, h, d) in cli_commands(kind) {
        if !out.iter().any(|i| i.name == *n) {
            out.push(item(n, *h, d));
        }
    }
    for it in backend.unwrap_or_default() {
        let slash = prefix_of(it) == '/';
        let name = it.name.to_lowercase();
        if slash && it.kind == CompletionKind::Command && is_tui_only(&name) {
            continue;
        }
        if slash && out.iter().any(|o| prefix_of(o) == '/' && o.name.eq_ignore_ascii_case(&it.name)) {
            continue;
        }
        out.push(it.clone());
    }
    out
}

/// Where the composer text goes. Only the first word decides; paths (`/tmp/a.txt`) are text.
pub fn parse_slash_command(text: &str, kind: AgentKind) -> SlashRoute {
    let trimmed = text.trim();
    let Some(rest) = trimmed.strip_prefix('/') else { return SlashRoute::NotSlash };
    let (word, args) = match rest.find(char::is_whitespace) {
        Some(i) => (&rest[..i], rest[i..].trim()),
        None => (rest, ""),
    };
    if word.is_empty() || word.contains('/') {
        return SlashRoute::NotSlash;
    }
    let name = word.to_lowercase();
    let arg = (!args.is_empty()).then(|| args.to_string());
    let native = match name.as_str() {
        "login" => Some(NativeCommand::Login),
        "logout" => Some(NativeCommand::Logout),
        "usage" => Some(NativeCommand::Usage),
        "status" => Some(NativeCommand::Status),
        "clear" | "new" => Some(NativeCommand::NewChat),
        "model" => Some(NativeCommand::Model(arg)),
        "permissions" => Some(NativeCommand::Permissions(arg.map(|a| a.to_lowercase()))),
        "plan" => Some(NativeCommand::Plan),
        "settings" | "theme" => Some(NativeCommand::Settings),
        "diff" => Some(NativeCommand::Diff),
        "help" => Some(NativeCommand::Help),
        _ => None,
    };
    if let Some(cmd) = native {
        return SlashRoute::Native(cmd);
    }
    if is_tui_only(&name) {
        return SlashRoute::UnsupportedInteractive { hint: tui_hint(&name, kind), command: name };
    }
    // Claude headless commands Codex has no equivalent for: answer locally, spend no token.
    let claude_only = CLAUDE_CLI.iter().any(|(n, ..)| *n == name) && !cli_commands(kind).iter().any(|(n, ..)| *n == name);
    if claude_only {
        return SlashRoute::UnsupportedInteractive {
            hint: format!("/{name} n'existe pas dans {}. AgentDeck ne l'envoie pas au CLI.", agent_name(kind)),
            command: name,
        };
    }
    SlashRoute::ForwardToCli
}

/// `/permissions` argument to a level (`None` when unknown).
pub fn permission_arg(arg: &str) -> Option<agentdeck_core::PermissionLevel> {
    use agentdeck_core::PermissionLevel::*;
    match arg.trim().to_lowercase().as_str() {
        "ask" | "default" => Some(Ask),
        "auto-edit" | "autoedit" | "auto" | "accept-edits" | "acceptedits" => Some(AcceptEdits),
        "plan" => Some(Plan),
        _ => None,
    }
}

/// `/help` text: natives, then the CLI commands of `kind`.
pub fn help_text(kind: AgentKind, backend: Option<&[CompletionItem]>) -> String {
    let natives: Vec<String> = NATIVES.iter().map(|(n, ..)| format!("/{n}")).collect();
    let cli: Vec<String> = merge_completions(kind, backend)
        .into_iter()
        .filter(|i| prefix_of(i) == '/' && i.kind != CompletionKind::McpServer && !NATIVES.iter().any(|(n, ..)| *n == i.name))
        .map(|i| format!("/{}", i.name))
        .collect();
    format!("AgentDeck : {}  ·  {} : {}", natives.join(" "), agent_name(kind), cli.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KINDS: [AgentKind; 2] = [AgentKind::Claude, AgentKind::Codex];

    fn names(items: &[CompletionItem]) -> Vec<String> {
        items.iter().map(|i| i.name.clone()).collect()
    }

    fn backend(kind: CompletionKind, name: &str, desc: &str, insert: &str) -> CompletionItem {
        CompletionItem { kind, name: name.into(), description: desc.into(), argument_hint: None, insert: insert.into(), status: None }
    }

    #[test]
    fn builtin_completions_include_login_and_usage_for_claude_and_codex() {
        for kind in KINDS {
            let n = names(&merge_completions(kind, None));
            for want in ["login", "usage", "status", "clear", "model", "permissions", "help"] {
                assert!(n.iter().any(|x| x == want), "{kind}: /{want} missing in {n:?}");
            }
        }
    }

    #[test]
    fn merge_completions_filters_unsupported_tui_commands_and_deduplicates() {
        let from_init = vec![
            backend(CompletionKind::Command, "vim", "Toggle vim mode", "/vim "),
            backend(CompletionKind::Command, "terminal-setup", "Setup", "/terminal-setup "),
            backend(CompletionKind::Command, "ide", "IDE", "/ide "),
            backend(CompletionKind::Command, "usage", "CLI usage", "/usage "),
            backend(CompletionKind::Command, "login", "CLI login", "/login "),
            backend(CompletionKind::Skill, "my-custom-skill", "Mine", "/my-custom-skill "),
            backend(CompletionKind::McpPrompt, "mcp__github__create_issue", "Issue", "/mcp__github__create_issue "),
        ];
        let merged = merge_completions(AgentKind::Claude, Some(&from_init));
        let n = names(&merged);
        for gone in ["vim", "terminal-setup", "ide"] {
            assert!(!n.iter().any(|x| x == gone), "/{gone} should be filtered: {n:?}");
        }
        for dup in ["usage", "login"] {
            let hits: Vec<_> = merged.iter().filter(|i| i.name == dup).collect();
            assert_eq!(hits.len(), 1, "/{dup} duplicated");
            assert_ne!(hits[0].description, if dup == "usage" { "CLI usage" } else { "CLI login" });
        }
        assert!(n.iter().any(|x| x == "my-custom-skill"));
        assert!(n.iter().any(|x| x == "mcp__github__create_issue"));
    }

    #[test]
    fn parse_slash_command_routes_native_commands_locally() {
        use NativeCommand::*;
        let cases = [
            ("/login", Login),
            ("  /LOGIN  ", Login),
            ("/logout", Logout),
            ("/usage", Usage),
            ("/Usage", Usage),
            ("/status", Status),
            ("/clear", NewChat),
            ("/new", NewChat),
            ("/model opus", Model(Some("opus".into()))),
            ("/model", Model(None)),
            ("/permissions plan", Permissions(Some("plan".into()))),
            ("/plan", Plan),
            ("/settings", Settings),
            ("/theme", Settings),
            ("/diff", Diff),
            ("/help", Help),
        ];
        for kind in KINDS {
            for (text, want) in &cases {
                assert_eq!(parse_slash_command(text, kind), SlashRoute::Native(want.clone()), "{kind}: {text}");
            }
        }
    }

    #[test]
    fn parse_slash_command_blocks_unsupported_tui_commands_with_hint() {
        for kind in KINDS {
            for text in ["/vim", "/voice", "/config", "/resume", "/terminal-setup"] {
                match parse_slash_command(text, kind) {
                    SlashRoute::UnsupportedInteractive { command, hint } => {
                        assert_eq!(format!("/{command}"), text);
                        assert!(hint.contains(text) && hint.len() > text.len() + 20, "weak hint: {hint}");
                    }
                    other => panic!("{kind}: {text} -> {other:?}"),
                }
            }
        }
        let SlashRoute::UnsupportedInteractive { hint, .. } = parse_slash_command("/voice", AgentKind::Claude) else { unreachable!() };
        assert!(hint.contains("micro"));
        let SlashRoute::UnsupportedInteractive { hint, .. } = parse_slash_command("/config", AgentKind::Codex) else { unreachable!() };
        assert!(hint.contains("Réglages"));
    }

    #[test]
    fn parse_slash_command_forwards_supported_cli_and_custom_commands() {
        for kind in KINDS {
            for text in ["/compact focus on tests", "/mcp__github__create_issue", "/my-custom-skill"] {
                assert_eq!(parse_slash_command(text, kind), SlashRoute::ForwardToCli, "{kind}: {text}");
            }
        }
        assert_eq!(parse_slash_command("/review", AgentKind::Codex), SlashRoute::ForwardToCli);
        assert_eq!(parse_slash_command("/init", AgentKind::Claude), SlashRoute::ForwardToCli);
    }

    #[test]
    fn filesystem_paths_are_not_treated_as_slash_commands() {
        for kind in KINDS {
            for text in ["/Users/enzo/project", "/tmp/a.txt", "hello /usage", "/"] {
                assert_eq!(parse_slash_command(text, kind), SlashRoute::NotSlash, "{kind}: {text}");
            }
        }
    }
}
