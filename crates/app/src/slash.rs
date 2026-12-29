//! Slash commands: catalog, autocomplete merge and routing. No GPUI, so tests stay cheap.
//!
//! Three families:
//! - AgentDeck natives (`/login`, `/usage`, `/model`...) run locally and never reach the CLI.
//! - Headless CLI commands (`/compact`, `/review`...) and dynamic ones (custom commands,
//!   skills, MCP prompts) are forwarded to the CLI.
//! - Interactive TUI-only commands (`/vim`, `/config`...) are hidden and answered locally.

use crate::i18n::t;
use std::path::Path;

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
    /// `/permissions [ask|auto-edit|plan|allow-all]`.
    Permissions(Option<String>),
    /// `/plan [message]`: Plan mode, then send the message if there is one.
    Plan(Option<String>),
    /// `/allow-all`: edits and commands without asking.
    AllowAll,
    /// `/auto-edit`: file edits without asking.
    AutoEdit,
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
const NATIVES: [(&str, Option<&str>, &str); 15] = [
    ("login", None, "Se connecter au compte de l'agent (navigateur)"),
    ("logout", None, "Se déconnecter du compte de l'agent"),
    ("usage", None, "Afficher les quotas d'abonnement (5h, 7d)"),
    ("status", None, "Agent, connexion, modèle, permission, session et dossier"),
    ("clear", None, "Nouvelle conversation vierge"),
    ("new", None, "Nouvelle conversation vierge"),
    ("model", Some("[nom]"), "Changer de modèle"),
    ("permissions", Some("[ask|auto-edit|plan|allow-all]"), "Changer le mode de permission"),
    ("plan", Some("[message]"), "Passer en mode Plan, puis envoyer le message"),
    ("allow-all", None, "Tout autoriser sans confirmation (éditions et commandes)"),
    ("auto-edit", None, "Autoriser automatiquement les éditions de fichiers"),
    ("settings", None, "Ouvrir les Réglages"),
    ("theme", None, "Ouvrir les Réglages"),
    ("diff", None, "Afficher ou masquer le panneau Modifications"),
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
        AgentKind::Cursor => "Cursor",
        AgentKind::Copilot => "Copilot",
    }
}

fn cli_commands(kind: AgentKind) -> &'static [(&'static str, Option<&'static str>, &'static str)] {
    match kind {
        AgentKind::Claude => &CLAUDE_CLI,
        AgentKind::Codex => &CODEX_CLI,
        // They tell theirs once started.
        AgentKind::Cursor | AgentKind::Copilot => &[],
    }
}

fn is_tui_only(name: &str) -> bool {
    TUI_ONLY.contains(&name)
}

/// French hint for a TUI-only command, pointing at the AgentDeck equivalent when there is one.
fn tui_hint(name: &str, kind: AgentKind) -> String {
    let specific = match name {
        "voice" => Some(t("Pour dicter, utilisez le bouton micro du composer.", "To dictate, use the mic button in the composer.")),
        "config" => Some(t("Ouvrez les Réglages avec /settings ou ⌘,.", "Open Settings with /settings or ⌘,.")),
        "resume" => Some(t("Reprenez une conversation depuis la liste latérale ou la palette ⌘K.", "Resume a chat from the sidebar or the ⌘K palette.")),
        "quit" | "exit" => Some(t("Quittez AgentDeck avec ⌘Q.", "Quit AgentDeck with ⌘Q.")),
        "vim" => Some(t("Le mode Vim n'existe que dans le terminal ; le composer AgentDeck reste un éditeur standard.", "Vim mode only exists in the terminal; the AgentDeck composer is a standard editor.")),
        "terminal-setup" => Some(t("Rien à configurer : Entrée envoie, Maj+Entrée insère une ligne.", "Nothing to set up: Enter sends, Shift+Enter adds a line.")),
        "keybindings" => {
            Some(t("Raccourcis AgentDeck : ⌘K palette, ⌘N Claude, ⇧⌘N Codex, ⌘/ modèle, ⌘. effort, ⌘, réglages, ⇧⌘D modifications.", "AgentDeck shortcuts: ⌘K palette, ⌘N Claude, ⇧⌘N Codex, ⌘/ model, ⌘. effort, ⌘, settings, ⇧⌘D changes."))
        }
        "statusline" => Some(t("Les quotas sont affichés en bas de la barre latérale (/usage pour le détail).", "Usage limits are shown at the bottom of the sidebar (/usage for details).")),
        "ide" => Some(t("Les fichiers modifiés sont dans le panneau Modifications (/diff ou ⇧⌘D).", "Changed files are in the Changes panel (/diff or ⇧⌘D).")),
        "mcp" => Some(t("Les serveurs MCP et leur statut sont listés dans le menu / du composer.", "MCP servers and their status are listed in the composer's / menu.")),
        "doctor" => Some(t("Lancez le diagnostic dans un terminal, ou tapez !claude doctor ici.", "Run the diagnostic in a terminal, or type !claude doctor here.")),
        _ => None,
    };
    let lead = tr!("/{name} n'est disponible que dans le terminal interactif {}.", "/{name} only works in the interactive {} terminal.", agent_name(kind));
    match specific {
        Some(s) => format!("{lead} {s}"),
        None => tr!("{lead} AgentDeck ne l'envoie pas au CLI.", "{lead} AgentDeck does not send it to the CLI."),
    }
}

/// The French text of a command table, in the language of the app.
fn shown(text: &'static str) -> &'static str {
    if !crate::i18n::is_en() {
        return text;
    }
    match text {
        "Se connecter au compte de l'agent (navigateur)" => "Sign in to the agent's account (browser)",
        "Se déconnecter du compte de l'agent" => "Sign out of the agent's account",
        "Afficher les quotas d'abonnement (5h, 7d)" => "Show plan usage limits (5h, 7d)",
        "Agent, connexion, modèle, permission, session et dossier" => "Agent, sign-in, model, permission, session and folder",
        "Nouvelle conversation vierge" => "New empty chat",
        "[nom]" => "[name]",
        "Changer de modèle" => "Switch model",
        "Changer le mode de permission" => "Change the permission mode",
        "Passer en mode Plan, puis envoyer le message" => "Switch to Plan mode, then send the message",
        "Tout autoriser sans confirmation (éditions et commandes)" => "Allow everything without asking (edits and commands)",
        "Autoriser automatiquement les éditions de fichiers" => "Allow file edits automatically",
        "Ouvrir les Réglages" => "Open Settings",
        "Afficher ou masquer le panneau Modifications" => "Show or hide the Changes panel",
        "Lister les commandes disponibles" => "List available commands",
        "Résumer l'historique pour libérer du contexte" => "Summarize history to free up context",
        "Créer un CLAUDE.md pour ce projet" => "Create a CLAUDE.md for this project",
        "Relire les changements" => "Review changes",
        "Revue de sécurité des changements" => "Security review of the changes",
        "Simplifier le code modifié" => "Simplify the changed code",
        "Afficher l'usage du contexte" => "Show context usage",
        "Coût de la session" => "Session cost",
        "Question rapide sans interrompre" => "Quick question without interrupting",
        "Relire les changements non commités" => "Review uncommitted changes",
        other => other,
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

fn same_entry(a: &CompletionItem, b: &CompletionItem) -> bool {
    prefix_of(a) == prefix_of(b) && a.name.eq_ignore_ascii_case(&b.name)
}

/// Autocomplete list: AgentDeck natives, supported headless commands, local custom
/// commands / skills (from disk), then the backend items (skills, custom commands, MCP...),
/// deduplicated by name (case-insensitive) with the earlier family winning. TUI-only
/// commands are removed from the CLI items only. Works before the CLI answered (`None`).
pub fn merge_completions(
    kind: AgentKind,
    backend: Option<&[CompletionItem]>,
    local: &[CompletionItem],
) -> Vec<CompletionItem> {
    let mut out: Vec<CompletionItem> = NATIVES.iter().map(|(n, h, d)| item(n, h.map(shown), shown(d))).collect();
    for (n, h, d) in cli_commands(kind) {
        if !out.iter().any(|i| i.name == *n) {
            out.push(item(n, h.map(shown), shown(d)));
        }
    }
    for it in local {
        if !out.iter().any(|o| same_entry(o, it)) {
            out.push(it.clone());
        }
    }
    for it in backend.unwrap_or_default() {
        let slash = prefix_of(it) == '/';
        let name = it.name.to_lowercase();
        if slash && it.kind == CompletionKind::Command && is_tui_only(&name) {
            continue;
        }
        if out.iter().any(|o| same_entry(o, it)) {
            continue;
        }
        out.push(it.clone());
    }
    out
}

/// Description of a command / skill file: `description:` of its YAML frontmatter, else its
/// first non-empty line.
fn file_description(text: &str) -> String {
    let mut body = text;
    if let Some(rest) = text.strip_prefix("---")
        && let Some(end) = rest.find("\n---")
    {
        let front = &rest[..end];
        for line in front.lines() {
            if let Some(v) = line.trim().strip_prefix("description:") {
                let v = v.trim().trim_matches(|c: char| c == '"' || c == '\'');
                if !v.is_empty() {
                    return v.to_string();
                }
            }
        }
        body = rest[end + 4..].split_once('\n').map_or("", |(_, b)| b);
    }
    body.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default().to_string()
}

fn local_item(kind: CompletionKind, name: String, description: String, trigger: char) -> CompletionItem {
    CompletionItem {
        kind,
        insert: format!("{trigger}{name} "),
        name,
        description,
        argument_hint: None,
        status: None,
    }
}

/// `*.md` files under `dir` (recursive when `recursive`): (name with `/` → `:`, description).
fn scan_markdown(dir: &Path, recursive: bool, out: &mut Vec<(String, String)>) {
    fn walk(root: &Path, dir: &Path, recursive: bool, depth: usize, out: &mut Vec<(String, String)>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut entries: Vec<_> = rd.filter_map(Result::ok).map(|e| e.path()).collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                if recursive && depth < 8 {
                    walk(root, &path, recursive, depth + 1, out);
                }
                continue;
            }
            if path.extension().and_then(|e| e.to_str()) != Some("md") {
                continue;
            }
            let Ok(rel) = path.with_extension("").strip_prefix(root).map(Path::to_path_buf) else { continue };
            let name = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join(":");
            if name.is_empty() {
                continue;
            }
            let desc = std::fs::read_to_string(&path).map(|t| file_description(&t)).unwrap_or_default();
            out.push((name, desc));
        }
    }
    walk(dir, dir, recursive, 0, out);
}

/// `<dir>/<name>/SKILL.md` entries: (name, description).
fn scan_skills(dir: &Path, out: &mut Vec<(String, String)>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.filter_map(Result::ok).map(|e| e.path()).collect();
    entries.sort();
    for path in entries {
        let skill = path.join("SKILL.md");
        let Ok(text) = std::fs::read_to_string(&skill) else { continue };
        let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
        out.push((name, file_description(&text)));
    }
}

/// Custom commands and skills found on disk for `kind`. Read only: never creates anything.
/// Claude: `~/.claude/commands/**/*.md`, `<project>/.claude/commands/**/*.md`,
/// `~/.claude/skills/*/SKILL.md`, `<project>/.claude/skills/*/SKILL.md`.
/// Codex: `~/.codex/prompts/*.md`, `~/.codex/skills/*/SKILL.md`, `<project>/.codex/skills/*/SKILL.md`.
pub fn discover_local_commands(kind: AgentKind, home: Option<&Path>, project: Option<&Path>) -> Vec<CompletionItem> {
    let roots: Vec<&Path> = [project, home].into_iter().flatten().collect();
    let mut commands = Vec::new();
    let mut skills = Vec::new();
    let skill_trigger = match kind {
        AgentKind::Claude => {
            for r in &roots {
                scan_markdown(&r.join(".claude").join("commands"), true, &mut commands);
            }
            for r in &roots {
                scan_skills(&r.join(".claude").join("skills"), &mut skills);
            }
            '/'
        }
        AgentKind::Codex => {
            if let Some(h) = home {
                scan_markdown(&h.join(".codex").join("prompts"), false, &mut commands);
            }
            for r in &roots {
                scan_skills(&r.join(".codex").join("skills"), &mut skills);
            }
            '$'
        }
        AgentKind::Cursor | AgentKind::Copilot => '/',
    };
    let mut out: Vec<CompletionItem> = Vec::new();
    let all = commands
        .into_iter()
        .map(|(n, d)| local_item(CompletionKind::Command, n, d, '/'))
        .chain(skills.into_iter().map(|(n, d)| local_item(CompletionKind::Skill, n, d, skill_trigger)));
    for it in all {
        if !out.iter().any(|o| same_entry(o, &it)) {
            out.push(it);
        }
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
        "plan" => Some(NativeCommand::Plan(arg)),
        "allow-all" => Some(NativeCommand::AllowAll),
        "auto-edit" => Some(NativeCommand::AutoEdit),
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
            hint: tr!("/{name} n'existe pas dans {}. AgentDeck ne l'envoie pas au CLI.", "/{name} does not exist in {}. AgentDeck does not send it to the CLI.", agent_name(kind)),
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
        "allow-all" | "allowall" | "bypass" | "full" => Some(AllowAll),
        _ => None,
    }
}

/// `/help` text: natives, then the CLI commands of `kind`.
pub fn help_text(kind: AgentKind, backend: Option<&[CompletionItem]>, local: &[CompletionItem]) -> String {
    let natives: Vec<String> = NATIVES.iter().map(|(n, ..)| format!("/{n}")).collect();
    let cli: Vec<String> = merge_completions(kind, backend, local)
        .into_iter()
        .filter(|i| prefix_of(i) == '/' && i.kind != CompletionKind::McpServer && !NATIVES.iter().any(|(n, ..)| *n == i.name))
        .map(|i| format!("/{}", i.name))
        .collect();
    tr!("AgentDeck : {}  ·  {} : {}", "AgentDeck: {}  ·  {}: {}", natives.join(" "), agent_name(kind), cli.join(" "))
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
            let n = names(&merge_completions(kind, None, &[]));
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
        let merged = merge_completions(AgentKind::Claude, Some(&from_init), &[]);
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
            ("/plan", Plan(None)),
            ("/plan  Revoir l'agent\nsans coder ", Plan(Some("Revoir l'agent\nsans coder".into()))),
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
    fn allow_all_and_auto_edit_are_native_and_completable() {
        use crate::completion;
        use agentdeck_core::PermissionLevel;
        for kind in KINDS {
            let merged = merge_completions(kind, None, &[]);
            for want in ["allow-all", "auto-edit"] {
                let hits: Vec<_> = merged.iter().filter(|i| i.name == want).collect();
                assert_eq!(hits.len(), 1, "{kind}: /{want} in {:?}", names(&merged));
                assert_eq!(hits[0].insert, format!("/{want} "));
            }
            let token = completion::token_at("/allow-all", 10).expect("token");
            let filtered = completion::filter(&merged, &token);
            assert_eq!(filtered.first().map(|i| i.name.as_str()), Some("allow-all"));
            let token = completion::token_at("/auto-ed", 8).expect("token");
            assert!(completion::filter(&merged, &token).iter().any(|i| i.name == "auto-edit"));
            assert_eq!(parse_slash_command("/allow-all", kind), SlashRoute::Native(NativeCommand::AllowAll));
            assert_eq!(parse_slash_command("/auto-edit", kind), SlashRoute::Native(NativeCommand::AutoEdit));
        }
        for arg in ["allow-all", "allowall", "bypass", "full"] {
            assert_eq!(permission_arg(arg), Some(PermissionLevel::AllowAll), "{arg}");
        }
        let perms = merge_completions(AgentKind::Claude, None, &[]).into_iter().find(|i| i.name == "permissions").unwrap();
        assert_eq!(perms.argument_hint.as_deref(), Some("[ask|auto-edit|plan|allow-all]"));
    }

    #[test]
    fn discover_local_commands_reads_project_and_home_commands_and_skills() {
        use std::fs;
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("agentdeck-slash-{}-{nanos}", std::process::id()));
        let home = root.join("home");
        let proj = root.join("proj");
        fs::create_dir_all(home.join(".claude/commands")).unwrap();
        fs::create_dir_all(proj.join(".claude/commands/sub")).unwrap();
        fs::create_dir_all(proj.join(".claude/skills/my-skill")).unwrap();
        fs::write(home.join(".claude/commands/custom-cmd.md"), "---\ndescription: \"Ma commande perso\"\n---\nDo the thing $ARGUMENTS\n").unwrap();
        fs::write(proj.join(".claude/commands/sub/foo.md"), "\n\nFoo du projet\nsuite\n").unwrap();
        fs::write(
            proj.join(".claude/skills/my-skill/SKILL.md"),
            "---\nname: my-skill\ndescription: Mon skill local\n---\n# Body\n",
        )
        .unwrap();

        let items = discover_local_commands(AgentKind::Claude, Some(&home), Some(&proj));
        let find = |n: &str| items.iter().find(|i| i.name == n).unwrap_or_else(|| panic!("{n} missing in {:?}", names(&items)));
        let custom = find("custom-cmd");
        assert_eq!(custom.kind, CompletionKind::Command);
        assert_eq!(custom.description, "Ma commande perso");
        assert_eq!(custom.insert, "/custom-cmd ");
        let foo = find("sub:foo");
        assert_eq!(foo.kind, CompletionKind::Command);
        assert_eq!(foo.description, "Foo du projet");
        assert_eq!(foo.insert, "/sub:foo ");
        let skill = find("my-skill");
        assert_eq!(skill.kind, CompletionKind::Skill);
        assert_eq!(skill.description, "Mon skill local");
        assert_eq!(skill.insert, "/my-skill ");
        assert_eq!(items.len(), 3);

        // Local customs are merged after the natives and are never TUI-filtered.
        let merged = merge_completions(AgentKind::Claude, None, &items);
        for n in ["custom-cmd", "sub:foo", "my-skill"] {
            assert!(merged.iter().any(|i| i.name == n), "{n} missing after merge");
        }
        // Codex reads its own folders only.
        assert!(discover_local_commands(AgentKind::Codex, Some(&home), Some(&proj)).is_empty());
        fs::remove_dir_all(&root).unwrap();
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
