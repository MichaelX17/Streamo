//! Estado de la GPU para la barra de estado: uso, dispositivo Metal, límites
//! que impone macOS (temperatura, bajo consumo) y qué parte del pipeline se
//! está haciendo de verdad en la GPU o, sin avisar, en la CPU.

use crate::config::EncoderKind;
use crate::i18n::tr;
pub use platform::metrics::{GpuUsage, GpuUsageScope, ThermalState as Thermal};
use std::time::{Duration, Instant};

/// Estado del compositor GPU.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Renderer {
    /// Todavía no se ha compuesto nada.
    #[default]
    Pending,
    /// Compone en la GPU con Metal (macOS).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Metal { name: String, registry_id: u64 },
    /// Compone en la GPU con `wgpu` (Linux Vulkan / Windows DX12-Vulkan).
    Wgpu { name: String, backend: String },
    /// No se pudo crear el dispositivo gráfico o compilar los shaders.
    Failed,
}

/// Codificador activo de un lienzo y si VideoToolbox confirma que usa el chip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncoderStatus {
    pub canvas: crate::config::Canvas,
    pub kind: EncoderKind,
    /// `None`: VideoToolbox no lo informa.
    pub hardware: Option<bool>,
    /// Para quién es, si no es el codificador del lienzo (p. ej. «Twitch 1280×720»).
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GpuStats {
    pub renderer: Renderer,
    /// Uso de la GPU (%): por proceso en Linux vía DRM `fdinfo` cuando está
    /// disponible, o de todo el sistema (`IOAccelerator` / `sysfs`) como respaldo.
    pub utilization: Option<f32>,
    /// Ámbito de `utilization` (propio de Streamo o de todo el sistema).
    pub utilization_scope: GpuUsageScope,
    /// Media de los últimos segundos: los avisos no saltan por un pico suelto.
    pub utilization_avg: Option<f32>,
    pub thermal: Thermal,
    pub low_power_mode: bool,
}

/// Lee el uso de GPU una vez por segundo como mucho.
#[derive(Default)]
pub(crate) struct GpuSampler {
    last: Option<Instant>,
    utilization: Option<f32>,
    scope: GpuUsageScope,
    avg: Option<f32>,
    thermal: Thermal,
    low_power_mode: bool,
}

impl GpuSampler {
    pub fn sample(&mut self, renderer: &Renderer) -> GpuStats {
        let now = Instant::now();
        if !self.last.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_millis(900)) {
            self.last = Some(now);
            let registry_id = match renderer {
                Renderer::Metal { registry_id, .. } => Some(*registry_id),
                _ => None,
            };
            let usage = device_usage(registry_id);
            self.record_usage(usage);
            self.thermal = platform::metrics::thermal_state();
            self.low_power_mode = platform::metrics::low_power_mode();
        }
        GpuStats {
            renderer: renderer.clone(),
            utilization: self.utilization,
            utilization_scope: self.scope,
            utilization_avg: self.avg,
            thermal: self.thermal,
            low_power_mode: self.low_power_mode,
        }
    }

    fn record_usage(&mut self, usage: Option<GpuUsage>) {
        match usage {
            Some(GpuUsage { percent, scope }) => {
                let scope_changed = self.utilization.is_some() && self.scope != scope;
                self.utilization = Some(percent);
                self.scope = scope;
                self.avg = match (self.avg, scope_changed) {
                    (Some(avg), false) => Some(avg + (percent - avg) * 0.35),
                    _ => Some(percent),
                };
            }
            None => {
                self.utilization = None;
                self.avg = None;
            }
        }
    }
}

// ---------- Métricas del sistema ----------

/// Uso de la GPU (%) y ámbito reportado por la plataforma (`IOAccelerator` en macOS,
/// DRM `fdinfo` por proceso con respaldo `sysfs` en Linux).
fn device_usage(registry_id: Option<u64>) -> Option<GpuUsage> {
    platform::metrics::gpu_usage(registry_id)
}

#[cfg(test)]
fn device_utilization(registry_id: Option<u64>) -> Option<f32> {
    device_usage(registry_id).map(|u| u.percent)
}

// ---------- Diagnóstico ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Ok,
    Warn,
    Bad,
}

/// Arreglo que el panel puede aplicar con un botón.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fix {
    UseHardwareEncoder,
    OpenBatterySettings,
    OpenVideoSettings,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub level: Level,
    pub title: String,
    /// Por qué pasa.
    pub why: String,
    /// Qué hacer.
    pub fix: String,
    pub action: Option<Fix>,
}

/// Uso de GPU (media de unos segundos) a partir del que se avisa.
pub const BUSY_PERCENT: f32 = 90.;

/// Nombre del backend gráfico esperado en este sistema operativo.
pub const fn default_renderer_api() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "Metal"
    }
    #[cfg(target_os = "windows")]
    {
        "wgpu (DX12)"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        "wgpu (Vulkan)"
    }
}

/// Nombre del backend de codificación por hardware en este sistema operativo.
pub const fn default_encoder_api() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "VideoToolbox"
    }
    #[cfg(target_os = "windows")]
    {
        "Media Foundation"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        "VA-API / NVENC"
    }
}

/// Qué no va como debería, de más a menos grave. `configured` es el
/// codificador elegido en Ajustes (para avisar antes de emitir).
pub fn diagnose(
    gpu: &GpuStats,
    encoders: &[EncoderStatus],
    configured: EncoderKind,
    frames_lagged: u64,
) -> Vec<Finding> {
    let mut out = Vec::new();
    let api = default_renderer_api();
    let encoder_api = default_encoder_api();
    if gpu.renderer == Renderer::Failed {
        out.push(Finding {
            level: Level::Bad,
            title: tr("La composición no tiene GPU", "Compositing has no GPU").into(),
            why: trf!(
                "No se pudo crear el dispositivo {api} del compositor: la escena no se compone y el preview, la emisión y la grabación se quedan sin imagen.",
                "Could not create the compositor's {api} device: the scene is not composited and the preview, stream and recording get no picture."
            ),
            fix: if cfg!(target_os = "macos") {
                tr(
                    "Reinicia Streamo y, si sigue igual, el Mac. En una máquina virtual, activa la aceleración gráfica (Metal).",
                    "Restart Streamo and, if it persists, the Mac. In a virtual machine, turn on graphics acceleration (Metal).",
                )
                .into()
            } else {
                trf!(
                    "Reinicia Streamo y comprueba los drivers de la GPU. En una máquina virtual, activa la aceleración gráfica ({api}).",
                    "Restart Streamo and check your GPU drivers. In a virtual machine, turn on graphics acceleration ({api})."
                )
            },
            action: None,
        });
    }
    for e in encoders.iter().filter(|e| e.kind != EncoderKind::H264Software && e.hardware == Some(false)) {
        out.push(Finding {
            level: Level::Bad,
            title: trf!(
                "El codificador del lienzo {} va por CPU",
                "The {} canvas encoder is running on the CPU",
                e.canvas.label().to_lowercase()
            ),
            why: trf!(
                "Se pidió {} pero {encoder_api} informa de que no usa el codificador del chip: la CPU hace el trabajo.",
                "{} was requested but {encoder_api} reports it is not using the chip's encoder: the CPU is doing the work.",
                e.kind.label()
            ),
            fix: tr(
                "Detén y vuelve a iniciar la emisión. Si se repite, cierra otras apps que codifiquen vídeo (videollamadas, otra app de streaming o grabación): el chip admite pocas sesiones a la vez.",
                "Stop and restart the stream. If it happens again, close other apps that encode video (video calls, another streaming or recording app): the chip only supports a few sessions at once.",
            )
            .into(),
            action: None,
        });
    }
    let software_live = encoders.iter().any(|e| e.kind == EncoderKind::H264Software);
    if software_live || (encoders.is_empty() && configured == EncoderKind::H264Software) {
        out.push(Finding {
            level: Level::Warn,
            title: tr("Codificación por software", "Software encoding").into(),
            why: trf!(
                "{} codifica en la CPU: más carga y más calor que el codificador por hardware, que deja la CPU libre.",
                "{} encodes on the CPU: more load and more heat than the hardware encoder, which leaves the CPU free.",
                EncoderKind::H264Software.label()
            ),
            fix: if software_live {
                tr(
                    "Cambia a H.264 por hardware; se aplicará en la próxima emisión.",
                    "Switch to hardware H.264; it will apply on the next stream.",
                )
                .into()
            } else {
                tr("Cambia a H.264 por hardware antes de emitir.", "Switch to hardware H.264 before going live.").into()
            },
            action: (configured == EncoderKind::H264Software).then_some(Fix::UseHardwareEncoder),
        });
    }
    if gpu.thermal >= Thermal::Serious {
        let critical = gpu.thermal == Thermal::Critical;
        let os = if cfg!(target_os = "macos") { "macOS" } else { tr("el sistema", "the system") };
        out.push(Finding {
            level: if critical { Level::Bad } else { Level::Warn },
            title: if cfg!(target_os = "macos") {
                tr("El Mac se está calentando", "The Mac is heating up").into()
            } else {
                tr("El equipo se está calentando", "The system is heating up").into()
            },
            why: if critical {
                trf!(
                    "Estado térmico crítico: {os} baja la frecuencia de la GPU y la CPU para enfriarse y pueden perderse frames.",
                    "Critical thermal state: {os} lowers the GPU and CPU clock speeds to cool down and frames may be dropped."
                )
            } else {
                trf!(
                    "Estado térmico alto: {os} baja la frecuencia de la GPU y la CPU para enfriarse y pueden perderse frames.",
                    "High thermal state: {os} lowers the GPU and CPU clock speeds to cool down and frames may be dropped."
                )
            },
            fix: tr(
                "Deja espacio para la ventilación, cierra apps pesadas o baja los fps o la resolución.",
                "Leave room for ventilation, close heavy apps or lower the fps or resolution.",
            )
            .into(),
            action: Some(Fix::OpenVideoSettings),
        });
    }
    if gpu.low_power_mode {
        let os = if cfg!(target_os = "macos") { "macOS" } else { tr("El sistema", "The system") };
        let battery_fix = if cfg!(target_os = "macos") {
            tr(
                "Desactívalo en Ajustes del Sistema → Batería (o conecta el cargador si sólo se activa con batería).",
                "Turn it off in System Settings → Battery (or plug in the charger if it only turns on while on battery).",
            )
        } else if cfg!(target_os = "windows") {
            tr(
                "Desactiva el ahorro de batería en Configuración → Sistema → Energía y batería (o conecta el cargador).",
                "Turn off Battery Saver in Settings → System → Power & battery (or plug in the charger).",
            )
        } else {
            tr(
                "Cambia el perfil de energía a equilibrado o rendimiento en la configuración de energía del sistema.",
                "Switch the power profile to balanced or performance in your system power settings.",
            )
        };
        let battery_action = cfg!(any(target_os = "macos", target_os = "windows")).then_some(Fix::OpenBatterySettings);
        out.push(Finding {
            level: Level::Warn,
            title: tr("Modo de bajo consumo activado", "Low Power Mode is on").into(),
            why: trf!(
                "{os} limita el rendimiento de la GPU y la CPU para ahorrar batería.",
                "{os} limits GPU and CPU performance to save battery."
            ),
            fix: battery_fix.into(),
            action: battery_action,
        });
    }
    if let Some(avg) = gpu.utilization_avg.filter(|u| *u >= BUSY_PERCENT) {
        let lagged = if frames_lagged > 0 {
            trf!(
                " Ya se han perdido {frames_lagged} frames por retraso de renderizado.",
                " {frames_lagged} frames have already been dropped due to rendering lag."
            )
        } else {
            String::new()
        };
        let why = if gpu.utilization_scope == GpuUsageScope::PerProcess {
            trf!(
                "Streamo está usando casi toda la GPU: la composición puede no llegar a tiempo a cada frame.{lagged}",
                "Streamo is using almost the entire GPU: compositing may not make it in time for every frame.{lagged}"
            )
        } else {
            trf!(
                "La GPU de todo el sistema está ocupada: la composición puede no llegar a tiempo a cada frame.{lagged}",
                "The system-wide GPU is busy: compositing may not make it in time for every frame.{lagged}"
            )
        };
        out.push(Finding {
            level: Level::Warn,
            title: trf!("GPU casi al límite ({avg:.0} %)", "GPU almost maxed out ({avg:.0}%)"),
            why,
            fix: tr(
                "Cierra apps que usen la GPU (juegos, vídeo en el navegador), quita fuentes de navegador o vídeo que no se vean, o baja los fps o la resolución.",
                "Close apps that use the GPU (games, video in the browser), remove browser or video sources that are not visible, or lower the fps or resolution.",
            )
            .into(),
            action: Some(Fix::OpenVideoSettings),
        });
    }
    out.sort_by_key(|f| std::cmp::Reverse(f.level));
    out
}

/// Nivel global (el del aviso más grave).
pub fn level(findings: &[Finding]) -> Level {
    findings.iter().map(|f| f.level).max().unwrap_or(Level::Ok)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Canvas;

    fn metal() -> GpuStats {
        GpuStats {
            renderer: Renderer::Metal { name: "Apple M3".into(), registry_id: 1 },
            utilization: Some(30.),
            utilization_avg: Some(30.),
            ..GpuStats::default()
        }
    }

    #[test]
    fn todo_en_gpu_es_verde() {
        let enc = [EncoderStatus { canvas: Canvas::Main, kind: EncoderKind::H264Hardware, hardware: Some(true), detail: None }];
        assert!(diagnose(&metal(), &enc, EncoderKind::H264Hardware, 0).is_empty());
        assert_eq!(level(&[]), Level::Ok);
    }

    #[test]
    fn codificador_que_cae_a_cpu_es_rojo() {
        let enc = [EncoderStatus { canvas: Canvas::Main, kind: EncoderKind::HevcHardware, hardware: Some(false), detail: None }];
        let f = diagnose(&metal(), &enc, EncoderKind::HevcHardware, 0);
        assert_eq!(level(&f), Level::Bad);
        assert!(f[0].title.contains("CPU"));
    }

    #[test]
    fn software_avisa_antes_y_durante_la_emision() {
        let f = diagnose(&metal(), &[], EncoderKind::H264Software, 0);
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].action, Some(Fix::UseHardwareEncoder));
        let enc = [EncoderStatus { canvas: Canvas::Main, kind: EncoderKind::H264Software, hardware: Some(false), detail: None }];
        let f = diagnose(&metal(), &enc, EncoderKind::H264Software, 0);
        assert_eq!(f.len(), 1, "el software elegido no es una caída a CPU");
        assert_eq!(level(&f), Level::Warn);
    }

    #[test]
    fn sin_metal_y_gpu_saturada() {
        let mut gpu = metal();
        gpu.renderer = Renderer::Failed;
        gpu.utilization_avg = Some(97.);
        gpu.low_power_mode = true;
        let f = diagnose(&gpu, &[], EncoderKind::H264Hardware, 12);
        assert_eq!(f.len(), 3);
        assert_eq!(f[0].level, Level::Bad, "lo más grave primero");
        assert!(f.iter().any(|f| f.why.contains("12 frames")));
    }

    #[test]
    fn lee_el_uso_de_gpu() {
        let u = device_utilization(None);
        #[cfg(target_os = "macos")]
        let u = Some(u.expect("uso de GPU"));
        if let Some(u) = u {
            assert!((0.0..=100.0).contains(&u));
        }
    }

    #[test]
    fn wgpu_renderer_es_verde_y_sin_metal_usa_api_del_sistema() {
        let gpu = GpuStats {
            renderer: Renderer::Wgpu { name: "RADV".into(), backend: "Vulkan".into() },
            utilization: Some(25.),
            utilization_avg: Some(25.),
            ..GpuStats::default()
        };
        let enc = [EncoderStatus { canvas: Canvas::Main, kind: EncoderKind::H264Hardware, hardware: Some(true), detail: None }];
        assert!(diagnose(&gpu, &enc, EncoderKind::H264Hardware, 0).is_empty());

        let failed = GpuStats { renderer: Renderer::Failed, ..GpuStats::default() };
        let f = diagnose(&failed, &[], EncoderKind::H264Hardware, 0);
        assert_eq!(f.len(), 1);
        assert!(f[0].why.contains(default_renderer_api()));
    }

    #[test]
    fn sampler_resets_ema_when_scope_switches_to_per_process() {
        let mut sampler = GpuSampler::default();
        sampler.record_usage(Some(GpuUsage { percent: 80.0, scope: GpuUsageScope::SystemWide }));
        assert_eq!(sampler.avg, Some(80.0));
        assert_eq!(sampler.scope, GpuUsageScope::SystemWide);

        // Transitioning from SystemWide fallback to PerProcess fdinfo must reset the EMA
        // so prior system load does not bleed into Streamo's own GPU usage.
        sampler.record_usage(Some(GpuUsage { percent: 2.0, scope: GpuUsageScope::PerProcess }));
        assert_eq!(sampler.scope, GpuUsageScope::PerProcess);
        assert_eq!(sampler.utilization, Some(2.0));
        assert_eq!(sampler.avg, Some(2.0));

        // Subsequent PerProcess samples smooth normally with alpha=0.35.
        sampler.record_usage(Some(GpuUsage { percent: 12.0, scope: GpuUsageScope::PerProcess }));
        assert!((sampler.avg.unwrap() - 5.5).abs() < 0.01);
    }
}
