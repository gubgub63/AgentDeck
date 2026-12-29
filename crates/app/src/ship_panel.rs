//! « Publier » panel: message, files to include, then commit, push or pull request.

use std::collections::HashSet;
use std::path::PathBuf;

use gpui_kit::component::input::{Textarea, TextareaState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::t;
use crate::ship::{self, Failure, Goal, Repo, Shipped};
use crate::theme;
use crate::ui::{self, icon};
use crate::workspace::Workspace;

pub struct ShipPanel {
    pub open: bool,
    pub message: Entity<TextareaState>,
    /// Folder the panel was opened for: it does not follow the focus.
    cwd: PathBuf,
    project: String,
    /// `None` while git is read. `Some(None)` outside of a repository.
    repo: Option<Option<Repo>>,
    /// Files left out of the commit.
    skipped: HashSet<String>,
    running: Option<Goal>,
    outcome: Option<Result<Shipped, Failure>>,
    generation: u64,
}

impl ShipPanel {
    pub fn new(message: Entity<TextareaState>) -> Self {
        Self {
            open: false,
            message,
            cwd: PathBuf::new(),
            project: String::new(),
            repo: None,
            skipped: HashSet::new(),
            running: None,
            outcome: None,
            generation: 0,
        }
    }

    fn repo(&self) -> Option<&Repo> {
        self.repo.as_ref()?.as_ref()
    }

    fn picked(&self) -> Vec<String> {
        let files = self.repo().map(|r| r.files.as_slice()).unwrap_or_default();
        files.iter().filter(|f| !self.skipped.contains(*f)).cloned().collect()
    }
}

impl Workspace {
    pub fn toggle_ship(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ship.open {
            self.close_ship(cx);
            return;
        }
        self.verify_drawer = false;
        self.ship.open = true;
        // Work in progress keeps its panel as it was.
        if self.ship.running.is_none() {
            let Some(cwd) = self.focused_session_cwd(cx) else {
                self.ship.repo = Some(None);
                cx.notify();
                return;
            };
            let pane = self.panes[self.focused].read(cx);
            self.ship.project = match (&pane.project, self.selected.and_then(|i| self.projects.get(i))) {
                (Some(p), _) if pane.session_cwd().is_some() => p.name.clone(),
                (_, Some(e)) => e.project.name.clone(),
                _ => String::new(),
            };
            let title = pane.title();
            let title = if agentdeck_store::is_placeholder_title(&title) { String::new() } else { crate::session::one_line(&title, 72) };
            self.ship.cwd = cwd;
            self.ship.repo = None;
            self.ship.outcome = None;
            self.ship.skipped.clear();
            self.ship.message.update(cx, |s, cx| {
                s.set_value(title, window, cx);
                s.focus(window, cx);
            });
            self.inspect_ship(true, cx);
        }
        cx.notify();
    }

    pub fn close_ship(&mut self, cx: &mut Context<Self>) {
        self.ship.open = false;
        cx.notify();
    }

    /// Read the repository again. `first`: leave out what looks like a secret.
    fn inspect_ship(&mut self, first: bool, cx: &mut Context<Self>) {
        self.ship.generation = self.ship.generation.wrapping_add(1);
        let generation = self.ship.generation;
        let cwd = self.ship.cwd.clone();
        let load = cx.background_spawn(async move { ship::inspect(&cwd) });
        cx.spawn(async move |this, cx| {
            let repo = load.await;
            this.update(cx, |ws, cx| {
                if ws.ship.generation != generation {
                    return;
                }
                if first && let Some(repo) = &repo {
                    ws.ship.skipped = repo.files.iter().filter(|f| ship::looks_secret(f)).cloned().collect();
                }
                ws.ship.repo = Some(repo);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn toggle_ship_file(&mut self, file: &str, cx: &mut Context<Self>) {
        if self.ship.running.is_none() {
            if !self.ship.skipped.remove(file) {
                self.ship.skipped.insert(file.to_string());
            }
            cx.notify();
        }
    }

    fn run_ship(&mut self, goal: Goal, window: &mut Window, cx: &mut Context<Self>) {
        if self.ship.running.is_some() {
            return;
        }
        let (cwd, files) = (self.ship.cwd.clone(), self.ship.picked());
        let message = self.ship.message.read(cx).value().to_string();
        self.ship.running = Some(goal);
        self.ship.outcome = None;
        cx.notify();
        let work = cx.background_spawn(async move { ship::ship(&cwd, goal, &files, &message) });
        cx.spawn_in(window, async move |this, cx| {
            let outcome = work.await;
            this.update_in(cx, |ws, window, cx| {
                ws.ship.running = None;
                // The message is used up: it must not land on the next commit.
                let done = match &outcome {
                    Ok(done) => done,
                    Err(failure) => &failure.done,
                };
                if done.commit.is_some() {
                    ws.ship.message.update(cx, |s, cx| s.set_value("", window, cx));
                }
                ws.ship.outcome = Some(outcome);
                ws.inspect_ship(false, cx);
                ws.forget_pull();
                ws.reload_changes(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

fn note(text: impl Into<SharedString>, color: Hsla) -> Div {
    div().text_size(px(theme::TEXT_SMALL)).text_color(color).child(text.into())
}

pub fn render(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let panel = &ws.ship;
    let subtitle = match &panel.repo {
        None => t("Lecture du dépôt…", "Reading repository…").to_string(),
        Some(None) => t("Ce projet n'est pas un dépôt git.", "This project is not a git repository.").to_string(),
        Some(Some(repo)) => {
            let branch = repo.branch.as_deref().unwrap_or(t("aucune branche", "no branch"));
            match (repo.files.len(), repo.unpushed) {
                (0, 0) => tr!("{branch} · rien à publier", "{branch} · nothing to publish"),
                (0, n) if repo.remote.is_some() => tr!("{branch} · {n} commit{} à pousser", "{branch} · {n} commit{} to push", if n > 1 { "s" } else { "" }),
                (0, _) => tr!("{branch} · rien à commiter", "{branch} · nothing to commit"),
                _ => branch.to_string(),
            }
        }
    };
    ui::floating(
        div()
            .id("ship-panel")
            .absolute()
            .occlude()
            .top(px(theme::TOPBAR_H + 4.0))
            .right(px(12.))
            .w(px(440.))
            .v_flex()
            .overflow_hidden(),
    )
    .child(
        div()
            .flex_none()
            .h_flex()
            .items_center()
            .gap_3()
            .pl_4()
            .pr_2()
            .py_3()
            .child(icon("upload").size_4().text_color(theme::text_muted()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .v_flex()
                    .child(
                        div()
                            .truncate()
                            .text_size(px(theme::TEXT_UI))
                            .font_weight(FontWeight::MEDIUM)
                            .child(tr!("Publier {}", "Publish {}", panel.project)),
                    )
                    .child(note(subtitle, theme::text_muted()).truncate()),
            )
            .child(ui::icon_button("ship-close", "x", t("Fermer  Esc", "Close  Esc")).on_click(cx.listener(|this, _, _, cx| this.close_ship(cx)))),
    )
    .children(panel.repo().map(|repo| body(ws, repo, cx)))
}

fn body(ws: &Workspace, repo: &Repo, cx: &mut Context<Workspace>) -> Div {
    let panel = &ws.ship;
    let picked = panel.picked().len();
    let running = panel.running.is_some();
    let has_message = !panel.message.read(cx).value().trim().is_empty();
    let ready = |goal| !running && repo.blocked(goal, picked).is_none() && (picked == 0 || has_message);
    // The reason the furthest step is out of reach, else what the branch rule will do.
    let hint = if matches!(panel.outcome, Some(Ok(_))) && picked == 0 || repo.files.is_empty() && repo.unpushed == 0 && repo.ahead_of_default == 0 {
        None
    } else if let Some(reason) = repo.blocked(Goal::PullRequest, picked) {
        Some(reason.to_string())
    } else if picked > 0 && !has_message {
        Some(t("Écris un message de commit.", "Write a commit message.").into())
    } else if repo.on_default() {
        let main = repo.branch.as_deref().unwrap_or_default();
        Some(tr!("Push envoie directement sur {main}. La PR part d'une nouvelle branche.", "Push goes straight to {main}. The PR starts from a new branch."))
    } else {
        None
    };
    let with_commit = picked > 0;
    let button = |goal: Goal, b: Stateful<Div>, id: &'static str, cx: &mut Context<Workspace>| {
        let on = ready(goal);
        b.debug_selector(move || id.into())
            .when(!on, |b| b.opacity(0.45).cursor_default())
            .when(on, |b| b.on_click(cx.listener(move |this, _, window, cx| this.run_ship(goal, window, cx))))
    };
    let commit = button(Goal::Commit, ui::ghost_button("ship-commit", "Commit"), "ship-commit", cx);
    let push_label = if with_commit { t("Commit et push", "Commit and push") } else { "Push" };
    let push = button(Goal::Push, ui::outline_button("ship-push", push_label), "ship-push", cx);
    let pr_label = if with_commit { t("Commit, push et PR", "Commit, push and PR") } else { t("Push et PR", "Push and PR") };
    let pr = button(Goal::PullRequest, ui::primary_button("ship-pr", pr_label, true), "ship-pr", cx);

    div()
        .v_flex()
        .gap_3()
        .when(!repo.files.is_empty(), |d| {
            d.child(
                div()
                    .mx_4()
                    .px_2()
                    .py_1()
                    .rounded(px(theme::RADIUS_CONTROL))
                    .bg(theme::bg_surface())
                    .border_1()
                    .border_color(theme::border())
                    .child(Textarea::new(&panel.message).appearance(false).bordered(false)),
            )
            .child(files(panel, repo, cx))
        })
        .children(outcome(panel, cx))
        .children(hint.map(|h| note(h, theme::text_faint()).px_4()))
        .child(
            ui::dialog_footer()
                .px_3()
                .items_center()
                .justify_end()
                .when(running, |d| d.child(Spinner::new().small().color(theme::text_muted())))
                .when(!repo.files.is_empty(), |d| d.child(commit))
                .child(push)
                .child(pr),
        )
}

fn files(panel: &ShipPanel, repo: &Repo, cx: &mut Context<Workspace>) -> impl IntoElement {
    let mut list = div().id("ship-files").v_flex().px_2().max_h(px(190.)).overflow_y_scroll();
    for (ix, file) in repo.files.iter().enumerate() {
        let on = !panel.skipped.contains(file);
        let path = file.clone();
        list = list.child(
            div()
                .id(("ship-file", ix))
                .debug_selector(move || format!("ship-file-{ix}"))
                .flex_none()
                .h_flex()
                .items_center()
                .gap_2()
                .h(px(26.))
                .px_2()
                .rounded(px(theme::RADIUS_CONTROL))
                .cursor_pointer()
                .hover(|d| d.bg(theme::bg_hover()))
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_ship_file(&path, cx)))
                .child(
                    icon(if on { "square-check" } else { "square" })
                        .size_3p5()
                        .text_color(if on { theme::text() } else { theme::text_faint() }),
                )
                .child(note(file.clone(), if on { theme::text() } else { theme::text_faint() }).flex_1().min_w_0().truncate())
                .when(ship::looks_secret(file), |d| d.child(note(t("secret ?", "secret?"), theme::amber()).flex_none())),
        );
    }
    list
}

fn outcome(panel: &ShipPanel, cx: &mut Context<Workspace>) -> Option<Div> {
    let (done, error) = match panel.outcome.as_ref()? {
        Ok(done) => (done, None),
        Err(failure) => (&failure.done, Some(failure.message.clone())),
    };
    let summary = done.summary();
    let url = done.pr_url.clone();
    Some(
        div()
            .px_4()
            .v_flex()
            .gap_2()
            .when(!summary.is_empty(), |d| {
                d.child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .child(icon("circle-check").size_4().flex_none().text_color(theme::green()))
                        .child(note(summary, theme::text()).flex_1().min_w_0())
                        .children(url.map(|url| {
                            ui::outline_button("ship-open-pr", t("Voir la PR", "View PR"))
                                .debug_selector(|| "ship-open-pr".into())
                                .on_click(cx.listener(move |_, _, _, cx| cx.open_url(&url)))
                        })),
                )
            })
            .children(error.map(|text| {
                div()
                    .id("ship-error")
                    .max_h(px(140.))
                    .overflow_y_scroll()
                    .p_2()
                    .rounded(px(theme::RADIUS_CONTROL))
                    .bg(theme::bg_surface())
                    .child(note(text, theme::red()))
            })),
    )
}
