//! « Téléphone » in the settings: open the door, show the QR code, and the phones let in.

use agentdeck_remote::Device;
use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::t;
use crate::settings_page::{heading, setting_row};
use crate::theme;
use crate::ui::{self, icon};
use crate::workspace::Workspace;

const QR: f32 = 188.;
/// White around the code: phones need it to find its edges.
const QR_MARGIN: f32 = 14.;

pub fn summary(ws: &Workspace) -> String {
    match (ws.remote.is_open(), ws.remote.connected()) {
        (false, _) if ws.remote.error.is_some() => t("Ne s'est pas ouvert", "Did not open").into(),
        (false, _) => t("Désactivé", "Off").into(),
        (true, 0) => t("Activé", "On").into(),
        (true, 1) => t("1 téléphone connecté", "1 phone connected").into(),
        (true, n) => tr!("{n} téléphones connectés", "{n} phones connected"),
    }
}

pub fn body(ws: &Workspace, cx: &mut Context<Workspace>) -> AnyElement {
    let on = crate::settings::current().remote;
    let devices = ws.remote.devices();
    let first = devices.is_empty();
    let rows: Vec<AnyElement> = devices.iter().map(|device| row(ws, device, cx).into_any_element()).collect();
    div()
        .v_flex()
        .gap_5()
        .child(
            div()
                .id("toggle-remote")
                .debug_selector(|| "toggle-remote".into())
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, window, cx| this.set_remote(!on, window, cx)))
                .child(setting_row(
                    t("Suivre les agents depuis l'iPhone", "Follow the agents from an iPhone"),
                    Some(t(
                        "Un téléphone autorisé peut lire tes conversations, écrire aux agents et valider leurs commandes. Le Mac reste éveillé tant que c'est activé, sauf si tu fermes son écran.",
                        "An allowed phone can read your chats, write to the agents and approve their commands. The Mac stays awake while this is on, unless you close its lid.",
                    ).into()),
                    ui::switch(on),
                )),
        )
        .children(ws.remote.error.clone().map(|why| {
            let port = agentdeck_remote::PORT;
            div()
                .h_flex()
                .items_start()
                .gap_2()
                .text_size(px(theme::TEXT_SMALL))
                .text_color(theme::red())
                .child(icon("circle-alert").size_3p5().flex_none().mt(px(2.)))
                .child(div().flex_1().min_w_0().child(tr!("L'accès ne s'est pas ouvert ({why}). Un autre AgentDeck utilise peut-être déjà le port {port}.", "The access did not open ({why}). Another AgentDeck may already use port {port}.")))
        }))
        .when(ws.remote.is_open(), |d| {
            d.child(match &ws.remote.offer {
                Some(offer) => pairing(&offer.link, cx),
                None => div()
                    .h_flex()
                    .child(
                        ui::outline_button("offer-remote", if first { t("Afficher le QR code", "Show the QR code") } else { t("Ajouter un téléphone", "Add a phone") })
                            .on_click(cx.listener(|this, _, _, cx| this.offer_remote(cx))),
                    )
                    .into_any_element(),
            })
            .when(!first, |d| d.child(div().v_flex().gap_1().children(rows)))
            .child(
                div()
                    .text_size(px(theme::TEXT_SMALL))
                    .text_color(theme::text_faint())
                    .child(t(
                        "Sur le même Wi-Fi, ça marche tout de suite. Pour t'en servir dehors, installe Tailscale sur le Mac et sur l'iPhone, avec le même compte, avant de scanner.",
                        "It works right away on the same Wi-Fi. To use it elsewhere, install Tailscale on the Mac and the iPhone, with the same account, before you scan.",
                    )),
            )
        })
        .into_any_element()
}

fn pairing(link: &str, cx: &mut Context<Workspace>) -> AnyElement {
    let copied = link.to_string();
    let step = |n: usize, text: &'static str| {
        div().h_flex().items_start().gap_2().child(ui::kbd(n.to_string()).flex_none()).child(div().flex_1().min_w_0().child(text))
    };
    div()
        .debug_selector(|| "remote-qr".into())
        .h_flex()
        .items_start()
        .gap_5()
        .child(code(link))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .v_flex()
                .gap_3()
                .text_size(px(theme::TEXT_UI))
                .text_color(theme::text())
                .child(step(1, t("Ouvre AgentDeck sur l'iPhone", "Open AgentDeck on the iPhone")))
                .child(step(2, t("Scanne ce code", "Scan this code")))
                .child(
                    div().text_size(px(theme::TEXT_SMALL)).text_color(theme::text_muted()).child(t(
                        "Il sert une seule fois, pendant 5 minutes. Ne le montre à personne : il donne accès à tes agents.",
                        "It works once, for 5 minutes. Show it to nobody: it gives access to your agents.",
                    )),
                )
                .child(
                    div()
                        .h_flex()
                        .gap_1()
                        .ml(px(-8.))
                        .child(
                            ui::ghost_button("copy-remote-link", t("Copier le lien", "Copy the link"))
                                .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copied.clone()))),
                        )
                        .child(
                            ui::ghost_button("withdraw-remote", t("Masquer", "Hide"))
                                .on_click(cx.listener(|this, _, _, cx| this.withdraw_remote_offer(cx))),
                        ),
                ),
        )
        .into_any_element()
}

/// Black on white in both themes: that is what cameras read best.
fn code(link: &str) -> AnyElement {
    let Ok(code) = qrcode::QrCode::with_error_correction_level(link, qrcode::EcLevel::L) else {
        return div().into_any_element();
    };
    let (side, dark) = (code.width(), code.to_colors());
    div()
        .flex_none()
        .size(px(QR + 2. * QR_MARGIN))
        .rounded(px(theme::RADIUS_CARD))
        .bg(rgb(0xFFFFFF))
        .border_1()
        .border_color(theme::border())
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    let origin = bounds.origin + point(px(QR_MARGIN), px(QR_MARGIN));
                    let at = |n: usize| px((n as f32 * QR / side as f32).round());
                    for y in 0..side {
                        let mut x = 0;
                        // Runs, not squares: no thin line shows between two dots.
                        while x < side {
                            let from = x;
                            while x < side && dark[y * side + x] == qrcode::Color::Dark {
                                x += 1;
                            }
                            if x > from {
                                let run = Bounds::from_corners(origin + point(at(from), at(y)), origin + point(at(x), at(y + 1)));
                                window.paint_quad(fill(run, rgb(0x000000)));
                            } else {
                                x += 1;
                            }
                        }
                    }
                },
            )
            .size_full(),
        )
        .into_any_element()
}

fn row(ws: &Workspace, device: &Device, cx: &mut Context<Workspace>) -> impl IntoElement {
    let connected = ws.remote.is_connected(&device.id);
    let id = device.id.clone();
    let seen = if connected { t("Connecté", "Connected").to_string() } else { tr!("Vu {}", "Seen {}", crate::data::ago(device.seen_at_ms)) };
    div()
        .h_flex()
        .items_center()
        .gap_3()
        .py_1()
        .child(icon("smartphone").size_4().flex_none().text_color(theme::text_muted()))
        .child(heading(device.name.clone(), Some(seen.into())))
        .when(connected, |d| d.child(ui::dot(theme::green(), 7.)))
        .child(
            ui::ghost_button(SharedString::from(format!("remove-phone-{id}")), t("Retirer", "Remove"))
                .on_click(cx.listener(move |this, _, _, cx| this.remove_phone(&id, cx))),
        )
}
