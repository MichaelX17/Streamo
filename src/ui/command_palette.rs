// SPDX-License-Identifier: GPL-3.0-only
//! Floating spotlight Command Palette (`Cmd+K` / `Ctrl+K`) for rapid broadcast
//! navigation: switch scenes, toggle Studio Mode / Snap / Chat / Mic / System
//! audio, open Settings / Plugins / Recording, or apply theme presets.

use super::main_view::MainView;
use super::{AppIcon, components, settings, theme};
use crate::config::ThemeModeConfig;
use crate::i18n::tr;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::Scrollbar;
use gpui_kit::component::{Icon, IconName, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

#[derive(Clone)]
enum PaletteAction {
    SwitchScene(u64),
    ToggleStudioMode,
    ToggleSnap,
    ToggleChat,
    ToggleMicMute,
    ToggleSystemMute,
    ToggleRecord,
    OpenSettings(usize),
    OpenPlugins,
    OpenAudioFilters,
    ApplyPreset(&'static str),
    ToggleDarkLight,
}

#[derive(Clone)]
struct PaletteEntry {
    category: &'static str,
    title: String,
    subtitle: String,
    shortcut: Option<String>,
    icon: Icon,
    action: PaletteAction,
}

pub struct CommandPaletteView {
    main: WeakEntity<MainView>,
    query: Entity<InputState>,
    scroll: ScrollHandle,
    selected: usize,
    _sub: Subscription,
}

/// Opens the floating Spotlight Command Palette dialog.
pub fn open(m: &mut MainView, window: &mut Window, cx: &mut Context<MainView>) {
    if window.has_active_dialog(cx) {
        return;
    }
    let main = cx.entity().downgrade();
    let _ = m;
    let view = cx.new(|cx| CommandPaletteView::new(main, window, cx));
    let body = cx.new(|_| super::measured::Measured::new(view));
    window.open_dialog(cx, move |dialog, _, cx| {
        dialog.w(px(560.)).p_0().child(super::measured::Measured::element(&body, cx))
    });
}

impl CommandPaletteView {
    fn new(main: WeakEntity<MainView>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr("Buscar escena, acción o tema…", "Search scenes, actions, or themes…"))
        });
        let _sub = cx.subscribe_in(&query, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::Change => {
                this.selected = 0;
                this.scroll.scroll_to_item(0);
                cx.notify();
            }
            InputEvent::PressEnter { .. } => {
                this.execute_selected(window, cx);
            }
            _ => {}
        });
        let focus = query.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        Self { main, query, scroll: ScrollHandle::new(), selected: 0, _sub }
    }

    fn entries(&self, cx: &App) -> Vec<PaletteEntry> {
        let mut out = Vec::new();
        let Some(main) = self.main.upgrade() else { return out };
        let m = main.read(cx);

        // 1. Scenes
        for (ix, scene) in m.config.scenes.iter().enumerate() {
            let active = scene.id == m.config.active_scene;
            let sc = (ix < 9).then(|| super::shortcut_label(&(ix + 1).to_string()));
            out.push(PaletteEntry {
                category: tr("Escenas", "Scenes"),
                title: scene.name.clone(),
                subtitle: if active {
                    tr("Escena activa", "Active scene").to_string()
                } else {
                    tr("Cambiar a esta escena", "Switch to this scene").to_string()
                },
                shortcut: sc,
                icon: AppIcon::Layers.icon(),
                action: PaletteAction::SwitchScene(scene.id),
            });
        }

        // 2. Quick broadcast & workspace actions
        let studio_on = m.config.ui.studio_mode;
        let snap_on = m.config.ui.snap_to_edges || m.config.ui.snap_to_sources;
        let mic_muted = m.config.audio.mic_muted;
        let sys_muted = m.config.audio.system_muted;
        let recording = m.stats.recording;

        out.push(PaletteEntry {
            category: tr("Estudio", "Studio"),
            title: tr("Alternar Modo Estudio", "Toggle Studio Mode").to_string(),
            subtitle: if studio_on { tr("Activo", "Enabled") } else { tr("Inactivo", "Disabled") }.to_string(),
            shortcut: None,
            icon: AppIcon::Layers.icon(),
            action: PaletteAction::ToggleStudioMode,
        });
        out.push(PaletteEntry {
            category: tr("Estudio", "Studio"),
            title: tr("Alternar imán de bordes (Snap)", "Toggle Border Snapping (Snap)").to_string(),
            subtitle: if snap_on { tr("Activo", "Enabled") } else { tr("Inactivo", "Disabled") }.to_string(),
            shortcut: None,
            icon: AppIcon::Sparkles.icon(),
            action: PaletteAction::ToggleSnap,
        });
        out.push(PaletteEntry {
            category: tr("Estudio", "Studio"),
            title: if recording {
                tr("Detener grabación", "Stop Recording")
            } else {
                tr("Iniciar grabación", "Start Recording")
            }
            .to_string(),
            subtitle: tr("Grabación local", "Local recording").to_string(),
            shortcut: Some(super::shift_shortcut_label("R")),
            icon: AppIcon::Record.icon(),
            action: PaletteAction::ToggleRecord,
        });
        if m.has_chat_accounts() {
            out.push(PaletteEntry {
                category: tr("Estudio", "Studio"),
                title: tr("Mostrar / ocultar panel de chat", "Show / Hide Chat Panel").to_string(),
                subtitle: tr("Chat en directo e información del stream", "Live chat & stream info").to_string(),
                shortcut: None,
                icon: AppIcon::MessagesSquare.icon(),
                action: PaletteAction::ToggleChat,
            });
        }

        // 3. Audio quick toggles
        out.push(PaletteEntry {
            category: tr("Audio", "Audio"),
            title: if mic_muted {
                tr("Activar micrófono", "Unmute Microphone")
            } else {
                tr("Silenciar micrófono", "Mute Microphone")
            }
            .to_string(),
            subtitle: tr("Mezclador de audio", "Audio Mixer").to_string(),
            shortcut: None,
            icon: if mic_muted { AppIcon::MicOff.icon() } else { Icon::new(IconName::Mic) },
            action: PaletteAction::ToggleMicMute,
        });
        out.push(PaletteEntry {
            category: tr("Audio", "Audio"),
            title: if sys_muted {
                tr("Activar audio del sistema", "Unmute System Audio")
            } else {
                tr("Silenciar audio del sistema", "Mute System Audio")
            }
            .to_string(),
            subtitle: tr("Mezclador de audio", "Audio Mixer").to_string(),
            shortcut: None,
            icon: if sys_muted { AppIcon::VolumeOff.icon() } else { AppIcon::Volume.icon() },
            action: PaletteAction::ToggleSystemMute,
        });
        out.push(PaletteEntry {
            category: tr("Audio", "Audio"),
            title: tr("Abrir filtros de micrófono…", "Open Microphone Filters…").to_string(),
            subtitle: tr("Cadena DSP, RNNoise y VST", "DSP chain, RNNoise & VST").to_string(),
            shortcut: None,
            icon: Icon::new(IconName::Settings2),
            action: PaletteAction::OpenAudioFilters,
        });

        // 4. Panels & Settings
        out.push(PaletteEntry {
            category: tr("Navegación", "Navigation"),
            title: tr("Abrir Gestor de Plugins OBS", "Open OBS Plugin Manager").to_string(),
            subtitle: tr("Instalar y gestionar plugins de OBS", "Install & manage OBS plugins").to_string(),
            shortcut: None,
            icon: AppIcon::Wrench.icon(),
            action: PaletteAction::OpenPlugins,
        });
        out.push(PaletteEntry {
            category: tr("Navegación", "Navigation"),
            title: tr("Ajustes → Emisión y destinos", "Settings → Stream & Destinations").to_string(),
            subtitle: tr("Claves de emisión y cuentas", "Stream keys & accounts").to_string(),
            shortcut: Some(super::shortcut_label(",")),
            icon: Icon::new(IconName::Settings),
            action: PaletteAction::OpenSettings(0),
        });
        out.push(PaletteEntry {
            category: tr("Navegación", "Navigation"),
            title: tr("Ajustes → Apariencia y temas", "Settings → Appearance & Themes").to_string(),
            subtitle: tr("Modo oscuro/claro, presets y acentos", "Dark/Light mode, presets & accents").to_string(),
            shortcut: None,
            icon: Icon::new(IconName::Palette),
            action: PaletteAction::OpenSettings(6),
        });

        // 5. Instant theme switching
        let is_dark = m.config.ui.appearance.mode == ThemeModeConfig::Dark;
        out.push(PaletteEntry {
            category: tr("Apariencia", "Appearance"),
            title: if is_dark {
                tr("Cambiar a modo claro (Alabaster)", "Switch to Light Mode (Alabaster)")
            } else {
                tr("Cambiar a modo oscuro (Obsidian)", "Switch to Dark Mode (Obsidian)")
            }
            .to_string(),
            subtitle: tr("Cambia el tema al instante", "Instant theme switch").to_string(),
            shortcut: None,
            icon: Icon::new(IconName::Palette),
            action: PaletteAction::ToggleDarkLight,
        });
        for preset in theme::PRESETS {
            out.push(PaletteEntry {
                category: tr("Apariencia", "Appearance"),
                title: format!("{} · {}", tr("Tema", "Theme"), preset.name),
                subtitle: preset.tagline().to_string(),
                shortcut: None,
                icon: AppIcon::Sparkles.icon(),
                action: PaletteAction::ApplyPreset(preset.id),
            });
        }

        let needle = self.query.read(cx).value().trim().to_lowercase();
        if needle.is_empty() {
            return out;
        }
        out.into_iter()
            .filter(|e| {
                e.title.to_lowercase().contains(&needle)
                    || e.subtitle.to_lowercase().contains(&needle)
                    || e.category.to_lowercase().contains(&needle)
            })
            .collect()
    }

    fn run_action(&self, action: PaletteAction, window: &mut Window, cx: &mut App) {
        window.close_dialog(cx);
        let Some(main) = self.main.upgrade() else { return };
        match action {
            PaletteAction::SwitchScene(id) => {
                main.update(cx, |m, cx| m.focus_scene(id, cx));
            }
            PaletteAction::ToggleStudioMode => {
                main.update(cx, |m, cx| m.toggle_studio_mode(cx));
            }
            PaletteAction::ToggleSnap => {
                main.update(cx, |m, cx| m.toggle_snap(cx));
            }
            PaletteAction::ToggleChat => {
                main.update(cx, |m, cx| m.toggle_chat_panel(cx));
            }
            PaletteAction::ToggleMicMute => {
                main.update(cx, |m, cx| {
                    m.config.audio.mic_muted = !m.config.audio.mic_muted;
                    m.audio_changed(cx);
                });
            }
            PaletteAction::ToggleSystemMute => {
                main.update(cx, |m, cx| {
                    m.config.audio.system_muted = !m.config.audio.system_muted;
                    m.audio_changed(cx);
                });
            }
            PaletteAction::ToggleRecord => {
                main.update(cx, |m, cx| m.toggle_record(window, cx));
            }
            PaletteAction::OpenSettings(tab) => {
                main.update(cx, |m, cx| settings::open_tab(m, tab, window, cx));
            }
            PaletteAction::OpenPlugins => {
                super::plugins::open(self.main.clone(), window, cx);
            }
            PaletteAction::OpenAudioFilters => {
                main.update(cx, |m, cx| {
                    super::audio_filters::open(m, crate::config::AudioChannelTarget::Mic, window, cx);
                });
            }
            PaletteAction::ToggleDarkLight => {
                main.update(cx, |m, cx| {
                    let next = match m.config.ui.appearance.mode {
                        ThemeModeConfig::Dark => ThemeModeConfig::Light,
                        ThemeModeConfig::Light => ThemeModeConfig::Dark,
                    };
                    m.set_theme_mode(next, cx);
                });
            }
            PaletteAction::ApplyPreset(id) => {
                main.update(cx, |m, cx| m.apply_theme_preset(id, cx));
            }
        }
    }

    fn execute_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items = self.entries(cx);
        if let Some(entry) = items.get(self.selected).cloned() {
            self.run_action(entry.action, window, cx);
        }
    }
}

impl Render for CommandPaletteView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = theme::current();
        let items = self.entries(cx);
        if self.selected >= items.len() {
            self.selected = items.len().saturating_sub(1);
        }
        let selected_ix = self.selected;

        v_flex()
            .w_full()
            .max_h(px(460.))
            .rounded(p.radius_lg)
            .bg(p.surface)
            .when(p.borders_enabled, |el| el.border_1().border_color(p.border_hover))
            .shadow(components::specular_rim(&p))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                let len = this.entries(cx).len();
                match ev.keystroke.key.as_str() {
                    "down" if len > 0 => {
                        this.selected = (this.selected + 1) % len;
                        this.scroll.scroll_to_item(this.selected);
                        cx.notify();
                    }
                    "up" if len > 0 => {
                        this.selected = (this.selected + len - 1) % len;
                        this.scroll.scroll_to_item(this.selected);
                        cx.notify();
                    }
                    "escape" => {
                        window.close_dialog(cx);
                    }
                    _ => {}
                }
            }))
            .child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_2p5()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(p.divider)
                    .child(Icon::new(IconName::Search).small().text_color(p.text_muted))
                    .child(div().flex_1().min_w_0().child(Input::new(&self.query).small()))
                    .child(components::keycap("ESC")),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h(px(220.))
                    .max_h(px(360.))
                    .child(if items.is_empty() {
                        v_flex()
                            .w_full()
                            .py_8()
                            .items_center()
                            .justify_center()
                            .gap_1()
                            .child(div().text_sm().text_color(p.text_secondary).child(tr("Sin resultados", "No matching commands")))
                            .child(div().text_xs().text_color(p.text_muted).child(tr("Prueba con otra palabra clave", "Try a different keyword")))
                            .into_any_element()
                    } else {
                        v_flex()
                            .id("cmd-palette-list")
                            .size_full()
                            .max_h(px(360.))
                            .p_2()
                            .pr(px(14.))
                            .gap_0p5()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .children(items.into_iter().enumerate().map(|(ix, entry)| {
                                let is_sel = ix == selected_ix;
                                let action = entry.action.clone();
                                h_flex()
                                    .id(("cmd-row", ix))
                                    .relative()
                                    .flex_none()
                                    .h(px(38.))
                                    .pl_3()
                                    .pr_2p5()
                                    .gap_2p5()
                                    .items_center()
                                    .rounded(p.radius_md)
                                    .cursor_pointer()
                                    .when(is_sel, |el| {
                                        el.bg(p.accent_soft).child(
                                            div()
                                                .absolute()
                                                .left(px(3.))
                                                .top(px(10.))
                                                .w(px(3.))
                                                .h(px(18.))
                                                .rounded_full()
                                                .bg(p.accent),
                                        )
                                    })
                                    .when(!is_sel, |el| el.hover(move |s| s.bg(p.surface_hover)))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.run_action(action.clone(), window, cx);
                                    }))
                                    .child(entry.icon.size(px(15.)).text_color(if is_sel { p.accent_ink } else { p.text_secondary }))
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(if is_sel { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
                                                    .text_color(p.text_primary)
                                                    .truncate()
                                                    .child(entry.title),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.))
                                                    .text_color(p.text_muted)
                                                    .truncate()
                                                    .child(entry.subtitle),
                                            ),
                                    )
                                    .child(components::micro_tag(entry.category, p.text_muted, p.surface_raised))
                                    .when_some(entry.shortcut, |el, sc| el.child(components::keycap(sc)))
                            }))
                            .into_any_element()
                    })
                    .child(Scrollbar::vertical(&self.scroll)),
            )
            .child(
                h_flex()
                    .w_full()
                    .px_3()
                    .py_1p5()
                    .gap_3()
                    .items_center()
                    .border_t_1()
                    .border_color(p.divider)
                    .bg(p.bg_sidebar)
                    .rounded_b(p.radius_lg)
                    .text_size(px(11.))
                    .text_color(p.text_muted)
                    .child(h_flex().gap_1().items_center().child(components::keycap("↑↓")).child(tr("Navegar", "Navigate")))
                    .child(h_flex().gap_1().items_center().child(components::keycap("↵")).child(tr("Ejecutar", "Run")))
                    .child(div().flex_1())
                    .child(tr("Paleta de comandos", "Command Palette")),
            )
    }
}
