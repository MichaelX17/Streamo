//! Captura nativa de pantallas, ventanas, cámaras y micrófonos.
//!
//! - En **macOS**, usa ScreenCaptureKit y AVFoundation (`devices/macos.rs`).
//! - En **Linux** y **Windows**, delega en la API OS-agnóstica `platform::capture`
//!   (XDG Desktop Portal + PipeWire + V4L2/X11 en Linux; WGC/Media Foundation en Windows).

use super::capture::DisplayRef;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::{
    AvCapture, ExtraAudioCapture, ScreenCapture, clear_portal_restore_token, default_microphone, display_names,
    list_cameras, list_microphones, list_shareable, main_display_id, request_screen_permission,
    screen_permission, set_portal_restore_token, uses_portal_window_picker,
};

#[cfg(not(target_os = "macos"))]
mod native;
#[cfg(not(target_os = "macos"))]
pub use native::{
    AvCapture, ExtraAudioCapture, ScreenCapture, clear_portal_restore_token, default_microphone, display_names,
    list_cameras, list_microphones, list_shareable, main_display_id, request_screen_permission,
    screen_permission, set_portal_restore_token, uses_portal_window_picker,
};

// ---------- Utilidades y tipos compartidos entre plataformas ----------

/// `STREAMO_DEBUG_CAPTURE`: traza cada muestra. Se lee una vez (consultar el
/// entorno en cada frame toma un cerrojo global y reserva memoria).
#[allow(dead_code)]
pub(super) fn debug_capture() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os("STREAMO_DEBUG_CAPTURE").is_some());
    *ON
}

/// Fallos simulados para probar la recuperación en vivo (`STREAMO_FAULTS`).
#[allow(dead_code)]
fn fault_after(name: &str) -> Option<Duration> {
    static FAULTS: std::sync::LazyLock<Vec<(String, u64)>> = std::sync::LazyLock::new(|| {
        std::env::var("STREAMO_FAULTS")
            .unwrap_or_default()
            .split(',')
            .filter_map(|f| f.split_once('='))
            .filter_map(|(k, v)| Some((k.trim().to_string(), v.trim().parse().ok()?)))
            .collect()
    });
    FAULTS.iter().find(|(k, _)| k == name).map(|(_, secs)| Duration::from_secs(*secs))
}

#[allow(dead_code)]
pub(super) fn take_fault(name: &str, once: &AtomicBool) -> Option<Duration> {
    fault_after(name).filter(|_| !once.swap(true, Ordering::Relaxed))
}

/// Margen compartido para absorber variaciones en la entrega de ambas pistas.
#[allow(dead_code)]
pub(super) const CAPTURE_PLAYOUT: Duration = Duration::from_millis(50);

#[allow(dead_code)]
pub(super) fn capture_deadline(received: Instant, age_secs: f64, earliest: Instant) -> Instant {
    let delta = Duration::from_secs_f64(age_secs.abs());
    let captured = if age_secs >= 0.0 {
        received.checked_sub(delta).unwrap_or(received)
    } else {
        received + delta
    };
    (captured + CAPTURE_PLAYOUT).max(earliest)
}

/// Huecos de silencio que se repiten al compás del búfer del dispositivo de salida.
#[derive(Default)]
#[allow(dead_code)]
pub(super) struct PeriodicGaps {
    position: u64,
    silence: u64,
    level: f32,
    first: u64,
    last: u64,
    count: u32,
}

#[allow(dead_code)]
impl PeriodicGaps {
    const CYCLE: u64 = 256;
    const MAX_DISTANCE: u64 = 8192;
    const CONFIRMED: u32 = 20;

    pub(super) fn push(&mut self, samples: &[f32]) -> bool {
        for sample in samples {
            let level = sample.abs();
            let position = self.position;
            self.position += 1;
            if level < 1e-6 {
                self.silence += 1;
                continue;
            }
            let silence = std::mem::take(&mut self.silence);
            let before = std::mem::replace(&mut self.level, level);
            if !(8..=512).contains(&silence) || before.max(level) < 5e-4 {
                continue;
            }
            let start = position - silence;
            let phase = (start - self.first) % Self::CYCLE;
            let aligned = phase <= 2 || phase >= Self::CYCLE - 2;
            if self.count == 0 || !aligned || start - self.last > Self::MAX_DISTANCE {
                self.first = start;
                self.count = 0;
            }
            self.last = start;
            self.count += 1;
        }
        self.count >= Self::CONFIRMED
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DisplayInfo {
    pub id: u32,
    /// Vacío si el sistema no lo da.
    pub uuid: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WindowInfo {
    pub id: u32,
    pub title: String,
    pub app: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShareableContent {
    pub displays: Vec<DisplayInfo>,
    pub windows: Vec<WindowInfo>,
}

/// Nombre aproximado de un dispositivo que no está conectado, sacado de su uniqueID
/// (los USB de CoreAudio son «AppleUSBAudioEngine:Fabricante:Producto:Serie:Canales»).
pub fn name_from_unique_id(id: &str) -> Option<String> {
    let mut parts = id.split(':');
    if parts.next()? != "AppleUSBAudioEngine" {
        return None;
    }
    let product = parts.nth(1)?.trim();
    (!product.is_empty()).then(|| product.to_string())
}

/// Ajustes → General → «Ocultar las notificaciones».
pub(super) static HIDE_NOTIFICATIONS: AtomicBool = AtomicBool::new(true);

pub fn set_hide_notifications(on: bool) {
    HIDE_NOTIFICATIONS.store(on, Ordering::Relaxed);
}

#[derive(Clone, Debug)]
pub enum ScreenTarget {
    Display { display: DisplayRef, cursor: bool },
    Window(u32),
    /// Sólo audio del sistema (vídeo mínimo descartado).
    SystemAudio,
}

/// Mantiene una imagen reciente de las otras escenas durante el directo.
pub(super) fn screen_fps(fps: u32, active: bool, standby: bool) -> u32 {
    if !active { 1 } else if standby { fps.min(5) } else { fps }
}

/// Tras un intento fallido de abrir la cámara o el micro, cuándo se reintenta.
pub(super) const REOPEN_AFTER: Duration = Duration::from_secs(3);
/// Sin muestras durante este tiempo, la captura se da por colgada y se reabre.
pub(super) const STALLED_AFTER: Duration = Duration::from_secs(3);
/// Tiempo seguido sin consumidores tras el que se pausa la cámara.
pub(super) const CAMERA_IDLE_STOP: Duration = Duration::from_secs(30);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::audio::SAMPLE_RATE;

    #[test]
    fn screen_cadence_tracks_each_scene_without_exceeding_the_canvas_rate() {
        assert_eq!(screen_fps(60, true, false), 60);
        assert_eq!(screen_fps(60, true, true), 5);
        assert_eq!(screen_fps(60, false, true), 1);
        assert_eq!(screen_fps(3, true, true), 3);
    }

    fn torn_audio(cycle: usize, gap: usize, seconds: f32) -> Vec<f32> {
        (0..(SAMPLE_RATE as f32 * seconds) as usize)
            .map(|i| if i % cycle < gap { 0.0 } else { (i as f32 * 0.031).sin() * 0.04 + 0.001 })
            .collect()
    }

    #[test]
    fn periodic_gaps_in_the_computer_audio_are_detected() {
        for cycle in [512, 1024] {
            let mut gaps = PeriodicGaps::default();
            let found = torn_audio(cycle, 52, 1.0).chunks(960).any(|packet| gaps.push(packet));
            assert!(found, "ciclo de {cycle}");
        }
    }

    #[test]
    fn normal_audio_is_not_mistaken_for_periodic_gaps() {
        let clean = torn_audio(512, 0, 5.0);
        let pauses = torn_audio(24_000, 9_600, 5.0);
        let pulses = torn_audio(259, 120, 5.0);
        let silence = vec![0.0; 48_000];
        for (name, audio) in [("limpio", clean), ("pausas", pauses), ("pulsos", pulses), ("silencio", silence)] {
            let mut gaps = PeriodicGaps::default();
            assert!(!audio.chunks(960).any(|packet| gaps.push(packet)), "{name}");
        }
    }

    #[test]
    fn simultaneous_capture_uses_one_deadline_despite_different_callback_latency() {
        let capture = Instant::now();
        for lag_ms in [2, 17, 38] {
            let lag = Duration::from_millis(lag_ms);
            let arrived = capture + lag;
            assert_eq!(capture_deadline(arrived, lag.as_secs_f64(), arrived), capture + CAPTURE_PLAYOUT);
        }
        let late = capture + Duration::from_millis(150);
        let first_sample = late - Duration::from_millis(21);
        assert_eq!(capture_deadline(late, 0.15, first_sample), first_sample);
    }

    #[test]
    fn names_disconnected_usb_devices() {
        let id = "AppleUSBAudioEngine:Focusrite:Vocaster One USB:V1AB12C3456D7E:1,2";
        assert_eq!(name_from_unique_id(id).as_deref(), Some("Vocaster One USB"));
        assert_eq!(name_from_unique_id("BuiltInMicrophoneDevice"), None);
        assert_eq!(name_from_unique_id("AppleUSBAudioEngine:Focusrite"), None);
    }

    #[test]
    fn device_enumeration_succeeds_without_panicking() {
        let shareable = list_shareable();
        let names = display_names();
        for display in &shareable.displays {
            assert!(display.width > 0 && display.height > 0);
            assert!(names.contains_key(&display.id));
        }
        let _ = list_cameras();
        let _ = list_microphones();
        let _ = default_microphone();
    }
}
