//! Settings page: fixed title, scrolling list of foldable sections.

use crate::i18n::t;
use gpui_kit::component::input::Input;
use gpui_kit::component::slider::Slider;
use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::Language;
use crate::settings::{self, ColorTheme};
use crate::ui::{self, icon};
use crate::verify;
use crate::workspace::Workspace;
use crate::{master_panel, messages, theme};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Section {
    Theme,
    Bubble,
    Models,
    Master,
    Verify,
    Phone,
}

impl Section {
    fn title(self) -> &'static str {
        match self {
            Section::Theme => t("Thème", "Theme"),
            Section::Bubble => t("Couleur des messages envoyés", "Sent message color"),
            Section::Models => t("Modèles par défaut", "Default models"),
            Section::Master => t("Master vocal", "Voice Master"),
            Section::Verify => t("Vérification", "Verification"),
            Section::Phone => t("Téléphone", "Phone"),
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Section::Theme => "palette",
            Section::Bubble => "message-square",
            Section::Models => "cpu",
            Section::Master => "audio-lines",
            Section::Verify => "shield-check",
            Section::Phone => "smartphone",
        }
    }

    /// Current value, readable without unfolding the section.
    fn summary(self, ws: &Workspace) -> String {
        let s = settings::current();
        match self {
            Section::Theme => theme::color_theme_label(s.color_theme).into(),
            Section::Bubble => theme::user_bubble_label(s.user_bubble).into(),
            Section::Models => format!(
                "{}, {}",
                settings::claude_model(&s.default_claude_model).label,
                settings::codex_model(&s.default_codex_model).name()
            ),
            Section::Master => settings::resolve_master_model(&s.master_model, &s.default_claude_model).label.into(),
            Section::Verify => if s.verify_disabled { t("Désactivée", "Off") } else { t("Activée", "On") }.into(),
            Section::Phone => crate::remote::page::summary(ws),
        }
    }
}

pub fn render(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    div()
        .id("settings-page")
        .flex_1()
        .min_w_0()
        .v_flex()
        .h_full()
        .bg(theme::bg_chat())
        .child(
            div()
                .h(px(theme::TOPBAR_H))
                .flex_none()
                .when(!cfg!(windows), |d| d.window_control_area(WindowControlArea::Drag))
                .when(!ws.sidebar_visible, |d| d.pl(px(theme::TRAFFIC_LIGHTS_W))),
        )
        .child(
            div().flex_none().w_full().px_6().pb_3().flex().justify_center().child(
                div()
                    .w_full()
                    .max_w(px(theme::CONTENT_MAX_W))
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        ui::icon_button("settings-back", "arrow-left", t("Retour  Esc", "Back  Esc"))
                            .on_click(cx.listener(|this, _, window, cx| this.close_settings(window, cx))),
                    )
                    .child(
                        div().text_size(px(18.)).font_weight(FontWeight::MEDIUM).text_color(theme::text()).child(t("Réglages", "Settings")),
                    ),
            ),
        )
        .child(
            div().id("settings-scroll").flex_1().min_h_0().w_full().overflow_y_scroll().child(
                div().w_full().px_6().pt_1().pb_8().flex().justify_center().child(
                    div()
                        .w_full()
                        .max_w(px(theme::CONTENT_MAX_W))
                        .v_flex()
                        .gap_2()
                        .child(language_row(cx))
                        .child(section(ws, Section::Theme, theme_body, cx))
                        .child(section(ws, Section::Bubble, |_, cx| bubble_body(cx), cx))
                        .child(section(ws, Section::Models, |_, cx| models_body(cx), cx))
                        .child(section(ws, Section::Master, |_, cx| master_body(cx), cx))
                        .child(section(ws, Section::Verify, verify_body, cx))
                        .child(section(ws, Section::Phone, crate::remote::page::body, cx))
                        .child(browser_row(cx))
                        .child(notifications_row(cx)),
                ),
            ),
        )
}

fn panel() -> Div {
    div()
        .flex_none()
        .w_full()
        .v_flex()
        .rounded(px(theme::RADIUS_CARD))
        .border_1()
        .border_color(theme::border())
        .bg(theme::bg_card())
        .overflow_hidden()
}

fn section(
    ws: &Workspace,
    section: Section,
    body: impl FnOnce(&Workspace, &mut Context<Workspace>) -> AnyElement,
    cx: &mut Context<Workspace>,
) -> impl IntoElement {
    let open = ws.settings_sections.contains(&section);
    let content = open.then(|| body(ws, cx));
    panel()
        .child(
            div()
                .id(("settings-section", section as usize))
                .h(px(48.))
                .px_4()
                .h_flex()
                .items_center()
                .gap_3()
                .cursor_pointer()
                .hover(|d| d.bg(theme::bg_hover()))
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_settings_section(section, cx)))
                .child(icon(section.icon()).size_4().text_color(theme::text_muted()))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(theme::TEXT_UI))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::text())
                        .child(section.title()),
                )
                .when(!open, |d| {
                    d.child(
                        div().flex_none().text_size(px(theme::TEXT_SMALL)).text_color(theme::text_muted()).child(section.summary(ws)),
                    )
                })
                .child(
                    icon(if open { "chevron-down" } else { "chevron-right" }).size_4().text_color(theme::text_faint()),
                ),
        )
        .children(content.map(|content| {
            div()
                .id(("settings-section-body", section as usize))
                .w_full()
                .px_4()
                .py_4()
                .border_t_1()
                .border_color(theme::border())
                .child(content)
        }))
}

pub(crate) fn heading(title: impl Into<SharedString>, note: Option<SharedString>) -> Div {
    div()
        .v_flex()
        .gap_0p5()
        .flex_1()
        .min_w_0()
        .child(div().text_size(px(theme::TEXT_UI)).text_color(theme::text()).child(title.into()))
        .when_some(note, |d, note| {
            d.child(div().text_size(px(theme::TEXT_SMALL)).text_color(theme::text_muted()).child(note))
        })
}

pub(crate) fn setting_row(title: &'static str, note: Option<SharedString>, control: impl IntoElement) -> Div {
    div().h_flex().items_center().gap_4().child(heading(title, note)).child(div().flex_none().child(control))
}

// ---- language ---------------------------------------------------------------------------------

/// Each language is written in its own words, whatever the current one.
const LANGUAGES: [(Language, &str, &str); 2] = [(Language::Fr, "fr", "Français"), (Language::En, "en", "English")];

fn language_row(cx: &mut Context<Workspace>) -> impl IntoElement {
    let current = settings::language();
    let this = cx.entity().downgrade();
    let control = ui::segmented_text(
        LANGUAGES.iter().map(|(language, id, label)| ui::TextSegment { id, label, active: *language == current }).collect(),
        move |ix, window, cx| {
            this.update(cx, |ws, cx| ws.set_language(LANGUAGES[ix].0, window, cx)).ok();
        },
    );
    panel().child(
        div()
            .px_4()
            .py_3()
            .h_flex()
            .items_center()
            .gap_3()
            .child(icon("globe").size_4().text_color(theme::text_muted()))
            .child(setting_row(t("Langue", "Language"), None, control).flex_1()),
    )
}

// ---- theme ----------------------------------------------------------------------------------

fn theme_body(ws: &Workspace, cx: &mut Context<Workspace>) -> AnyElement {
    let selected = settings::color_theme();
    let mut cards = div().flex().gap_3();
    for t in settings::COLOR_THEME_ORDER {
        cards = cards.child(theme_card(t, t == selected, cx));
    }
    div()
        .v_flex()
        .gap_5()
        .child(cards)
        .when(selected == ColorTheme::Blur, |d| d.child(transparency(ws, cx)))
        .into_any_element()
}

/// Miniature of the window painted with the theme's own panel colors.
fn theme_card(color_theme: ColorTheme, active: bool, cx: &mut Context<Workspace>) -> impl IntoElement {
    let p = theme::palette_for(color_theme, theme::is_dark());
    let line = |w: f32, color: Hsla| div().h(px(4.)).w(relative(w)).rounded_full().bg(color);
    let preview = div()
        .h(px(84.))
        .w_full()
        .rounded(px(theme::RADIUS_CONTROL))
        .border_1()
        .border_color(p.border_strong)
        .overflow_hidden()
        .flex()
        .child(
            div()
                .w(relative(0.32))
                .h_full()
                .bg(p.bg_sidebar)
                .p(px(7.))
                .v_flex()
                .gap(px(6.))
                .child(line(0.9, p.text_secondary))
                .child(line(0.6, p.text_muted))
                .child(line(0.75, p.text_muted)),
        )
        .child(
            div()
                .flex_1()
                .h_full()
                .bg(p.bg_chat)
                .p(px(7.))
                .v_flex()
                .gap(px(6.))
                .child(line(0.8, p.text_primary))
                .child(line(0.55, p.text_secondary))
                .child(div().flex_1())
                .child(
                    div()
                        .h(px(18.))
                        .px(px(4.))
                        .rounded(px(5.))
                        .bg(p.bg_surface)
                        .border_1()
                        .border_color(p.border_subtle)
                        .h_flex()
                        .items_center()
                        .justify_end()
                        .child(div().size(px(9.)).rounded_full().bg(p.primary)),
                ),
        );
    div()
        .id(("color-theme", color_theme as usize))
        .flex_1()
        .min_w_0()
        .v_flex()
        .gap_2()
        .p(px(6.))
        .rounded(px(theme::RADIUS_CARD))
        .border_2()
        .border_color(if active { theme::primary() } else { transparent_black() })
        .cursor_pointer()
        .when(!active, |d| d.hover(|d| d.bg(theme::bg_hover())))
        .on_click(cx.listener(move |this, _, _, cx| this.set_color_theme(color_theme, cx)))
        .child(preview)
        .child(
            div()
                .px_1()
                .h_flex()
                .items_center()
                .justify_between()
                .text_size(px(theme::TEXT_SMALL))
                .text_color(if active { theme::text() } else { theme::text_muted() })
                .child(theme::color_theme_label(color_theme))
                .when(active, |d| d.child(icon("check").size_3p5())),
        )
}

fn transparency(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let pct = (ws.alpha_slider.read(cx).value().end() * 100.0).round() as i32;
    div()
        .v_flex()
        .gap_2()
        .child(
            div()
                .h_flex()
                .items_center()
                .gap_3()
                .child(heading(t("Opacité du fond", "Background opacity"), None))
                .child(
                    div()
                        .id("restore-chat-alpha")
                        .cursor_pointer()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_muted())
                        .hover(|d| d.text_color(theme::text()))
                        .on_click(cx.listener(|this, _, window, cx| this.restore_chat_alpha(window, cx)))
                        .child(t("Rétablir", "Reset")),
                )
                .child(
                    div()
                        .w(px(38.))
                        .flex()
                        .justify_end()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text())
                        .child(tr!("{pct} %", "{pct}%")),
                ),
        )
        .child(Slider::new(&ws.alpha_slider).horizontal())
}

// ---- sent messages ----------------------------------------------------------------------------

fn bubble_body(cx: &mut Context<Workspace>) -> AnyElement {
    let selected = settings::user_bubble();
    let dark = theme::is_dark();
    let swatches = settings::USER_BUBBLE_ORDER.into_iter().map(|c| {
        let active = c == selected;
        let swatch = match theme::user_bubble_style(c, dark) {
            Some(s) => div().size(px(28.)).rounded_full().bg(s.swatch).border_1().border_color(theme::border_strong()).into_any_element(),
            None => icon("ban").size(px(28.)).text_color(theme::text_faint()).into_any_element(),
        };
        div()
            .id(("user-bubble", c as usize))
            .w(px(76.))
            .v_flex()
            .items_center()
            .gap_1()
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| this.set_user_bubble(c, cx)))
            .child(
                div()
                    .size(px(38.))
                    .rounded_full()
                    .border_2()
                    .border_color(if active { theme::text() } else { transparent_black() })
                    .h_flex()
                    .items_center()
                    .justify_center()
                    .child(swatch),
            )
            .child(
                div()
                    .text_size(px(theme::TEXT_SMALL))
                    .text_color(if active { theme::text() } else { theme::text_muted() })
                    .child(theme::user_bubble_label(c)),
            )
    });
    div()
        .v_flex()
        .gap_4()
        .child(div().flex().flex_wrap().gap_2().children(swatches))
        .child(
            div().w_full().flex().justify_end().child(
                messages::user_bubble(div(), selected, dark)
                    .max_w(relative(0.80))
                    .min_w_0()
                    .text_size(px(theme::TEXT_CHAT))
                    .line_height(relative(theme::LINE_CHAT))
                    .child(t("Peux-tu relire le diff et ajouter un test ?", "Can you review the diff and add a test?")),
            ),
        )
        .into_any_element()
}

// ---- models, master, verification, notifications ------------------------------------------------

fn models_body(cx: &mut Context<Workspace>) -> AnyElement {
    let s = settings::current();
    let claude = settings::claude_model(&s.default_claude_model);
    let codex = settings::codex_model(&s.default_codex_model);
    let picker = |models: &'static [settings::SessionModel],
                  current: &'static str,
                  set: fn(&mut Workspace, &'static str, &mut Context<Workspace>),
                  cx: &mut Context<Workspace>| {
        let this = cx.entity().downgrade();
        ui::segmented_text(
            models.iter().map(|m| ui::TextSegment { id: m.id, label: m.name(), active: m.id == current }).collect(),
            move |ix, _, cx| {
                this.update(cx, |ws, cx| set(ws, models[ix].id, cx)).ok();
            },
        )
    };
    div()
        .v_flex()
        .gap_4()
        .child(
            div()
                .text_size(px(theme::TEXT_SMALL))
                .text_color(theme::text_muted())
                .child(t("Utilisés pour chaque nouvelle session. Sans numéro, le CLI installé choisit la version.", "Used for every new session. Without a number, the installed CLI picks the version.")),
        )
        .child(setting_row("Claude", None, picker(&settings::CLAUDE_MODELS, claude.id, Workspace::set_default_claude_model, cx)))
        .child(setting_row("Codex", None, picker(&settings::CODEX_MODELS, codex.id, Workspace::set_default_codex_model, cx)))
        .into_any_element()
}

fn master_body(cx: &mut Context<Workspace>) -> AnyElement {
    div()
        .v_flex()
        .gap_4()
        .child(
            div()
                .text_size(px(theme::TEXT_SMALL))
                .text_color(theme::text_muted())
                .child(t("L'agent principal qui lance et suit les autres. Ouvre-le avec ⌘⇧M.", "The lead agent that launches and tracks the others. Open it with ⌘⇧M.")),
        )
        .child(master_panel::settings_body(cx))
        .into_any_element()
}

fn verify_body(ws: &Workspace, cx: &mut Context<Workspace>) -> AnyElement {
    let enabled = !settings::verify_disabled();
    let detected = ws
        .focused_cwd()
        .and_then(|p| verify::detect_stack(&p).map(|d| d.command))
        .map(|cmd| tr!("Commande détectée : {cmd}", "Detected command: {cmd}"))
        .unwrap_or_else(|| t("Aucune commande détectée dans ce projet.", "No command detected in this project.").into());
    div()
        .v_flex()
        .gap_4()
        .child(
            div()
                .id("verify-disable-toggle")
                .cursor_pointer()
                .on_click(cx.listener(|this, _, _, cx| this.toggle_verify_disabled(cx)))
                .child(setting_row(
                    t("Vérifier après chaque modification", "Verify after every change"),
                    Some(t("Lance les tests en local quand un agent a changé des fichiers.", "Runs tests locally when an agent has changed files.").into()),
                    ui::switch(enabled),
                )),
        )
        .child(
            div()
                .v_flex()
                .gap_2()
                .child(heading(t("Commande pour ce projet", "Command for this project"), Some(detected.into())))
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .child(div().flex_1().min_w_0().child(Input::new(&ws.verify_cmd_input).appearance(true)))
                        .child(
                            ui::outline_button("save-verify-override", t("Enregistrer", "Save"))
                                .on_click(cx.listener(|this, _, _, cx| this.save_verify_override(cx))),
                        ),
                ),
        )
        .into_any_element()
}

fn switch_row(
    id: &'static str,
    glyph: &str,
    title: &'static str,
    note: &'static str,
    on: bool,
    set: impl Fn(&mut Workspace, bool, &mut Context<Workspace>) + 'static,
    cx: &mut Context<Workspace>,
) -> impl IntoElement {
    panel().child(
        div()
            .id(id)
            .px_4()
            .py_3()
            .h_flex()
            .items_center()
            .gap_3()
            .cursor_pointer()
            .hover(|d| d.bg(theme::bg_hover()))
            .on_click(cx.listener(move |this, _, _, cx| set(this, !on, cx)))
            .child(icon(glyph).size_4().text_color(theme::text_muted()))
            .child(heading(title, Some(note.into())).font_weight(FontWeight::NORMAL))
            .child(ui::switch(on)),
    )
}

fn notifications_row(cx: &mut Context<Workspace>) -> impl IntoElement {
    let note = t("Alerter quand une session en arrière-plan termine ou demande une validation.", "Alert you when a background session finishes or needs approval.");
    let on = settings::notifications_enabled();
    switch_row("toggle-notifications", "bell", t("Notifications bureau", "Desktop notifications"), note, on, |ws, on, cx| ws.set_notifications(on, cx), cx)
}

fn browser_row(cx: &mut Context<Workspace>) -> impl IntoElement {
    let note = t("Les agents peuvent ouvrir ton site dans le panneau, y cliquer et lire la console. Compte à partir de la prochaine conversation.", "Agents can open your site in the panel, click in it and read its console. Applies from the next chat.");
    let on = settings::browser_tools_enabled();
    let set = |_: &mut Workspace, on, cx: &mut Context<Workspace>| {
        settings::persist(settings::Settings { browser_tools: on, ..settings::current() });
        cx.notify();
    };
    switch_row("toggle-browser-tools", "globe", t("Navigateur pour les agents", "Browser for agents"), note, on, set, cx)
}
