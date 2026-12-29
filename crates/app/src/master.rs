//! Master: the conductor the user talks to. It routes locally whenever it can
//! (0 token) and only calls a model for open requests, with a fresh, compact
//! context each time so it never costs more than writing the brief yourself.

use crate::i18n::t;
use std::io::{BufRead as _, BufReader, Read as _};
#[cfg(unix)]
use std::os::unix::process::CommandExt as _;
use std::process::Stdio;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::Arc;

use agentdeck_claude::ClaudeBackend;
use agentdeck_core::AgentKind;
use serde::Deserialize;

use crate::attention::AttentionState;
use crate::master_memory::Memory;

// ---- models ---------------------------------------------------------------------------

/// A model the Master may run on. Only open requests reach it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MasterModel {
    /// Value passed to `claude --model`.
    pub id: &'static str,
    pub label: &'static str,
    /// In French: `about` gives it in the language of the app.
    pub note: &'static str,
}

impl MasterModel {
    pub fn about(self) -> &'static str {
        match self.note {
            "Rapide et sûr, par défaut" => t("Rapide et sûr, par défaut", "Fast and reliable, the default"),
            "Équilibré" => t("Équilibré", "Balanced"),
            "Consignes plus fines" => t("Consignes plus fines", "Sharper briefs"),
            "Le plus capable" => t("Le plus capable", "Most capable"),
            "Consignes plus fines, dernière version" => t("Consignes plus fines, dernière version", "Sharper briefs, latest version"),
            other => other,
        }
    }
}

pub const MODELS: [MasterModel; 5] = [
    MasterModel { id: "claude-sonnet-5-6", label: "Sonnet 5.6", note: "Rapide et sûr, par défaut" },
    MasterModel { id: "sonnet", label: "Sonnet", note: "Équilibré" },
    MasterModel { id: "opus", label: "Opus", note: "Consignes plus fines" },
    MasterModel { id: "fable", label: "Fable", note: "Le plus capable" },
    MasterModel { id: "claude-opus-5-6", label: "Opus 5.6", note: "Consignes plus fines, dernière version" },
];

/// Best of 20 typical French requests, three tries each, at low effort.
pub const DEFAULT_MODEL: &str = "claude-sonnet-5-6";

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
    if cap == 0 { t("Illimité", "Unlimited").into() } else { format!("{}k", cap / 1000) }
}

/// "12,4k" / "860".
pub fn tokens_label(n: u64) -> String {
    if n < 1000 {
        n.to_string()
    } else {
        let k = n as f64 / 1000.0;
        let s = if k < 10.0 { format!("{k:.1}") } else { format!("{k:.0}") };
        let s = s.trim_end_matches(".0");
        if crate::i18n::is_en() { format!("{s}k") } else { format!("{}k", s.replace('.', ",")) }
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
    /// The agent last launched, written to or heard from: "dis-lui" means this one.
    pub latest: bool,
    /// Tool waiting for approval, when `state` is `NeedsApproval`.
    pub approval_tool: Option<String>,
    /// Where the Master's job stands once the agent stopped working ("fusionné dans main").
    pub job: Option<String>,
}

fn state_fr(state: AttentionState) -> &'static str {
    match state {
        AttentionState::Idle => t("en attente", "idle"),
        AttentionState::Working => t("en cours", "working"),
        AttentionState::NeedsApproval => t("attend une validation", "needs approval"),
        AttentionState::Error => t("en erreur", "in error"),
        AttentionState::DoneUnread => t("a terminé", "done"),
    }
}

fn agent_fr(kind: AgentKind) -> &'static str {
    crate::theme::agent_name(kind)
}

/// Spoken name of a session: "l'agent 2 (export PDF)".
pub fn spoken_name(a: &AgentLine) -> String {
    let title = crate::session::one_line(&a.title, 40);
    if agentdeck_store::is_placeholder_title(&title) {
        tr!("l'agent {}", "agent {}", a.pane + 1)
    } else {
        tr!("l'agent {} ({title})", "agent {} ({title})", a.pane + 1)
    }
}

// ---- local routing (0 token) ----------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub enum Route {
    /// Stop the agent in `pane`.
    Stop(usize),
    /// Stop every agent the Master runs.
    StopAll,
    /// Merge the finished work of `pane` (or the only one waiting).
    Merge(Option<usize>),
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
    /// End the voice call.
    HangUp,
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

const STOP: &[&str] = &["stop", "stoppe", "arrete", "annule", "interromps"];
const STOP_ALL: &[&str] = &[
    "arrete tout", "stop tout", "stoppe tout", "annule tout", "arrete tous les agents", "stoppe tous les agents",
    "arrete les agents", "stoppe les agents",
];
const MERGE: &[&str] = &["fusionne", "merge", "fusionner"];

/// What is left of a goodbye once its polite words are gone.
const HANG_UP: &[&str] = &[
    "raccroche", "raccrocher", "raccrochez", "raccroche le telephone", "raccroche l'appel", "termine l'appel", "terminer l'appel",
    "arrete l'appel", "arreter l'appel", "coupe l'appel", "couper l'appel", "fin de l'appel", "fin d'appel", "au revoir",
];
const POLITE: &[&str] = &[
    "ok", "okay", "oui", "allez", "bon", "c'est", "tout", "voila", "parfait", "super", "merci", "beaucoup", "master", "tu", "peux", "on",
    "vas", "y", "maintenant", "la", "stp", "s'il", "te", "plait", "et", "alors", "donc", "puis", "je", "vais",
];

// English orders, same rules. Only whole, short sentences: "don't stop" or "not yet" match none.

const CONFIRM_EN: &[&str] = &[
    "go", "go ahead", "go for it", "do it", "yes", "yeah", "yep", "ok", "okay", "sure", "confirm", "launch", "launch it",
    "start", "start it", "let's go", "ok go", "yes go", "yes go ahead", "yes do it",
];
const CANCEL_EN: &[&str] = &["cancel", "cancel that", "no", "no thanks", "never mind", "nevermind", "forget it", "not now", "drop it"];
const SILENCE_EN: &[&str] = &["stop", "stop talking", "quiet", "be quiet", "silence", "shush", "hush", "shut up"];
const APPROVE_EN: &[&str] = &["approve", "allow", "accept", "permit", "authorize", "authorise"];
const DENY_EN: &[&str] = &["deny", "refuse", "reject", "block"];
/// What may follow "approve" or "deny" when no agent is named.
const THAT_EN: &[&str] = &["", "it", "that", "this", "the command", "the request", "that command", "that request"];
const STATUS_EN: &[&str] = &[
    "status", "status report", "status update", "agent status", "agents status", "what's the status", "what is the status",
    "where are we", "where are we at", "what's new", "any news", "give me a status update", "give me an update", "update me",
    "sum it up", "summary", "how's it going",
];
const STOP_EN: &[&str] = &["stop", "cancel", "halt", "interrupt", "kill"];
const STOP_ALL_EN: &[&str] = &[
    "stop everything", "stop all", "cancel everything", "cancel all", "halt everything", "stop all agents", "stop all the agents",
    "stop the agents",
];
const MERGE_EN: &[&str] = &["merge"];
const HANG_UP_EN: &[&str] = &[
    "hang up", "hang up the phone", "hang up the call", "end call", "end the call", "end this call", "stop the call",
    "drop the call", "goodbye", "bye", "bye bye",
];
const POLITE_EN: &[&str] = &[
    "ok", "okay", "yes", "yeah", "alright", "all", "right", "well", "that's", "it", "everything", "perfect", "great", "super",
    "thanks", "thank", "you", "very", "much", "master", "can", "could", "we", "now", "please", "and", "so", "then", "good",
];

/// The orders understood without a model, in one language.
struct Orders {
    /// Polite words that may trail an order, stripped in this order.
    thanks: &'static [&'static str],
    confirm: &'static [&'static str],
    cancel: &'static [&'static str],
    silence: &'static [&'static str],
    approve: &'static [&'static str],
    deny: &'static [&'static str],
    status: &'static [&'static str],
    stop: &'static [&'static str],
    stop_all: &'static [&'static str],
    merge: &'static [&'static str],
    /// What may follow "merge" to mean all that waits.
    merge_all: &'static [&'static str],
    hang_up: &'static [&'static str],
    polite: &'static [&'static str],
}

const FRENCH: Orders = Orders {
    thanks: &[" merci", " stp", " s'il te plait"],
    confirm: CONFIRM,
    cancel: CANCEL,
    silence: SILENCE,
    approve: APPROVE,
    deny: DENY,
    status: STATUS,
    stop: STOP,
    stop_all: STOP_ALL,
    merge: MERGE,
    merge_all: &["", "le", "tout"],
    hang_up: HANG_UP,
    polite: POLITE,
};

const ENGLISH: Orders = Orders {
    thanks: &[" please", " thank you", " thanks"],
    confirm: CONFIRM_EN,
    cancel: CANCEL_EN,
    silence: SILENCE_EN,
    approve: APPROVE_EN,
    deny: DENY_EN,
    status: STATUS_EN,
    stop: STOP_EN,
    stop_all: STOP_ALL_EN,
    merge: MERGE_EN,
    merge_all: &["", "it", "that", "them", "all", "everything"],
    hang_up: HANG_UP_EN,
    polite: POLITE_EN,
};

/// "Merci, tu peux raccrocher" and the like, never "ne raccroche pas".
fn is_hang_up(norm: &str, orders: &Orders) -> bool {
    let words: Vec<&str> = norm.split(' ').collect();
    let start = words.iter().take_while(|w| orders.polite.contains(w)).count();
    let end = words[start..].iter().rev().take_while(|w| orders.polite.contains(w)).count();
    orders.hang_up.contains(&words[start..words.len() - end].join(" ").as_str())
}

fn starts_with_word(text: &str, word: &str) -> bool {
    text == word || text.strip_prefix(word).is_some_and(|rest| rest.starts_with(' '))
}

/// "deux" / "deuxieme" / "2", for the few agents one can have.
fn number(word: &str) -> Option<usize> {
    const WORDS: [(&str, &str); 8] = [
        ("un", "premier"), ("deux", "deuxieme"), ("trois", "troisieme"), ("quatre", "quatrieme"),
        ("cinq", "cinquieme"), ("six", "sixieme"), ("sept", "septieme"), ("huit", "huitieme"),
    ];
    const WORDS_EN: [(&str, &str); 8] = [
        ("one", "first"), ("two", "second"), ("three", "third"), ("four", "fourth"),
        ("five", "fifth"), ("six", "sixth"), ("seven", "seventh"), ("eight", "eighth"),
    ];
    let words = if crate::i18n::is_en() { WORDS_EN } else { WORDS };
    let spelled = words.iter().position(|(a, b)| *a == word || *b == word).map(|i| i + 1);
    spelled.or_else(|| word.parse().ok()).filter(|n| (1..=99).contains(n))
}

/// Pane named by its number only ("l'agent 2", "2").
fn numbered_target(words: &str, agents: &[AgentLine]) -> Option<usize> {
    let tokens: Vec<&str> = words.split(' ').collect();
    for (i, tok) in tokens.iter().enumerate() {
        let num = number(tok);
        let after_label = i > 0 && matches!(tokens[i - 1], "agent" | "session" | "panneau" | "pane" | "l'agent");
        if let Some(n) = num
            && (after_label || tokens.len() == 1)
            && agents.iter().any(|a| a.pane + 1 == n)
        {
            return Some(n - 1);
        }
    }
    None
}

/// Pane an English order names, and nothing more: "stop agent 2 now", never "cancel session 2 timeout".
fn only_target(rest: &str, agents: &[AgentLine]) -> Option<usize> {
    let rest = rest.strip_prefix("the ").unwrap_or(rest);
    let rest = rest.strip_suffix(" now").unwrap_or(rest);
    (rest.split(' ').count() <= 2).then(|| numbered_target(rest, agents)).flatten()
}

/// Pane named in `words` ("agent 2", "session 2", "2", or a title/project word).
fn target_in(words: &str, agents: &[AgentLine]) -> Option<usize> {
    if let Some(pane) = numbered_target(words, agents) {
        return Some(pane);
    }
    let tokens: Vec<&str> = words.split(' ').collect();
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

const HIM: &[&str] = &["dis lui ", "demande lui ", "reponds lui ", "ecris lui "];

const HIM_EN: &[&str] =
    &["tell him ", "tell her ", "tell it ", "ask him ", "ask her ", "ask it ", "reply to him ", "reply to her ", "reply to it "];

/// "tell agent 2 to run the tests". "tell" and "ask" open ordinary requests too, so the
/// target has to say it is an agent.
fn split_addressed_en(norm: &str, raw: &str) -> Option<(String, String)> {
    let message = |rest: &str| {
        let msg = ["to ", "that "].iter().find_map(|sep| rest.strip_prefix(sep)).unwrap_or(rest).trim();
        (!msg.is_empty()).then(|| original_tail(raw, msg).unwrap_or_else(|| msg.to_string()))
    };
    if let Some(rest) = HIM_EN.iter().find_map(|l| norm.strip_prefix(l)) {
        return Some(("lui".to_string(), message(rest)?));
    }
    let rest = ["tell ", "ask "].iter().find_map(|l| norm.strip_prefix(l))?;
    let words: Vec<&str> = rest.strip_prefix("the ").unwrap_or(rest).split(' ').collect();
    let at = words.iter().take(4).position(|w| matches!(*w, "agent" | "session" | "pane"))?;
    let end = match words.get(at + 1).and_then(|w| number(w)) {
        Some(_) => at + 2,
        // "the export agent", "the second agent": named by what comes before. "one agent" is any.
        None if at > 0 && words[0] != "one" => at + 1,
        None => return None,
    };
    let target = if end == at + 1 { &words[..at] } else { &words[..end] };
    Some((target.join(" "), message(&words[end..].join(" "))?))
}

/// Split "dis à l'agent 2 de lancer les tests" into (target words, message).
fn split_addressed(norm: &str, raw: &str) -> Option<(String, String)> {
    if let Some(rest) = raw.trim().strip_prefix('@') {
        let (target, msg) = rest.split_once(char::is_whitespace)?;
        return Some((normalize(target), msg.trim().to_string()));
    }
    if crate::i18n::is_en() {
        return split_addressed_en(norm, raw);
    }
    // "Dis-lui de ..." names nobody: the caller knows who it is about.
    if let Some(rest) = HIM.iter().find_map(|l| norm.strip_prefix(l)) {
        let msg = ["de ", "d'", "que ", "qu'"].iter().find_map(|sep| rest.strip_prefix(sep)).unwrap_or(rest).trim();
        return (!msg.is_empty()).then(|| ("lui".to_string(), original_tail(raw, msg).unwrap_or_else(|| msg.to_string())));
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
    if normalize(&tail) == norm_tail {
        return Some(tail);
    }
    // "d'ajouter": the message starts after the apostrophe.
    let (_, tail) = tail.split_once(['\'', '’'])?;
    (normalize(tail) == norm_tail).then(|| tail.to_string())
}

/// Decide what an utterance means without calling a model.
pub fn route(text: &str, agents: &[AgentLine], has_proposal: bool) -> Route {
    let en = crate::i18n::is_en();
    let orders = if en { &ENGLISH } else { &FRENCH };
    let norm = normalize(text);
    let mut bare = orders.thanks.iter().fold(norm.as_str(), |t, polite| t.trim_end_matches(polite));
    if en {
        bare = bare.trim_start_matches("please ");
    }
    if orders.silence.contains(&bare) {
        return Route::Silence;
    }
    if is_hang_up(&norm, orders) {
        return Route::HangUp;
    }
    if has_proposal {
        if orders.confirm.contains(&bare) {
            return Route::Confirm;
        }
        if orders.cancel.contains(&bare) {
            return Route::Cancel;
        }
    }
    let waiting = agents.iter().any(|a| a.state == AttentionState::NeedsApproval);
    if waiting {
        // The pane an approval order names. English ones are everyday verbs ("allow users to
        // log in" is work): anything but a bare order goes to the model.
        let named = |words: &[&str]| -> Option<Option<usize>> {
            let word = words.iter().find(|w| starts_with_word(bare, w))?;
            let rest = bare[word.len()..].trim();
            if !en {
                return Some(target_in(rest, agents));
            }
            if THAT_EN.contains(&rest) {
                return Some(None);
            }
            only_target(rest, agents).map(Some)
        };
        if let Some(pane) = named(orders.approve) {
            return Route::Approve(pane);
        }
        if let Some(pane) = named(orders.deny) {
            return Route::Deny(pane);
        }
        if !has_proposal && orders.confirm.contains(&bare) {
            return Route::Approve(None);
        }
    }
    if orders.stop_all.contains(&bare) {
        return Route::StopAll;
    }
    // Only a bare order with a number is local: "arrête l'agent 2 et fais plutôt X" is for the model.
    let ordered = |words: &[&str]| words.iter().find(|w| starts_with_word(bare, w)).map(|w| bare[w.len()..].trim());
    let short = |rest: &str| rest.split(' ').count() <= 3;
    let named = |rest: &str| if en { only_target(rest, agents) } else { numbered_target(rest, agents) };
    if let Some(pane) = ordered(orders.stop).filter(|r| short(r)).and_then(named) {
        return Route::Stop(pane);
    }
    if let Some(rest) = ordered(orders.merge).filter(|r| short(r)) {
        if orders.merge_all.contains(&rest) {
            return Route::Merge(None);
        }
        if let Some(pane) = named(rest) {
            return Route::Merge(Some(pane));
        }
    }
    // French lets words surround a status question; "fix the status bar" is work in English.
    let status = |w: &&str| bare == *w || (!en && (bare.starts_with(&format!("{w} ")) || bare.ends_with(&format!(" {w}"))));
    if orders.status.iter().any(status) {
        return Route::Status;
    }
    if let Some((target, msg)) = split_addressed(&norm, text)
        && let Some(pane) = match target.as_str() {
            "lui" => agents.iter().find(|a| a.latest).map(|a| a.pane),
            target => target_in(target, agents),
        }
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

/// One spoken line per session, then what waits to start. Built from app state only.
/// Above three sessions, those in the same state share a line: a long list is tiring to hear.
pub fn status_briefing(agents: &[AgentLine], waiting: &[String]) -> String {
    if agents.is_empty() && waiting.is_empty() {
        return t("Aucun agent n'est lancé pour l'instant.", "No agent is running yet.").into();
    }
    let mut lines = Vec::new();
    let mut grouped: Vec<(&str, Vec<usize>)> = Vec::new();
    for a in agents {
        let state = match (&a.job, a.state) {
            // The job says more than "a terminé", but never hides a live turn.
            (Some(job), AttentionState::Idle | AttentionState::DoneUnread | AttentionState::Error) => job.as_str(),
            _ => state_fr(a.state),
        };
        if agents.len() > 3 && a.approval_tool.is_none() {
            match grouped.iter_mut().find(|(s, _)| *s == state) {
                Some((_, panes)) => panes.push(a.pane + 1),
                None => grouped.push((state, vec![a.pane + 1])),
            }
            continue;
        }
        let mut line = tr!("{} : {state}", "{}: {state}", capitalize(&spoken_name(a)));
        if let (AttentionState::NeedsApproval, Some(tool)) = (a.state, &a.approval_tool) {
            line.push_str(&tr!(" pour {tool}", " for {tool}"));
        }
        lines.push(format!("{line}."));
    }
    for (state, panes) in grouped {
        let who = match panes.as_slice() {
            [one] => agents.iter().find(|a| a.pane + 1 == *one).map(spoken_name).unwrap_or_default(),
            [first @ .., last] => {
                let first: Vec<String> = first.iter().map(usize::to_string).collect();
                tr!("les agents {} et {last}", "agents {} and {last}", first.join(", "))
            }
            [] => continue,
        };
        lines.push(tr!("{} : {who}.", "{}: {who}.", capitalize(state)));
    }
    match waiting {
        [] => {}
        [one] => lines.push(tr!("En attente : {one}.", "Waiting: {one}.")),
        many => lines.push(tr!("{} en attente : {}.", "{} waiting: {}.", many.len(), many.join(", "))),
    }
    lines.join(" ")
}

/// Spoken when an agent the Master follows finishes a turn outside of any job. `result` is
/// the agent's own `RESULT:` line when it wrote one.
pub fn finished_briefing(a: &AgentLine, result: Option<&str>) -> String {
    let who = capitalize(&spoken_name(a));
    if a.state == AttentionState::Error {
        return tr!("{who} s'est arrêté sur une erreur.", "{who} stopped on an error.");
    }
    let gist = match result.map(str::trim).filter(|r| !r.is_empty()) {
        Some(r) => r.to_string(),
        None => crate::session::one_line(&a.snippet, 110),
    };
    if gist.is_empty() { tr!("{who} a terminé.", "{who} is done.") } else { tr!("{who} a terminé : {gist}", "{who} is done: {gist}") }
}

pub fn approval_briefing(a: &AgentLine, tool: &str) -> String {
    let who = capitalize(&spoken_name(a));
    if tool == agentdeck_core::ASK_TOOL {
        return tr!("{who} te pose une question. Réponds dans sa conversation.", "{who} is asking you a question. Answer in its chat.");
    }
    if tool == agentdeck_core::PLAN_TOOL {
        return tr!("{who} propose un plan. Lis-le dans sa conversation.", "{who} suggests a plan. Read it in its chat.");
    }
    if voice_approvable(tool) {
        tr!("{who} veut utiliser {tool}. Dis « autorise » ou « refuse ».", "{who} wants to use {tool}. Say “approve” or “deny”.")
    } else {
        tr!("{who} demande à utiliser {tool}. Cette action se valide au clic.", "{who} wants to use {tool}. This one has to be approved by clicking.")
    }
}

pub(crate) fn capitalize(s: &str) -> String {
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

pub const SYSTEM_PROMPT: &str = r#"You are the Master of AgentDeck: a voice-first conductor who delegates all work to coding agents. You never code and have no tools.
Act at once: never ask permission or offer to do something, do it. Two exceptions: cases marked ASK below (one short question in "say", "do":[]), and "confirm" at the end.

INPUT
- REQUEST is what the user just said: French speech, transcribed with possible errors (sometimes typed). Infer intent, misheard project and technical names included. Ignore hesitations; when they correct themselves, the last version wins.
- PROJECTS (OTHER PROJECTS: same, use the name), SESSIONS (agents already open, by number) and WAITING TO START are the current state. SELECTED is the project on screen.
- BEFORE is already handled, even when interrupted (only your voice was cut): never redo or repeat it. If it ends with your question, REQUEST is likely the answer: carry out the earlier request with it.
- DONE is finished work, oldest first, also from before the app was last closed. Work launched in BEFORE that is neither in SESSIONS, WAITING TO START nor DONE did not finish: never say it did. "À faire de ton côté" in it is what the user must do themselves: say it whenever they ask about that work.
- ASK if REQUEST is noise or too cut off to tell what is wanted.

OUTPUT: one JSON object on one line, nothing else, "say" first:
{"say":"...","do":[...]}
"say": spoken French, max 20 words: what you are doing, or the answer. Only announce what is in "do". No markdown; projects by name, never "P1".
"do": 0 to 6 of
{"op":"launch","id":"a","project":"P1","title":"2-5 French words","size":"s|m|l","prompt":"..."}
{"op":"send","agent":2,"prompt":"..."}
{"op":"stop","agent":2}
{"op":"merge","agent":2}
{"op":"hangup"}

LAUNCH OR SEND
- Follow-up, correction or question about work a listed session does or did: "send" to it. "Lui" is the session tagged latest. A busy agent reads it when its current work ends; add "now":true only to make it drop that work.
- Anything else to do, or a question that needs the code: "launch". Never guess an answer about the code.
- Status or small talk: answer from the input, "do":[].
- Split a request into independent agents when its parts touch different projects or unrelated areas: they run in parallel. One agent when parts share files.
- project: the one named, else the one the conversation is about, else SELECTED. ASK if several fit equally or the one named is not listed.
- size: s = question or tiny edit, m = normal feature or fix, l = architecture or hard bug.

LAUNCH OPTIONS, omitted by default
- "after":"a": waits for launch "a", placed earlier in the same "do". Only when it needs that result.
- "model", "effort" (faible low, moyen medium, élevé high, très élevé xhigh, maximum max): only when the user names them, on every launch they apply to. Copy the model name and version as said, never correct it.
- "cli":"codex": only when the user names Codex.
- "branch":"name": only when the user names one, with "create":true if it must be new. Else agents work in the project folder, on its current branch.
- "isolated":true: only when the user asks for a separate copy or worktree, never with "branch". Such work is merged once checks pass.

PROMPT, for launch and send
- English, max 90 words: goal, every fact and limit the user gave, done when (a result one can check). Keep names and quoted text as said.
- A launched agent knows nothing of this conversation: spell out what "it" or "that" means. A session knows its own work: send only what is new.
- Never invent file names, causes or requirements. If a word may be misheard, say so in the prompt.
- Agents do not commit, push or deploy unless the prompt says so: write it when the user asked for it, and only then.

OTHER
- Deploy, publish, delete data, force-push: keep "do", add "confirm":true next to it, and "say" asks for a yes. All of "do" then waits for that yes.
- "merge" only when the user asks.
- The user wants the call to end: "hangup", last."#;

/// What `SYSTEM_PROMPT` says of French, and what replaces it in English.
const IN_ENGLISH: &[(&str, &str)] = &[
    ("French speech, transcribed", "English speech, transcribed"),
    ("\"À faire de ton côté\" in it is", "\"To do on your side\" (or \"À faire de ton côté\") in it is"),
    ("spoken French, max 20 words", "spoken English, max 20 words"),
    ("\"title\":\"2-5 French words\"", "\"title\":\"2-5 English words\""),
    ("\"Lui\" is the session tagged latest", "\"Him\", \"her\" or \"it\" is the session tagged latest"),
    ("(faible low, moyen medium, élevé high, très élevé xhigh, maximum max)", "(low, medium, high, very high xhigh, maximum max)"),
];

/// The instructions of the Master, in the language the user speaks to it.
pub fn system_prompt() -> String {
    let french = SYSTEM_PROMPT.to_string();
    if !crate::i18n::is_en() {
        return french;
    }
    IN_ENGLISH.iter().fold(french, |prompt, (from, to)| prompt.replace(from, to))
}

/// A project the Master can launch agents in.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectLine {
    /// "P1", "P2"... as the model refers to it.
    pub key: String,
    pub name: String,
    pub branch: Option<String>,
}

/// Projects described in one request; the others are only named, when none seems to fit.
const MAX_LISTED: usize = 12;
const MAX_NAMED: usize = 60;

/// How well `request` names the project: 2 for its whole name, 1 for one of its words.
fn cited(request: &str, name: &str) -> usize {
    let name = normalize(name);
    let request = format!(" {request} ");
    let tight = name.replace(' ', "");
    if tight.len() >= 3 && (request.contains(&format!(" {name} ")) || request.replace(' ', "").contains(&tight)) {
        return 2;
    }
    usize::from(name.split(' ').any(|w| w.len() >= 4 && request.contains(&format!(" {w} "))))
}

/// The projects worth describing for `request`, best first (indexes into `projects`), and the
/// names of the others when the request does not name any project it could match.
/// `projects` comes in order of preference (recent first).
pub fn pick_projects(
    projects: &[ProjectLine],
    selected: Option<usize>,
    agents: &[AgentLine],
    request: &str,
) -> (Vec<usize>, Vec<String>) {
    let norm = normalize(request);
    let rank = |i: usize| {
        let p = &projects[i];
        let live = agents.iter().any(|a| a.project == p.name);
        (std::cmp::Reverse(cited(&norm, &p.name)), selected != Some(i), !live)
    };
    let mut order: Vec<usize> = (0..projects.len()).collect();
    order.sort_by_key(|i| rank(*i));
    let any_cited = order.first().is_some_and(|i| cited(&norm, &projects[*i].name) > 0);
    let rest = order.split_off(order.len().min(MAX_LISTED));
    let named = if any_cited { Vec::new() } else { rest.iter().take(MAX_NAMED).map(|i| projects[*i].name.clone()).collect() };
    (order, named)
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

/// The user turn: only the projects worth it, one line per session, a short memory.
/// `others` are projects known by name only; `waiting` are jobs not started yet.
pub fn user_message(
    projects: &[ProjectLine],
    others: &[String],
    selected: Option<&str>,
    agents: &[AgentLine],
    waiting: &[String],
    memory: &Memory,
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
    if !others.is_empty() {
        out.push_str(&format!("OTHER PROJECTS (use the name): {}\n", others.join(", ")));
    }
    out.push_str("SESSIONS:\n");
    if agents.is_empty() {
        out.push_str("none\n");
    }
    for a in agents {
        let mut tags = vec![agent_fr(a.kind).to_string(), state_en(a.state).to_string()];
        if let Some(p) = projects.iter().find(|p| p.name == a.project) {
            tags.push(p.key.clone());
        } else if !a.project.is_empty() {
            tags.push(a.project.clone());
        }
        tags.extend(a.job.clone());
        if a.latest {
            tags.push("latest".into());
        }
        out.push_str(&format!(
            "{}. [{}] {} — {}\n",
            a.pane + 1,
            tags.join(" · "),
            crate::session::one_line(&a.title, 60),
            crate::session::one_line(&a.snippet, 80),
        ));
    }
    if !waiting.is_empty() {
        out.push_str(&format!("WAITING TO START: {}\n", waiting.join(", ")));
    }
    out.push_str(&format!("SELECTED: {}\n", selected.unwrap_or("none")));
    if !memory.done.is_empty() {
        out.push_str(&format!("DONE (today is {}):\n", today()));
        for d in &memory.done {
            out.push_str(&format!("{} · {}\n", d.day, d.text));
        }
    }
    for (user, master, interrupted) in &memory.exchanges {
        let user = crate::session::one_line(user, 160);
        let master = crate::session::one_line(master, 160);
        if *interrupted {
            out.push_str(&format!("BEFORE: user: {user} / you (interrupted after): \"{master}\"\n"));
        } else {
            out.push_str(&format!("BEFORE: user: {user} / you: {master}\n"));
        }
    }
    out.push_str(&format!("REQUEST: {}", request.trim()));
    out
}

/// Agents run without approvals: what leaves the machine stays out unless it was asked for.
const ALONE: &str = "Work alone to the end: decide, do not ask. Do not push, deploy, publish, or touch anything outside this folder unless the task says so.";
/// In the project folder, next to the user and maybe other agents.
const SHARED: &str = "You work directly in the user's folder; others may be working in it too. Change only what your task needs, never undo changes you did not make, and do not commit, stash, reset or switch branch unless the task says so. Run the checks that cover your change and fix what you broke.";
const ISOLATED: &str = "Your work is committed and merged for you: do not mention git.";
const RESULT: &str = "End your final message with one line: RESULT: <what changed, one French sentence to be read aloud, max 20 words, no code or file names>.";
const RESULT_EN: &str = "End your final message with one line: RESULT: <what changed, one English sentence to be read aloud, max 20 words, no code or file names>.";

/// The Master only reads these lines: what the user must do has to be in one of its own.
const ACTION: &str = "If the user must do something themselves for this to work or be finished (allow it in Settings, sign in, restart the app, decide...), write it just above that line, one line each: ACTION: <what to do and where, one French sentence to be read aloud, max 25 words>. No ACTION line when there is nothing to do.";
const ACTION_EN: &str = "If the user must do something themselves for this to work or be finished (allow it in Settings, sign in, restart the app, decide...), write it just above that line, one line each: ACTION: <what to do and where, one English sentence to be read aloud, max 25 words>. No ACTION line when there is nothing to do.";

/// The brief sent to an agent, ending with the RESULT and ACTION instructions (added once).
/// `isolated`: it has its own copy of the project.
pub fn with_result_footer(prompt: &str, isolated: bool) -> String {
    let mut out = prompt.to_string();
    let (result, action) = if crate::i18n::is_en() { (RESULT_EN, ACTION_EN) } else { (RESULT, ACTION) };
    if !prompt.contains("RESULT:") {
        out = format!("{}\n\n{ALONE} {}\n{result}", prompt.trim_end(), if isolated { ISOLATED } else { SHARED });
    }
    // Added once, whatever the language was then.
    if !prompt.contains(ACTION) && !prompt.contains(ACTION_EN) {
        out = format!("{}\n{action}", out.trim_end());
    }
    out
}

/// The `ACTION:` lines of an agent's messages: what the user must do, markdown stripped.
pub fn action_lines(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for line in text.lines() {
        let clean: String = line.chars().filter(|c| !matches!(c, '*' | '`')).collect();
        let clean = clean.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '>' | '#'));
        // French puts a space before the colon.
        let Some(rest) = clean.strip_prefix("ACTION").and_then(|r| r.trim_start().strip_prefix(':')) else { continue };
        let action = crate::session::one_line(rest, 200);
        let none = matches!(normalize(&action).as_str(), "" | "aucune" | "aucun" | "aucune action" | "rien" | "none" | "n a" | "no action" | "nothing");
        // "<what to do>" is the instruction itself, quoted.
        if !none && !action.starts_with('<') && !found.contains(&action) {
            found.push(action);
        }
    }
    found
}

/// Opens every report of a work that leaves something to the user.
pub const TODO: &str = "À faire de ton côté";
const TODO_EN: &str = "To do on your side";

/// `text` opens with what the user must do, in either language: it may date from before a switch.
pub fn is_todo(text: &str) -> bool {
    text.starts_with(TODO) || text.starts_with(TODO_EN)
}

/// `text` behind what the user must do: first, so that no shortening drops it.
pub fn with_actions(actions: &[String], text: &str) -> String {
    if actions.is_empty() {
        return text.to_string();
    }
    let actions: Vec<&str> = actions.iter().map(|a| a.trim_end_matches('.')).collect();
    let actions = actions.join(t(" ; ", "; "));
    tr!("{TODO} : {actions}.\n\n{text}", "{TODO_EN}: {actions}.\n\n{text}")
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

/// How much thinking a task deserves: sets the effort of its agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Size {
    Small,
    #[default]
    Medium,
    Large,
}

impl Size {
    fn parse(raw: Option<&str>) -> Self {
        match raw.map(|s| s.trim().to_lowercase()).as_deref().and_then(|s| s.chars().next()) {
            Some('s') => Size::Small,
            Some('l') => Size::Large,
            _ => Size::Medium,
        }
    }

    /// Effort level, the same names for Claude and Codex.
    pub fn effort(self) -> &'static str {
        match self {
            Size::Small => "low",
            Size::Medium => "medium",
            Size::Large => "high",
        }
    }
}

/// The model the user named for an agent, as its CLI wants it: "Opus 5.6" is `claude-opus-5-6`,
/// "Opus" alone the latest one. `None` when it names no model of `kind`.
pub fn agent_model(raw: &str, kind: AgentKind) -> Option<String> {
    let norm = normalize(raw);
    let words: Vec<&str> = norm.split(' ').filter(|w| !matches!(*w, "claude" | "codex" | "modele" | "model" | "version")).collect();
    match kind {
        AgentKind::Codex | AgentKind::Cursor | AgentKind::Copilot => {
            let name = raw.trim().to_lowercase().split_whitespace().collect::<Vec<_>>().join("-");
            (!words.is_empty()).then_some(name)
        }
        AgentKind::Claude => {
            let (family, version) = words.split_first()?;
            if !["opus", "sonnet", "haiku", "fable"].contains(family) {
                return None;
            }
            // Spoken versions come in many shapes: "5.6", "5 6", "5 point 6".
            let version: Vec<&str> = version.iter().copied().filter(|w| *w != "point").collect();
            if !version.iter().all(|w| w.chars().all(|c| c.is_ascii_digit())) {
                return None;
            }
            Some(if version.is_empty() { family.to_string() } else { format!("claude-{family}-{}", version.join("-")) })
        }
    }
}

/// `claude-opus-5-6` as people say it: "Opus 5.6".
pub fn agent_model_label(id: &str) -> String {
    let mut words = id.strip_prefix("claude-").unwrap_or(id).split('-');
    let family = capitalize(words.next().unwrap_or_default());
    if id.starts_with("gpt") {
        return id.to_string();
    }
    let version = words.collect::<Vec<_>>().join(".");
    if version.is_empty() { family } else { format!("{family} {version}") }
}

/// The reasoning level the user named, in French or as the CLI calls it.
pub fn agent_effort(raw: &str) -> Option<&'static str> {
    Some(match normalize(raw).as_str() {
        "low" | "faible" | "bas" | "leger" | "minimal" => "low",
        "medium" | "moyen" | "normal" => "medium",
        "high" | "eleve" | "haut" | "fort" => "high",
        "xhigh" | "x high" | "extra high" | "very high" | "tres eleve" | "tres haut" => "xhigh",
        "max" | "maximum" | "maximal" | "ultra" => "max",
        _ => return None,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub enum MasterAction {
    Launch {
        /// Name other launches of the same reply refer to in `after`.
        id: Option<String>,
        kind: AgentKind,
        project: Option<String>,
        title: String,
        size: Size,
        after: Option<String>,
        options: LaunchOptions,
        prompt: String,
    },
    /// `now`: drop the current work first.
    Send { pane: usize, prompt: String, now: bool },
    Stop { pane: usize },
    Merge { pane: usize },
    /// End the call once the reply was heard.
    HangUp,
}

/// What the user asked for beyond the task itself.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LaunchOptions {
    /// As the user said it: see `agent_model`.
    pub model: Option<String>,
    pub effort: Option<&'static str>,
    /// Else the branch the folder is on.
    pub branch: Option<String>,
    /// The branch may be made.
    pub create: bool,
    /// In a copy of its own, merged afterwards.
    pub isolated: bool,
}

/// Actions taken from one reply.
const MAX_ACTIONS: usize = 6;

#[derive(Debug, Clone, PartialEq)]
pub struct MasterReply {
    pub say: String,
    pub actions: Vec<MasterAction>,
    /// Sensitive: the user says yes first.
    pub confirm: bool,
}

#[derive(Deserialize)]
struct RawReply {
    #[serde(default)]
    say: String,
    #[serde(default, rename = "do")]
    actions: Vec<serde_json::Value>,
    #[serde(default)]
    confirm: bool,
}

#[derive(Deserialize)]
struct RawAction {
    op: String,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    cli: Option<String>,
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    size: Option<String>,
    /// A name, or a list of one.
    #[serde(default)]
    after: serde_json::Value,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    effort: Option<String>,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    create: bool,
    #[serde(default)]
    isolated: bool,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    agent: Option<usize>,
    #[serde(default)]
    now: bool,
}

fn filled(text: Option<String>) -> Option<String> {
    text.map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
}

/// One action; anything incomplete is dropped.
fn parse_action(raw: serde_json::Value) -> Option<MasterAction> {
    let a: RawAction = serde_json::from_value(raw).ok()?;
    let pane = a.agent.and_then(|n| n.checked_sub(1));
    match a.op.as_str() {
        "launch" => {
            let prompt = filled(a.prompt)?;
            let after = match a.after {
                serde_json::Value::Array(list) => list.into_iter().next(),
                other => Some(other),
            };
            let model = filled(a.model);
            let codex = a.cli.as_deref() == Some("codex")
                || model.as_deref().map(normalize).is_some_and(|m| m.starts_with("gpt") || m.contains("codex"));
            Some(MasterAction::Launch {
                id: filled(a.id),
                kind: if codex { AgentKind::Codex } else { AgentKind::Claude },
                project: filled(a.project),
                title: filled(a.title).unwrap_or_else(|| crate::session::one_line(&prompt, 40)),
                size: Size::parse(a.size.as_deref()),
                after: filled(after.and_then(|v| v.as_str().map(str::to_string))),
                options: LaunchOptions {
                    model,
                    effort: a.effort.as_deref().and_then(agent_effort),
                    branch: filled(a.branch),
                    create: a.create,
                    isolated: a.isolated,
                },
                prompt,
            })
        }
        "send" => Some(MasterAction::Send { pane: pane?, prompt: filled(a.prompt)?, now: a.now }),
        "stop" => Some(MasterAction::Stop { pane: pane? }),
        "merge" => Some(MasterAction::Merge { pane: pane? }),
        "hangup" => Some(MasterAction::HangUp),
        _ => None,
    }
}

/// Read the model's JSON; plain prose falls back to a spoken reply with no action.
pub fn parse_reply(raw: &str) -> MasterReply {
    let text = raw.trim();
    let json = match (text.find('{'), text.rfind('}')) {
        (Some(a), Some(b)) if b > a => &text[a..=b],
        _ => "",
    };
    let Ok(r) = serde_json::from_str::<RawReply>(json) else {
        // Broken JSON is never read aloud: only its "say", if there is one.
        let say = match decode_say(text) {
            Some((say, _)) => say.trim().to_string(),
            None if text.starts_with(['{', '`']) => t("Je n'ai pas compris ma propre réponse. Redis-le moi.", "I didn't understand my own reply. Say it again.").into(),
            None => text.to_string(),
        };
        return MasterReply { say, actions: Vec::new(), confirm: false };
    };
    let actions: Vec<MasterAction> = r.actions.into_iter().filter_map(parse_action).take(MAX_ACTIONS).collect();
    let say = if r.say.trim().is_empty() && !actions.is_empty() { t("C'est parti.", "On it.").to_string() } else { r.say.trim().to_string() };
    MasterReply { say, confirm: r.confirm && !actions.is_empty(), actions }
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
        let first = stdout.lines().find(|l| !l.trim().is_empty()).unwrap_or(t("réponse vide", "empty reply"));
        tr!("Réponse illisible du modèle : {}", "Unreadable model reply: {}", crate::session::one_line(first, 120))
    })?;
    let u = r.usage.unwrap_or_default();
    Ok(CallOutcome {
        text: r.result,
        tokens: u.input_tokens + u.output_tokens + u.cache_creation_input_tokens + u.cache_read_input_tokens,
        is_error: r.is_error,
    })
}

/// Arguments of the Master call: no tools, no MCP, no settings, no saved session,
/// so the context is only the system prompt and the user turn (~1.5k tokens).
/// Streamed, so the voice can start before the reply is complete.
pub fn cli_args(model: &str, user: &str) -> Vec<String> {
    let prompt = system_prompt();
    [
        "-p", user, "--model", model, "--effort", "low", "--system-prompt", &prompt, "--tools", "", "--strict-mcp-config",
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
            kill_call(pid);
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

/// Stop a Master call and what it started.
fn kill_call(pid: i32) {
    // SAFETY: the child was spawned as leader of its own group; signals only.
    #[cfg(unix)]
    unsafe {
        libc::kill(-pid, libc::SIGTERM)
    };
    #[cfg(windows)]
    agentdeck_core::platform::windows::kill_tree(pid as u32);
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
    let mut command = agentdeck_core::platform::command(ClaudeBackend::default().bin());
    #[cfg(unix)]
    command.process_group(0);
    let mut child = command
        .args(cli_args(model, user))
        .current_dir(&dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| tr!("Impossible de lancer claude : {e}", "Could not start claude: {e}"))?;
    let pid = child.id() as i32;
    let _tree = agentdeck_core::platform::Tree::of(Some(child.id()), &dir);
    if !handle.running(pid) {
        kill_call(pid);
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
    outcome.unwrap_or_else(|| Err(tr!("Le Master n'a pas répondu : {}", "Master did not answer: {}", crate::session::one_line(&err, 140))))
}

/// "2026-12-21" in local time, for the daily token counter.
pub fn today() -> String {
    #[cfg(windows)]
    {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        agentdeck_core::platform::windows::local_time(now).map_or_else(String::new, |(y, m, d, ..)| format!("{y:04}-{m:02}-{d:02}"))
    }
    // SAFETY: `time` and `localtime_r` only write into the locals passed to them.
    #[cfg(unix)]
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
            latest: false,
            approval_tool: (state == AttentionState::NeedsApproval).then(|| "Bash".into()),
            job: None,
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
    fn stops_and_merges_are_local_only_when_the_order_is_bare() {
        let agents = [agent(0, "Export PDF", AttentionState::Working), agent(9, "Login", AttentionState::Idle)];
        assert_eq!(route("Arrête l'agent 1", &agents, false), Route::Stop(0));
        assert_eq!(route("stoppe l'agent 10", &agents, false), Route::Stop(9));
        assert_eq!(route("Arrête tout !", &agents, false), Route::StopAll);
        assert_eq!(route("fusionne", &agents, false), Route::Merge(None));
        assert_eq!(route("Fusionne l'agent dix", &agents, false), Route::Ask("Fusionne l'agent dix".into()));
        assert_eq!(route("fusionne l'agent 10", &agents, false), Route::Merge(Some(9)));
        for open in ["arrête l'agent 1 et fais plutôt le login", "arrête l'agent 4", "fusionne les deux écrans de réglages"] {
            assert!(matches!(route(open, &agents, false), Route::Ask(_)), "{open}");
        }
        assert_eq!(route("arrête", &agents, false), Route::Silence);
    }

    #[test]
    fn hanging_up_is_understood_in_many_words_and_never_by_mistake() {
        for text in [
            "Raccroche.", "raccroché", "Tu peux raccrocher.", "Ok merci, tu peux raccrocher maintenant", "C'est bon, raccroche !",
            "Allez, au revoir", "termine l'appel", "Merci beaucoup, au revoir",
        ] {
            assert_eq!(route(text, &[], false), Route::HangUp, "{text}");
        }
        for text in ["ne raccroche pas", "lance les tests puis raccroche", "corrige le bouton raccrocher", "merci", "ajoute un bouton pour terminer l'appel"] {
            assert!(matches!(route(text, &[], false), Route::Ask(_)), "{text}");
        }
    }

    #[test]
    fn dis_lui_means_the_latest_agent() {
        let mut agents = [agent(0, "Export PDF", AttentionState::Idle), agent(1, "Login", AttentionState::Idle)];
        assert!(matches!(route("Dis-lui d'ajouter un test", &agents, false), Route::Ask(_)), "nobody to tell");
        agents[1].latest = true;
        assert_eq!(route("Dis-lui d'ajouter un test à l'écran", &agents, false), Route::SendTo { pane: 1, text: "ajouter un test à l'écran".into() });
        assert_eq!(route("demande-lui de relancer", &agents, false), Route::SendTo { pane: 1, text: "relancer".into() });
        assert_eq!(route("dis à l'agent 1 de relancer", &agents, false), Route::SendTo { pane: 0, text: "relancer".into() });
    }

    #[test]
    fn a_named_model_and_effort_are_what_the_cli_expects() {
        let claude = |raw: &str| agent_model(raw, AgentKind::Claude);
        for raw in ["Opus 5.6", "claude-opus-5-6", "Claude Opus 5 point 6", "opus 5 6"] {
            assert_eq!(claude(raw).as_deref(), Some("claude-opus-5-6"), "{raw}");
        }
        assert_eq!(claude("sonnet").as_deref(), Some("sonnet"));
        assert_eq!(claude("Fable 5.2").as_deref(), Some("claude-fable-5-2"));
        assert_eq!((claude("mistral"), claude("opus rapide"), claude("")), (None, None, None));
        assert_eq!(agent_model("GPT 5.5 Codex", AgentKind::Codex).as_deref(), Some("gpt-5.5-codex"));
        assert_eq!((agent_model_label("claude-opus-5-6"), agent_model_label("sonnet")), ("Opus 5.6".into(), "Sonnet".into()));
        assert_eq!((agent_effort("Très élevé"), agent_effort("max"), agent_effort("bof")), (Some("xhigh"), Some("max"), None));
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
        let w = agent(2, "Tests", AttentionState::NeedsApproval);
        let merged = AgentLine { job: Some("fusionné dans main".into()), ..agent(1, "Export PDF", AttentionState::DoneUnread) };
        assert_eq!(
            status_briefing(&[merged.clone(), w.clone()], &["Doc".into()]),
            "L'agent 2 (Export PDF) : fusionné dans main. L'agent 3 (Tests) : attend une validation pour Bash. En attente : Doc."
        );
        // A new turn of a merged agent is what counts.
        let again = AgentLine { state: AttentionState::Working, ..merged };
        assert_eq!(status_briefing(&[again], &[]), "L'agent 2 (Export PDF) : en cours.");
        assert_eq!(status_briefing(&[], &["A".into(), "B".into()]), "2 en attente : A, B.");
        // Many agents: one line per state, so it stays short to hear.
        let job = |pane, state: &str| AgentLine { job: Some(state.into()), ..agent(pane, "T", AttentionState::DoneUnread) };
        let many = [job(0, "fusionné dans main"), job(1, "arrêté"), job(2, "fusionné dans main"), job(3, "fusionné dans main"), w.clone()];
        assert_eq!(
            status_briefing(&many, &[]),
            "L'agent 3 (Tests) : attend une validation pour Bash. Fusionné dans main : les agents 1, 3 et 4. Arrêté : l'agent 2 (T)."
        );
        assert_eq!(status_briefing(&[], &[]), "Aucun agent n'est lancé pour l'instant.");
        assert!(approval_briefing(&w, "Bash").contains("au clic"));
        assert!(approval_briefing(&w, "Read").contains("autorise"));
    }

    #[test]
    fn briefing_uses_the_agents_result_line() {
        let a = agent(1, "Export PDF", AttentionState::DoneUnread);
        assert_eq!(finished_briefing(&a, Some("Export PDF ajouté.")), "L'agent 2 (Export PDF) a terminé : Export PDF ajouté.");
        assert_eq!(finished_briefing(&a, Some("  ")), "L'agent 2 (Export PDF) a terminé : J'ai ajouté le bouton.");
        assert!(finished_briefing(&agent(1, "Export PDF", AttentionState::Error), Some("ok")).contains("erreur"));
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
        let msg = user_message(&projects(), &[], Some("P1"), &agents, &[], &Memory::default(), "Ajoute un export");
        assert_eq!(
            msg,
            "PROJECTS:\nP1 · MyAgentApp · main\nP2 · Site Vitrine\nP3 · Site Admin · dev\nSESSIONS:\n\
             1. [Claude · working · P1] Export PDF — J'ai ajouté le bouton.\nSELECTED: P1\nREQUEST: Ajoute un export"
        );
        let none = user_message(&[], &[], None, &[], &[], &Memory::default(), " go ");
        assert_eq!(none, "PROJECTS:\nnone\nSESSIONS:\nnone\nSELECTED: none\nREQUEST: go");
    }

    #[test]
    fn user_message_carries_the_queue_and_the_last_four_exchanges() {
        let mut memory = Memory::default();
        (0..6).for_each(|i| memory.remember((format!("demande {i}"), "ok".into(), i == 5)));
        memory.finished(None, "2026-12-21".into(), "Doc est terminé.");
        let msg = user_message(&projects(), &["nourino".into()], None, &[], &["Doc".into()], &memory, "x");
        assert!(msg.contains("OTHER PROJECTS (use the name): nourino\n"));
        assert!(msg.contains("WAITING TO START: Doc\n"));
        assert!(msg.contains("):\n2026-12-21 · Doc est terminé.\nBEFORE:"));
        assert!(!msg.contains("demande 1") && msg.contains("BEFORE: user: demande 2 / you: ok\n"));
        assert!(msg.contains("BEFORE: user: demande 5 / you (interrupted after): \"ok\"\nREQUEST: x"));
    }

    #[test]
    fn only_the_projects_that_matter_are_described() {
        let many: Vec<ProjectLine> = (0..30)
            .map(|i| ProjectLine { key: format!("P{}", i + 1), name: format!("projet{i}"), branch: None })
            .chain([ProjectLine { key: "P31".into(), name: "SummitStride".into(), branch: None }])
            .collect();
        let (listed, named) = pick_projects(&many, Some(20), &[], "corrige le login de summit stride");
        assert_eq!((listed[0], listed[1], listed.len()), (30, 20, MAX_LISTED));
        assert!(named.is_empty());
        let (listed, named) = pick_projects(&many, None, &[], "corrige le login");
        assert_eq!(listed, (0..MAX_LISTED).collect::<Vec<_>>());
        assert_eq!(named.len(), 31 - MAX_LISTED);
        assert!(named.contains(&"SummitStride".to_string()));
    }

    #[test]
    fn result_footer_is_added_once() {
        let once = with_result_footer("Fix the bug.\n", false);
        assert!(once.contains("do not commit") && with_result_footer("x", true).contains("merged for you"));
        assert!(once.starts_with("Fix the bug.\n\nWork alone to the end") && once.contains("with one line: RESULT:"));
        assert_eq!(with_result_footer(&once, false), once);
        let own = with_result_footer("Do X. RESULT: done", false);
        assert!(own.starts_with("Do X. RESULT: done\n") && !own.contains("Work alone"));
        assert!(once.contains(ACTION) && own.contains(ACTION), "every brief asks for the user's part");
    }

    #[test]
    fn action_lines_variants() {
        let text = "Fini.\nACTION: Autorise les notifications.\n- **ACTION :** `Relance` l'app\nACTION: Autorise les notifications.\nRESULT: ok";
        assert_eq!(action_lines(text), ["Autorise les notifications.", "Relance l'app"]);
        for nothing in ["ACTION: aucune.", "ACTION:", "ACTION: None", "Action : je relis le code", "ACTIONS: x", "ACTION: <what to do>"] {
            assert!(action_lines(nothing).is_empty(), "{nothing}");
        }
        assert!(action_lines(ACTION).is_empty());
        let told = with_actions(&action_lines(text), "Notifs est terminé.");
        assert_eq!(told, "À faire de ton côté : Autorise les notifications ; Relance l'app.\n\nNotifs est terminé.");
        assert_eq!(with_actions(&[], "x"), "x");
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
    fn parses_every_action_of_a_reply() {
        let r = parse_reply(
            r#"```json
{"say":"Je lance deux agents.","do":[
{"op":"launch","id":"a","project":" P2 ","title":"Export PDF","size":"l","model":"Opus 5.6","effort":"très élevé","branch":"dev","prompt":"Add it."},
{"op":"launch","project":"nourino","cli":"codex","after":["a"],"prompt":"Then announce it."},
{"op":"send","agent":2,"prompt":"Relance","now":true},
{"op":"stop","agent":1},{"op":"merge","agent":3}]}
```"#,
        );
        assert_eq!(r.say, "Je lance deux agents.");
        assert!(!r.confirm);
        assert_eq!(
            r.actions,
            vec![
                MasterAction::Launch {
                    id: Some("a".into()),
                    kind: AgentKind::Claude,
                    project: Some("P2".into()),
                    title: "Export PDF".into(),
                    size: Size::Large,
                    after: None,
                    options: LaunchOptions {
                        model: Some("Opus 5.6".into()),
                        effort: Some("xhigh"),
                        branch: Some("dev".into()),
                        ..LaunchOptions::default()
                    },
                    prompt: "Add it.".into(),
                },
                MasterAction::Launch {
                    id: None,
                    kind: AgentKind::Codex,
                    project: Some("nourino".into()),
                    title: "Then announce it.".into(),
                    size: Size::Medium,
                    after: Some("a".into()),
                    options: LaunchOptions::default(),
                    prompt: "Then announce it.".into(),
                },
                MasterAction::Send { pane: 1, prompt: "Relance".into(), now: true },
                MasterAction::Stop { pane: 0 },
                MasterAction::Merge { pane: 2 },
            ]
        );
    }

    #[test]
    fn malformed_actions_are_dropped_and_the_rest_kept() {
        let r = parse_reply(
            r#"{"say":"","confirm":true,"do":[{"op":"launch"},{"op":"send","agent":0,"prompt":"x"},{"op":"dance"},7,{"op":"stop","agent":1}]}"#,
        );
        assert_eq!(r.actions, vec![MasterAction::Stop { pane: 0 }]);
        assert!(r.confirm && !r.say.is_empty());
        assert!(!parse_reply(r#"{"say":"ok","confirm":true}"#).confirm, "nothing to confirm");
        let ten = format!(r#"{{"say":"ok","do":[{}]}}"#, vec![r#"{"op":"stop","agent":1}"#; 10].join(","));
        assert_eq!(parse_reply(&ten).actions.len(), MAX_ACTIONS);
    }

    #[test]
    fn prose_is_said_and_broken_json_never_read_aloud() {
        let prose = parse_reply("Peux-tu préciser le format ?");
        assert_eq!(prose, MasterReply { say: "Peux-tu préciser le format ?".into(), actions: vec![], confirm: false });
        assert_eq!(parse_reply(r#"{"say":"Je lance.","do":[{"op":"laun"#).say, "Je lance.");
        assert!(!parse_reply(r#"{"do":[{"op":"#).say.contains('{'));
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
        assert!(joined.contains("--effort low"));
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
        assert_eq!(model("nope").id, DEFAULT_MODEL);
        assert_eq!(model("haiku").id, DEFAULT_MODEL);
    }

    fn english() {
        crate::i18n::set_language(crate::i18n::Language::En);
    }

    #[test]
    fn english_orders_are_local() {
        english();
        let agents = [agent(0, "Export PDF", AttentionState::Working), agent(2, "Tests", AttentionState::NeedsApproval)];
        for (said, proposal, route_) in [
            ("Go ahead.", true, Route::Confirm),
            ("No thanks", true, Route::Cancel),
            ("Be quiet, please.", false, Route::Silence),
            ("Thanks, you can hang up now.", false, Route::HangUp),
            ("End the call", false, Route::HangUp),
            ("Approve", false, Route::Approve(None)),
            ("yes", false, Route::Approve(None)),
            ("allow agent three", false, Route::Approve(Some(2))),
            ("Deny it", false, Route::Deny(None)),
            ("Stop agent 1", false, Route::Stop(0)),
            ("Stop everything", false, Route::StopAll),
            ("Merge", false, Route::Merge(None)),
            ("merge agent one", false, Route::Merge(Some(0))),
            ("Where are we?", false, Route::Status),
            ("Stop agent 1 now, please", false, Route::Stop(0)),
            ("Ask the export agent to add a test", false, Route::SendTo { pane: 0, text: "add a test".into() }),
            ("Tell the third agent to go on", false, Route::SendTo { pane: 2, text: "go on".into() }),
            ("Tell agent 1 to run the tests", false, Route::SendTo { pane: 0, text: "run the tests".into() }),
        ] {
            assert_eq!(route(said, &agents, proposal), route_, "{said}");
        }
    }

    #[test]
    fn ordinary_english_is_never_an_order() {
        english();
        let mut agents = [agent(0, "Export PDF", AttentionState::Working), agent(2, "Tests", AttentionState::NeedsApproval)];
        agents[0].latest = true;
        for said in [
            "Don't stop",
            "don't stop agent 1",
            "Don't hang up",
            "do not hang up yet",
            "Not yet",
            "yes but not yet",
            "don't approve it",
            "allow users to log in with Google",
            "block the ads on the home page",
            "stop the export from crashing",
            "merge the two config files into one",
            "fix the status bar",
            "add a summary",
            "cancel the subscription flow when the card expires",
            "tell me what is left to do",
            "ask the user for their name before saving",
            "cancel session 1 timeout",
            "merge agent 1 styles",
            "allow session 3 cookies",
            "tell one agent to fix the login",
            "I don't want to cancel",
            "don't merge",
        ] {
            for proposal in [false, true] {
                assert_eq!(route(said, &agents, proposal), Route::Ask(said.into()), "{said}");
            }
        }
    }

    #[test]
    fn the_prompts_ask_for_the_language_of_the_app() {
        assert_eq!(system_prompt(), SYSTEM_PROMPT);
        assert!(with_result_footer("x", false).contains("one French sentence"));
        let french = with_result_footer("x", false);
        english();
        let prompt = system_prompt();
        assert!(!prompt.contains("French words") && !prompt.contains("spoken French") && !prompt.contains("French speech"));
        assert!(prompt.contains("spoken English") && prompt.contains("To do on your side"));
        // Every replacement found its place.
        assert!(IN_ENGLISH.iter().all(|(from, _)| SYSTEM_PROMPT.contains(from)));
        let footer = with_result_footer("x", false);
        assert!(footer.contains("one English sentence") && !footer.contains("French"), "{footer}");
        // A brief written before the switch is not given a second footer.
        assert_eq!(with_result_footer(&french, false), french);
    }

    #[test]
    fn what_the_user_must_do_is_read_in_both_languages() {
        let french = with_actions(&["Redémarre l'app".into()], "Fini.");
        assert_eq!(french, "À faire de ton côté : Redémarre l'app.\n\nFini.");
        english();
        let english_ = with_actions(&["Restart the app".into()], "Done.");
        assert_eq!(english_, "To do on your side: Restart the app.\n\nDone.");
        assert!(is_todo(&french) && is_todo(&english_) && !is_todo("Done."));
        assert_eq!(result_line("ok\nRESULT: Export added.").as_deref(), Some("Export added."));
        assert_eq!(action_lines("ACTION: Sign in again\nACTION: no action"), ["Sign in again"]);
        assert_eq!(tokens_label(1_200), "1.2k");
    }
}
