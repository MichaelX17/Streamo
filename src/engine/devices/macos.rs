//! Implementación macOS de captura nativa: ScreenCaptureKit (pantalla, ventanas,
//! audio del sistema) y AVFoundation (cámaras y micrófonos).

use super::{
    CAMERA_IDLE_STOP, CAPTURE_PLAYOUT, DeviceInfo, DisplayInfo, HIDE_NOTIFICATIONS, PeriodicGaps,
    REOPEN_AFTER, STALLED_AFTER, ScreenTarget, ShareableContent, WindowInfo, capture_deadline,
    debug_capture, screen_fps, take_fault,
};
use crate::config::VideoSettings;
use crate::engine::audio::{AudioInput, SAMPLE_RATE};
use crate::engine::capture::FrameSlot;
use crate::engine::sys;
use objc2::MainThreadMarker;
use objc2_app_kit::NSScreen;
use objc2_core_graphics::{CGMainDisplayID, CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess};
use objc2_core_media::{CMClock, CMSampleBuffer, CMTime, CMTimeFlags};
use objc2_core_video::{kCVPixelFormatType_32BGRA, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange};
use objc2_foundation::{NSNumber, NSString};
use parking_lot::Mutex;
use platform::capture::{
    CaptureSession, Permission, SampleHandler, ScreenStream, Shareable, StreamOptions, StreamTarget,
};
use platform::cm::{AudioPcm, Pcm, SampleBufferExt, host_age_secs, seconds};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

fn capture_presentation(sample: &CMSampleBuffer, clock: Option<&CMClock>) -> Instant {
    let now = Instant::now();
    let duration = seconds(sample.duration_time());
    let duration = if (0.0..1.0).contains(&duration) { Duration::from_secs_f64(duration) } else { Duration::ZERO };
    let arrival = now.checked_sub(duration).unwrap_or(now);
    let Some(clock) = clock else { return arrival + CAPTURE_PLAYOUT };
    let age = host_age_secs(sample.pts(), clock);
    if !(-0.1..5.0).contains(&age) {
        return arrival + CAPTURE_PLAYOUT;
    }
    capture_deadline(now, age, arrival)
}

#[derive(Default)]
struct ScreenHealth {
    alive: AtomicU64,
    heard: AtomicU64,
    torn: AtomicBool,
    gaps: Mutex<PeriodicGaps>,
}

impl ScreenHealth {
    fn check_audio(&self, sample: &CMSampleBuffer) {
        let _ = sample.audio_pcm(|pcm| {
            let Pcm::F32Planar(left, right) = pcm.data else { return };
            if left.iter().chain(right).any(|s| *s != 0.0) {
                self.heard.store(sys::now_ns(), Ordering::Relaxed);
            }
            if self.gaps.lock().push(left) {
                self.torn.store(true, Ordering::Relaxed);
            }
        });
    }
}

struct Sink {
    slot: Option<Arc<FrameSlot>>,
    audio: Option<Arc<AudioInput>>,
    seen: Option<Arc<AtomicU64>>,
    cancelled: Arc<AtomicBool>,
    stall_at: Option<Instant>,
    health: Option<Arc<ScreenHealth>>,
}

impl Sink {
    fn stalled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed) || self.stall_at.is_some_and(|at| Instant::now() >= at)
    }

    fn mark_alive(&self) {
        if let Some(health) = &self.health {
            health.alive.store(sys::now_ns(), Ordering::Relaxed);
        }
    }
}

impl SampleHandler for Sink {
    fn video(&self, sample: &CMSampleBuffer, clock: Option<&CMClock>) {
        let Some(slot) = &self.slot else { return };
        if self.stalled() {
            return;
        }
        self.mark_alive();
        if let Some(seen) = &self.seen && slot.standby.load(Ordering::Relaxed) {
            let now = sys::now_ns();
            if !slot.camera_due(now) {
                seen.store(now, Ordering::Relaxed);
                return;
            }
        }
        let image = sample.image();
        if debug_capture() {
            eprintln!("[captura] muestra de vídeo, con imagen: {}", image.is_some());
        }
        if let Some(image) = image {
            if let Some(seen) = &self.seen {
                seen.store(sys::now_ns(), Ordering::Relaxed);
            }
            slot.schedule(capture_presentation(sample, clock), image);
        }
    }

    fn audio(&self, sample: &CMSampleBuffer, clock: Option<&CMClock>) {
        if self.stalled() {
            return;
        }
        self.mark_alive();
        if let Some(input) = &self.audio {
            if let Some(seen) = &self.seen {
                seen.store(sys::now_ns(), Ordering::Relaxed);
            }
            if debug_capture() {
                eprintln!("[captura] muestra de audio");
            }
            if let Some(health) = &self.health {
                health.check_audio(sample);
            }
            push_audio_sample(sample, input, capture_presentation(sample, clock));
        }
    }
}

fn warn_audio_once(status: i32, needed: usize) {
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !WARNED.swap(true, Ordering::Relaxed) {
        log::warn!("No se pudo leer el audio capturado (CoreMedia {status}, lista de {needed} bytes)");
    }
}

fn push_audio_sample(sample: &CMSampleBuffer, input: &AudioInput, at: Instant) {
    let pushed = sample.audio_pcm(|AudioPcm { frames, rate, data }| {
        let same_rate = rate == SAMPLE_RATE || rate == 0;
        match data {
            Pcm::F32Planar(left, right) => {
                if same_rate {
                    input.push_planar(left, right, at);
                } else {
                    input.push_resampled(frames, rate, Some(at), |i| [left[i], right[i]]);
                }
            }
            Pcm::F32Interleaved(data, ch) => {
                if same_rate {
                    input.push_interleaved(data, ch, Some(at));
                } else {
                    let right = ch.min(2) - 1;
                    input.push_resampled(frames, rate, Some(at), |i| [data[i * ch], data[i * ch + right]]);
                }
            }
            Pcm::I16Interleaved(data, ch) => {
                if same_rate {
                    input.push_i16_interleaved(data, ch, Some(at));
                } else {
                    let right = ch.min(2) - 1;
                    input.push_resampled(frames, rate, Some(at), |i| {
                        [data[i * ch], data[i * ch + right]].map(|v| v as f32 / 32768.0)
                    });
                }
            }
        }
    });
    if let Err(error) = pushed {
        warn_audio_once(error.status, error.needed);
    }
}

pub fn screen_permission() -> bool {
    CGPreflightScreenCaptureAccess()
}

pub fn request_screen_permission() -> bool {
    CGRequestScreenCaptureAccess()
}

fn with_av_permission(video: bool, then: impl Fn(bool) + Send + 'static) {
    match platform::capture::permission(video) {
        Permission::Authorized => then(true),
        Permission::NotDetermined => {
            log::info!(
                "Solicitando permiso de {} (responde al diálogo de macOS)",
                if video { "cámara" } else { "micrófono" }
            );
            platform::capture::request_permission(video, then);
        }
        Permission::Denied => then(false),
    }
}

pub fn uses_portal_window_picker() -> bool {
    false
}

pub fn set_portal_restore_token(_is_window: bool, _target_id: u32, _token: Option<&str>) {}

pub fn clear_portal_restore_token(_is_window: bool, _target_id: u32) {}

pub fn list_shareable() -> ShareableContent {
    let (tx, rx) = crossbeam_channel::bounded(1);
    platform::capture::fetch_shareable(true, move |content| {
        let mut out = ShareableContent::default();
        if let Some(content) = content {
            for display in content.displays() {
                out.displays.push(DisplayInfo {
                    id: display.id,
                    uuid: platform::cg::display_uuid(display.id),
                    width: display.width,
                    height: display.height,
                });
            }
            let own_pid = std::process::id() as i32;
            for window in content.windows() {
                let Some((app, pid)) = window.app else { continue };
                if window.layer != 0
                    || window.title.is_empty()
                    || window.width < 120.0
                    || window.height < 80.0
                    || pid == own_pid
                {
                    continue;
                }
                out.windows.push(WindowInfo {
                    id: window.id,
                    title: window.title,
                    app,
                    width: window.width as u32,
                    height: window.height as u32,
                });
            }
        }
        let _ = tx.try_send(out);
    });
    rx.recv_timeout(Duration::from_secs(3)).unwrap_or_default()
}

pub fn display_names() -> HashMap<u32, String> {
    let Some(mtm) = MainThreadMarker::new() else { return HashMap::new() };
    objc2::rc::autoreleasepool(|_| {
        let key = NSString::from_str("NSScreenNumber");
        NSScreen::screens(mtm)
            .iter()
            .filter_map(|screen| {
                let number = screen.deviceDescription().objectForKey(&key)?.downcast::<NSNumber>().ok()?;
                Some((number.unsignedIntValue(), screen.localizedName().to_string()))
            })
            .collect()
    })
}

pub fn main_display_id() -> u32 {
    CGMainDisplayID()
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

const NOTIFICATION_CENTER_CHECK: u32 = 20;

fn resolve_stream_target(target: &ScreenTarget, content: &Shareable) -> Option<StreamTarget> {
    Some(match target {
        ScreenTarget::Display { display, cursor } => {
            let ids = content.displays().into_iter().map(|d| d.id);
            StreamTarget::Display { id: display.resolve(ids, platform::cg::display_uuid)?, cursor: *cursor }
        }
        ScreenTarget::Window(id) => StreamTarget::Window(*id),
        ScreenTarget::SystemAudio => StreamTarget::SystemAudio,
    })
}

#[allow(clippy::too_many_arguments)]
fn build_stream(
    content: &Shareable,
    target: &ScreenTarget,
    slot: Option<Arc<FrameSlot>>,
    audio: Option<Arc<AudioInput>>,
    canvas: (f64, f64),
    (interval, max_fps): (CMTime, u32),
    cancelled: Arc<AtomicBool>,
    health: Arc<ScreenHealth>,
    stall_at: Option<Instant>,
    hide_notifications: bool,
) -> Option<ScreenStream> {
    let audio_only = matches!(target, ScreenTarget::SystemAudio);
    let options = StreamOptions {
        canvas,
        interval,
        max_fps,
        pixel_format: if audio_only {
            kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        } else {
            kCVPixelFormatType_32BGRA
        },
        audio_rate: audio.is_some().then_some(SAMPLE_RATE),
        exact_display: true,
        hide_notifications,
    };
    let slot = if audio_only { None } else { slot };
    let sink = Arc::new(Sink { slot, audio, seen: None, cancelled, stall_at, health: Some(health) });
    ScreenStream::build(content, &resolve_stream_target(target, content)?, options, sink)
}

fn frame_interval(fps: u32) -> CMTime {
    CMTime { value: 1, timescale: fps.max(1) as i32, flags: CMTimeFlags::Valid, epoch: 0 }
}

const SCREEN_SILENCE: Duration = Duration::from_secs(3);
const TORN_REOPEN_INTERVAL: Duration = Duration::from_secs(60);
const RENEW_AGE: Duration = Duration::from_secs(600);
const RENEW_SILENCE: Duration = Duration::from_secs(5);

pub struct ScreenCapture {
    running: Arc<Mutex<Option<ScreenStream>>>,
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
        let cancelled = Arc::new(AtomicBool::new(false));
        let (running2, cancelled2) = (running.clone(), cancelled.clone());
        let (canvas_w, canvas_h, fps) = (video.width as f64, video.height as f64, video.fps.max(1));
        let spawned = std::thread::Builder::new()
            .name("streamo-capture".into())
            .spawn(move || {
                let mut warned = false;
                let mut asked = false;
                let mut reopening = false;
                let mut failed_reopens = 0u32;
                while !cancelled2.load(Ordering::Relaxed) {
                    if !screen_permission() {
                        if !asked {
                            asked = true;
                            request_screen_permission();
                            log::warn!("Falta el permiso de grabación de pantalla para {target:?}");
                        }
                        std::thread::sleep(Duration::from_millis(500));
                        continue;
                    }
                    let (tx, rx) = crossbeam_channel::bounded(1);
                    let (target2, slot2, audio2, cancelled3) = (target.clone(), slot.clone(), audio.clone(), cancelled2.clone());
                    let cadence = || screen_fps(
                        fps,
                        active.as_ref().is_none_or(|a| a.load(Ordering::Relaxed)),
                        slot.as_ref().is_some_and(|s| s.standby.load(Ordering::Relaxed)),
                    );
                    let mut current_fps = cadence();
                    let interval = frame_interval(current_fps);
                    let health = Arc::new(ScreenHealth::default());
                    let health2 = health.clone();
                    static SCREEN_STALL: AtomicBool = AtomicBool::new(false);
                    let stall_at = active.is_some().then(|| take_fault("screen-stall", &SCREEN_STALL)).flatten()
                        .map(|after| Instant::now() + after);
                    let hide = !matches!(target, ScreenTarget::Window(_)) && HIDE_NOTIFICATIONS.load(Ordering::Relaxed);
                    let notification_pids = if hide { platform::capture::notification_center_pids() } else { Vec::new() };
                    platform::capture::fetch_shareable(!hide, move |content| {
                        let stream = content.and_then(|content| {
                            build_stream(content, &target2, slot2.clone(), audio2.clone(), (canvas_w, canvas_h), (interval, fps), cancelled3.clone(), health2.clone(), stall_at, hide)
                        });
                        let _ = tx.try_send(stream);
                    });
                    if let Ok(Some(stream)) = rx.recv_timeout(Duration::from_secs(5)) {
                        stream.start();
                        health.alive.store(sys::now_ns(), Ordering::Relaxed);
                        {
                            let mut guard = running2.lock();
                            if cancelled2.load(Ordering::Relaxed) {
                                stream.stop();
                                return;
                            }
                            *guard = Some(stream);
                        }
                        if reopening {
                            log::info!("Captura de {target:?} reabierta");
                        }
                        warned = false;
                        let mut user_stopped = false;
                        let mut refilter = false;
                        let mut ticks = 0u32;
                        let started_at = Instant::now();
                        static SCREEN_STOP: AtomicBool = AtomicBool::new(false);
                        let simulated_stop = active.is_some().then(|| take_fault("screen-stop", &SCREEN_STOP)).flatten();
                        while !cancelled2.load(Ordering::Relaxed) {
                            std::thread::sleep(Duration::from_millis(100));
                            ticks = ticks.wrapping_add(1);
                            let simulated = simulated_stop.is_some_and(|after| started_at.elapsed() >= after);
                            if simulated && simulated_stop.is_some() {
                                log::warn!("Fallo simulado: el sistema detiene la captura de {target:?}");
                            }
                            let stop = running2.lock().as_ref().and_then(ScreenStream::stopped_by_system)
                                .or(simulated.then_some(-3805));
                            if let Some(code) = stop {
                                if code == platform::capture::USER_STOPPED {
                                    if !user_stopped {
                                        user_stopped = true;
                                        log::warn!("Captura de {target:?} detenida por el usuario");
                                    }
                                    continue;
                                }
                                log::warn!("La captura de {target:?} se detuvo ({code}); se vuelve a abrir");
                                if let Some(stream) = running2.lock().take() {
                                    stream.stop();
                                }
                                break;
                            }
                            let silent_ns = sys::now_ns().saturating_sub(health.alive.load(Ordering::Relaxed));
                            if current_fps > 1 && !user_stopped && silent_ns > SCREEN_SILENCE.as_nanos() as u64 {
                                if failed_reopens == 0 || failed_reopens.is_power_of_two() {
                                    log::warn!(
                                        "La captura de {target:?} no entrega nada desde hace {:.1} s; se vuelve a abrir",
                                        silent_ns as f64 / 1e9,
                                    );
                                }
                                if let Some(stream) = running2.lock().take() {
                                    stream.stop();
                                }
                                break;
                            }
                            if !user_stopped && health.torn.load(Ordering::Relaxed) && started_at.elapsed() > TORN_REOPEN_INTERVAL {
                                log::warn!("El sonido del ordenador llega con cortes; se vuelve a abrir {target:?}");
                                if let Some(stream) = running2.lock().take() {
                                    stream.stop();
                                }
                                break;
                            }
                            if !user_stopped && matches!(target, ScreenTarget::SystemAudio) && started_at.elapsed() > RENEW_AGE {
                                let quiet_ns = sys::now_ns().saturating_sub(health.heard.load(Ordering::Relaxed));
                                if quiet_ns > RENEW_SILENCE.as_nanos() as u64 {
                                    if let Some(stream) = running2.lock().take() {
                                        stream.stop();
                                    }
                                    break;
                                }
                            }
                            if !user_stopped && !matches!(target, ScreenTarget::Window(_)) {
                                let wanted = HIDE_NOTIFICATIONS.load(Ordering::Relaxed);
                                let restarted = wanted
                                    && ticks.is_multiple_of(NOTIFICATION_CENTER_CHECK)
                                    && platform::capture::notification_center_pids() != notification_pids;
                                if wanted != hide || restarted {
                                    log::info!("Se rehace el filtro de los avisos de {target:?} (ocultos: {wanted})");
                                    if let Some(stream) = running2.lock().take() {
                                        stream.stop();
                                    }
                                    refilter = true;
                                    break;
                                }
                            }
                            if active.is_none() { continue; }
                            let next_fps = cadence();
                            if next_fps == current_fps {
                                continue;
                            }
                            current_fps = next_fps;
                            health.alive.fetch_max(sys::now_ns(), Ordering::Relaxed);
                            if let Some(running) = running2.lock().as_ref() {
                                running.set_frame_interval(frame_interval(current_fps));
                            }
                        }
                        if cancelled2.load(Ordering::Relaxed) {
                            return;
                        }
                        reopening = true;
                        if refilter {
                            continue;
                        }
                        failed_reopens = if started_at.elapsed() > Duration::from_secs(30) { 0 } else { failed_reopens + 1 };
                        let wait = Duration::from_millis(500 << failed_reopens.min(5)).min(Duration::from_secs(10));
                        let until = Instant::now() + wait;
                        while Instant::now() < until && !cancelled2.load(Ordering::Relaxed) {
                            std::thread::sleep(Duration::from_millis(100));
                        }
                        continue;
                    }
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
                }
            });
        if let Err(e) = spawned {
            log::error!("No se pudo iniciar el hilo de captura: {e}");
        }
        Self { running, cancelled }
    }
}

impl Drop for ScreenCapture {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        if let Some(running) = self.running.lock().take() {
            running.stop();
        }
    }
}

pub struct AvCapture {
    running: Arc<Mutex<Option<Arc<CaptureSession>>>>,
    cancelled: Arc<AtomicBool>,
    seen: Arc<AtomicU64>,
    settled: Arc<AtomicU64>,
    paused: Arc<AtomicBool>,
    switching: Arc<Mutex<()>>,
    wanted: Option<String>,
    video: bool,
}

impl AvCapture {
    pub fn camera(device_id: &str, slot: Arc<FrameSlot>, canvas: (u32, u32), active: Arc<AtomicBool>) -> Self {
        let device = Some(device_id.to_string()).filter(|s| !s.is_empty());
        Self::start(true, Some(canvas), device, Some(slot), None, Some(active))
    }

    pub fn microphone(device_id: Option<&str>, input: Arc<AudioInput>) -> Self {
        Self::start(false, None, device_id.map(str::to_string), None, Some(input), None)
    }

    fn start(
        video: bool,
        canvas: Option<(u32, u32)>,
        device_id: Option<String>,
        slot: Option<Arc<FrameSlot>>,
        audio: Option<Arc<AudioInput>>,
        active: Option<Arc<AtomicBool>>,
    ) -> Self {
        let running = Arc::new(Mutex::new(None));
        let cancelled = Arc::new(AtomicBool::new(false));
        let switching = Arc::new(Mutex::new(()));
        let seen = Arc::new(AtomicU64::new(0));
        let settled = Arc::new(AtomicU64::new(0));
        let paused = Arc::new(AtomicBool::new(false));
        let (running2, cancelled2, switching2) = (running.clone(), cancelled.clone(), switching.clone());
        let (seen2, settled2, paused2) = (seen.clone(), settled.clone(), paused.clone());
        let wanted = device_id.clone();
        with_av_permission(video, move |granted| {
            if !granted {
                log::warn!("Permiso de {} denegado", if video { "cámara" } else { "micrófono" });
                return;
            }
            let (running, cancelled, switching) = (running2.clone(), cancelled2.clone(), switching2.clone());
            let (seen, settled, paused) = (seen2.clone(), settled2.clone(), paused2.clone());
            let (device_id, slot, audio, active) = (device_id.clone(), slot.clone(), audio.clone(), active.clone());
            platform::process::spawn_detached("streamo-av-capture", move || {
                if cancelled.load(Ordering::Relaxed) {
                    return;
                }
                static CAMERA_STALL: AtomicBool = AtomicBool::new(false);
                static MIC_STALL: AtomicBool = AtomicBool::new(false);
                let stall = if video { take_fault("camera-stall", &CAMERA_STALL) } else { take_fault("mic-stall", &MIC_STALL) };
                let stall_at = stall.map(|after| Instant::now() + after);
                let sink = Arc::new(Sink { slot, audio, seen: Some(seen.clone()), cancelled: cancelled.clone(), stall_at, health: None });
                let session = objc2::rc::autoreleasepool(|_| {
                    CaptureSession::build(
                        video,
                        canvas,
                        device_id.as_deref(),
                        kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                        SAMPLE_RATE,
                        sink,
                        debug_capture(),
                    )
                });
                let Some(session) = session.map(Arc::new) else {
                    log::warn!("No se pudo preparar la captura de {}", if video { "cámara" } else { "micrófono" });
                    settled.store(sys::now_ns(), Ordering::Relaxed);
                    return;
                };
                session.start();
                seen.store(sys::now_ns(), Ordering::Relaxed);
                settled.store(sys::now_ns(), Ordering::Relaxed);
                log::info!(
                    "Captura de {} iniciada (running={})",
                    if video { "cámara" } else { "micrófono" },
                    session.is_running()
                );
                {
                    let mut guard = running.lock();
                    if cancelled.load(Ordering::Relaxed) {
                        session.stop();
                        return;
                    }
                    *guard = Some(session);
                }
                let Some(active) = active else { return };
                let (mut idle_since, mut stopped) = (None::<std::time::Instant>, false);
                while !cancelled.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(100));
                    let in_use = active.load(Ordering::Relaxed);
                    if in_use {
                        idle_since = None;
                    }
                    let since = *idle_since.get_or_insert_with(std::time::Instant::now);
                    let stop = !in_use && !stopped && since.elapsed() >= CAMERA_IDLE_STOP;
                    if !(stop || (in_use && stopped)) {
                        continue;
                    }
                    let Some(session) = running.lock().clone() else { break };
                    let _switching = switching.lock();
                    if cancelled.load(Ordering::Relaxed) {
                        break;
                    }
                    if stop {
                        paused.store(true, Ordering::Relaxed);
                        session.stop();
                    } else {
                        session.start();
                        seen.store(sys::now_ns(), Ordering::Relaxed);
                        paused.store(false, Ordering::Relaxed);
                    }
                    stopped = stop;
                    log::info!("Cámara {}", if stop { "detenida: nadie usa sus frames" } else { "reanudada" });
                }
            });
        });
        Self { running, cancelled, seen, settled, paused, switching, wanted, video }
    }

    pub fn needs_restart(&self, follow_default: bool) -> bool {
        let now = sys::now_ns();
        let guard = self.running.lock();
        let Some(running) = guard.as_ref() else {
            let settled = self.settled.load(Ordering::Relaxed);
            let wanted = platform::capture::connected_device_id(self.video, self.wanted.as_deref()).is_some();
            let fallback = !(self.video && self.wanted.is_some())
                && platform::capture::connected_device_id(self.video, None).is_some();
            return settled != 0 && now.saturating_sub(settled) >= REOPEN_AFTER.as_nanos() as u64 && (wanted || fallback);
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
        let switch = platform::capture::connected_device_id(self.video, self.wanted.as_deref()).is_some_and(|id| id != opened);
        switch && (self.wanted.is_some() || follow_default)
    }

    pub fn camera_with_config(
        device_id: &str,
        _settings: &crate::config::CameraSettings,
        slot: Arc<FrameSlot>,
        canvas: (u32, u32),
        active: Arc<AtomicBool>,
    ) -> Self {
        Self::camera(device_id, slot, canvas, active)
    }

    pub fn is_camera(&self) -> bool {
        self.video
    }
}

/// Respaldo multiplataforma en macOS para fuentes de audio Linux.
pub struct ExtraAudioCapture;

impl ExtraAudioCapture {
    pub fn start(
        _backend: platform::audio_sources::AudioSourceBackend,
        _device_id: &str,
        _input: Arc<AudioInput>,
    ) -> Self {
        Self
    }
}

impl Drop for AvCapture {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        if let Some(running) = self.running.lock().take() {
            let switching = self.switching.clone();
            platform::process::spawn_detached("streamo-av-stop", move || {
                let _switching = switching.lock();
                running.stop();
            });
        }
    }
}
