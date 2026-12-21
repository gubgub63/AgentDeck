//! Master: the conductor the user talks to. It routes locally whenever it can
//! (0 token) and only calls a model for open requests, with a fresh, compact
//! context each time so it never costs more than writing the brief yourself.

use std::path::Path;
use std::process::Command;

use agentdeck_claude::ClaudeBackend;
use agentdeck_core::AgentKind;
use serde::Deserialize;

use crate::attention::AttentionState;

// ---- models ---------------------------------------------------------------------------

/// A model the Master may run on. Only open requests reach it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MasterModel {
    /// Value passed to `claude --model`.
    pub id: &'static str,
    pub label: &'static str,
    pub note: &'static str,
}

pub const MODELS: [MasterModel; 6] = [
    MasterModel { id: "haiku", label: "Haiku", note: "Rapide, le moins cher" },
    MasterModel { id: "sonnet", label: "Sonnet", note: "Équilibré" },
    MasterModel { id: "opus", label: "Opus", note: "Consignes plus fines" },
    MasterModel { id: "fable", label: "Fable", note: "Le plus capable" },
    MasterModel { id: "claude-sonnet-5-6", label: "Sonnet 5.6", note: "Équilibré, dernière version" },
    MasterModel { id: "claude-opus-5-6", label: "Opus 5.6", note: "Consignes plus fines, dernière version" },
];

pub const DEFAULT_MODEL: &str = "haiku";

pub fn model(id: &str) -> MasterModel {
    MODELS.iter().copied().find(|m| m.id == id).unwrap_or(MODELS[0])
}

/// Daily caps offered for the Master's own tokens (0 = no cap).
pub const CAPS: [u64; 4] = [20_000, 50_000, 100_000, 0];
pub const DEFAULT_CAP: u64 = 50_000;

pub fn cap_label(cap: u64) -> String {
    if cap == 0 { "Illimité".into() } else { format!("{}k", cap / 1000) }
}

/// "12,4k" / "860".
pub fn tokens_label(n: u64) -> String {
    if n < 1000 {
        n.to_string()
    } else {
        let k = n as f64 / 1000.0;
        let s = if k < 10.0 { format!("{k:.1}") } else { format!("{k:.0}") };
        format!("{}k", s.trim_end_matches(".0").replace('.', ","))
    }
}

// ---- what the Master sees ---------------------------------------------------------------

/// One live session, as the Master knows it (one line in its context).
#[derive(Debug, Clone, PartialEq)]
pub struct AgentLine {
    pub pane: usize,
    pub kind: AgentKind,
    pub project: String,
    pub title: String,
    pub snippet: String,
    pub state: AttentionState,
    pub isolated: bool,
    /// Tool waiting for approval, when `state` is `NeedsApproval`.
    pub approval_tool: Option<String>,
}

fn state_fr(state: AttentionState) -> &'static str {
    match state {
        AttentionState::Idle => "en attente",
        AttentionState::Working => "en cours",
        AttentionState::NeedsApproval => "attend une validation",
        AttentionState::Error => "en erreur",
        AttentionState::DoneUnread => "a terminé",
    }
}

fn agent_fr(kind: AgentKind) -> &'static str {
    match kind {
        AgentKind::Claude => "Claude",
        AgentKind::Codex => "Codex",
    }
}

/// Spoken name of a session: "l'agent 2 (export PDF)".
pub fn spoken_name(a: &AgentLine) -> String {
    let title = crate::session::one_line(&a.title, 40);
    if title.is_empty() || title == "New chat" {
        format!("l'agent {}", a.pane + 1)
    } else {
        format!("l'agent {} ({title})", a.pane + 1)
    }
}

// ---- local routing (0 token) ----------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum Route {
    /// Launch the pending proposal.
    Confirm,
    /// Drop the pending proposal.
    Cancel,
    /// Stop the voice.
    Silence,
    /// Allow the pending approval of `pane` (or the only one).
    Approve(Option<usize>),
    Deny(Option<usize>),
    /// Spoken status of every session, built locally.
    Status,
    /// Forward `text` verbatim to the session in `pane`.
    SendTo { pane: usize, text: String },
    /// Open request: one model call.
    Ask(String),
}

/// Lowercase, accents folded, punctuation turned into spaces.
pub fn normalize(text: &str) -> String {
    let folded: String = text
        .to_lowercase()
        .chars()
        .map(|c| match c {
            'à' | 'â' | 'ä' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'î' | 'ï' => 'i',
            'ô' | 'ö' => 'o',
            'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            '’' => '\'',
            c if c.is_alphanumeric() || c == '\'' || c == '@' => c,
            _ => ' ',
        })
        .collect();
    folded.split_whitespace().collect::<Vec<_>>().join(" ")
}

const CONFIRM: &[&str] = &[
    "go", "vas y", "vas-y", "lance", "lance le", "lance la", "lance-le", "ok", "okay", "oui", "valide", "confirme",
    "c'est parti", "on y va", "d'accord", "ok go", "oui vas y", "oui lance", "parfait lance", "yes",
];
const CANCEL: &[&str] = &["annule", "non", "laisse tomber", "oublie", "pas maintenant", "annuler", "non merci"];
const SILENCE: &[&str] = &["stop", "tais toi", "silence", "chut", "arrete", "arrete de parler"];
const APPROVE: &[&str] = &["autorise", "approuve", "accepte", "permets", "valide la commande", "valide la demande"];
const DENY: &[&str] = &["refuse", "rejette", "interdis", "bloque"];
const STATUS: &[&str] = &[
    "statut", "etat des agents", "ou en est", "ou en sont", "ou on en est", "quoi de neuf", "fais le point",
    "fais moi le point", "resume", "resume moi", "point sur les agents", "ca avance",
];

fn starts_with_word(text: &str, word: &str) -> bool {
    text == word || text.strip_prefix(word).is_some_and(|rest| rest.starts_with(' '))
}

/// Pane named in `words` ("agent 2", "session 2", "2", or a title/project word).
fn target_in(words: &str, agents: &[AgentLine]) -> Option<usize> {
    let tokens: Vec<&str> = words.split(' ').collect();
    for (i, tok) in tokens.iter().enumerate() {
        let num = match *tok {
            "un" | "premier" | "1" => Some(1),
            "deux" | "deuxieme" | "2" => Some(2),
            "trois" | "troisieme" | "3" => Some(3),
            "quatre" | "quatrieme" | "4" => Some(4),
            _ => None,
        };
        let after_label = i > 0 && matches!(tokens[i - 1], "agent" | "session" | "panneau" | "pane" | "l'agent");
        if let Some(n) = num
            && (after_label || tokens.len() == 1)
            && agents.iter().any(|a| a.pane + 1 == n)
        {
            return Some(n - 1);
        }
    }
    let significant: Vec<&str> = tokens.iter().copied().filter(|t| t.len() >= 4).collect();
    let mut best: Option<(usize, usize)> = None;
    for a in agents {
        let hay = normalize(&format!("{} {}", a.title, a.project));
        let hits = significant.iter().filter(|t| hay.split(' ').any(|w| w == **t)).count();
        if hits > 0 && best.is_none_or(|(_, h)| hits > h) {
            best = Some((a.pane, hits));
        }
    }
    best.map(|(p, _)| p)
}

/// Split "dis à l'agent 2 de lancer les tests" into (target words, message).
fn split_addressed(norm: &str, raw: &str) -> Option<(String, String)> {
    if let Some(rest) = raw.trim().strip_prefix('@') {
        let (target, msg) = rest.split_once(char::is_whitespace)?;
        return Some((normalize(target), msg.trim().to_string()));
    }
    const LEADS: &[&str] = &["dis a ", "demande a ", "dites a ", "envoie a ", "ecris a "];
    let lead = LEADS.iter().find(|l| norm.starts_with(**l))?;
    let rest = &norm[lead.len()..];
    for sep in [" de ", " d'", " que ", " qu'", " : ", " "] {
        if let Some(ix) = rest.find(sep) {
            let target = rest[..ix].to_string();
            // Keep the user's own words (accents, case) for the forwarded message.
            let msg_norm = rest[ix + sep.len()..].trim().to_string();
            let msg = original_tail(raw, &msg_norm).unwrap_or(msg_norm);
            if !target.is_empty() && !msg.is_empty() {
                return Some((target, msg));
            }
        }
    }
    None
}

/// The suffix of `raw` whose normalization is `norm_tail`.
fn original_tail(raw: &str, norm_tail: &str) -> Option<String> {
    let want = norm_tail.split(' ').count();
    let words: Vec<&str> = raw.split_whitespace().collect();
    if want == 0 || want > words.len() {
        return None;
    }
    let tail = words[words.len() - want..].join(" ");
    (normalize(&tail) == norm_tail).then_some(tail)
}

/// Decide what an utterance means without calling a model.
pub fn route(text: &str, agents: &[AgentLine], has_proposal: bool) -> Route {
    let norm = normalize(text);
    let bare = norm.trim_end_matches(" merci").trim_end_matches(" stp").trim_end_matches(" s'il te plait");
    if SILENCE.contains(&bare) {
        return Route::Silence;
    }
    if has_proposal {
        if CONFIRM.contains(&bare) {
            return Route::Confirm;
        }
        if CANCEL.contains(&bare) {
            return Route::Cancel;
        }
    }
    let waiting = agents.iter().any(|a| a.state == AttentionState::NeedsApproval);
    if waiting {
        if let Some(word) = APPROVE.iter().find(|w| starts_with_word(bare, w)) {
            return Route::Approve(target_in(bare[word.len()..].trim(), agents));
        }
        if let Some(word) = DENY.iter().find(|w| starts_with_word(bare, w)) {
            return Route::Deny(target_in(bare[word.len()..].trim(), agents));
        }
        if !has_proposal && CONFIRM.contains(&bare) {
            return Route::Approve(None);
        }
    }
    if STATUS.iter().any(|w| bare == *w || bare.starts_with(&format!("{w} ")) || bare.ends_with(&format!(" {w}"))) {
        return Route::Status;
    }
    if let Some((target, msg)) = split_addressed(&norm, text)
        && let Some(pane) = target_in(&target, agents)
    {
        return Route::SendTo { pane, text: msg };
    }
    Route::Ask(text.trim().to_string())
}

/// The approval a voice/route decision applies to: the named pane, else the only one waiting.
pub fn approval_target(requested: Option<usize>, agents: &[AgentLine]) -> Option<usize> {
    let waiting: Vec<&AgentLine> = agents.iter().filter(|a| a.state == AttentionState::NeedsApproval).collect();
    match requested {
        Some(p) => waiting.iter().find(|a| a.pane == p).map(|a| a.pane),
        None if waiting.len() == 1 => Some(waiting[0].pane),
        None => None,
    }
}

/// Tools safe to allow by voice: they only read. Everything else needs a click.
pub fn voice_approvable(tool: &str) -> bool {
    matches!(
        tool,
        "Read" | "Glob" | "Grep" | "LS" | "NotebookRead" | "WebSearch" | "WebFetch" | "TodoWrite" | "TodoRead"
    )
}

// ---- local speech (0 token) -----------------------------------------------------------

/// One spoken line per session, built from app state only.
pub fn status_briefing(agents: &[AgentLine]) -> String {
    if agents.is_empty() {
        return "Aucun agent n'est lancé pour l'instant.".into();
    }
    let mut lines = Vec::new();
    for a in agents {
        let mut line = format!("{} {}", capitalize(&spoken_name(a)), state_fr(a.state));
        if let (AttentionState::NeedsApproval, Some(tool)) = (a.state, &a.approval_tool) {
            line.push_str(&format!(" pour {tool}"));
        }
        lines.push(format!("{line}."));
    }
    lines.join(" ")
}

/// Spoken when a session the Master follows finishes its turn.
pub fn finished_briefing(a: &AgentLine, files: u32, adds: u32, dels: u32) -> String {
    let who = capitalize(&spoken_name(a));
    if a.state == AttentionState::Error {
        return format!("{who} s'est arrêté sur une erreur.");
    }
    if files == 0 {
        let gist = crate::session::one_line(&a.snippet, 110);
        return if gist.is_empty() { format!("{who} a terminé.") } else { format!("{who} a terminé : {gist}") };
    }
    let plural = if files > 1 { "s" } else { "" };
    format!("{who} a terminé : {files} fichier{plural} modifié{plural}, plus {adds}, moins {dels}.")
}

pub fn approval_briefing(a: &AgentLine, tool: &str) -> String {
    let who = capitalize(&spoken_name(a));
    if voice_approvable(tool) {
        format!("{who} veut utiliser {tool}. Dis « autorise » ou « refuse ».")
    } else {
        format!("{who} demande à utiliser {tool}. Cette action se valide au clic.")
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

// ---- the model call -------------------------------------------------------------------

pub const SYSTEM_PROMPT: &str = "Tu es le Master d'AgentDeck. Tu pilotes des agents de code (Claude Code, Codex) pour l'utilisateur ; tu ne codes jamais toi-même et tu n'as aucun outil.
Réponds UNIQUEMENT par un objet JSON sur une ligne, sans texte autour :
{\"say\":\"...\",\"action\":null}
ou {\"say\":\"...\",\"action\":{\"type\":\"launch\",\"agent\":\"claude\",\"isolated\":true,\"title\":\"...\",\"prompt\":\"...\"}}
ou {\"say\":\"...\",\"action\":{\"type\":\"send\",\"pane\":2,\"prompt\":\"...\"}}
\"say\" : une ou deux phrases parlées en français, naturelles, sans markdown ni liste. Si tu proposes un lancement, termine par une question de validation courte.
launch : nouvelle fonctionnalité ou chantier → isolated true (worktree séparée). \"agent\" vaut claude sauf demande explicite de codex. \"title\" : 2 à 5 mots. \"prompt\" : consigne autonome pour l'agent, en français : objectif, contexte connu, étapes attendues, critère de fin (le projet compile et les tests passent), contraintes (ne rien casser, rester dans le style du code). N'invente pas de noms de fichiers.
send : la demande concerne une session listée → \"pane\" est son numéro.
Si la demande est trop floue pour agir, pose UNE question précise et laisse action à null.
Ne répète jamais la liste des sessions.";

/// The user turn: project, one line per session, optional last exchange, the request.
pub fn user_message(project: Option<(&str, &Path)>, agents: &[AgentLine], last: Option<(&str, &str)>, request: &str) -> String {
    let mut out = String::new();
    match project {
        Some((name, path)) => out.push_str(&format!("Projet sélectionné : {name} ({})\n", path.display())),
        None => out.push_str("Aucun projet sélectionné.\n"),
    }
    if agents.is_empty() {
        out.push_str("Sessions : aucune.\n");
    } else {
        out.push_str("Sessions :\n");
        for a in agents {
            out.push_str(&format!(
                "{}. [{} · {}{}] {} — {}\n",
                a.pane + 1,
                agent_fr(a.kind),
                state_fr(a.state),
                if a.isolated { " · worktree" } else { "" },
                crate::session::one_line(&a.title, 60),
                crate::session::one_line(&a.snippet, 80),
            ));
        }
    }
    if let Some((user, master)) = last {
        out.push_str(&format!(
            "Échange précédent — utilisateur : {} / toi : {}\n",
            crate::session::one_line(user, 160),
            crate::session::one_line(master, 160)
        ));
    }
    out.push_str(&format!("Demande : {}", request.trim()));
    out
}

#[derive(Debug, Clone, PartialEq)]
pub enum MasterAction {
    Launch { kind: AgentKind, isolated: bool, title: String, prompt: String },
    Send { pane: usize, prompt: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct MasterReply {
    pub say: String,
    pub action: Option<MasterAction>,
}

#[derive(Deserialize)]
struct RawReply {
    #[serde(default)]
    say: String,
    #[serde(default)]
    action: Option<RawAction>,
}

#[derive(Deserialize)]
struct RawAction {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    isolated: Option<bool>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    pane: Option<usize>,
}

/// Read the model's JSON; plain prose falls back to a spoken reply with no action.
pub fn parse_reply(raw: &str) -> MasterReply {
    let text = raw.trim();
    let json = match (text.find('{'), text.rfind('}')) {
        (Some(a), Some(b)) if b > a => &text[a..=b],
        _ => "",
    };
    let Ok(r) = serde_json::from_str::<RawReply>(json) else {
        return MasterReply { say: text.to_string(), action: None };
    };
    let action = r.action.and_then(|a| {
        let prompt = a.prompt.unwrap_or_default().trim().to_string();
        match a.kind.as_str() {
            "launch" if !prompt.is_empty() => Some(MasterAction::Launch {
                kind: if a.agent.as_deref() == Some("codex") { AgentKind::Codex } else { AgentKind::Claude },
                isolated: a.isolated.unwrap_or(true),
                title: a.title.map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).unwrap_or_else(|| {
                    crate::session::one_line(&prompt, 40)
                }),
                prompt,
            }),
            "send" if !prompt.is_empty() => {
                a.pane.filter(|p| (1..=4).contains(p)).map(|p| MasterAction::Send { pane: p - 1, prompt })
            }
            _ => None,
        }
    });
    let say = if r.say.trim().is_empty() && action.is_some() {
        "Voici ce que je propose. On y va ?".to_string()
    } else {
        r.say.trim().to_string()
    };
    MasterReply { say, action }
}

/// Result of one `claude -p` call, with what it cost.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CallOutcome {
    pub text: String,
    pub tokens: u64,
    pub is_error: bool,
}

#[derive(Deserialize, Default)]
struct RawUsage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    cache_creation_input_tokens: u64,
    #[serde(default)]
    cache_read_input_tokens: u64,
}

#[derive(Deserialize)]
struct RawResult {
    #[serde(default)]
    result: String,
    #[serde(default)]
    is_error: bool,
    #[serde(default)]
    usage: Option<RawUsage>,
}

/// Parse `claude -p --output-format json`. Every token is counted, cached ones included.
pub fn parse_cli_output(stdout: &str) -> Result<CallOutcome, String> {
    let r: RawResult = serde_json::from_str(stdout.trim()).map_err(|_| {
        let first = stdout.lines().find(|l| !l.trim().is_empty()).unwrap_or("réponse vide");
        format!("Réponse illisible du modèle : {}", crate::session::one_line(first, 120))
    })?;
    let u = r.usage.unwrap_or_default();
    Ok(CallOutcome {
        text: r.result,
        tokens: u.input_tokens + u.output_tokens + u.cache_creation_input_tokens + u.cache_read_input_tokens,
        is_error: r.is_error,
    })
}

/// Arguments of the Master call: no tools, no MCP, no settings, no saved session,
/// so the context is only the system prompt and the user turn (~1k tokens).
pub fn cli_args(model: &str, user: &str) -> Vec<String> {
    [
        "-p", user, "--model", model, "--system-prompt", SYSTEM_PROMPT, "--tools", "", "--strict-mcp-config",
        "--setting-sources", "", "--no-session-persistence", "--output-format", "json",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// Blocking: run on a background executor.
pub fn call(model: &str, user: &str) -> Result<CallOutcome, String> {
    let dir = std::env::temp_dir().join("agentdeck-master");
    let _ = std::fs::create_dir_all(&dir);
    let out = Command::new(ClaudeBackend::default().bin())
        .args(cli_args(model, user))
        .current_dir(&dir)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("Impossible de lancer claude : {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    if stdout.trim().is_empty() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("Le Master n'a pas répondu : {}", crate::session::one_line(&err, 140)));
    }
    parse_cli_output(&stdout)
}

/// "2026-12-21" in local time, for the daily token counter.
pub fn today() -> String {
    // SAFETY: `time` and `localtime_r` only write into the locals passed to them.
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&now, &mut tm).is_null() {
            return String::new();
        }
        format!("{:04}-{:02}-{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(pane: usize, title: &str, state: AttentionState) -> AgentLine {
        AgentLine {
            pane,
            kind: AgentKind::Claude,
            project: "MyAgentApp".into(),
            title: title.into(),
            snippet: "J'ai ajouté le bouton.".into(),
            state,
            isolated: true,
            approval_tool: (state == AttentionState::NeedsApproval).then(|| "Bash".into()),
        }
    }

    #[test]
    fn normalize_folds_accents_and_punctuation() {
        assert_eq!(normalize("  Vas-y, LANCE !"), "vas y lance");
        assert_eq!(normalize("Où en sont les agents ?"), "ou en sont les agents");
        assert_eq!(normalize("Dis à l’agent 2"), "dis a l'agent 2");
    }

    #[test]
    fn confirm_and_cancel_only_with_a_proposal() {
        let agents = [agent(0, "Export PDF", AttentionState::Working)];
        assert_eq!(route("Vas-y !", &agents, true), Route::Confirm);
        assert_eq!(route("go", &agents, true), Route::Confirm);
        assert_eq!(route("Non merci", &agents, true), Route::Cancel);
        assert_eq!(route("go", &agents, false), Route::Ask("go".into()));
        assert_eq!(route("Stop.", &agents, false), Route::Silence);
    }

    #[test]
    fn approvals_route_locally_with_or_without_target() {
        let agents = [agent(0, "Export PDF", AttentionState::Working), agent(2, "Tests", AttentionState::NeedsApproval)];
        assert_eq!(route("Autorise", &agents, false), Route::Approve(None));
        assert_eq!(route("autorise l'agent 3", &agents, false), Route::Approve(Some(2)));
        assert_eq!(route("Refuse", &agents, false), Route::Deny(None));
        assert_eq!(approval_target(None, &agents), Some(2));
        assert_eq!(approval_target(Some(0), &agents), None);
        let calm = [agent(0, "Export PDF", AttentionState::Working)];
        assert!(matches!(route("autorise", &calm, false), Route::Ask(_)));
    }

    #[test]
    fn status_requests_are_answered_locally() {
        let agents = [agent(0, "Export PDF", AttentionState::Working)];
        assert_eq!(route("Fais-moi le point", &agents, false), Route::Status);
        assert_eq!(route("Où en sont les agents ?", &agents, false), Route::Status);
        assert_eq!(route("quoi de neuf", &agents, false), Route::Status);
    }

    #[test]
    fn addressed_messages_are_forwarded_verbatim() {
        let agents = [agent(0, "Export PDF des conversations", AttentionState::Idle), agent(1, "Fix login", AttentionState::Idle)];
        assert_eq!(
            route("Dis à l'agent 2 de relancer les tests", &agents, false),
            Route::SendTo { pane: 1, text: "relancer les tests".into() }
        );
        assert_eq!(
            route("@2 Ajoute un test pour l'écran vide", &agents, false),
            Route::SendTo { pane: 1, text: "Ajoute un test pour l'écran vide".into() }
        );
        assert_eq!(
            route("demande à export de gérer les accents", &agents, false),
            Route::SendTo { pane: 0, text: "gérer les accents".into() }
        );
        assert!(matches!(route("dis à personne de rien", &agents, false), Route::Ask(_)));
    }

    #[test]
    fn open_requests_go_to_the_model() {
        let agents = [];
        assert_eq!(
            route("Je veux ajouter un export PDF des conversations", &agents, false),
            Route::Ask("Je veux ajouter un export PDF des conversations".into())
        );
    }

    #[test]
    fn only_read_tools_are_voice_approvable() {
        assert!(voice_approvable("Read"));
        assert!(voice_approvable("Grep"));
        assert!(!voice_approvable("Bash"));
        assert!(!voice_approvable("Write"));
        assert!(!voice_approvable("commandExecution"));
    }

    #[test]
    fn briefings_are_short_and_local() {
        let a = agent(1, "Export PDF", AttentionState::DoneUnread);
        assert_eq!(finished_briefing(&a, 3, 120, 30), "L'agent 2 (Export PDF) a terminé : 3 fichiers modifiés, plus 120, moins 30.");
        assert_eq!(finished_briefing(&a, 1, 4, 0), "L'agent 2 (Export PDF) a terminé : 1 fichier modifié, plus 4, moins 0.");
        assert!(finished_briefing(&a, 0, 0, 0).contains("J'ai ajouté le bouton."));
        let w = agent(2, "Tests", AttentionState::NeedsApproval);
        assert_eq!(status_briefing(&[w.clone()]), "L'agent 3 (Tests) attend une validation pour Bash.");
        assert!(approval_briefing(&w, "Bash").contains("au clic"));
        assert!(approval_briefing(&w, "Read").contains("autorise"));
        assert_eq!(status_briefing(&[]), "Aucun agent n'est lancé pour l'instant.");
    }

    #[test]
    fn user_message_is_one_line_per_session() {
        let agents = [agent(0, "Export PDF", AttentionState::Working)];
        let msg = user_message(Some(("MyAgentApp", Path::new("/p"))), &agents, None, "Ajoute un export");
        assert_eq!(msg.lines().count(), 4);
        assert!(msg.contains("1. [Claude · en cours · worktree] Export PDF"));
        assert!(msg.ends_with("Demande : Ajoute un export"));
    }

    #[test]
    fn parses_launch_send_and_prose_replies() {
        let launch = parse_reply(
            r#"{"say":"Je lance un agent. On y va ?","action":{"type":"launch","agent":"claude","isolated":true,"title":"Export PDF","prompt":"Ajoute l'export."}}"#,
        );
        assert_eq!(launch.say, "Je lance un agent. On y va ?");
        assert_eq!(
            launch.action,
            Some(MasterAction::Launch {
                kind: AgentKind::Claude,
                isolated: true,
                title: "Export PDF".into(),
                prompt: "Ajoute l'export.".into()
            })
        );
        let send = parse_reply("```json\n{\"say\":\"Je transmets.\",\"action\":{\"type\":\"send\",\"pane\":2,\"prompt\":\"Relance\"}}\n```");
        assert_eq!(send.action, Some(MasterAction::Send { pane: 1, prompt: "Relance".into() }));
        let codex = parse_reply(r#"{"say":"","action":{"type":"launch","agent":"codex","prompt":"Fais X"}}"#);
        assert!(matches!(codex.action, Some(MasterAction::Launch { kind: AgentKind::Codex, isolated: true, .. })));
        assert!(!codex.say.is_empty());
        let prose = parse_reply("Peux-tu préciser le format ?");
        assert_eq!(prose, MasterReply { say: "Peux-tu préciser le format ?".into(), action: None });
        let bad_pane = parse_reply(r#"{"say":"ok","action":{"type":"send","pane":9,"prompt":"x"}}"#);
        assert_eq!(bad_pane.action, None);
    }

    #[test]
    fn cli_output_counts_every_token() {
        let out = r#"{"type":"result","is_error":false,"result":"{\"say\":\"ok\"}","usage":{"input_tokens":2,"cache_creation_input_tokens":668,"cache_read_input_tokens":10,"output_tokens":4}}"#;
        let o = parse_cli_output(out).unwrap();
        assert_eq!(o.tokens, 684);
        assert_eq!(o.text, "{\"say\":\"ok\"}");
        assert!(!o.is_error);
        assert!(parse_cli_output("not json").is_err());
    }

    #[test]
    fn cli_args_disable_tools_mcp_settings_and_persistence() {
        let a = cli_args("haiku", "hello");
        let joined = a.join(" ");
        assert!(joined.contains("--tools  --strict-mcp-config"));
        assert!(joined.contains("--setting-sources  --no-session-persistence"));
        assert!(a.windows(2).any(|w| w[0] == "--model" && w[1] == "haiku"));
        assert!(a.windows(2).any(|w| w[0] == "--output-format" && w[1] == "json"));
    }

    #[test]
    fn today_is_an_iso_date() {
        let d = today();
        assert_eq!(d.len(), 10);
        assert_eq!(&d[4..5], "-");
        assert!(d[..4].parse::<u32>().unwrap() >= 2024);
    }

    #[test]
    fn labels() {
        assert_eq!(tokens_label(860), "860");
        assert_eq!(tokens_label(1_000), "1k");
        assert_eq!(tokens_label(12_400), "12k");
        assert_eq!(tokens_label(3_250), "3,2k");
        assert_eq!(cap_label(50_000), "50k");
        assert_eq!(cap_label(0), "Illimité");
        assert_eq!(model("nope").id, "haiku");
    }
}
