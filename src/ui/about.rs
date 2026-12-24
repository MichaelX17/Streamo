//! Ventana «Acerca de Streamo»: versión, copyright, licencia y enlaces.
//!
//! Son los avisos legales que pide la GPL-3.0 a una app con interfaz (sección 0,
//! «Appropriate Legal Notices»): el copyright, que no hay garantía, que se puede
//! redistribuir con esa licencia y cómo leerla. Aquí va también la atribución que
//! exigen los términos adicionales de `NOTICE.md` a quien parta de Streamo.

use super::{components, theme};
use crate::i18n::tr;
use gpui_kit::component::{Icon, IconName, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;

const REPO: &str = "https://github.com/MichaelX17/Streamo";

pub fn open(window: &mut Window, cx: &mut App) {
    if window.has_active_dialog(cx) {
        return;
    }
    window.open_dialog(cx, |dialog, _, cx| dialog.w(px(460.)).child(body(cx)));
}

fn body(_cx: &App) -> Div {
    let p = theme::current();
    let link = |id: &'static str, label: &'static str, url: String| {
        components::pill_action(id, Some(Icon::new(IconName::ExternalLink)), label, components::PillTone::Secondary, 26.)
            .px_2p5()
            .text_xs()
            .on_click(move |_, _, cx| cx.open_url(&url))
    };
    v_flex()
        .gap_3p5()
        .items_center()
        .text_center()
        .pb_2()
        .child(
            v_flex()
                .items_center()
                .gap_1p5()
                .child(img("streamo/logo.png").size(px(52.)).rounded(p.radius_lg))
                .child(div().text_xl().font_weight(FontWeight::BOLD).text_color(p.text_primary).child("Streamo"))
                .child(components::micro_tag(
                    trf!("v{} · por midudev", "v{} · by midudev", env!("CARGO_PKG_VERSION")),
                    p.accent_ink,
                    p.accent_soft,
                )),
        )
        .child(div().text_sm().font_weight(FontWeight::MEDIUM).text_color(p.text_primary).child("Copyright © 2026 Miguel Ángel Durán (midudev)"))
        .child(div().text_xs().text_color(p.text_secondary).child(tr(
            "Software libre: puedes redistribuirlo y modificarlo según la GNU General Public License versión 3, \
             con los términos adicionales de atribución y marca de NOTICE.md. Se ofrece SIN NINGUNA GARANTÍA.",
            "Free software: you can redistribute and modify it under the GNU General Public License version 3, \
             with the additional attribution and trademark terms in NOTICE.md. It comes with ABSOLUTELY NO WARRANTY.",
        )))
        .child(
            h_flex()
                .gap_1p5()
                .flex_wrap()
                .justify_center()
                .child(link("about-source", tr("Código fuente", "Source code"), REPO.into()))
                .child(link("about-license", tr("Licencia", "License"), format!("{REPO}/blob/main/LICENSE")))
                .child(link("about-notice", tr("Términos adicionales", "Additional terms"), format!("{REPO}/blob/main/NOTICE.md")))
                .child(link(
                    "about-third-party",
                    tr("Licencias de terceros", "Third-party licenses"),
                    format!("{REPO}/blob/main/THIRD_PARTY_LICENSES.md"),
                )),
        )
}
