//! Implementación multiplataforma (Linux / Windows) de captura sobre `platform::capture`.

use super::{
    CAMERA_IDLE_STOP, CAPTURE_PLAYOUT, DeviceInfo, DisplayInfo, REOPEN_AFTER, STALLED_AFTER,
    ScreenTarget, ShareableContent, WindowInfo, screen_fps,
};
use crate::config::VideoSettings;
use crate::engine::audio::{AudioInput, SAMPLE_RATE};
use crate::engine::capture::FrameSlot;
use crate::engine::sys;
use parking_lot::{Condvar, Mutex};
use platform::audio::AudioCaptureStream;
use platform::capture::{CameraStream, ScreenStream, ScreenStreamOptions};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub fn screen_permission() -> bool {
    platform::capture::screen_permission()
}

pub fn request_screen_permission() -> bool {
    platform::capture::request_screen_permission()
}

pub fn uses_portal_window_picker() -> bool {
    platform::capture::uses_portal_window_picker()
}

pub fn set_portal_restore_token(is_window: bool, target_id: u32, token: Option<&str>) {
    platform::capture::set_portal_restore_token(is_window, target_id, token);
}

pub fn clear_portal_restore_token(is_window: bool, target_id: u32) {
    platform::capture::clear_portal_restore_token(is_window, target_id);
}

pub fn list_shareable() -> ShareableContent {
    let raw = platform::capture::list_shareable();
    ShareableContent {
        displays: raw
            .displays
            .into_iter()
            .map(|d| DisplayInfo { id: d.id, uuid: d.uuid, width: d.width, height: d.height })
            .collect(),
        windows: raw
            .windows
            .into_iter()
            .map(|w| WindowInfo { id: w.id, title: w.title, app: w.app, width: w.width, height: w.height })
            .collect(),
    }
}

pub fn display_names() -> HashMap<u32, String> {
    platform::capture::display_names()
}

pub fn main_display_id() -> u32 {
    platform::capture::main_display_id()
}

fn to_info(device: platform::capture::Device) -> DeviceInfo {
    DeviceInfo { id: device.id, name: device.name }
}

pub fn list_cameras() -> Vec<DeviceInfo> {
    platform::capture::list_devices(true).into_iter().map(to_info).collect()
}

pub fn list_microphones() -> Vec<DeviceInfo> {
    platform::capture::list_devices(false).into_iter().map(to_info).collect()
}

pub fn default_microphone() -> Option<DeviceInfo> {
    platform::capture::default_device(false).map(to_info)
}

fn resolve_target(target: &ScreenTarget) -> Option<platform::capture::ScreenTarget> {
    match target {
        ScreenTarget::Display { display, cursor } => {
            let ids = platform::display::active_displays();
            let resolved = display
                .resolve(ids, platform::display::display_uuid)
                .or(match display {
                    crate::engine::capture::DisplayRef::Id(id) => Some(*id),
                    crate::engine::capture::DisplayRef::Uuid(_) => None,
                })?;
            Some(platform::capture::ScreenTarget::Display { id: resolved, cursor: *cursor })
        }
        ScreenTarget::Window(id) => Some(platform::capture::ScreenTarget::Window(*id)),
        ScreenTarget::SystemAudio => Some(platform::capture::ScreenTarget::SystemAudio),
    }
}

fn push_pcm_to_input(input: &AudioInput, samples: &[f32], channels: usize, sample_rate: u32, at: Option<Instant>) {
    if channels == 0 || samples.is_empty() || sample_rate == 0 {
        return;
    }
    // Margen de reproducción compartido (50 ms, igual que `capture_deadline` en macOS):
    // el mezclador consume `block_time = now - 21,3 ms`; sin este colchón cada bloque de
    // 1024 muestras drena el anillo por completo y rellena el resto con ceros (chasquidos).
    let playout_at = at.map(|t| t + CAPTURE_PLAYOUT);
    if sample_rate == SAMPLE_RATE {
        input.push_interleaved(samples, channels, playout_at);
    } else {
        let frames = samples.len() / channels;
        if frames == 0 {
            return;
        }
        input.push_resampled(frames, sample_rate, playout_at, |i| {
            let base = i * channels;
            let l = samples[base];
            let r = if channels >= 2 { samples[base + 1] } else { l };
            [l, r]
        });
    }
}

pub struct ScreenCapture {
    running: Arc<Mutex<Option<ScreenStream>>>,
    sysaudio_wake: Arc<(Mutex<bool>, Condvar)>,
    sysaudio_thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    cancelled: Arc<AtomicBool>,
}

impl ScreenCapture {
    pub fn start(
        target: ScreenTarget,
        slot: Option<Arc<FrameSlot>>,
        audio: Option<Arc<AudioInput>>,
        video: &VideoSettings,
        active: Option<Arc<AtomicBool>>,
    ) -> Self {
        let running = Arc::new(Mutex::new(None));
        let sysaudio_wake = Arc::new((Mutex::new(false), Condvar::new()));
        let sysaudio_thread = Mutex::new(None);
        let cancelled = Arc::new(AtomicBool::new(false));
        if matches!(target, ScreenTarget::SystemAudio) {
            let Some(audio_in) = audio else {
                return Self { running, sysaudio_wake, sysaudio_thread, cancelled };
            };
            let (cancelled2, wake2) = (cancelled.clone(), sysaudio_wake.clone());
            // Un único hilo `"streamo-sysaud"` ejecuta directamente el bucle de captura y
            // reconexión (sin hilo supervisor redundante ni polling cada 200 ms).
            let spawned = std::thread::Builder::new()
                .name("streamo-sysaud".into())
                .spawn(move || {
                    platform::process::set_thread_qos(platform::process::ThreadQos::UserInteractive);
                    let mut warned = false;
                    while !cancelled2.load(Ordering::Relaxed) {
                        let audio_cb = audio_in.clone();
                        let cancelled_cb = cancelled2.clone();
                        let on_audio: platform::audio::AudioCallback =
                            Arc::new(move |samples, channels, rate, at| {
                                if cancelled_cb.load(Ordering::Relaxed) {
                                    return;
                                }
                                push_pcm_to_input(&audio_cb, samples, channels, rate, at);
                            });
                        let ran = AudioCaptureStream::run_system_audio_blocking(cancelled2.clone(), on_audio);
                        if cancelled2.load(Ordering::Relaxed) {
                            break;
                        }
                        if ran {
                            warned = false;
                            log::warn!("Captura de audio del sistema detenida; se reintentará");
                        } else if !warned {
                            warned = true;
                            log::warn!("No se pudo abrir el audio del sistema; se reintentará");
                        }
                        let (lock, cv) = &*wake2;
                        let mut stopped = lock.lock();
                        if !*stopped {
                            let _ = cv.wait_for(&mut stopped, Duration::from_secs(3));
                        }
                    }
                });
            match spawned {
                Ok(handle) => *sysaudio_thread.lock() = Some(handle),
                Err(e) => log::error!("No se pudo iniciar el hilo de audio del sistema: {e}"),
            }
            return Self { running, sysaudio_wake, sysaudio_thread, cancelled };
        }
        let (running2, cancelled2) = (running.clone(), cancelled.clone());
        let (width, height, fps) = (video.width, video.height, video.fps.max(1));

        let spawned = std::thread::Builder::new()
            .name("streamo-capture".into())
            .spawn(move || {
                let mut warned = false;
                while !cancelled2.load(Ordering::Relaxed) {
                    let Some(resolved) = resolve_target(&target) else {
                        if !warned {
                            warned = true;
                            log::warn!("Origen de captura no disponible todavía ({target:?}); se reintentará");
                        }
                        for _ in 0..30 {
                            if cancelled2.load(Ordering::Relaxed) {
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(100));
                        }
                        continue;
                    };
                    let cadence = || {
                        let requested = slot
                            .as_ref()
                            .map(|s| s.max_fps.load(Ordering::Relaxed))
                            .filter(|&f| f > 0)
                            .map_or(fps, |cap| fps.min(cap));
                        screen_fps(
                            requested,
                            active.as_ref().is_none_or(|a| a.load(Ordering::Relaxed)),
                            slot.as_ref().is_some_and(|s| s.standby.load(Ordering::Relaxed)),
                        )
                    };
                    let mut current_fps = cadence();
                    let slot_cb = slot.clone();
                    let cancelled_cb = cancelled2.clone();
                    let on_frame: platform::capture::FrameCallback = Arc::new(move |frame| {
                        if cancelled_cb.load(Ordering::Relaxed) {
                            return;
                        }
                        if let Some(slot) = &slot_cb {
                            slot.publish(frame);
                        }
                    });
                    let options = ScreenStreamOptions { width, height, fps: current_fps };
                    if let Some(stream) = ScreenStream::start(resolved, options, on_frame) {
                        {
                            let mut guard = running2.lock();
                            if cancelled2.load(Ordering::Relaxed) {
                                stream.stop();
                                return;
                            }
                            *guard = Some(stream);
                        }
                        warned = false;
                        let mut user_stopped = false;
                        while !cancelled2.load(Ordering::Relaxed) {
                            std::thread::sleep(Duration::from_millis(100));
                            let stop = running2.lock().as_ref().and_then(ScreenStream::stopped_by_system);
                            if let Some(code) = stop {
                                if code == platform::capture::USER_STOPPED {
                                    if !user_stopped {
                                        user_stopped = true;
                                        log::warn!("Captura de {target:?} cancelada por el usuario");
                                    }
                                    continue;
                                }
                                log::warn!("La captura de {target:?} se detuvo ({code}); se vuelve a abrir");
                                if let Some(stream) = running2.lock().take() {
                                    stream.stop();
                                }
                                break;
                            }
                            let next_fps = cadence();
                            if next_fps != current_fps {
                                current_fps = next_fps;
                                if let Some(stream) = running2.lock().as_ref() {
                                    stream.set_fps(current_fps);
                                }
                            }
                        }
                        if cancelled2.load(Ordering::Relaxed) {
                            return;
                        }
                        for _ in 0..20 {
                            if cancelled2.load(Ordering::Relaxed) {
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(100));
                        }
                        continue;
                    }
                    if !warned {
                        warned = true;
                        log::warn!("No se pudo abrir la captura ({target:?}); se reintentará");
                    }
                    for _ in 0..30 {
                        if cancelled2.load(Ordering::Relaxed) {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            });
        if let Err(e) = spawned {
            log::error!("No se pudo iniciar el hilo de captura: {e}");
        }
        Self { running, sysaudio_wake, sysaudio_thread, cancelled }
    }
}

impl Drop for ScreenCapture {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        {
            let (lock, cv) = &*self.sysaudio_wake;
            *lock.lock() = true;
            cv.notify_all();
        }
        if let Some(running) = self.running.lock().take() {
            running.stop();
        }
        if let Some(handle) = self.sysaudio_thread.lock().take() {
            let _ = handle.join();
        }
    }
}

pub struct AvCapture {
    running: Arc<Mutex<Option<Arc<CameraStream>>>>,
    running_audio: Arc<Mutex<Option<Arc<AudioCaptureStream>>>>,
    cancelled: Arc<AtomicBool>,
    seen: Arc<AtomicU64>,
    settled: Arc<AtomicU64>,
    paused: Arc<AtomicBool>,
    wanted: Option<String>,
    video: bool,
}

impl AvCapture {
    pub fn camera(device_id: &str, slot: Arc<FrameSlot>, canvas: (u32, u32), active: Arc<AtomicBool>) -> Self {
        Self::camera_with_config(device_id, &crate::config::CameraSettings::default(), slot, canvas, active)
    }

    pub fn camera_with_config(
        device_id: &str,
        settings: &crate::config::CameraSettings,
        slot: Arc<FrameSlot>,
        canvas: (u32, u32),
        active: Arc<AtomicBool>,
    ) -> Self {
        let running = Arc::new(Mutex::new(None));
        let running_audio = Arc::new(Mutex::new(None));
        let cancelled = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(AtomicU64::new(0));
        let settled = Arc::new(AtomicU64::new(0));
        let paused = Arc::new(AtomicBool::new(false));
        let wanted = Some(device_id.to_string()).filter(|s| !s.is_empty());
        let plat_cfg = settings.to_platform();

        let (running2, cancelled2) = (running.clone(), cancelled.clone());
        let (seen2, settled2, paused2) = (seen.clone(), settled.clone(), paused.clone());
        let wanted2 = wanted.clone();

        platform::process::spawn_detached("streamo-camera", move || {
            if cancelled2.load(Ordering::Relaxed) {
                return;
            }
            let slot_cb = slot.clone();
            let seen_cb = seen2.clone();
            let cancelled_cb = cancelled2.clone();
            let on_frame: platform::capture::FrameCallback = Arc::new(move |frame| {
                if cancelled_cb.load(Ordering::Relaxed) {
                    return;
                }
                let now = sys::now_ns();
                seen_cb.store(now, Ordering::Relaxed);
                if slot_cb.standby.load(Ordering::Relaxed) && !slot_cb.camera_due(now) {
                    return;
                }
                slot_cb.publish(frame);
            });

            let Some(stream) =
                CameraStream::start_with_config(wanted2.as_deref(), &plat_cfg, canvas.0, canvas.1, on_frame)
                    .map(Arc::new)
            else {
                log::warn!("No se pudo abrir la cámara ({wanted2:?})");
                settled2.store(sys::now_ns(), Ordering::Relaxed);
                return;
            };
            seen2.store(sys::now_ns(), Ordering::Relaxed);
            settled2.store(sys::now_ns(), Ordering::Relaxed);
            log::info!("Captura de cámara iniciada ({})", stream.device_id());
            {
                let mut guard = running2.lock();
                if cancelled2.load(Ordering::Relaxed) {
                    stream.stop();
                    return;
                }
                *guard = Some(stream);
            }

            let (mut idle_since, mut stopped) = (None::<Instant>, false);
            while !cancelled2.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(100));
                let in_use = active.load(Ordering::Relaxed);
                if in_use {
                    idle_since = None;
                }
                let since = *idle_since.get_or_insert_with(Instant::now);
                let stop = !in_use && !stopped && since.elapsed() >= CAMERA_IDLE_STOP;
                if !(stop || (in_use && stopped)) {
                    continue;
                }
                let Some(stream) = running2.lock().clone() else { break };
                paused2.store(stop, Ordering::Relaxed);
                stream.set_paused(stop);
                if !stop {
                    seen2.store(sys::now_ns(), Ordering::Relaxed);
                }
                stopped = stop;
            }
        });

        Self { running, running_audio, cancelled, seen, settled, paused, wanted, video: true }
    }

    pub fn microphone(device_id: Option<&str>, input: Arc<AudioInput>) -> Self {
        let running = Arc::new(Mutex::new(None));
        let running_audio = Arc::new(Mutex::new(None));
        let cancelled = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(AtomicU64::new(0));
        let settled = Arc::new(AtomicU64::new(0));
        let paused = Arc::new(AtomicBool::new(false));
        let wanted = device_id.map(str::to_string).filter(|s| !s.is_empty());

        let (running_audio2, cancelled2) = (running_audio.clone(), cancelled.clone());
        let (seen2, settled2) = (seen.clone(), settled.clone());
        let wanted2 = wanted.clone();

        platform::process::spawn_detached("streamo-mic-open", move || {
            if cancelled2.load(Ordering::Relaxed) {
                return;
            }
            let input_cb = input.clone();
            let seen_cb = seen2.clone();
            let cancelled_cb = cancelled2.clone();
            let on_audio: platform::audio::AudioCallback = Arc::new(move |samples, channels, rate, at| {
                if cancelled_cb.load(Ordering::Relaxed) {
                    return;
                }
                seen_cb.store(sys::now_ns(), Ordering::Relaxed);
                push_pcm_to_input(&input_cb, samples, channels, rate, at);
            });
            let Some(stream) = AudioCaptureStream::start_microphone(wanted2.as_deref(), on_audio).map(Arc::new) else {
                log::warn!("No se pudo abrir el micrófono ({wanted2:?})");
                settled2.store(sys::now_ns(), Ordering::Relaxed);
                return;
            };
            seen2.store(sys::now_ns(), Ordering::Relaxed);
            settled2.store(sys::now_ns(), Ordering::Relaxed);
            log::info!("Captura de micrófono iniciada ({})", stream.device_id());
            let mut guard = running_audio2.lock();
            if cancelled2.load(Ordering::Relaxed) {
                stream.stop();
                return;
            }
            *guard = Some(stream);
        });

        Self { running, running_audio, cancelled, seen, settled, paused, wanted, video: false }
    }

    pub fn needs_restart(&self, follow_default: bool) -> bool {
        let now = sys::now_ns();
        if !self.video {
            let guard = self.running_audio.lock();
            let Some(running) = guard.as_ref() else {
                let settled = self.settled.load(Ordering::Relaxed);
                let wanted = platform::capture::connected_device_id(false, self.wanted.as_deref()).is_some();
                let fallback = self.wanted.is_none()
                    && platform::capture::connected_device_id(false, None).is_some();
                return settled != 0
                    && now.saturating_sub(settled) >= REOPEN_AFTER.as_nanos() as u64
                    && (wanted || fallback);
            };
            if !running.device_connected() {
                return true;
            }
            let silent = now.saturating_sub(self.seen.load(Ordering::Relaxed));
            if !running.is_running() || silent >= STALLED_AFTER.as_nanos() as u64 {
                return true;
            }
            let opened = running.device_id();
            let switch = platform::capture::connected_device_id(false, self.wanted.as_deref())
                .is_some_and(|id| id != opened);
            return switch && (self.wanted.is_some() || follow_default);
        }
        let guard = self.running.lock();
        let Some(running) = guard.as_ref() else {
            let settled = self.settled.load(Ordering::Relaxed);
            let wanted = platform::capture::connected_device_id(true, self.wanted.as_deref()).is_some();
            let fallback = self.wanted.is_none()
                && platform::capture::connected_device_id(true, None).is_some();
            return settled != 0
                && now.saturating_sub(settled) >= REOPEN_AFTER.as_nanos() as u64
                && (wanted || fallback);
        };
        if !running.device_connected() {
            return true;
        }
        if !self.paused.load(Ordering::Relaxed) {
            let silent = now.saturating_sub(self.seen.load(Ordering::Relaxed));
            if !running.is_running() || silent >= STALLED_AFTER.as_nanos() as u64 {
                return true;
            }
        }
        let opened = running.device_id();
        let switch = platform::capture::connected_device_id(true, self.wanted.as_deref())
            .is_some_and(|id| id != opened);
        switch && (self.wanted.is_some() || follow_default)
    }

    pub fn is_camera(&self) -> bool {
        self.video
    }
}

impl Drop for AvCapture {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        if let Some(running) = self.running.lock().take() {
            running.stop();
        }
        if let Some(audio) = self.running_audio.lock().take() {
            audio.stop();
        }
    }
}

/// Captura de fuente de audio de escena (PipeWire App/Input/Output, PulseAudio, ALSA, JACK).
pub struct ExtraAudioCapture {
    cancelled: Arc<AtomicBool>,
    stream: Arc<Mutex<Option<platform::audio_sources::ExtraAudioStream>>>,
}

impl ExtraAudioCapture {
    pub fn start(
        backend: platform::audio_sources::AudioSourceBackend,
        device_id: &str,
        input: Arc<AudioInput>,
    ) -> Self {
        let cancelled = Arc::new(AtomicBool::new(false));
        let stream: Arc<Mutex<Option<platform::audio_sources::ExtraAudioStream>>> = Arc::new(Mutex::new(None));
        let (cancelled2, stream2) = (cancelled.clone(), stream.clone());
        let dev = device_id.to_string();
        platform::process::spawn_detached("streamo-extra-audio", move || {
            if cancelled2.load(Ordering::Relaxed) {
                return;
            }
            let input_cb = input.clone();
            let cancelled_cb = cancelled2.clone();
            let cb: platform::audio_sources::ExtraAudioCallback = Arc::new(move |samples, channels, rate, at| {
                if cancelled_cb.load(Ordering::Relaxed) {
                    return;
                }
                push_pcm_to_input(&input_cb, samples, channels, rate, at);
            });
            if let Some(s) = platform::audio_sources::ExtraAudioStream::start(backend, &dev, cb) {
                let mut guard = stream2.lock();
                if cancelled2.load(Ordering::Relaxed) {
                    s.stop();
                } else {
                    *guard = Some(s);
                }
            } else {
                log::warn!("No se pudo iniciar la fuente de audio {backend:?} (`{dev}`)");
            }
        });
        Self { cancelled, stream }
    }
}

impl Drop for ExtraAudioCapture {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        if let Some(s) = self.stream.lock().take() {
            platform::process::spawn_detached("streamo-extra-audio-stop", move || s.stop());
        }
    }
}
