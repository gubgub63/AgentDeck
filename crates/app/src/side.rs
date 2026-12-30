//! The panel on the right: the changes of the project on screen, its files, a terminal and the browser.
//! What the project is at is in a card of its own (see `card`).

use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use crate::i18n::t;
use crate::browser::bridge::{self, Answer, Service};
use crate::browser::servers::{self, Server};
use crate::ship::{self, Repo};
use crate::theme;
use crate::ui::{self, icon};
use crate::workspace::{DragChanges, DragGhost, Workspace};
use crate::{changes, terminal};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Changes,
    Files,
    Terminal,
    Browser,
}

/// Pull request of the branch on screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pull {
    pub number: u64,
    pub title: String,
    pub url: String,
    /// `OPEN`, `MERGED` or `CLOSED`.
    pub state: String,
    pub draft: bool,
}

#[derive(Default)]
pub struct SideState {
    pub tab: Tab,
    /// Folder the rest was read in.
    pub cwd: Option<PathBuf>,
    pub repo: Option<Repo>,
    /// The first look at the folder is over: no `repo` means no repository.
    pub looked: bool,
    pub pull: Option<Pull>,
    /// Branch `pull` was asked for.
    pull_of: Option<(PathBuf, String)>,
    pub servers: Vec<Server>,
    /// The agent opened a page while another tab was on screen.
    pub browser_news: bool,
    /// Apps that can open the folder.
    pub editors: Vec<&'static str>,
    /// The card is on screen, and where.
    pub card_room: Option<crate::card::CardRoom>,
    /// Its list of apps is unfolded.
    pub card_apps: bool,
    /// Its list of agents is folded.
    pub card_team_folded: bool,
    watch: Option<Task<()>>,
}

/// Servers start and stop at any time.
const SERVERS_EVERY: Duration = Duration::from_secs(4);
/// Room a web page, a file or a terminal needs to look like something.
const WIDE: f32 = 560.0;
/// Room the names of all the tabs take.
const TABS_W: f32 = 440.0;
const EDITORS: [&str; 5] = ["Cursor", "Visual Studio Code", "Zed", "Windsurf", "Xcode"];

impl Workspace {
    /// Show `tab`, or close the panel when it is already there.
    pub fn toggle_side(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        if self.changes.visible && self.side.tab == tab {
            // The keyboard must not stay in a terminal that is out of sight.
            if tab == Tab::Terminal {
                self.panes[self.focused].clone().update(cx, |p, cx| p.focus_input(window, cx));
            }
            self.close_side(cx);
        } else {
            self.enter_side(tab, window, cx);
        }
    }

    /// Show `tab` and make it ready to use.
    pub fn enter_side(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        self.open_side(tab, cx);
        match tab {
            Tab::Browser => {
                let browser = self.browsers[self.focused].clone();
                browser.update(cx, |b, cx| {
                    if b.is_blank() {
                        b.focus_address(window, cx);
                    }
                });
            }
            Tab::Terminal => self.enter_terminal(window, cx),
            _ => {}
        }
    }

    /// Tell the file tree which folder is on screen, before the window is drawn.
    pub(crate) fn place_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.changes.visible && self.side.tab == Tab::Files;
        let root = if shown { self.focused_session_cwd(cx) } else { None };
        let status = shown.then(|| self.changes.snapshot.files.iter().map(|f| (f.path.clone(), f.status)).collect());
        self.files.clone().update(cx, |f, cx| {
            f.place(root, window, cx);
            if let Some(status) = status {
                f.set_status(status, cx);
            }
        });
    }

    pub fn open_side(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.side.tab = tab;
        if tab == Tab::Browser {
            self.side.browser_news = false;
        }
        if matches!(tab, Tab::Browser | Tab::Files | Tab::Terminal) {
            self.changes.width = self.changes.width.max(WIDE);
        }
        if !self.changes.visible {
            self.changes.visible = true;
            self.sidebar_before_changes = Some(self.sidebar_visible);
            self.reload_changes(cx);
        }
        cx.notify();
    }

    pub fn close_side(&mut self, cx: &mut Context<Self>) {
        self.changes.visible = false;
        self.changes.overlay = false;
        if self.side.card_room.is_none() {
            self.side.watch = None;
        }
        if let Some(was) = self.sidebar_before_changes.take() {
            self.sidebar_visible = was;
        }
        cx.notify();
    }

    /// Read the state of the folder on screen, then keep an eye on its servers while the panel or the card is open.
    pub(crate) fn reload_side(&mut self, cx: &mut Context<Self>) {
        if !self.changes.visible && self.side.card_room.is_none() {
            return;
        }
        if self.side.editors.is_empty() {
            self.side.editors = editors();
        }
        let Some(cwd) = self.focused_session_cwd(cx) else { return };
        if self.side.cwd.as_ref() != Some(&cwd) {
            self.side.cwd = Some(cwd.clone());
            self.side.repo = None;
            self.side.looked = false;
            self.side.pull = None;
            self.side.servers.clear();
        }
        let asked = self.side.pull_of.clone();
        self.side.watch = Some(cx.spawn(async move |this, cx| {
            let folder = cwd.clone();
            let repo = cx.background_spawn(async move { ship::inspect(&folder) }).await;
            let branch = repo.as_ref().filter(|r| r.gh && r.remote.is_some() && !r.on_default()).and_then(|r| r.branch.clone());
            this.update(cx, |ws, cx| {
                ws.side.repo = repo;
                ws.side.looked = true;
                cx.notify();
            })
            .ok();
            // One request to GitHub per branch, not one per change.
            let wanted = branch.map(|b| (cwd.clone(), b));
            if wanted != asked {
                let of = wanted.clone();
                let pull = cx.background_spawn(async move { of.and_then(|(cwd, branch)| pull_request(&cwd, &branch)) }).await;
                this.update(cx, |ws, cx| {
                    ws.side.pull = pull;
                    ws.side.pull_of = wanted;
                    cx.notify();
                })
                .ok();
            }
            loop {
                let folder = cwd.clone();
                let found = cx.background_spawn(async move { servers::of(&folder) }).await;
                let alive = this.update(cx, |ws, cx| ws.show_servers(found, cx));
                if alive.is_err() {
                    return;
                }
                cx.background_executor().timer(SERVERS_EVERY).await;
            }
        }));
    }

    /// The pull request may just have been opened: ask again.
    pub(crate) fn forget_pull(&mut self) {
        self.side.pull_of = None;
    }

    fn show_servers(&mut self, found: Vec<Server>, cx: &mut Context<Self>) {
        if self.side.servers != found {
            self.side.servers = found;
            cx.notify();
        }
        let browser = self.browsers[self.focused].clone();
        if browser.read(cx).servers != self.side.servers {
            let servers = self.side.servers.clone();
            browser.update(cx, |b, cx| {
                b.servers = servers;
                cx.notify();
            });
        }
    }

    /// Open `url` in the browser of the pane on screen.
    pub fn browse(&mut self, url: String, window: &mut Window, cx: &mut Context<Self>) {
        self.open_side(Tab::Browser, cx);
        self.browsers[self.focused].clone().update(cx, |b, cx| b.go(&url, window, cx));
    }

    /// Answer the calls of every agent, for as long as the window lives.
    pub(crate) fn serve_agents(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut calls) = bridge::calls() else { return };
        cx.spawn_in(window, async move |this, cx| {
            while let Some(call) = calls.recv().await {
                let answer = this.update_in(cx, |ws, window, cx| match call.service {
                    Service::Browser => ws.browser_call(call.pane, &call.tool, &call.input, window, cx),
                    Service::Agents => ws.agents_call(call.pane, &call.tool, &call.input, window, cx),
                });
                let Ok(answer) = answer else { return };
                // Not in turn: a slow page must not hold the other agents.
                cx.spawn(async move |_| {
                    call.reply.send(answer.await).ok();
                })
                .detach();
            }
        })
        .detach();
    }

    fn browser_call(&mut self, pane: usize, tool: &str, input: &Value, window: &mut Window, cx: &mut Context<Self>) -> Task<Answer> {
        let Some(browser) = self.browsers.get(pane).cloned() else {
            return Task::ready(Answer::failed("This conversation is closed."));
        };
        self.follow_project(pane, window, cx);
        if tool == "open" && pane == self.focused {
            if !self.changes.visible && !self.master_open && !self.settings_open && !self.mission_control {
                self.open_side(Tab::Browser, cx);
            } else if self.side.tab != Tab::Browser {
                self.side.browser_news = true;
                cx.notify();
            }
        }
        browser.update(cx, |b, cx| b.call(tool, input, window, cx))
    }

    /// A pane that moves to another project starts with an empty browser.
    fn follow_project(&mut self, pane: usize, window: &mut Window, cx: &mut Context<Self>) {
        let folder = self.panes[pane].read(cx).project.as_ref().map(|p| p.path.clone()).or_else(|| self.focused_cwd());
        let browser = &self.browsers[pane];
        if folder.is_some() && browser.read(cx).folder != folder {
            browser.clone().update(cx, |b, cx| {
                if b.folder.is_some() {
                    b.clear(window, cx);
                }
                b.folder = folder;
            });
        }
    }

    /// Tell each browser whether it is on screen, before the window is drawn.
    pub(crate) fn place_browsers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.changes.visible && self.side.tab == Tab::Browser;
        if shown {
            self.follow_project(self.focused, window, cx);
        }
        for (ix, browser) in self.browsers.iter().enumerate() {
            let room = (shown && ix == self.focused).then_some(self.changes.width - 1.0);
            browser.update(cx, |b, _| b.set_room(room));
        }
    }
}

fn pull_request(cwd: &Path, branch: &str) -> Option<Pull> {
    let out = agentdeck_core::platform::command("gh")
        .args(["pr", "list", "--head", branch, "--state", "all", "--limit", "1", "--json", "number,title,url,state,isDraft"])
        .current_dir(cwd)
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    parse_pull(&String::from_utf8_lossy(&out.stdout))
}

fn parse_pull(json: &str) -> Option<Pull> {
    let list: Value = serde_json::from_str(json).ok()?;
    let v = list.get(0)?;
    let text = |k: &str| v[k].as_str().map(str::to_string);
    Some(Pull {
        number: v["number"].as_u64()?,
        title: text("title")?,
        url: text("url").filter(|u| u.starts_with("https://"))?,
        state: text("state")?,
        draft: v["isDraft"].as_bool().unwrap_or(false),
    })
}

/// The command line of an editor, which is how Windows finds it.
#[cfg(windows)]
pub(crate) fn editor_command(app: &str) -> Option<PathBuf> {
    let name = match app {
        "Cursor" => "cursor",
        "Visual Studio Code" => "code",
        "Zed" => "zed",
        "Windsurf" => "windsurf",
        _ => return None,
    };
    agentdeck_core::cli::find_on_path(name)
}

#[cfg(windows)]
fn editors() -> Vec<&'static str> {
    ["Explorer", "Terminal"].into_iter().chain(EDITORS.into_iter().filter(|app| editor_command(app).is_some())).collect()
}

#[cfg(not(windows))]
fn editors() -> Vec<&'static str> {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let has = |app: &str| [PathBuf::from("/Applications"), home.join("Applications")].iter().any(|d| d.join(format!("{app}.app")).exists());
    ["Finder", "Terminal"].into_iter().chain(EDITORS.into_iter().filter(|app| has(app))).collect()
}

pub fn render(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let overlay = ws.changes.overlay;
    let body = match ws.side.tab {
        Tab::Changes => changes::render(ws, cx).into_any_element(),
        Tab::Files => ws.files.clone().into_any_element(),
        Tab::Terminal => terminal::render(ws, cx),
        Tab::Browser => ws.browsers[ws.focused].clone().into_any_element(),
    };
    div()
        .h_flex()
        .h_full()
        .flex_none()
        .relative()
        .when(overlay, |d| d.absolute().right_0().top_0().bottom_0().shadow_lg())
        .child(
            div()
                .id("side-panel")
                .debug_selector(|| "side-panel".into())
                .occlude()
                .v_flex()
                .h_full()
                .w(px(ws.changes.width))
                .flex_none()
                .bg(if overlay { theme::bg_raised() } else { theme::bg_pane() })
                .border_l_1()
                .border_color(theme::border())
                .child(tabs(ws, cx))
                .child(div().flex_1().min_h_0().child(body)),
        )
        .child(
            div()
                .id("changes-resize")
                .absolute()
                .top_0()
                .bottom_0()
                .left(px(-3.))
                .w(px(6.))
                .occlude()
                .cursor_col_resize()
                .child(div().mx_auto().w(px(2.)).h_full().hover(|d| d.bg(theme::white(0.14))))
                .on_drag(DragChanges, |_, _, _, cx| cx.new(|_| DragGhost)),
        )
}

fn tabs(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let files = ws.changes.snapshot.files.len();
    // In a narrow panel only the tab on screen keeps its name.
    let named = ws.changes.width >= TABS_W;
    let tab = |id: &'static str, label: &'static str, glyph: &'static str, tab: Tab, cx: &mut Context<Workspace>| {
        let on = ws.side.tab == tab;
        div()
            .id(id)
            .debug_selector(move || id.into())
            .flex_none()
            .h(px(28.))
            .px_2p5()
            .rounded(px(theme::RADIUS_CONTROL))
            .h_flex()
            .items_center()
            .gap_1p5()
            .cursor_pointer()
            .text_size(px(theme::TEXT_UI))
            .text_color(if on { theme::text() } else { theme::text_muted() })
            .when(on, |d| d.bg(theme::bg_selected()).font_weight(FontWeight::MEDIUM))
            .when(!on, |d| d.hover(|d| d.bg(theme::bg_hover()).text_color(theme::text())))
            .on_click(cx.listener(move |this, _, window, cx| this.enter_side(tab, window, cx)))
            .child(icon(glyph).size_3p5())
            .when(on || named, |d| d.child(label))
            .when(!on && !named, |d| d.tooltip(ui::tip(label)))
    };
    div()
        .h_flex()
        .items_center()
        .gap_1()
        .h(px(theme::TOPBAR_H))
        .px_2()
        .flex_none()
        .border_b_1()
        .border_color(theme::border())
        .when(!cfg!(windows), |d| d.window_control_area(WindowControlArea::Drag))
        .child(tab("side-changes", t("Modifs", "Changes"), "file-diff", Tab::Changes, cx).when(files > 0, |d| {
            d.child(div().text_size(px(theme::TEXT_TINY)).text_color(theme::text_faint()).child(files.to_string()))
        }))
        .child(tab("side-files", t("Fichiers", "Files"), "folder", Tab::Files, cx))
        .child(tab("side-terminal", "Terminal", "terminal", Tab::Terminal, cx))
        .child(
            tab("side-browser", t("Navigateur", "Browser"), "globe", Tab::Browser, cx)
                .when(ws.side.browser_news, |d| d.child(ui::dot(theme::blue(), 6.))),
        )
        .child(div().flex_1())
        .child(ui::icon_button("side-close", "x", t("Fermer le panneau", "Close panel")).on_click(cx.listener(|this, _, window, cx| this.toggle_side(this.side.tab, window, cx))))
}

#[cfg(test)]
mod tests {
    use super::parse_pull;

    #[test]
    fn reads_the_pull_request_of_a_branch() {
        let pull = parse_pull(r#"[{"number":12,"title":"Notes","url":"https://github.com/a/b/pull/12","state":"OPEN","isDraft":true}]"#).unwrap();
        assert_eq!((pull.number, pull.state.as_str(), pull.draft), (12, "OPEN", true));
        assert_eq!(parse_pull("[]"), None);
        assert_eq!(parse_pull("not json"), None);
    }
}
