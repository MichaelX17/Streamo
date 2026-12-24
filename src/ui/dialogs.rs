//! Diálogos: añadir fuente, selector de pantalla/ventana/cámara, propiedades y renombrar.

use super::main_view::{Devices, MainView};
use super::{AppIcon, palette, parse_hex_color};
#[cfg(target_os = "linux")]
use crate::config::{AudioSourceKind, CameraBackendConfig, CameraFormatConfig};
use crate::config::{
    AudioSourceConfig, BROWSER_FPS, BrowserSource, COUNTDOWN_MAX_SECS, CameraSettings, ChatBackground, ChatFeed,
    ChatPlatforms, ChatPreset, Countdown, CountdownFont, CountdownFormat, CountdownState, CountdownWeight, Crop,
    Effects, Mask, MediaOptions, Platform, SlideShowConfig, SlideTransition, SlideVisibilityBehavior, SourceKind,
    TextAlignConfig, TextStyle, TwitchAlertStyle, now_ms,
};
use crate::engine::devices::{self, DeviceInfo, DisplayInfo};
use crate::i18n::tr;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::{DialogAction, DialogClose, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

#[derive(Clone, PartialEq)]
pub enum NewSource {
    Display,
    Window,
    Camera,
    #[cfg(target_os = "linux")]
    CameraPipeWire,
    #[cfg(target_os = "linux")]
    AudioSource(AudioSourceKind),
    Image,
    ImageSlideShow,
    Video,
    Text,
    Scene,
    Color,
    Countdown,
    ChatFeed,
    Chat,
    Browser,
    TwitchAlerts,
    ObsPlugin {
        obs_id: String,
        plugin_id: String,
        display_name: String,
    },
}

/// Una opción del selector: título, detalle y la fuente que crearía.
#[derive(Clone)]
struct Choice {
    title: String,
    detail: String,
    name: String,
    kind: SourceKind,
}

pub fn add_source(m: &mut MainView, kind: NewSource, window: &mut Window, cx: &mut Context<MainView>) {
    match kind {
        NewSource::Text => {
            let text = SourceKind::Text { text: tr("Texto", "Text").into(), size: 96., rgb: 0xFFFFFF };
            let id = m.add_source(tr("Texto", "Text").into(), text, cx);
            edit_source(m, id, window, cx);
        }
        NewSource::Color => {
            let id = m.add_source("Color".into(), SourceKind::Color { rgb: 0x7C6CFF }, cx);
            edit_source(m, id, window, cx);
        }
        NewSource::Countdown => {
            let id = m.add_source(tr("Cuenta atrás", "Countdown").into(), SourceKind::Countdown(Countdown::default()), cx);
            // La caja pasa de la estimación al tamaño real del texto, centrada.
            m.countdown_actual_size(id, cx);
            edit_source(m, id, window, cx);
        }
        NewSource::ChatFeed => {
            let id = m.add_source("Chat".into(), SourceKind::ChatFeed(ChatFeed::default()), cx);
            edit_source(m, id, window, cx);
        }
        NewSource::TwitchAlerts => {
            let kind = SourceKind::TwitchAlerts(TwitchAlertStyle::default());
            let id = m.add_source(tr("Alertas de Twitch", "Twitch alerts").into(), kind, cx);
            edit_source(m, id, window, cx);
        }
        // Se ve al elegir un mensaje en el panel de chat.
        NewSource::Chat => {
            m.add_source(tr("Chat individual", "Chat message").into(), SourceKind::Chat(Default::default()), cx);
        }
        NewSource::Browser => {
            // La página, del tamaño del lienzo que se edita.
            let (width, height) = m.canvas();
            let browser = BrowserSource { width, height, ..BrowserSource::default() };
            let id = m.add_source(tr("Navegador", "Browser").into(), SourceKind::Browser(browser), cx);
            edit_source(m, id, window, cx);
        }
        #[cfg(target_os = "linux")]
        NewSource::CameraPipeWire => {
            let id = m.add_source(
                tr("Cámara (PipeWire BETA)", "Camera (PipeWire BETA)").into(),
                SourceKind::Camera { device_id: "pipewire:camera".into() },
                cx,
            );
            if let Some(src) = m.source_mut(id) {
                src.camera_settings.backend = CameraBackendConfig::PipeWire;
                m.scene_changed(cx);
            }
            edit_source(m, id, window, cx);
        }
        #[cfg(target_os = "linux")]
        NewSource::AudioSource(backend) => {
            let load = cx.background_spawn(async move {
                ::platform::audio_sources::list_audio_source_devices(backend.to_platform())
            });
            cx.spawn_in(window, async move |this, cx| {
                let devices = load.await;
                this.update_in(cx, |m, window, cx| {
                    let (dev_id, dev_label) = devices
                        .first()
                        .map(|d| (d.id.clone(), d.name.clone()))
                        .unwrap_or_else(|| ("default".into(), backend.label().into()));
                    let cfg = AudioSourceConfig {
                        backend,
                        device_id: dev_id,
                        device_label: dev_label.clone(),
                        ..AudioSourceConfig::default()
                    };
                    let id = m.add_source(backend.label().into(), SourceKind::AudioSource(cfg), cx);
                    edit_source(m, id, window, cx);
                })
                .ok();
            })
            .detach();
        }
        NewSource::ImageSlideShow => {
            let id = m.add_source(
                tr("Presentación de imágenes", "Image Slide Show").into(),
                SourceKind::ImageSlideShow(SlideShowConfig::default()),
                cx,
            );
            edit_source(m, id, window, cx);
        }
        NewSource::ObsPlugin { obs_id, plugin_id, display_name } => {
            let cfg = crate::config::ObsPluginSourceConfig {
                obs_id,
                plugin_id,
                display_name: display_name.clone(),
                settings_json: "{}".into(),
            };
            let id = m.add_source(display_name, SourceKind::ObsPlugin(cfg), cx);
            edit_source(m, id, window, cx);
        }
        NewSource::Scene => {
            let active_id = m.config.active_scene().id;
            let Some(other) = m.config.scenes.iter().find(|s| s.id != active_id) else {
                window.push_notification(
                    Notification::info(tr(
                        "Crea al menos otra escena para poder anidarla aquí.",
                        "Create at least one other scene before adding a Nested Scene.",
                    )),
                    cx,
                );
                return;
            };
            let (target_id, target_name) = (other.id, other.name.clone());
            let id = m.add_source(target_name, SourceKind::Scene { scene_id: target_id }, cx);
            edit_source(m, id, window, cx);
        }
        NewSource::Image => {
            let paths = cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some(tr("Añadir imagen", "Add image").into()),
            });
            cx.spawn(async move |this, cx| {
                let Ok(Ok(Some(paths))) = paths.await else { return };
                let Some(path) = paths.into_iter().next() else { return };
                let name = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or(tr("Imagen", "Image").into());
                let kind = SourceKind::Image { path: path.to_string_lossy().to_string() };
                this.update(cx, |m, cx| {
                    m.add_source(name, kind, cx);
                })
                .ok();
            })
            .detach();
        }
        NewSource::Video => {
            let paths = cx.prompt_for_paths(PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some(tr("Añadir vídeo", "Add video").into()),
            });
            cx.spawn_in(window, async move |this, cx| {
                let Ok(Ok(Some(paths))) = paths.await else { return };
                let Some(path) = paths.into_iter().next() else { return };
                this.update_in(cx, |m, window, cx| {
                    if !is_supported_video(&path) {
                        window.push_notification(
                            Notification::warning(if cfg!(target_os = "macos") {
                                tr(
                                    "macOS sólo reproduce MP4, MOV y M4V. Convierte el archivo a uno de esos formatos.",
                                    "macOS only plays MP4, MOV and M4V. Convert the file to one of those formats.",
                                )
                            } else {
                                tr(
                                    "Formato multimedia no compatible.",
                                    "Unsupported media format.",
                                )
                            })
                            .title(tr("Formato de vídeo no compatible", "Unsupported video format")),
                            cx,
                        );
                        return;
                    }
                    let name = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or(tr("Vídeo", "Video").into());
                    let kind = SourceKind::Video { path: path.to_string_lossy().to_string(), looping: true, muted: false };
                    m.add_source(name, kind, cx);
                })
                .ok();
            })
            .detach();
        }
        NewSource::Display | NewSource::Window | NewSource::Camera => {
            if kind != NewSource::Camera && !devices::screen_permission() {
                devices::request_screen_permission();
                window.push_notification(
                    Notification::warning(tr(
                        "Activa Streamo en Ajustes del Sistema → Privacidad y seguridad → Grabación de pantalla y audio del sistema, y vuelve a abrir la app.",
                        "Turn on Streamo in System Settings → Privacy & Security → Screen & System Audio Recording, then reopen the app.",
                    ))
                    .title(tr("Falta el permiso de grabación de pantalla", "Screen recording permission missing"))
                    .autohide(false),
                    cx,
                );
                return;
            }
            if m.enumerating_devices {
                return;
            }
            m.enumerating_devices = true;
            // La enumeración puede tardar: se hace fuera del hilo de UI.
            let kind_bg = kind.clone();
            let load = cx.background_spawn(async move { Devices::load(kind_bg) });
            cx.spawn_in(window, async move |this, cx| {
                let found = load.await;
                this.update_in(cx, |m, window, cx| {
                    m.enumerating_devices = false;
                    pick_device(m, kind, found, window, cx);
                })
                .ok();
            })
            .detach();
        }
    }
}

/// Contenedores de vídeo y audio soportados (FFmpeg en Linux/Windows, AVFoundation en macOS).
fn is_supported_video(path: &std::path::Path) -> bool {
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if cfg!(target_os = "macos") {
        matches!(
            ext.as_str(),
            "mp4" | "m4v" | "mov" | "qt" | "3gp" | "3g2" | "mp3" | "m4a" | "wav" | "aiff" | "aif" | "aac" | "caf" | "flac"
        )
    } else {
        matches!(
            ext.as_str(),
            // Vídeo
            "mp4" | "m4v" | "mov" | "qt" | "mkv" | "webm" | "avi" | "flv" | "ts" | "m2ts" | "mts"
                | "mpg" | "mpeg" | "wmv" | "ogv" | "3gp" | "3g2" | "gif" | "vob" | "asf" | "mxf"
                | "rmvb" | "divx" | "f4v" | "m3u8"
                // Audio
                | "mp3" | "wav" | "flac" | "ogg" | "oga" | "opus" | "aac" | "m4a" | "wma"
                | "aiff" | "aif" | "ac3" | "dts" | "mka" | "wv" | "ape" | "amr" | "caf"
        )
    }
}

/// Una pantalla tal y como se ofrece para elegirla.
#[derive(Clone, Debug, PartialEq)]
struct ScreenOption {
    id: u32,
    uuid: Option<String>,
    title: String,
    detail: String,
}

impl ScreenOption {
    /// Es la pantalla de una fuente: por su UUID si lo tiene (el id cambia al
    /// apagarse y volver) y, si no, por su id.
    fn is(&self, display_id: u32, uuid: Option<&str>) -> bool {
        match (uuid, &self.uuid) {
            (Some(wanted), Some(mine)) => wanted.eq_ignore_ascii_case(mine),
            _ => self.id == display_id,
        }
    }
}

/// Pantallas con el nombre que les da macOS. Llamar en el hilo de UI.
fn screen_options(displays: &[DisplayInfo]) -> Vec<ScreenOption> {
    label_screens(displays, &devices::display_names(), devices::main_display_id())
}

/// Sin nombre conocido se numeran; dos monitores del mismo modelo se distinguen por número.
fn label_screens(displays: &[DisplayInfo], names: &HashMap<u32, String>, main: u32) -> Vec<ScreenOption> {
    let titles: Vec<String> = displays
        .iter()
        .enumerate()
        .map(|(ix, d)| names.get(&d.id).cloned().unwrap_or_else(|| trf!("Pantalla {}", "Screen {}", ix + 1)))
        .collect();
    displays
        .iter()
        .enumerate()
        .map(|(ix, d)| {
            let title = &titles[ix];
            let title = if titles.iter().filter(|t| *t == title).count() > 1 {
                let n = titles[..ix].iter().filter(|t| *t == title).count() + 1;
                format!("{title} ({n})")
            } else {
                title.clone()
            };
            let (w, h) = (d.width, d.height);
            let detail = if d.id == main {
                trf!("{w}×{h} puntos · principal", "{w}×{h} points · main")
            } else {
                trf!("{w}×{h} puntos", "{w}×{h} points")
            };
            let uuid = (!d.uuid.is_empty()).then(|| d.uuid.clone());
            ScreenOption { id: d.id, uuid, title, detail }
        })
        .collect()
}

fn next_portal_window_id() -> u32 {
    use std::sync::atomic::{AtomicU32, Ordering};
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1, |d| (d.as_secs() as u32) ^ (d.subsec_nanos() >> 12));
    0x8000_0000 | ((seed.wrapping_add(n)) & 0x7FFF_FFFF).max(1)
}

fn pick_device(m: &mut MainView, kind: NewSource, found: Devices, window: &mut Window, cx: &mut Context<MainView>) {
    // En Linux Wayland, X11/XWayland sólo ve aplicaciones XWayland (p. ej. Steam).
    // Abrimos directamente una fuente de ventana con ID único para que XDG Desktop Portal
    // muestre el selector nativo de ventanas de Wayland.
    if kind == NewSource::Window && devices::uses_portal_window_picker() {
        let title = tr("Ventana (Portal Wayland)", "Window (Wayland Portal)").to_string();
        let window_id = next_portal_window_id();
        let id = m.add_source(
            title.clone(),
            SourceKind::Window { window_id, title, restore_token: None },
            cx,
        );
        m.fit_to_canvas(id, cx);
        return;
    }

    let (title, empty, choices): (&'static str, &'static str, Vec<Choice>) = match kind {
        NewSource::Display => (
            tr("Captura de pantalla", "Screen capture"),
            tr("No se encontró ninguna pantalla activa.", "No active screen found."),
            screen_options(&found.shareable.displays)
                .into_iter()
                .map(|d| Choice {
                    name: d.title.clone(),
                    title: d.title,
                    detail: d.detail,
                    kind: SourceKind::Display { display_id: d.id, show_cursor: true, uuid: d.uuid, restore_token: None },
                })
                .collect(),
        ),
        NewSource::Window => (
            tr("Captura de ventana", "Window capture"),
            tr("No hay ventanas disponibles para capturar.", "No windows available to capture."),
            found
                .shareable
                .windows
                .iter()
                .map(|w| Choice {
                    title: w.title.clone(),
                    detail: format!("{} · {}×{}", w.app, w.width, w.height),
                    name: format!("{} — {}", w.app, w.title),
                    kind: SourceKind::Window { window_id: w.id, title: w.title.clone(), restore_token: None },
                })
                .collect(),
        ),
        _ => (
            tr("Cámara", "Camera"),
            tr("No se encontró ninguna cámara.", "No camera found."),
            found
                .cameras
                .iter()
                .map(|c| Choice {
                    title: c.name.clone(),
                    detail: tr("Dispositivo de vídeo", "Video device").into(),
                    name: c.name.clone(),
                    kind: SourceKind::Camera { device_id: c.id.clone() },
                })
                .collect(),
        ),
    };
    // Con una sola opción no hace falta preguntar.
    if kind == NewSource::Display && choices.len() == 1 {
        let Some(choice) = choices.into_iter().next() else { return };
        let id = m.add_source(choice.name, choice.kind, cx);
        m.fit_to_canvas(id, cx);
        return;
    }
    let main = cx.entity().downgrade();
    let kind_icon = match kind {
        NewSource::Display => AppIcon::Monitor,
        NewSource::Window => AppIcon::Window,
        _ => AppIcon::Camera,
    };
    window.open_dialog(cx, move |dialog, _, _cx| {
        let p = super::theme::current();
        let rows = choices.iter().enumerate().map(|(ix, choice)| {
            let (main, choice2) = (main.clone(), choice.clone());
            h_flex()
                .id(("choice", ix))
                .w_full()
                .gap_3()
                .px_3()
                .py_2p5()
                .items_center()
                .rounded(p.radius_md)
                .bg(p.surface_raised)
                .border_1()
                .border_color(p.border)
                .cursor_pointer()
                .hover(move |s| s.bg(p.surface_hover).border_color(p.border_hover))
                .on_click(move |_, window, cx| {
                    let choice = choice2.clone();
                    main.update(cx, |m, cx| {
                        let fit = !matches!(choice.kind, SourceKind::Camera { .. });
                        let id = m.add_source(choice.name, choice.kind, cx);
                        if fit {
                            m.fit_to_canvas(id, cx);
                        }
                    })
                    .ok();
                    window.close_dialog(cx);
                })
                .child(
                    h_flex()
                        .size(px(32.))
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(p.accent_soft)
                        .border_1()
                        .border_color(p.accent_border)
                        .text_color(p.accent_ink)
                        .child(kind_icon.icon().small()),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_primary)
                                .truncate()
                                .child(choice.title.clone()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(p.text_secondary)
                                .truncate()
                                .child(choice.detail.clone()),
                        ),
                )
        });
        let card = super::components::bento_card()
            .child(super::components::card_header(
                tr("Dispositivos disponibles", "Available Sources"),
                super::components::micro_tag(
                    choices.len().to_string(),
                    p.text_secondary,
                    p.surface_raised,
                ),
            ))
            .child(
                v_flex()
                    .max_h(px(400.))
                    .p_2p5()
                    .gap_1p5()
                    .pr(px(14.))
                    .overflow_y_scrollbar()
                    .when(choices.is_empty(), |el| {
                        el.child(
                            super::components::inset_tile()
                                .p_4()
                                .child(div().text_sm().text_color(p.text_secondary).child(empty)),
                        )
                    })
                    .children(rows),
            );
        dialog
            .title(title)
            .w(px(540.))
            .child(card)
            .footer(DialogFooter::new().child(DialogClose::new().trigger(|b: Button| b.label(tr("Cancelar", "Cancel")))))
    });
}

pub fn rename_scene(m: &mut MainView, window: &mut Window, cx: &mut Context<MainView>) {
    let scene_id = m.config.active_scene().id;
    let current = m.config.active_scene().name.clone();
    let input = cx.new(|cx| InputState::new(window, cx).default_value(current).placeholder(tr("Nombre de la escena", "Scene name")));
    let main = cx.entity().downgrade();
    input.update(cx, |state, cx| state.focus(window, cx));
    window.open_dialog(cx, move |dialog, _, _| {
        let (input2, main) = (input.clone(), main.clone());
        dialog
            .title(tr("Renombrar escena", "Rename scene"))
            .w(px(420.))
            .child(Input::new(&input))
            .footer(
                DialogFooter::new()
                    .child(DialogClose::new().trigger(|b: Button| b.label(tr("Cancelar", "Cancel"))))
                    .child(DialogAction::new().child(Button::new("rename-ok").primary().label(tr("Renombrar", "Rename")))),
            )
            .on_ok(move |_, _, cx| {
                let name = input2.read(cx).value().to_string();
                main.update(cx, |m, cx| m.rename_scene_by_id(scene_id, name, cx)).ok();
                true
            })
    });
}

/// Colores predefinidos estilo OBS para etiquetar escenas.
const SCENE_COLOR_PRESETS: [u32; 9] = [
    0xE53935, // Rojo
    0xFB8C00, // Naranja
    0xFDD835, // Amarillo
    0x43A047, // Verde
    0x00ACC1, // Turquesa
    0x1E88E5, // Azul
    0x8E24AA, // Morado
    0xD81B60, // Rosa
    0x78909C, // Gris
];

fn parse_hex_rgb(text: &str) -> Option<u32> {
    let trimmed = text.trim().trim_start_matches('#');
    if trimmed.len() != 6 {
        return None;
    }
    u32::from_str_radix(trimmed, 16).ok()
}

pub fn set_scene_color(m: &mut MainView, scene_id: u64, window: &mut Window, cx: &mut Context<MainView>) {
    let current = m
        .config
        .scenes
        .iter()
        .find(|s| s.id == scene_id)
        .and_then(|s| s.color);
    let initial = current.map(|c| format!("#{c:06X}")).unwrap_or_default();
    let input = cx.new(|cx| InputState::new(window, cx).default_value(initial).placeholder("#RRGGBB"));
    let main = cx.entity().downgrade();
    window.open_dialog(cx, move |dialog, _, _cx| {
        let p = super::theme::current();
        let (input_ok, main_ok) = (input.clone(), main.clone());
        let main_clear = main.clone();
        let swatches = SCENE_COLOR_PRESETS.iter().enumerate().map(|(ix, &c)| {
            let main_c = main.clone();
            let selected = current == Some(c);
            let rgb_bytes = [((c >> 16) & 0xFF) as u8, ((c >> 8) & 0xFF) as u8, (c & 0xFF) as u8];
            let ink = super::theme::on_accent_for_rgb(rgb_bytes);
            h_flex()
                .id(("scene-color-preset", ix))
                .size(px(26.))
                .items_center()
                .justify_center()
                .rounded(p.radius_sm)
                .bg(rgb(c))
                .border_2()
                .border_color(if selected { p.text_primary } else { p.border })
                .cursor_pointer()
                .when(selected, |el| {
                    el.child(gpui_kit::component::Icon::new(gpui_kit::component::IconName::Check).xsmall().text_color(ink))
                })
                .on_click(move |_, window, cx| {
                    main_c.update(cx, |m, cx| m.set_scene_color(scene_id, Some(c), cx)).ok();
                    window.close_dialog(cx);
                })
        });
        dialog
            .title(tr("Color de la escena", "Scene color"))
            .w(px(380.))
            .child(
                v_flex()
                    .gap_3()
                    .child(h_flex().gap_2().flex_wrap().children(swatches))
                    .child(Input::new(&input)),
            )
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("scene-color-clear")
                            .outline()
                            .label(tr("Quitar color", "Clear color"))
                            .on_click(move |_, window, cx| {
                                main_clear.update(cx, |m, cx| m.set_scene_color(scene_id, None, cx)).ok();
                                window.close_dialog(cx);
                            }),
                    )
                    .child(DialogClose::new().trigger(|b: Button| b.label(tr("Cancelar", "Cancel"))))
                    .child(DialogAction::new().child(Button::new("scene-color-ok").primary().label(tr("Aplicar", "Apply")))),
            )
            .on_ok(move |_, _, cx| {
                let raw = input_ok.read(cx).value().to_string();
                if raw.trim().is_empty() {
                    main_ok.update(cx, |m, cx| m.set_scene_color(scene_id, None, cx)).ok();
                    return true;
                }
                if let Some(c) = parse_hex_rgb(&raw) {
                    main_ok.update(cx, |m, cx| m.set_scene_color(scene_id, Some(c), cx)).ok();
                    true
                } else {
                    false
                }
            })
    });
}

/// Diálogo de ajustes específicos para la transición activa (dirección en Slide/Swipe,
/// máscara/suavizado en LumaWipe, vídeo/punto de corte en Stinger).
pub fn transition_settings(m: &mut MainView, window: &mut Window, cx: &mut Context<MainView>) {
    use crate::config::{TransitionDirection, TransitionKind};
    let current = m.config.transition.clone();
    let main = cx.entity().downgrade();
    match current.kind {
        TransitionKind::Slide { direction } | TransitionKind::Swipe { direction } => {
            let is_slide = matches!(current.kind, TransitionKind::Slide { .. });
            window.open_dialog(cx, move |dialog, _, _| {
                let btns = TransitionDirection::ALL.into_iter().map(|dir| {
                    let main_d = main.clone();
                    let active = dir == direction;
                    Button::new(("trans-dir", dir as usize))
                        .small()
                        .map(|b| if active { b.primary() } else { b.outline() })
                        .label(dir.label())
                        .on_click(move |_, window, cx| {
                            let kind = if is_slide {
                                TransitionKind::Slide { direction: dir }
                            } else {
                                TransitionKind::Swipe { direction: dir }
                            };
                            main_d.update(cx, |m, cx| m.set_transition(Some(kind), None, cx)).ok();
                            window.close_dialog(cx);
                        })
                });
                dialog
                    .title(tr("Ajustes de transición", "Transition settings"))
                    .w(px(380.))
                    .child(
                        v_flex()
                            .gap_2()
                            .child(div().text_xs().child(tr("Dirección", "Direction")))
                            .child(h_flex().gap_2().children(btns)),
                    )
                    .footer(DialogFooter::new().child(DialogClose::new().trigger(|b: Button| b.label(tr("Cerrar", "Close")))))
            });
        }
        TransitionKind::LumaWipe { mask_path, softness } => {
            let path_in = cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(mask_path)
                    .placeholder(tr("Ruta opcional a PNG/JPG en escala de grises (vacío = gradiente)", "Optional grayscale PNG/JPG path (empty = gradient)"))
            });
            let soft_in = cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(format!("{:.2}", softness.clamp(0.01, 1.0)))
                    .placeholder("0.20")
            });
            window.open_dialog(cx, move |dialog, _, _| {
                let (p2, s2, main2) = (path_in.clone(), soft_in.clone(), main.clone());
                dialog
                    .title(tr("Ajustes de Barrido Luma", "Luma Wipe settings"))
                    .w(px(440.))
                    .child(
                        v_flex()
                            .gap_3()
                            .child(
                                v_flex()
                                    .gap_1()
                                    .child(div().text_xs().child(tr("Máscara de luminancia (opcional)", "Luma mask file (optional)")))
                                    .child(Input::new(&path_in)),
                            )
                            .child(
                                v_flex()
                                    .gap_1()
                                    .child(div().text_xs().child(tr("Suavizado (0.01 – 1.00)", "Softness (0.01 – 1.00)")))
                                    .child(Input::new(&soft_in)),
                            ),
                    )
                    .footer(
                        DialogFooter::new()
                            .child(DialogClose::new().trigger(|b: Button| b.label(tr("Cancelar", "Cancel"))))
                            .child(DialogAction::new().child(Button::new("luma-ok").primary().label(tr("Aplicar", "Apply")))),
                    )
                    .on_ok(move |_, _, cx| {
                        let mask_path = p2.read(cx).value().trim().to_string();
                        let softness = s2.read(cx).value().trim().parse::<f32>().unwrap_or(0.2).clamp(0.01, 1.0);
                        main2
                            .update(cx, |m, cx| {
                                m.set_transition(Some(TransitionKind::LumaWipe { mask_path, softness }), None, cx);
                            })
                            .ok();
                        true
                    })
            });
        }
        TransitionKind::Stinger { video_path, transition_point_ms } => {
            let path_in = cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(video_path)
                    .placeholder(tr("Ruta al archivo de vídeo stinger", "Path to stinger video file"))
            });
            let point_in = cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(transition_point_ms.to_string())
                    .placeholder("350")
            });
            window.open_dialog(cx, move |dialog, _, _| {
                let (p2, pt2, main2) = (path_in.clone(), point_in.clone(), main.clone());
                dialog
                    .title(tr("Ajustes de Stinger", "Stinger settings"))
                    .w(px(440.))
                    .child(
                        v_flex()
                            .gap_3()
                            .child(
                                v_flex()
                                    .gap_1()
                                    .child(div().text_xs().child(tr("Archivo de vídeo", "Video file")))
                                    .child(Input::new(&path_in)),
                            )
                            .child(
                                v_flex()
                                    .gap_1()
                                    .child(div().text_xs().child(tr("Punto de transición (ms)", "Transition point (ms)")))
                                    .child(Input::new(&point_in)),
                            ),
                    )
                    .footer(
                        DialogFooter::new()
                            .child(DialogClose::new().trigger(|b: Button| b.label(tr("Cancelar", "Cancel"))))
                            .child(DialogAction::new().child(Button::new("stinger-ok").primary().label(tr("Aplicar", "Apply")))),
                    )
                    .on_ok(move |_, _, cx| {
                        let video_path = p2.read(cx).value().trim().to_string();
                        let transition_point_ms = pt2.read(cx).value().trim().parse::<u32>().unwrap_or(350);
                        main2
                            .update(cx, |m, cx| {
                                m.set_transition(
                                    Some(TransitionKind::Stinger { video_path, transition_point_ms }),
                                    None,
                                    cx,
                                );
                            })
                            .ok();
                        true
                    })
            });
        }
        _ => {}
    }
}

// ---------- Propiedades de una fuente ----------

struct SourceEditor {
    main: WeakEntity<MainView>,
    source_id: u64,
    name: Entity<InputState>,
    text: Option<Entity<InputState>>,
    font_size: Option<Entity<InputState>>,
    color: Option<Entity<InputState>>,
    path: Option<Entity<InputState>>,
    rect: [Entity<InputState>; 4],
    /// Izquierda, arriba, derecha, abajo (píxeles de la imagen original).
    crop: Option<[Entity<InputState>; 4]>,
    opacity: Entity<SliderState>,
    countdown: Option<CountdownFields>,
    browser: Option<BrowserFields>,
    effects: Option<EffectsFields>,
    /// Pantallas entre las que elegir (fuente de pantalla); `None` mientras se buscan.
    screens: Option<Vec<ScreenOption>>,
    _screens_task: Option<Task<()>>,
    cameras: Option<Rc<[DeviceInfo]>>,
    cameras_task: Option<Task<()>>,
    /// Dispositivos de fuente de audio cacheados fuera de `render()`.
    audio_source_devices: Vec<::platform::audio_sources::AudioSourceDevice>,
    _audio_devices_task: Option<Task<()>>,
    /// Capacidades V4L2 cacheadas fuera de `render()` (Linux).
    #[cfg(target_os = "linux")]
    camera_caps: Option<::platform::camera_config::CameraCapabilities>,
    #[cfg(target_os = "linux")]
    _camera_caps_task: Option<Task<()>>,
    /// Fuentes del sistema cacheadas fuera de `render()`.
    system_fonts: Vec<String>,
    _fonts_task: Option<Task<()>>,
    chat: Option<ChatFields>,
    alerts: Option<AlertFields>,
    obs_props: Option<Entity<super::obs_properties::ObsPropertiesView>>,
    /// Repinta el editor mientras está abierto para que el tiempo restante avance.
    _ticker: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

/// Campos de la fuente de navegador. Se aplican al pulsar Intro o salir del
/// campo: cada cambio recarga la página.
struct BrowserFields {
    url: Entity<InputState>,
    size: [Entity<InputState>; 2],
    css: Entity<InputState>,
}

/// Campos numéricos y de color de los efectos (el resto son interruptores).
struct EffectsFields {
    radius: Entity<InputState>,
    border_width: Entity<InputState>,
    border_color: Entity<InputState>,
}

/// Campos de la fuente «Chat» (el resto son menús e interruptores).
struct ChatFields {
    size: Entity<InputState>,
    rgb: Entity<InputState>,
    name_rgb: Entity<InputState>,
    gap: Entity<InputState>,
    bg_rgb: Entity<InputState>,
    bg_radius: Entity<InputState>,
    bg_opacity: Entity<SliderState>,
}

impl ChatFields {
    /// Vuelca los campos válidos; los inválidos no tocan el valor actual.
    fn apply_to(&self, feed: &mut ChatFeed, cx: &App) {
        let number = |state: &Entity<InputState>, value: &mut f32, range: std::ops::RangeInclusive<f32>| {
            let text = state.read(cx).value().trim().replace(',', ".");
            if let Some(v) = text.parse().ok().filter(|v| range.contains(v)) {
                *value = v;
            }
        };
        number(&self.size, &mut feed.size, 8.0..=400.0);
        number(&self.gap, &mut feed.gap, 0.0..=500.0);
        number(&self.bg_radius, &mut feed.bg_radius, 0.0..=1000.0);
        let color = |state: &Entity<InputState>, value: &mut u32| {
            if let Some(v) = parse_hex_color(&state.read(cx).value()) {
                *value = v;
            }
        };
        color(&self.rgb, &mut feed.rgb);
        color(&self.bg_rgb, &mut feed.bg_rgb);
        if let Some(rgb) = &mut feed.name_rgb {
            color(&self.name_rgb, rgb);
        }
        feed.bg_opacity = self.bg_opacity.read(cx).value().start().clamp(0., 1.);
    }
}

/// Campos de la fuente «Alertas de Twitch» (el resto son menús e interruptores).
struct AlertFields {
    size: Entity<InputState>,
    rgb: Entity<InputState>,
    bg_rgb: Entity<InputState>,
    bg_opacity: Entity<SliderState>,
    duration: Entity<InputState>,
}

impl AlertFields {
    /// Vuelca los campos válidos; los inválidos no tocan el valor actual.
    fn apply_to(&self, style: &mut TwitchAlertStyle, cx: &App) {
        let read = |state: &Entity<InputState>| state.read(cx).value().trim().replace(',', ".");
        if let Some(v) = read(&self.size).parse::<f32>().ok().filter(|v| (8.0..=400.0).contains(v)) {
            style.size = v;
        }
        if let Some(v) = read(&self.duration).parse::<u32>().ok().filter(|v| TwitchAlertStyle::DURATION_SECS.contains(v)) {
            style.duration_secs = v;
        }
        if let Some(v) = parse_hex_color(&read(&self.rgb)) {
            style.rgb = v;
        }
        if let Some(v) = parse_hex_color(&read(&self.bg_rgb)) {
            style.bg_rgb = v;
        }
        style.bg_opacity = self.bg_opacity.read(cx).value().start().clamp(0., 1.);
    }
}

/// Campos propios de la cuenta atrás (tamaño y color de letra usan los comunes).
struct CountdownFields {
    /// Horas, minutos y segundos.
    duration: [Entity<InputState>; 3],
    prefix: Entity<InputState>,
    end_text: Entity<InputState>,
    bg_color: Entity<InputState>,
    bg_radius: Entity<InputState>,
    bg_padding: Entity<InputState>,
    bg_opacity: Entity<SliderState>,
}

/// Valores leídos de los campos; los inválidos (`None`) no tocan el valor actual.
struct CountdownInput {
    duration: Option<u64>,
    size: Option<f32>,
    rgb: Option<u32>,
    prefix: String,
    end_text: String,
    bg_rgb: Option<u32>,
    bg_radius: Option<f32>,
    bg_padding: Option<f32>,
    bg_opacity: f32,
}

impl CountdownInput {
    fn apply_to(self, c: &mut Countdown) {
        if let Some(secs) = self.duration {
            c.duration_secs = secs;
        }
        let style = &mut c.style;
        if let Some(v) = self.size.filter(|v| (4.0..=2000.0).contains(v)) {
            style.size = v;
        }
        if let Some(v) = self.rgb {
            style.rgb = v;
        }
        style.prefix = self.prefix;
        style.end_text = self.end_text;
        if let Some(v) = self.bg_rgb {
            style.bg_rgb = v;
        }
        if let Some(v) = self.bg_radius.filter(|v| (0.0..=1000.0).contains(v)) {
            style.bg_radius = v;
        }
        if let Some(v) = self.bg_padding.filter(|v| (0.0..=1000.0).contains(v)) {
            style.bg_padding = v;
        }
        style.bg_opacity = self.bg_opacity.clamp(0., 1.);
    }
}

/// Horas, minutos y segundos (vacío = 0). `None` si algo no es un número o la
/// duración queda fuera de 1 s … 99:59:59.
fn parse_duration(fields: [String; 3]) -> Option<u64> {
    let mut total = 0u64;
    for (text, unit) in fields.iter().zip([3600u64, 60, 1]) {
        let text = text.trim();
        let value: u64 = if text.is_empty() { 0 } else { text.parse().ok()? };
        total = total.checked_add(value.checked_mul(unit)?)?;
    }
    (1..=COUNTDOWN_MAX_SECS).contains(&total).then_some(total)
}

impl SourceEditor {
    fn new(m: &MainView, id: u64, source: crate::config::Source, main: WeakEntity<MainView>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut subs = Vec::new();
        // Va cacheado (ver `measured`): se rehace al cambiar la app y una vez por
        // segundo, por el tamaño nativo de la fuente que informa el motor.
        if let Some(main) = main.upgrade() {
            subs.push(cx.observe(&main, |_, _, cx| cx.notify()));
        }
        subs.push(cx.observe(&m.ticker, |_, _, cx| cx.notify()));
        let mut bg_opacity = match &source.kind {
            SourceKind::Countdown(c) => Some(c.style.bg_opacity),
            SourceKind::ChatFeed(feed) => Some(feed.bg_opacity),
            SourceKind::TwitchAlerts(style) => Some(style.bg_opacity),
            _ => None,
        }
        .map(|value| {
            let slider = cx.new(|_| SliderState::new().min(0.).max(1.).step(0.01).default_value(value));
            subs.push(cx.subscribe_in(&slider, window, |this: &mut Self, _, _: &SliderEvent, window, cx| {
                this.apply(window, cx)
            }));
            slider
        });
        let mut field = |value: String, placeholder: &'static str, cx: &mut Context<Self>| {
            let state = cx.new(|cx| InputState::new(window, cx).default_value(value).placeholder(placeholder));
            subs.push(cx.subscribe_in(&state, window, |this: &mut Self, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.apply(window, cx);
                }
            }));
            state
        };
        let name = field(source.name.clone(), tr("Nombre", "Name"), cx);
        let (mut text, mut font_size, mut color, mut path) = (None, None, None, None);
        let (mut countdown, mut chat, mut alerts) = (None, None, None);
        let effects = source.kind.supports_effects().then(|| {
            let fx = &source.effects;
            EffectsFields {
                radius: field(format!("{:.0}", fx.radius), "32", cx),
                border_width: field(format!("{:.0}", fx.border_width), "0", cx),
                border_color: field(format!("#{:06X}", fx.border_rgb), "#RRGGBB", cx),
            }
        });
        match &source.kind {
            SourceKind::Text { text: t, size, rgb } => {
                text = Some(field(t.clone(), tr("Texto", "Text"), cx));
                font_size = Some(field(format!("{size:.0}"), tr("Tamaño", "Size"), cx));
                color = Some(field(format!("#{rgb:06X}"), "#RRGGBB", cx));
            }
            SourceKind::Color { rgb } => color = Some(field(format!("#{rgb:06X}"), "#RRGGBB", cx)),
            SourceKind::Image { path: p } | SourceKind::Video { path: p, .. } => {
                path = Some(field(p.clone(), tr("Ruta del archivo", "File path"), cx))
            }
            SourceKind::Countdown(c) => {
                let style = &c.style;
                font_size = Some(field(format!("{:.0}", style.size), tr("Tamaño", "Size"), cx));
                color = Some(field(format!("#{:06X}", style.rgb), "#RRGGBB", cx));
                let d = c.duration_secs;
                countdown = bg_opacity.take().map(|bg_opacity| CountdownFields {
                    duration: [
                        field((d / 3600).to_string(), "0", cx),
                        field(((d / 60) % 60).to_string(), "0", cx),
                        field((d % 60).to_string(), "0", cx),
                    ],
                    prefix: field(style.prefix.clone(), tr("Empezamos en", "Starting in"), cx),
                    end_text: field(style.end_text.clone(), tr("¡Empezamos! (vacío = se queda a cero)", "Starting now! (empty = stays at zero)"), cx),
                    bg_color: field(format!("#{:06X}", style.bg_rgb), "#RRGGBB", cx),
                    bg_radius: field(format!("{:.0}", style.bg_radius), "0", cx),
                    bg_padding: field(format!("{:.0}", style.bg_padding), "0", cx),
                    bg_opacity,
                });
            }
            SourceKind::ChatFeed(feed) => {
                chat = bg_opacity.take().map(|bg_opacity| ChatFields {
                    size: field(format!("{:.0}", feed.size), "28", cx),
                    rgb: field(format!("#{:06X}", feed.rgb), "#RRGGBB", cx),
                    name_rgb: field(format!("#{:06X}", feed.name_rgb.unwrap_or(feed.rgb)), "#RRGGBB", cx),
                    gap: field(format!("{:.0}", feed.gap), "0", cx),
                    bg_rgb: field(format!("#{:06X}", feed.bg_rgb), "#RRGGBB", cx),
                    bg_radius: field(format!("{:.0}", feed.bg_radius), "0", cx),
                    bg_opacity,
                });
            }
            SourceKind::TwitchAlerts(style) => {
                alerts = bg_opacity.take().map(|bg_opacity| AlertFields {
                    size: field(format!("{:.0}", style.size), "40", cx),
                    rgb: field(format!("#{:06X}", style.rgb), "#RRGGBB", cx),
                    bg_rgb: field(format!("#{:06X}", style.bg_rgb), "#RRGGBB", cx),
                    bg_opacity,
                    duration: field(style.duration_secs.to_string(), "8", cx),
                });
            }
            _ => {}
        }
        let rect = [
            field(format!("{:.0}", source.x), "X", cx),
            field(format!("{:.0}", source.y), "Y", cx),
            field(format!("{:.0}", source.w), tr("Ancho", "Width"), cx),
            field(format!("{:.0}", source.h), tr("Alto", "Height"), cx),
        ];
        let c = source.crop;
        let crop = source.kind.supports_crop().then(|| {
            [
                field(format!("{:.0}", c.left), tr("Izquierda", "Left"), cx),
                field(format!("{:.0}", c.top), tr("Arriba", "Top"), cx),
                field(format!("{:.0}", c.right), tr("Derecha", "Right"), cx),
                field(format!("{:.0}", c.bottom), tr("Abajo", "Bottom"), cx),
            ]
        });
        let browser = match &source.kind {
            SourceKind::Browser(b) => {
                let mut page_field = |value: String, placeholder: &'static str, cx: &mut Context<Self>| {
                    let state = cx.new(|cx| InputState::new(window, cx).default_value(value).placeholder(placeholder));
                    subs.push(cx.subscribe_in(&state, window, |this: &mut Self, _, ev: &InputEvent, window, cx| {
                        if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                            this.apply_browser(window, cx);
                        }
                    }));
                    state
                };
                Some(BrowserFields {
                    url: page_field(b.url.clone(), tr("https://… o /ruta/al/overlay.html", "https://… or /path/to/overlay.html"), cx),
                    size: [page_field(b.width.to_string(), "1920", cx), page_field(b.height.to_string(), "1080", cx)],
                    css: page_field(b.css.clone(), tr("CSS personalizado", "Custom CSS"), cx),
                })
            }
            _ => None,
        };
        let opacity = cx.new(|_| SliderState::new().min(0.).max(1.).step(0.01).default_value(source.opacity));
        subs.push(cx.subscribe_in(&opacity, window, |this: &mut Self, _, _: &SliderEvent, window, cx| {
            this.apply(window, cx)
        }));
        let ticker = countdown.is_some().then(|| {
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_millis(250)).await;
                    let alive = this.update(cx, |this, cx| {
                        let running = this
                            .main
                            .upgrade()
                            .and_then(|m| m.read(cx).source(this.source_id))
                            .is_some_and(|s| matches!(&s.kind, SourceKind::Countdown(c) if c.is_running(now_ms())));
                        if running {
                            cx.notify();
                        }
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            })
        });
        // La enumeración puede tardar: se hace fuera del hilo de UI.
        let screens_task = matches!(source.kind, SourceKind::Display { .. }).then(|| {
            let load = cx.background_spawn(async { devices::list_shareable().displays });
            cx.spawn(async move |this, cx| {
                let displays = load.await;
                this.update(cx, |this, cx| {
                    this.screens = Some(screen_options(&displays));
                    cx.notify();
                })
                .ok();
            })
        });
        let obs_props = match &source.kind {
            SourceKind::ObsPlugin(cfg) => {
                let main_obs = main.clone();
                let source_id = id;
                let cb: super::obs_properties::OnObsSettingsChange = Rc::new(move |new_val, _, cx| {
                    let _ = main_obs.update(cx, |m, cx| {
                        if let Some(SourceKind::ObsPlugin(obs_cfg)) = m.source_mut(source_id).map(|s| &mut s.kind) {
                            obs_cfg.set_settings_value(&new_val);
                            m.scene_changed(cx);
                        }
                    });
                });
                Some(cx.new(|cx| {
                    super::obs_properties::ObsPropertiesView::new(
                        cfg.obs_id.clone(),
                        cfg.settings_value(),
                        cb,
                        window,
                        cx,
                    )
                }))
            }
            _ => None,
        };
        let audio_devices_task = match &source.kind {
            SourceKind::AudioSource(cfg) => {
                let backend = cfg.backend.to_platform();
                let load = cx.background_spawn(async move {
                    ::platform::audio_sources::list_audio_source_devices(backend)
                });
                Some(cx.spawn(async move |this, cx| {
                    let devices = load.await;
                    let _ = this.update(cx, |this, cx| {
                        this.audio_source_devices = devices;
                        cx.notify();
                    });
                }))
            }
            _ => None,
        };
        #[cfg(target_os = "linux")]
        let camera_caps_task = match &source.kind {
            SourceKind::Camera { device_id, .. } if source.camera_settings.backend == CameraBackendConfig::V4l2 => {
                let dev = device_id.clone();
                let load = cx.background_spawn(async move {
                    ::platform::camera_config::query_camera_capabilities(&dev)
                });
                Some(cx.spawn(async move |this, cx| {
                    let caps = load.await;
                    let _ = this.update(cx, |this, cx| {
                        this.camera_caps = Some(caps);
                        cx.notify();
                    });
                }))
            }
            _ => None,
        };
        let fonts_task = matches!(source.kind, SourceKind::Text { .. }).then(|| {
            let load = cx.background_spawn(async { ::platform::text::list_system_fonts() });
            cx.spawn(async move |this, cx| {
                let fonts = load.await;
                let _ = this.update(cx, |this, cx| {
                    this.system_fonts = fonts;
                    cx.notify();
                });
            })
        });
        Self {
            main,
            source_id: id,
            name,
            text,
            font_size,
            color,
            path,
            rect,
            crop,
            opacity,
            countdown,
            browser,
            effects,
            screens: None,
            _screens_task: screens_task,
            cameras: None,
            cameras_task: matches!(source.kind, SourceKind::Camera { .. }).then(|| Self::load_cameras(cx)),
            audio_source_devices: Vec::new(),
            _audio_devices_task: audio_devices_task,
            #[cfg(target_os = "linux")]
            camera_caps: None,
            #[cfg(target_os = "linux")]
            _camera_caps_task: camera_caps_task,
            system_fonts: Vec::new(),
            _fonts_task: fonts_task,
            chat,
            alerts,
            obs_props,
            _ticker: ticker,
            _subs: subs,
        }
    }

    /// Vuelca los campos válidos a la fuente; los inválidos se ignoran sin tocar el valor actual.
    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let read = |state: &Entity<InputState>, cx: &App| state.read(cx).value().to_string();
        let number = |state: &Entity<InputState>, cx: &App| {
            read(state, cx).trim().replace(',', ".").parse::<f32>().ok().filter(|v| v.is_finite())
        };
        let name = read(&self.name, cx);
        let text = self.text.as_ref().map(|s| read(s, cx));
        let font_size = self.font_size.as_ref().and_then(|s| number(s, cx));
        let color = self.color.as_ref().and_then(|s| parse_hex_color(&read(s, cx)));
        let path = self.path.as_ref().map(|s| read(s, cx));
        let rect: Vec<Option<f32>> = self.rect.iter().map(|s| number(s, cx)).collect();
        let crop: Option<Vec<Option<f32>>> = self.crop.as_ref().map(|fields| {
            fields.iter().map(|s| number(s, cx).filter(|v| (0.0..=32768.0).contains(v))).collect()
        });
        let opacity = self.opacity.read(cx).value().start();
        let effect_fields = self.effects.as_ref().map(|f| {
            (number(&f.radius, cx), number(&f.border_width, cx), parse_hex_color(&read(&f.border_color, cx)))
        });
        let countdown = self.countdown.as_ref().map(|f| CountdownInput {
            duration: parse_duration(f.duration.each_ref().map(|s| read(s, cx))),
            size: font_size,
            rgb: color,
            prefix: read(&f.prefix, cx),
            end_text: read(&f.end_text, cx),
            bg_rgb: parse_hex_color(&read(&f.bg_color, cx)),
            bg_radius: number(&f.bg_radius, cx),
            bg_padding: number(&f.bg_padding, cx),
            bg_opacity: f.bg_opacity.read(cx).value().start(),
        });
        let id = self.source_id;
        let chat = self.chat.as_ref();
        let alerts = self.alerts.as_ref();
        let recropped = self
            .main
            .update(cx, |m, cx| {
                // Posición y recorte del lienzo que se edita.
                let Some(current) = m.edit_source(id, |source| {
                    if !name.trim().is_empty() {
                        source.name = name.trim().to_string();
                    }
                    match &mut source.kind {
                        SourceKind::Text { text: t, size, rgb } => {
                            if let Some(text) = text {
                                *t = text;
                            }
                            if let Some(v) = font_size.filter(|v| (4.0..=2000.0).contains(v)) {
                                *size = v;
                            }
                            if let Some(c) = color {
                                *rgb = c;
                            }
                        }
                        SourceKind::Color { rgb } => {
                            if let Some(c) = color {
                                *rgb = c;
                            }
                        }
                        SourceKind::Image { path: p } | SourceKind::Video { path: p, .. } => {
                            if let Some(path) = path {
                                *p = path;
                            }
                        }
                        SourceKind::ChatFeed(feed) => {
                            if let Some(fields) = chat {
                                fields.apply_to(feed, cx);
                            }
                        }
                        SourceKind::TwitchAlerts(style) => {
                            if let Some(fields) = alerts {
                                fields.apply_to(style, cx);
                            }
                        }
                        _ => {}
                    }
                    if let Some(v) = rect[0].filter(|v| (-32768.0..=32768.0).contains(v)) {
                        source.x = v;
                    }
                    if let Some(v) = rect[1].filter(|v| (-32768.0..=32768.0).contains(v)) {
                        source.y = v;
                    }
                    if let Some(v) = rect[2].filter(|v| (1.0..=32768.0).contains(v)) {
                        source.w = v;
                    }
                    if let Some(v) = rect[3].filter(|v| (1.0..=32768.0).contains(v)) {
                        source.h = v;
                    }
                    source.opacity = opacity.clamp(0., 1.);
                    if let Some((radius, border, border_rgb)) = effect_fields {
                        let fx = &mut source.effects;
                        if let Some(v) = radius.filter(|v| (0.0..=2000.0).contains(v)) {
                            fx.radius = v;
                        }
                        if let Some(v) = border.filter(|v| (0.0..=500.0).contains(v)) {
                            fx.border_width = v;
                        }
                        if let Some(c) = border_rgb {
                            fx.border_rgb = c;
                        }
                    }
                    source.crop
                }) else {
                    return false;
                };
                // Los campos vacíos o inválidos conservan el valor actual.
                let crop = crop.map(|v| Crop {
                    left: v[0].unwrap_or(current.left),
                    top: v[1].unwrap_or(current.top),
                    right: v[2].unwrap_or(current.right),
                    bottom: v[3].unwrap_or(current.bottom),
                });
                // Cambiar el texto de una cuenta atrás puede redimensionar su caja.
                let (countdown_changed, resized) = match countdown {
                    Some(input) => m.edit_countdown_silent(id, |c| input.apply_to(c)),
                    None => (false, false),
                };
                let recropped = match crop.filter(|c| *c != current) {
                    Some(crop) => {
                        m.set_crop(id, crop, cx);
                        true
                    }
                    None => false,
                };
                if !recropped {
                    let _ = countdown_changed;
                    m.scene_changed(cx);
                }
                recropped || resized
            })
            .unwrap_or(false);
        // Recortar (o reajustar una cuenta atrás) mueve y redimensiona la caja:
        // los campos de geometría deben reflejarlo.
        if recropped {
            self.reload_rect(window, cx);
        }
        cx.notify();
    }

    /// Vuelca URL, tamaño y CSS a la fuente de navegador (recarga la página).
    fn apply_browser(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let Some(fields) = &self.browser else { return };
        let read = |state: &Entity<InputState>, cx: &App| state.read(cx).value().trim().to_string();
        let size = |state: &Entity<InputState>, cx: &App| read(state, cx).parse::<u32>().ok().filter(|v| (16..=4096).contains(v));
        let (url, width, height, css) =
            (read(&fields.url, cx), size(&fields.size[0], cx), size(&fields.size[1], cx), read(&fields.css, cx));
        let id = self.source_id;
        self.main
            .update(cx, |m, cx| {
                let Some(SourceKind::Browser(b)) = m.source_mut(id).map(|s| &mut s.kind) else { return };
                let before = b.clone();
                b.url = url;
                b.width = width.unwrap_or(b.width);
                b.height = height.unwrap_or(b.height);
                b.css = css;
                if *b != before {
                    m.scene_changed(cx);
                }
            })
            .ok();
        cx.notify();
    }

    fn set_browser_fps(&mut self, fps: u32, cx: &mut Context<Self>) {
        let id = self.source_id;
        self.main
            .update(cx, |m, cx| {
                if let Some(SourceKind::Browser(b)) = m.source_mut(id).map(|s| &mut s.kind)
                    && b.fps != fps
                {
                    b.fps = fps;
                    m.scene_changed(cx);
                }
            })
            .ok();
        cx.notify();
    }

    /// Interruptores y menús de los efectos (los campos van por `apply`).
    fn update_effects(&mut self, edit: impl FnOnce(&mut Effects), cx: &mut Context<Self>) {
        let id = self.source_id;
        self.main
            .update(cx, |m, cx| {
                if let Some(source) = m.source_mut(id) {
                    edit(&mut source.effects);
                    m.scene_changed(cx);
                }
            })
            .ok();
        cx.notify();
    }

    /// Cambios de la fuente «Chat» que no pasan por un campo de texto.
    fn update_chat(&mut self, edit: impl FnOnce(&mut ChatFeed), cx: &mut Context<Self>) {
        let id = self.source_id;
        self.main
            .update(cx, |m, cx| {
                if let Some(SourceKind::ChatFeed(feed)) = m.source_mut(id).map(|s| &mut s.kind) {
                    edit(feed);
                    m.scene_changed(cx);
                }
            })
            .ok();
        cx.notify();
    }

    /// Cambios de la fuente «Alertas de Twitch» que no pasan por un campo de texto.
    fn update_alerts(&mut self, edit: impl FnOnce(&mut TwitchAlertStyle), cx: &mut Context<Self>) {
        let id = self.source_id;
        self.main
            .update(cx, |m, cx| {
                if let Some(SourceKind::TwitchAlerts(style)) = m.source_mut(id).map(|s| &mut s.kind) {
                    edit(style);
                    m.scene_changed(cx);
                }
            })
            .ok();
        cx.notify();
    }

    fn alert_rows(&self, style: &TwitchAlertStyle, cx: &Context<Self>) -> Vec<Div> {
        let Some(f) = &self.alerts else { return Vec::new() };
        let app: &App = cx;
        let muted = app.theme().muted_foreground;
        let unit = |label: &'static str| div().text_xs().text_color(muted).child(label);
        let main = self.main.upgrade();
        let twitch = main.as_ref().and_then(|m| m.read(app).config.primary_destination(Platform::Twitch).cloned());
        // Sin codificador propio, Twitch recibe la misma señal que los demás.
        let warning = match &twitch {
            None => Some(tr("Añade un destino de Twitch en Ajustes → Emisión.", "Add a Twitch destination in Settings → Stream.")),
            Some(dest) if !dest.enhanced => {
                Some(tr(
                    "Activa Enhanced Broadcasting en el destino de Twitch: sin él, Twitch comparte la señal con los demás destinos y la alerta no llega.",
                    "Turn on Enhanced Broadcasting in the Twitch destination: without it, Twitch shares the same feed as the other destinations and the alert never reaches it.",
                ))
            }
            Some(_) => None,
        };
        let editor = cx.entity().downgrade();
        let font = picker("alert-font", CountdownFont::ALL.map(|v| (v.label(), v)).to_vec(), style.font, move |font, _, cx| {
            editor.update(cx, |this, cx| this.update_alerts(|style| style.font = font, cx)).ok();
        });
        let event = |id: &'static str, label: &'static str, on: bool, set: fn(&mut TwitchAlertStyle, bool)| {
            Switch::new(id).small().label(label).checked(on).on_change(cx.listener(move |this, on: &bool, _, cx| {
                let on = *on;
                this.update_alerts(|style| set(style, on), cx);
            }))
        };
        let test = Button::new("alert-test").small().outline().label(tr("Probar alerta", "Test alert")).on_click(cx.listener(
            |this, _: &ClickEvent, _, cx| {
                if let Some(main) = this.main.upgrade() {
                    let chat = main.read(cx).chat.clone();
                    chat.update(cx, |c, cx| c.test_twitch_alert(cx));
                }
            },
        ));
        vec![
            row(
                tr("Dónde", "Where"),
                v_flex()
                    .gap_1()
                    .child(div().text_xs().text_color(muted).child(
                        tr(
                            "Sólo en la emisión de Twitch. En el preview se ve con un marco morado; el resto de destinos y la grabación no la reciben. Va siempre por encima de las demás fuentes.",
                            "Only on the Twitch stream. The preview shows it with a purple frame; other destinations and the recording don't get it. It always stays above the other sources.",
                        ),
                    ))
                    .when_some(warning, |el, warning| el.child(div().text_xs().text_color(palette::warn()).child(warning))),
                app,
            ),
            row(
                tr("Avisar de", "Alert on"),
                h_flex()
                    .gap_4()
                    .child(event("alert-subs", tr("Suscripciones", "Subscriptions"), style.subscriptions, |s, on| s.subscriptions = on))
                    .child(event("alert-resubs", tr("Renovaciones", "Resubscriptions"), style.resubscriptions, |s, on| s.resubscriptions = on))
                    .child(event("alert-gifts", tr("Regalos", "Gifts"), style.gifts, |s, on| s.gifts = on)),
                app,
            ),
            row(
                tr("Letra", "Font"),
                h_flex().gap_2().child(font).child(div().w(px(110.)).flex_none().child(Input::new(&f.size).suffix(unit("px")))),
                app,
            ),
            color_row(tr("Texto", "Text"), &f.rgb, app),
            row(
                tr("Fondo", "Background"),
                v_flex().gap_2().child(color_input(&f.bg_rgb, app)).child(
                    h_flex()
                        .gap_3()
                        .child(div().flex_1().child(Slider::new(&f.bg_opacity)))
                        .child(div().w(px(40.)).text_xs().child(trf!("{:.0} %", "{:.0}%", style.bg_opacity * 100.))),
                ),
                app,
            ),
            row(
                tr("Mensaje", "Message"),
                Switch::new("alert-message").small().label(tr("Lo que escribe al suscribirse", "What they write when subscribing")).checked(style.message).on_change(
                    cx.listener(|this, on: &bool, _, cx| {
                        let on = *on;
                        this.update_alerts(|style| style.message = on, cx);
                    }),
                ),
                app,
            ),
            row(tr("Duración", "Duration"), div().w(px(110.)).child(Input::new(&f.duration).suffix(unit("s"))), app),
            row(
                tr("Prueba", "Test"),
                h_flex().gap_3().child(test).child(unit(tr("Se ve en el preview; no se emite.", "Shown in the preview; not streamed."))),
                app,
            ),
        ]
    }

    fn set_chat_preset(&mut self, preset: ChatPreset, window: &mut Window, cx: &mut Context<Self>) {
        let mut feed = None;
        self.update_chat(
            |f| {
                *f = f.with_preset(preset);
                feed = Some(f.clone());
            },
            cx,
        );
        let (Some(fields), Some(feed)) = (&self.chat, feed) else { return };
        for (state, value) in [
            (&fields.rgb, format!("#{:06X}", feed.rgb)),
            (&fields.name_rgb, format!("#{:06X}", feed.name_rgb.unwrap_or(feed.rgb))),
            (&fields.gap, format!("{:.0}", feed.gap)),
            (&fields.bg_rgb, format!("#{:06X}", feed.bg_rgb)),
            (&fields.bg_radius, format!("{:.0}", feed.bg_radius)),
        ] {
            state.update(cx, |s, cx| s.set_value(value, window, cx));
        }
        fields.bg_opacity.update(cx, |s, cx| s.set_value(feed.bg_opacity, window, cx));
    }

    fn chat_rows(&self, feed: &ChatFeed, cx: &Context<Self>) -> Vec<Div> {
        let Some(f) = &self.chat else { return Vec::new() };
        let app: &App = cx;
        let muted = app.theme().muted_foreground;
        let unit = |label: &'static str| div().text_xs().text_color(muted).child(label);
        let connected = self.main.upgrade().is_some_and(|m| m.read(app).has_chat_accounts());
        let presets = ChatFeed::PRESETS.into_iter().enumerate().map(|(i, (name, preset))| {
            let button = Button::new(("chat-preset", i))
                .small()
                .outline()
                .label(chat_preset_label(name))
                .selected(*feed == feed.with_preset(preset))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.set_chat_preset(preset, window, cx)));
            div().debug_selector(move || format!("chat-preset-{name}")).child(button)
        });
        let editor = cx.entity().downgrade();
        let font = picker("chat-font", CountdownFont::ALL.map(|v| (v.label(), v)).to_vec(), feed.font, move |font, _, cx| {
            editor.update(cx, |this, cx| this.update_chat(|feed| feed.font = font, cx)).ok();
        });
        let name_rgb = feed.name_rgb;
        vec![
            row(
                tr("Mostrar", "Show"),
                v_flex()
                    .gap_1()
                    .child(
                        TabBar::new("chat-platforms")
                            .segmented()
                            .small()
                            .selected_index(ChatPlatforms::ALL.iter().position(|p| *p == feed.platforms).unwrap_or(0))
                            .children(ChatPlatforms::ALL.map(|p| Tab::new().label(p.label())))
                            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                let platforms = ChatPlatforms::ALL[*ix];
                                this.update_chat(|feed| feed.platforms = platforms, cx);
                            })),
                    )
                    .when(!connected, |el| el.child(unit(tr("Conecta Twitch o YouTube en Ajustes → Emisión.", "Connect Twitch or YouTube in Settings → Stream.")))),
                app,
            ),
            row(tr("Estilo", "Style"), h_flex().debug_selector(|| "chat-presets".into()).gap_1().children(presets), app),
            row(
                tr("Letra", "Font"),
                h_flex().gap_2().child(font).child(div().w(px(110.)).flex_none().child(Input::new(&f.size).suffix(unit("px")))),
                app,
            ),
            color_row(tr("Texto", "Text"), &f.rgb, app),
            row(
                tr("Nombres", "Names"),
                v_flex()
                    .gap_2()
                    .child(
                        Switch::new("chat-author-colors")
                            .small()
                            .label(tr("El color de cada autor", "Each author's color"))
                            .checked(name_rgb.is_none())
                            .on_change(cx.listener(|this, on: &bool, _, cx| {
                                let color = this.chat.as_ref().and_then(|f| parse_hex_color(&f.name_rgb.read(cx).value()));
                                let name_rgb = (!*on).then(|| color.unwrap_or(0xFFFFFF));
                                this.update_chat(|feed| feed.name_rgb = name_rgb, cx);
                            })),
                    )
                    .when(name_rgb.is_some(), |el| el.child(color_input(&f.name_rgb, app))),
                app,
            ),
            row(
                tr("Fondo", "Background"),
                v_flex()
                    .gap_2()
                    .child(
                        TabBar::new("chat-background")
                            .segmented()
                            .small()
                            .selected_index(ChatBackground::ALL.iter().position(|b| *b == feed.background).unwrap_or(0))
                            .children(ChatBackground::ALL.map(|b| Tab::new().label(b.label())))
                            .on_click(cx.listener(|this, ix: &usize, _, cx| {
                                let background = ChatBackground::ALL[*ix];
                                this.update_chat(|feed| feed.background = background, cx);
                            })),
                    )
                    .when(feed.background != ChatBackground::None, |el| {
                        el.child(color_input(&f.bg_rgb, app))
                            .child(
                                h_flex()
                                    .gap_3()
                                    .child(div().flex_1().child(Slider::new(&f.bg_opacity)))
                                    .child(div().w(px(40.)).text_xs().child(trf!("{:.0} %", "{:.0}%", feed.bg_opacity * 100.))),
                            )
                            .child(Input::new(&f.bg_radius).prefix(unit(tr("Radio", "Radius"))).suffix(unit("px")))
                    }),
                app,
            ),
            row(tr("Separación", "Spacing"), div().w(px(110.)).child(Input::new(&f.gap).suffix(unit("px"))), app),
            row(
                tr("Detalles", "Details"),
                h_flex()
                    .gap_4()
                    .child(Switch::new("chat-logos").small().label(tr("Logo de la plataforma", "Platform logo")).checked(feed.logos).on_change(
                        cx.listener(|this, on: &bool, _, cx| {
                            let on = *on;
                            this.update_chat(|feed| feed.logos = on, cx);
                        }),
                    ))
                    .child(Switch::new("chat-shadow").small().label(tr("Sombra del texto", "Text shadow")).checked(feed.shadow).on_change(
                        cx.listener(|this, on: &bool, _, cx| {
                            let on = *on;
                            this.update_chat(|feed| feed.shadow = on, cx);
                        }),
                    )),
                app,
            ),
        ]
    }

    fn browser_rows(&self, browser: &BrowserSource, cx: &Context<Self>) -> Vec<Div> {
        let Some(fields) = &self.browser else { return Vec::new() };
        let app: &App = cx;
        let muted = app.theme().muted_foreground;
        let id = self.source_id;
        let editor = cx.entity().downgrade();
        let current = browser.fps;
        let fps = Button::new("browser-fps")
            .outline()
            .small()
            .label(format!("{current} fps"))
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                for fps in BROWSER_FPS {
                    let editor = editor.clone();
                    menu = menu.item(PopupMenuItem::new(format!("{fps} fps")).checked(fps == current).on_click(
                        move |_, _, cx| {
                            editor.update(cx, |this, cx| this.set_browser_fps(fps, cx)).ok();
                        },
                    ));
                }
                menu
            });
        let reload = Button::new("browser-reload").small().outline().label(tr("Recargar", "Reload")).on_click(cx.listener(
            move |this, _: &ClickEvent, _, cx| {
                this.main.update(cx, |m, _| m.reload_source(id)).ok();
            },
        ));
        vec![
            row("URL", h_flex().gap_2().child(div().flex_1().child(Input::new(&fields.url))).child(reload), app),
            row(
                tr("Página", "Page"),
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Input::new(&fields.size[0]).prefix(div().text_xs().child(tr("An", "W"))))
                            .child(Input::new(&fields.size[1]).prefix(div().text_xs().child(tr("Al", "H"))))
                            .child(fps),
                    )
                    .child(Switch::new("browser-adaptive").small()
                        .label(tr("Reducir FPS si no hay cambios", "Reduce FPS when idle"))
                        .checked(browser.adaptive_fps)
                        .on_change(cx.listener(move |this, on: &bool, _, cx| {
                            this.main.update(cx, |m, cx| {
                                if let Some(SourceKind::Browser(b)) = m.source_mut(id).map(|s| &mut s.kind) {
                                    b.adaptive_fps = *on;
                                    m.scene_changed(cx);
                                }
                            }).ok();
                            cx.notify();
                        })))
                    .child(div().text_xs().text_color(muted).child(
                        tr(
                            "Sólo se carga mientras la fuente se ve y sólo se captura si hay preview o emisión. Intro aplica los cambios.",
                            "Only loaded while the source is visible, and only captured when there is a preview or stream. Enter applies changes.",
                        ),
                    )),
                app,
            ),
            row("CSS", Input::new(&fields.css), app),
        ]
    }

    fn effect_rows(&self, kind: &SourceKind, fx: &Effects, cx: &Context<Self>) -> Vec<Div> {
        let Some(fields) = &self.effects else { return Vec::new() };
        let app: &App = cx;
        let muted = app.theme().muted_foreground;
        let editor = cx.entity().downgrade();
        let current = fx.mask;
        let shape = Button::new("fx-mask")
            .outline()
            .small()
            .label(current.label())
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                for mask in Mask::ALL {
                    let editor = editor.clone();
                    menu = menu.item(PopupMenuItem::new(mask.label()).checked(mask == current).on_click(
                        move |_, _, cx| {
                            editor.update(cx, |this, cx| this.update_effects(|fx| fx.mask = mask, cx)).ok();
                        },
                    ));
                }
                menu
            });
        let mut rows = vec![
            row(
                tr("Forma", "Shape"),
                h_flex().gap_2().child(shape).when(fx.mask == Mask::Rounded, |el| {
                    el.child(div().w(px(110.)).child(Input::new(&fields.radius).prefix(div().text_xs().child(tr("Radio", "Radius")))))
                }),
                app,
            ),
            row(
                tr("Borde", "Border"),
                h_flex()
                    .gap_2()
                    .child(div().w(px(110.)).child(Input::new(&fields.border_width).prefix(div().text_xs().child("Px"))))
                    .child(div().flex_1().child(color_input(&fields.border_color, app))),
                app,
            ),
            row(
                tr("Sombra", "Shadow"),
                Switch::new("fx-shadow").small().label(tr("Sombra suave debajo", "Soft shadow underneath")).checked(fx.shadow).on_change(cx.listener(
                    |this, on: &bool, _, cx| {
                        let on = *on;
                        this.update_effects(|fx| fx.shadow = on, cx);
                    },
                )),
                app,
            ),
        ];
        if kind.supports_background_removal() {
            rows.push(row(
                tr("Fondo", "Background"),
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_4()
                            .child(
                                Switch::new("fx-remove-bg")
                                    .small()
                                    .label(tr("Quitar el fondo (sin croma)", "Remove background (no chroma key)"))
                                    .checked(fx.remove_background)
                                    .on_change(cx.listener(|this, on: &bool, _, cx| {
                                        let on = *on;
                                        this.update_effects(|fx| fx.remove_background = on, cx);
                                    })),
                            )
                            .child(
                                Switch::new("fx-fast-cutout")
                                    .small()
                                    .label(tr("Recorte rápido", "Fast cutout"))
                                    .checked(fx.fast_cutout)
                                    .disabled(!fx.remove_background)
                                    .on_change(cx.listener(|this, on: &bool, _, cx| {
                                        let on = *on;
                                        this.update_effects(|fx| fx.fast_cutout = on, cx);
                                    })),
                            ),
                    )
                    .child(div().text_xs().text_color(muted).child(
                        tr(
                            "Vision recorta a la persona en el Neural Engine. El recorte rápido gasta la mitad de CPU con bordes algo peores.",
                            "Vision cuts out the person on the Neural Engine. Fast cutout uses half the CPU, with slightly rougher edges.",
                        ),
                    )),
                app,
            ));
        }
        rows
    }

    /// Cambia el bucle o el silencio de un vídeo (no reinicia la reproducción).
    fn update_video(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut bool, &mut bool)) {
        let id = self.source_id;
        self.main
            .update(cx, |m, cx| {
                if let Some(SourceKind::Video { looping, muted, .. }) = m.source_mut(id).map(|s| &mut s.kind) {
                    edit(looping, muted);
                    m.scene_changed(cx);
                }
            })
            .ok();
        cx.notify();
    }

    fn update_media_options(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut MediaOptions)) {
        let id = self.source_id;
        self.main
            .update(cx, |m, cx| {
                if let Some(src) = m.source_mut(id) {
                    edit(&mut src.media_options);
                    m.scene_changed(cx);
                }
            })
            .ok();
        cx.notify();
    }

    fn update_camera_settings(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut CameraSettings)) {
        let id = self.source_id;
        self.main
            .update(cx, |m, cx| {
                if let Some(src) = m.source_mut(id) {
                    edit(&mut src.camera_settings);
                    m.scene_changed(cx);
                }
            })
            .ok();
        cx.notify();
    }

    fn update_text_style(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut TextStyle)) {
        let id = self.source_id;
        self.main
            .update(cx, |m, cx| {
                if let Some(src) = m.source_mut(id) {
                    edit(&mut src.text_style);
                    m.scene_changed(cx);
                }
            })
            .ok();
        cx.notify();
    }

    fn update_audio_source(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut AudioSourceConfig)) {
        let id = self.source_id;
        self.main
            .update(cx, |m, cx| {
                if let Some(SourceKind::AudioSource(cfg)) = m.source_mut(id).map(|s| &mut s.kind) {
                    edit(cfg);
                    m.scene_changed(cx);
                }
            })
            .ok();
        cx.notify();
    }

    fn update_slideshow(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut SlideShowConfig)) {
        let id = self.source_id;
        self.main
            .update(cx, |m, cx| {
                if let Some(SourceKind::ImageSlideShow(cfg)) = m.source_mut(id).map(|s| &mut s.kind) {
                    edit(cfg);
                    m.scene_changed(cx);
                }
            })
            .ok();
        cx.notify();
    }

    #[cfg(target_os = "linux")]
    fn apply_camera_control(&mut self, dev: String, cid: u32, val: i32, cx: &mut Context<Self>) {
        let task = cx.background_spawn(async move {
            ::platform::camera_config::set_camera_control(&dev, cid, val);
            ::platform::camera_config::query_camera_capabilities(&dev)
        });
        self._camera_caps_task = Some(cx.spawn(async move |this, cx| {
            let caps = task.await;
            let _ = this.update(cx, |this, cx| {
                this.camera_caps = Some(caps);
                cx.notify();
            });
        }));
    }

    fn audio_source_rows(&self, cfg: &AudioSourceConfig, cx: &mut Context<Self>) -> Vec<Div> {
        let app: &App = cx;
        let backend = cfg.backend;
        let devices = self.audio_source_devices.clone();
        let current_label = if cfg.device_label.is_empty() {
            cfg.device_id.clone()
        } else {
            cfg.device_label.clone()
        };
        let entity = cx.entity().downgrade();
        let dev_picker = Button::new("audio-src-dev")
            .small()
            .outline()
            .label(if current_label.is_empty() { tr("Predeterminado", "Default").to_string() } else { current_label })
            .dropdown_menu(move |mut menu, _, _| {
                if devices.is_empty() {
                    menu = menu.item(PopupMenuItem::new(tr("Predeterminado", "Default")).disabled(true));
                } else {
                    for dev in &devices {
                        let e = entity.clone();
                        let id = dev.id.clone();
                        let name = dev.name.clone();
                        menu = menu.item(PopupMenuItem::new(dev.name.clone()).on_click(move |_, _, cx| {
                            e.update(cx, |this, cx| {
                                this.update_audio_source(cx, |c| {
                                    c.device_id = id.clone();
                                    c.device_label = name.clone();
                                });
                            })
                            .ok();
                        }));
                    }
                }
                menu
            });
        let vol_pct = (cfg.volume * 100.0).round() as i32;
        let muted = cfg.muted;
        let vol_presets = h_flex().gap_1().children([0, 25, 50, 75, 100, 150, 200].into_iter().map(|pct| {
            Button::new(("asrc-vol", pct as usize))
                .xsmall()
                .ghost()
                .selected(vol_pct == pct)
                .label(format!("{pct}%"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.update_audio_source(cx, |c| c.volume = pct as f32 / 100.0);
                }))
        }));
        vec![
            row(tr("Backend", "Backend"), div().text_xs().child(backend.label()), app),
            row(tr("Dispositivo / App", "Device / App"), dev_picker, app),
            row(
                tr("Volumen", "Volume"),
                v_flex()
                    .gap_2()
                    .child(vol_presets)
                    .child(
                        Switch::new("asrc-mute")
                            .small()
                            .label(tr("Silenciar", "Mute"))
                            .checked(muted)
                            .on_change(cx.listener(|this, on: &bool, _, cx| {
                                let on = *on;
                                this.update_audio_source(cx, |c| c.muted = on);
                            })),
                    ),
                app,
            ),
        ]
    }

    #[cfg(target_os = "linux")]
    fn camera_extra_rows(&self, device_id: &str, settings: &CameraSettings, cx: &mut Context<Self>) -> Vec<Div> {
        let app: &App = cx;
        let mut rows = Vec::new();
        let backend_label = match settings.backend {
            CameraBackendConfig::V4l2 => "V4L2",
            CameraBackendConfig::PipeWire => "PipeWire (BETA)",
        };
        rows.push(row(tr("Backend", "Backend"), div().text_xs().child(backend_label), app));
        if settings.backend == CameraBackendConfig::V4l2 {
            let fmt_bar = h_flex().gap_1().children(CameraFormatConfig::ALL.into_iter().map(|fmt| {
                Button::new(("cam-fmt", fmt as usize))
                    .xsmall()
                    .ghost()
                    .selected(settings.format == fmt)
                    .label(fmt.label())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.update_camera_settings(cx, |s| s.format = fmt);
                    }))
            }));
            rows.push(row(tr("Formato", "Pixel Format"), fmt_bar, app));

            let res_presets: &[(Option<(u32, u32)>, &str)] = &[
                (None, "Auto"),
                (Some((1920, 1080)), "1080p"),
                (Some((1280, 720)), "720p"),
                (Some((640, 480)), "480p"),
            ];
            let cur_res = settings.width.zip(settings.height);
            let res_bar = h_flex().gap_1().children(res_presets.iter().enumerate().map(|(i, &(r, lbl))| {
                Button::new(("cam-res", i))
                    .xsmall()
                    .ghost()
                    .selected(cur_res == r)
                    .label(lbl)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.update_camera_settings(cx, |s| {
                            s.width = r.map(|x| x.0);
                            s.height = r.map(|x| x.1);
                        });
                    }))
            }));
            rows.push(row(tr("Resolución", "Resolution"), res_bar, app));

            let fps_presets: &[Option<u32>] = &[None, Some(60), Some(30), Some(24)];
            let fps_bar = h_flex().gap_1().children(fps_presets.iter().enumerate().map(|(i, &f)| {
                let lbl = f.map_or_else(|| "Auto".into(), |v| format!("{v} fps"));
                Button::new(("cam-fps", i))
                    .xsmall()
                    .ghost()
                    .selected(settings.fps == f)
                    .label(lbl)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.update_camera_settings(cx, |s| s.fps = f);
                    }))
            }));
            rows.push(row("FPS", fps_bar, app));

            if let Some(caps) = &self.camera_caps && !caps.controls.is_empty() {
                let dev_owned = device_id.to_string();
                let ctrl_list = v_flex().gap_1().children(caps.controls.iter().take(4).map(|ctrl| {
                    let dev = dev_owned.clone();
                    let cid = ctrl.id;
                    let step = ((ctrl.max - ctrl.min) / 10).max(ctrl.step).max(1);
                    let down_val = (ctrl.current - step).max(ctrl.min);
                    let up_val = (ctrl.current + step).min(ctrl.max);
                    let def_val = ctrl.default;
                    let dev2 = dev.clone();
                    let dev3 = dev.clone();
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(div().text_xs().w(px(120.)).child(ctrl.name.clone()))
                        .child(Button::new(("cctrl-dn", cid as usize)).xsmall().outline().label("-").on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.apply_camera_control(dev.clone(), cid, down_val, cx);
                            }),
                        ))
                        .child(div().text_xs().w(px(40.)).child(format!("{}", ctrl.current)))
                        .child(Button::new(("cctrl-up", cid as usize)).xsmall().outline().label("+").on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.apply_camera_control(dev2.clone(), cid, up_val, cx);
                            }),
                        ))
                        .child(Button::new(("cctrl-rst", cid as usize)).xsmall().ghost().label(tr("Def", "Def")).on_click(
                            cx.listener(move |this, _, _, cx| {
                                this.apply_camera_control(dev3.clone(), cid, def_val, cx);
                            }),
                        ))
                }));
                rows.push(row(tr("Controles V4L2", "V4L2 Controls"), ctrl_list, app));
            }
        }
        rows
    }

    #[cfg(not(target_os = "linux"))]
    fn camera_extra_rows(&self, _device_id: &str, _settings: &CameraSettings, _cx: &mut Context<Self>) -> Vec<Div> {
        Vec::new()
    }

    fn video_extra_rows(&self, path: &str, opts: &MediaOptions, cx: &mut Context<Self>) -> Vec<Div> {
        let app: &App = cx;
        let path_play = path.to_string();
        let path_pause = path.to_string();
        let path_restart = path.to_string();
        let path_back = path.to_string();
        let path_fwd = path.to_string();
        let state = self.main.read_with(cx, |m, _| m.engine.media_state(path)).ok().flatten();
        let is_paused = state.is_some_and(|(paused, _, _)| paused);
        let pos_secs = state.map_or(0.0, |(_, pos, _)| pos);
        let dur_secs = state.map_or(0.0, |(_, _, dur)| dur);
        let fmt_time = |secs: f64| {
            let s = secs.max(0.0).floor() as u64;
            format!("{:02}:{:02}", s / 60, s % 60)
        };
        let is_live = crate::engine::media::is_network_url(path);
        let time_label = if is_live && dur_secs <= 0.0 {
            "LIVE".to_string()
        } else if dur_secs > 0.0 {
            format!("{} / {}", fmt_time(pos_secs), fmt_time(dur_secs))
        } else {
            fmt_time(pos_secs)
        };
        let transport = h_flex()
            .gap_1()
            .items_center()
            .child(
                Button::new("media-play")
                    .xsmall()
                    .outline()
                    .selected(!is_paused && state.is_some())
                    .label(tr("Reproducir", "Play"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.main.update(cx, |m, _| m.engine.media_play(&path_play)).ok();
                        cx.notify();
                    })),
            )
            .child(
                Button::new("media-pause")
                    .xsmall()
                    .outline()
                    .selected(is_paused)
                    .label(tr("Pausar", "Pause"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.main.update(cx, |m, _| m.engine.media_pause(&path_pause)).ok();
                        cx.notify();
                    })),
            )
            .child(Button::new("media-restart").xsmall().outline().label(tr("Reiniciar", "Restart")).on_click(
                cx.listener(move |this, _, _, cx| {
                    this.main.update(cx, |m, _| m.engine.media_restart(&path_restart)).ok();
                    cx.notify();
                }),
            ))
            .child(Button::new("media-back10").xsmall().outline().label("-10s").on_click(cx.listener(
                move |this, _, _, cx| {
                    this.main
                        .update(cx, |m, _| m.engine.media_seek(&path_back, (pos_secs - 10.0).max(0.0)))
                        .ok();
                    cx.notify();
                },
            )))
            .child(Button::new("media-fwd10").xsmall().outline().label("+10s").on_click(cx.listener(
                move |this, _, _, cx| {
                    this.main.update(cx, |m, _| m.engine.media_seek(&path_fwd, pos_secs + 10.0)).ok();
                    cx.notify();
                },
            )))
            .child(div().text_xs().ml_1().child(time_label));
        let scrubber = (dur_secs > 0.0).then(|| {
            let filled_steps = ((pos_secs / dur_secs).clamp(0.0, 1.0) * 24.0).round() as usize;
            let theme_sec = app.theme().secondary;
            h_flex().w_full().h(px(14.)).items_center().gap(px(1.)).children((1..=24usize).map(|step| {
                let target_secs = (step as f64 / 24.0) * dur_secs;
                let path_seek = path.to_string();
                div()
                    .id(("media-scrub", step))
                    .flex_1()
                    .h(px(6.))
                    .rounded_xs()
                    .cursor_pointer()
                    .bg(if step <= filled_steps { palette::accent() } else { theme_sec })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.main.update(cx, |m, _| m.engine.media_seek(&path_seek, target_secs)).ok();
                        cx.notify();
                    }))
            }))
        });
        let transport_block = v_flex().gap_1p5().child(transport).children(scrubber);
        let speed_bar = h_flex().gap_1().children([50u32, 75, 100, 125, 150, 200].into_iter().map(|sp| {
            Button::new(("media-spd", sp as usize))
                .xsmall()
                .ghost()
                .selected(opts.speed_percent == sp)
                .label(format!("{sp}%"))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.update_media_options(cx, |o| o.speed_percent = sp);
                }))
        }));
        vec![
            row(tr("Transporte", "Transport"), transport_block, app),
            row(tr("Velocidad", "Speed"), speed_bar, app),
            row(
                tr("Opciones", "Options"),
                h_flex()
                    .gap_4()
                    .child(
                        Switch::new("media-hw")
                            .small()
                            .label(tr("Decodificación hardware", "Hardware decode"))
                            .checked(opts.hw_decode)
                            .on_change(cx.listener(|this, on: &bool, _, cx| {
                                let on = *on;
                                this.update_media_options(cx, |o| o.hw_decode = on);
                            })),
                    )
                    .child(
                        Switch::new("media-restart-act")
                            .small()
                            .label(tr("Reiniciar al activar", "Restart on activate"))
                            .checked(opts.restart_on_activate)
                            .on_change(cx.listener(|this, on: &bool, _, cx| {
                                let on = *on;
                                this.update_media_options(cx, |o| o.restart_on_activate = on);
                            })),
                    ),
                app,
            ),
        ]
    }

    fn slideshow_rows(&self, cfg: &SlideShowConfig, cx: &mut Context<Self>) -> Vec<Div> {
        let app: &App = cx;
        let cfg_prev = cfg.clone();
        let cfg_pause = cfg.clone();
        let cfg_next = cfg.clone();
        let cfg_restart = cfg.clone();

        let add_files = Button::new("ss-add-files").xsmall().outline().label(tr("Añadir imágenes…", "Add Files…")).on_click(
            cx.listener(|_this, _, _, cx| {
                let prompt = cx.prompt_for_paths(PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: true,
                    prompt: Some(tr("Seleccionar imágenes", "Select images").into()),
                });
                cx.spawn(async move |entity, cx| {
                    let Ok(Ok(Some(paths))) = prompt.await else { return };
                    entity
                        .update(cx, |this, cx| {
                            this.update_slideshow(cx, |c| {
                                for p in paths {
                                    let s = p.to_string_lossy().to_string();
                                    if !c.paths.contains(&s) {
                                        c.paths.push(s);
                                    }
                                }
                            });
                        })
                        .ok();
                })
                .detach();
            }),
        );
        let add_folder = Button::new("ss-add-dir").xsmall().outline().label(tr("Añadir carpeta…", "Add Folder…")).on_click(
            cx.listener(|_this, _, _, cx| {
                let prompt = cx.prompt_for_paths(PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some(tr("Seleccionar carpeta de imágenes", "Select image folder").into()),
                });
                cx.spawn(async move |entity, cx| {
                    let Ok(Ok(Some(paths))) = prompt.await else { return };
                    let Some(dir) = paths.into_iter().next() else { return };
                    entity
                        .update(cx, |this, cx| {
                            let s = dir.to_string_lossy().to_string();
                            this.update_slideshow(cx, |c| {
                                if !c.paths.contains(&s) {
                                    c.paths.push(s);
                                }
                            });
                        })
                        .ok();
                })
                .detach();
            }),
        );

        let list = v_flex().gap_1().children(cfg.paths.iter().enumerate().map(|(i, p)| {
            h_flex()
                .justify_between()
                .gap_2()
                .child(div().text_xs().truncate().child(p.clone()))
                .child(Button::new(("ss-rm", i)).xsmall().ghost().label("×").on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.update_slideshow(cx, |c| {
                            if i < c.paths.len() {
                                c.paths.remove(i);
                            }
                        });
                    },
                )))
        }));

        let trans_bar = h_flex().gap_1().children(SlideTransition::ALL.into_iter().map(|tr_kind| {
            Button::new(("ss-tr", tr_kind as usize))
                .xsmall()
                .ghost()
                .selected(cfg.transition == tr_kind)
                .label(tr_kind.label())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.update_slideshow(cx, |c| c.transition = tr_kind);
                }))
        }));

        let dur_bar = h_flex().gap_1().children([3000u32, 5000, 8000, 12000, 20000].into_iter().map(|ms| {
            Button::new(("ss-dur", ms as usize))
                .xsmall()
                .ghost()
                .selected(cfg.slide_duration_ms == ms)
                .label(format!("{}s", ms / 1000))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.update_slideshow(cx, |c| c.slide_duration_ms = ms);
                }))
        }));

        let vis_bar = h_flex().gap_1().children(SlideVisibilityBehavior::ALL.into_iter().map(|vb| {
            Button::new(("ss-vis", vb as usize))
                .xsmall()
                .ghost()
                .selected(cfg.visibility_behavior == vb)
                .label(match vb {
                    SlideVisibilityBehavior::StopRestart => tr("Reiniciar", "Restart"),
                    SlideVisibilityBehavior::PauseUnpause => tr("Pausar", "Pause"),
                    SlideVisibilityBehavior::AlwaysPlay => tr("Siempre", "Always"),
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.update_slideshow(cx, |c| c.visibility_behavior = vb);
                }))
        }));

        let controls = h_flex()
            .gap_1()
            .child(Button::new("ss-prev").xsmall().outline().label("◀").on_click(cx.listener(move |this, _, _, cx| {
                this.main.update(cx, |m, _| m.engine.slideshow_prev(&cfg_prev)).ok();
            })))
            .child(Button::new("ss-pause").xsmall().outline().label("⏯").on_click(cx.listener(move |this, _, _, cx| {
                this.main.update(cx, |m, _| m.engine.slideshow_toggle_pause(&cfg_pause)).ok();
            })))
            .child(Button::new("ss-next").xsmall().outline().label("▶").on_click(cx.listener(move |this, _, _, cx| {
                this.main.update(cx, |m, _| m.engine.slideshow_next(&cfg_next)).ok();
            })))
            .child(Button::new("ss-rst").xsmall().outline().label("↺").on_click(cx.listener(move |this, _, _, cx| {
                this.main.update(cx, |m, _| m.engine.slideshow_restart(&cfg_restart)).ok();
            })));

        vec![
            row(
                tr("Archivos", "Images"),
                v_flex().gap_2().child(h_flex().gap_2().child(add_files).child(add_folder)).child(list),
                app,
            ),
            row(tr("Transición", "Transition"), trans_bar, app),
            row(tr("Duración", "Slide Time"), dur_bar, app),
            row(
                tr("Opciones", "Options"),
                h_flex()
                    .gap_4()
                    .child(Switch::new("ss-loop").small().label(tr("Bucle", "Loop")).checked(cfg.looping).on_change(
                        cx.listener(|this, on: &bool, _, cx| {
                            let on = *on;
                            this.update_slideshow(cx, |c| c.looping = on);
                        }),
                    ))
                    .child(
                        Switch::new("ss-rand")
                            .small()
                            .label(tr("Aleatorio", "Randomize"))
                            .checked(cfg.randomize)
                            .on_change(cx.listener(|this, on: &bool, _, cx| {
                                let on = *on;
                                this.update_slideshow(cx, |c| c.randomize = on);
                            })),
                    ),
                app,
            ),
            row(tr("Al ocultarse", "Visibility"), vis_bar, app),
            row(tr("Controles", "Controls"), controls, app),
        ]
    }

    fn nested_scene_rows(&self, current_scene_id: u64, cx: &mut Context<Self>) -> Vec<Div> {
        let app: &App = cx;
        let (active_id, scenes): (u64, Vec<(u64, String)>) = self
            .main
            .read_with(cx, |m, _| {
                (m.config.active_scene().id, m.config.scenes.iter().map(|s| (s.id, s.name.clone())).collect())
            })
            .unwrap_or_default();
        let current_name = scenes
            .iter()
            .find(|(id, _)| *id == current_scene_id)
            .map(|(_, n)| n.clone())
            .unwrap_or_else(|| tr("Seleccionar escena", "Select scene").into());
        let entity = cx.entity().downgrade();
        let id = self.source_id;
        let picker = Button::new("nested-scene-pick").small().outline().label(current_name).dropdown_menu(
            move |mut menu, _, _| {
                for (sid, sname) in &scenes {
                    if *sid == active_id {
                        continue;
                    }
                    let e = entity.clone();
                    let sid = *sid;
                    menu = menu.item(PopupMenuItem::new(sname.clone()).on_click(move |_, _, cx| {
                        e.update(cx, |this, cx| {
                            this.main
                                .update(cx, |m, cx| {
                                    if let Some(SourceKind::Scene { scene_id }) = m.source_mut(id).map(|s| &mut s.kind) {
                                        *scene_id = sid;
                                        m.scene_changed(cx);
                                    }
                                })
                                .ok();
                            cx.notify();
                        })
                        .ok();
                    }));
                }
                menu
            },
        );
        vec![row(tr("Escena anidada", "Nested Scene"), picker, app)]
    }

    fn text_style_rows(&self, style: &TextStyle, cx: &mut Context<Self>) -> Vec<Div> {
        let app: &App = cx;
        let fonts = self.system_fonts.clone();
        let font_label = style
            .font_family
            .clone()
            .unwrap_or_else(|| tr("Predeterminada del sistema", "System Default").into());
        let entity = cx.entity().downgrade();
        let font_picker = Button::new("txt-font-pick").small().outline().label(font_label).dropdown_menu(
            move |mut menu, _, _| {
                let e0 = entity.clone();
                menu = menu.item(
                    PopupMenuItem::new(tr("Predeterminada del sistema", "System Default")).on_click(move |_, _, cx| {
                        e0.update(cx, |this, cx| this.update_text_style(cx, |s| s.font_family = None)).ok();
                    }),
                );
                for fam in fonts.iter().take(40) {
                    let e = entity.clone();
                    let fam_c = fam.clone();
                    menu = menu.item(PopupMenuItem::new(fam.clone()).on_click(move |_, _, cx| {
                        e.update(cx, |this, cx| this.update_text_style(cx, |s| s.font_family = Some(fam_c.clone())))
                            .ok();
                    }));
                }
                menu
            },
        );

        let align_bar = h_flex().gap_1().children(TextAlignConfig::ALL.into_iter().map(|al| {
            Button::new(("txt-al", al as usize))
                .xsmall()
                .ghost()
                .selected(style.align == al)
                .label(al.label())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.update_text_style(cx, |s| s.align = al);
                }))
        }));

        let browse_txt = Button::new("txt-file-pick").xsmall().outline().label(tr("Elegir archivo…", "Browse File…")).on_click(
            cx.listener(|_this, _, _, cx| {
                let prompt = cx.prompt_for_paths(PathPromptOptions {
                    files: true,
                    directories: false,
                    multiple: false,
                    prompt: Some(tr("Seleccionar archivo de texto", "Select text file").into()),
                });
                cx.spawn(async move |entity, cx| {
                    let Ok(Ok(Some(paths))) = prompt.await else { return };
                    let Some(p) = paths.into_iter().next() else { return };
                    entity
                        .update(cx, |this, cx| {
                            this.update_text_style(cx, |s| {
                                s.read_from_file = true;
                                s.file_path = Some(p.to_string_lossy().to_string());
                            });
                        })
                        .ok();
                })
                .detach();
            }),
        );

        vec![
            row(
                tr("Tipografía", "Font"),
                h_flex()
                    .gap_2()
                    .child(font_picker)
                    .child(Switch::new("txt-bold").small().label(tr("Negrita", "Bold")).checked(style.bold).on_change(
                        cx.listener(|this, on: &bool, _, cx| {
                            let on = *on;
                            this.update_text_style(cx, |s| s.bold = on);
                        }),
                    ))
                    .child(
                        Switch::new("txt-italic")
                            .small()
                            .label(tr("Cursiva", "Italic"))
                            .checked(style.italic)
                            .on_change(cx.listener(|this, on: &bool, _, cx| {
                                let on = *on;
                                this.update_text_style(cx, |s| s.italic = on);
                            })),
                    ),
                app,
            ),
            row(tr("Alineación", "Alignment"), align_bar, app),
            row(
                tr("Ajuste de línea", "Word Wrap"),
                h_flex()
                    .gap_2()
                    .child(
                        Switch::new("txt-wrap")
                            .small()
                            .label(tr("Activar", "Enable"))
                            .checked(style.word_wrap)
                            .on_change(cx.listener(|this, on: &bool, _, cx| {
                                let on = *on;
                                this.update_text_style(cx, |s| s.word_wrap = on);
                            })),
                    )
                    .children([400u32, 800, 1200, 1600].into_iter().map(|w| {
                        Button::new(("txt-ww", w as usize))
                            .xsmall()
                            .ghost()
                            .selected(style.wrap_width == w)
                            .label(format!("{w}px"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.update_text_style(cx, |s| s.wrap_width = w);
                            }))
                    })),
                app,
            ),
            row(
                tr("Contorno", "Outline"),
                v_flex()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Switch::new("txt-outline")
                                    .small()
                                    .label(tr("Activar", "Enable"))
                                    .checked(style.outline)
                                    .on_change(cx.listener(|this, on: &bool, _, cx| {
                                        let on = *on;
                                        this.update_text_style(cx, |s| s.outline = on);
                                    })),
                            )
                            .when(style.outline, |el| {
                                el.children([2.0f32, 4.0, 6.0, 8.0, 12.0].into_iter().map(|sz| {
                                    Button::new(("txt-out-sz", sz as usize))
                                        .xsmall()
                                        .ghost()
                                        .selected((style.outline_size - sz).abs() < 0.5)
                                        .label(format!("{}px", sz as u32))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.update_text_style(cx, |s| s.outline_size = sz);
                                        }))
                                }))
                            }),
                    )
                    .when(style.outline, |el| {
                        let swatches: &[u32] = &[0x000000, 0xFFFFFF, 0xFF3B30, 0x0A84FF, 0x30D158, 0xFFD60A, 0x7C6CFF];
                        el.child(h_flex().gap_1().items_center().children(swatches.iter().enumerate().map(
                            |(i, &c)| {
                                div()
                                    .id(("txt-out-col", i))
                                    .size(px(16.))
                                    .rounded_full()
                                    .cursor_pointer()
                                    .bg(rgb(c))
                                    .border_2()
                                    .border_color(if style.outline_rgb == c {
                                        palette::accent()
                                    } else {
                                        app.theme().border
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.update_text_style(cx, |s| s.outline_rgb = c);
                                    }))
                            },
                        )))
                    }),
                app,
            ),
            row(
                tr("Sombra", "Drop Shadow"),
                v_flex()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                Switch::new("txt-shadow")
                                    .small()
                                    .label(tr("Activar", "Enable"))
                                    .checked(style.drop_shadow)
                                    .on_change(cx.listener(|this, on: &bool, _, cx| {
                                        let on = *on;
                                        this.update_text_style(cx, |s| s.drop_shadow = on);
                                    })),
                            )
                            .when(style.drop_shadow, |el| {
                                el.children([2.0f32, 4.0, 6.0, 10.0].into_iter().map(|off| {
                                    Button::new(("txt-sh-off", off as usize))
                                        .xsmall()
                                        .ghost()
                                        .selected((style.shadow_offset_x - off).abs() < 0.5)
                                        .label(format!("{}px", off as u32))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.update_text_style(cx, |s| {
                                                s.shadow_offset_x = off;
                                                s.shadow_offset_y = off;
                                            });
                                        }))
                                }))
                            }),
                    )
                    .when(style.drop_shadow, |el| {
                        let swatches: &[u32] = &[0x000000, 0x1C1C1E, 0x0A84FF, 0x7C6CFF, 0xFF3B30];
                        el.child(h_flex().gap_1().items_center().children(swatches.iter().enumerate().map(
                            |(i, &c)| {
                                div()
                                    .id(("txt-sh-col", i))
                                    .size(px(16.))
                                    .rounded_full()
                                    .cursor_pointer()
                                    .bg(rgb(c))
                                    .border_2()
                                    .border_color(if style.shadow_rgb == c {
                                        palette::accent()
                                    } else {
                                        app.theme().border
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.update_text_style(cx, |s| s.shadow_rgb = c);
                                    }))
                            },
                        )))
                    }),
                app,
            ),
            row(
                tr("Leer de archivo", "Read from File"),
                h_flex()
                    .gap_2()
                    .child(
                        Switch::new("txt-file-mode")
                            .small()
                            .checked(style.read_from_file)
                            .on_change(cx.listener(|this, on: &bool, _, cx| {
                                let on = *on;
                                this.update_text_style(cx, |s| s.read_from_file = on);
                            })),
                    )
                    .child(browse_txt)
                    .when_some(style.file_path.as_ref(), |el, fp| el.child(div().text_xs().truncate().child(fp.clone()))),
                app,
            ),
        ]
    }

    /// Cambia la pantalla capturada. Si la fuente se llamaba como la pantalla
    /// anterior, pasa a llamarse como la nueva.
    fn set_screen(&mut self, screen_id: u32, window: &mut Window, cx: &mut Context<Self>) {
        let screens = self.screens.clone().unwrap_or_default();
        let title_of = |id: u32| screens.iter().find(|s| s.id == id).map(|s| s.title.clone());
        let id = self.source_id;
        let renamed = self
            .main
            .update(cx, |m, cx| {
                let source = m.source_mut(id)?;
                let SourceKind::Display { display_id, uuid, restore_token, .. } = &mut source.kind else { return None };
                let chosen = screens.iter().find(|s| s.id == screen_id).and_then(|s| s.uuid.clone());
                if *display_id == screen_id && *uuid == chosen {
                    return None;
                }
                let previous = screens.iter().find(|s| s.is(*display_id, uuid.as_deref())).map(|s| s.title.clone());
                devices::clear_portal_restore_token(false, *display_id);
                devices::clear_portal_restore_token(false, screen_id);
                *display_id = screen_id;
                *uuid = chosen;
                *restore_token = None;
                let renamed = title_of(screen_id).filter(|_| previous.as_deref() == Some(source.name.as_str()));
                if let Some(name) = &renamed {
                    source.name = name.clone();
                }
                m.scene_changed(cx);
                renamed
            })
            .ok()
            .flatten();
        if let Some(name) = renamed {
            self.name.update(cx, |s, cx| s.set_value(name, window, cx));
        }
        cx.notify();
    }

    fn set_cursor(&mut self, on: bool, cx: &mut Context<Self>) {
        let id = self.source_id;
        self.main
            .update(cx, |m, cx| {
                if let Some(SourceKind::Display { show_cursor, .. }) = m.source_mut(id).map(|s| &mut s.kind) {
                    *show_cursor = on;
                    m.scene_changed(cx);
                }
            })
            .ok();
        cx.notify();
    }

    fn change_portal_window(&mut self, cx: &mut Context<Self>) {
        let id = self.source_id;
        self.main
            .update(cx, |m, cx| {
                if let Some(SourceKind::Window { window_id, restore_token, .. }) =
                    m.source_mut(id).map(|s| &mut s.kind)
                {
                    devices::clear_portal_restore_token(true, *window_id);
                    *window_id = next_portal_window_id();
                    *restore_token = None;
                    m.scene_changed(cx);
                }
            })
            .ok();
        cx.notify();
    }

    fn window_row(&self, title: &str, cx: &Context<Self>) -> Div {
        let app: &App = cx;
        let muted = app.theme().muted_foreground;
        let btn = Button::new("change-portal-window")
            .outline()
            .small()
            .label(tr("Cambiar ventana…", "Change Window…"))
            .on_click(cx.listener(|this, _, _, cx| this.change_portal_window(cx)));
        row(
            tr("Ventana", "Window"),
            v_flex()
                .gap_1()
                .child(h_flex().gap_3().items_center().child(btn).child(div().text_xs().text_color(muted).child(title.to_string())))
                .child(div().text_xs().text_color(muted).child(tr(
                    "Abre el selector nativo de XDG Desktop Portal para elegir otra ventana de Wayland.",
                    "Opens the native XDG Desktop Portal picker to choose another Wayland window.",
                ))),
            app,
        )
    }

    fn load_cameras(cx: &mut Context<Self>) -> Task<()> {
        let load = cx.background_spawn(async { devices::list_cameras() });
        cx.spawn(async move |this, cx| {
            let cameras = load.await;
            this.update(cx, |this, cx| {
                this.cameras = Some(cameras.into());
                cx.notify();
            }).ok();
        })
    }

    fn set_camera(&mut self, id: &str, cx: &mut Context<Self>) {
        self.main.update(cx, |m, cx| {
            if let Some(SourceKind::Camera { device_id }) = m.source_mut(self.source_id).map(|s| &mut s.kind)
                && device_id != id
            {
                id.clone_into(device_id);
                m.scene_changed(cx);
            }
        }).ok();
        cx.notify();
    }

    fn camera_row(&self, device_id: &str, cx: &Context<Self>) -> Div {
        let default = tr("Predeterminado del sistema", "System default");
        let cameras = self.cameras.as_deref().unwrap_or_default();
        let label = if self.cameras.is_none() {
            tr("Buscando dispositivos…", "Looking for devices…")
        } else if device_id.is_empty() {
            default
        } else {
            cameras
                .iter()
                .find(|d| d.id == device_id)
                .map(|d| d.name.as_str())
                .unwrap_or(tr("Dispositivo desconectado", "Device disconnected"))
        };
        let devices = self.cameras.clone();
        let current = device_id.to_owned();
        let editor = cx.entity().downgrade();
        let picker = Button::new("camera-picker")
            .outline()
            .small()
            .label(label.to_owned())
            .dropdown_caret(true)
            .disabled(self.cameras.is_none())
            .dropdown_menu(move |mut menu, _, _| {
                let cameras = devices.as_deref().unwrap_or_default();
                let options = std::iter::once(("", default)).chain(cameras.iter().map(|d| (d.id.as_str(), d.name.as_str())));
                for (id, name) in options {
                    let (editor, id) = (editor.clone(), id.to_owned());
                    menu = menu.item(PopupMenuItem::new(name.to_owned()).checked(id == current).on_click(move |_, _, cx| {
                        editor.update(cx, |this, cx| this.set_camera(&id, cx)).ok();
                    }));
                }
                let editor = editor.clone();
                menu.separator().item(PopupMenuItem::new(tr("Actualizar dispositivos", "Refresh devices")).on_click(move |_, _, cx| {
                    editor.update(cx, |this, cx| {
                        this.cameras = None;
                        this.cameras_task = Some(Self::load_cameras(cx));
                        cx.notify();
                    }).ok();
                }))
            });
        row(tr("Dispositivo de vídeo", "Video device"), v_flex().gap_1()
            .child(h_flex().debug_selector(|| "camera-picker".into()).child(picker))
            .when(self.cameras.is_some() && cameras.is_empty(), |el| {
                el.child(div().text_xs().text_color(cx.theme().muted_foreground).child(tr("No se detectan cámaras ni capturadoras.", "No cameras or capture cards detected.")))
            }), cx)
    }

    /// Selector de pantalla y cursor de una captura de pantalla.
    fn screen_row(&self, display_id: u32, uuid: Option<&str>, cursor: bool, cx: &Context<Self>) -> Div {
        let app: &App = cx;
        let muted = app.theme().muted_foreground;
        let current = self.screens.as_ref().map(|screens| screens.iter().find(|s| s.is(display_id, uuid)));
        let current_id = current.flatten().map(|s| s.id);
        let (label, detail): (String, Option<String>) = match current {
            None => (tr("Buscando pantallas…", "Looking for screens…").into(), None),
            Some(Some(screen)) => (screen.title.clone(), Some(screen.detail.clone())),
            Some(None) => (
                tr("Pantalla no conectada", "Screen not connected").into(),
                Some(
                    tr(
                        "No se captura otra en su lugar: aparece en cuanto vuelva.",
                        "No other screen is captured instead: it shows up as soon as it's back.",
                    )
                    .into(),
                ),
            ),
        };
        let options = self.screens.clone().unwrap_or_default();
        let editor = cx.entity().downgrade();
        let picker = Button::new("screen-picker")
            .outline()
            .small()
            .label(label)
            .dropdown_caret(true)
            .disabled(options.is_empty())
            .dropdown_menu(move |mut menu, _, _| {
                for screen in &options {
                    let (editor, screen_id) = (editor.clone(), screen.id);
                    let item = PopupMenuItem::new(format!("{} · {}", screen.title, screen.detail))
                        .checked(Some(screen.id) == current_id)
                        .on_click(move |_, window, cx| {
                            editor.update(cx, |this, cx| this.set_screen(screen_id, window, cx)).ok();
                        });
                    menu = menu.item(item);
                }
                menu
            });
        let cursor = Switch::new("screen-cursor")
            .small()
            .label(tr("Mostrar cursor", "Show cursor"))
            .checked(cursor)
            .on_change(cx.listener(|this, on: &bool, _, cx| this.set_cursor(*on, cx)));
        row(
            "Monitor",
            v_flex()
                .gap_1()
                .child(h_flex().gap_4().child(picker).child(cursor))
                .when_some(detail, |el, detail| el.child(div().text_xs().text_color(muted).child(detail))),
            app,
        )
    }

    /// Quita el recorte y refleja la nueva geometría en todos los campos.
    fn reset_crop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.source_id;
        self.main.update(cx, |m, cx| m.set_crop(id, Crop::default(), cx)).ok();
        for state in self.crop.iter().flatten() {
            state.update(cx, |s, cx| s.set_value("0", window, cx));
        }
        self.reload_rect(window, cx);
    }

    /// Tras «ajustar» o «centrar», refleja en los campos la geometría resultante.
    fn reload_rect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(main) = self.main.upgrade() else { return };
        let Some(source) = main.read(cx).source(self.source_id) else { return };
        for (state, value) in self.rect.iter().zip([source.x, source.y, source.w, source.h]) {
            state.update(cx, |s, cx| s.set_value(format!("{value:.0}"), window, cx));
        }
    }

    /// Cambios de la cuenta atrás que no pasan por un campo de texto (botones, menús).
    fn update_countdown(&mut self, edit: impl FnOnce(&mut Countdown), window: &mut Window, cx: &mut Context<Self>) {
        let id = self.source_id;
        let resized = self.main.update(cx, |m, cx| m.edit_countdown(id, edit, cx)).unwrap_or(false);
        if resized {
            self.reload_rect(window, cx);
        }
        cx.notify();
    }

    fn set_duration(&mut self, secs: u64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(fields) = &self.countdown {
            for (state, value) in fields.duration.iter().zip([secs / 3600, (secs / 60) % 60, secs % 60]) {
                state.update(cx, |s, cx| s.set_value(value.to_string(), window, cx));
            }
        }
        self.update_countdown(move |c| c.duration_secs = secs, window, cx);
    }

    fn countdown_rows(&self, c: &Countdown, cx: &Context<Self>) -> Vec<Div> {
        let (Some(f), Some(size), Some(color)) = (&self.countdown, &self.font_size, &self.color) else {
            return Vec::new();
        };
        let app: &App = cx;
        let muted = app.theme().muted_foreground;
        let editor = cx.entity().downgrade();
        let now = now_ms();
        let clock = c.clock_text(now);
        let (status, toggle_label, toggle_icon) = match c.state {
            CountdownState::Stopped => (trf!("Parada · {clock}", "Stopped · {clock}"), tr("Iniciar", "Start"), AppIcon::Play),
            _ if c.is_finished(now) => (tr("Terminada", "Finished").to_string(), tr("Volver a empezar", "Start over"), AppIcon::Play),
            CountdownState::Running { .. } => (trf!("En marcha · {clock}", "Running · {clock}"), tr("Pausar", "Pause"), AppIcon::Pause),
            CountdownState::Paused { .. } => (trf!("En pausa · {clock}", "Paused · {clock}"), tr("Reanudar", "Resume"), AppIcon::Play),
        };
        let stopped = c.state == CountdownState::Stopped;
        let unit = |label: &'static str| div().text_xs().text_color(muted).child(label);
        let presets = [1u64, 5, 10, 15, 30].map(|min| {
            Button::new(("countdown-preset", min as usize)).xsmall().ghost().label(format!("{min} min")).on_click(
                cx.listener(move |this, _: &ClickEvent, window, cx| this.set_duration(min * 60, window, cx)),
            )
        });
        let style = &c.style;
        vec![
            row(
                tr("Duración", "Duration"),
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Input::new(&f.duration[0]).suffix(unit("h")))
                            .child(Input::new(&f.duration[1]).suffix(unit("min")))
                            .child(Input::new(&f.duration[2]).suffix(unit("s"))),
                    )
                    .child(h_flex().gap_1().children(presets))
                    .when(!stopped, |el| {
                        el.child(div().text_xs().text_color(muted).child(tr("La nueva duración se aplica al reiniciar.", "The new duration applies on reset.")))
                    }),
                app,
            ),
            row(
                "Control",
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("countdown-toggle").small().primary().icon(toggle_icon.icon()).label(toggle_label).on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                let now = now_ms();
                                this.update_countdown(move |c| c.toggle(now), window, cx);
                            }),
                        ),
                    )
                    .child(
                        Button::new("countdown-reset")
                            .small()
                            .outline()
                            .icon(AppIcon::RotateCcw.icon())
                            .label(tr("Reiniciar", "Reset"))
                            .disabled(stopped)
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.update_countdown(Countdown::reset, window, cx)
                            })),
                    )
                    .child(div().flex_1().text_sm().text_right().child(status)),
                app,
            ),
            row(
                tr("Al mostrar", "When shown"),
                v_flex()
                    .gap_2()
                    .child(
                        Switch::new("countdown-auto-start")
                            .small()
                            .label(tr("Iniciar automáticamente al mostrar", "Start automatically when shown"))
                            .checked(c.auto_start)
                            .on_change(cx.listener(|this, on: &bool, window, cx| {
                                let on = *on;
                                this.update_countdown(move |c| c.auto_start = on, window, cx);
                            })),
                    )
                    .child(
                        Switch::new("countdown-auto-reset")
                            .small()
                            .label(tr("Reiniciar automáticamente al mostrar", "Reset automatically when shown"))
                            .checked(c.auto_reset)
                            .on_change(cx.listener(|this, on: &bool, window, cx| {
                                let on = *on;
                                this.update_countdown(move |c| c.auto_reset = on, window, cx);
                            })),
                    ),
                app,
            ),
            row(tr("Texto antes", "Text before"), Input::new(&f.prefix), app),
            row(tr("Al terminar", "When finished"), Input::new(&f.end_text), app),
            row(
                tr("Formato", "Format"),
                countdown_picker(
                    "countdown-format",
                    editor.clone(),
                    CountdownFormat::ALL.map(|v| (v.label(), v)).to_vec(),
                    style.format,
                    |c, v| c.style.format = v,
                ),
                app,
            ),
            row(
                tr("Letra", "Font"),
                h_flex()
                    .gap_2()
                    .child(countdown_picker(
                        "countdown-font",
                        editor.clone(),
                        CountdownFont::ALL.map(|v| (v.label(), v)).to_vec(),
                        style.font,
                        |c, v| c.style.font = v,
                    ))
                    .child(countdown_picker(
                        "countdown-weight",
                        editor,
                        CountdownWeight::ALL.map(|v| (v.label(), v)).to_vec(),
                        style.weight,
                        |c, v| c.style.weight = v,
                    ))
                    .child(div().w(px(110.)).flex_none().child(Input::new(size).suffix(unit("px")))),
                app,
            ),
            color_row("Color", color, app),
            row(
                tr("Fondo", "Background"),
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Switch::new("countdown-bg").small().checked(style.background).on_change(cx.listener(
                                |this, on: &bool, window, cx| {
                                    let on = *on;
                                    this.update_countdown(move |c| c.style.background = on, window, cx);
                                },
                            )))
                            .child(div().text_xs().text_color(muted).child(if style.background {
                                tr("Caja redondeada detrás del texto", "Rounded box behind the text")
                            } else {
                                tr("Sin fondo", "No background")
                            })),
                    )
                    .when(style.background, |el| {
                        el.child(color_input(&f.bg_color, app))
                            .child(
                                h_flex()
                                    .gap_3()
                                    .child(div().flex_1().child(Slider::new(&f.bg_opacity)))
                                    .child(div().w(px(40.)).text_xs().child(trf!("{:.0} %", "{:.0}%", style.bg_opacity * 100.))),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(Input::new(&f.bg_radius).prefix(unit(tr("Radio", "Radius"))).suffix(unit("px")))
                                    .child(Input::new(&f.bg_padding).prefix(unit(tr("Margen", "Padding"))).suffix(unit("px"))),
                            )
                    }),
                app,
            ),
        ]
    }
}

/// Desplegable para elegir un valor de estilo de la cuenta atrás.
fn countdown_picker<T: Copy + PartialEq + 'static>(
    id: &'static str,
    editor: WeakEntity<SourceEditor>,
    options: Vec<(&'static str, T)>,
    current: T,
    set: fn(&mut Countdown, T),
) -> AnyElement {
    picker(id, options, current, move |value, window, cx| {
        editor.update(cx, |this, cx| this.update_countdown(|c| set(c, value), window, cx)).ok();
    })
}

/// Nombre visible de un estilo de `ChatFeed::PRESETS` (el original, en
/// español, sigue sirviendo de identificador).
fn chat_preset_label(name: &'static str) -> &'static str {
    match name {
        "Burbujas" => tr("Burbujas", "Bubbles"),
        "Transparente" => tr("Transparente", "Transparent"),
        "Claro" => tr("Claro", "Light"),
        other => other,
    }
}

/// Desplegable para elegir un valor.
fn picker<T: Copy + PartialEq + 'static>(
    id: &'static str,
    options: Vec<(&'static str, T)>,
    current: T,
    set: impl Fn(T, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let label = options.iter().find(|(_, v)| *v == current).map(|(l, _)| *l).unwrap_or("—");
    let set = Rc::new(set);
    Button::new(id)
        .outline()
        .small()
        .label(label)
        .dropdown_caret(true)
        .dropdown_menu(move |mut menu, _, _| {
            for (label, value) in options.iter().copied() {
                let set = set.clone();
                menu = menu.item(
                    PopupMenuItem::new(label).checked(value == current).on_click(move |_, window, cx| set(value, window, cx)),
                );
            }
            menu
        })
        .into_any_element()
}

/// Muestra del color + campo hexadecimal (avisa si no es válido).
fn color_input(state: &Entity<InputState>, cx: &App) -> Div {
    let valid = parse_hex_color(&state.read(cx).value());
    let swatch: Option<Hsla> = valid.map(|v| rgb(v).into());
    let theme = cx.theme();
    h_flex()
        .gap_2()
        .child(
            div()
                .size(px(28.))
                .flex_none()
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.border)
                .when_some(swatch, |el, c| el.bg(c)),
        )
        .child(Input::new(state))
        .when(valid.is_none(), |el| el.child(div().text_xs().text_color(palette::warn()).child(tr("Usa #RRGGBB", "Use #RRGGBB"))))
}

fn color_row(label: &'static str, state: &Entity<InputState>, cx: &App) -> Div {
    row(label, color_input(state, cx), cx)
}

fn row(label: &'static str, control: impl IntoElement, _cx: &App) -> Div {
    let p = super::theme::current();
    h_flex()
        .gap_3()
        .items_center()
        .child(
            div()
                .w(px(100.))
                .flex_none()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text_secondary)
                .child(label),
        )
        .child(div().flex_1().min_w_0().child(control))
}

impl Render for SourceEditor {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let opacity = self.opacity.read(cx).value().start();
        let id = self.source_id;
        // Una sola copia de la fuente por render (la ventana puede rehacer este
        // diálogo con cada frame del preview).
        let main = self.main.upgrade();
        let current = main.as_ref().and_then(|main| main.read(cx).source(id));
        // Tamaño original y recorte actual, para orientar al usuario.
        let native = main.as_ref().and_then(|main| main.read(cx).engine.native_size(id));
        let crop = current.as_ref().map(|s| s.crop).unwrap_or_default();
        let cropped = !crop.is_empty();
        let crop_hint = match native {
            Some(n) => {
                let (vw, vh) = crop.visible(n);
                trf!("Original {:.0}×{:.0} · visible {vw:.0}×{vh:.0}", "Original {:.0}×{:.0} · visible {vw:.0}×{vh:.0}", n.0, n.1)
            }
            None => tr("Esperando la primera imagen de la fuente…", "Waiting for the source's first frame…").to_string(),
        };
        let kind = current.as_ref().map(|s| &s.kind);
        // La cuenta atrás tiene su propia sección (incluye tamaño y color de letra).
        let countdown = match kind {
            Some(SourceKind::Countdown(c)) if self.countdown.is_some() => Some(c),
            _ => None,
        };
        let is_countdown = countdown.is_some();
        let video = match kind {
            Some(SourceKind::Video { looping, muted, .. }) => Some((*looping, *muted)),
            _ => None,
        };
        let countdown_rows = countdown.map(|c| self.countdown_rows(c, cx)).unwrap_or_default();
        let chat_rows = match kind {
            Some(SourceKind::ChatFeed(feed)) => self.chat_rows(feed, cx),
            _ => Vec::new(),
        };
        let browser_rows = match kind {
            Some(SourceKind::Browser(b)) => self.browser_rows(b, cx),
            _ => Vec::new(),
        };
        let alert_rows = match kind {
            Some(SourceKind::TwitchAlerts(style)) => self.alert_rows(style, cx),
            _ => Vec::new(),
        };
        let audio_src_rows = match kind {
            Some(SourceKind::AudioSource(cfg)) => self.audio_source_rows(cfg, cx),
            _ => Vec::new(),
        };
        let slideshow_rows = match kind {
            Some(SourceKind::ImageSlideShow(cfg)) => self.slideshow_rows(cfg, cx),
            _ => Vec::new(),
        };
        let nested_scene_rows = match kind {
            Some(SourceKind::Scene { scene_id }) => self.nested_scene_rows(*scene_id, cx),
            _ => Vec::new(),
        };
        let obs_plugin_rows = self
            .obs_props
            .as_ref()
            .map(|view| vec![view.clone().into_any_element()])
            .unwrap_or_default();
        let camera_extra_rows = match (&current, kind) {
            (Some(src), Some(SourceKind::Camera { device_id })) => {
                self.camera_extra_rows(device_id, &src.camera_settings, cx)
            }
            _ => Vec::new(),
        };
        let video_extra_rows = match (&current, kind) {
            (Some(src), Some(SourceKind::Video { path, .. })) => self.video_extra_rows(path, &src.media_options, cx),
            _ => Vec::new(),
        };
        let text_style_rows = match (&current, kind) {
            (Some(src), Some(SourceKind::Text { .. })) => self.text_style_rows(&src.text_style, cx),
            _ => Vec::new(),
        };
        let effect_rows = current.as_ref().map(|s| self.effect_rows(&s.kind, &s.effects, cx)).unwrap_or_default();
        let device_row = match kind {
            Some(SourceKind::Camera { device_id }) => Some(self.camera_row(device_id, cx)),
            Some(SourceKind::Display { display_id, show_cursor, uuid, .. }) => {
                Some(self.screen_row(*display_id, uuid.as_deref(), *show_cursor, cx))
            }
            Some(SourceKind::Window { title, .. }) if devices::uses_portal_window_picker() => {
                Some(self.window_row(title, cx))
            }
            _ => None,
        };
        let obs_vfilter_row = current.as_ref().filter(|s| s.kind.supports_effects()).map(|s| {
            let count = s.obs_video_filters.iter().filter(|f| f.enabled).count();
            let main = self.main.clone();
            let sid = self.source_id;
            let label = if count > 0 {
                trf!("Filtros de vídeo OBS ({count})…", "OBS Video Filters ({count})…")
            } else {
                tr("Filtros de vídeo OBS…", "OBS Video Filters…").to_string()
            };
            row(
                tr("Filtros OBS", "OBS Filters"),
                Button::new("open-obs-video-filters")
                    .outline()
                    .xsmall()
                    .icon(gpui_kit::component::IconName::Settings2)
                    .label(label)
                    .on_click(move |_, window, cx| {
                        let _ = main.update(cx, |m, cx| super::video_filters::open(m, sid, window, cx));
                    }),
                cx,
            )
        });
        let p = super::theme::current();
        let app: &App = cx;

        let general_card = super::components::bento_card()
            .child(super::components::card_header(
                tr("Fuente y propiedades", "Source & Properties"),
                current
                    .as_ref()
                    .map(|s| {
                        super::components::micro_tag(
                            s.kind.type_label(),
                            p.accent_hover,
                            p.accent_soft,
                        )
                    })
                    .unwrap_or_else(|| div()),
            ))
            .child(
                v_flex()
                    .p_3()
                    .gap_2p5()
                    .child(row(tr("Nombre", "Name"), Input::new(&self.name), app))
                    .children(device_row)
                    .children(camera_extra_rows)
                    .children(audio_src_rows)
                    .children(slideshow_rows)
                    .children(nested_scene_rows)
                    .children(obs_plugin_rows)
                    .children(obs_vfilter_row)
                    .children(countdown_rows)
                    .children(chat_rows)
                    .children(alert_rows)
                    .when_some(self.text.as_ref(), |el, text| {
                        el.child(row(tr("Texto", "Text"), Input::new(text), app))
                    })
                    .children(text_style_rows)
                    .when(!is_countdown, |el| {
                        el.when_some(self.font_size.as_ref(), |el, size| {
                            el.child(row(tr("Tamaño (px)", "Size (px)"), Input::new(size), app))
                        })
                        .when_some(self.color.as_ref(), |el, color| el.child(color_row("Color", color, app)))
                    })
                    .when_some(self.path.as_ref(), |el, path| {
                        el.child(row(tr("Archivo / URL", "File / URL"), Input::new(path), app))
                    })
                    .children(browser_rows)
                    .when_some(video, |el, (looping, muted)| {
                        el.child(row(
                            tr("Reproducción", "Playback"),
                            h_flex()
                                .gap_4()
                                .child(
                                    Switch::new("video-loop")
                                        .small()
                                        .label(tr("Repetir en bucle", "Loop"))
                                        .checked(looping)
                                        .on_change(cx.listener(move |this, on: &bool, _, cx| {
                                            let on = *on;
                                            this.update_video(cx, |looping, _| *looping = on);
                                        })),
                                )
                                .child(
                                    Switch::new("video-mute")
                                        .small()
                                        .label(tr("Silenciar audio", "Mute audio"))
                                        .checked(muted)
                                        .on_change(cx.listener(move |this, on: &bool, _, cx| {
                                            let on = *on;
                                            this.update_video(cx, |_, muted| *muted = on);
                                        })),
                                ),
                            app,
                        ))
                    })
                    .children(video_extra_rows),
            );

        let transform_card = super::components::bento_card()
            .child(super::components::card_header(
                tr("Geometría y opacidad", "Transform & Opacity"),
                super::components::micro_tag(
                    trf!("{:.0}%", "{:.0}%", opacity * 100.),
                    p.text_secondary,
                    p.surface_raised,
                ),
            ))
            .child(
                v_flex()
                    .p_3()
                    .gap_2p5()
                    .child(row(
                        tr("Posición", "Position"),
                        h_flex()
                            .gap_2()
                            .child(Input::new(&self.rect[0]).prefix(div().text_xs().text_color(p.text_muted).child("X")))
                            .child(Input::new(&self.rect[1]).prefix(div().text_xs().text_color(p.text_muted).child("Y"))),
                        app,
                    ))
                    .child(row(
                        tr("Tamaño", "Size"),
                        h_flex()
                            .gap_2()
                            .child(Input::new(&self.rect[2]).prefix(div().text_xs().text_color(p.text_muted).child(tr("An", "W"))))
                            .child(Input::new(&self.rect[3]).prefix(div().text_xs().text_color(p.text_muted).child(tr("Al", "H")))),
                        app,
                    ))
                    .when_some(self.crop.as_ref(), |el, [left, top, right, bottom]| {
                        el.child(row(
                            tr("Recorte (px)", "Crop (px)"),
                            v_flex()
                                .gap_1()
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .child(Input::new(left).prefix(div().text_xs().text_color(p.text_muted).child(tr("Izq", "L"))))
                                        .child(Input::new(top).prefix(div().text_xs().text_color(p.text_muted).child(tr("Arr", "T"))))
                                        .child(Input::new(right).prefix(div().text_xs().text_color(p.text_muted).child(tr("Der", "R"))))
                                        .child(Input::new(bottom).prefix(div().text_xs().text_color(p.text_muted).child(tr("Abj", "B")))),
                                )
                                .child(div().text_xs().text_color(p.text_secondary).child(crop_hint))
                                .child(div().text_size(px(11.)).text_color(p.text_muted).child(tr(
                                    "En el preview: arrastra los tiradores laterales, o ⌥ + esquina.",
                                    "In the preview: drag the side handles, or ⌥ + corner.",
                                ))),
                            app,
                        ))
                    })
                    .child(row(
                        tr("Opacidad", "Opacity"),
                        h_flex()
                            .gap_3()
                            .items_center()
                            .child(div().flex_1().child(Slider::new(&self.opacity)))
                            .child(super::components::micro_tag(
                                trf!("{:.0} %", "{:.0}%", opacity * 100.),
                                p.text_primary,
                                p.surface_raised,
                            )),
                        app,
                    )),
            );

        let has_effects = !effect_rows.is_empty();
        let arrange_bar = super::components::bento_card()
            .child(super::components::card_header(
                tr("Ajuste rápido", "Quick Arrange"),
                div(),
            ))
            .child(
                h_flex()
                    .p_3()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        super::components::pill_action(
                            "fit",
                            None,
                            tr("Ajustar al lienzo", "Fit to canvas"),
                            super::components::PillTone::Secondary,
                            28.,
                        )
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.main.update(cx, |m, cx| m.fit_to_canvas(id, cx)).ok();
                            this.reload_rect(window, cx);
                        })),
                    )
                    .child(
                        super::components::pill_action(
                            "center",
                            None,
                            tr("Centrar", "Center"),
                            super::components::PillTone::Secondary,
                            28.,
                        )
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.main.update(cx, |m, cx| m.center_source(id, cx)).ok();
                            this.reload_rect(window, cx);
                        })),
                    )
                    .when(is_countdown, |el| {
                        let tip: SharedString = tr(
                            "Caja al tamaño de la letra (1:1), sin escalar",
                            "Box at the font size (1:1), unscaled",
                        )
                        .into();
                        el.child(
                            super::components::pill_action(
                                "actual-size",
                                None,
                                tr("Tamaño real", "Actual size"),
                                super::components::PillTone::Secondary,
                                28.,
                            )
                            .tooltip(move |window, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                            })
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.main.update(cx, |m, cx| m.countdown_actual_size(id, cx)).ok();
                                this.reload_rect(window, cx);
                            })),
                        )
                    })
                    .when(self.crop.is_some(), |el| {
                        el.child(
                            super::components::pill_action(
                                "reset-crop",
                                None,
                                tr("Quitar recorte", "Remove crop"),
                                super::components::PillTone::Ghost,
                                28.,
                            )
                            .when(!cropped, |b| b.opacity(0.4))
                            .when(cropped, |b| {
                                b.on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.reset_crop(window, cx)))
                            }),
                        )
                    }),
            );

        v_flex()
            .gap_3()
            .child(general_card)
            .child(transform_card)
            .when(has_effects, |el| {
                el.child(
                    super::components::bento_card()
                        .child(super::components::card_header(tr("Efectos", "Effects"), div()))
                        .child(v_flex().p_3().gap_2p5().children(effect_rows)),
                )
            })
            .child(arrange_bar)
    }
}

pub fn edit_source(m: &mut MainView, id: u64, window: &mut Window, cx: &mut Context<MainView>) {
    let main = cx.entity().downgrade();
    let Some(source) = m.source(id) else { return };
    let title = format!("{} · {}", source.kind.type_label(), source.name);
    let entity = cx.new(|cx| SourceEditor::new(m, id, source, main, window, cx));
    // Cacheado: la capa de diálogos se rehace con cada frame del preview.
    let body = cx.new(|_| super::measured::Measured::new(entity));
    window.open_dialog(cx, move |dialog, window, cx| {
        let max_h = (window.viewport_size().height - px(160.)).min(px(580.)).max(px(260.));
        dialog
            .title(title.clone())
            .w(px(560.))
            .child(div().max_h(max_h).pr(px(14.)).overflow_y_scrollbar().child(super::measured::Measured::element(&body, cx)))
            .footer(DialogFooter::new().child(DialogClose::new().trigger(|b: Button| b.primary().label(tr("Hecho", "Done")))))
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotDialogMode {
    New,
    Duplicate,
    Rename,
}

pub fn profile_name_dialog(m: &mut MainView, mode: SlotDialogMode, window: &mut Window, cx: &mut Context<MainView>) {
    let current = m.active_profile_label();
    let (title, ok_label, initial) = match mode {
        SlotDialogMode::New => (tr("Nuevo perfil", "New Profile"), tr("Crear", "Create"), String::new()),
        SlotDialogMode::Duplicate => (
            tr("Duplicar perfil", "Duplicate Profile"),
            tr("Duplicar", "Duplicate"),
            format!("{current} (2)"),
        ),
        SlotDialogMode::Rename => (tr("Renombrar perfil", "Rename Profile"), tr("Renombrar", "Rename"), current),
    };
    let input = cx.new(|cx| {
        InputState::new(window, cx)
            .default_value(initial)
            .placeholder(tr("Nombre del perfil", "Profile name"))
    });
    let main = cx.entity().downgrade();
    input.update(cx, |state, cx| state.focus(window, cx));
    window.open_dialog(cx, move |dialog, _, _| {
        let (input2, main) = (input.clone(), main.clone());
        dialog
            .title(title)
            .w(px(420.))
            .child(Input::new(&input))
            .footer(
                DialogFooter::new()
                    .child(DialogClose::new().trigger(|b: Button| b.label(tr("Cancelar", "Cancel"))))
                    .child(DialogAction::new().child(Button::new("profile-slot-ok").primary().label(ok_label))),
            )
            .on_ok(move |_, window, cx| {
                let name = input2.read(cx).value().trim().to_string();
                if name.is_empty() {
                    return false;
                }
                main.update(cx, |m, cx| match mode {
                    SlotDialogMode::New => m.new_profile(name, window, cx),
                    SlotDialogMode::Duplicate => m.duplicate_profile(name, window, cx),
                    SlotDialogMode::Rename => m.rename_active_profile(name, window, cx),
                })
                .ok();
                true
            })
    });
}

pub fn collection_name_dialog(m: &mut MainView, mode: SlotDialogMode, window: &mut Window, cx: &mut Context<MainView>) {
    let current = m.active_collection_label();
    let (title, ok_label, initial) = match mode {
        SlotDialogMode::New => (
            tr("Nueva colección de escenas", "New Scene Collection"),
            tr("Crear", "Create"),
            String::new(),
        ),
        SlotDialogMode::Duplicate => (
            tr("Duplicar colección de escenas", "Duplicate Scene Collection"),
            tr("Duplicar", "Duplicate"),
            format!("{current} (2)"),
        ),
        SlotDialogMode::Rename => (
            tr("Renombrar colección de escenas", "Rename Scene Collection"),
            tr("Renombrar", "Rename"),
            current,
        ),
    };
    let input = cx.new(|cx| {
        InputState::new(window, cx)
            .default_value(initial)
            .placeholder(tr("Nombre de la colección", "Collection name"))
    });
    let main = cx.entity().downgrade();
    input.update(cx, |state, cx| state.focus(window, cx));
    window.open_dialog(cx, move |dialog, _, _| {
        let (input2, main) = (input.clone(), main.clone());
        dialog
            .title(title)
            .w(px(420.))
            .child(Input::new(&input))
            .footer(
                DialogFooter::new()
                    .child(DialogClose::new().trigger(|b: Button| b.label(tr("Cancelar", "Cancel"))))
                    .child(DialogAction::new().child(Button::new("collection-slot-ok").primary().label(ok_label))),
            )
            .on_ok(move |_, window, cx| {
                let name = input2.read(cx).value().trim().to_string();
                if name.is_empty() {
                    return false;
                }
                main.update(cx, |m, cx| match mode {
                    SlotDialogMode::New => m.new_collection(name, window, cx),
                    SlotDialogMode::Duplicate => m.duplicate_collection(name, window, cx),
                    SlotDialogMode::Rename => m.rename_active_collection(name, window, cx),
                })
                .ok();
                true
            })
    });
}

pub fn confirm_remove_profile(m: &mut MainView, window: &mut Window, cx: &mut Context<MainView>) {
    let name = m.active_profile_label();
    let main = cx.entity().downgrade();
    window.open_dialog(cx, move |dialog, _, cx| {
        let main = main.clone();
        dialog
            .title(tr("Eliminar perfil", "Remove Profile"))
            .w(px(440.))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().foreground)
                    .child(trf!(
                        "¿Seguro que quieres quitar el perfil «{name}»? El archivo se moverá a la carpeta trash/ de forma reversible.",
                        "Are you sure you want to remove profile “{name}”? The file will be moved reversibly to the trash/ folder."
                    )),
            )
            .footer(
                DialogFooter::new()
                    .child(DialogClose::new().trigger(|b: Button| b.label(tr("Cancelar", "Cancel"))))
                    .child(DialogAction::new().child(Button::new("remove-profile-ok").danger().label(tr("Eliminar", "Remove")))),
            )
            .on_ok(move |_, window, cx| {
                main.update(cx, |m, cx| m.remove_active_profile(window, cx)).ok();
                true
            })
    });
}

pub fn confirm_remove_collection(m: &mut MainView, window: &mut Window, cx: &mut Context<MainView>) {
    let name = m.active_collection_label();
    let main = cx.entity().downgrade();
    window.open_dialog(cx, move |dialog, _, cx| {
        let main = main.clone();
        dialog
            .title(tr("Eliminar colección de escenas", "Remove Scene Collection"))
            .w(px(440.))
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().foreground)
                    .child(trf!(
                        "¿Seguro que quieres quitar la colección «{name}»? El archivo se moverá a la carpeta trash/ de forma reversible.",
                        "Are you sure you want to remove scene collection “{name}”? The file will be moved reversibly to the trash/ folder."
                    )),
            )
            .footer(
                DialogFooter::new()
                    .child(DialogClose::new().trigger(|b: Button| b.label(tr("Cancelar", "Cancel"))))
                    .child(DialogAction::new().child(Button::new("remove-collection-ok").danger().label(tr("Eliminar", "Remove")))),
            )
            .on_ok(move |_, window, cx| {
                main.update(cx, |m, cx| m.remove_active_collection(window, cx)).ok();
                true
            })
    });
}

pub fn import_profile_dialog(_m: &mut MainView, window: &mut Window, cx: &mut Context<MainView>) {
    let paths = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some(tr("Importar perfil (.json)", "Import Profile (.json)").into()),
    });
    cx.spawn_in(window, async move |this, cx| {
        let Ok(Ok(Some(mut list))) = paths.await else { return };
        let Some(path) = list.pop() else { return };
        let _ = this.update_in(cx, |m, window, cx| m.import_profile_from(path, window, cx));
    })
    .detach();
}

pub fn export_profile_dialog(m: &mut MainView, window: &mut Window, cx: &mut Context<MainView>) {
    let dir = dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from("."));
    let suggested = format!("{}.profile.json", crate::profiles::slugify(&m.config.active_profile));
    let recv = cx.prompt_for_new_path(&dir, Some(&suggested));
    cx.spawn_in(window, async move |this, cx| {
        let Ok(Ok(Some(path))) = recv.await else { return };
        let _ = this.update_in(cx, |m, window, cx| m.export_profile_to(path, window, cx));
    })
    .detach();
}

pub fn import_collection_dialog(_m: &mut MainView, window: &mut Window, cx: &mut Context<MainView>) {
    let paths = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some(tr("Importar colección de escenas (.json)", "Import Scene Collection (.json)").into()),
    });
    cx.spawn_in(window, async move |this, cx| {
        let Ok(Ok(Some(mut list))) = paths.await else { return };
        let Some(path) = list.pop() else { return };
        let _ = this.update_in(cx, |m, window, cx| m.import_collection_from(path, window, cx));
    })
    .detach();
}

pub fn export_collection_dialog(m: &mut MainView, window: &mut Window, cx: &mut Context<MainView>) {
    let dir = dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from("."));
    let suggested = format!("{}.collection.json", crate::profiles::slugify(&m.config.active_collection));
    let recv = cx.prompt_for_new_path(&dir, Some(&suggested));
    cx.spawn_in(window, async move |this, cx| {
        let Ok(Ok(Some(path))) = recv.await else { return };
        let _ = this.update_in(cx, |m, window, cx| m.export_collection_to(path, window, cx));
    })
    .detach();
}

/// Vista cacheada para «Comprobar archivos faltantes»: sólo escanea el disco al
/// abrirse y tras revincular, limpiar o buscar en carpeta (nunca a 30–60 fps).
struct MissingFilesView {
    main: WeakEntity<MainView>,
    entries: Vec<crate::profiles::MissingFileEntry>,
}

impl MissingFilesView {
    fn new(main: WeakEntity<MainView>, cx: &App) -> Self {
        let entries = main
            .upgrade()
            .map(|e| crate::profiles::find_missing_files(&e.read(cx).config))
            .unwrap_or_default();
        Self { main, entries }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.entries = self
            .main
            .upgrade()
            .map(|e| crate::profiles::find_missing_files(&e.read(cx).config))
            .unwrap_or_default();
        cx.notify();
    }
}

impl Render for MissingFilesView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = super::theme::current();
        if self.entries.is_empty() {
            return super::components::inset_tile()
                .py_6()
                .px_4()
                .items_center()
                .justify_center()
                .child(div().text_sm().text_color(p.text_secondary).child(tr(
                    "Todos los archivos de esta colección existen en disco.",
                    "All files in this scene collection exist on disk.",
                )))
                .into_any_element();
        }
        let rows = self.entries.iter().enumerate().map(|(ix, entry)| {
            let target_browse = entry.target.clone();
            let target_clear = entry.target.clone();
            let main_b = self.main.clone();
            let main_c = self.main.clone();
            let this_b = cx.entity().downgrade();
            h_flex()
                .id(("missing-file-row", ix))
                .w_full()
                .gap_2()
                .p_2p5()
                .rounded(p.radius_md)
                .bg(p.surface_raised)
                .when(p.borders_enabled, |el| el.border_1().border_color(p.border))
                .items_center()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            h_flex()
                                .gap_1p5()
                                .items_center()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text_primary)
                                        .child(entry.source_name.clone()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(p.text_secondary)
                                        .child(format!("· {} · {}", entry.kind_label, entry.scene_name)),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(p.warn_caution)
                                .truncate()
                                .child(entry.path.clone()),
                        ),
                )
                .child(
                    Button::new(("missing-relink", ix))
                        .xsmall()
                        .outline()
                        .label(tr("Revincular…", "Browse…"))
                        .on_click(move |_, window, cx| {
                            let main_b = main_b.clone();
                            let this_b = this_b.clone();
                            let target = target_browse.clone();
                            let recv = cx.prompt_for_paths(PathPromptOptions {
                                files: true,
                                directories: false,
                                multiple: false,
                                prompt: Some(tr("Seleccionar archivo", "Select file").into()),
                            });
                            window
                                .spawn(cx, async move |cx| {
                                    let Ok(Ok(Some(mut list))) = recv.await else { return };
                                    let Some(path) = list.pop() else { return };
                                    let path_str = path.to_string_lossy().into_owned();
                                    let _ = cx.update(|_, cx| {
                                        main_b.update(cx, |m, cx| m.relink_missing_file(target, path_str, cx)).ok();
                                        this_b.update(cx, |v, cx| v.refresh(cx)).ok();
                                    });
                                })
                                .detach();
                        }),
                )
                .child(
                    Button::new(("missing-clear", ix))
                        .xsmall()
                        .ghost()
                        .label(tr("Limpiar", "Clear"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            main_c
                                .update(cx, |m, cx| m.clear_missing_file(target_clear.clone(), cx))
                                .ok();
                            this.refresh(cx);
                        })),
                )
        });
        div()
            .max_h(px(380.))
            .pr(px(14.))
            .overflow_y_scrollbar()
            .child(v_flex().gap_2().children(rows))
            .into_any_element()
    }
}

/// Modal «Comprobar archivos faltantes» con Revincular, Buscar carpeta y Limpiar.
pub fn missing_files(_m: &mut MainView, window: &mut Window, cx: &mut Context<MainView>) {
    if window.has_active_dialog(cx) {
        return;
    }
    let main = cx.entity().downgrade();
    let view = cx.new(|cx| MissingFilesView::new(main.clone(), cx));
    let body = cx.new(|_| super::measured::Measured::new(view.clone()));
    window.open_dialog(cx, move |dialog, _, cx| {
        let has_missing = !view.read(cx).entries.is_empty();
        let main_search = main.clone();
        let view_search = view.downgrade();
        dialog
            .title(tr("Comprobar archivos faltantes", "Check for Missing Files"))
            .w(px(620.))
            .child(super::measured::Measured::element(&body, cx))
            .footer(
                DialogFooter::new()
                    .child(
                        Button::new("missing-search-dir")
                            .outline()
                            .disabled(!has_missing)
                            .label(tr("Buscar en carpeta…", "Search Directory…"))
                            .on_click(move |_, window, cx| {
                                let main_s = main_search.clone();
                                let view_s = view_search.clone();
                                let recv = cx.prompt_for_paths(PathPromptOptions {
                                    files: false,
                                    directories: true,
                                    multiple: false,
                                    prompt: Some(tr("Elegir carpeta para buscar archivos", "Choose folder to search").into()),
                                });
                                window
                                    .spawn(cx, async move |cx| {
                                        let Ok(Ok(Some(mut list))) = recv.await else { return };
                                        let Some(dir) = list.pop() else { return };
                                        let _ = cx.update(|window, cx| {
                                            main_s
                                                .update(cx, |m, cx| {
                                                    m.search_missing_files_in_dir(dir, window, cx);
                                                })
                                                .ok();
                                            view_s.update(cx, |v, cx| v.refresh(cx)).ok();
                                        });
                                    })
                                    .detach();
                            }),
                    )
                    .child(DialogClose::new().trigger(|b: Button| b.primary().label(tr("Cerrar", "Close")))),
            )
    });
}

/// Modal de aviso preflight al iniciar una transmisión (estilo Obsidian Studio Telemetry).
pub fn stream_preflight_warning(
    problems: Vec<String>,
    window: &mut Window,
    cx: &mut Context<MainView>,
) {
    let main = cx.entity().downgrade();
    window.open_dialog(cx, move |dialog, _, _cx| {
        let p = super::theme::current();
        let main_go = main.clone();
        let banner = h_flex()
            .w_full()
            .gap_2p5()
            .p_3()
            .items_center()
            .rounded(p.radius_md)
            .bg(p.warn_caution_soft)
            .border_1()
            .border_color(p.warn_caution_border)
            .child(
                h_flex()
                    .size(px(28.))
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(p.warn_caution_badge_bg)
                    .text_color(p.warn_caution)
                    .child(gpui_kit::component::Icon::new(gpui_kit::component::IconName::TriangleAlert).small()),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child(tr("Avisos antes de emitir", "Pre-stream Warnings")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.text_secondary)
                            .child(tr(
                                "Puedes corregir estos puntos o iniciar la transmisión igualmente.",
                                "You can fix these items first or start streaming anyway.",
                            )),
                    ),
            );

        let rows = problems.iter().map(|issue| {
            h_flex()
                .w_full()
                .gap_2p5()
                .px_3()
                .py_2()
                .items_center()
                .rounded(p.radius_md)
                .bg(p.surface_raised)
                .border_1()
                .border_color(p.border)
                .child(div().size(px(6.)).rounded_full().bg(p.warn_caution).flex_none())
                .child(div().flex_1().min_w_0().text_sm().text_color(p.text_primary).child(issue.clone()))
        });

        let checks_card = super::components::bento_card()
            .child(super::components::card_header(
                tr("Comprobaciones pendientes", "Preflight Checks"),
                super::components::micro_tag(
                    problems.len().to_string(),
                    p.warn_caution,
                    p.warn_caution_soft,
                ),
            ))
            .child(
                v_flex()
                    .max_h(px(260.))
                    .p_2p5()
                    .gap_1p5()
                    .pr(px(14.))
                    .overflow_y_scrollbar()
                    .children(rows),
            );

        dialog
            .title(tr("Revisa esto antes de emitir", "Check this before streaming"))
            .w(px(500.))
            .child(v_flex().gap_3().child(banner).child(checks_card))
            .footer(
                DialogFooter::new()
                    .child(
                        super::components::pill_action(
                            "preflight-cancel",
                            None,
                            tr("Cancelar", "Cancel"),
                            super::components::PillTone::Secondary,
                            32.,
                        )
                        .on_click(|_, window, cx| {
                            window.close_dialog(cx);
                        }),
                    )
                    .child(
                        super::components::pill_action(
                            "preflight-stream-anyway",
                            Some(AppIcon::Radio.icon()),
                            tr("Emitir igualmente", "Stream anyway"),
                            super::components::PillTone::Primary,
                            32.,
                        )
                        .on_click(move |_, window, cx| {
                            window.close_dialog(cx);
                            main_go.update(cx, |m, cx| m.start_stream(window, cx)).ok();
                        }),
                    ),
            )
    });
}

#[cfg(test)]
mod tests {
    use super::{DisplayInfo, HashMap, label_screens};

    fn display(id: u32, width: u32, height: u32) -> DisplayInfo {
        DisplayInfo { id, uuid: String::new(), width, height }
    }

    #[test]
    fn screens_take_macos_names_and_number_duplicates() {
        let displays = [display(34, 1024, 600), display(4, 1920, 1080), display(5, 1920, 1080), display(9, 800, 600)];
        let names = HashMap::from([(34, "Elgato Prompter".to_string()), (4, "DELL P2419H".into()), (5, "DELL P2419H".into())]);
        let screens = label_screens(&displays, &names, 4);
        let titles: Vec<&str> = screens.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["Elgato Prompter", "DELL P2419H (1)", "DELL P2419H (2)", "Pantalla 4"]);
        assert_eq!(screens[1].detail, "1920×1080 puntos · principal");
        assert_eq!(screens[0].detail, "1024×600 puntos");
    }
}
