//! The app on the user's phone: what it is told of the chats, and what it may ask.
//!
//! The door itself (encryption, paired phones) is the crate `agentdeck-remote`. Nothing runs
//! unless the user turned it on, and nothing is read for a phone while none is connected.

pub mod page;
mod view;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use agentdeck_core::{AgentKind, ApprovalDecision, PermissionLevel, cli};
use agentdeck_remote::{Config, Device, Event, Offer, Server};
use agentdeck_store::ConversationSummary;
use gpui_kit::*;
use serde_json::{Value, json};
use tokio::sync::mpsc::Sender;

use crate::attention::SessionAttention;
use crate::avatar::{avatar_for_key, project_avatar_key};
use crate::browser::servers;
use crate::delegate::Place;
use crate::i18n::t;
use crate::session::Transcript;
use crate::settings::{self, Settings};
use crate::workspace::Workspace;

/// A phone sees a change within this long.
const BEAT: Duration = Duration::from_millis(200);
/// What is not the chat on its screen can wait a little: one beat out of this many.
const SLOW: u32 = 3;
const SERVERS_EVERY: Duration = Duration::from_secs(4);
/// Past conversations a phone lists.
const MAX_CHATS: usize = 150;
/// Longest message taken from a phone.
const MAX_MESSAGE: usize = 200_000;

#[derive(Default)]
pub struct Remote {
    server: Option<Server>,
    /// Why the door did not open.
    pub error: Option<String>,
    pub offer: Option<Offer>,
    guests: HashMap<u64, Guest>,
    /// Dev servers, by index of the project.
    servers: Vec<(usize, servers::Server)>,
    agents: Vec<AgentKind>,
    beat: u32,
    pump: Option<Task<()>>,
    clock: Option<Task<()>>,
    watch: Option<Task<()>>,
    awake: Option<Awake>,
}

struct Guest {
    device: String,
    out: Sender<String>,
    /// Last thing said of each kind, not to say it twice.
    said: HashMap<&'static str, String>,
    open: Option<Open>,
}

/// The chat on the screen of a phone.
struct Open {
    chat: String,
    shown: usize,
    sent: view::Sent,
    /// Messages of a conversation no agent has open, read from the disk.
    past: Option<Transcript>,
}

impl Guest {
    /// Say it unless it was just said. False when the phone lags: ask again later.
    fn tell(&mut self, kind: &'static str, mut message: Value) -> bool {
        message["type"] = json!(kind);
        let message = message.to_string();
        if self.said.get(kind) == Some(&message) {
            return true;
        }
        if self.out.try_send(message.clone()).is_err() {
            return false;
        }
        self.said.insert(kind, message);
        true
    }
}

/// Keeps the Mac from sleeping on its own, and macOS from slowing the app down in the background.
struct Awake(#[cfg(target_os = "macos")] objc2::rc::Retained<objc2::runtime::ProtocolObject<dyn objc2_foundation::NSObjectProtocol>>);

impl Awake {
    #[cfg(target_os = "macos")]
    fn stay() -> Self {
        use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};
        let reason = NSString::from_str("AgentDeck is reachable from a phone");
        Self(NSProcessInfo::processInfo().beginActivityWithOptions_reason(NSActivityOptions::UserInitiated, &reason))
    }

    #[cfg(not(target_os = "macos"))]
    fn stay() -> Self {
        Self()
    }
}

#[cfg(target_os = "macos")]
impl Drop for Awake {
    fn drop(&mut self) {
        // SAFETY: the token comes from `beginActivityWithOptions_reason`, and is given back once.
        unsafe { objc2_foundation::NSProcessInfo::processInfo().endActivity(&self.0) };
    }
}

fn folder() -> Option<PathBuf> {
    Some(settings::default_path()?.with_file_name("remote"))
}

/// Name of the Mac in the system settings.
fn mac_name() -> String {
    let out = std::process::Command::new("/usr/sbin/scutil").args(["--get", "ComputerName"]).output();
    let name = out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    if name.is_empty() { "Mac".into() } else { name }
}

impl Remote {
    pub fn is_open(&self) -> bool {
        self.server.is_some()
    }

    pub fn devices(&self) -> Vec<Device> {
        self.server.as_ref().map(Server::devices).unwrap_or_default()
    }

    pub fn is_connected(&self, device: &str) -> bool {
        self.guests.values().any(|g| g.device == device)
    }

    /// Phones connected now.
    pub fn connected(&self) -> usize {
        self.guests.values().map(|g| &g.device).collect::<HashSet<_>>().len()
    }
}

/// How a phone names a chat: by its conversation, or by its place until it has one.
enum Chat {
    Pane(usize),
    Past(usize, ConversationSummary),
}

impl Workspace {
    /// Open or close the door as the settings say.
    pub(crate) fn follow_remote(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !settings::current().remote {
            self.remote = Remote::default();
            cx.notify();
            return;
        }
        if self.remote.is_open() {
            return;
        }
        let started = folder().ok_or_else(|| anyhow::anyhow!("HOME")).and_then(|dir| {
            let _guard = crate::session::runtime().enter();
            let port = if cfg!(test) { 0 } else { agentdeck_remote::PORT };
            Server::start(Config { dir, port, name: mac_name() })
        });
        match started {
            Ok((server, events)) => self.serve_phones(server, events, window, cx),
            Err(e) => self.remote.error = Some(format!("{e:#}")),
        }
        cx.notify();
    }

    pub(crate) fn set_remote(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        settings::persist(Settings { remote: on, ..settings::current() });
        self.follow_remote(window, cx);
        if on && self.remote.devices().is_empty() {
            self.offer_remote(cx);
        }
    }

    /// Show a new QR code, until it is used or too old.
    pub(crate) fn offer_remote(&mut self, cx: &mut Context<Self>) {
        let Some(server) = &self.remote.server else { return };
        match server.offer() {
            Ok(offer) => {
                let until = offer.until;
                self.remote.offer = Some(offer);
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(until.saturating_duration_since(Instant::now())).await;
                    this.update(cx, |ws, cx| {
                        ws.remote.offer.take_if(|o| o.until == until);
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
            }
            Err(e) => self.remote.error = Some(format!("{e:#}")),
        }
        cx.notify();
    }

    pub(crate) fn withdraw_remote_offer(&mut self, cx: &mut Context<Self>) {
        self.remote.offer = None;
        if let Some(server) = &self.remote.server {
            server.withdraw_offer();
        }
        cx.notify();
    }

    pub(crate) fn remove_phone(&mut self, id: &str, cx: &mut Context<Self>) {
        let done = self.remote.server.as_ref().map(|s| s.revoke(id));
        if let Some(Err(e)) = done {
            self.remote.error = Some(format!("{e:#}"));
        }
        cx.notify();
    }

    fn serve_phones(
        &mut self,
        server: Server,
        mut events: tokio::sync::mpsc::UnboundedReceiver<Event>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remote.error = None;
        self.remote.server = Some(server);
        self.remote.agents = cli::installed_clis();
        self.remote.awake = Some(Awake::stay());
        self.remote.pump = Some(cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = events.recv().await {
                if this.update_in(cx, |ws, window, cx| ws.on_phone(event, window, cx)).is_err() {
                    return;
                }
            }
        }));
    }

    pub(crate) fn on_phone(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            Event::Joined { client, device, out } => {
                self.remote.guests.insert(client, Guest { device, out, said: HashMap::new(), open: None });
                if self.remote.clock.is_none() {
                    self.start_clock(cx);
                }
                self.tell_phones(true, cx);
                cx.notify();
            }
            Event::Left { client } => {
                self.remote.guests.remove(&client);
                if self.remote.guests.is_empty() {
                    self.remote.clock = None;
                    self.remote.watch = None;
                }
                cx.notify();
            }
            Event::Devices => {
                self.remote.offer = None;
                cx.notify();
            }
            Event::Said { client, message } => {
                if let Err(why) = self.phone_asks(client, &message, window, cx)
                    && let Some(guest) = self.remote.guests.get_mut(&client)
                {
                    // Said each time: the user tried again.
                    guest.said.remove("problem");
                    guest.tell("problem", json!({"text": why}));
                }
                self.tell_phones(true, cx);
            }
        }
    }

    fn start_clock(&mut self, cx: &mut Context<Self>) {
        self.remote.clock = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(BEAT).await;
                let told = this.update(cx, |ws, cx| {
                    ws.remote.beat = ws.remote.beat.wrapping_add(1);
                    ws.tell_phones(ws.remote.beat.is_multiple_of(SLOW), cx);
                });
                if told.is_err() {
                    return;
                }
            }
        }));
        self.remote.watch = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok(folders) = this.update(cx, |ws, cx| ws.server_folders(cx)) else { return };
                let paths: Vec<PathBuf> = folders.iter().map(|(_, path)| path.clone()).collect();
                let found = cx.background_spawn(async move { servers::of_each(&paths) }).await;
                let kept = this.update(cx, |ws, _| {
                    let mut all: Vec<(usize, servers::Server)> = found.into_iter().map(|(at, server)| (folders[at].0, server)).collect();
                    all.sort_by_key(|(project, server)| (*project, server.port));
                    all.dedup();
                    if let Some(door) = &ws.remote.server {
                        door.allow_ports(all.iter().map(|(_, s)| s.port).collect());
                    }
                    ws.remote.servers = all;
                });
                if kept.is_err() {
                    return;
                }
                cx.background_executor().timer(SERVERS_EVERY).await;
            }
        }));
    }

    /// Folders an agent may start a server from, with their project.
    fn server_folders(&self, cx: &App) -> Vec<(usize, PathBuf)> {
        let mut all: Vec<(usize, PathBuf)> = self.projects.iter().enumerate().map(|(i, e)| (i, e.project.path.clone())).collect();
        for pane in &self.panes {
            let p = pane.read(cx);
            if let (Some(project), Some(copy)) = (&p.project, &p.worktree)
                && let Some(ix) = self.projects.iter().position(|e| e.project.id == project.id)
            {
                all.push((ix, copy.path.clone()));
            }
        }
        all
    }

    // ---- what a phone is told -----------------------------------------------------------------

    fn tell_phones(&mut self, everything: bool, cx: &mut Context<Self>) {
        if self.remote.guests.is_empty() {
            return;
        }
        let mut guests = std::mem::take(&mut self.remote.guests);
        if everything {
            let (home, live) = (self.phone_home(cx), self.phone_live(cx));
            let servers = self.phone_servers();
            for guest in guests.values_mut() {
                let _ = guest.tell("home", home.clone()) && guest.tell("live", live.clone()) && guest.tell("servers", servers.clone());
            }
        }
        for guest in guests.values_mut() {
            self.tell_chat(guest, cx);
        }
        self.remote.guests = guests;
    }

    /// What seldom changes: the projects, the past conversations, the agents.
    fn phone_home(&self, cx: &App) -> Value {
        let projects: Value = self
            .projects
            .iter()
            .map(|e| {
                let p = &e.project;
                let key = project_avatar_key(&p.path.to_string_lossy(), &p.name);
                json!({"id": p.id, "name": p.name, "planet": view::planet(avatar_for_key(&key)), "branch": crate::data::checked_out(&p.path)})
            })
            .collect();
        let mut chats: Vec<(&str, &ConversationSummary)> =
            self.projects.iter().flat_map(|e| e.conversations.iter().map(|c| (e.project.id.as_str(), c))).collect();
        chats.sort_by_key(|(_, c)| std::cmp::Reverse(c.updated_at_ms));
        let chats: Value = chats
            .iter()
            .take(MAX_CHATS)
            .map(|(project, c)| {
                json!({
                    "id": format!("conv:{}", c.id),
                    "project": project,
                    "title": crate::mention::plain(&c.title),
                    "agent": c.agent.to_string(),
                    "updated": c.updated_at_ms,
                    "branch": c.branch.as_deref().map(crate::data::short_branch),
                    "parent": c.parent.as_ref().map(|id| format!("conv:{id}")),
                })
            })
            .collect();
        let agents: Value = self.remote.agents.iter().map(|k| view::agent(*k)).collect();
        json!({
            "language": if crate::i18n::is_en() { "en" } else { "fr" },
            "colors": view::colors(),
            "projects": projects,
            "chats": chats,
            "agents": agents,
            "permissions": view::permissions(),
            "project": self.selected.and_then(|i| self.projects.get(i)).map(|e| e.project.id.clone()),
            "agent": self.panes[self.focused].read(cx).kind.map(|k| k.to_string()),
            "hosts": agentdeck_remote::addresses(),
        })
    }

    fn chat_id(&self, pane: usize, cx: &App) -> String {
        let p = self.panes[pane].read(cx);
        p.session_id().map_or_else(|| format!("pane:{pane}:{}", p.conv_gen), |id| format!("conv:{id}"))
    }

    fn place_id(&self, place: &Place, cx: &App) -> Option<String> {
        match place {
            Place::Inside => None,
            Place::Pane(i) => self.panes.get(*i).filter(|p| p.read(cx).kind.is_some()).map(|_| self.chat_id(*i, cx)),
            Place::Stored(id) => Some(format!("conv:{id}")),
        }
    }

    /// The conversations that have an agent.
    fn phone_live(&self, cx: &App) -> Value {
        let chats: Value = self.session_snapshots(cx).iter().map(|s| self.live_chat(s, cx)).collect();
        json!({"chats": chats})
    }

    fn live_chat(&self, s: &SessionAttention, cx: &App) -> Value {
        let p = self.panes[s.pane].read(cx);
        let busy = p.is_busy() || self.has_running_tasks(s.pane, cx);
        json!({
            "id": self.chat_id(s.pane, cx),
            "project": p.project.as_ref().map(|p| p.id.clone()),
            "title": crate::mention::plain(&s.title),
            "agent": p.kind.map(|k| k.to_string()),
            "model": p.model_name(),
            "updated": p.last_activity_ms.unwrap_or_default(),
            "branch": p.session_cwd().and_then(|dir| crate::data::checked_out(&dir)).map(|b| crate::data::short_branch(&b)),
            "parent": p.parent.as_ref().map(|id| format!("conv:{id}")),
            "state": view::state(s.state),
            "snippet": crate::i18n::relocalize(&s.snippet),
            "doing": view::doing(&p.transcript),
            "since": p.turn_began().filter(|_| busy),
            "members": view::members(&p.members(), |place| self.place_id(place, cx)),
            "tasks": view::tasks(&p.transcript),
            "request": view::request(&p.transcript.items),
            "permission": view::permission_id(p.permission),
            "queued": p.waiting_messages(),
        })
    }

    fn phone_servers(&self) -> Value {
        let list: Value = self
            .remote
            .servers
            .iter()
            .filter_map(|(ix, s)| Some(json!({"project": self.projects.get(*ix)?.project.id, "port": s.port, "program": s.program})))
            .collect();
        json!({"servers": list})
    }

    fn tell_chat(&mut self, guest: &mut Guest, cx: &mut Context<Self>) {
        // Room for the rest of the talk: nothing is worked out for a phone that lags.
        if guest.out.capacity() < 4 {
            return;
        }
        let Some(open) = &mut guest.open else { return };
        let pane = match self.find_chat(&open.chat, cx) {
            Some(Chat::Pane(ix)) => Some(ix),
            Some(Chat::Past(..)) => None,
            None => {
                guest.open = None;
                guest.said.remove("closed");
                guest.tell("closed", json!({}));
                return;
            }
        };
        let news = match pane {
            Some(ix) => {
                // Read on the phone is read.
                self.done_unread[ix] = false;
                open.past = None;
                let p = self.panes[ix].read(cx);
                view::changes(p.conv_gen.wrapping_add(1), &p.transcript.items, &p.transcript.streaming, open.shown, &mut open.sent)
            }
            None => open.past.as_ref().and_then(|past| view::changes(0, &past.items, "", open.shown, &mut open.sent)),
        };
        let Some(mut news) = news else { return };
        news["type"] = json!("chat");
        news["id"] = json!(open.chat);
        // The conversation may have got its name since.
        news["now"] = json!(pane.map_or_else(|| open.chat.clone(), |ix| self.chat_id(ix, cx)));
        if guest.out.try_send(news.to_string()).is_err() {
            open.sent = Default::default();
        }
    }

    // ---- what a phone asks --------------------------------------------------------------------

    fn find_chat(&self, id: &str, cx: &App) -> Option<Chat> {
        let live = |ix: &usize| self.panes[*ix].read(cx).kind.is_some();
        if let Some(rest) = id.strip_prefix("pane:") {
            let (ix, generation) = rest.split_once(':')?;
            let (ix, generation): (usize, u64) = (ix.parse().ok()?, generation.parse().ok()?);
            let seated = self.panes.get(ix)?.read(cx).conv_gen == generation;
            return Some(ix).filter(|ix| seated && live(ix)).map(Chat::Pane);
        }
        let id = id.strip_prefix("conv:")?;
        let pane = (0..self.panes.len()).filter(live).find(|ix| self.panes[*ix].read(cx).session_id().as_deref() == Some(id));
        pane.map(Chat::Pane).or_else(|| {
            let found = self.projects.iter().enumerate().find_map(|(ix, e)| Some((ix, e.conversations.iter().find(|c| c.id == id)?.clone())));
            found.map(|(ix, conv)| Chat::Past(ix, conv))
        })
    }

    pub(crate) fn phone_asks(&mut self, client: u64, message: &Value, window: &mut Window, cx: &mut Context<Self>) -> Result<(), String> {
        let text = |k: &str| message[k].as_str().unwrap_or_default();
        let gone = || t("Cette conversation n'est plus là.", "This chat is gone.").to_string();
        match text("op") {
            "open" => {
                self.open_on_phone(client, text("chat"), cx);
                return Ok(());
            }
            "close" => {
                if let Some(guest) = self.remote.guests.get_mut(&client) {
                    guest.open = None;
                }
                return Ok(());
            }
            "more" => {
                if let Some(open) = self.remote.guests.get_mut(&client).and_then(|g| g.open.as_mut()) {
                    open.shown += view::SHOWN;
                }
                return Ok(());
            }
            "new" => {
                let ix = self.projects.iter().position(|e| e.project.id == text("project"));
                let ix = ix.ok_or(t("Ce projet n'est plus là.", "This project is gone."))?;
                let kind = AgentKind::parse(text("agent")).filter(|k| self.remote.agents.contains(k));
                let kind = kind.ok_or(t("Cet agent n'est pas installé sur le Mac.", "This agent is not installed on the Mac."))?;
                let permission = view::permission_of(text("permission")).unwrap_or(PermissionLevel::Ask);
                let model = Some(text("model")).filter(|m| !m.is_empty()).map(str::to_string);
                let first = phone_message(text("text"))?;
                let pane = self.start_out_of_sight(ix, kind, None, model, permission, window, cx)?;
                self.panes[pane].clone().update(cx, |p, cx| p.send_from_afar(first, cx));
                let chat = self.chat_id(pane, cx);
                self.open_on_phone(client, &chat, cx);
                if let Some(guest) = self.remote.guests.get_mut(&client) {
                    guest.said.remove("started");
                    guest.tell("started", json!({"chat": chat}));
                }
                return Ok(());
            }
            _ => {}
        }
        let chat = self.find_chat(text("chat"), cx).ok_or_else(gone)?;
        if text("op") == "send" {
            let said = phone_message(text("text"))?;
            let pane = match chat {
                Chat::Pane(ix) if !self.panes[ix].read(cx).agent_is_gone() => ix,
                Chat::Pane(ix) => {
                    let p = self.panes[ix].read(cx);
                    let (conv, permission) = (p.conversation_record().ok_or_else(gone)?, p.permission);
                    let project = self.projects.iter().position(|e| e.project.path == conv.cwd).ok_or_else(gone)?;
                    self.begin_quietly(ix, project, conv.agent, Some(conv), None, permission, window, cx);
                    ix
                }
                Chat::Past(project, conv) => {
                    self.start_out_of_sight(project, conv.agent, Some(conv), None, PermissionLevel::Ask, window, cx)?
                }
            };
            self.panes[pane].clone().update(cx, |p, cx| p.send_from_afar(said, cx));
            return Ok(());
        }
        // The rest is for an agent at work.
        let Chat::Pane(ix) = chat else { return Err(gone()) };
        let pane = self.panes[ix].clone();
        let request = text("request").to_string();
        let answered = || t("Cette demande a déjà sa réponse.", "This request was already answered.").to_string();
        match text("op") {
            "stop" => pane.update(cx, |p, cx| p.interrupt(cx)),
            "decide" => {
                let decision = match text("decision") {
                    "allow" => ApprovalDecision::Allow,
                    "session" => ApprovalDecision::AllowForSession,
                    "deny" => ApprovalDecision::Deny { message: Some(text("why").trim().to_string()).filter(|w| !w.is_empty()) },
                    other => return Err(format!("decision {other}?")),
                };
                if !pane.read(cx).awaits(&request) {
                    return Err(answered());
                }
                pane.update(cx, |p, cx| p.approve(request, decision, cx));
            }
            "answer" => {
                let answers: Vec<Vec<String>> = serde_json::from_value(message["answers"].clone()).unwrap_or_default();
                if !pane.update(cx, |p, cx| p.answer_all(&request, answers, cx)) {
                    return Err(answered());
                }
            }
            other => return Err(format!("{other}?")),
        }
        Ok(())
    }

    fn open_on_phone(&mut self, client: u64, chat: &str, cx: &mut Context<Self>) {
        let past = match self.find_chat(chat, cx) {
            Some(Chat::Past(_, conv)) => Some(conv),
            _ => None,
        };
        let Some(guest) = self.remote.guests.get_mut(&client) else { return };
        guest.open = Some(Open { chat: chat.to_string(), shown: view::SHOWN, sent: Default::default(), past: None });
        let Some(conv) = past else { return };
        let chat = chat.to_string();
        let read = cx.background_spawn(async move {
            let mut past = Transcript::default();
            past.prepend_history_with_bash(crate::data::transcript(&conv), crate::data::load_bash_runs(&conv.id));
            past
        });
        cx.spawn(async move |this, cx| {
            let past = read.await;
            this.update(cx, |ws, _| {
                let open = ws.remote.guests.get_mut(&client).and_then(|g| g.open.as_mut());
                if let Some(open) = open.filter(|o| o.chat == chat) {
                    open.past = Some(past);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Start or resume a conversation in a pane of its own, without touching what the Mac shows.
    fn start_out_of_sight(
        &mut self,
        project: usize,
        kind: AgentKind,
        conv: Option<ConversationSummary>,
        model: Option<String>,
        permission: PermissionLevel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<usize, String> {
        let full = || t("Tous les agents travaillent déjà. Attends qu'un agent finisse ou arrête-le.", "All agents are busy. Wait for one to finish or stop it.");
        let at = self.pane_for_task(window, cx).ok_or_else(full)?;
        // A chat without a message has nothing to resume.
        let conv = match conv {
            Some(empty) if agentdeck_store::is_unused(&empty) => {
                self.drop_conversations(&[empty.id]);
                None
            }
            conv => conv,
        };
        self.master_release_pane(at, cx);
        let pane = &self.panes[at];
        let before = (pane.read(cx).permission, pane.read(cx).effort.clone());
        // Given back when the user starts something else in this pane.
        self.master.lent.entry(at).or_insert(before);
        self.begin_quietly(at, project, kind, conv, model, permission, window, cx);
        Ok(at)
    }

    fn begin_quietly(
        &mut self,
        at: usize,
        project: usize,
        kind: AgentKind,
        conv: Option<ConversationSummary>,
        model: Option<String>,
        permission: PermissionLevel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let project = self.projects[project].project.clone();
        // It must not take the keyboard from what the user is typing.
        let focus = window.focused(cx);
        self.panes[at].clone().update(cx, |p, cx| {
            let copy = p.worktree.take().filter(|_| p.kind.is_some() && p.session_id() == conv.as_ref().map(|c| c.id.clone()));
            p.permission = permission;
            p.solo = conv.as_ref().is_some_and(|c| c.parent.is_some());
            p.begin_with(kind, project, conv, copy, model.filter(|m| m != "default"), window, cx);
        });
        if let Some(focus) = focus {
            window.focus(&focus, cx);
        }
        self.done_unread[at] = false;
        self.turn_armed[at] = false;
        cx.notify();
    }
}

fn phone_message(text: &str) -> Result<String, String> {
    match text.trim() {
        "" => Err(t("Le message est vide.", "The message is empty.").into()),
        text if text.len() > MAX_MESSAGE => Err(t("Le message est trop long.", "The message is too long.").into()),
        text => Ok(text.to_string()),
    }
}
