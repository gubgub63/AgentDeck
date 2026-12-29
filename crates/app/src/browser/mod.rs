//! The browser panel: one page per chat pane, for the user and for the agent of that pane.

pub mod bridge;
#[cfg(any(test, not(any(target_os = "macos", windows))))]
#[path = "fake.rs"]
mod page;
#[cfg(all(target_os = "macos", not(test)))]
mod page;
pub mod servers;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui_kit::component::StyledExt as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;
use tokio::sync::mpsc;

use crate::i18n::t;
use crate::theme;
use crate::ui::{self, icon};
use crate::workspace::Workspace;
use bridge::Answer;
#[cfg(any(test, not(windows)))]
use page::Page;
#[cfg(all(windows, not(test)))]
use crate::webview::WebView as Page;
use servers::Server;

actions!(browser, [FocusAddress, ReloadPage]);

/// Something the page did by itself.
pub enum Event {
    /// A new document took the place of the last one.
    Arrived,
    Failed(String),
    /// JSON of a [`Line`].
    Console(String),
    /// JSON of the element the user pointed at. Empty when they gave up.
    Picked(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PageState {
    pub url: String,
    pub title: String,
    pub loading: bool,
    pub can_back: bool,
    pub can_forward: bool,
}

/// Where a script runs: with the page's own variables, or out of its sight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum World {
    Page,
    Own,
}

/// One line of the page's console.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
struct Line {
    level: String,
    text: String,
}

const MAX_LINES: usize = 200;
const LOOK_EVERY: Duration = Duration::from_millis(400);
const PAGE_PATIENCE: Duration = Duration::from_secs(20);
/// Time a page gets to react to a click before the agent hears about it.
const REACTION: Duration = Duration::from_millis(350);
/// Widths offered in the bar.
/// In French and in English.
const SCREENS: [((&str, &str), &str, Option<u32>); 4] = [
    (("Largeur du panneau", "Panel width"), "panel-right", None),
    (("Téléphone, 390 px", "Phone, 390 px"), "smartphone", Some(390)),
    (("Tablette, 768 px", "Tablet, 768 px"), "tablet", Some(768)),
    (("Ordinateur, 1280 px", "Computer, 1280 px"), "monitor", Some(1280)),
];

/// What is said when Windows lacks the component that shows web pages.
#[cfg(windows)]
pub fn no_runtime() -> &'static str {
    t(
        "Le composant Microsoft Edge WebView2 manque sur cet ordinateur. Installe-le, puis réessaie.",
        "The Microsoft Edge WebView2 component is missing on this computer. Install it, then try again.",
    )
}

/// Microsoft's page for it.
#[cfg(windows)]
pub const RUNTIME_DOWNLOAD: &str = "https://developer.microsoft.com/microsoft-edge/webview2/";

pub struct Browser {
    pane: usize,
    workspace: WeakEntity<Workspace>,
    address: Entity<InputState>,
    page: Option<Page>,
    state: PageState,
    /// The document asked last is there, or failed to come.
    settled: bool,
    error: Option<String>,
    log: Vec<Line>,
    log_open: bool,
    /// Width the page believes it has. `None`: the room it gets.
    screen: Option<u32>,
    /// Room in the panel, while the browser is on screen.
    room: Option<f32>,
    picking: bool,
    /// The agent used the page a moment ago.
    agent_until: Option<Instant>,
    /// Folder of the conversation this page belongs to.
    pub folder: Option<PathBuf>,
    pub servers: Vec<Server>,
    tasks: Vec<Task<()>>,
    _address_sub: Subscription,
}

/// What was typed in the address bar, as an address. Words are searched for.
pub fn to_url(text: &str) -> Option<String> {
    let text = text.trim();
    let lower = text.to_ascii_lowercase();
    if text.is_empty() {
        return None;
    }
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(text.to_string());
    }
    if text.parse::<u16>().is_ok_and(|port| port > 0) {
        return Some(format!("http://localhost:{text}"));
    }
    let host = lower.split(['/', '?', '#']).next().unwrap_or_default();
    let name = host.split(':').next().unwrap_or_default();
    let port = host.split_once(':').is_none_or(|(_, p)| p.parse::<u16>().is_ok());
    if !text.contains(char::is_whitespace) && port {
        let ip = name.parse::<std::net::Ipv4Addr>().is_ok();
        if name == "localhost" || name.ends_with(".localhost") || ip {
            return Some(format!("http://{text}"));
        }
        if name.contains('.') && !name.starts_with('.') && !name.ends_with('.') {
            return Some(format!("https://{text}"));
        }
    }
    let query: String = text
        .bytes()
        .map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect();
    Some(format!("https://duckduckgo.com/?q={query}"))
}

/// The sentence an element the user pointed at leaves in the composer.
fn picked_text(json: &str) -> Option<String> {
    let v: Value = serde_json::from_str(json).ok()?;
    let get = |k: &str| v[k].as_str().unwrap_or_default();
    let name = match get("text") {
        "" => format!("<{}>", get("tag")),
        text => tr!("<{}> « {} »", "<{}> “{}”", get("tag"), crate::session::one_line(text, 60)),
    };
    Some(tr!("Sur {}, l'élément {name} (`{}`) : ", "On {}, the element {name} (`{}`): ", get("url"), get("selector")))
}

impl Browser {
    pub fn follow_language(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.address.update(cx, |s, cx| s.set_placeholder(t("Adresse, port ou recherche", "Address, port or search"), window, cx));
    }

    pub fn new(pane: usize, workspace: WeakEntity<Workspace>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let address = cx.new(|cx| InputState::new(window, cx).placeholder(t("Adresse, port ou recherche", "Address, port or search")));
        let sub = cx.subscribe_in(&address, window, |this, address, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. })
                && let Some(url) = to_url(&address.read(cx).value())
            {
                this.go(&url, window, cx);
            }
        });
        Self {
            pane,
            workspace,
            address,
            page: None,
            state: PageState::default(),
            settled: true,
            error: None,
            log: Vec::new(),
            log_open: false,
            screen: None,
            room: None,
            picking: false,
            agent_until: None,
            folder: None,
            servers: Vec::new(),
            tasks: Vec::new(),
            _address_sub: sub,
        }
    }

    pub fn is_blank(&self) -> bool {
        self.page.is_none()
    }

    #[cfg(test)]
    pub fn url(&self) -> &str {
        &self.state.url
    }

    #[cfg(test)]
    pub fn ran(&self) -> Vec<String> {
        self.page.as_ref().map(|p| p.ran.borrow().clone()).unwrap_or_default()
    }

    #[cfg(test)]
    pub fn zoom(&self) -> f32 {
        self.page.as_ref().map_or(1.0, |p| p.zoom.get())
    }

    /// Forget the page: the pane is about to show another project.
    pub fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.tasks.clear();
        self.page = None;
        self.state = PageState::default();
        self.settled = true;
        self.error = None;
        self.log.clear();
        self.screen = None;
        self.picking = false;
        self.address.update(cx, |s, cx| s.set_value("", window, cx));
        cx.notify();
    }

    /// Called at each drawing of the window: `room` is `None` while the page is not on screen.
    pub fn set_room(&mut self, room: Option<f32>) {
        if self.room != room {
            self.room = room;
            self.fit();
        }
    }

    /// Width of the page on screen, and its zoom: a wide screen shrinks to the room there is.
    fn fit(&self) -> Option<f32> {
        let page = self.page.as_ref()?;
        let Some(screen) = self.screen.map(|w| w as f32) else {
            page.zoom(1.0);
            return None;
        };
        // Out of sight, the page keeps its size.
        let shown = self.room.map_or(page.width(), |room| room.min(screen));
        page.zoom(shown / screen);
        Some(shown)
    }

    fn set_screen(&mut self, screen: Option<u32>, cx: &mut Context<Self>) {
        self.screen = screen;
        self.fit();
        cx.notify();
    }

    fn ensure_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Result<(), String> {
        if self.page.is_some() {
            return Ok(());
        }
        let (send, mut events) = mpsc::unbounded_channel();
        self.page = Some(Page::new(send, window, cx)?);
        self.fit();
        self.tasks.push(cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = events.recv().await {
                if this.update_in(cx, |this, window, cx| this.on_event(event, window, cx)).is_err() {
                    break;
                }
            }
        }));
        // WebKit says nothing when a page changes its own address or title.
        self.tasks.push(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(LOOK_EVERY).await;
                if this.update_in(cx, |this, window, cx| this.look(window, cx)).is_err() {
                    break;
                }
            }
        }));
        Ok(())
    }

    fn look(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = &self.page else { return };
        let state = page.state();
        let agent_left = self.agent_until.take_if(|until| *until <= Instant::now()).is_some();
        if self.settled && self.error.is_none() && !state.loading && !state.url.is_empty() {
            self.show_address(&state.url, window, cx);
        }
        if state == self.state && !agent_left {
            return;
        }
        self.state = state;
        cx.notify();
    }

    fn leave_address(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.address.focus_handle(cx).is_focused(window) {
            window.blur(cx);
        }
    }

    fn show_address(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        // Never under the user's hands.
        if !self.address.focus_handle(cx).is_focused(window) && self.address.read(cx).value() != url {
            self.address.update(cx, |s, cx| s.set_value(url.to_string(), window, cx));
        }
    }

    fn on_event(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            Event::Arrived => {
                self.settled = true;
                self.error = None;
                self.picking = false;
                self.log.clear();
            }
            Event::Failed(why) => {
                self.settled = true;
                self.error = Some(why);
            }
            Event::Console(json) => {
                if let Ok(line) = serde_json::from_str(&json) {
                    if self.log.len() == MAX_LINES {
                        self.log.remove(0);
                    }
                    self.log.push(line);
                }
            }
            Event::Picked(json) => {
                self.picking = false;
                if let Some(text) = picked_text(&json) {
                    self.with_chat(window, cx, move |chat, window, cx| chat.prefill_composer(text, window, cx));
                }
            }
        }
        self.look(window, cx);
        cx.notify();
    }

    fn with_chat(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut crate::chat_pane::ChatPane, &mut Window, &mut Context<crate::chat_pane::ChatPane>) + 'static,
    ) {
        let (workspace, pane) = (self.workspace.clone(), self.pane);
        cx.defer_in(window, move |_, window, cx| {
            let chat = workspace.upgrade().and_then(|ws| ws.read(cx).panes.get(pane).cloned());
            if let Some(chat) = chat {
                chat.update(cx, |chat, cx| f(chat, window, cx));
            }
        });
    }

    pub fn go(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.error = self.ensure_page(window, cx).err();
        if let Some(page) = &self.page {
            self.settled = false;
            if !page.load(url) {
                self.settled = true;
                self.error = Some(t("Adresse illisible", "Unreadable address").into());
            }
            self.leave_address(window, cx);
            self.show_address(url, window, cx);
        }
        cx.notify();
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        if let Some(page) = &self.page {
            if self.state.loading { page.stop() } else { page.reload() }
            cx.notify();
        }
    }

    pub fn focus_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.address.update(cx, |s, cx| {
            s.focus(window, cx);
            s.select_all(window, cx);
        });
    }

    fn toggle_picking(&mut self, cx: &mut Context<Self>) {
        if let Some(page) = &self.page {
            self.picking = !self.picking;
            drop(page.run(&format!("return __deck.pick({})", self.picking), World::Own));
            cx.notify();
        }
    }

    /// Attach what the page shows to the next message.
    fn attach_picture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = &self.page else { return };
        let picture = page.picture();
        cx.spawn_in(window, async move |this, cx| {
            let result = picture.await.unwrap_or_else(|_| Err(t("la page est fermée", "the page is closed").into()));
            let saved = result.and_then(|png| save_picture(&png).map_err(|e| e.to_string()));
            this.update_in(cx, |this, window, cx| match saved {
                Ok(path) => this.with_chat(window, cx, move |chat, window, cx| {
                    chat.add_image_paths(&[path], cx);
                    chat.focus_input(window, cx);
                }),
                Err(why) => {
                    this.error = Some(tr!("Capture impossible : {why}", "Screenshot failed: {why}"));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    // ---- the agent ---------------------------------------------------------------------------

    /// One call of the agent. The answer comes once the page has reacted.
    pub fn call(&mut self, tool: &str, input: &Value, window: &mut Window, cx: &mut Context<Self>) -> Task<Answer> {
        let blank = "The browser is empty: open an address first.";
        self.agent_until = Some(Instant::now() + Duration::from_secs(4));
        cx.notify();
        if tool == "open" {
            let url = input["url"].as_str().and_then(to_url).filter(|_| input["url"].as_str().is_some_and(|u| !u.contains(' ')));
            let Some(url) = url else { return Task::ready(Answer::failed("`url` is not an address.")) };
            self.go(&url, window, cx);
        }
        let Some(page) = &self.page else {
            return Task::ready(Answer::failed(self.error.clone().unwrap_or_else(|| blank.into())));
        };
        page.agent_acts(Duration::from_secs(4));
        let ref_ = input["ref"].as_u64().or_else(|| input["ref"].as_str()?.parse().ok()).unwrap_or(0);
        let read = "return __deck.read()";
        let (script, world) = match tool {
            "open" | "read" => (read.to_string(), World::Own),
            "click" => (format!("return __deck.click({ref_})"), World::Own),
            "type" => {
                let text = Value::from(input["text"].as_str().unwrap_or_default());
                (format!("return __deck.type({ref_}, {text}, {})", input["submit"].as_bool().unwrap_or(false)), World::Own)
            }
            "evaluate" => {
                let body = input["script"].as_str().unwrap_or_default();
                let show = "typeof v === 'string' ? v : (JSON.stringify(v) ?? String(v))";
                (format!("const v = await (async () => {{\n{body}\n}})(); return {show};"), World::Page)
            }
            "console" => {
                let lines: Vec<String> = self.log.iter().map(|l| format!("{}: {}", l.level, l.text)).collect();
                return Task::ready(Answer::text(if lines.is_empty() { "The console is empty.".into() } else { lines.join("\n") }));
            }
            "resize" => {
                let width = input["width"].as_u64().unwrap_or(0).min(4000) as u32;
                self.set_screen((width > 0).then_some(width.max(200)), cx);
                (String::new(), World::Own)
            }
            "screenshot" => (String::new(), World::Own),
            _ => return Task::ready(Answer::failed(format!("unknown tool {tool}"))),
        };
        let tool = tool.to_string();
        let logged = self.log.len();
        cx.spawn_in(window, async move |this, cx| {
            let gone = || Answer::failed("The browser was closed.");
            let closed = "The page went away.".to_string();
            if tool == "open" && !Self::settle(&this, cx).await {
                return Answer::failed("The page is still loading after 20 seconds.");
            }
            if tool == "open"
                && let Ok(Some(why)) = this.read_with(cx, |this, _| this.error.clone())
            {
                return Answer::failed(format!("The page did not load: {why}"));
            }
            if tool == "screenshot" {
                let Ok(Some(picture)) = this.read_with(cx, |this, _| this.page.as_ref().map(Page::picture)) else { return gone() };
                return match picture.await.unwrap_or(Err(closed)) {
                    Ok(png) => Answer { image: Some(png), text: String::new(), failed: false },
                    Err(why) => Answer::failed(why),
                };
            }
            let mut said = String::new();
            if !script.is_empty() {
                let run = this.read_with(cx, |this, _| this.page.as_ref().map(|p| p.run(&script, world)));
                let Ok(Some(run)) = run else { return gone() };
                match run.await.unwrap_or(Err(closed)) {
                    Ok(text) => said = text,
                    Err(why) => return Answer::failed(why),
                }
            }
            if matches!(tool.as_str(), "click" | "type" | "resize") {
                cx.background_executor().timer(REACTION).await;
                Self::settle(&this, cx).await;
            }
            let end = this.update_in(cx, |this, window, cx| {
                this.look(window, cx);
                let page = format!("{}\n{}", this.state.title, this.state.url);
                // A new document starts a new log.
                let new = this.log.get(logged..).unwrap_or(&this.log);
                let errors: Vec<&str> = new.iter().filter(|l| l.level == "error").map(|l| l.text.as_str()).collect();
                (page, errors.join("\n"))
            });
            let Ok((page, errors)) = end else { return gone() };
            Answer::text(match tool.as_str() {
                "open" | "read" => format!("{page}\n\n{said}"),
                "evaluate" => said,
                "resize" => "Done.".into(),
                _ if errors.is_empty() => format!("{said}\nNow on: {page}"),
                _ => format!("{said}\nNow on: {page}\nNew errors in the console:\n{errors}"),
            })
        })
    }

    /// Wait for the document asked last. `false` when it takes too long.
    async fn settle(this: &WeakEntity<Self>, cx: &mut AsyncWindowContext) -> bool {
        let step = Duration::from_millis(100);
        for _ in 0..PAGE_PATIENCE.as_millis() / step.as_millis() {
            let ready = this.read_with(cx, |this, _| this.settled && !this.page.as_ref().is_some_and(|p| p.state().loading));
            if ready.unwrap_or(true) {
                return true;
            }
            cx.background_executor().timer(step).await;
        }
        false
    }

    // ---- drawing -----------------------------------------------------------------------------

    fn bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let on = self.page.is_some();
        let (state, errors) = (&self.state, self.log.iter().filter(|l| l.level == "error").count());
        let button = |id: &'static str, glyph: &str, tip: &'static str, on: bool| {
            ui::icon_button(id, glyph, tip).debug_selector(move || id.into()).when(!on, |b| b.opacity(0.35).cursor_default())
        };
        let reload = if state.loading { ("x", t("Arrêter", "Stop")) } else { ("refresh-cw", if cfg!(windows) { t("Recharger  Ctrl+R", "Reload  Ctrl+R") } else { t("Recharger  ⌘R", "Reload  ⌘R") }) };
        div()
            .h_flex()
            .items_center()
            .gap_0p5()
            .px_2()
            .h(px(40.))
            .flex_none()
            .border_b_1()
            .border_color(theme::border())
            .child(button("web-back", "arrow-left", t("Page précédente", "Previous page"), state.can_back).on_click(cx.listener(|this, _, window, cx| {
                this.leave_address(window, cx);
                if let Some(page) = &this.page {
                    page.back();
                }
            })))
            .child(button("web-forward", "arrow-right", t("Page suivante", "Next page"), state.can_forward).on_click(cx.listener(|this, _, window, cx| {
                this.leave_address(window, cx);
                if let Some(page) = &this.page {
                    page.forward();
                }
            })))
            .child(button("web-reload", reload.0, reload.1, on).on_click(cx.listener(|this, _, _, cx| this.reload(cx))))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .mx_1()
                    .h(px(28.))
                    .px_1()
                    .h_flex()
                    .items_center()
                    .rounded(px(theme::RADIUS_CONTROL))
                    .bg(theme::bg_field())
                    .child(Input::new(&self.address).appearance(false).bordered(false).text_size(px(theme::TEXT_UI))),
            )
            .child(
                button("web-pick", "crosshair", t("Montrer un élément à l'agent", "Show an element to the agent"), on)
                    .when(self.picking, |b| b.bg(theme::bg_selected()).text_color(theme::blue()))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_picking(cx))),
            )
            .child(
                button("web-picture", "camera", t("Joindre une capture au message", "Attach a screenshot to the message"), on)
                    .on_click(cx.listener(|this, _, window, cx| this.attach_picture(window, cx))),
            )
            .child(
                button("web-console", "terminal", t("Console de la page", "Page console"), on)
                    .relative()
                    .when(self.log_open, |b| b.bg(theme::bg_selected()))
                    .when(errors > 0, |b| b.child(div().absolute().top(px(4.)).right(px(4.)).child(ui::dot(theme::red(), 6.))))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.log_open = this.page.is_some() && !this.log_open;
                        cx.notify();
                    })),
            )
            .child(button("web-outside", "arrow-up-right", t("Ouvrir dans ton navigateur", "Open in your browser"), on).on_click(cx.listener(|this, _, _, cx| {
                if this.state.url.starts_with("http") {
                    cx.open_url(&this.state.url);
                }
            })))
    }

    /// Under the page: which screen it is shown for, and who holds it.
    fn foot(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let screens = SCREENS.iter().enumerate().map(|(ix, (tip, glyph, width))| {
            let active = self.screen == *width;
            ui::icon_button(("web-screen", ix), glyph, t(tip.0, tip.1))
                .debug_selector(move || format!("web-screen-{ix}"))
                .size(px(24.))
                .when(active, |b| b.bg(theme::bg_selected()).text_color(theme::text()))
                .on_click(cx.listener(move |this, _, _, cx| this.set_screen(*width, cx)))
        });
        let note = if self.picking {
            Some((t("Clique sur un élément de la page, Échap pour annuler", "Click an element of the page, Esc to cancel"), theme::blue()))
        } else if self.agent_until.is_some() {
            Some((t("L'agent utilise cette page", "The agent is using this page"), theme::amber()))
        } else {
            None
        };
        let custom = self.screen.filter(|w| SCREENS.iter().all(|s| s.2 != Some(*w)));
        div()
            .h_flex()
            .items_center()
            .gap_0p5()
            .h(px(32.))
            .px_2()
            .flex_none()
            .border_t_1()
            .border_color(theme::border())
            .text_size(px(theme::TEXT_SMALL))
            .children(screens)
            .children(custom.map(|w| div().px_1().text_color(theme::text_muted()).child(format!("{w} px"))))
            .child(div().flex_1())
            .children(note.map(|(text, color)| {
                div().min_w_0().h_flex().items_center().gap_1p5().text_color(theme::text_muted()).child(ui::dot(color, 6.)).child(div().truncate().child(text))
            }))
    }

    fn console(&self) -> impl IntoElement {
        let lines = self.log.iter().rev().take(100).map(|l| {
            let color = match l.level.as_str() {
                "error" => theme::red(),
                "warn" => theme::amber(),
                _ => theme::text_muted(),
            };
            div().px_3().py_1().border_b_1().border_color(theme::border_faint()).text_color(color).child(l.text.clone())
        });
        div()
            .id("web-log")
            .debug_selector(|| "web-log".into())
            .flex_none()
            .h(px(180.))
            .overflow_y_scroll()
            .border_t_1()
            .border_color(theme::border())
            .bg(theme::bg_surface())
            .font_family(theme::MONO)
            .text_size(px(theme::TEXT_SMALL))
            .when(self.log.is_empty(), |d| d.child(div().p_3().text_color(theme::text_faint()).child(t("La page n'a rien écrit.", "The page logged nothing."))))
            .children(lines)
    }

    fn start_page(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let servers = self.servers.iter().enumerate().map(|(ix, server)| {
            let url = server.url();
            server_row(("web-server", ix), server).on_click(cx.listener(move |this, _, window, cx| this.go(&url, window, cx)))
        });
        let none = self.servers.is_empty();
        div().size_full().v_flex().items_center().justify_center().p_6().child(
            div()
                .w_full()
                .max_w(px(320.))
                .v_flex()
                .gap_3()
                .child(
                    div()
                        .v_flex()
                        .items_center()
                        .gap_2()
                        .child(icon("globe").size_6().text_color(theme::text_faint()))
                        .child(div().text_color(theme::text_muted()).text_center().child(if none {
                            t("L'agent n'a lancé aucun serveur. Tape une adresse, ou demande-lui de lancer le site et de l'ouvrir ici.", "The agent has not started any server. Type an address, or ask it to start the site and open it here.")
                        } else {
                            t("Serveurs lancés par l'agent", "Servers started by the agent")
                        })),
                )
                .when(!none, |d| d.child(ui::row_group(servers.map(|s| s.into_any_element()).collect()))),
        )
    }
}

/// A dev server in a list: port and program.
pub fn server_row(id: impl Into<ElementId>, server: &Server) -> Stateful<Div> {
    let port = server.port;
    div()
        .id(id)
        .debug_selector(move || format!("server-{port}"))
        .h(px(34.))
        .px_3()
        .h_flex()
        .items_center()
        .gap_2()
        .cursor_pointer()
        .text_size(px(theme::TEXT_UI))
        .hover(|d| d.bg(theme::bg_hover()))
        .child(ui::dot(theme::green(), 6.))
        .child(div().child(format!("localhost:{port}")))
        .child(div().flex_1().min_w_0().truncate().text_color(theme::text_faint()).child(server.program.clone()))
        .child(icon("arrow-right").size_3().text_color(theme::text_faint()))
}

fn save_picture(png: &[u8]) -> std::io::Result<PathBuf> {
    let folder = std::env::temp_dir().join("agentdeck-captures");
    std::fs::create_dir_all(&folder)?;
    let path = folder.join(format!("page-{}.png", uuid::Uuid::new_v4()));
    std::fs::write(&path, png)?;
    Ok(path)
}

impl Render for Browser {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.fit();
        let body = match (&self.page, &self.error) {
            (None, None) => self.start_page(cx).into_any_element(),
            (_, Some(why)) => div()
                .size_full()
                .v_flex()
                .items_center()
                .justify_center()
                .gap_3()
                .p_6()
                .child(icon("circle-alert").size_6().text_color(theme::text_faint()))
                .child(div().text_center().text_color(theme::text_muted()).child(why.clone()))
                .map(|d| {
                    #[cfg(windows)]
                    let d = d.when(why.as_str() == no_runtime(), |d| {
                        d.child(ui::outline_button("web-runtime", t("Télécharger WebView2", "Download WebView2")).on_click(|_, _, cx| cx.open_url(RUNTIME_DOWNLOAD)))
                    });
                    d
                })
                .child(ui::outline_button("web-retry", t("Réessayer", "Try again")).on_click(cx.listener(|this, _, window, cx| {
                    if let Some(url) = to_url(&this.address.read(cx).value()) {
                        this.go(&url, window, cx);
                    }
                })))
                .into_any_element(),
            (Some(page), None) => div()
                .size_full()
                .flex()
                .justify_center()
                .child(div().h_full().map(|d| match shown {
                    Some(width) => d.w(px(width)),
                    None => d.w_full(),
                }).child(page.native()))
                .into_any_element(),
        };
        div()
            .id("browser")
            .debug_selector(|| "browser".into())
            .key_context("Browser")
            .on_action(cx.listener(|this, _: &FocusAddress, window, cx| this.focus_address(window, cx)))
            .on_action(cx.listener(|this, _: &ReloadPage, _, cx| this.reload(cx)))
            .size_full()
            .v_flex()
            .child(self.bar(cx))
            .child(div().flex_1().min_h_0().child(body))
            .when(self.log_open && self.page.is_some(), |d| d.child(self.console()))
            .when(self.page.is_some(), |d| d.child(self.foot(cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::{picked_text, to_url};
    use serde_json::json;

    #[test]
    fn the_address_bar_takes_ports_hosts_and_words() {
        let url = |t: &str| to_url(t).unwrap_or_default();
        assert_eq!(url("3000"), "http://localhost:3000");
        assert_eq!(url("localhost:5173/app"), "http://localhost:5173/app");
        assert_eq!(url("127.0.0.1:80"), "http://127.0.0.1:80");
        assert_eq!(url(" example.com/a?b "), "https://example.com/a?b");
        assert_eq!(url("https://example.com"), "https://example.com");
        assert_eq!(url("flexbox gap"), "https://duckduckgo.com/?q=flexbox%20gap");
        assert_eq!(url("javascript:alert(1)"), "https://duckduckgo.com/?q=javascript%3Aalert%281%29");
        assert_eq!(url("file:///etc/passwd"), "https://duckduckgo.com/?q=file%3A%2F%2F%2Fetc%2Fpasswd");
        assert_eq!(to_url("  "), None);
    }

    #[test]
    fn a_picked_element_is_named_in_the_composer() {
        let json = json!({"url": "http://localhost:3000/", "selector": "#save", "tag": "button", "text": "Enregistrer"}).to_string();
        assert_eq!(picked_text(&json).unwrap(), "Sur http://localhost:3000/, l'élément <button> « Enregistrer » (`#save`) : ");
        assert_eq!(picked_text(""), None);
    }
}
