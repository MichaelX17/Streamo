// SPDX-License-Identifier: GPL-3.0-only
//! OBS-style per-source Video Filters modal (`Source::obs_video_filters`):
//! add/remove/reorder/bypass OBS `gs_effect` video filters and configure their dynamic
//! `obs_properties_t` with keyboard-editable `ObsPropertiesView`.

use super::main_view::MainView;
use super::obs_properties::{ObsPropertiesView, OnObsSettingsChange};
use super::{components, theme};
use crate::config::{ObsVideoFilterConfig, new_id};
use crate::i18n::tr;
use crate::plugins::PluginManager;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{DialogClose, DialogFooter};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Disableable as _, IconName, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use obs_compat::ObsItemKind;

pub fn open(m: &mut MainView, source_id: u64, window: &mut Window, cx: &mut Context<MainView>) {
    if window.has_active_dialog(cx) {
        return;
    }
    let source_name = m
        .source(source_id)
        .map(|s| s.name.clone())
        .unwrap_or_else(|| tr("Fuente", "Source").into());
    let initial_selected = m
        .source(source_id)
        .and_then(|s| s.obs_video_filters.first().map(|f| f.id));
    let main = cx.entity().downgrade();
    let entity = cx.new(|_| VideoFiltersView::new(main, source_id, initial_selected));
    let body = cx.new(|_| super::measured::Measured::new(entity));
    let title = trf!("Filtros de vídeo OBS · {}", "OBS Video Filters · {}", source_name);
    window.open_dialog(cx, move |dialog, _, cx| {
        dialog
            .title(title.clone())
            .w(px(760.))
            .child(super::measured::Measured::element(&body, cx))
            .footer(
                DialogFooter::new().child(
                    DialogClose::new().trigger(|b: Button| b.primary().label(tr("Cerrar", "Close"))),
                ),
            )
    });
}

struct VideoFiltersView {
    main: WeakEntity<MainView>,
    source_id: u64,
    selected_id: Option<u64>,
    obs_props: Option<(u64, Entity<ObsPropertiesView>)>,
}

impl VideoFiltersView {
    fn new(main: WeakEntity<MainView>, source_id: u64, selected_id: Option<u64>) -> Self {
        Self { main, source_id, selected_id, obs_props: None }
    }

    fn read_filters(&self, cx: &App) -> Vec<ObsVideoFilterConfig> {
        self.main
            .upgrade()
            .and_then(|m| m.read(cx).source(self.source_id).map(|s| s.obs_video_filters.clone()))
            .unwrap_or_default()
    }

    fn mutate(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Vec<ObsVideoFilterConfig>)) {
        let source_id = self.source_id;
        let _ = self.main.update(cx, |m, cx| {
            if let Some(src) = m.source_mut(source_id) {
                f(&mut src.obs_video_filters);
                m.scene_changed(cx);
            }
        });
        cx.notify();
    }

    fn add_filter(&mut self, plugin_id: String, obs_id: String, display_name: String, cx: &mut Context<Self>) {
        let id = new_id();
        let entry = ObsVideoFilterConfig {
            id,
            name: display_name,
            enabled: true,
            obs_id,
            plugin_id,
            settings_json: "{}".into(),
        };
        self.mutate(cx, |list| list.push(entry));
        self.selected_id = Some(id);
        self.obs_props = None;
    }

    fn toggle_filter(&mut self, filter_id: u64, cx: &mut Context<Self>) {
        self.mutate(cx, |list| {
            if let Some(f) = list.iter_mut().find(|x| x.id == filter_id) {
                f.enabled = !f.enabled;
            }
        });
    }

    fn move_filter(&mut self, filter_id: u64, delta: isize, cx: &mut Context<Self>) {
        self.mutate(cx, |list| {
            let Some(pos) = list.iter().position(|x| x.id == filter_id) else { return };
            let target = (pos as isize + delta).clamp(0, list.len().saturating_sub(1) as isize) as usize;
            if target != pos {
                list.swap(pos, target);
            }
        });
    }

    fn remove_filter(&mut self, filter_id: u64, cx: &mut Context<Self>) {
        self.mutate(cx, |list| list.retain(|x| x.id != filter_id));
        if self.selected_id == Some(filter_id) {
            self.selected_id = self.read_filters(cx).first().map(|f| f.id);
            self.obs_props = None;
        }
    }
}

impl Render for VideoFiltersView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = theme::current();
        let filters = self.read_filters(cx);
        if self.selected_id.is_none() || !filters.iter().any(|f| Some(f.id) == self.selected_id) {
            self.selected_id = filters.first().map(|f| f.id);
            self.obs_props = None;
        }
        let selected = self
            .selected_id
            .and_then(|id| filters.iter().find(|f| f.id == id))
            .cloned();

        let weak_add = cx.entity().downgrade();
        let add_btn = Button::new("vf-add-filter")
            .xsmall()
            .primary()
            .icon(IconName::Plus)
            .label(tr("Añadir filtro", "Add Filter"))
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                let items = PluginManager::try_global()
                    .or_else(|| PluginManager::has_enabled_plugins_on_disk().then(PluginManager::global))
                    .map(|mgr| mgr.registered_items(ObsItemKind::VideoFilter))
                    .unwrap_or_default();
                if items.is_empty() {
                    menu = menu.item(
                        PopupMenuItem::new(tr(
                            "No hay filtros de vídeo OBS instalados (importa obs-filters.so en Plugins)",
                            "No OBS video filters installed (import obs-filters.so in Plugins)",
                        ))
                        .disabled(true),
                    );
                } else {
                    for (plugin_id, reg) in items {
                        let w = weak_add.clone();
                        let pid = plugin_id.clone();
                        let oid = reg.id.clone();
                        let name = reg.display_name.clone();
                        menu = menu.item(PopupMenuItem::new(reg.display_name).on_click(move |_, _, cx| {
                            let (p, o, n) = (pid.clone(), oid.clone(), name.clone());
                            w.update(cx, |this, cx| this.add_filter(p, o, n, cx)).ok();
                        }));
                    }
                }
                menu
            });

        let list_len = filters.len();
        let list_rows = filters.iter().enumerate().map(|(ix, item)| {
            let id = item.id;
            let is_sel = self.selected_id == Some(id);
            let enabled = item.enabled;
            h_flex()
                .id(("vf-row", ix))
                .relative()
                .w_full()
                .h(px(32.))
                .pl_2p5()
                .pr_1()
                .gap_1()
                .rounded(p.radius_md)
                .items_center()
                .cursor_pointer()
                .when(is_sel, |el| {
                    el.bg(p.accent_soft).child(
                        div()
                            .absolute()
                            .left(px(3.))
                            .top(px(8.))
                            .w(px(3.))
                            .h(px(16.))
                            .rounded_full()
                            .bg(p.accent),
                    )
                })
                .when(!is_sel, |el| el.hover(move |s| s.bg(p.surface_hover)))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if this.selected_id != Some(id) {
                        this.selected_id = Some(id);
                        this.obs_props = None;
                        cx.notify();
                    }
                }))
                .child(
                    Button::new(("vf-eye", ix))
                        .ghost()
                        .xsmall()
                        .icon(if enabled { IconName::Eye } else { IconName::EyeOff })
                        .text_color(if enabled { p.text_muted } else { p.live_danger })
                        .tooltip(if enabled {
                            tr("Desactivar filtro", "Disable filter")
                        } else {
                            tr("Activar filtro", "Enable filter")
                        })
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.toggle_filter(id, cx);
                        })),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .font_weight(if is_sel { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                        .truncate()
                        .text_color(if enabled { p.text_primary } else { p.text_muted })
                        .child(item.name.clone()),
                )
                .child(
                    Button::new(("vf-up", ix))
                        .ghost()
                        .xsmall()
                        .icon(IconName::ArrowUp)
                        .disabled(ix == 0)
                        .tooltip(tr("Subir filtro", "Move filter up"))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.move_filter(id, -1, cx);
                        })),
                )
                .child(
                    Button::new(("vf-down", ix))
                        .ghost()
                        .xsmall()
                        .icon(IconName::ArrowDown)
                        .disabled(ix + 1 >= list_len)
                        .tooltip(tr("Bajar filtro", "Move filter down"))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.move_filter(id, 1, cx);
                        })),
                )
                .child(
                    Button::new(("vf-del", ix))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Delete)
                        .tooltip(tr("Eliminar filtro", "Remove filter"))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            cx.stop_propagation();
                            this.remove_filter(id, cx);
                        })),
                )
        });

        let left_pane = components::bento_card()
            .w(px(264.))
            .h(px(380.))
            .overflow_hidden()
            .child(components::card_header(tr("Cadena de filtros", "Filter Chain"), add_btn))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .p_2()
                    .pr(px(14.))
                    .overflow_y_scrollbar()
                    .child(if filters.is_empty() {
                        div()
                            .py_6()
                            .text_center()
                            .text_xs()
                            .text_color(p.text_muted)
                            .child(tr(
                                "Sin filtros de vídeo OBS. Pulsa «Añadir filtro» (importa obs-filters.so en Plugins).",
                                "No OBS video filters yet. Click 'Add Filter' (import obs-filters.so in Plugins).",
                            ))
                            .into_any_element()
                    } else {
                        v_flex().gap_0p5().children(list_rows).into_any_element()
                    }),
            );

        let right_body = if let Some(ref f) = selected {
            let fid = f.id;
            let needs_new = self.obs_props.as_ref().is_none_or(|(id, _)| *id != fid);
            if needs_new {
                let val: serde_json::Value =
                    serde_json::from_str(&f.settings_json).unwrap_or_else(|_| serde_json::json!({}));
                let weak_self = cx.entity().downgrade();
                let cb: OnObsSettingsChange = std::rc::Rc::new(move |new_val, _, cx| {
                    let json_str = serde_json::to_string(&new_val).unwrap_or_else(|_| "{}".into());
                    let _ = weak_self.update(cx, |this, cx| {
                        this.mutate(cx, |list| {
                            if let Some(item) = list.iter_mut().find(|x| x.id == fid) {
                                item.settings_json = json_str;
                            }
                        });
                    });
                });
                let obs_id = f.obs_id.clone();
                let view = cx.new(|cx| ObsPropertiesView::new(obs_id, val, cb, window, cx));
                self.obs_props = Some((fid, view));
            }
            v_flex()
                .gap_3()
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .pb_2()
                        .border_b_1()
                        .border_color(p.divider)
                        .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(p.text_primary).child(f.name.clone()))
                        .child(components::micro_tag(
                            if f.enabled { tr("ACTIVO", "ACTIVE") } else { tr("OMITIDO", "BYPASSED") },
                            if f.enabled { p.ok_success } else { p.text_muted },
                            if f.enabled { p.ok_success_soft } else { p.surface_raised },
                        )),
                )
                .when_some(self.obs_props.as_ref(), |el, (_, view)| el.child(view.clone()))
                .into_any_element()
        } else {
            div()
                .py_8()
                .text_center()
                .text_xs()
                .text_color(p.text_muted)
                .child(tr(
                    "Selecciona un filtro de vídeo OBS para ajustar sus parámetros.",
                    "Select an OBS video filter to adjust its parameters.",
                ))
                .into_any_element()
        };

        let right_pane = components::bento_card()
            .flex_1()
            .min_w_0()
            .h(px(380.))
            .p_3p5()
            .pr(px(14.))
            .overflow_y_scrollbar()
            .child(right_body);

        h_flex().gap_3().items_start().child(left_pane).child(right_pane)
    }
}
