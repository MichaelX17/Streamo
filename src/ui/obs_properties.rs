// SPDX-License-Identifier: GPL-3.0-only
//! Dynamic GPUI Properties Renderer (`ObsPropertiesView`) for `obs_properties_t` serialized
//! over IPC from `streamo-obs-host`.
//!
//! Every `Int`, `Float`, `Text`, `Path`, `Color`, and `ColorAlpha` field provides a real
//! keyboard-editable `Input` box (confirm with Enter or blur) alongside steppers / Browse
//! buttons, plus `Bool`, `List`, `Button`, and `Group` controls with `property_modified`.

use super::theme;
use crate::i18n::tr;
use crate::plugins::PluginManager;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Disableable as _, IconName, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use obs_compat::{ObsProperty, ObsPropertyType};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::rc::Rc;

/// Callback invoked whenever a dynamic OBS property changes settings JSON.
pub type OnObsSettingsChange = Rc<dyn Fn(Value, &mut Window, &mut App)>;

/// Stateful GPUI view rendering `obs_properties_t` with keyboard-editable `Input` states.
pub struct ObsPropertiesView {
    obs_id: String,
    properties: Vec<ObsProperty>,
    settings: Value,
    error: Option<String>,
    on_change: OnObsSettingsChange,
    inputs: HashMap<String, Entity<InputState>>,
    _subs: Vec<Subscription>,
}

impl ObsPropertiesView {
    pub fn new(
        obs_id: String,
        initial_settings: Value,
        on_change: OnObsSettingsChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self {
            obs_id,
            properties: Vec::new(),
            settings: initial_settings,
            error: None,
            on_change,
            inputs: HashMap::new(),
            _subs: Vec::new(),
        };
        view.reload_properties(window, cx);
        view
    }

    fn reload_properties(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match PluginManager::global().get_properties(None, &self.obs_id, self.settings.clone()) {
            Ok((props, merged)) => {
                self.properties = props;
                self.settings = merged;
                self.error = None;
                self.sync_inputs(window, cx);
            }
            Err(e) => {
                self.error = Some(e.to_string());
            }
        }
    }

    fn sync_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut flat = Vec::new();
        collect_props(&self.properties, &mut flat);
        for prop in flat {
            if !matches!(
                prop.kind,
                ObsPropertyType::Int
                    | ObsPropertyType::Float
                    | ObsPropertyType::Text
                    | ObsPropertyType::Path
                    | ObsPropertyType::Color
                    | ObsPropertyType::ColorAlpha
            ) {
                continue;
            }
            let text = format_prop_value(&prop, &self.settings);
            if let Some(existing) = self.inputs.get(&prop.name) {
                let cur = existing.read(cx).value().to_string();
                if cur != text {
                    existing.update(cx, |s, cx| s.set_value(text, window, cx));
                }
            } else {
                let state = cx.new(|cx| InputState::new(window, cx).default_value(text));
                let prop_name = prop.name.clone();
                let sub = cx.subscribe_in(
                    &state,
                    window,
                    move |this: &mut Self, input, ev: &InputEvent, window, cx| {
                        if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                            let raw = input.read(cx).value().to_string();
                            this.commit_input(&prop_name, &raw, window, cx);
                        }
                    },
                );
                self._subs.push(sub);
                self.inputs.insert(prop.name.clone(), state);
            }
        }
    }

    fn find_property<'a>(props: &'a [ObsProperty], name: &str) -> Option<&'a ObsProperty> {
        for p in props {
            if p.name == name {
                return Some(p);
            }
            if !p.group_children.is_empty()
                && let Some(found) = Self::find_property(&p.group_children, name)
            {
                return Some(found);
            }
        }
        None
    }

    fn commit_input(
        &mut self,
        prop_name: &str,
        raw: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(prop) = Self::find_property(&self.properties, prop_name).cloned() else {
            return;
        };
        let trimmed = raw.trim();
        let new_val = match prop.kind {
            ObsPropertyType::Int => {
                let Ok(parsed) = trimmed.parse::<i64>() else {
                    self.sync_inputs(window, cx);
                    return;
                };
                let min = prop.int_min.unwrap_or(i64::MIN);
                let max = prop.int_max.unwrap_or(i64::MAX);
                Value::from(parsed.clamp(min, max))
            }
            ObsPropertyType::Float => {
                let Ok(parsed) = trimmed.replace(',', ".").parse::<f64>() else {
                    self.sync_inputs(window, cx);
                    return;
                };
                if !parsed.is_finite() {
                    self.sync_inputs(window, cx);
                    return;
                }
                let min = prop.float_min.unwrap_or(f64::NEG_INFINITY);
                let max = prop.float_max.unwrap_or(f64::INFINITY);
                Value::from(parsed.clamp(min, max))
            }
            ObsPropertyType::Color | ObsPropertyType::ColorAlpha => {
                let hex = trimmed.trim_start_matches('#');
                let Ok(parsed) = u64::from_str_radix(hex, 16) else {
                    self.sync_inputs(window, cx);
                    return;
                };
                Value::from(parsed)
            }
            ObsPropertyType::Text | ObsPropertyType::Path => Value::String(raw.to_string()),
            _ => return,
        };
        self.apply_property_value(&prop.name, new_val, window, cx);
    }

    fn apply_property_value(
        &mut self,
        key: &str,
        val: Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = update_key(&self.settings, key, val);
        match PluginManager::global().property_modified(None, &self.obs_id, key, next.clone()) {
            Ok((props, updated, refreshed)) => {
                self.settings = updated;
                if refreshed && !props.is_empty() {
                    self.properties = props;
                }
            }
            Err(_) => {
                self.settings = next;
            }
        }
        self.sync_inputs(window, cx);
        let cb = self.on_change.clone();
        let settings_clone = self.settings.clone();
        cb(settings_clone, window, cx);
        cx.notify();
    }

    fn trigger_property_button(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Ok((props, updated, refreshed)) =
            PluginManager::global().property_modified(None, &self.obs_id, key, self.settings.clone())
        {
            self.settings = updated;
            if refreshed && !props.is_empty() {
                self.properties = props;
            }
            self.sync_inputs(window, cx);
            let cb = self.on_change.clone();
            let settings_clone = self.settings.clone();
            cb(settings_clone, window, cx);
            cx.notify();
        }
    }

    fn render_property(&self, prop: &ObsProperty, cx: &mut Context<Self>) -> AnyElement {
        let p = theme::current();
        let muted = p.text_secondary;
        let border = p.divider;
        let current = self.settings.get(&prop.name).cloned().unwrap_or(Value::Null);
        let label = div()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(p.text_primary)
            .w(px(165.))
            .flex_none()
            .child(prop.description.clone());

        let control: AnyElement = match prop.kind {
            ObsPropertyType::Bool => {
                let val = current.as_bool().unwrap_or(false);
                let key = prop.name.clone();
                Button::new(SharedString::from(format!("obs-bool-{}", prop.name)))
                    .outline()
                    .xsmall()
                    .disabled(!prop.enabled)
                    .label(if val { tr("Activado", "Enabled") } else { tr("Desactivado", "Disabled") })
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.apply_property_value(&key, Value::Bool(!val), window, cx);
                    }))
                    .into_any_element()
            }
            ObsPropertyType::Int => {
                let cur = current.as_i64().unwrap_or(prop.int_min.unwrap_or(0));
                let min = prop.int_min.unwrap_or(0);
                let max = prop.int_max.unwrap_or(100);
                let step = prop.int_step.unwrap_or(1).max(1);
                let suffix = prop.suffix.clone().unwrap_or_default();
                let dec = (cur - step).clamp(min, max);
                let inc = (cur + step).clamp(min, max);
                let key_dec = prop.name.clone();
                let key_inc = prop.name.clone();
                let input_el = self.inputs.get(&prop.name).map(|st| {
                    div().w(px(86.)).child(Input::new(st).xsmall().disabled(!prop.enabled))
                });
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        Button::new(SharedString::from(format!("obs-int-dec-{}", prop.name)))
                            .outline()
                            .xsmall()
                            .disabled(!prop.enabled || cur <= min)
                            .label("−")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.apply_property_value(&key_dec, Value::from(dec), window, cx);
                            })),
                    )
                    .when_some(input_el, |row, el| row.child(el))
                    .when(!suffix.is_empty(), |row| {
                        row.child(div().text_xs().text_color(muted).child(suffix))
                    })
                    .child(
                        Button::new(SharedString::from(format!("obs-int-inc-{}", prop.name)))
                            .outline()
                            .xsmall()
                            .disabled(!prop.enabled || cur >= max)
                            .label("+")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.apply_property_value(&key_inc, Value::from(inc), window, cx);
                            })),
                    )
                    .into_any_element()
            }
            ObsPropertyType::Float => {
                let cur = current.as_f64().unwrap_or(prop.float_min.unwrap_or(0.0));
                let min = prop.float_min.unwrap_or(-100.0);
                let max = prop.float_max.unwrap_or(100.0);
                let step = prop.float_step.unwrap_or(0.5).max(0.01);
                let suffix = prop.suffix.clone().unwrap_or_default();
                let dec = (cur - step).clamp(min, max);
                let inc = (cur + step).clamp(min, max);
                let key_dec = prop.name.clone();
                let key_inc = prop.name.clone();
                let input_el = self.inputs.get(&prop.name).map(|st| {
                    div().w(px(86.)).child(Input::new(st).xsmall().disabled(!prop.enabled))
                });
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        Button::new(SharedString::from(format!("obs-flt-dec-{}", prop.name)))
                            .outline()
                            .xsmall()
                            .disabled(!prop.enabled || cur <= min)
                            .label("−")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.apply_property_value(&key_dec, Value::from(dec), window, cx);
                            })),
                    )
                    .when_some(input_el, |row, el| row.child(el))
                    .when(!suffix.is_empty(), |row| {
                        row.child(div().text_xs().text_color(muted).child(suffix))
                    })
                    .child(
                        Button::new(SharedString::from(format!("obs-flt-inc-{}", prop.name)))
                            .outline()
                            .xsmall()
                            .disabled(!prop.enabled || cur >= max)
                            .label("+")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.apply_property_value(&key_inc, Value::from(inc), window, cx);
                            })),
                    )
                    .into_any_element()
            }
            ObsPropertyType::List => {
                let active_label = prop
                    .list_items
                    .iter()
                    .find(|it| it.value == current)
                    .map(|it| it.name.clone())
                    .unwrap_or_else(|| {
                        current
                            .as_str()
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| tr("Seleccionar…", "Select…").to_string())
                    });
                let items = prop.list_items.clone();
                let key = prop.name.clone();
                let weak = cx.entity().downgrade();
                Button::new(SharedString::from(format!("obs-list-{}", prop.name)))
                    .outline()
                    .xsmall()
                    .min_w_0()
                    .max_w(px(240.))
                    .disabled(!prop.enabled)
                    .label(active_label)
                    .dropdown_caret(true)
                    .dropdown_menu(move |mut menu, _, _| {
                        for it in &items {
                            let val = it.value.clone();
                            let key_item = key.clone();
                            let w = weak.clone();
                            menu = menu.item(
                                PopupMenuItem::new(it.name.clone())
                                    .disabled(it.disabled)
                                    .on_click(move |_, window, cx| {
                                        let _ = w.update(cx, |this, cx| {
                                            this.apply_property_value(
                                                &key_item,
                                                val.clone(),
                                                window,
                                                cx,
                                            );
                                        });
                                    }),
                            );
                        }
                        menu
                    })
                    .into_any_element()
            }
            ObsPropertyType::Path => {
                let cur_path = current.as_str().unwrap_or("").to_string();
                let is_dir = prop.path_type == Some(obs_compat::ObsPathType::Directory);
                let key_browse = prop.name.clone();
                let key_clear = prop.name.clone();
                let weak = cx.entity().downgrade();
                let input_el = self.inputs.get(&prop.name).map(|st| {
                    div().flex_1().min_w(px(120.)).child(Input::new(st).xsmall().disabled(!prop.enabled))
                });
                h_flex()
                    .flex_1()
                    .gap_1()
                    .items_center()
                    .when_some(input_el, |row, el| row.child(el))
                    .child(
                        Button::new(SharedString::from(format!("obs-path-{}", prop.name)))
                            .outline()
                            .xsmall()
                            .icon(IconName::FolderOpen)
                            .tooltip(tr("Examinar…", "Browse…"))
                            .disabled(!prop.enabled)
                            .on_click(move |_, window, cx| {
                                let paths = cx.prompt_for_paths(PathPromptOptions {
                                    files: !is_dir,
                                    directories: is_dir,
                                    multiple: false,
                                    prompt: None,
                                });
                                let key_c = key_browse.clone();
                                let w = weak.clone();
                                window
                                    .spawn(cx, async move |cx| {
                                        let Ok(Ok(Some(list))) = paths.await else { return };
                                        let Some(p) = list.into_iter().next() else { return };
                                        let val = Value::String(p.to_string_lossy().into_owned());
                                        let _ = w.update_in(cx, |this, window, cx| {
                                            this.apply_property_value(&key_c, val, window, cx);
                                        });
                                    })
                                    .detach();
                            }),
                    )
                    .when(!cur_path.is_empty(), |row| {
                        row.child(
                            Button::new(SharedString::from(format!("obs-path-clr-{}", prop.name)))
                                .ghost()
                                .xsmall()
                                .label("×")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.apply_property_value(
                                        &key_clear,
                                        Value::String(String::new()),
                                        window,
                                        cx,
                                    );
                                })),
                        )
                    })
                    .into_any_element()
            }
            ObsPropertyType::Text | ObsPropertyType::Color | ObsPropertyType::ColorAlpha => {
                if let Some(st) = self.inputs.get(&prop.name) {
                    div()
                        .flex_1()
                        .min_w(px(120.))
                        .child(Input::new(st).xsmall().disabled(!prop.enabled))
                        .into_any_element()
                } else {
                    div().text_xs().text_color(muted).child(format_prop_value(prop, &self.settings)).into_any_element()
                }
            }
            ObsPropertyType::Button => {
                let desc = prop.description.clone();
                let key = prop.name.clone();
                Button::new(SharedString::from(format!("obs-btn-{}", prop.name)))
                    .outline()
                    .xsmall()
                    .disabled(!prop.enabled)
                    .label(desc)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.trigger_property_button(&key, window, cx);
                    }))
                    .into_any_element()
            }
            ObsPropertyType::Group => {
                let mut group = v_flex().flex_1().min_w_0().gap_1().pl_2().border_l_2().border_color(border);
                for child in &prop.group_children {
                    if child.visible {
                        group = group.child(self.render_property(child, cx));
                    }
                }
                group.into_any_element()
            }
            _ => {
                let val_str = current
                    .as_str()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| current.to_string());
                div().text_xs().text_color(muted).child(val_str).into_any_element()
            }
        };

        h_flex()
            .justify_between()
            .items_center()
            .gap_2()
            .py_0p5()
            .child(label)
            .child(control)
            .into_any_element()
    }
}

impl Render for ObsPropertiesView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = theme::current();
        if let Some(err) = &self.error {
            return v_flex()
                .child(
                    div()
                        .p_2p5()
                        .rounded(p.radius_md)
                        .bg(p.live_danger_soft)
                        .border_1()
                        .border_color(p.live_danger_border)
                        .text_xs()
                        .text_color(p.live_danger)
                        .child(trf!(
                            "Propiedades OBS no disponibles para «{}»: {err}",
                            "OBS properties unavailable for `{}`: {err}",
                            self.obs_id
                        )),
                )
                .into_any_element();
        }
        if self.properties.is_empty() {
            return v_flex()
                .child(div().text_xs().text_color(p.text_muted).child(tr(
                    "Este elemento OBS no tiene propiedades configurables.",
                    "This OBS item has no configurable properties.",
                )))
                .into_any_element();
        }
        let mut rows = Vec::new();
        for prop in &self.properties {
            if prop.visible {
                rows.push(self.render_property(prop, cx));
            }
        }
        v_flex().gap_1().children(rows).into_any_element()
    }
}

fn collect_props(props: &[ObsProperty], out: &mut Vec<ObsProperty>) {
    for p in props {
        out.push(p.clone());
        if !p.group_children.is_empty() {
            collect_props(&p.group_children, out);
        }
    }
}

fn format_prop_value(prop: &ObsProperty, settings: &Value) -> String {
    let v = settings.get(&prop.name).cloned().unwrap_or(Value::Null);
    match prop.kind {
        ObsPropertyType::Int => v.as_i64().unwrap_or(prop.int_min.unwrap_or(0)).to_string(),
        ObsPropertyType::Float => {
            let f = v.as_f64().unwrap_or(prop.float_min.unwrap_or(0.0));
            format!("{f:.2}")
        }
        ObsPropertyType::Color | ObsPropertyType::ColorAlpha => {
            format!("#{:08X}", v.as_u64().unwrap_or(0xFFFFFFFF))
        }
        _ => v.as_str().unwrap_or("").to_string(),
    }
}

fn update_key(base: &Value, key: &str, val: Value) -> Value {
    let mut map = base.as_object().cloned().unwrap_or_else(Map::new);
    map.insert(key.to_string(), val);
    Value::Object(map)
}
