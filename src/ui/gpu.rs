//! Indicador de GPU de la barra de estado y su panel: uso de GPU, si la
//! composición y la codificación van de verdad por GPU / hardware o han caído
//! a la CPU, y qué hacer para arreglarlo.

use super::main_view::MainView;
use super::{components, settings, theme};
use crate::config::EncoderKind;
use crate::engine::Stats;
use crate::engine::gpu::{self, EncoderStatus, Finding, Fix, Level, Renderer, Thermal};
use crate::i18n::tr;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{Icon, IconName, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;

#[cfg(target_os = "macos")]
const BATTERY_SETTINGS: Option<&str> = Some("x-apple.systempreferences:com.apple.Battery-Settings.extension");
#[cfg(target_os = "windows")]
const BATTERY_SETTINGS: Option<&str> = Some("ms-settings:powersleep");
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
const BATTERY_SETTINGS: Option<&str> = None;

fn color(level: Level, _cx: &App) -> Hsla {
    let p = theme::current();
    match level {
        Level::Ok => p.ok_success,
        Level::Warn => p.warn_caution,
        Level::Bad => p.live_danger,
    }
}

fn soft_bg(level: Level) -> Hsla {
    let p = theme::current();
    match level {
        Level::Ok => p.ok_success_soft,
        Level::Warn => p.warn_caution_soft,
        Level::Bad => p.live_danger_soft,
    }
}

fn border_color(level: Level) -> Hsla {
    let p = theme::current();
    match level {
        Level::Ok => p.ok_success_border,
        Level::Warn => p.warn_caution_border,
        Level::Bad => p.live_danger_border,
    }
}

fn dot(level: Level, cx: &App) -> Div {
    div().flex_none().size(px(7.)).rounded_full().bg(color(level, cx))
}

fn findings(s: &Stats, configured: EncoderKind) -> Vec<Finding> {
    gpu::diagnose(&s.gpu, &s.encoders, configured, s.frames_lagged)
}

/// «● GPU 39 %» en la barra de estado. Al hacer clic abre el panel.
pub fn status_item(main: &Entity<MainView>, cx: &App) -> Stateful<Div> {
    let m = main.read(cx);
    let s = &m.stats;
    let found = findings(s, m.config.output.encoder);
    let level = gpu::level(&found);
    let text = match (&s.gpu.renderer, s.gpu.utilization) {
        (Renderer::Failed, _) => trf!("GPU: sin {}", "GPU: no {}", gpu::default_renderer_api()),
        (_, Some(u)) => trf!("GPU {u:.0} %", "GPU {u:.0}%"),
        (_, None) => "GPU".to_string(),
    };
    let tooltip = match found.first() {
        Some(f) => trf!("{}\nHaz clic para ver por qué y cómo arreglarlo.", "{}\nClick to see why and how to fix it.", f.title),
        None => tr(
            "Composición y codificación en la GPU.\nHaz clic para ver los detalles.",
            "Compositing and encoding on the GPU.\nClick for details.",
        )
        .to_string(),
    };
    let main = main.clone();
    let p = theme::current();
    h_flex()
        .id("gpu-status")
        .debug_selector(|| "gpu-status".into())
        .h(px(20.))
        .gap_1p5()
        .px_2()
        .items_center()
        .rounded_full()
        .cursor_pointer()
        .when(level != Level::Ok, |el| el.bg(soft_bg(level)))
        .hover(move |el| el.bg(p.surface_hover))
        .text_color(if level == Level::Ok { p.text_secondary } else { color(level, cx) })
        .child(dot(level, cx))
        .child(super::steady(text, "GPU 000 %"))
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .on_click(move |_, window, cx| open(main.clone(), window, cx))
}

/// Cuerpo del panel. Va cacheado (la capa de diálogos se rehace con cada
/// frame del preview) y se rehace con las estadísticas, una vez por segundo.
struct GpuPanel {
    main: Entity<MainView>,
    _subs: [Subscription; 2],
}

impl Render for GpuPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        panel_body(&self.main, cx)
    }
}

/// Panel con el estado de cada etapa y los avisos; sigue los datos en vivo
/// mientras está abierto.
pub fn open(main: Entity<MainView>, window: &mut Window, cx: &mut App) {
    if window.has_active_dialog(cx) {
        return;
    }
    let ticker = main.read(cx).ticker.clone();
    let panel = cx.new(|cx| GpuPanel {
        _subs: [cx.observe(&main, |_, _, cx| cx.notify()), cx.observe(&ticker, |_, _, cx| cx.notify())],
        main,
    });
    let body = cx.new(|_| super::measured::Measured::new(panel));
    window.open_dialog(cx, move |dialog, _, cx| {
        dialog.title("GPU").w(px(560.)).child(super::measured::Measured::element(&body, cx))
    });
}

fn panel_body(main: &Entity<MainView>, cx: &App) -> Div {
    let m = main.read(cx);
    let s = &m.stats;
    let configured = m.config.output.encoder;
    let found = findings(s, configured);
    let level = gpu::level(&found);
    let p = theme::current();
    let summary = match level {
        Level::Ok => tr("Todo se procesa en la GPU", "Everything runs on the GPU").to_string(),
        _ if found.len() == 1 => tr("Hay 1 aviso", "1 warning").to_string(),
        _ => trf!("Hay {} avisos", "{} warnings", found.len()),
    };
    v_flex()
        .gap_4()
        .child(h_flex().child(components::telemetry_pill(summary, color(level, cx), soft_bg(level))))
        .child(stages(s, configured, cx))
        .when(!found.is_empty(), |el| {
            el.child(v_flex().gap_2().children(
                found.into_iter().enumerate().map(|(ix, f)| finding_card(ix, f, main, cx)),
            ))
        })
        .child(
            div()
                .text_xs()
                .text_color(p.text_muted)
                .child(if cfg!(target_os = "macos") {
                    tr(
                        "Captura, composición, preview y codificación comparten buffers de GPU (IOSurface): el vídeo no pasa por la CPU mientras todo esté en verde.",
                        "Capture, compositing, preview and encoding share GPU buffers (IOSurface): video never goes through the CPU while everything is green.",
                    )
                } else {
                    tr(
                        "Composición y codificación en la GPU: el vídeo se procesa por hardware mientras todo esté en verde.",
                        "Compositing and encoding on the GPU: video is processed in hardware while everything is green.",
                    )
                }),
        )
}

/// Filas «etapa · valor · estado».
fn stages(s: &Stats, configured: EncoderKind, cx: &App) -> Div {
    let p = theme::current();
    let row = |label: &'static str, value: String, level: Option<Level>| {
        h_flex()
            .gap_3()
            .px_3p5()
            .py_2()
            .items_center()
            .child(div().w(px(130.)).flex_none().text_xs().font_weight(FontWeight::MEDIUM).text_color(p.text_secondary).child(label))
            .child(div().flex_1().min_w_0().truncate().text_sm().text_color(p.text_primary).child(value))
            .when_some(level, |el, level| el.child(dot(level, cx)))
            .into_any_element()
    };
    let (composition, composition_level) = match &s.gpu.renderer {
        Renderer::Metal { name, .. } => (format!("Metal · {name}"), Level::Ok),
        Renderer::Wgpu { name, backend } => (format!("wgpu ({backend}) · {name}"), Level::Ok),
        Renderer::Pending => (tr("Sin componer todavía", "Not compositing yet").into(), Level::Ok),
        Renderer::Failed => {
            let api = gpu::default_renderer_api();
            (
                trf!(
                    "Sin GPU: no se pudo crear el dispositivo {api}",
                    "No GPU: could not create the {api} device"
                ),
                Level::Bad,
            )
        }
    };
    let encoder_rows: Vec<AnyElement> = if s.encoders.is_empty() {
        let level = if configured == EncoderKind::H264Software { Level::Warn } else { Level::Ok };
        let value = trf!("{} · al emitir o grabar", "{} · when streaming or recording", encoder_name(configured, None));
        vec![row(tr("Codificación", "Encoding"), value, Some(level))]
    } else {
        s.encoders
            .iter()
            .map(|e| {
                let label = if s.encoders.len() > 1 && e.canvas == crate::config::Canvas::Vertical {
                    tr("Codificación (vertical)", "Encoding (vertical)")
                } else {
                    tr("Codificación", "Encoding")
                };
                let value = match &e.detail {
                    Some(detail) => format!("{detail} · {}", encoder_name(e.kind, Some(e))),
                    None => encoder_name(e.kind, Some(e)),
                };
                row(label, value, Some(encoder_level(e)))
            })
            .collect()
    };
    let usage = match (s.gpu.utilization, s.gpu.utilization_avg) {
        (Some(u), Some(avg)) => {
            let label = if s.gpu.utilization_scope == gpu::GpuUsageScope::PerProcess {
                trf!("{u:.0} % (este proceso)", "{u:.0}% (this process)")
            } else {
                trf!("{u:.0} % en todo el sistema", "{u:.0}% system-wide")
            };
            (label, Some(if avg >= gpu::BUSY_PERCENT { Level::Warn } else { Level::Ok }))
        }
        _ => (tr("No disponible", "Not available").to_string(), None),
    };
    let thermal = match s.gpu.thermal {
        Thermal::Nominal => ("Normal".to_string(), Level::Ok),
        Thermal::Fair => (tr("Algo elevada", "Slightly elevated").to_string(), Level::Ok),
        Thermal::Serious => {
            let os = if cfg!(target_os = "macos") { "macOS" } else { tr("el sistema", "the system") };
            (trf!("Alta: {os} reduce el rendimiento", "High: {os} reduces performance"), Level::Warn)
        }
        Thermal::Critical => {
            let os = if cfg!(target_os = "macos") { "macOS" } else { tr("el sistema", "the system") };
            (trf!("Crítica: {os} reduce mucho el rendimiento", "Critical: {os} greatly reduces performance"), Level::Bad)
        }
    };
    let mut rows = vec![
        row(tr("Composición", "Compositing"), composition, Some(composition_level)),
        row(
            "Preview",
            tr("Reescalado en la GPU desde la composición", "Scaled on the GPU from the composite").into(),
            Some(composition_level),
        ),
    ];
    rows.extend(encoder_rows);
    rows.push(row(tr("Uso de GPU", "GPU usage"), usage.0, usage.1));
    rows.push(row(tr("Temperatura", "Temperature"), thermal.0, Some(thermal.1)));
    rows.push(row(
        tr("Bajo consumo", "Low Power Mode"),
        if s.gpu.low_power_mode { tr("Activado", "On").into() } else { tr("Desactivado", "Off").into() },
        Some(if s.gpu.low_power_mode { Level::Warn } else { Level::Ok }),
    ));
    components::settings_card(rows)
}

fn encoder_name(kind: EncoderKind, status: Option<&EncoderStatus>) -> String {
    let api = gpu::default_encoder_api();
    let base = match kind {
        EncoderKind::H264Hardware => format!("{api} H.264"),
        EncoderKind::HevcHardware => format!("{api} HEVC"),
        EncoderKind::H264Software => {
            if cfg!(target_os = "macos") {
                tr("VideoToolbox H.264 por software (CPU)", "VideoToolbox H.264 software (CPU)").into()
            } else {
                tr("H.264 por software (CPU)", "H.264 software (CPU)").into()
            }
        }
    };
    match (kind, status.and_then(|s| s.hardware)) {
        (EncoderKind::H264Software, _) => base,
        (_, Some(true)) if cfg!(target_os = "macos") => format!("{base} · hardware (Media Engine)"),
        (_, Some(true)) => format!("{base} · hardware"),
        (_, Some(false)) => trf!("{base} · ¡en la CPU!", "{base} · on the CPU!"),
        (_, None) => format!("{base} · hardware"),
    }
}

fn encoder_level(e: &EncoderStatus) -> Level {
    match (e.kind, e.hardware) {
        (EncoderKind::H264Software, _) => Level::Warn,
        (_, Some(false)) => Level::Bad,
        _ => Level::Ok,
    }
}

fn finding_card(ix: usize, f: Finding, main: &Entity<MainView>, cx: &App) -> Div {
    let p = theme::current();
    let accent = color(f.level, cx);
    let action = f.action.map(|fix| {
        let main = main.clone();
        let (label, icon) = match fix {
            Fix::UseHardwareEncoder => (tr("Usar H.264 por hardware", "Use hardware H.264"), IconName::Cpu),
            Fix::OpenBatterySettings => (tr("Abrir ajustes de batería", "Open battery settings"), IconName::ExternalLink),
            Fix::OpenVideoSettings => (tr("Ajustes de vídeo", "Video settings"), IconName::Settings),
        };
        components::pill_action(("gpu-fix", ix), Some(Icon::new(icon)), label, components::PillTone::Secondary, 28.)
            .on_click(move |_, window, cx| {
                apply(fix, &main, window, cx);
            })
    });
    v_flex()
        .gap_1p5()
        .p_3()
        .rounded(p.radius_md)
        .border_1()
        .border_color(border_color(f.level))
        .bg(soft_bg(f.level))
        .child(
            h_flex()
                .gap_2()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(accent)
                .child(Icon::new(if f.level == Level::Bad { IconName::CircleX } else { IconName::TriangleAlert }).small())
                .child(f.title),
        )
        .child(div().text_xs().text_color(p.text_primary).child(f.why))
        .child(
            div()
                .text_xs()
                .text_color(p.text_secondary)
                .child(trf!("Qué hacer: {}", "What to do: {}", f.fix)),
        )
        .when_some(action, |el, button| el.child(h_flex().pt_1().child(button)))
}

pub(super) fn apply(fix: Fix, main: &Entity<MainView>, window: &mut Window, cx: &mut App) {
    match fix {
        Fix::UseHardwareEncoder => {
            main.update(cx, |m, cx| {
                m.config.output.encoder = EncoderKind::H264Hardware;
                m.settings_changed(cx);
            });
        }
        Fix::OpenBatterySettings => {
            if let Some(url) = BATTERY_SETTINGS {
                cx.open_url(url);
            }
        }
        Fix::OpenVideoSettings => {
            window.close_dialog(cx);
            // Pestañas de Ajustes: Emisión, Salida, Vídeo, Audio, Grabación.
            main.update(cx, |m, cx| settings::open_tab(m, 2, window, cx));
        }
    }
}
