// SPDX-License-Identifier: GPL-3.0-only
//! Plugin Manager modal UI: import OBS plugins (`.so`/`.dll`/`.dylib`/`.zip`/`.tar.gz` or folder),
//! enable/disable toggles, safe reversible removal to `<config_dir>/trash/`, and live Diagnostics panel.

use super::components::{self, PillTone};
use super::theme;
use crate::i18n::tr;
use crate::plugins::{PluginEntry, PluginManager, PluginStatus};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{DialogClose, DialogFooter};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Icon, IconName, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use obs_compat::ObsItemKind;

pub fn open(main: WeakEntity<super::main_view::MainView>, window: &mut Window, cx: &mut App) {
    if window.has_active_dialog(cx) {
        return;
    }
    let main_sync = main.clone();
    let entity = cx.new(|_| PluginManagerView::new(main));
    let _ = main_sync.update(cx, |m, cx| m.refresh_loaded_plugins(cx));
    let body = cx.new(|_| super::measured::Measured::new(entity));
    window.open_dialog(cx, move |dialog, _, cx| {
        dialog
            .title(tr("Gestor de plugins OBS", "OBS Plugin Manager"))
            .w(px(860.))
            .child(super::measured::Measured::element(&body, cx))
            .footer(
                DialogFooter::new().child(
                    DialogClose::new().trigger(|b: Button| b.primary().label(tr("Cerrar", "Close"))),
                ),
            )
    });
}

struct PluginManagerView {
    main: WeakEntity<super::main_view::MainView>,
    plugins: Vec<PluginEntry>,
    selected_id: Option<String>,
    host_info: Option<(String, bool, bool)>,
}

impl PluginManagerView {
    fn new(main: WeakEntity<super::main_view::MainView>) -> Self {
        let mgr = PluginManager::global();
        let plugins = mgr.plugins();
        let selected_id = plugins.first().map(|p| p.id.clone());
        let host_info = mgr.host_status();
        Self { main, plugins, selected_id, host_info }
    }

    fn notify_main(&self, cx: &mut Context<Self>) {
        let _ = self.main.update(cx, |m, cx| m.refresh_loaded_plugins(cx));
    }

    fn refresh(&mut self) {
        let mgr = PluginManager::global();
        self.plugins = mgr.plugins();
        self.host_info = mgr.host_status();
        if self.selected_id.as_ref().is_none_or(|id| !self.plugins.iter().any(|p| &p.id == id)) {
            self.selected_id = self.plugins.first().map(|p| p.id.clone());
        }
    }

    fn import_from_picker(&mut self, directories: bool, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: !directories,
            directories,
            multiple: false,
            prompt: Some(
                if directories {
                    tr("Seleccionar carpeta de plugin OBS", "Select OBS plugin folder")
                } else {
                    tr(
                        "Importar plugin OBS (.so / .dll / .dylib / .zip / .tar.gz)",
                        "Import OBS plugin (.so / .dll / .dylib / .zip / .tar.gz)",
                    )
                }
                .into(),
            ),
        });
        let this = cx.entity().downgrade();
        window
            .spawn(cx, async move |cx| {
                let Ok(Ok(Some(selected))) = paths.await else { return };
                let Some(path) = selected.into_iter().next() else { return };
                let res = cx
                    .background_executor()
                    .spawn(async move { PluginManager::global().import_plugin(&path) })
                    .await;
                let _ = this.update_in(cx, |view, window, cx| {
                    match res {
                        Ok(entry) => {
                            view.selected_id = Some(entry.id.clone());
                            view.refresh();
                            view.notify_main(cx);
                            window.push_notification(
                                Notification::success(trf!(
                                    "Plugin importado: {}",
                                    "Imported plugin: {}",
                                    entry.name
                                )),
                                cx,
                            );
                        }
                        Err(e) => {
                            window.push_notification(
                                Notification::error(trf!(
                                    "Error al importar plugin: {}",
                                    "Failed to import plugin: {}",
                                    e
                                )),
                                cx,
                            );
                        }
                    }
                    cx.notify();
                });
            })
            .detach();
    }
}

fn status_visuals(status: &PluginStatus, p: &theme::StreamoPalette) -> (&'static str, Hsla, Hsla) {
    match status {
        PluginStatus::Loaded => (tr("Activo", "Loaded"), p.ok_success, p.ok_success_soft),
        PluginStatus::Disabled => (tr("Desactivado", "Disabled"), p.text_muted, p.surface_raised),
        PluginStatus::Pending => (tr("Pendiente", "Pending"), p.warn_caution, p.warn_caution_soft),
        PluginStatus::Error(_) => (tr("Error", "Error"), p.live_danger, p.live_danger_soft),
    }
}

fn meta_row(label: &'static str, value: impl Into<SharedString>, p: &theme::StreamoPalette) -> Div {
    h_flex()
        .w_full()
        .gap_3()
        .items_start()
        .child(
            div()
                .w(px(76.))
                .flex_none()
                .text_size(px(10.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text_muted)
                .child(label.to_uppercase()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_xs()
                .text_color(p.text_secondary)
                .child(value.into()),
        )
}

impl Render for PluginManagerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = theme::current();

        let host_pill = match &self.host_info {
            Some((ver, gfx, fe)) => h_flex()
                .gap_1p5()
                .items_center()
                .child(components::telemetry_pill(
                    format!("libobs {ver}"),
                    p.ok_success,
                    p.ok_success_soft,
                ))
                .child(components::micro_tag(
                    if *gfx { tr("GFX listo", "GFX Ready") } else { tr("Sin vídeo", "Headless") },
                    if *gfx { p.telemetry_cyan } else { p.text_secondary },
                    if *gfx { p.telemetry_cyan_soft } else { p.surface_raised },
                ))
                .child(components::micro_tag(
                    if *fe { tr("API Frontend", "Frontend API") } else { tr("Puente", "Bridge") },
                    p.text_secondary,
                    p.surface_raised,
                )),
            None => h_flex().child(components::telemetry_pill(
                tr("libobs no detectado", "libobs not detected"),
                p.warn_caution,
                p.warn_caution_soft,
            )),
        };

        let selected = self
            .selected_id
            .as_ref()
            .and_then(|id| self.plugins.iter().find(|entry| &entry.id == id))
            .cloned();

        // Top action & host telemetry strip
        let toolbar = h_flex()
            .w_full()
            .justify_between()
            .items_center()
            .gap_3()
            .pb_2p5()
            .border_b_1()
            .border_color(p.divider)
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        components::pill_action(
                            "import-plugin-file",
                            Some(Icon::new(IconName::Plus)),
                            tr("Importar archivo…", "Import File…"),
                            PillTone::Primary,
                            30.,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.import_from_picker(false, window, cx);
                        })),
                    )
                    .child(
                        components::pill_action(
                            "import-plugin-folder",
                            Some(Icon::new(IconName::FolderOpen)),
                            tr("Importar carpeta…", "Import Folder…"),
                            PillTone::Secondary,
                            30.,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.import_from_picker(true, window, cx);
                        })),
                    ),
            )
            .child(host_pill);

        // Left Bento card: Installed plugins list
        let mut list_body = v_flex().gap_1p5().p_2().h(px(368.)).pr(px(14.)).overflow_y_scrollbar();
        if self.plugins.is_empty() {
            list_body = list_body.child(
                components::inset_tile()
                    .p_4()
                    .gap_1p5()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_primary)
                            .child(tr("Sin plugins OBS", "No OBS plugins yet")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.text_secondary)
                            .child(tr(
                                "Pulsa «Importar archivo…» o «Importar carpeta…» (p. ej. TalkTure) para instalar un plugin.",
                                "Click 'Import File…' or 'Import Folder…' (e.g. TalkTure) to install a plugin.",
                            )),
                    ),
            );
        } else {
            for entry in &self.plugins {
                let is_sel = self.selected_id.as_deref() == Some(entry.id.as_str());
                let pid_select = entry.id.clone();
                let pid_toggle = entry.id.clone();
                let pid_remove = entry.id.clone();
                let next_enabled = !entry.enabled;
                let (badge_txt, badge_fg, badge_bg) = status_visuals(&entry.status, &p);

                list_body = list_body.child(
                    h_flex()
                        .id(SharedString::from(format!("plugin-row-{}", entry.id)))
                        .relative()
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .pl_3()
                        .pr_2()
                        .py_2()
                        .rounded(p.radius_md)
                        .border_1()
                        .border_color(if is_sel { p.accent_border } else { p.border })
                        .bg(if is_sel { p.accent_soft } else { p.surface_raised })
                        .cursor_pointer()
                        .hover(move |s| {
                            if is_sel {
                                s.border_color(p.accent_border_hover)
                            } else {
                                s.bg(p.surface_hover).border_color(p.border_hover)
                            }
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.selected_id = Some(pid_select.clone());
                            cx.notify();
                        }))
                        .when(is_sel, |el| {
                            el.child(
                                div()
                                    .absolute()
                                    .left(px(3.))
                                    .top(px(8.))
                                    .bottom(px(8.))
                                    .w(px(3.))
                                    .rounded_full()
                                    .bg(p.accent),
                            )
                        })
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_1()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(if is_sel { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                                        .text_color(p.text_primary)
                                        .truncate()
                                        .child(entry.name.clone()),
                                )
                                .child(
                                    h_flex()
                                        .gap_1p5()
                                        .items_center()
                                        .child(components::micro_tag(badge_txt, badge_fg, badge_bg))
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(p.text_muted)
                                                .child(if entry.registered_items.len() == 1 {
                                                    tr("1 elemento", "1 item").to_string()
                                                } else {
                                                    trf!("{} elementos", "{} items", entry.registered_items.len())
                                                }),
                                        ),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_1()
                                .flex_none()
                                .child(
                                    components::pill_action(
                                        SharedString::from(format!("toggle-{}", entry.id)),
                                        None,
                                        if entry.enabled {
                                            tr("Desactivar", "Disable")
                                        } else {
                                            tr("Activar", "Enable")
                                        },
                                        if entry.enabled { PillTone::Ghost } else { PillTone::SubtleAccent },
                                        24.,
                                    )
                                    .px_2()
                                    .text_size(px(11.))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        match PluginManager::global().set_enabled(&pid_toggle, next_enabled) {
                                            Ok(_) => {
                                                this.refresh();
                                                this.notify_main(cx);
                                            }
                                            Err(e) => {
                                                window.push_notification(Notification::error(e.to_string()), cx)
                                            }
                                        }
                                        cx.notify();
                                    })),
                                )
                                .child(
                                    Button::new(SharedString::from(format!("remove-{}", entry.id)))
                                        .ghost()
                                        .xsmall()
                                        .icon(IconName::Delete)
                                        .tooltip(tr("Mover a la papelera de Streamo", "Move to Streamo trash"))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            match PluginManager::global().remove_plugin(&pid_remove) {
                                                Ok(dst) => {
                                                    this.refresh();
                                                    this.notify_main(cx);
                                                    window.push_notification(
                                                        Notification::info(trf!(
                                                            "Plugin movido a papelera: {}",
                                                            "Plugin moved to trash: {}",
                                                            dst.display()
                                                        )),
                                                        cx,
                                                    );
                                                }
                                                Err(e) => window
                                                    .push_notification(Notification::error(e.to_string()), cx),
                                            }
                                            cx.notify();
                                        })),
                                ),
                        ),
                );
            }
        }

        let list_card = components::bento_card()
            .w(px(330.))
            .flex_none()
            .child(components::card_header(
                tr("Plugins instalados", "Installed Plugins"),
                components::micro_tag(
                    self.plugins.len().to_string(),
                    p.text_secondary,
                    p.surface_raised,
                ),
            ))
            .child(list_body);

        // Right Bento card: Diagnostics & Inspector
        let diag_header_trailing = selected.as_ref().map(|entry| {
            let (txt, fg, bg) = status_visuals(&entry.status, &p);
            components::telemetry_pill(txt, fg, bg)
        });

        let mut diag_body = v_flex().gap_3().p_3().h(px(368.)).pr(px(14.)).overflow_y_scrollbar();

        if let Some(entry) = selected {
            diag_body = diag_body
                .child(
                    div()
                        .text_base()
                        .font_weight(FontWeight::BOLD)
                        .text_color(p.text_primary)
                        .child(entry.name.clone()),
                )
                .child(
                    components::inset_tile()
                        .p_2p5()
                        .gap_1p5()
                        .child(meta_row("ID", entry.id.clone(), &p))
                        .child(meta_row(
                            tr("API libobs", "libobs API"),
                            if entry.api_version.is_empty() { "—".to_string() } else { entry.api_version.clone() },
                            &p,
                        ))
                        .child(meta_row(tr("Binario", "Binary"), entry.path.clone(), &p))
                        .child(meta_row(tr("Datos", "Data"), entry.data_dir.clone(), &p)),
                );

            if let PluginStatus::Error(err) = &entry.status {
                diag_body = diag_body.child(
                    div()
                        .p_2p5()
                        .rounded(p.radius_md)
                        .bg(p.live_danger_soft)
                        .border_1()
                        .border_color(p.live_danger_border)
                        .text_xs()
                        .text_color(p.live_danger)
                        .child(err.clone()),
                );
            }

            let mut items_section = v_flex().gap_1p5().child(components::section_caption(tr(
                "Elementos registrados",
                "Registered Items",
            )));
            if entry.registered_items.is_empty() {
                items_section = items_section.child(
                    div()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child(tr("Ninguno", "None")),
                );
            } else {
                for item in &entry.registered_items {
                    let (kind_label, kind_fg, kind_bg) = match item.kind {
                        ObsItemKind::InputSource => (tr("Fuente", "Source"), p.telemetry_cyan, p.telemetry_cyan_soft),
                        ObsItemKind::VideoFilter => (tr("Filtro Vídeo", "Video Filter"), p.accent_ink, p.accent_soft),
                        ObsItemKind::AudioFilter => (tr("Filtro Audio", "Audio Filter"), p.ok_success, p.ok_success_soft),
                        ObsItemKind::Transition => (tr("Transición", "Transition"), p.warn_caution, p.warn_caution_soft),
                    };
                    items_section = items_section.child(
                        h_flex()
                            .w_full()
                            .justify_between()
                            .items_center()
                            .gap_2()
                            .px_2p5()
                            .py_1p5()
                            .rounded(p.radius_sm)
                            .bg(p.surface_raised)
                            .border_1()
                            .border_color(p.divider)
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .min_w_0()
                                    .child(components::micro_tag(kind_label, kind_fg, kind_bg))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.text_primary)
                                            .truncate()
                                            .child(item.display_name.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(p.text_muted)
                                    .flex_none()
                                    .child(item.id.clone()),
                            ),
                    );
                }
            }
            diag_body = diag_body.child(items_section);

            if !entry.logs.is_empty() {
                let mut console = v_flex()
                    .p_2p5()
                    .gap_0p5()
                    .rounded(p.radius_md)
                    .bg(p.bg_void)
                    .border_1()
                    .border_color(p.divider);
                for line in &entry.logs {
                    console = console.child(div().text_size(px(11.)).text_color(p.text_secondary).child(line.clone()));
                }
                diag_body = diag_body.child(
                    v_flex()
                        .gap_1p5()
                        .child(components::section_caption(tr("Diagnóstico / Logs", "Diagnostics / Logs")))
                        .child(console),
                );
            }
        } else {
            diag_body = diag_body.child(
                v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .text_sm()
                            .text_color(p.text_muted)
                            .child(tr(
                                "Selecciona un plugin para ver su diagnóstico.",
                                "Select a plugin to inspect diagnostics.",
                            )),
                    ),
            );
        }

        let diag_card = components::bento_card()
            .flex_1()
            .min_w_0()
            .child(components::card_header(
                tr("Inspector y diagnóstico", "Inspector & Diagnostics"),
                div().when_some(diag_header_trailing, |el, pill| el.child(pill)),
            ))
            .child(diag_body);

        v_flex()
            .gap_3()
            .child(toolbar)
            .child(h_flex().gap_3().items_start().child(list_card).child(diag_card))
    }
}
