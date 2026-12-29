//! Floating result panel of the local verification run.

use crate::i18n::t;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme;
use crate::ui::{self, icon};
use crate::verify::{self, VerifyStatus};
use crate::workspace::Workspace;

fn status_icon(status: VerifyStatus) -> AnyElement {
    let (name, color) = match status {
        VerifyStatus::Running => return Spinner::new().small().color(theme::amber()).into_any_element(),
        VerifyStatus::Passed => ("circle-check", theme::green()),
        VerifyStatus::Failed => ("circle-x", theme::red()),
        VerifyStatus::Idle | VerifyStatus::Unavailable => ("circle-dashed", theme::text_muted()),
        VerifyStatus::Disabled => ("circle-slash", theme::text_muted()),
    };
    icon(name).size_4().text_color(color).into_any_element()
}

fn title(status: VerifyStatus) -> &'static str {
    match status {
        VerifyStatus::Idle => t("Prêt à vérifier", "Ready to verify"),
        VerifyStatus::Running => t("Vérification…", "Verifying…"),
        VerifyStatus::Passed => t("Vérification réussie", "Verification passed"),
        VerifyStatus::Failed => t("Vérification échouée", "Verification failed"),
        VerifyStatus::Disabled => t("Vérification désactivée", "Verification off"),
        VerifyStatus::Unavailable => t("Rien à lancer", "Nothing to run"),
    }
}

fn message(status: VerifyStatus) -> &'static str {
    match status {
        VerifyStatus::Idle => t("Lance les tests du projet pour contrôler les modifications.", "Run the project's tests to check the changes."),
        VerifyStatus::Running => t("La sortie s'affiche ici à la fin de la commande.", "Output shows here when the command ends."),
        VerifyStatus::Passed | VerifyStatus::Failed => t("La commande n'a rien affiché.", "The command printed nothing."),
        VerifyStatus::Disabled => t("Réactive-la dans les Réglages (⌘,).", "Turn it back on in Settings (⌘,)."),
        VerifyStatus::Unavailable => t("Aucune commande de test trouvée. Définis-en une dans les Réglages (⌘,).", "No test command found. Set one in Settings (⌘,)."),
    }
}

pub fn render(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let status = ws.verify_status;
    let finished = matches!(status, VerifyStatus::Passed | VerifyStatus::Failed);
    let has_command = !ws.verify_command.is_empty() && (finished || status == VerifyStatus::Running);
    let output = if finished { verify::trim_output(&ws.verify_output) } else { String::new() };
    let can_run = finished || status == VerifyStatus::Idle;

    ui::floating(
        div()
            .id("verify-drawer")
            .absolute()
            .occlude()
            .top(px(theme::TOPBAR_H + 4.0))
            .right(px(12.))
            .w(px(460.))
            .max_h(px(440.))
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
            .child(div().flex_none().child(status_icon(status)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .v_flex()
                    .child(div().text_size(px(theme::TEXT_UI)).font_weight(FontWeight::MEDIUM).child(title(status)))
                    .when(has_command, |d| {
                        d.child(
                            div()
                                .truncate()
                                .font_family(theme::MONO)
                                .text_size(px(theme::TEXT_TINY))
                                .text_color(theme::text_muted())
                                .child(ws.verify_command.clone()),
                        )
                    }),
            )
            .child(ui::icon_button("verify-close", "x", t("Fermer  Esc", "Close  Esc")).on_click(cx.listener(|this, _, _, cx| {
                this.verify_drawer = false;
                cx.notify();
            }))),
    )
    .child(if output.trim().is_empty() {
        div()
            .px_4()
            .pb_4()
            .text_size(px(theme::TEXT_SMALL))
            .text_color(theme::text_muted())
            .child(message(status))
            .into_any_element()
    } else {
        div()
            .id("verify-output")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .mx_3()
            .mb_3()
            .p_3()
            .rounded(px(theme::RADIUS_CONTROL))
            .bg(theme::bg_surface())
            .border_1()
            .border_color(theme::border())
            .font_family(theme::MONO)
            .text_size(px(11.5))
            .line_height(relative(1.5))
            .text_color(theme::text_muted())
            .child(output)
            .into_any_element()
    })
    .when(can_run, |d| {
        d.child(
            ui::dialog_footer()
                .px_3()
                .justify_end()
                .child(
                    ui::outline_button("verify-rerun", if finished { t("Relancer", "Run again") } else { t("Lancer", "Run") })
                        .on_click(cx.listener(|this, _, _, cx| this.start_verify(false, cx))),
                )
                .when(status == VerifyStatus::Failed, |d| {
                    d.child(
                        ui::primary_button("verify-send-failure", t("Ajouter l'échec au message", "Add failure to message"), true)
                            .on_click(cx.listener(|this, _, window, cx| this.send_verify_failure(window, cx))),
                    )
                }),
        )
    })
}
