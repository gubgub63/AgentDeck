//! What the agent wants from the user beyond a yes: questions with choices, answered above the
//! composer, and the agent's task list.

use agentdeck_core::{ASK_TOOL, BROWSER_SERVER, browser_tool, ApprovalDecision, PLAN_TOOL, Question, TaskItem, TaskState};
use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::t;
use crate::chat_pane::ChatPane;
use crate::session::{ApprovalState, Ask, Item};
use crate::theme;
use crate::ui::{self, icon};

/// Answers being given, one question on screen at a time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answering {
    request_id: String,
    ix: usize,
    answers: Vec<Vec<String>>,
}

impl Answering {
    fn new(request_id: String, questions: usize) -> Self {
        Self { request_id, ix: 0, answers: vec![vec![]; questions] }
    }

    /// Pick `label`, or take it back. A single choice replaces the previous one.
    fn pick(&mut self, multi: bool, label: &str) {
        let given = &mut self.answers[self.ix];
        if !multi {
            *given = vec![label.to_string()];
        } else if let Some(at) = given.iter().position(|a| a == label) {
            given.remove(at);
        } else {
            given.push(label.to_string());
        }
    }

    /// Go to the next question. True once the last one is answered.
    fn advance(&mut self) -> bool {
        if self.answers[self.ix].is_empty() {
            return false;
        }
        if self.ix + 1 == self.answers.len() {
            return self.answers.iter().all(|a| !a.is_empty());
        }
        self.ix += 1;
        false
    }
}

/// 1 to 9, as typed: on a French keyboard that takes Shift.
pub fn digit(key: &Keystroke) -> Option<usize> {
    let m = &key.modifiers;
    if m.platform || m.control || m.alt {
        return None;
    }
    let typed = key.key_char.as_deref().unwrap_or(&key.key);
    typed.parse().ok().filter(|n| (1..=9).contains(n))
}

/// A request of the app's browser. Codex only names the server.
fn is_browser(tool: &str) -> bool {
    tool == BROWSER_SERVER || browser_tool(tool).is_some()
}

/// Name of a waiting request in a status line.
pub fn request_name(tool: &str) -> &str {
    match tool {
        ASK_TOOL => QUESTION,
        PLAN_TOOL => "Plan",
        _ if is_browser(tool) => t("Navigateur", "Browser"),
        _ => tool,
    }
}

/// [`request_name`] of a question: it takes an answer, not a yes.
pub const QUESTION: &str = "Question";

/// What a request asks, after the name of who asks.
pub fn request_label(tool: &str) -> String {
    match tool {
        ASK_TOOL => t("te pose une question", "is asking you a question").into(),
        PLAN_TOOL => t("propose un plan", "suggests a plan").into(),
        _ if is_browser(tool) => t("veut agir dans le navigateur", "wants to use the browser").into(),
        _ => match kind_of(tool) {
            Kind::Command => t("veut lancer une commande", "wants to run a command").into(),
            Kind::Edit => t("veut modifier un fichier", "wants to edit a file").into(),
            Kind::Read => t("veut lire un fichier", "wants to read a file").into(),
            Kind::Web => t("veut aller sur le web", "wants to go on the web").into(),
            Kind::Other => match tool.strip_prefix("mcp__").and_then(|t| t.split_once("__")) {
                Some((server, name)) => tr!("veut utiliser {name} ({server})", "wants to use {name} ({server})"),
                None => tr!("veut utiliser {tool}", "wants to use {tool}"),
            },
        },
    }
}

enum Kind {
    Command,
    Edit,
    Read,
    Web,
    Other,
}

fn kind_of(tool: &str) -> Kind {
    match tool {
        "Bash" | "commandExecution" | "execute" => Kind::Command,
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" | "fileChange" => Kind::Edit,
        "Read" | "Glob" | "Grep" => Kind::Read,
        "WebFetch" | "WebSearch" => Kind::Web,
        _ => Kind::Other,
    }
}

/// Sign of a request, the one its tool has in the chat.
pub fn request_icon(tool: &str) -> &'static str {
    match tool {
        PLAN_TOOL => "list-checks",
        _ if is_browser(tool) => "globe",
        _ => match kind_of(tool) {
            Kind::Command => "terminal",
            Kind::Edit => "file-pen",
            Kind::Read => "file-text",
            Kind::Web => "globe",
            Kind::Other => "wrench",
        },
    }
}

/// One line of the agent's task list.
pub fn task_row(task: &TaskItem) -> Div {
    let (glyph, color, text) = match task.state {
        TaskState::Done => ("circle-check", theme::green(), theme::text_faint()),
        TaskState::Active => ("loader-circle", theme::text(), theme::text()),
        TaskState::Pending => ("circle-dashed", theme::text_faint(), theme::text_muted()),
    };
    div()
        .h_flex()
        .items_start()
        .gap_2()
        .text_color(text)
        .child(icon(glyph).size_3p5().flex_none().mt(px(3.)).text_color(color))
        .child(div().flex_1().min_w_0().child(task.text.clone()))
}

/// The questions once answered, as they stay in the chat.
pub fn answered(questions: &[Question], answers: &[Vec<String>]) -> Div {
    let rows = questions.iter().zip(answers).map(|(q, a)| {
        div()
            .v_flex()
            .gap_0p5()
            .child(div().text_color(theme::text_muted()).child(q.text.clone()))
            .child(div().child(if q.secret { "••••••".to_string() } else { a.join(", ") }))
    });
    div()
        .v_flex()
        .w_full()
        .gap_3()
        .pl_3()
        .border_l_2()
        .border_color(theme::border())
        .text_size(px(theme::TEXT_UI))
        .children(rows)
}

impl ChatPane {
    /// The questions waiting for an answer, when they are what the agent waits for.
    pub(crate) fn pending_questions(&self) -> Option<(&str, &[Question])> {
        let pending = self.transcript.items.iter().rev().find_map(|i| match i {
            Item::Approval { request_id, ask, state: ApprovalState::Pending, .. } => Some((request_id, ask)),
            _ => None,
        });
        match pending? {
            (id, Ask::Questions { questions, .. }) => Some((id, questions)),
            _ => None,
        }
    }

    /// The answers given so far, and the question on screen.
    fn answering(&self) -> Option<(Answering, Question)> {
        let (id, questions) = self.pending_questions()?;
        let state = match &self.answering {
            Some(a) if a.request_id == id => a.clone(),
            _ => Answering::new(id.to_string(), questions.len()),
        };
        let question = questions[state.ix].clone();
        Some((state, question))
    }

    /// Pick the option `n` of the question on screen. A single choice goes on by itself.
    pub(crate) fn pick_option(&mut self, n: usize, cx: &mut Context<Self>) {
        let Some((mut state, question)) = self.answering() else { return };
        let Some(option) = question.options.get(n) else { return };
        state.pick(question.multi, &option.label);
        self.answering = Some(state);
        if !question.multi {
            self.next_question(cx);
        }
        cx.notify();
    }

    /// Answer the question on screen with the user's own words, next to what they checked.
    pub(crate) fn write_answer(&mut self, text: String, cx: &mut Context<Self>) {
        let Some((mut state, question)) = self.answering() else { return };
        if !state.answers[state.ix].contains(&text) {
            state.pick(question.multi, &text);
        }
        self.answering = Some(state);
        self.next_question(cx);
    }

    /// Next question, or send everything after the last one. Nothing without an answer.
    pub(crate) fn next_question(&mut self, cx: &mut Context<Self>) {
        let Some((mut state, _)) = self.answering() else { return };
        let done = state.advance();
        self.answering = Some(state.clone());
        if done {
            let mut sent = Vec::new();
            for item in &mut self.transcript.items {
                if let Item::Approval { request_id, ask: Ask::Questions { questions, answers }, .. } = item
                    && *request_id == state.request_id
                {
                    sent = questions.iter().map(|q| q.id.clone()).zip(state.answers.clone()).collect();
                    *answers = state.answers.clone();
                }
            }
            self.approve(state.request_id, ApprovalDecision::Answer { answers: sent }, cx);
        }
        cx.notify();
    }

    /// Answer every question of a request at once. False when it is not waiting for that.
    pub(crate) fn answer_all(&mut self, id: &str, given: Vec<Vec<String>>, cx: &mut Context<Self>) -> bool {
        let pending = self.pending_questions().filter(|(request, _)| *request == id);
        let Some(count) = pending.map(|(_, questions)| questions.len()) else { return false };
        if given.len() != count || given.iter().any(Vec::is_empty) {
            return false;
        }
        self.answering = Some(Answering { request_id: id.to_string(), ix: count - 1, answers: given });
        self.next_question(cx);
        true
    }

    fn previous_question(&mut self, cx: &mut Context<Self>) {
        if let Some((mut state, _)) = self.answering() {
            state.ix = state.ix.saturating_sub(1);
            self.answering = Some(state);
            cx.notify();
        }
    }

    pub(crate) fn render_questions(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (state, question) = self.answering()?;
        let (ix, total) = (state.ix, state.answers.len());
        let given = state.answers[ix].clone();
        let id = self.index * 100;
        let refuse = state.request_id.clone();
        let options = question.options.iter().take(9).enumerate().map(|(n, option)| {
            let on = given.contains(&option.label);
            div()
                .id(("ask-option", id + n))
                .debug_selector(move || format!("ask-option-{n}"))
                .h_flex()
                .items_start()
                .gap_2p5()
                .px_2p5()
                .py_1p5()
                .rounded(px(theme::RADIUS_CONTROL))
                .cursor_pointer()
                .when(on, |d| d.bg(theme::bg_selected()))
                .hover(|d| d.bg(theme::bg_hover()))
                .on_click(cx.listener(move |this, _, _, cx| this.pick_option(n, cx)))
                .child(ui::kbd((n + 1).to_string()).flex_none().mt(px(1.)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .v_flex()
                        .child(div().text_color(theme::text()).child(option.label.clone()))
                        .when(!option.description.is_empty(), |d| {
                            d.child(
                                div()
                                    .text_size(px(theme::TEXT_SMALL))
                                    .text_color(theme::text_muted())
                                    .child(option.description.clone()),
                            )
                        }),
                )
                .when(on, |d| d.child(icon("check").size_3p5().flex_none().mt(px(3.)).text_color(theme::text())))
        });
        let button = |name: &'static str, label: &'static str| {
            div()
                .id((name, self.index))
                .debug_selector(move || name.into())
                .h_flex()
                .items_center()
                .gap_1()
                .h(px(28.))
                .px_2()
                .rounded(px(8.))
                .cursor_pointer()
                .child(label)
        };
        let ready = !given.is_empty();
        let hint = if question.options.is_empty() { t("Écris ta réponse dans la barre", "Type your answer below") } else { t("Ou écris ta réponse dans la barre", "Or type your answer below") };
        Some(self.above_composer(
            div()
                .v_flex()
                .gap_2()
                .p_3()
                .rounded(px(theme::RADIUS_COMPOSER))
                .bg(theme::bg_raised())
                .border_1()
                .border_color(theme::border_strong())
                .shadow_md()
                .text_size(px(theme::TEXT_UI))
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_muted())
                        .child(icon("message-square").size_3p5().flex_none())
                        .child(div().flex_1().min_w_0().truncate().child(if question.header.is_empty() {
                            "Question".to_string()
                        } else {
                            question.header.clone()
                        }))
                        .when(total > 1, |d| d.child(format!("{} / {total}", ix + 1))),
                )
                .child(div().font_weight(FontWeight::MEDIUM).child(question.text.clone()))
                .child(
                    div()
                        .id(("ask-options", self.index))
                        .v_flex()
                        .gap_0p5()
                        .max_h(px(300.))
                        .overflow_y_scroll()
                        .children(options),
                )
                .child(
                    div()
                        .h_flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .when(question.multi || ready, |d| {
                            d.child(
                                button("ask-next", if ix + 1 == total { t("Envoyer", "Send") } else { t("Suivant", "Next") })
                                    .bg(theme::primary())
                                    .text_color(theme::on_primary())
                                    .when(!ready, |d| d.opacity(0.45))
                                    .on_click(cx.listener(|this, _, _, cx| this.next_question(cx)))
                                    .child(ui::kbd("↵")),
                            )
                        })
                        .when(ix > 0, |d| {
                            d.child(
                                button("ask-back", t("Retour", "Back"))
                                    .text_color(theme::text_muted())
                                    .on_click(cx.listener(|this, _, _, cx| this.previous_question(cx))),
                            )
                        })
                        .child(
                            button("ask-close", t("Ignorer", "Skip"))
                                .text_color(theme::text_muted())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.approve(refuse.clone(), ApprovalDecision::Deny { message: None }, cx)
                                }))
                                .child(ui::kbd("Esc")),
                        )
                        .child(div().text_size(px(theme::TEXT_TINY)).text_color(theme::text_faint()).child(hint)),
                ),
        ))
    }

    /// The agent's task list: how far it is and what it is on, the rest on a click.
    pub(crate) fn render_tasks(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let tasks = &self.transcript.tasks;
        let done = tasks.iter().filter(|t| t.state == TaskState::Done).count();
        if tasks.is_empty() || (done == tasks.len() && !self.is_busy()) {
            return None;
        }
        let current = tasks
            .iter()
            .find(|t| t.state == TaskState::Active)
            .or_else(|| tasks.iter().find(|t| t.state == TaskState::Pending));
        let open = self.tasks_open;
        let rows = tasks.iter().map(task_row);
        Some(self.above_composer(
            div()
                .v_flex()
                .rounded(px(theme::RADIUS_CARD))
                .border_1()
                .border_color(theme::border())
                .bg(theme::bg_surface())
                .text_size(px(theme::TEXT_UI))
                .child(
                    div()
                        .id(("tasks", self.index))
                        .debug_selector(|| "tasks".into())
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .h(px(32.))
                        .px_3()
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.tasks_open = !this.tasks_open;
                            cx.notify();
                        }))
                        .child(icon("list-checks").size_3p5().flex_none().text_color(theme::text_muted()))
                        .child(div().flex_none().text_color(theme::text_muted()).child(format!("{done}/{}", tasks.len())))
                        .child(div().flex_1().min_w_0().truncate().child(match current {
                            Some(t) if !open => t.text.clone(),
                            Some(_) => t("Tâches", "Tasks").into(),
                            None => t("Tout est fait", "All done").into(),
                        }))
                        .child(
                            icon(if open { "chevron-down" } else { "chevron-up" })
                                .size_3()
                                .flex_none()
                                .text_color(theme::text_faint()),
                        ),
                )
                .when(open, |d| {
                    d.child(
                        div()
                            .id(("tasks-list", self.index))
                            .debug_selector(|| "tasks-list".into())
                            .v_flex()
                            .gap_1()
                            .px_3()
                            .pb_2p5()
                            .max_h(px(220.))
                            .overflow_y_scroll()
                            .children(rows),
                    )
                }),
        ))
    }

    /// A card as wide as the chat, right above the composer.
    pub(crate) fn above_composer(&self, card: Div) -> AnyElement {
        div()
            .w_full()
            .flex_none()
            .h_flex()
            .justify_center()
            .px_4()
            .pb_1p5()
            .child(card.w_full().max_w(px(theme::CONTENT_MAX_W)))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[core::prelude::v1::test]
    fn answers_are_picked_one_question_at_a_time() {
        let mut a = Answering::new("r".into(), 2);
        assert!(!a.advance());
        assert_eq!(a.ix, 0, "a question needs an answer");
        a.pick(false, "x");
        a.pick(false, "y");
        assert_eq!(a.answers[0], ["y"]);
        assert!(!a.advance());
        for label in ["1", "2", "1"] {
            a.pick(true, label);
        }
        assert_eq!(a.answers[1], ["2"]);
        assert!(a.advance());
    }

    #[core::prelude::v1::test]
    fn digits_are_read_as_typed() {
        let key = |key: &str, typed: Option<&str>, platform| Keystroke {
            key: key.into(),
            key_char: typed.map(Into::into),
            modifiers: Modifiers { platform, ..Default::default() },
        };
        assert_eq!(digit(&key("&", Some("1"), false)), Some(1));
        assert_eq!(digit(&key("1", Some("&"), false)), None);
        assert_eq!(digit(&key("3", None, false)), Some(3));
        assert_eq!(digit(&key("1", None, true)), None);
        assert_eq!(digit(&key("0", None, false)), None);
    }
}
