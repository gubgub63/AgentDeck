//! Master: the conductor the user talks to. It routes locally whenever it can
//! (0 token) and only calls a model for open requests, with a fresh, compact
//! context each time so it never costs more than writing the brief yourself.

use std::io::{BufRead as _, BufReader, Read as _};
use std::os::unix::process::CommandExt as _;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;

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

pub const MODELS: [MasterModel; 5] = [
    MasterModel { id: "sonnet", label: "Sonnet", note: "Équilibré, par défaut" },
    MasterModel { id: "opus", label: "Opus", note: "Consignes plus fines" },
    MasterModel { id: "fable", label: "Fable", note: "Le plus capable" },
    MasterModel { id: "claude-sonnet-5-6", label: "Sonnet 5.6", note: "Équilibré, dernière version" },
    MasterModel { id: "claude-opus-5-6", label: "Opus 5.6", note: "Consignes plus fines, dernière version" },
];

pub const DEFAULT_MODEL: &str = "sonnet";

pub fn model(id: &str) -> MasterModel {
    MODELS
        .iter()
        .copied()
        .find(|m| m.id == id)
        .or_else(|| MODELS.iter().copied().find(|m| m.id == DEFAULT_MODEL))
        .unwrap_or(MODELS[0])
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

/// Spoken when a session the Master follows finishes its turn. `result` is the agent's
/// own `RESULT:` line when it wrote one.
pub fn finished_briefing(a: &AgentLine, files: u32, adds: u32, dels: u32, result: Option<&str>) -> String {
    let who = capitalize(&spoken_name(a));
    if a.state == AttentionState::Error {
        return format!("{who} s'est arrêté sur une erreur.");
    }
    let plural = if files > 1 { "s" } else { "" };
    if let Some(r) = result.map(str::trim).filter(|r| !r.is_empty()) {
        return if files > 0 {
            format!("{who} a terminé : {}, {files} fichier{plural} modifié{plural}.", r.trim_end_matches('.'))
        } else {
            format!("{who} a terminé : {r}")
        };
    }
    if files == 0 {
        let gist = crate::session::one_line(&a.snippet, 110);
        return if gist.is_empty() { format!("{who} a terminé.") } else { format!("{who} a terminé : {gist}") };
    }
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

// ---- projects ------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectPick {
    /// Several projects fit: indexes into the project list.
    Ambiguous(Vec<usize>),
    /// Nothing fits and there is no sensible default.
    Unknown,
}

fn one_or_ambiguous(hits: Vec<usize>) -> Option<Result<usize, ProjectPick>> {
    match hits.len() {
        0 => None,
        1 => Some(Ok(hits[0])),
        _ => Some(Err(ProjectPick::Ambiguous(hits))),
    }
}

/// Project a launch targets: the model's `raw` pick ("P2", a name, part of a name), else
/// the selected project, else the only one. A pick that matches nothing is `Unknown`
/// (never silently redirected to another project) unless only one project exists.
pub fn resolve_project(raw: Option<&str>, projects: &[ProjectLine], selected: Option<usize>) -> Result<usize, ProjectPick> {
    let fallback = || {
        selected
            .filter(|i| *i < projects.len())
            .or((projects.len() == 1).then_some(0))
            .ok_or(ProjectPick::Unknown)
    };
    let norm = raw.map(normalize).unwrap_or_default();
    if norm.is_empty() {
        return fallback();
    }
    let by = |f: &dyn Fn(&str) -> bool| -> Vec<usize> {
        projects.iter().enumerate().filter(|(_, p)| f(&normalize(&p.name))).map(|(i, _)| i).collect()
    };
    // 1. Key ("P2") or bare number ("2").
    let key = norm.strip_prefix('p').unwrap_or(&norm);
    if !key.is_empty() && key.chars().all(|c| c.is_ascii_digit()) {
        let wanted = format!("p{key}");
        if let Some(i) = projects.iter().position(|p| normalize(&p.key) == wanted) {
            return Ok(i);
        }
    }
    // 2. Exact name, 3. prefix, then containment either way.
    if let Some(r) = one_or_ambiguous(by(&|n| n == norm)) {
        return r;
    }
    // Spaces are dropped too: speech writes "my agent app" for "MyAgentApp".
    let tight = norm.replace(' ', "");
    let squash = |n: &str| n.replace(' ', "");
    if let Some(r) = one_or_ambiguous(by(&|n| n.starts_with(&norm) || squash(n).starts_with(&tight))) {
        return r;
    }
    if let Some(r) = one_or_ambiguous(by(&|n| {
        n.contains(&norm) || squash(n).contains(&tight) || (n.len() >= 3 && norm.contains(n))
    })) {
        return r;
    }
    // 4. Shared words.
    let words: Vec<&str> = norm.split(' ').filter(|w| w.len() >= 3).collect();
    let scores: Vec<usize> = projects
        .iter()
        .map(|p| {
            let name = normalize(&p.name);
            words.iter().filter(|w| name.split(' ').any(|nw| nw == **w)).count()
        })
        .collect();
    if let Some(&best) = scores.iter().max().filter(|b| **b > 0) {
        let hits: Vec<usize> = scores.iter().enumerate().filter(|(_, s)| **s == best).map(|(i, _)| i).collect();
        return one_or_ambiguous(hits).unwrap_or(Err(ProjectPick::Unknown));
    }
    if projects.len() == 1 { Ok(0) } else { Err(ProjectPick::Unknown) }
}

// ---- the model call -------------------------------------------------------------------

pub const SYSTEM_PROMPT: &str = "You are the Master of AgentDeck, a voice-first conductor for coding agents (Claude Code, Codex).
You never write code and have no tools. You decide, brief, and report.
Input is a voice transcript and may contain recognition errors; infer intent.
If LAST shows you were interrupted, do not repeat yourself; answer the new request.

OUTPUT: exactly one JSON object on one line, nothing else:
{\"say\":\"...\",\"action\":null}
{\"say\":\"...\",\"action\":{\"type\":\"launch\",\"project\":\"P1\",\"agent\":\"claude\",\"isolated\":true,\"title\":\"...\",\"prompt\":\"...\"}}
{\"say\":\"...\",\"action\":{\"type\":\"send\",\"pane\":2,\"prompt\":\"...\"}}

\"say\": spoken French, 1-2 short sentences, no markdown, no lists, no IDs read aloud.
If you propose a launch, end \"say\" with a short yes/no question.

LAUNCH RULES
- \"project\" must be a key from PROJECTS (P1, P2...). If the project is ambiguous, ask which one; action null.
- isolated=true for any new feature or multi-file change; false only for a quick read-only question.
- agent=claude unless the user names codex.
- title: 2-5 words, French.
- prompt (English, self-contained, at most 120 words): Goal. Known context (only what the user said). Steps expected. Done when: it builds and tests pass. Constraints: minimal diff, match code style, do not touch unrelated files. Never invent file names. Do not add a RESULT line: the app does.

SEND RULES
- Use \"send\" when the request targets a listed session; pane = its number in SESSIONS.

STYLE
- Prefer action over discussion. One clarifying question max, only when acting would likely be wrong.
- Never repeat the session list. Never explain your reasoning.";

/// A project the Master can launch agents in.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectLine {
    /// "P1", "P2"... as the model refers to it.
    pub key: String,
    pub name: String,
    pub branch: Option<String>,
}

fn state_en(state: AttentionState) -> &'static str {
    match state {
        AttentionState::Idle => "idle",
        AttentionState::Working => "working",
        AttentionState::NeedsApproval => "needs approval",
        AttentionState::Error => "error",
        AttentionState::DoneUnread => "done",
    }
}

/// The user turn. Stable parts first (PROJECTS, SESSIONS) so the cacheable prefix only
/// changes when the workspace does; SELECTED, LAST and REQUEST come last.
/// `last` is `(user request, your reply, you were interrupted)`.
pub fn user_message(
    projects: &[ProjectLine],
    selected: Option<usize>,
    agents: &[AgentLine],
    last: Option<(&str, &str, bool)>,
    request: &str,
) -> String {
    let mut out = String::from("PROJECTS:\n");
    if projects.is_empty() {
        out.push_str("none\n");
    }
    for p in projects {
        match &p.branch {
            Some(b) => out.push_str(&format!("{} · {} · {b}\n", p.key, p.name)),
            None => out.push_str(&format!("{} · {}\n", p.key, p.name)),
        }
    }
    out.push_str("SESSIONS:\n");
    if agents.is_empty() {
        out.push_str("none\n");
    }
    for a in agents {
        let mut tags = vec![agent_fr(a.kind), state_en(a.state)];
        if a.isolated {
            tags.push("worktree");
        }
        if let Some(p) = projects.iter().find(|p| p.name == a.project) {
            tags.push(&p.key);
        }
        out.push_str(&format!(
            "{}. [{}] {} — {}\n",
            a.pane + 1,
            tags.join(" · "),
            crate::session::one_line(&a.title, 60),
            crate::session::one_line(&a.snippet, 80),
        ));
    }
    match selected.and_then(|i| projects.get(i)) {
        Some(p) => out.push_str(&format!("SELECTED: {}\n", p.key)),
        None => out.push_str("SELECTED: none\n"),
    }
    if let Some((user, master, interrupted)) = last {
        let user = crate::session::one_line(user, 160);
        let master = crate::session::one_line(master, 160);
        if interrupted {
            out.push_str(&format!("LAST: user: {user} / you (interrupted after): \"{master}\"\n"));
        } else {
            out.push_str(&format!("LAST: user: {user} / you: {master}\n"));
        }
    }
    out.push_str(&format!("REQUEST: {}", request.trim()));
    out
}

const RESULT_FOOTER: &str = "End your final message with one line: RESULT: <what changed, ≤2 sentences, in French>.";

/// The brief sent to an agent, ending with the RESULT instruction (added once).
pub fn with_result_footer(prompt: &str) -> String {
    if prompt.contains("RESULT:") {
        return prompt.to_string();
    }
    format!("{}\n\n{RESULT_FOOTER}", prompt.trim_end())
}

/// The last `RESULT:` line of an agent's final message, markdown stripped.
pub fn result_line(text: &str) -> Option<String> {
    text.lines().rev().find_map(|line| {
        let clean: String = line.chars().filter(|c| !matches!(c, '*' | '`')).collect();
        let clean = clean.trim();
        let head = clean.get(..7)?;
        if !head.eq_ignore_ascii_case("result:") {
            return None;
        }
        let rest = clean[7..].trim();
        (!rest.is_empty()).then(|| crate::session::one_line(rest, 220))
    })
}

#[derive(Debug, Clone, PartialEq)]
pub enum MasterAction {
    Launch { kind: AgentKind, project: Option<String>, isolated: bool, title: String, prompt: String },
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
    project: Option<String>,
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
                project: a.project.map(|p| p.trim().to_string()).filter(|p| !p.is_empty()),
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

/// Parse the `result` object of `claude -p`. Every token is counted, cached ones included.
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
/// Streamed, so the voice can start before the reply is complete.
pub fn cli_args(model: &str, user: &str) -> Vec<String> {
    [
        "-p", user, "--model", model, "--system-prompt", SYSTEM_PROMPT, "--tools", "", "--strict-mcp-config",
        "--setting-sources", "", "--no-session-persistence", "--output-format", "stream-json", "--verbose",
        "--include-partial-messages",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

/// `pid` once the call was killed.
const KILLED: i32 = -1;

/// Lets the UI kill a Master call in flight, with everything it spawned.
#[derive(Debug, Clone, Default)]
pub struct CallHandle(Arc<AtomicI32>);

impl CallHandle {
    pub fn is_killed(&self) -> bool {
        self.0.load(Ordering::SeqCst) == KILLED
    }

    pub fn kill(&self) {
        let pid = self.0.swap(KILLED, Ordering::SeqCst);
        if pid > 0 {
            // SAFETY: the child was spawned as leader of its own group; signals only.
            unsafe { libc::kill(-pid, libc::SIGTERM) };
        }
    }

    /// Record the running child; false when the call was killed meanwhile.
    fn running(&self, pid: i32) -> bool {
        self.0.compare_exchange(0, pid, Ordering::SeqCst, Ordering::SeqCst).is_ok()
    }

    /// The child is reaped: its pid must not be signalled any more.
    fn finished(&self, pid: i32) {
        let _ = self.0.compare_exchange(pid, 0, Ordering::SeqCst, Ordering::SeqCst);
    }
}

const CANCELLED: &str = "Appel au modèle annulé.";

/// Reads the `"say"` string out of the reply while it streams, sentence by sentence.
#[derive(Debug, Default)]
pub struct SayStream {
    buf: String,
    /// Bytes of the decoded `say` already returned.
    emitted: usize,
    done: bool,
}

impl SayStream {
    /// Add a text delta; returns the sentences it completed.
    pub fn push(&mut self, delta: &str) -> Vec<String> {
        let mut out = Vec::new();
        if self.done {
            return out;
        }
        self.buf.push_str(delta);
        let Some((say, closed)) = decode_say(&self.buf) else { return out };
        let mut start = self.emitted;
        let mut chars = say[start..].char_indices().peekable();
        while let Some((i, c)) = chars.next() {
            if matches!(c, '.' | '?' | '!' | '…') && chars.peek().is_some_and(|(_, n)| n.is_whitespace()) {
                let end = self.emitted + i + c.len_utf8();
                out.push(say[start..end].trim().to_string());
                start = end;
            }
        }
        if closed {
            out.push(say[start..].trim().to_string());
            start = say.len();
            self.done = true;
        }
        self.emitted = start;
        out.retain(|s| !s.is_empty());
        out
    }
}

/// The `"say"` value as far as `buf` goes, and whether its closing quote arrived.
/// A split escape is left for the next delta.
fn decode_say(buf: &str) -> Option<(String, bool)> {
    let body = buf.match_indices("\"say\"").find_map(|(i, key)| {
        buf[i + key.len()..].trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')
    })?;
    let mut out = String::new();
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some((out, true)),
            '\\' => {
                let Some(escaped) = chars.next() else { break };
                match escaped {
                    'n' | 't' | 'r' => out.push(' '),
                    'b' | 'f' => {}
                    'u' => {
                        let Some(c) = unicode_escape(&mut chars) else { break };
                        out.push(c);
                    }
                    other => out.push(other),
                }
            }
            c => out.push(c),
        }
    }
    Some((out, false))
}

/// The character of `\uXXXX` (surrogate pairs included); `None` while incomplete.
fn unicode_escape(chars: &mut std::str::Chars) -> Option<char> {
    fn hex(chars: &mut std::str::Chars) -> Option<u32> {
        let digits: String = chars.take(4).collect();
        (digits.len() == 4).then(|| u32::from_str_radix(&digits, 16).unwrap_or(0xFFFD))
    }
    let mut code = hex(chars)?;
    if (0xD800..0xDC00).contains(&code) {
        if chars.next()? != '\\' || chars.next()? != 'u' {
            return Some('\u{FFFD}');
        }
        let low = hex(chars)?;
        code = 0x10000 + ((code - 0xD800) << 10) + (low.wrapping_sub(0xDC00) & 0x3FF);
    }
    Some(char::from_u32(code).unwrap_or('\u{FFFD}'))
}

/// What is left of `say` to read aloud after `spoken` was said. Words are compared
/// normalized; when `say` does not start with `spoken`, all of it is left.
pub fn unspoken(say: &str, spoken: &str) -> String {
    let heard = normalize(spoken);
    let mut heard = heard.split(' ').filter(|w| !w.is_empty()).peekable();
    let mut words = say.split_whitespace().peekable();
    while heard.peek().is_some() {
        let Some(word) = words.next() else { return say.trim().to_string() };
        for part in normalize(word).split(' ').filter(|w| !w.is_empty()) {
            if heard.next() != Some(part) {
                return say.trim().to_string();
            }
        }
    }
    // Lone punctuation ("?") left at the seam was said with the sentence before it.
    if !spoken.trim().is_empty() {
        while words.peek().is_some_and(|w| normalize(w).is_empty()) {
            words.next();
        }
    }
    words.collect::<Vec<_>>().join(" ")
}

/// One line of `--output-format stream-json`: text deltas feed `say`, the result line is returned.
fn stream_line(line: &str, say: &mut SayStream, on_sentence: &mut impl FnMut(String)) -> Option<Result<CallOutcome, String>> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    match v["type"].as_str()? {
        "stream_event" => {
            let delta = &v["event"]["delta"];
            if delta["type"] == "text_delta"
                && let Some(text) = delta["text"].as_str()
            {
                say.push(text).into_iter().for_each(on_sentence);
            }
            None
        }
        "result" => Some(parse_cli_output(line)),
        _ => None,
    }
}

/// Run the Master call, handing over each sentence of `say` as soon as it is complete.
/// Blocking: run on a background executor.
pub fn call_streaming(
    model: &str,
    user: &str,
    handle: &CallHandle,
    mut on_sentence: impl FnMut(String),
) -> Result<CallOutcome, String> {
    if handle.is_killed() {
        return Err(CANCELLED.into());
    }
    let dir = std::env::temp_dir().join("agentdeck-master");
    let _ = std::fs::create_dir_all(&dir);
    let mut child = Command::new(ClaudeBackend::default().bin())
        .args(cli_args(model, user))
        .current_dir(&dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|e| format!("Impossible de lancer claude : {e}"))?;
    let pid = child.id() as i32;
    if !handle.running(pid) {
        // SAFETY: our own child, not yet reaped.
        unsafe { libc::kill(-pid, libc::SIGTERM) };
    }
    // Drained aside so a chatty stderr never blocks the child.
    let stderr = child.stderr.take().map(|mut pipe| {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = pipe.read_to_string(&mut text);
            text
        })
    });
    let mut say = SayStream::default();
    let mut outcome = None;
    if let Some(stdout) = child.stdout.take() {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(result) = stream_line(&line, &mut say, &mut on_sentence) {
                outcome = Some(result);
            }
        }
    }
    let _ = child.wait();
    handle.finished(pid);
    let err = stderr.and_then(|t| t.join().ok()).unwrap_or_default();
    if handle.is_killed() {
        return Err(CANCELLED.into());
    }
    outcome.unwrap_or_else(|| Err(format!("Le Master n'a pas répondu : {}", crate::session::one_line(&err, 140))))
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
        assert_eq!(finished_briefing(&a, 3, 120, 30, None), "L'agent 2 (Export PDF) a terminé : 3 fichiers modifiés, plus 120, moins 30.");
        assert_eq!(finished_briefing(&a, 1, 4, 0, None), "L'agent 2 (Export PDF) a terminé : 1 fichier modifié, plus 4, moins 0.");
        assert!(finished_briefing(&a, 0, 0, 0, None).contains("J'ai ajouté le bouton."));
        let w = agent(2, "Tests", AttentionState::NeedsApproval);
        assert_eq!(status_briefing(&[w.clone()]), "L'agent 3 (Tests) attend une validation pour Bash.");
        assert!(approval_briefing(&w, "Bash").contains("au clic"));
        assert!(approval_briefing(&w, "Read").contains("autorise"));
        assert_eq!(status_briefing(&[]), "Aucun agent n'est lancé pour l'instant.");
    }

    #[test]
    fn briefing_uses_the_agents_result_line() {
        let a = agent(1, "Export PDF", AttentionState::DoneUnread);
        assert_eq!(
            finished_briefing(&a, 0, 0, 0, Some("Export PDF ajouté.")),
            "L'agent 2 (Export PDF) a terminé : Export PDF ajouté."
        );
        assert_eq!(
            finished_briefing(&a, 3, 120, 30, Some("Export PDF ajouté.")),
            "L'agent 2 (Export PDF) a terminé : Export PDF ajouté, 3 fichiers modifiés."
        );
        assert!(finished_briefing(&a, 1, 4, 0, Some("  ")).contains("plus 4"));
        let err = agent(1, "Export PDF", AttentionState::Error);
        assert!(finished_briefing(&err, 1, 4, 0, Some("ok")).contains("erreur"));
    }

    fn projects() -> Vec<ProjectLine> {
        vec![
            ProjectLine { key: "P1".into(), name: "MyAgentApp".into(), branch: Some("main".into()) },
            ProjectLine { key: "P2".into(), name: "Site Vitrine".into(), branch: None },
            ProjectLine { key: "P3".into(), name: "Site Admin".into(), branch: Some("dev".into()) },
        ]
    }

    #[test]
    fn user_message_is_one_line_per_session() {
        let agents = [agent(0, "Export PDF", AttentionState::Working)];
        let msg = user_message(&projects(), Some(0), &agents, None, "Ajoute un export");
        assert_eq!(
            msg,
            "PROJECTS:\nP1 · MyAgentApp · main\nP2 · Site Vitrine\nP3 · Site Admin · dev\nSESSIONS:\n\
             1. [Claude · working · worktree · P1] Export PDF — J'ai ajouté le bouton.\nSELECTED: P1\nREQUEST: Ajoute un export"
        );
        let none = user_message(&[], None, &[], None, " go ");
        assert_eq!(none, "PROJECTS:\nnone\nSESSIONS:\nnone\nSELECTED: none\nREQUEST: go");
    }

    #[test]
    fn user_message_prefix_is_stable_when_only_the_tail_changes() {
        let agents = [agent(0, "Export PDF", AttentionState::Working)];
        let a = user_message(&projects(), Some(0), &agents, None, "Ajoute un export");
        let b = user_message(&projects(), Some(2), &agents, Some(("avant", "ok", false)), "Autre chose");
        let cut = |m: &str| m[..m.find("SELECTED:").unwrap()].to_string();
        assert_eq!(cut(&a), cut(&b));
        assert!(b.contains("SELECTED: P3\nLAST: user: avant / you: ok\nREQUEST: Autre chose"));
        let interrupted = user_message(&projects(), None, &[], Some(("va sur", "Je lance un", true)), "x");
        assert!(interrupted.contains("LAST: user: va sur / you (interrupted after): \"Je lance un\"\n"));
    }

    #[test]
    fn result_footer_is_added_once() {
        let once = with_result_footer("Fix the bug.\n");
        assert!(once.starts_with("Fix the bug.\n\nEnd your final message with one line: RESULT:"));
        assert_eq!(with_result_footer(&once), once);
        assert_eq!(with_result_footer("Do X. RESULT: done"), "Do X. RESULT: done");
    }

    #[test]
    fn result_line_variants() {
        assert_eq!(result_line("Done.\nRESULT: Export PDF ajouté."), Some("Export PDF ajouté.".into()));
        assert_eq!(result_line("**RESULT:** Bouton ajouté.\n"), Some("Bouton ajouté.".into()));
        assert_eq!(result_line("`result: ok`"), Some("ok".into()));
        assert_eq!(result_line("RESULT: first\nsome text\nRESULT: last"), Some("last".into()));
        assert_eq!(result_line("RESULT:   \nnothing"), None);
        assert_eq!(result_line("no marker here"), None);
        assert_eq!(result_line("é"), None);
        let long = format!("RESULT: {}", "mot ".repeat(100));
        assert!(result_line(&long).unwrap().chars().count() <= 221);
    }

    #[test]
    fn resolve_project_by_key_name_and_fuzzy() {
        let p = projects();
        assert_eq!(resolve_project(Some("P2"), &p, None), Ok(1));
        assert_eq!(resolve_project(Some("p3"), &p, None), Ok(2));
        assert_eq!(resolve_project(Some("1"), &p, Some(2)), Ok(0));
        assert_eq!(resolve_project(Some("myagentapp"), &p, None), Ok(0));
        assert_eq!(resolve_project(Some("Site vitrine"), &p, None), Ok(1));
        assert_eq!(resolve_project(Some("my agent"), &p, None), Ok(0));
        assert_eq!(resolve_project(Some("le projet vitrine"), &p, None), Ok(1));
        assert_eq!(resolve_project(Some("admin"), &p, None), Ok(2));
        assert_eq!(resolve_project(Some("P9"), &p, Some(0)), Err(ProjectPick::Unknown));
        assert_eq!(resolve_project(Some("zzz"), &p, Some(0)), Err(ProjectPick::Unknown));
    }

    #[test]
    fn resolve_project_reports_ambiguity() {
        let p = projects();
        assert_eq!(resolve_project(Some("site"), &p, None), Err(ProjectPick::Ambiguous(vec![1, 2])));
        assert_eq!(resolve_project(Some("le site"), &p, Some(0)), Err(ProjectPick::Ambiguous(vec![1, 2])));
    }

    #[test]
    fn resolve_project_defaults_to_selected_or_the_only_project() {
        let p = projects();
        assert_eq!(resolve_project(None, &p, Some(2)), Ok(2));
        assert_eq!(resolve_project(Some("  "), &p, Some(1)), Ok(1));
        assert_eq!(resolve_project(None, &p, None), Err(ProjectPick::Unknown));
        assert_eq!(resolve_project(None, &p, Some(9)), Err(ProjectPick::Unknown));
        assert_eq!(resolve_project(None, &p[..1], None), Ok(0));
        assert_eq!(resolve_project(Some("zzz"), &p[..1], None), Ok(0));
        assert_eq!(resolve_project(None, &[], None), Err(ProjectPick::Unknown));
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
                project: None,
                isolated: true,
                title: "Export PDF".into(),
                prompt: "Ajoute l'export.".into()
            })
        );
        let with_project = parse_reply(
            r#"{"say":"ok","action":{"type":"launch","project":" P2 ","prompt":"Fais X"}}"#,
        );
        assert!(matches!(with_project.action, Some(MasterAction::Launch { project: Some(ref p), .. }) if p == "P2"));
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
        let a = cli_args("sonnet", "hello");
        let joined = a.join(" ");
        assert!(joined.contains("--tools  --strict-mcp-config"));
        assert!(joined.contains("--setting-sources  --no-session-persistence"));
        assert!(a.windows(2).any(|w| w[0] == "--model" && w[1] == "sonnet"));
        assert!(a.windows(2).any(|w| w[0] == "--output-format" && w[1] == "stream-json"));
        assert!(joined.contains("--verbose --include-partial-messages"));
    }

    fn stream(deltas: &[&str]) -> Vec<String> {
        let mut s = SayStream::default();
        deltas.iter().flat_map(|d| s.push(d)).collect()
    }

    #[test]
    fn say_stream_emits_sentences_across_split_deltas() {
        let mut s = SayStream::default();
        assert!(s.push("{\"sa").is_empty());
        assert!(s.push("y\":").is_empty());
        assert!(s.push("\"Je lan").is_empty());
        assert!(s.push("ce un agent.").is_empty(), "no space yet: could be 3.5");
        assert_eq!(s.push(" On y"), ["Je lance un agent."]);
        assert_eq!(s.push(" va ?\",\"action\":null}"), ["On y va ?"]);
        assert!(s.push("\"say\":\"encore. \"").is_empty());
    }

    #[test]
    fn say_stream_decodes_split_escapes() {
        assert_eq!(stream(&[r#"{"say":"Dis \"#, r#""go\" \u00"#, r#"e0 moi\nvite"}"#]), ["Dis \"go\" à moi vite"]);
        assert_eq!(stream(&[r#"{"say":"ok \ud83d"#, r#"\ude00"}"#]), ["ok \u{1F600}"]);
    }

    #[test]
    fn say_stream_handles_fences_and_empty_say() {
        assert_eq!(stream(&["```json\n{ \"say\" : \"Prêt ! Encore… ", "\"}\n```"]), ["Prêt !", "Encore…"]);
        assert!(stream(&[r#"{"say":"","action":null}"#]).is_empty());
        assert!(stream(&["Peux-tu préciser ? Merci."]).is_empty());
    }

    #[test]
    fn only_the_unspoken_remainder_is_left() {
        assert_eq!(unspoken("Je lance un agent. On y va ?", "Je lance un agent."), "On y va ?");
        assert_eq!(unspoken("Je lance un agent. On y va ?", "Je lance un agent. On y va ?"), "");
        assert_eq!(unspoken("C'est prêt !", "C'est prêt"), "");
        assert_eq!(unspoken("Tout va bien.", ""), "Tout va bien.");
        assert_eq!(unspoken("Sur quel projet : A ou B ?", "Je lance un agent."), "Sur quel projet : A ou B ?");
        assert_eq!(unspoken("Oui.", "Oui. Et encore."), "Oui.");
    }

    #[test]
    fn a_whole_stream_yields_sentences_then_the_tokens() {
        let delta = |t: &str| {
            serde_json::json!({"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":t}}})
                .to_string()
        };
        let lines = [
            r#"{"type":"system","subtype":"init"}"#.to_string(),
            delta("{\"say\":\"Je lance. "),
            delta("On y va ?\",\"action\":null}"),
            r#"{"type":"result","is_error":false,"result":"{\"say\":\"Je lance. On y va ?\",\"action\":null}","usage":{"input_tokens":5,"output_tokens":20,"cache_read_input_tokens":600}}"#.to_string(),
        ];
        let (mut say, mut heard, mut outcome) = (SayStream::default(), Vec::new(), None);
        for line in &lines {
            if let Some(o) = stream_line(line, &mut say, &mut |s| heard.push(s)) {
                outcome = Some(o.unwrap());
            }
        }
        assert_eq!(heard, ["Je lance.", "On y va ?"]);
        let outcome = outcome.unwrap();
        assert_eq!(outcome.tokens, 625);
        assert_eq!(parse_reply(&outcome.text).say, "Je lance. On y va ?");
    }

    #[test]
    fn a_killed_handle_never_runs_a_call() {
        let handle = CallHandle::default();
        handle.kill();
        assert!(handle.is_killed());
        assert!(!handle.running(123));
        assert_eq!(call_streaming("sonnet", "x", &handle, |_| {}), Err(CANCELLED.to_string()));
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
        assert_eq!(model("nope").id, "sonnet");
        assert_eq!(model("haiku").id, "sonnet");
    }
}
