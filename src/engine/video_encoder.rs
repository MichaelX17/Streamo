//! Codificador de vídeo multiplataforma (H.264 / HEVC, hardware o software).
//!
//! - **macOS:** VideoToolbox (`macos.rs`).
//! - **Linux:** NVENC / VA-API / QSV con respaldo `libx264`/`libopenh264`/`libx265` (`native.rs`).
//! - **Windows:** Media Foundation MFTs hardware con respaldo software (`native.rs`).

#[cfg(target_os = "macos")]
mod macos;
#[cfg(not(target_os = "macos"))]
mod native;

use super::flv::{self, MediaPacket};
use super::sys::PixelBuffer;
use crate::config::{EncoderKind, H264Profile, RateControl};
use anyhow::Result;
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Interfaz de backend de codificación de vídeo específico de cada plataforma.
pub trait VideoEncoderBackend: Send + Sync {
    /// Indica si la sesión activa usa aceleración por hardware (`None`: desconocido).
    fn hardware(&self) -> Option<bool>;
    /// Cambia el bitrate objetivo en caliente (kbps).
    fn set_bitrate(&self, kbps: u32) -> bool;
    /// Envía un fotograma para codificar (`0` en caso de éxito; código de error del sistema si falla).
    fn encode_frame(&self, frame: &PixelBuffer, pts_ms: u64, duration_ms: u64, force_keyframe: bool) -> i32;
    /// Invalida la sesión actual para evitar bloqueos al descartarla o durante pruebas de recuperación.
    fn invalidate(&self);
}

#[derive(Clone, Debug)]
pub struct VideoEncoderConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub keyframe_sec: u32,
    pub kind: EncoderKind,
    pub profile: H264Profile,
    pub rate_control: RateControl,
    /// `true` en directo (baja latencia); `false` en grabación local (más margen de calidad).
    pub real_time: bool,
    /// Calidad constante (0.0..=1.0): cuando se indica, reemplaza CBR/ABR para
    /// mantener un QP bajo constante incluso en pantallas estáticas.
    pub quality: Option<f32>,
}

pub type PacketSink = Box<dyn Fn(MediaPacket) + Send + Sync>;

/// Para qué hace falta un keyframe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyframeNeed {
    /// Un destino o una grabación empieza (o se resincroniza): en el siguiente frame.
    Now,
    /// Un destino descartó frames por congestión. Basta el siguiente GOP: un
    /// keyframe forzado lo pagarían en calidad todos los destinos del codificador.
    Recovery,
}

/// Pide un keyframe en la pista indicada (`None`: todas).
pub type KeyframeRequester = Arc<dyn Fn(Option<u8>, KeyframeNeed) + Send + Sync>;

/// Momento del lienzo de un frame. Los GOP se cuentan en ticks del lienzo,
/// así todas las calidades de un lienzo ponen el keyframe en el mismo frame
/// (Twitch Enhanced las corta a la vez para cambiar de calidad).
#[derive(Clone, Copy, Debug)]
pub struct FrameTick {
    /// Tick del lienzo desde que empezó la codificación.
    pub index: u64,
    /// Ticks por segundo del lienzo.
    pub fps: u32,
    /// Un GOP sólo empieza en ticks múltiplos de este valor: los que reciben
    /// todos los codificadores del lienzo (mcm de sus divisores).
    pub align: u64,
}

/// Una petición de recuperación sólo adelanta el keyframe si el siguiente GOP
/// tardaría más que esto (intervalos de keyframe largos).
const RECOVERY_MAX_WAIT_SEC: u64 = 3;
/// Sin GOP previo.
const NO_GOP: u64 = u64::MAX;

/// Cuándo va cada keyframe. Las calidades de Twitch Enhanced comparten uno: el
/// primer codificador que pasa por un tick decide por todos. Si no, una
/// petición que llega mientras se codifica un tick (desde el hilo de un
/// destino) caería en ese tick en unas calidades y en el siguiente en otras.
pub struct KeyframeClock(Mutex<ClockState>);

struct ClockState {
    now: bool,
    recovery: bool,
    /// GOP (tick / ticks por GOP) del último keyframe programado.
    last_gop: u64,
    last_key_tick: u64,
    /// Último tick decidido y si llevaba keyframe.
    decided: Option<(u64, bool)>,
}

impl KeyframeClock {
    pub fn new() -> Arc<Self> {
        Arc::new(Self(Mutex::new(ClockState {
            now: true,
            recovery: false,
            last_gop: NO_GOP,
            last_key_tick: NO_GOP,
            decided: None,
        })))
    }

    fn request(&self, need: KeyframeNeed) {
        let mut state = self.0.lock();
        match need {
            KeyframeNeed::Now => state.now = true,
            KeyframeNeed::Recovery => state.recovery = true,
        }
    }

    /// ¿Va un keyframe en este tick? Al empezar cada GOP, cuando se pidió uno
    /// para ya o cuando una recuperación esperaría demasiado al siguiente GOP.
    fn decide(&self, tick: FrameTick, keyframe_sec: u32) -> bool {
        let mut state = self.0.lock();
        if let Some((index, keyframe)) = state.decided
            && index == tick.index
        {
            return keyframe;
        }
        if !tick.index.is_multiple_of(tick.align.max(1)) {
            return false;
        }
        let fps = u64::from(tick.fps.max(1));
        let gop_ticks = (fps * u64::from(keyframe_sec.clamp(1, 10))).max(1);
        let gop = tick.index / gop_ticks;
        let scheduled = std::mem::replace(&mut state.last_gop, gop) != gop;
        let now = std::mem::take(&mut state.now);
        let recovery = state.recovery && {
            let max_wait = RECOVERY_MAX_WAIT_SEC * fps;
            let until_next = gop_ticks - tick.index % gop_ticks;
            let last = state.last_key_tick;
            until_next > max_wait && (last == NO_GOP || tick.index.saturating_sub(last) >= max_wait)
        };
        let keyframe = scheduled || now || recovery;
        if keyframe {
            state.recovery = false;
            state.last_key_tick = tick.index;
        }
        state.decided = Some((tick.index, keyframe));
        keyframe
    }
}

/// Lo que comparte el callback del backend con el codificador.
pub(super) struct CallbackCtx {
    sink: PacketSink,
    pub(super) hevc: bool,
    /// Pista de vídeo de los paquetes (Enhanced RTMP multipista; 0 normalmente).
    track: u8,
    last_config: Mutex<Vec<u8>>,
    encoded: AtomicU64,
    failed: AtomicU64,
    /// Sesión vigente: lo que entregue una sesión ya sustituida se descarta
    /// (iría detrás del keyframe de la nueva con tiempos anteriores).
    pub(super) generation: AtomicU64,
    /// Errores seguidos que devuelve el backend en el callback.
    failing: AtomicU32,
    /// Última vez (`sys::now_ns`) que la sesión vigente llamó al callback.
    last_output_ns: AtomicU64,
}

impl CallbackCtx {
    pub(super) fn record_error(&self, generation: u64, status: i32) {
        if self.generation.load(Ordering::Acquire) != generation {
            return;
        }
        self.last_output_ns.store(super::sys::now_ns(), Ordering::Relaxed);
        self.failed.fetch_add(1, Ordering::Relaxed);
        // Estado 0 sin muestra: frame descartado sin fallo de la sesión.
        if status != 0 {
            self.failing.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_packet(
        &self,
        generation: u64,
        pts_ms: i64,
        dts_ms: i64,
        keyframe: bool,
        config: Option<&[u8]>,
        len: usize,
        write_data: impl FnOnce(&mut Vec<u8>) -> bool,
    ) {
        if self.generation.load(Ordering::Acquire) != generation {
            return;
        }
        self.last_output_ns.store(super::sys::now_ns(), Ordering::Relaxed);
        self.failing.store(0, Ordering::Relaxed);

        let ts_ms = dts_ms.max(0) as u32;
        if keyframe
            && let Some(config) = config
        {
            let mut last = self.last_config.lock();
            if last.as_slice() != config {
                let mut header = flv::video_sequence_header_track(config, self.hevc, self.track);
                header.ts_ms = ts_ms;
                (self.sink)(header);
                *last = config.to_vec();
            }
        }
        if len == 0 {
            return;
        }
        let cts = (pts_ms - dts_ms).clamp(0, 10_000) as i32;
        let packet = flv::video_frame_track(len, keyframe, ts_ms, cts, self.hevc, self.track, write_data);
        if let Some(packet) = packet {
            self.encoded.fetch_add(1, Ordering::Relaxed);
            (self.sink)(packet);
        }
    }
}

pub struct VideoEncoder {
    shared: Arc<Shared>,
    cfg: VideoEncoderConfig,
    input_size: (u32, u32),
    ctx: Arc<CallbackCtx>,
    bitrate_kbps: AtomicU32,
}

/// Lo que comparte el codificador con el hilo que recrea su sesión.
struct Shared {
    live: Mutex<Arc<dyn VideoEncoderBackend>>,
    keyframes: Arc<KeyframeClock>,
    /// Envíos seguidos que el backend ha rechazado.
    rejected: AtomicU32,
    /// Hay un hilo creando la sesión de reemplazo.
    rebuilding: AtomicBool,
    last_rebuild: Mutex<Option<Instant>>,
    rebuilds: AtomicU64,
    /// Lo que informa la sesión vigente: 0 no lo dice, 1 software, 2 hardware.
    /// Fuera del cerrojo de la sesión, que se mantiene durante cada envío.
    hardware: AtomicU8,
    /// Último envío (`sys::now_ns`) y desde cuándo se cuenta un silencio del
    /// callback (se reinicia al instalar una sesión o tras un hueco de envíos).
    last_submit_ns: AtomicU64,
    stall_from_ns: AtomicU64,
}

/// `kVTInvalidSessionErr` / sesión invalidada.
const INVALID_SESSION: i32 = -12903;
/// `kVTVideoEncoderMalfunctionErr` / fallo fatal del codificador.
const ENCODER_MALFUNCTION: i32 = -12911;
/// Entre dos intentos de recrear la sesión.
const REBUILD_COOLDOWN: Duration = Duration::from_secs(2);
/// Una sesión que acepta frames pero no entrega nada durante este tiempo está
/// colgada. Si dejan de enviarse frames más de la mitad, la cuenta vuelve a
/// empezar (ver `stall_reference`).
const OUTPUT_STALL_NS: u64 = 3_000_000_000;

/// Desde cuándo se cuenta el silencio del callback al enviar en `now` (el
/// envío anterior fue en `previous`): tras un hueco de envíos, desde ahora.
fn stall_reference(now: u64, previous: u64, from: u64) -> u64 {
    if now.saturating_sub(previous) > OUTPUT_STALL_NS / 2 { now } else { from }
}

fn hardware_code(hardware: Option<bool>) -> u8 {
    match hardware {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    }
}

fn open_backend(
    cfg: &VideoEncoderConfig,
    input_size: (u32, u32),
    kbps: u32,
    ctx: &Arc<CallbackCtx>,
) -> Result<(Arc<dyn VideoEncoderBackend>, u64)> {
    #[cfg(target_os = "macos")]
    {
        macos::open_backend(cfg, input_size, kbps, ctx)
    }
    #[cfg(not(target_os = "macos"))]
    {
        native::open_backend(cfg, input_size, kbps, ctx)
    }
}

/// Hace vigente la sesión `live`: desde aquí se descarta lo que entregue la anterior.
fn install(shared: &Shared, ctx: &CallbackCtx, (live, generation): (Arc<dyn VideoEncoderBackend>, u64)) -> Arc<dyn VideoEncoderBackend> {
    let mut current = shared.live.lock();
    shared.hardware.store(hardware_code(live.hardware()), Ordering::Relaxed);
    shared.stall_from_ns.store(super::sys::now_ns(), Ordering::Relaxed);
    ctx.failing.store(0, Ordering::Relaxed);
    ctx.generation.store(generation, Ordering::Release);
    shared.rejected.store(0, Ordering::Relaxed);
    // La sesión nueva empieza en keyframe (y, en un grupo, todas las calidades con ella).
    shared.keyframes.request(KeyframeNeed::Now);
    std::mem::replace(&mut *current, live)
}

impl VideoEncoder {
    pub fn new(cfg: &VideoEncoderConfig, sink: PacketSink) -> Result<Self> {
        Self::new_track(cfg, 0, (cfg.width, cfg.height), sink)
    }

    /// Codificador cuyos paquetes van a la pista `track` de una conexión
    /// multipista. Acepta frames de cualquier tamaño: el backend los escala
    /// al de la sesión (así cada calidad sale del mismo frame compuesto).
    pub fn new_track(cfg: &VideoEncoderConfig, track: u8, input_size: (u32, u32), sink: PacketSink) -> Result<Self> {
        Self::new_in_group(cfg, track, input_size, sink, KeyframeClock::new())
    }

    /// Como [`Self::new_track`], con los keyframes de `keyframes` (compartido por
    /// las calidades de una misma conexión).
    pub fn new_in_group(
        cfg: &VideoEncoderConfig,
        track: u8,
        input_size: (u32, u32),
        sink: PacketSink,
        keyframes: Arc<KeyframeClock>,
    ) -> Result<Self> {
        let ctx = Arc::new(CallbackCtx {
            sink,
            hevc: cfg.kind.is_hevc(),
            track,
            last_config: Mutex::new(Vec::new()),
            encoded: AtomicU64::new(0),
            failed: AtomicU64::new(0),
            generation: AtomicU64::new(0),
            failing: AtomicU32::new(0),
            last_output_ns: AtomicU64::new(0),
        });
        let kbps = cfg.bitrate_kbps.max(100);
        let (live, generation) = open_backend(cfg, input_size, kbps, &ctx)?;
        ctx.generation.store(generation, Ordering::Release);
        let hardware = AtomicU8::new(hardware_code(live.hardware()));
        Ok(Self {
            shared: Arc::new(Shared {
                hardware,
                last_submit_ns: AtomicU64::new(0),
                stall_from_ns: AtomicU64::new(super::sys::now_ns()),
                live: Mutex::new(live),
                keyframes,
                rejected: AtomicU32::new(0),
                rebuilding: AtomicBool::new(false),
                last_rebuild: Mutex::new(None),
                rebuilds: AtomicU64::new(0),
            }),
            cfg: cfg.clone(),
            input_size,
            ctx,
            bitrate_kbps: AtomicU32::new(kbps),
        })
    }

    /// ¿Codifica el chip? (`None`: el backend no lo informa).
    pub fn hardware(&self) -> Option<bool> {
        match self.shared.hardware.load(Ordering::Relaxed) {
            0 => None,
            code => Some(code == 2),
        }
    }

    /// Bitrate de vídeo actual (kbps).
    pub fn bitrate_kbps(&self) -> u32 {
        self.bitrate_kbps.load(Ordering::Relaxed)
    }

    /// Cambia el bitrate sin reiniciar la sesión (bitrate dinámico).
    /// Suelta el cerrojo antes de llamar al backend para no frenar `encode`.
    pub fn set_bitrate(&self, kbps: u32) -> bool {
        let kbps = kbps.clamp(100, 500_000);
        let live = self.shared.live.lock().clone();
        let ok = live.set_bitrate(kbps);
        if ok {
            self.bitrate_kbps.store(kbps, Ordering::Relaxed);
        }
        ok
    }

    /// Pide un keyframe (a todo su grupo, si comparte reloj).
    pub fn request(&self, need: KeyframeNeed) {
        self.shared.keyframes.request(need);
    }

    fn keyframe_at(&self, tick: FrameTick) -> bool {
        self.shared.keyframes.decide(tick, self.cfg.keyframe_sec)
    }

    /// Codifica un frame con su tiempo de medios como reloj del GOP (sin lienzo).
    #[cfg(test)]
    pub fn encode(&self, frame: &PixelBuffer, pts_ms: u64, duration_ms: u64) -> bool {
        let fps = self.cfg.fps.max(1);
        let tick = FrameTick { index: pts_ms * u64::from(fps) / 1000, fps, align: 1 };
        self.encode_at(frame, pts_ms, duration_ms, tick)
    }

    pub fn encode_at(&self, frame: &PixelBuffer, pts_ms: u64, duration_ms: u64, tick: FrameTick) -> bool {
        let shared = &self.shared;
        let keyframe = self.keyframe_at(tick);
        let live = shared.live.lock().clone();
        let status = live.encode_frame(frame, pts_ms, duration_ms, keyframe);
        let stalled = status == 0 && self.output_stalled();
        let rejected = if status == 0 {
            shared.rejected.store(0, Ordering::Relaxed);
            0
        } else {
            if keyframe {
                shared.keyframes.request(KeyframeNeed::Now);
            }
            self.ctx.failed.fetch_add(1, Ordering::Relaxed);
            shared.rejected.fetch_add(1, Ordering::Relaxed) + 1
        };
        if let Some(reason) = self.lost(status, rejected, stalled) {
            self.recover(reason);
        }
        status == 0
    }

    /// ¿Lleva la sesión `OUTPUT_STALL_NS` aceptando frames sin llamar al
    /// callback (ni con un frame descartado)? Un hueco de envíos (la composición
    /// falló un rato) vuelve a empezar la cuenta: no es culpa de la sesión.
    fn output_stalled(&self) -> bool {
        let shared = &self.shared;
        let now = super::sys::now_ns();
        let previous = shared.last_submit_ns.swap(now, Ordering::Relaxed);
        let from = stall_reference(now, previous, shared.stall_from_ns.load(Ordering::Relaxed));
        shared.stall_from_ns.store(from, Ordering::Relaxed);
        now.saturating_sub(from.max(self.ctx.last_output_ns.load(Ordering::Relaxed))) > OUTPUT_STALL_NS
    }

    /// Si la sesión ya no codifica, por qué.
    fn lost(&self, status: i32, rejected: u32, stalled: bool) -> Option<String> {
        if matches!(status, INVALID_SESSION | ENCODER_MALFUNCTION) {
            return Some(format!("encoder {status}"));
        }
        if stalled {
            return Some(format!("sin salida en {} s", OUTPUT_STALL_NS / 1_000_000_000));
        }
        let limit = self.cfg.fps.max(10);
        if rejected >= limit {
            return Some(format!("{rejected} envíos rechazados ({status})"));
        }
        let failing = self.ctx.failing.load(Ordering::Relaxed);
        (failing >= limit).then(|| format!("{failing} frames seguidos con error"))
    }

    /// Sustituye la sesión por otra igual, creada en otro hilo: crearla y
    /// precalentarla no debe parar el hilo de composición (ni los demás
    /// lienzos y calidades). Quien usa este codificador no nota el cambio.
    fn recover(&self, reason: String) {
        let shared = &self.shared;
        {
            let mut last = shared.last_rebuild.lock();
            let now = Instant::now();
            if last.is_some_and(|t| now.saturating_duration_since(t) < REBUILD_COOLDOWN) {
                return;
            }
            if shared.rebuilding.swap(true, Ordering::AcqRel) {
                return;
            }
            *last = Some(now);
        }
        let (w, h) = (self.cfg.width, self.cfg.height);
        log::warn!("Codificador {} {w}×{h} sin respuesta ({reason}): se recrea la sesión", self.cfg.kind.label());
        let (shared, ctx, cfg, input_size) = (self.shared.clone(), self.ctx.clone(), self.cfg.clone(), self.input_size);
        let kbps = self.bitrate_kbps();
        let rebuild = move || {
            platform::process::set_thread_qos(platform::process::ThreadQos::UserInitiated);
            let opened = platform::with_autorelease_pool(|| open_backend(&cfg, input_size, kbps, &ctx));
            match opened {
                Ok(opened) => {
                    let old = install(&shared, &ctx, opened);
                    shared.rebuilds.fetch_add(1, Ordering::Relaxed);
                    log::info!("Codificador {w}×{h} recreado");
                    old.invalidate();
                    *shared.last_rebuild.lock() = Some(Instant::now());
                    shared.rebuilding.store(false, Ordering::Release);
                    drop(old);
                }
                Err(e) => {
                    log::error!("No se pudo recrear el codificador {w}×{h}: {e:#}");
                    *shared.last_rebuild.lock() = Some(Instant::now());
                    shared.rebuilding.store(false, Ordering::Release);
                }
            }
        };
        if let Err(e) = std::thread::Builder::new().name("streamo-venc-rebuild".into()).spawn(rebuild) {
            log::error!("No se pudo lanzar la recreación del codificador: {e}");
            self.shared.rebuilding.store(false, Ordering::Release);
        }
    }

    pub fn frames_encoded(&self) -> u64 {
        self.ctx.encoded.load(Ordering::Relaxed)
    }

    pub fn frames_failed(&self) -> u64 {
        self.ctx.failed.load(Ordering::Relaxed)
    }

    /// Veces que se ha recreado la sesión del codificador.
    #[cfg(test)]
    fn rebuilds(&self) -> u64 {
        self.shared.rebuilds.load(Ordering::Relaxed)
    }

    /// Simula que el sistema pierde la sesión.
    #[cfg(test)]
    fn invalidate_session(&self) {
        self.shared.live.lock().invalidate();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::sys::{FrameBufferPool, FrameColorMatrix, PixelFormat};

    fn test_nv12_frame(w: u32, h: u32) -> PixelBuffer {
        let pool = FrameBufferPool::new(w, h, PixelFormat::Nv12, FrameColorMatrix::Bt709Video).unwrap();
        crate::engine::sys::into_pixel_buffer(pool.next().unwrap())
    }

    #[test]
    fn warmup_never_publishes_a_sample_or_consumes_the_first_keyframe() {
        let cfg = VideoEncoderConfig {
            width: 640, height: 360, fps: 60, bitrate_kbps: 2500, keyframe_sec: 2,
            kind: EncoderKind::H264Hardware, profile: H264Profile::High, rate_control: RateControl::Cbr,
            real_time: true, quality: None,
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let encoder = VideoEncoder::new(&cfg, Box::new(move |pkt| tx.send(pkt).unwrap())).unwrap();
        assert_eq!((encoder.frames_encoded(), encoder.frames_failed()), (0, 0));
        assert!(rx.try_recv().is_err());

        let frame = test_nv12_frame(640, 360);
        assert!(encoder.encode(&frame, 123, 17));
        drop(encoder); // drena los callbacks pendientes
        let packets: Vec<_> = rx.into_iter().collect();
        assert_eq!(packets.len(), 2);
        assert!(packets[0].header);
        assert!(packets[1].keyframe && !packets[1].header);
        assert_eq!(packets[1].ts_ms, 123);
    }

    #[test]
    fn encoders_emit_periodic_keyframes_in_media_time() {
        let frame = test_nv12_frame(320, 180);
        for kind in [EncoderKind::H264Hardware, EncoderKind::HevcHardware] {
            let cfg = VideoEncoderConfig {
                width: 320, height: 180, fps: 4, bitrate_kbps: 400, keyframe_sec: 1,
                kind, profile: H264Profile::High, rate_control: RateControl::Cbr,
                real_time: true, quality: None,
            };
            let (tx, rx) = std::sync::mpsc::channel();
            let encoder = VideoEncoder::new(&cfg, Box::new(move |pkt| tx.send(pkt).unwrap())).unwrap();
            for pts in [0, 250, 500, 750, 1000] {
                assert!(encoder.encode(&frame, pts, 250));
            }
            drop(encoder);
            let keyframes: Vec<_> = rx.into_iter().filter(|p| !p.header && p.keyframe).map(|p| p.ts_ms).collect();
            assert!(keyframes.starts_with(&[0]) && keyframes.len() >= 2, "{kind:?}: {keyframes:?}");
        }
    }

    #[test]
    fn a_lost_session_is_recreated_and_resumes_with_a_keyframe() {
        let cfg = VideoEncoderConfig {
            width: 320, height: 180, fps: 30, bitrate_kbps: 800, keyframe_sec: 2,
            kind: EncoderKind::H264Hardware, profile: H264Profile::High, rate_control: RateControl::Cbr,
            real_time: true, quality: None,
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let encoder = VideoEncoder::new(&cfg, Box::new(move |pkt| tx.send(pkt).unwrap())).unwrap();
        let frame = test_nv12_frame(320, 180);
        for i in 0..5 {
            assert!(encoder.encode(&frame, i * 33, 33));
        }
        encoder.invalidate_session();
        // El primer envío tras perder la sesión falla y la recrea en otro hilo.
        assert!(!encoder.encode(&frame, 5 * 33, 33));
        let deadline = Instant::now() + Duration::from_secs(5);
        while encoder.rebuilds() == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(encoder.rebuilds(), 1);
        for i in 6..12 {
            assert!(encoder.encode(&frame, i * 33, 33));
        }
        drop(encoder);
        let frames: Vec<_> = rx.into_iter().filter(|p| !p.header).collect();
        let times: Vec<_> = frames.iter().map(|p| p.ts_ms).collect();
        assert!(times.windows(2).all(|w| w[0] < w[1]), "{times:?}");
        let resumed = frames.iter().position(|p| p.ts_ms >= 6 * 33).unwrap();
        assert!(frames[resumed].keyframe, "{times:?}");
        assert!(frames.len() >= 6, "expected resumed frames, got {}", frames.len());
    }

    #[test]
    fn a_session_that_accepts_frames_but_never_answers_is_lost() {
        const S: u64 = 1_000_000_000;
        let stalled = |now: u64, previous: u64, from: u64, output: u64| {
            let from = stall_reference(now, previous, from);
            now.saturating_sub(from.max(output)) > OUTPUT_STALL_NS
        };
        assert!(stalled(100 * S, 100 * S - S / 30, 90 * S, 96 * S));
        assert!(!stalled(100 * S, 100 * S - S / 30, 90 * S, 99 * S));
        assert!(!stalled(100 * S, 98 * S, 90 * S, 50 * S));
        assert!(!stalled(100 * S, 0, 0, 0));
    }

    #[test]
    fn keyframes_align_across_tracks_and_recovery_waits_for_the_next_gop() {
        let open = |fps, keyframe_sec, clock: &Arc<KeyframeClock>| {
            let cfg = VideoEncoderConfig {
                width: 320, height: 180, fps, bitrate_kbps: 400, keyframe_sec,
                kind: EncoderKind::H264Hardware, profile: H264Profile::High, rate_control: RateControl::Cbr,
                real_time: true, quality: None,
            };
            VideoEncoder::new_in_group(&cfg, 0, (320, 180), Box::new(|_| {}), clock.clone()).unwrap()
        };
        let clock = KeyframeClock::new();
        let (full, half) = (open(60, 2, &clock), open(30, 2, &clock));
        let mut keys: [Vec<u64>; 2] = [vec![], vec![]];
        for index in (1001..1500).filter(|&i| i != 1080) {
            let tick = FrameTick { index, fps: 60, align: 2 };
            if full.keyframe_at(tick) { keys[0].push(index); }
            if index == 1300 {
                full.request(KeyframeNeed::Recovery);
            }
            if index == 1402 {
                half.request(KeyframeNeed::Now);
            }
            if index % 2 == 0 && half.keyframe_at(tick) { keys[1].push(index); }
        }
        assert_eq!(keys[0], [1002, 1082, 1200, 1320, 1404, 1440]);
        assert_eq!(keys[0], keys[1]);

        let long = open(30, 10, &KeyframeClock::new());
        let mut keys = vec![];
        for index in 0..400 {
            if index == 30 { long.request(KeyframeNeed::Recovery); }
            if long.keyframe_at(FrameTick { index, fps: 30, align: 1 }) { keys.push(index); }
        }
        assert_eq!(keys, [0, 90, 300]);
    }

    /// Milestone M2: codifica 60 frames sintéticos H.264 + audio AAC y los empaqueta en MP4.
    #[test]
    fn encodes_60_frames_and_audio_to_valid_mp4() {
        use crate::engine::flv::StreamInfo;
        use crate::engine::recorder::mux_test_mp4;

        let cfg = VideoEncoderConfig {
            width: 320, height: 180, fps: 30, bitrate_kbps: 800, keyframe_sec: 1,
            kind: EncoderKind::H264Hardware, profile: H264Profile::High, rate_control: RateControl::Cbr,
            real_time: true, quality: None,
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let encoder = VideoEncoder::new(&cfg, Box::new(move |pkt| tx.send(pkt).unwrap())).unwrap();
        let frame = test_nv12_frame(320, 180);
        for i in 0..60u64 {
            assert!(encoder.encode(&frame, i * 33, 33));
        }
        drop(encoder);

        let mut packets: Vec<_> = rx.into_iter().collect();
        let video_frames = packets.iter().filter(|p| !p.header).count();
        assert_eq!(video_frames, 60);
        assert!(packets.iter().any(|p| p.header));

        // Añade audio AAC si el codificador AAC del sistema está disponible.
        if let Ok(mut aac) = platform::aac::AacEncoder::new(48_000, 48_000, 2, 1024, 128_000) {
            packets.push(flv::audio_sequence_header());
            let mut pcm = vec![0.0f32; 1024 * 2];
            for block in 0..90u32 {
                for i in 0..1024 {
                    let t = (block as f32 * 1024.0 + i as f32) / 48_000.0;
                    let s = (2.0 * std::f32::consts::PI * 440.0 * t).sin() * 0.25;
                    pcm[i * 2] = s;
                    pcm[i * 2 + 1] = s;
                }
                if let Ok(Some(bytes)) = aac.encode(&pcm) {
                    let ts_ms = (u64::from(block) * 1024 * 1000 / 48_000) as u32;
                    packets.push(flv::audio_frame(bytes, ts_ms));
                }
            }
        }

        let info = StreamInfo { width: 320, height: 180, fps: 30, video_kbps: 800, audio_kbps: 128, hevc: false };
        let bytes = mux_test_mp4(&info, &packets);
        assert!(bytes.len() > 2048, "MP4 too small: {} bytes", bytes.len());
        assert!(bytes.windows(4).any(|w| w == b"ftyp"));
        assert!(bytes.windows(4).any(|w| w == b"moov"));
        assert!(bytes.windows(4).any(|w| w == b"avcC"));

        // Si `ffmpeg` está instalado, decodifica el MP4 completo (archivo buscable) para confirmar 0 errores.
        let tmp = std::env::temp_dir().join(format!("streamo_m2_test_{}.mp4", std::process::id()));
        if std::fs::write(&tmp, &bytes).is_ok() {
            let result = std::process::Command::new("ffmpeg")
                .args(["-hide_banner", "-v", "error", "-i"])
                .arg(&tmp)
                .args(["-f", "null", "-"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::piped())
                .output();
            let _ = std::fs::remove_file(&tmp);
            if let Ok(out) = result {
                assert!(
                    out.status.success(),
                    "ffmpeg decode failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
                assert!(
                    out.stderr.is_empty(),
                    "ffmpeg reported decode errors: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
            }
        }
    }
}
