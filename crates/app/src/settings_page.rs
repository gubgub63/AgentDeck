//! Settings page: fixed title, scrolling list of foldable sections.

use gpui_kit::component::input::Input;
use gpui_kit::component::slider::Slider;
use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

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
}

impl Section {
    fn title(self) -> &'static str {
        match self {
            Section::Theme => "Thème",
            Section::Bubble => "Couleur des messages envoyés",
            Section::Models => "Modèles par défaut",
            Section::Master => "Master vocal",
            Section::Verify => "Vérification",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Section::Theme => "palette",
            Section::Bubble => "message-square",
            Section::Models => "cpu",
            Section::Master => "audio-lines",
            Section::Verify => "shield-check",
        }
    }

    /// Current value, readable without unfolding the section.
    fn summary(self) -> String {
        let s = settings::current();
        match self {
            Section::Theme => theme::color_theme_label(s.color_theme).into(),
            Section::Bubble => theme::user_bubble_label(s.user_bubble).into(),
            Section::Models => format!(
                "{}, {}",
                settings::claude_model(&s.default_claude_model).label,
                settings::codex_model(&s.default_codex_model).label
            ),
            Section::Master => settings::resolve_master_model(&s.master_model, &s.default_claude_model).label.into(),
            Section::Verify => if s.verify_disabled { "Désactivée" } else { "Activée" }.into(),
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
                .window_control_area(WindowControlArea::Drag)
                .when(!ws.sidebar_visible, |d| d.pl(px(78.))),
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
                        ui::icon_button("settings-back", "arrow-left", "Retour  Esc")
                            .on_click(cx.listener(|this, _, window, cx| this.close_settings(window, cx))),
                    )
                    .child(
                        div().text_size(px(18.)).font_weight(FontWeight::SEMIBOLD).text_color(theme::text()).child("Réglages"),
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
                        .child(section(ws, Section::Theme, theme_body, cx))
                        .child(section(ws, Section::Bubble, |_, cx| bubble_body(cx), cx))
                        .child(section(ws, Section::Models, |_, cx| models_body(cx), cx))
                        .child(section(ws, Section::Master, |_, cx| master_body(cx), cx))
                        .child(section(ws, Section::Verify, verify_body, cx))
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
                        div().flex_none().text_size(px(theme::TEXT_SMALL)).text_color(theme::text_muted()).child(section.summary()),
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

fn heading(title: impl Into<SharedString>, note: Option<SharedString>) -> Div {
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

fn setting_row(title: &'static str, note: Option<SharedString>, control: impl IntoElement) -> Div {
    div().h_flex().items_center().gap_4().child(heading(title, note)).child(div().flex_none().child(control))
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
                .when(active, |d| d.font_weight(FontWeight::MEDIUM))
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
                .child(heading("Opacité du fond", None))
                .child(
                    div()
                        .id("restore-chat-alpha")
                        .cursor_pointer()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_muted())
                        .hover(|d| d.text_color(theme::text()))
                        .on_click(cx.listener(|this, _, window, cx| this.restore_chat_alpha(window, cx)))
                        .child("Rétablir"),
                )
                .child(
                    div()
                        .w(px(38.))
                        .flex()
                        .justify_end()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text())
                        .child(format!("{pct} %")),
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
                    .child("Peux-tu relire le diff et ajouter un test ?"),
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
            models.iter().map(|m| ui::TextSegment { id: m.id, label: m.label, active: m.id == current }).collect(),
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
                .child("Utilisés pour chaque nouvelle session. Sans numéro, le CLI installé choisit la version."),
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
                .child("L'agent principal qui lance et suit les autres. Ouvre-le avec ⌘⇧M."),
        )
        .child(master_panel::settings_body(cx))
        .into_any_element()
}

fn verify_body(ws: &Workspace, cx: &mut Context<Workspace>) -> AnyElement {
    let enabled = !settings::verify_disabled();
    let detected = ws
        .focused_cwd()
        .and_then(|p| verify::detect_stack(&p).map(|d| d.command))
        .map(|cmd| format!("Commande détectée : {cmd}"))
        .unwrap_or_else(|| "Aucune commande détectée dans ce projet.".into());
    div()
        .v_flex()
        .gap_4()
        .child(
            div()
                .id("verify-disable-toggle")
                .cursor_pointer()
                .on_click(cx.listener(|this, _, _, cx| this.toggle_verify_disabled(cx)))
                .child(setting_row(
                    "Vérifier après chaque modification",
                    Some("Lance les tests en local quand un agent a changé des fichiers.".into()),
                    ui::switch(enabled),
                )),
        )
        .child(
            div()
                .v_flex()
                .gap_2()
                .child(heading("Commande pour ce projet", Some(detected.into())))
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .child(div().flex_1().min_w_0().child(Input::new(&ws.verify_cmd_input).appearance(true)))
                        .child(
                            ui::outline_button("save-verify-override", "Enregistrer")
                                .on_click(cx.listener(|this, _, _, cx| this.save_verify_override(cx))),
                        ),
                ),
        )
        .into_any_element()
}

fn notifications_row(cx: &mut Context<Workspace>) -> impl IntoElement {
    let on = settings::notifications_enabled();
    panel().child(
        div()
            .id("toggle-notifications")
            .px_4()
            .py_3()
            .h_flex()
            .items_center()
            .gap_3()
            .cursor_pointer()
            .hover(|d| d.bg(theme::bg_hover()))
            .on_click(cx.listener(move |this, _, _, cx| this.set_notifications(!on, cx)))
            .child(icon("bell").size_4().text_color(theme::text_muted()))
            .child(
                heading(
                    "Notifications bureau",
                    Some("Alerter quand une session en arrière-plan termine ou demande une validation.".into()),
                )
                .font_weight(FontWeight::NORMAL),
            )
            .child(ui::switch(on)),
    )
}
