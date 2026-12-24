//! Modal de Rack de Filtros de Audio estilo OBS (añadir, quitar, reordenar,
//! bypass con icono de ojo, parámetros en tiempo real y medidor de reducción de ganancia).

use super::main_view::MainView;
use super::{components, palette, theme};
use crate::config::{AudioChannelTarget, AudioFilterConfig, AudioFilterKind, ExpanderPreset, SourceKind};
use crate::i18n::tr;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{DialogClose, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, IconName, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use std::path::Path;

#[derive(Clone)]
enum FilterTarget {
    Global(AudioChannelTarget),
    SceneSource { source_id: u64 },
}

pub fn open(m: &mut MainView, channel: AudioChannelTarget, window: &mut Window, cx: &mut Context<MainView>) {
    let target = FilterTarget::Global(channel);
    let title = trf!("Filtros de audio · {}", "Audio Filters · {}", channel.label());
    open_target(m, target, title, window, cx);
}

pub fn open_for_source(
    m: &mut MainView,
    source_id: u64,
    name: String,
    window: &mut Window,
    cx: &mut Context<MainView>,
) {
    let target = FilterTarget::SceneSource { source_id };
    let title = trf!("Filtros de audio · {}", "Audio Filters · {}", name);
    open_target(m, target, title, window, cx);
}

fn open_target(
    m: &mut MainView,
    target: FilterTarget,
    title: String,
    window: &mut Window,
    cx: &mut Context<MainView>,
) {
    if window.has_active_dialog(cx) {
        return;
    }
    let main = cx.entity().downgrade();
    let ticker = m.ticker.clone();
    let initial_selected = AudioFiltersView::read_filters(m, &target).first().map(|f| f.id);
    let entity = cx.new(|cx| AudioFiltersView::new(main, target, initial_selected, ticker, cx));
    let body = cx.new(|_| super::measured::Measured::new(entity));
    window.open_dialog(cx, move |dialog, _, cx| {
        dialog
            .title(title.clone())
            .w(px(740.))
            .child(super::measured::Measured::element(&body, cx))
            .footer(DialogFooter::new().child(DialogClose::new().trigger(|b: Button| b.primary().label(tr("Cerrar", "Close")))))
    });
}

struct AudioFiltersView {
    main: WeakEntity<MainView>,
    target: FilterTarget,
    selected_id: Option<u64>,
    speex_available: bool,
    vst_plugins: Vec<::platform::vst2::Vst2Info>,
    vst_param_cache: (String, Vec<String>),
    param_inputs: std::collections::HashMap<(u64, &'static str), (Entity<InputState>, f32, Subscription)>,
    obs_props: Option<(u64, Entity<super::obs_properties::ObsPropertiesView>)>,
    current_filter_id: u64,
    _sub: Subscription,
}

impl AudioFiltersView {
    fn new(
        main: WeakEntity<MainView>,
        target: FilterTarget,
        selected_id: Option<u64>,
        ticker: Entity<super::main_view::Ticker>,
        cx: &mut Context<Self>,
    ) -> Self {
        let sub = cx.observe(&ticker, |_, _, cx| cx.notify());
        cx.spawn(async move |this, cx| {
            let (plugins, speex_avail) = cx
                .background_executor()
                .spawn(async { (::platform::vst2::scan_plugins(), ::platform::speex::is_available()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.vst_plugins = plugins;
                this.speex_available = speex_avail;
                cx.notify();
            });
        })
        .detach();
        Self {
            main,
            target,
            selected_id,
            speex_available: false,
            vst_plugins: Vec::new(),
            vst_param_cache: (String::new(), Vec::new()),
            param_inputs: std::collections::HashMap::new(),
            obs_props: None,
            current_filter_id: 0,
            _sub: sub,
        }
    }

    fn open_vst_editor(&self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(err) = ::platform::vst2::open_editor_window(Path::new(path)) {
            window.push_notification(Notification::warning(err), cx);
        }
    }

    fn read_filters(m: &MainView, target: &FilterTarget) -> Vec<AudioFilterConfig> {
        match target {
            FilterTarget::Global(AudioChannelTarget::Mic) => m.config.audio.mic_filters.clone(),
            FilterTarget::Global(AudioChannelTarget::System) => m.config.audio.system_filters.clone(),
            FilterTarget::SceneSource { source_id } => m
                .config
                .active_scene()
                .sources
                .iter()
                .find(|s| s.id == *source_id)
                .and_then(|s| match &s.kind {
                    SourceKind::AudioSource(cfg) => Some(cfg.filters.clone()),
                    _ => None,
                })
                .unwrap_or_default(),
        }
    }

    fn read_telemetry(m: &MainView, target: &FilterTarget) -> crate::engine::audio_filters::FilterTelemetry {
        match target {
            FilterTarget::Global(ch) => m.engine.audio_filter_telemetry(*ch),
            FilterTarget::SceneSource { source_id } => m.engine.extra_audio_telemetry(*source_id),
        }
    }

    fn mutate(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Vec<AudioFilterConfig>)) {
        let target = self.target.clone();
        let _ = self.main.update(cx, |m, cx| match target {
            FilterTarget::Global(AudioChannelTarget::Mic) => {
                f(&mut m.config.audio.mic_filters);
                m.audio_changed(cx);
            }
            FilterTarget::Global(AudioChannelTarget::System) => {
                f(&mut m.config.audio.system_filters);
                m.audio_changed(cx);
            }
            FilterTarget::SceneSource { source_id } => {
                if let Some(SourceKind::AudioSource(cfg)) = m.source_mut(source_id).map(|s| &mut s.kind) {
                    f(&mut cfg.filters);
                    m.scene_changed(cx);
                }
            }
        });
        cx.notify();
    }

    fn add_filter(&mut self, kind: AudioFilterKind, cx: &mut Context<Self>) {
        let item = AudioFilterConfig::new(kind);
        let id = item.id;
        self.mutate(cx, |list| list.push(item));
        self.selected_id = Some(id);
        cx.notify();
    }

    fn remove_filter(&mut self, id: u64, cx: &mut Context<Self>) {
        self.mutate(cx, |list| list.retain(|f| f.id != id));
        if self.selected_id == Some(id) {
            self.selected_id = self
                .main
                .upgrade()
                .and_then(|e| Self::read_filters(e.read(cx), &self.target).first().map(|f| f.id));
        }
        cx.notify();
    }

    fn move_filter(&mut self, id: u64, delta: isize, cx: &mut Context<Self>) {
        self.mutate(cx, |list| {
            let Some(pos) = list.iter().position(|f| f.id == id) else { return };
            let target = pos as isize + delta;
            if target >= 0 && (target as usize) < list.len() {
                list.swap(pos, target as usize);
            }
        });
    }

    fn toggle_filter(&mut self, id: u64, cx: &mut Context<Self>) {
        self.mutate(cx, |list| {
            if let Some(f) = list.iter_mut().find(|x| x.id == id) {
                f.enabled = !f.enabled;
            }
        });
    }

    fn update_selected(&mut self, id: u64, cx: &mut Context<Self>, f: impl FnOnce(&mut AudioFilterKind)) {
        self.mutate(cx, |list| {
            if let Some(item) = list.iter_mut().find(|x| x.id == id) {
                f(&mut item.kind);
            }
        });
    }

    fn ensure_vst_params(&mut self, path: &str, cx: &mut Context<Self>) -> &[String] {
        if self.vst_param_cache.0 != path {
            let path_owned = path.to_string();
            self.vst_param_cache = (path_owned.clone(), Vec::new());
            if !path_owned.trim().is_empty() {
                let bg_path = path_owned.clone();
                cx.spawn(async move |this, cx| {
                    let names = cx
                        .background_executor()
                        .spawn(async move {
                            if let Ok(p) = ::platform::vst2::Vst2Plugin::load(Path::new(&bg_path), 48_000.0, 512) {
                                (0..p.num_params().min(16)).map(|i| p.param_name(i)).collect()
                            } else {
                                Vec::new()
                            }
                        })
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        if this.vst_param_cache.0 == path_owned {
                            this.vst_param_cache.1 = names;
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
        }
        &self.vst_param_cache.1
    }

    #[allow(clippy::too_many_arguments)]
    fn numeric_row(
        &mut self,
        window: &mut Window,
        id_prefix: &'static str,
        label: &'static str,
        value: f32,
        min: f32,
        max: f32,
        step: f32,
        unit: &'static str,
        on_change: impl Fn(&mut Self, f32, &mut Context<Self>) + Clone + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = (self.current_filter_id, id_prefix);
        let input_state = if let Some((st, last_val, _)) = self.param_inputs.get_mut(&key) {
            if (*last_val - value).abs() > 1e-4 {
                *last_val = value;
                let formatted = format!("{value:.1}");
                st.update(cx, |s, cx| s.set_value(formatted, window, cx));
            }
            st.clone()
        } else {
            let formatted = format!("{value:.1}");
            let st = cx.new(|cx| InputState::new(window, cx).default_value(formatted));
            let on_edit = on_change.clone();
            let sub = cx.subscribe_in(
                &st,
                window,
                move |this: &mut Self, input, ev: &InputEvent, window, cx| {
                    if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                        let raw = input.read(cx).value().trim().replace(',', ".");
                        if let Ok(parsed) = raw.parse::<f32>()
                            && parsed.is_finite()
                        {
                            let clamped = parsed.clamp(min, max);
                            if let Some((st, last_val, _)) = this.param_inputs.get_mut(&key) {
                                *last_val = clamped;
                                st.update(cx, |s, cx| s.set_value(format!("{clamped:.1}"), window, cx));
                            }
                            on_edit(this, clamped, cx);
                        } else if let Some((st, last_val, _)) = this.param_inputs.get(&key) {
                            let prev = format!("{last_val:.1}");
                            st.update(cx, |s, cx| s.set_value(prev, window, cx));
                        }
                    }
                },
            );
            self.param_inputs.insert(key, (st.clone(), value, sub));
            st
        };

        let theme = cx.theme();
        let frac = ((value - min) / (max - min).max(1e-6)).clamp(0.0, 1.0);
        let on_dec = on_change.clone();
        let on_inc = on_change;
        v_flex()
            .gap_1()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(div().text_xs().text_color(theme.foreground).child(label))
                    .child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .child(div().w(px(70.)).child(Input::new(&input_state).xsmall()))
                            .when(!unit.is_empty(), |row| {
                                row.child(div().text_xs().text_color(theme.muted_foreground).child(unit))
                            }),
                    ),
            )
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    .child(
                        Button::new((id_prefix, 1usize))
                            .xsmall()
                            .outline()
                            .label("−")
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                on_dec(this, (value - step).clamp(min, max), cx);
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .h(px(6.))
                            .rounded(px(3.))
                            .bg(theme.muted)
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(frac))
                                    .bg(palette::accent())
                                    .rounded(px(3.)),
                            ),
                    )
                    .child(
                        Button::new((id_prefix, 2usize))
                            .xsmall()
                            .outline()
                            .label("+")
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                on_inc(this, (value + step).clamp(min, max), cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn render_params(&mut self, filter: &AudioFilterConfig, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.current_filter_id = filter.id;
        let theme = cx.theme().clone();
        let id = filter.id;
        let mut rows: Vec<AnyElement> = Vec::new();

        match &filter.kind {
            AudioFilterKind::Gain { db } => {
                rows.push(self.numeric_row(
                    window,
                    "af-gain-db",
                    tr("Ganancia", "Gain"),
                    *db,
                    -30.0,
                    30.0,
                    1.0,
                    "dB",
                    move |this, v, cx| {
                        this.update_selected(id, cx, |k| {
                            if let AudioFilterKind::Gain { db } = k {
                                *db = v;
                            }
                        });
                    },
                    cx,
                ));
            }
            AudioFilterKind::InvertPolarity => {
                rows.push(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(tr(
                            "Invierte la fase de ambos canales (180°). No requiere parámetros adicionales.",
                            "Inverts the phase of both channels (180°). No additional parameters required.",
                        ))
                        .into_any_element(),
                );
            }
            AudioFilterKind::ThreeBandEq { low_db, mid_db, high_db } => {
                rows.push(self.numeric_row(
                    window,
                    "af-eq-low",
                    tr("Graves (200 Hz)", "Low (200 Hz)"),
                    *low_db,
                    -20.0,
                    20.0,
                    1.0,
                    "dB",
                    move |this, v, cx| {
                        this.update_selected(id, cx, |k| {
                            if let AudioFilterKind::ThreeBandEq { low_db, .. } = k {
                                *low_db = v;
                            }
                        });
                    },
                    cx,
                ));
                rows.push(self.numeric_row(
                    window,
                    "af-eq-mid",
                    tr("Medios (1 kHz)", "Mid (1 kHz)"),
                    *mid_db,
                    -20.0,
                    20.0,
                    1.0,
                    "dB",
                    move |this, v, cx| {
                        this.update_selected(id, cx, |k| {
                            if let AudioFilterKind::ThreeBandEq { mid_db, .. } = k {
                                *mid_db = v;
                            }
                        });
                    },
                    cx,
                ));
                rows.push(self.numeric_row(
                    window,
                    "af-eq-high",
                    tr("Agudos (4 kHz)", "High (4 kHz)"),
                    *high_db,
                    -20.0,
                    20.0,
                    1.0,
                    "dB",
                    move |this, v, cx| {
                        this.update_selected(id, cx, |k| {
                            if let AudioFilterKind::ThreeBandEq { high_db, .. } = k {
                                *high_db = v;
                            }
                        });
                    },
                    cx,
                ));
            }
            AudioFilterKind::NoiseGate {
                close_threshold_db,
                open_threshold_db,
                attack_ms,
                hold_ms,
                release_ms,
            } => {
                rows.push(self.numeric_row(
                    window,
                    "af-ng-close",
                    tr("Umbral de cierre", "Close Threshold"),
                    *close_threshold_db,
                    -96.0,
                    0.0,
                    2.0,
                    "dB",
                    move |this, v, cx| {
                        this.update_selected(id, cx, |k| {
                            if let AudioFilterKind::NoiseGate { close_threshold_db, open_threshold_db, .. } = k {
                                *close_threshold_db = v;
                                if *open_threshold_db < v {
                                    *open_threshold_db = v;
                                }
                            }
                        });
                    },
                    cx,
                ));
                rows.push(self.numeric_row(
                    window,
                    "af-ng-open",
                    tr("Umbral de apertura", "Open Threshold"),
                    *open_threshold_db,
                    -96.0,
                    0.0,
                    2.0,
                    "dB",
                    move |this, v, cx| {
                        this.update_selected(id, cx, |k| {
                            if let AudioFilterKind::NoiseGate { close_threshold_db, open_threshold_db, .. } = k {
                                *open_threshold_db = v.max(*close_threshold_db);
                            }
                        });
                    },
                    cx,
                ));
                rows.push(self.numeric_row(
                    window,
                    "af-ng-attack",
                    tr("Ataque", "Attack"),
                    *attack_ms,
                    1.0,
                    1000.0,
                    5.0,
                    "ms",
                    move |this, v, cx| {
                        this.update_selected(id, cx, |k| {
                            if let AudioFilterKind::NoiseGate { attack_ms, .. } = k {
                                *attack_ms = v;
                            }
                        });
                    },
                    cx,
                ));
                rows.push(self.numeric_row(
                    window,
                    "af-ng-hold",
                    tr("Sostenimiento", "Hold"),
                    *hold_ms,
                    0.0,
                    2000.0,
                    20.0,
                    "ms",
                    move |this, v, cx| {
                        this.update_selected(id, cx, |k| {
                            if let AudioFilterKind::NoiseGate { hold_ms, .. } = k {
                                *hold_ms = v;
                            }
                        });
                    },
                    cx,
                ));
                rows.push(self.numeric_row(
                    window,
                    "af-ng-release",
                    tr("Liberación", "Release"),
                    *release_ms,
                    1.0,
                    1000.0,
                    10.0,
                    "ms",
                    move |this, v, cx| {
                        this.update_selected(id, cx, |k| {
                            if let AudioFilterKind::NoiseGate { release_ms, .. } = k {
                                *release_ms = v;
                            }
                        });
                    },
                    cx,
                ));
            }
            AudioFilterKind::Compressor {
                ratio,
                threshold_db,
                attack_ms,
                release_ms,
                output_gain_db,
                sidechain_source,
            } => {
                rows.push(self.numeric_row(
                    window,
                    "af-cmp-ratio",
                    tr("Relación", "Ratio"),
                    *ratio,
                    1.0,
                    32.0,
                    0.5,
                    ":1",
                    move |this, v, cx| {
                        this.update_selected(id, cx, |k| {
                            if let AudioFilterKind::Compressor { ratio, .. } = k {
                                *ratio = v;
                            }
                        });
                    },
                    cx,
                ));
                rows.push(self.numeric_row(
                    window,
                    "af-cmp-thresh",
                    tr("Umbral", "Threshold"),
                    *threshold_db,
                    -60.0,
                    0.0,
                    1.0,
                    "dB",
                    move |this, v, cx| {
                        this.update_selected(id, cx, |k| {
                            if let AudioFilterKind::Compressor { threshold_db, .. } = k {
                                *threshold_db = v;
                            }
                        });
                    },
                    cx,
                ));
                rows.push(self.numeric_row(
                    window,
                    "af-cmp-attack",
                    tr("Ataque", "Attack"),
                    *attack_ms,
                    1.0,
                    500.0,
                    2.0,
                    "ms",
                    move |this, v, cx| {
                        this.update_selected(id, cx, |k| {
                            if let AudioFilterKind::Compressor { attack_ms, .. } = k {
                                *attack_ms = v;
                            }
                        });
                    },
                    cx,
                ));
                rows.push(self.numeric_row(
                    window,
                    "af-cmp-release",
                    tr("Liberación", "Release"),
                    *release_ms,
                    1.0,
                    2000.0,
                    10.0,
                    "ms",
                    move |this, v, cx| {
                        this.update_selected(id, cx, |k| {
                            if let AudioFilterKind::Compressor { release_ms, .. } = k {
                                *release_ms = v;
                            }
                        });
                    },
                    cx,
                ));
                rows.push(self.numeric_row(
                    window,
                    "af-cmp-gain",
                    tr("Ganancia de salida", "Output Gain"),
                    *output_gain_db,
                    -32.0,
                    32.0,
                    1.0,
                    "dB",
                    move |this, v, cx| {
                        this.update_selected(id, cx, |k| {
                            if let AudioFilterKind::Compressor { output_gain_db, .. } = k {
                                *output_gain_db = v;
                            }
                        });
                    },
                    cx,
                ));

                let sc_label = match sidechain_source {
                    None => tr("Ninguno", "None"),
                    Some(t) => t.label(),
                };
                let weak_self = cx.entity().downgrade();
                let sc_cur = *sidechain_source;
                rows.push(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .pt_1()
                        .child(div().text_xs().child(tr("Sidechain / Ducking", "Sidechain / Ducking")))
                        .child(
                            Button::new("af-cmp-sidechain")
                                .xsmall()
                                .outline()
                                .label(sc_label)
                                .dropdown_caret(true)
                                .dropdown_menu(move |mut menu, _, _| {
                                    for opt in [None, Some(AudioChannelTarget::Mic), Some(AudioChannelTarget::System)] {
                                        let w = weak_self.clone();
                                        let label = opt.map_or(tr("Ninguno", "None"), |t| t.label());
                                        menu = menu.item(PopupMenuItem::new(label).checked(sc_cur == opt).on_click(
                                            move |_, _, cx| {
                                                w.update(cx, |this, cx| {
                                                    this.update_selected(id, cx, |k| {
                                                        if let AudioFilterKind::Compressor { sidechain_source, .. } = k {
                                                            *sidechain_source = opt;
                                                        }
                                                    });
                                                })
                                                .ok();
                                            },
                                        ));
                                    }
                                    menu
                                }),
                        )
                        .into_any_element(),
                );
            }
            AudioFilterKind::UpwardCompressor {
                ratio,
                threshold_db,
                attack_ms,
                release_ms,
                output_gain_db,
            } => {
                rows.push(self.numeric_row(
                    window,
                    "af-ucmp-ratio",
                    tr("Relación", "Ratio"),
                    *ratio,
                    1.0,
                    32.0,
                    0.5,
                    ":1",
                    move |this, v, cx| {
                        this.update_selected(id, cx, |k| {
                            if let AudioFilterKind::UpwardCompressor { ratio, .. } = k {
                                *ratio = v;
                            }
                        });
                    },
                    cx,
                ));
                rows.push(self.numeric_row(
                    window,
                    "af-ucmp-thresh",
                    tr("Umbral", "Threshold"),
                    *threshold_db,
                    -60.0,
                    0.0,
                    1.0,
                    "dB",
                    move |this, v, cx| {
                        this.update_selected(id, cx, |k| {
                            if let AudioFilterKind::UpwardCompressor { threshold_db, .. } = k {
                                *threshold_db = v;
                            }
                        });
                    },
                    cx,
                ));
                rows.push(self.numeric_row(
                    window,
                    "af-ucmp-attack",
                    tr("Ataque", "Attack"),
                    *attack_ms,
                    1.0,
                    500.0,
                    2.0,
                    "ms",
                    move |this, v, cx| {
                        this.update_selected(id, cx, |k| {
                            if let AudioFilterKind::UpwardCompressor { attack_ms, .. } = k {
                                *attack_ms = v;
                            }
                        });
                    },
                    cx,
                ));
                rows.push(self.numeric_row(
                    window,
                    "af-ucmp-release",
                    tr("Liberación", "Release"),
                    *release_ms,
                    1.0,
                    2000.0,
                    10.0,
                    "ms",
                    move |this, v, cx| {
                        this.update_selected(id, cx, |k| {
                            if let AudioFilterKind::UpwardCompressor { release_ms, .. } = k {
                                *release_ms = v;
                            }
                        });
                    },
                    cx,
                ));
                rows.push(self.numeric_row(
                    window,
                    "af-ucmp-gain",
                    tr("Ganancia de salida", "Output Gain"),
                    *output_gain_db,
                    -32.0,
                    32.0,
                    1.0,
                    "dB",
                    move |this, v, cx| {
                        this.update_selected(id, cx, |k| {
                            if let AudioFilterKind::UpwardCompressor { output_gain_db, .. } = k {
                                *output_gain_db = v;
                            }
                        });
                    },
                    cx,
                ));
            }
            AudioFilterKind::Expander {
                preset,
                ratio,
                threshold_db,
                attack_ms,
                release_ms,
                output_gain_db,
            } => {
                let cur_preset = *preset;
                rows.push(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(div().text_xs().child(tr("Preajuste", "Preset")))
                        .child(
                            h_flex()
                                .gap_1()
                                .child(
                                    Button::new("af-exp-preset-exp")
                                        .xsmall()
                                        .when(cur_preset == ExpanderPreset::Expander, |b| b.primary())
                                        .when(cur_preset != ExpanderPreset::Expander, |b| b.outline())
                                        .label(ExpanderPreset::Expander.label())
                                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            this.update_selected(id, cx, |k| {
                                                if let AudioFilterKind::Expander { preset, ratio, .. } = k {
                                                    *preset = ExpanderPreset::Expander;
                                                    *ratio = 2.0;
                                                }
                                            });
                                        })),
                                )
                                .child(
                                    Button::new("af-exp-preset-gate")
                                        .xsmall()
                                        .when(cur_preset == ExpanderPreset::Gate, |b| b.primary())
                                        .when(cur_preset != ExpanderPreset::Gate, |b| b.outline())
                                        .label(ExpanderPreset::Gate.label())
                                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            this.update_selected(id, cx, |k| {
                                                if let AudioFilterKind::Expander { preset, ratio, .. } = k {
                                                    *preset = ExpanderPreset::Gate;
                                                    *ratio = 10.0;
                                                }
                                            });
                                        })),
                                ),
                        )
                        .into_any_element(),
                );
                rows.push(self.numeric_row(
                    window,
                    "af-exp-ratio",
                    tr("Relación", "Ratio"),
                    *ratio,
                    1.0,
                    20.0,
                    0.5,
                    ":1",
                    move |this, v, cx| {
                        this.update_selected(id, cx, |k| {
                            if let AudioFilterKind::Expander { ratio, .. } = k {
                                *ratio = v;
                            }
                        });
                    },
                    cx,
                ));
                rows.push(self.numeric_row(
                    window,
                    "af-exp-thresh",
                    tr("Umbral", "Threshold"),
                    *threshold_db,
                    -60.0,
                    0.0,
                    1.0,
                    "dB",
                    move |this, v, cx| {
                        this.update_selected(id, cx, |k| {
                            if let AudioFilterKind::Expander { threshold_db, .. } = k {
                                *threshold_db = v;
                            }
                        });
                    },
                    cx,
                ));
                rows.push(self.numeric_row(
                    window,
                    "af-exp-attack",
                    tr("Ataque", "Attack"),
                    *attack_ms,
                    1.0,
                    500.0,
                    2.0,
                    "ms",
                    move |this, v, cx| {
                        this.update_selected(id, cx, |k| {
                            if let AudioFilterKind::Expander { attack_ms, .. } = k {
                                *attack_ms = v;
                            }
                        });
                    },
                    cx,
                ));
                rows.push(self.numeric_row(
                    window,
                    "af-exp-release",
                    tr("Liberación", "Release"),
                    *release_ms,
                    1.0,
                    2000.0,
                    10.0,
                    "ms",
                    move |this, v, cx| {
                        this.update_selected(id, cx, |k| {
                            if let AudioFilterKind::Expander { release_ms, .. } = k {
                                *release_ms = v;
                            }
                        });
                    },
                    cx,
                ));
                rows.push(self.numeric_row(
                    window,
                    "af-exp-gain",
                    tr("Ganancia de salida", "Output Gain"),
                    *output_gain_db,
                    -32.0,
                    32.0,
                    1.0,
                    "dB",
                    move |this, v, cx| {
                        this.update_selected(id, cx, |k| {
                            if let AudioFilterKind::Expander { output_gain_db, .. } = k {
                                *output_gain_db = v;
                            }
                        });
                    },
                    cx,
                ));
            }
            AudioFilterKind::Limiter { threshold_db, release_ms } => {
                rows.push(self.numeric_row(
                    window,
                    "af-lim-thresh",
                    tr("Umbral", "Threshold"),
                    *threshold_db,
                    -60.0,
                    0.0,
                    1.0,
                    "dB",
                    move |this, v, cx| {
                        this.update_selected(id, cx, |k| {
                            if let AudioFilterKind::Limiter { threshold_db, .. } = k {
                                *threshold_db = v;
                            }
                        });
                    },
                    cx,
                ));
                rows.push(self.numeric_row(
                    window,
                    "af-lim-release",
                    tr("Liberación", "Release"),
                    *release_ms,
                    1.0,
                    1000.0,
                    10.0,
                    "ms",
                    move |this, v, cx| {
                        this.update_selected(id, cx, |k| {
                            if let AudioFilterKind::Limiter { release_ms, .. } = k {
                                *release_ms = v;
                            }
                        });
                    },
                    cx,
                ));
            }
            AudioFilterKind::NoiseSuppressionRnnoise => {
                rows.push(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(tr(
                            "RNNoise (red neuronal pura en Rust, 48 kHz nativo). Elimina ruido de fondo de alta calidad sin configuración manual.",
                            "RNNoise (pure-Rust neural network, native 48 kHz). High-quality background noise suppression with zero manual tuning.",
                        ))
                        .into_any_element(),
                );
            }
            AudioFilterKind::NoiseSuppressionSpeex { suppression_db } => {
                let avail = self.speex_available;
                rows.push(
                    div()
                        .text_xs()
                        .text_color(if avail { palette::ok() } else { palette::warn() })
                        .child(if avail {
                            tr("libspeexdsp detectada y activa.", "libspeexdsp detected and active.")
                        } else {
                            tr(
                                "libspeexdsp no está instalada en el sistema (modo bypass). Instala el paquete `speexdsp` o usa RNNoise.",
                                "libspeexdsp is not installed on this system (bypass mode). Install `speexdsp` or use RNNoise.",
                            )
                        })
                        .into_any_element(),
                );
                rows.push(self.numeric_row(
                    window,
                    "af-speex-db",
                    tr("Nivel de supresión", "Suppression Level"),
                    *suppression_db as f32,
                    -60.0,
                    0.0,
                    5.0,
                    "dB",
                    move |this, v, cx| {
                        this.update_selected(id, cx, |k| {
                            if let AudioFilterKind::NoiseSuppressionSpeex { suppression_db } = k {
                                *suppression_db = v.round() as i32;
                            }
                        });
                    },
                    cx,
                ));
            }
            AudioFilterKind::Vst2 { path, params, .. } => {
                let cur_path = path.clone();
                let cur_params = params.clone();
                let vst_list = self.vst_plugins.clone();
                let weak_self = cx.entity().downgrade();
                let label = if cur_path.is_empty() {
                    tr("Seleccionar plug-in VST 2.x…", "Select VST 2.x plug-in…").to_string()
                } else {
                    Path::new(&cur_path)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| cur_path.clone())
                };
                rows.push(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .child(
                            Button::new("af-vst2-select")
                                .xsmall()
                                .outline()
                                .flex_1()
                                .label(label)
                                .dropdown_caret(true)
                                .dropdown_menu(move |mut menu, _, _| {
                                    if vst_list.is_empty() {
                                        menu = menu.label(tr("No se hallaron plugins VST2 en rutas estándar", "No VST2 plugins found in standard paths"));
                                    } else {
                                        for info in &vst_list {
                                            let w = weak_self.clone();
                                            let p_str = info.path.to_string_lossy().into_owned();
                                            let checked = p_str == cur_path;
                                            menu = menu.item(PopupMenuItem::new(info.name.clone()).checked(checked).on_click(
                                                move |_, _, cx| {
                                                    let p = p_str.clone();
                                                    w.update(cx, |this, cx| {
                                                        this.update_selected(id, cx, |k| {
                                                            if let AudioFilterKind::Vst2 { path, params, .. } = k {
                                                                *path = p;
                                                                params.clear();
                                                            }
                                                        });
                                                    })
                                                    .ok();
                                                },
                                            ));
                                        }
                                    }
                                    menu
                                }),
                        )
                        .child(
                            Button::new("af-vst2-browse")
                                .xsmall()
                                .outline()
                                .label(tr("Explorar…", "Browse…"))
                                .on_click(cx.listener(move |_, _: &ClickEvent, window, cx| {
                                    let recv = cx.prompt_for_paths(PathPromptOptions {
                                        files: true,
                                        directories: false,
                                        multiple: false,
                                        prompt: Some(tr("Seleccionar plug-in VST 2.x", "Select VST 2.x plug-in").into()),
                                    });
                                    cx.spawn_in(window, async move |this, cx| {
                                        let Ok(Ok(Some(mut list))) = recv.await else { return };
                                        let Some(p) = list.pop() else { return };
                                        let p_str = p.to_string_lossy().into_owned();
                                        let _ = this.update(cx, |this, cx| {
                                            this.update_selected(id, cx, |k| {
                                                if let AudioFilterKind::Vst2 { path, params, .. } = k {
                                                    *path = p_str;
                                                    params.clear();
                                                }
                                            });
                                        });
                                    })
                                    .detach();
                                })),
                        )
                        .into_any_element(),
                );

                if !path.trim().is_empty() {
                    let open_path = path.clone();
                    rows.push(
                        Button::new("af-vst2-open-ui")
                            .xsmall()
                            .outline()
                            .label(tr("Abrir interfaz del plug-in", "Open Plug-in Interface"))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_vst_editor(&open_path, window, cx);
                            }))
                            .into_any_element(),
                    );

                    let param_names: Vec<String> = self.ensure_vst_params(path, cx).to_vec();
                    for (idx, pname) in param_names.into_iter().enumerate() {
                        let cur_val = cur_params.get(idx).copied().unwrap_or(0.5);
                        let theme = cx.theme();
                        rows.push(
                            h_flex()
                                .id(("af-vst2-p", idx))
                                .gap_1p5()
                                .items_center()
                                .child(div().w(px(120.)).text_xs().truncate().child(pname))
                                .child(
                                    Button::new(("af-vst2-dec", idx))
                                        .xsmall()
                                        .outline()
                                        .label("−")
                                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            let next = (cur_val - 0.05).clamp(0.0, 1.0);
                                            this.update_selected(id, cx, |k| {
                                                if let AudioFilterKind::Vst2 { params, .. } = k {
                                                    if params.len() <= idx {
                                                        params.resize(idx + 1, 0.5);
                                                    }
                                                    params[idx] = next;
                                                }
                                            });
                                        })),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .h(px(6.))
                                        .rounded(px(3.))
                                        .bg(theme.muted)
                                        .overflow_hidden()
                                        .child(div().h_full().w(relative(cur_val)).bg(palette::accent())),
                                )
                                .child(
                                    Button::new(("af-vst2-inc", idx))
                                        .xsmall()
                                        .outline()
                                        .label("+")
                                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            let next = (cur_val + 0.05).clamp(0.0, 1.0);
                                            this.update_selected(id, cx, |k| {
                                                if let AudioFilterKind::Vst2 { params, .. } = k {
                                                    if params.len() <= idx {
                                                        params.resize(idx + 1, 0.5);
                                                    }
                                                    params[idx] = next;
                                                }
                                            });
                                        })),
                                )
                                .child(
                                    div()
                                        .w(px(36.))
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(format!("{:.0}%", cur_val * 100.0)),
                                )
                                .into_any_element(),
                        );
                    }
                }
            }
            AudioFilterKind::ObsPlugin { obs_id, settings_json, .. } => {
                let needs_new = self.obs_props.as_ref().is_none_or(|(fid, _)| *fid != id);
                if needs_new {
                    let val: serde_json::Value =
                        serde_json::from_str(settings_json).unwrap_or_else(|_| serde_json::json!({}));
                    let weak_self = cx.entity().downgrade();
                    let cb: super::obs_properties::OnObsSettingsChange =
                        std::rc::Rc::new(move |new_val, _, cx| {
                            let json_str = serde_json::to_string(&new_val).unwrap_or_else(|_| "{}".into());
                            let _ = weak_self.update(cx, |this, cx| {
                                this.update_selected(id, cx, |k| {
                                    if let AudioFilterKind::ObsPlugin { settings_json, .. } = k {
                                        *settings_json = json_str;
                                    }
                                });
                            });
                        });
                    let obs_id_s = obs_id.clone();
                    let view = cx.new(|cx| {
                        super::obs_properties::ObsPropertiesView::new(obs_id_s, val, cb, window, cx)
                    });
                    self.obs_props = Some((id, view));
                }
                if let Some((_, view)) = &self.obs_props {
                    rows.push(view.clone().into_any_element());
                }
            }
        }

        v_flex().gap_2p5().children(rows).into_any_element()
    }
}

impl Render for AudioFiltersView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (filters, telemetry) = match self.main.upgrade() {
            Some(e) => {
                let m = e.read(cx);
                (
                    Self::read_filters(m, &self.target),
                    Self::read_telemetry(m, &self.target),
                )
            }
            None => (Vec::new(), Default::default()),
        };

        if self.selected_id.is_none_or(|id| !filters.iter().any(|f| f.id == id)) {
            self.selected_id = filters.first().map(|f| f.id);
        }
        let selected = self.selected_id.and_then(|id| filters.iter().find(|f| f.id == id).cloned());

        let peak_frac = telemetry.output_peak.clamp(0.0, 1.0);
        let gr_db = telemetry.gain_reduction_db;
        let gr_frac = (-gr_db / 30.0).clamp(0.0, 1.0);

        let weak_add = cx.entity().downgrade();
        let add_btn = Button::new("af-add-filter")
            .xsmall()
            .primary()
            .icon(IconName::Plus)
            .label(tr("Añadir filtro", "Add Filter"))
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                for preset in AudioFilterKind::presets() {
                    let w = weak_add.clone();
                    let label = preset.label();
                    menu = menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                        let k = preset.clone();
                        w.update(cx, |this, cx| this.add_filter(k, cx)).ok();
                    }));
                }
                let obs_af = crate::plugins::PluginManager::try_global()
                    .or_else(|| crate::plugins::PluginManager::has_enabled_plugins_on_disk().then(crate::plugins::PluginManager::global))
                    .map(|mgr| mgr.registered_items(obs_compat::ObsItemKind::AudioFilter))
                    .unwrap_or_default();
                if !obs_af.is_empty() {
                    menu = menu.separator();
                    for (plugin_id, reg) in obs_af {
                        let w = weak_add.clone();
                        let kind = AudioFilterKind::ObsPlugin {
                            obs_id: reg.id,
                            plugin_id,
                            display_name: reg.display_name.clone(),
                            settings_json: "{}".into(),
                        };
                        menu = menu.item(PopupMenuItem::new(reg.display_name).on_click(move |_, _, cx| {
                            let k = kind.clone();
                            w.update(cx, |this, cx| this.add_filter(k, cx)).ok();
                        }));
                    }
                }
                menu
            });

        let p = theme::current();
        let list_len = filters.len();
        let list_rows = filters.iter().enumerate().map(|(ix, item)| {
            let id = item.id;
            let is_sel = self.selected_id == Some(id);
            let enabled = item.enabled;
            h_flex()
                .id(("af-row", ix))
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
                    this.selected_id = Some(id);
                    cx.notify();
                }))
                .child(
                    Button::new(("af-eye", ix))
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
                    Button::new(("af-up", ix))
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
                    Button::new(("af-down", ix))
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
                    Button::new(("af-del", ix))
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
            .w(px(270.))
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
                            .child(tr("Sin filtros activos. Pulsa «Añadir filtro».", "No filters yet. Click “Add Filter”."))
                            .into_any_element()
                    } else {
                        v_flex().gap_0p5().children(list_rows).into_any_element()
                    }),
            );

        let right_body = match selected {
            Some(ref f) => v_flex()
                .gap_3()
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .pb_2()
                        .border_b_1()
                        .border_color(p.divider)
                        .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(p.text_primary).child(f.kind.label()))
                        .child(components::micro_tag(
                            if f.enabled { tr("ACTIVO", "ACTIVE") } else { tr("OMITIDO", "BYPASSED") },
                            if f.enabled { p.ok_success } else { p.text_muted },
                            if f.enabled { p.ok_success_soft } else { p.surface_raised },
                        )),
                )
                .child(self.render_params(f, window, cx))
                .into_any_element(),
            None => div()
                .py_8()
                .text_center()
                .text_xs()
                .text_color(p.text_muted)
                .child(tr("Selecciona un filtro para ajustar sus parámetros.", "Select a filter to adjust its parameters."))
                .into_any_element(),
        };

        let right_pane = components::bento_card()
            .flex_1()
            .min_w_0()
            .h(px(380.))
            .p_3p5()
            .pr(px(14.))
            .overflow_y_scrollbar()
            .child(right_body);

        let meter_bar = components::inset_tile()
            .flex_row()
            .gap_4()
            .px_3()
            .py_2()
            .items_center()
            .child(
                h_flex()
                    .flex_1()
                    .gap_2()
                    .items_center()
                    .child(components::section_caption(tr("Nivel", "Level")))
                    .child(
                        div()
                            .flex_1()
                            .h(px(6.))
                            .rounded_full()
                            .bg(p.bg_void)
                            .overflow_hidden()
                            .child(div().h_full().w(relative(peak_frac)).rounded_full().bg(p.ok_success)),
                    ),
            )
            .child(components::v_divider(14.))
            .child(
                h_flex()
                    .flex_1()
                    .gap_2()
                    .items_center()
                    .child(components::section_caption(tr("Reducción (GR)", "Gain Reduction")))
                    .child(
                        div()
                            .flex_1()
                            .h(px(6.))
                            .rounded_full()
                            .bg(p.bg_void)
                            .overflow_hidden()
                            .child(div().h_full().w(relative(gr_frac)).rounded_full().bg(p.warn_caution)),
                    )
                    .child(
                        div()
                            .w(px(54.))
                            .text_right()
                            .text_xs()
                            .font_features(super::tabular_figures())
                            .text_color(p.text_secondary)
                            .child(format!("{gr_db:.1} dB")),
                    ),
            );

        v_flex()
            .gap_3()
            .child(meter_bar)
            .child(h_flex().gap_3().child(left_pane).child(right_pane))
    }
}
