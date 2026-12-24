//! Mezclador de audio (48 kHz estéreo float) y codificador AAC-LC (AudioToolbox).

use super::flv::{self, MediaPacket};
use super::audio_filters::{FilterRack, FilterTelemetry, FilterTelemetryAtomics};
use super::voice::{ClipDetector, LIMITER_LOOKAHEAD, Limiter, VoiceChain};
use anyhow::{Result, bail};
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::sync::{Arc, Weak};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub const SAMPLE_RATE: u32 = 48_000;
pub const BLOCK_FRAMES: usize = 1024;
const CHANNELS: usize = 2;
/// Latencia máxima acumulada por entrada antes de descartar (≈170 ms).
const MAX_BUFFERED: usize = BLOCK_FRAMES * 8;
const PRIME_LEVEL: usize = BLOCK_FRAMES * 2;
/// Desfase máximo absorbido como flujo continuo (80 ms = 3840 muestras):
/// evita insertar ceros o recortar muestras por jitter del planificador de Linux/PipeWire.
/// Sólo por encima de este umbral se aplica un resync con fundido suave.
const JITTER_TOLERANCE: usize = SAMPLE_RATE as usize * 80 / 1000;
/// Corrección máxima de frecuencia del PLL adaptativo (±0,15 % = ±1500 ppm,
/// totalmente inaudible y suficiente para absorber derivas de reloj USB/PipeWire).
const PLL_MAX_CORRECTION: f64 = 0.0015;
/// Banda muerta del PLL (1 ms = 48 muestras): por debajo, ruta rápida 1:1 exacta.
const PLL_DEADBAND_SAMPLES: f64 = 48.0;
/// Ganancia proporcional del PLL (10 ms de error sostenido → 0,1 % de corrección).
const PLL_KP: f64 = 1.0 / 480_000.0;
/// Suavizado exponencial del error de deriva para filtrar el jitter de paquetes.
const PLL_EMA_ALPHA: f64 = 0.08;

fn load_f32(a: &AtomicU32) -> f32 {
    f32::from_bits(a.load(Ordering::Relaxed))
}

fn store_f32(a: &AtomicU32, v: f32) {
    a.store(v.to_bits(), Ordering::Relaxed);
}

/// Una entrada del mezclador (micrófono, audio del sistema…).
pub struct AudioInput {
    buf: Mutex<InputBuffer>,
    resampler: Mutex<Resampler>,
    resampled: AtomicBool,
    primed: AtomicBool,
    volume: AtomicU32,
    muted: AtomicBool,
    peak: [AtomicU32; 2],
    /// Marca de tiempo (ns) del último push; para saber si la entrada está viva.
    last_push_ns: AtomicU64,
    /// Micrófono: si sólo llega señal por un canal, se oye por los dos.
    fix_one_sided: bool,
    /// Paso alto y compresor (ver `voice`), antes del volumen.
    voice_processing: AtomicBool,
    /// Micrófono: vigila si la señal ya llega recortada del dispositivo.
    detect_clips: bool,
    /// Marca de tiempo (ns) del último recorte en la entrada.
    last_clip_ns: AtomicU64,
    /// Último aviso en el registro y recortes contados desde entonces.
    clip_log: Mutex<(u64, u32)>,
    /// Rack de filtros listo para intercambio sin bloqueo en el hilo de audio.
    pending_filters: Mutex<Option<FilterRack>>,
    /// Telemetría en tiempo real del rack de filtros (pico de salida y reducción de ganancia dB).
    filter_telemetry: Arc<FilterTelemetryAtomics>,
    /// Nombre espejo en `streamo-obs-host` para plugins OBS (`obs_volmeter_t`, p. ej. TalkTure).
    obs_mirror_name: parking_lot::RwLock<Option<String>>,
}

/// Tiempo que el mezclador muestra el aviso de saturación tras un recorte.
const CLIP_HOLD_NS: u64 = 3_000_000_000;
/// Como mucho un aviso de saturación por minuto en el registro.
const CLIP_LOG_INTERVAL_NS: u64 = 60_000_000_000;

/// Bloques consecutivos de silencio (~530 ms a 48 kHz / 1024 muestras) que se siguen
/// reflejando a `streamo-obs-host` para que `obs_volmeter_t` decaiga limpiamente a -inf dB
/// antes de pausar el envío en silencio sostenido.
const OBS_SILENT_TAIL_BLOCKS: u8 = 25;

struct InputBuffer {
    samples: VecDeque<[f32; CHANNELS]>,
    /// Ancla temporal cuando la fuente tiene reloj de presentación: instante de
    /// referencia y muestras ya consumidas desde él (sin acumular redondeos a ns).
    anchor: Option<(Instant, u64)>,
    /// True una vez alineado el primer bloque activo: evita drenar muestras o
    /// insertar ceros ante jitter de `block_time` menor que `JITTER_TOLERANCE`.
    streaming: bool,
    /// Error de deriva suavizado (en muestras; >0 fuente lenta, <0 fuente rápida).
    drift_ema: f64,
    /// True cuando el remuestreador fraccional PLL está activo.
    pll_active: bool,
    /// Paso fraccional de lectura del PLL (1.0 ± `PLL_MAX_CORRECTION`).
    pll_step: f64,
    /// Fase fraccional acumulada dentro de `[0.0, 1.0)`.
    pll_frac: f64,
    /// Búfer temporal reutilizable para mezclar sin asignaciones en estado estacionario.
    scratch: Vec<[f32; CHANNELS]>,
    /// Lo siguiente que llegue debe entrar con fundido (el último paquete se
    /// descartó entero tras un fundido de salida).
    fade_next: bool,
    one_sided: OneSided,
    voice: VoiceChain,
    /// Si el último bloque pasó por `voice` (al reactivarlo se parte de cero).
    voice_active: bool,
    clips: ClipDetector,
    filters: Option<FilterRack>,
    /// Bloques consecutivos de silencio/mute ya reflejados al host OBS.
    obs_silent_streak: u8,
}

impl Default for InputBuffer {
    fn default() -> Self {
        Self {
            samples: VecDeque::new(),
            anchor: None,
            streaming: false,
            drift_ema: 0.0,
            pll_active: false,
            pll_step: 1.0,
            pll_frac: 0.0,
            scratch: Vec::with_capacity(BLOCK_FRAMES),
            fade_next: false,
            one_sided: OneSided::default(),
            voice: VoiceChain::default(),
            voice_active: false,
            clips: ClipDetector::default(),
            filters: None,
            obs_silent_streak: OBS_SILENT_TAIL_BLOCKS,
        }
    }
}

/// Detecta un micro que sólo entrega por un canal (una interfaz de dos entradas
/// con el micro en la 1): sin esto, la voz saldría sólo por la izquierda.
#[derive(Default)]
struct OneSided {
    /// Canal que se copia al otro.
    active: Option<usize>,
    /// Muestras seguidas con señal en un solo canal / en los dos.
    one: usize,
    both: usize,
}

/// Con señal: por encima de -50 dBFS (RMS del paquete).
const ONE_SIDED_SIGNAL: f32 = 0.003;
/// El otro canal, 40 dB (o más) por debajo: mudo.
const ONE_SIDED_RATIO: f32 = 0.01;
/// Un segundo seguido antes de cambiar de modo.
const ONE_SIDED_HOLD: usize = SAMPLE_RATE as usize;

impl OneSided {
    /// Analiza las muestras recién añadidas y, si toca, copia el canal con voz al otro.
    fn process(&mut self, samples: &mut VecDeque<[f32; CHANNELS]>, from: usize) {
        let n = samples.len().saturating_sub(from);
        if n == 0 {
            return;
        }
        let mut energy = [0f32; 2];
        for s in samples.range(from..) {
            energy[0] += s[0] * s[0];
            energy[1] += s[1] * s[1];
        }
        let rms = energy.map(|e| (e / n as f32).sqrt());
        let loud = if rms[0] >= rms[1] { 0 } else { 1 };
        if rms[loud] > ONE_SIDED_SIGNAL {
            if rms[1 - loud] < rms[loud] * ONE_SIDED_RATIO {
                self.one += n;
                self.both = 0;
                if self.active.is_none() && self.one >= ONE_SIDED_HOLD {
                    self.active = Some(loud);
                    log::info!("Micrófono: sólo llega señal por el canal {}; se oye por los dos", if loud == 0 { "izquierdo" } else { "derecho" });
                }
            } else if rms[1 - loud] >= rms[loud] * 0.1 {
                self.both += n;
                self.one = 0;
                if self.active.is_some() && self.both >= ONE_SIDED_HOLD {
                    self.active = None;
                    log::info!("Micrófono: llega señal por los dos canales; vuelve a estéreo");
                }
            }
        }
        if let Some(ch) = self.active {
            for s in samples.range_mut(from..) {
                s[1 - ch] = s[ch];
            }
        }
    }
}

impl InputBuffer {
    fn start(&self) -> Option<Instant> {
        self.anchor.map(|(origin, pos)| origin + sample_duration_u64(pos))
    }

    fn end(&self) -> Option<Instant> {
        self.anchor.map(|(origin, pos)| origin + sample_duration_u64(pos + self.samples.len() as u64))
    }

    fn advance(&mut self, samples: usize) {
        if let Some((_, pos)) = &mut self.anchor {
            *pos += samples as u64;
        }
    }

    fn reset_pll(&mut self) {
        self.drift_ema = 0.0;
        self.pll_active = false;
        self.pll_step = 1.0;
        self.pll_frac = 0.0;
    }

    fn update_pll(&mut self, err_samples: f64) {
        self.drift_ema = self.drift_ema * (1.0 - PLL_EMA_ALPHA) + err_samples * PLL_EMA_ALPHA;
        if !self.pll_active {
            if self.drift_ema.abs() > PLL_DEADBAND_SAMPLES {
                self.pll_active = true;
            } else {
                self.pll_step = 1.0;
                return;
            }
        } else if self.drift_ema.abs() < PLL_DEADBAND_SAMPLES * 0.25 && self.pll_frac < 1e-4 {
            self.pll_active = false;
            self.pll_step = 1.0;
            self.pll_frac = 0.0;
            return;
        }
        let corr = (-self.drift_ema * PLL_KP).clamp(-PLL_MAX_CORRECTION, PLL_MAX_CORRECTION);
        self.pll_step = 1.0 + corr;
    }
}

fn sample_duration_u64(samples: u64) -> Duration {
    Duration::from_nanos((u128::from(samples) * 1_000_000_000 / u128::from(SAMPLE_RATE)) as u64)
}

#[cfg(test)]
fn sample_duration(samples: usize) -> Duration {
    sample_duration_u64(samples as u64)
}

fn sample_distance(later: Instant, earlier: Instant) -> usize {
    ((later.saturating_duration_since(earlier).as_nanos() * u128::from(SAMPLE_RATE) + 500_000_000)
        / 1_000_000_000) as usize
}

#[derive(Default)]
struct Resampler {
    rate: u32,
    /// Posición de la siguiente muestra de salida en unidades de 1/48 000 de muestra de entrada.
    next: i64,
    previous: [f32; CHANNELS],
}

impl Default for AudioInput {
    fn default() -> Self {
        Self {
            buf: Mutex::default(),
            resampler: Mutex::default(),
            resampled: AtomicBool::new(false),
            primed: AtomicBool::new(false),
            volume: AtomicU32::new(1.0f32.to_bits()),
            muted: AtomicBool::new(false),
            peak: [AtomicU32::new(0), AtomicU32::new(0)],
            last_push_ns: AtomicU64::new(0),
            fix_one_sided: false,
            voice_processing: AtomicBool::new(false),
            detect_clips: false,
            last_clip_ns: AtomicU64::new(0),
            clip_log: Mutex::new((0, 0)),
            pending_filters: Mutex::new(None),
            filter_telemetry: Arc::new(FilterTelemetryAtomics::default()),
            obs_mirror_name: parking_lot::RwLock::new(None),
        }
    }
}

#[inline(always)]
fn sanitize_stereo([l, r]: [f32; 2]) -> [f32; 2] {
    [if l.is_finite() { l } else { 0.0 }, if r.is_finite() { r } else { 0.0 }]
}

impl AudioInput {
    /// Entrada del micrófono (ver `OneSided`).
    pub fn microphone() -> Self {
        Self {
            fix_one_sided: true,
            detect_clips: true,
            obs_mirror_name: parking_lot::RwLock::new(Some("Mic".into())),
            ..Self::default()
        }
    }

    /// Asigna el nombre con el que esta entrada se refleja en `streamo-obs-host`.
    pub fn set_obs_mirror_name(&self, name: Option<String>) {
        *self.obs_mirror_name.write() = name;
    }

    /// Paso alto y compresor de voz (ver `voice`).
    pub fn set_voice_processing(&self, on: bool) {
        self.voice_processing.store(on, Ordering::Relaxed);
    }

    /// Reconstruye la cadena de filtros fuera del hilo de audio y la deja lista
    /// para intercambio inmediato sin bloqueo (`try_lock`) en el siguiente bloque.
    pub fn set_filters(&self, configs: &[crate::config::AudioFilterConfig]) {
        let rack = FilterRack::from_configs(configs, self.filter_telemetry.clone());
        *self.pending_filters.lock() = Some(rack);
    }

    /// Telemetría actual del rack de filtros (pico de salida + reducción de ganancia dB).
    pub fn filter_telemetry(&self) -> FilterTelemetry {
        self.filter_telemetry.snapshot()
    }

    /// Pico máximo reciente (sin consumirlo), usado como señal de sidechain.
    pub fn latest_peak(&self) -> f32 {
        load_f32(&self.peak[0]).max(load_f32(&self.peak[1]))
    }

    /// La señal llegó recortada del dispositivo hace poco: hay que bajar la
    /// ganancia de entrada (en el micro, la interfaz o Ajustes del Sistema).
    pub fn clipping(&self) -> bool {
        let last = self.last_clip_ns.load(Ordering::Relaxed);
        last != 0 && super::sys::now_ns().saturating_sub(last) < CLIP_HOLD_NS
    }

    fn report_clips(&self, clips: u32) {
        let now = super::sys::now_ns();
        self.last_clip_ns.store(now, Ordering::Relaxed);
        let mut log = self.clip_log.lock();
        log.1 = log.1.saturating_add(clips);
        if log.0 == 0 || now.saturating_sub(log.0) >= CLIP_LOG_INTERVAL_NS {
            log::warn!(
                "Micrófono: la señal llega saturada del dispositivo ({} recortes); baja la ganancia de entrada",
                log.1
            );
            *log = (now, 0);
        }
    }

    /// Antes del volumen: cuenta los recortes de la entrada y aplica la cadena
    /// de voz a las `n` muestras contiguas en `buf.scratch[..n]`.
    fn process_voice_scratch(&self, buf: &mut InputBuffer, n: usize) {
        let voice = self.voice_processing.load(Ordering::Relaxed);
        if voice != buf.voice_active {
            buf.voice.reset();
            buf.voice_active = voice;
        }
        if !voice && !self.detect_clips {
            return;
        }
        let InputBuffer { scratch, voice: chain, clips: detector, .. } = buf;
        let part = &mut scratch[..n];
        let mut clips = 0;
        if self.detect_clips {
            clips += detector.scan(part);
        }
        if voice {
            chain.process(part);
        }
        if clips > 0 {
            self.report_clips(clips);
        }
    }

    pub fn set_volume(&self, v: f32) {
        let v = if v.is_finite() { v.clamp(0.0, 2.0) } else { 1.0 };
        store_f32(&self.volume, v);
    }

    pub fn set_muted(&self, m: bool) {
        self.muted.store(m, Ordering::Relaxed);
    }

    /// Pico por canal (0..1+) desde la última lectura.
    pub fn take_peak(&self) -> (f32, f32) {
        (
            f32::from_bits(self.peak[0].swap(0, Ordering::Relaxed)),
            f32::from_bits(self.peak[1].swap(0, Ordering::Relaxed)),
        )
    }

    pub fn is_live(&self) -> bool {
        let last = self.last_push_ns.load(Ordering::Relaxed);
        last != 0 && super::sys::now_ns().saturating_sub(last) < 500_000_000
    }

    pub fn clear(&self) {
        self.resampled.store(false, Ordering::Relaxed);
        *self.resampler.lock() = Resampler::default();
        let mut buf = self.buf.lock();
        buf.samples.clear();
        buf.anchor = None;
        buf.streaming = false;
        buf.reset_pll();
        buf.fade_next = false;
        buf.one_sided = OneSided::default();
        buf.voice.reset();
        if let Some(rack) = buf.filters.as_mut() {
            rack.reset();
        }
        buf.clips.reset();
        self.primed.store(false, Ordering::Relaxed);
    }

    // Si se supera la latencia máxima, sólo se conserva la mitad más reciente.
    // Descarta antes de copiar para que ni un bloque grande haga crecer el anillo.
    fn append(&self, frames: usize, at: Option<Instant>, write: impl FnOnce(&mut VecDeque<[f32; CHANNELS]>, std::ops::Range<usize>)) {
        let mut buf = self.buf.lock();
        let mut first = 0;
        let mut fade_in = std::mem::take(&mut buf.fade_next);
        if let Some(at) = at {
            if let Some(end) = buf.end() {
                let gap = sample_distance(at, end);
                let overlap = sample_distance(end, at);
                if gap >= MAX_BUFFERED {
                    buf.samples.clear();
                    buf.anchor = Some((at, 0));
                    buf.streaming = false;
                    buf.reset_pll();
                    fade_in = true;
                } else if gap > JITTER_TOLERANCE {
                    fade_tail(&mut buf.samples);
                    let capacity = MAX_BUFFERED.saturating_sub(gap + frames);
                    let discard = buf.samples.len().saturating_sub(capacity);
                    buf.samples.drain(..discard);
                    buf.advance(discard);
                    buf.samples.extend(std::iter::repeat_n([0.; CHANNELS], gap));
                    buf.reset_pll();
                    fade_in = true;
                } else if overlap > JITTER_TOLERANCE {
                    first = overlap.min(frames);
                    if first > 0 {
                        fade_tail(&mut buf.samples);
                        buf.reset_pll();
                        fade_in = true;
                    }
                } else {
                    // Dentro de ±JITTER_TOLERANCE (80 ms): flujo continuo sin cortes ni ceros.
                    // La deriva sostenida del reloj se corrige suavemente en `mix_into_with_sidechain`
                    // mediante el PLL fraccional (±0,15 %), eliminando chasquidos/"puntos".
                    let err = if gap > 0 { gap as f64 } else { -(overlap as f64) };
                    buf.update_pll(err);
                }
            } else {
                buf.anchor = Some((at, 0));
                buf.streaming = false;
                buf.reset_pll();
            }
        }
        let buffered = buf.samples.len();
        let total = buffered + frames - first;
        if total > MAX_BUFFERED {
            let discard = total - MAX_BUFFERED / 2;
            buf.samples.drain(..discard.min(buffered));
            first += discard.saturating_sub(buffered);
            buf.advance(discard);
        }
        let added_at = buf.samples.len();
        buf.samples.reserve(frames - first + 1);
        write(&mut buf.samples, first..frames);
        // Un driver defectuoso o un archivo dañado nunca debe envenenar la mezcla,
        // los vúmetros ni el detector `OneSided` con NaN/Inf.
        for s in buf.samples.range_mut(added_at..) {
            *s = sanitize_stereo(*s);
        }
        if self.fix_one_sided {
            let buf = &mut *buf;
            buf.one_sided.process(&mut buf.samples, added_at);
        }
        if fade_in {
            if buf.samples.len() > added_at {
                fade_head(&mut buf.samples, added_at);
            } else {
                buf.fade_next = true;
            }
        }
        self.last_push_ns.store(super::sys::now_ns(), Ordering::Relaxed);
    }

    fn push_with(&self, frames: usize, at: Option<Instant>, sample: impl Fn(usize) -> [f32; 2]) {
        self.append(frames, at, |buf, range| buf.extend(range.map(sample)));
    }

    /// Respaldo para dispositivos que no entregan 48 kHz. Interpola los dos
    /// canales en la misma pasada directamente sobre el anillo.
    pub fn push_resampled(&self, frames: usize, rate: u32, at: Option<Instant>, sample: impl Fn(usize) -> [f32; 2]) {
        if frames == 0 || rate == 0 {
            return;
        }
        self.resampled.store(true, Ordering::Relaxed);
        let unit = i64::from(SAMPLE_RATE);
        let step = i64::from(rate);
        let mut state = self.resampler.lock();
        if state.rate != rate {
            *state = Resampler { rate, next: step - unit, previous: sanitize_stereo(sample(0)) };
        }
        let first = state.next;
        let end = (frames as i64 - 1) * unit;
        let count = if first <= end { (end - first) / step + 1 } else { 0 };
        let at = at.map(|at| {
            let offset = Duration::from_secs_f64(first.unsigned_abs() as f64 / (unit * step) as f64);
            if first < 0 { at.checked_sub(offset).unwrap_or(at) } else { at + offset }
        });
        self.push_with(count as usize, at, |i| {
            let pos = first + i as i64 * step;
            let idx = pos.div_euclid(unit);
            let frac = pos.rem_euclid(unit) as f32 / unit as f32;
            let a = if idx < 0 { state.previous } else { sanitize_stereo(sample(idx as usize)) };
            let b = sanitize_stereo(sample(((idx + 1) as usize).min(frames - 1)));
            [a[0] + (b[0] - a[0]) * frac, a[1] + (b[1] - a[1]) * frac]
        });
        state.next = first + count * step - frames as i64 * unit;
        state.previous = sanitize_stereo(sample(frames - 1));
    }

    fn reset_resampler_if_needed(&self) {
        if self.resampled.swap(false, Ordering::Relaxed) {
            *self.resampler.lock() = Resampler::default();
        }
    }

    /// Muestras intercaladas con `channels` canales.
    pub fn push_interleaved(&self, samples: &[f32], channels: usize, at: Option<Instant>) {
        self.reset_resampler_if_needed();
        match channels {
            0 => {}
            1 => self.push_with(samples.len(), at, |i| [samples[i]; 2]),
            2 => {
                let (stereo, _) = samples.as_chunks::<CHANNELS>();
                self.append(stereo.len(), at, |buf, range| buf.extend(&stereo[range]));
            }
            n => self.push_with(samples.len() / n, at, |i| [samples[i * n], samples[i * n + 1]]),
        }
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn push_planar(&self, left: &[f32], right: &[f32], at: Instant) {
        self.reset_resampler_if_needed();
        let frames = left.len().min(right.len());
        self.push_with(frames, Some(at), |i| [left[i], right[i]]);
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn push_i16_interleaved(&self, samples: &[i16], channels: usize, at: Option<Instant>) {
        self.reset_resampler_if_needed();
        let s = |v: i16| v as f32 / 32768.0;
        match channels {
            0 => {}
            1 => self.push_with(samples.len(), at, |i| [s(samples[i]); 2]),
            n => self.push_with(samples.len() / n, at, |i| [s(samples[i * n]), s(samples[i * n + 1])]),
        }
    }

    /// Suma un bloque al `mix`. Devuelve true si la entrada aportó muestras a la mezcla.
    #[cfg(test)]
    fn mix_into(&self, mix: &mut [f32], block_time: Instant) -> bool {
        self.mix_into_with_sidechain(mix, block_time, 0.0, 0.0)
    }

    fn mix_into_with_sidechain(&self, mix: &mut [f32], block_time: Instant, mic_peak: f32, system_peak: f32) -> bool {
        let (mix, remainder) = mix.as_chunks_mut::<CHANNELS>();
        debug_assert!(remainder.is_empty());
        let mut buf = self.buf.lock();
        if let Some(mut pending) = self.pending_filters.try_lock()
            && let Some(rack) = pending.take()
        {
            buf.filters = Some(rack);
        }
        let offset = if let Some(start) = buf.start() {
            if !buf.streaming {
                let late = sample_distance(block_time, start).min(buf.samples.len());
                if late > 0 {
                    buf.samples.drain(..late);
                    buf.advance(late);
                    if late > JITTER_TOLERANCE && !buf.samples.is_empty() {
                        fade_head(&mut buf.samples, 0);
                    }
                }
                let start = buf.start().unwrap();
                let offset = sample_distance(start, block_time).min(mix.len());
                if offset >= mix.len() || buf.samples.is_empty() {
                    return false;
                }
                buf.streaming = true;
                offset
            } else {
                let late = sample_distance(block_time, start);
                let early = sample_distance(start, block_time);
                if late > JITTER_TOLERANCE {
                    // Discontinuidad real (>80 ms): resync con fundido de entrada.
                    let drop_n = late.min(buf.samples.len());
                    buf.samples.drain(..drop_n);
                    buf.advance(drop_n);
                    buf.reset_pll();
                    if buf.samples.is_empty() {
                        buf.streaming = false;
                        return false;
                    }
                    fade_head(&mut buf.samples, 0);
                    0
                } else if early > JITTER_TOLERANCE {
                    buf.reset_pll();
                    if early >= mix.len() || buf.samples.is_empty() {
                        buf.streaming = false;
                        return false;
                    }
                    fade_head(&mut buf.samples, 0);
                    early
                } else {
                    // Dentro de ±80 ms: mezcla continua sin cortes ni huecos de ceros.
                    if buf.samples.is_empty() {
                        buf.streaming = false;
                        return false;
                    }
                    0
                }
            }
        } else {
            if !self.primed.load(Ordering::Relaxed) {
                if buf.samples.len() < PRIME_LEVEL {
                    return false;
                }
                self.primed.store(true, Ordering::Relaxed);
            }
            if buf.samples.len() < mix.len() {
                self.primed.store(false, Ordering::Relaxed);
                if buf.samples.is_empty() {
                    return false;
                }
            }
            0
        };

        let mix = &mut mix[offset..];
        let out_cap = mix.len();
        if buf.scratch.len() < out_cap {
            buf.scratch.resize(out_cap, [0.0; CHANNELS]);
        }

        let n = if !buf.pll_active && buf.pll_frac == 0.0 {
            let n = out_cap.min(buf.samples.len());
            if n == 0 {
                return false;
            }
            {
                let InputBuffer { samples, scratch, .. } = &mut *buf;
                let (front, back) = samples.as_slices();
                let in_front = n.min(front.len());
                scratch[..in_front].copy_from_slice(&front[..in_front]);
                if n > in_front {
                    scratch[in_front..n].copy_from_slice(&back[..n - in_front]);
                }
            }
            buf.samples.drain(..n);
            buf.advance(n);
            n
        } else {
            let step = buf.pll_step;
            let mut pos = buf.pll_frac;
            let avail = buf.samples.len();
            let mut n = 0usize;
            {
                let InputBuffer { samples, scratch, .. } = &mut *buf;
                while n < out_cap {
                    let idx = pos.floor() as usize;
                    if idx >= avail {
                        break;
                    }
                    let frac = (pos - idx as f64) as f32;
                    let a = samples[idx];
                    let b = if idx + 1 < avail { samples[idx + 1] } else { a };
                    scratch[n] = [a[0] + (b[0] - a[0]) * frac, a[1] + (b[1] - a[1]) * frac];
                    pos += step;
                    n += 1;
                }
            }
            if n == 0 {
                return false;
            }
            let consumed = (pos.floor() as usize).min(avail);
            buf.samples.drain(..consumed);
            buf.pll_frac = (pos - consumed as f64).clamp(0.0, 0.999_999);
            buf.advance(n);
            n
        };

        if buf.samples.is_empty() && n < out_cap {
            buf.streaming = false;
        }

        let gain = if self.muted.load(Ordering::Relaxed) { 0.0 } else { load_f32(&self.volume) };
        if gain == 0.0 {
            if super::obs_plugin::is_audio_mirror_active()
                && buf.obs_silent_streak < OBS_SILENT_TAIL_BLOCKS
                && let Some(guard) = self.obs_mirror_name.try_read()
                && let Some(mirror_name) = guard.as_deref()
            {
                buf.obs_silent_streak = buf.obs_silent_streak.saturating_add(1);
                buf.scratch[..n].fill([0.0, 0.0]);
                super::obs_plugin::mirror_audio_block(mirror_name, &buf.scratch[..n]);
            }
            return false;
        }
        self.process_voice_scratch(&mut buf, n);
        {
            let InputBuffer { scratch, filters, .. } = &mut *buf;
            if let Some(rack) = filters.as_mut()
                && !rack.is_empty()
            {
                rack.process(&mut scratch[..n], mic_peak, system_peak);
            }
        }
        let mut peak = [0f32; 2];
        for (out, sample) in mix[..n].iter_mut().zip(&mut buf.scratch[..n]) {
            for ch in 0..CHANNELS {
                let v = sample[ch] * gain;
                sample[ch] = v;
                out[ch] += v;
                peak[ch] = peak[ch].max(v.abs());
            }
        }
        if super::obs_plugin::is_audio_mirror_active() {
            let is_silent = peak[0] < 1e-6 && peak[1] < 1e-6;
            if !is_silent {
                buf.obs_silent_streak = 0;
            }
            if (!is_silent || buf.obs_silent_streak < OBS_SILENT_TAIL_BLOCKS)
                && let Some(guard) = self.obs_mirror_name.try_read()
                && let Some(mirror_name) = guard.as_deref()
            {
                if is_silent {
                    buf.obs_silent_streak = buf.obs_silent_streak.saturating_add(1);
                }
                super::obs_plugin::mirror_audio_block(mirror_name, &buf.scratch[..n]);
            }
        }
        for (ch, &p) in peak.iter().enumerate() {
            let prev = load_f32(&self.peak[ch]);
            if p > prev {
                store_f32(&self.peak[ch], p);
            }
        }
        true
    }
}

/// Rampa corta (≈0,67 ms a 48 kHz) para evitar chasquidos ante cortes reales o
/// correcciones de deriva en emisiones largas.
const FADE_SAMPLES: usize = 32;

fn fade_tail(samples: &mut VecDeque<[f32; CHANNELS]>) {
    let n = samples.len().min(FADE_SAMPLES);
    if n < 2 {
        return;
    }
    let start = samples.len() - n;
    for i in 0..n {
        let gain = (n - 1 - i) as f32 / (n - 1) as f32;
        for s in &mut samples[start + i] {
            *s *= gain;
        }
    }
}

fn fade_head(samples: &mut VecDeque<[f32; CHANNELS]>, from: usize) {
    let added = samples.len().saturating_sub(from);
    let n = added.min(FADE_SAMPLES);
    if n < 2 {
        return;
    }
    for i in 0..n {
        let gain = i as f32 / (n - 1) as f32;
        for s in &mut samples[from + i] {
            *s *= gain;
        }
    }
}

/// Limitador suave: deja pasar hasta 0,9 y comprime por encima, sin llegar
/// nunca a 1. Sin ramas, para que el bucle de la mezcla se vectorice.
#[inline(always)]
fn soft_clip(s: f32) -> f32 {
    // Un driver o dispositivo virtual defectuoso puede entregar NaN o infinitos:
    // nunca deben llegar al codificador AAC (también sin ramas).
    let s = if s.is_finite() { s } else { 0.0 };
    let a = s.abs();
    let over = (a - 0.9).max(0.0);
    let clipped = (0.9 + 0.1 * (over / (over + 0.1))).copysign(s);
    if a > 0.9 { clipped } else { s }
}

// ---------- AAC ----------

pub use platform::aac::AacEncoder;

/// Codificador AAC-LC a `rate` Hz para bloques de `BLOCK_FRAMES` frames estéreo a 48 kHz.
fn aac_encoder(rate: u32, bitrate_kbps: u32) -> Result<AacEncoder> {
    let bitrate = bitrate_kbps.clamp(64, 320) * 1000;
    match AacEncoder::new(SAMPLE_RATE, rate, CHANNELS as u32, BLOCK_FRAMES as u32, bitrate) {
        Ok(encoder) => Ok(encoder),
        Err(status) => bail!(
            "{}",
            trf!(
                "No se pudo crear el codificador AAC (código {status})",
                "Could not create the AAC encoder (code {status})"
            )
        ),
    }
}

// ---------- Mezclador ----------

pub type AudioSinkFn = Box<dyn Fn(MediaPacket) + Send + Sync>;

struct Encoding {
    encoder: AacEncoder,
    sink: AudioSinkFn,
    started: Instant,
    /// Frecuencia del AAC. Las posiciones de abajo van en muestras a esta frecuencia.
    rate: u32,
    next_sample: Option<i64>,
    resync_at: Option<Instant>,
    /// Bloques PCM entregados y paquetes AAC recibidos desde que el codificador
    /// empezó de cero: lo que falta por salir.
    blocks: u64,
    packets: u64,
    sent_header: bool,
    bitrate_kbps: u32,
    /// Errores seguidos del codificador.
    failures: u32,
}

impl Encoding {
    fn new(rate: u32, bitrate_kbps: u32, started: Instant, sink: AudioSinkFn) -> Result<Self> {
        Ok(Self {
            encoder: aac_encoder(rate, bitrate_kbps)?,
            sink, started, rate, next_sample: None, resync_at: None, blocks: 0, packets: 0,
            // Sólo se emite la cabecera de 48 kHz; cada destino la adapta (`flv::header_at_rate`).
            sent_header: flv::audio_track(rate) != 0,
            bitrate_kbps, failures: 0,
        })
    }

    /// El codificador empieza de cero (lo que retenía se pierde).
    fn restart(&mut self) {
        self.encoder.reset();
        self.next_sample = None;
        (self.blocks, self.packets) = (0, 0);
    }

    /// Muestras que separan el siguiente bloque PCM del siguiente paquete AAC:
    /// las que retiene AudioToolbox y la anticipación del limitador. El PTS se
    /// adelanta en esa cantidad para que el audio siga en sincronía con el vídeo.
    fn pending_samples(&self) -> i64 {
        let at_rate = |samples: u64| (samples * u64::from(self.rate) / u64::from(SAMPLE_RATE)) as i64;
        i64::from(self.encoder.leading_frames())
            + at_rate(LIMITER_LOOKAHEAD as u64 + self.blocks * BLOCK_FRAMES as u64)
            - (self.packets * BLOCK_FRAMES as u64) as i64
    }

    fn encode(&mut self, mix: &[f32], block_time: Instant, discontinuity: bool) {
        if block_time < self.started {
            return;
        }
        if discontinuity {
            // El PCM retenido por AAC pertenece al tramo anterior a la pausa.
            self.restart();
        }
        if self.resync_at.is_some_and(|at| block_time >= at) {
            // Reancla el reloj manteniendo el retardo del codificador. La grabación
            // comparte estos paquetes AAC y necesita que sigan siendo contiguos.
            self.resync_at = None;
            self.next_sample = None;
        }
        if !self.sent_header {
            (self.sink)(flv::audio_sequence_header());
            self.sent_header = true;
        }
        let next = match self.next_sample {
            Some(next) => next,
            None => {
                let elapsed = block_time.saturating_duration_since(self.started);
                let sample = (elapsed.as_nanos() * u128::from(self.rate) / 1_000_000_000) as i64;
                sample - self.pending_samples()
            }
        };
        self.next_sample = Some(next);
        self.blocks += 1;
        // AudioToolbox puede consumir varios bloques antes de devolver el primero.
        // El PTS sigue a la primera muestra del paquete, no a la llamada al codificador.
        match self.encoder.encode(mix) {
            Ok(Some(aac)) => {
                self.failures = 0;
                if next >= 0 {
                    let ts_ms = next as u64 * 1000 / u64::from(self.rate);
                    (self.sink)(flv::audio_frame_track(aac, ts_ms as u32, flv::audio_track(self.rate)));
                }
                self.packets += 1;
                self.next_sample = Some(next + BLOCK_FRAMES as i64);
            }
            Ok(None) => {}
            Err(e) => {
                self.failures += 1;
                if self.failures.is_power_of_two() {
                    log::warn!("Error del codificador AAC ({} seguidos): {e:#}", self.failures);
                }
                // Si reiniciarlo no basta, uno nuevo (si no, el directo sigue sin audio).
                if self.failures.is_multiple_of(8) {
                    match aac_encoder(self.rate, self.bitrate_kbps) {
                        Ok(fresh) => {
                            self.encoder = fresh;
                            log::info!("Codificador AAC recreado");
                        }
                        Err(e) => log::error!("No se pudo recrear el codificador AAC: {e:#}"),
                    }
                }
                self.restart();
            }
        }
    }
}

pub struct Mixer {
    pub mic: Arc<AudioInput>,
    pub system: Arc<AudioInput>,
    /// Entradas que van y vienen (audio de las fuentes de vídeo). Se sueltan
    /// solas cuando su dueño desaparece.
    media: Mutex<Vec<Weak<AudioInput>>>,
    /// A 48 kHz (la primera) y, si algún destino lo pide, a otra frecuencia.
    encodings: Mutex<Vec<Encoding>>,
    /// Limitador del máster (ver `voice::Limiter`); sólo lo usa el hilo de audio.
    limiter: Mutex<Limiter>,
    master_volume: AtomicU32,
    master_muted: AtomicBool,
    master_peak: [AtomicU32; 2],
    running: AtomicBool,
}

impl Mixer {
    pub fn start() -> Arc<Self> {
        let system = Arc::new(AudioInput::default());
        system.set_obs_mirror_name(Some("System Audio".into()));
        let mixer = Arc::new(Self {
            mic: Arc::new(AudioInput::microphone()),
            system,
            media: Mutex::new(Vec::new()),
            encodings: Mutex::default(),
            limiter: Mutex::default(),
            master_volume: AtomicU32::new(1.0f32.to_bits()),
            master_muted: AtomicBool::new(false),
            master_peak: [AtomicU32::new(0), AtomicU32::new(0)],
            running: AtomicBool::new(true),
        });
        let weak = Arc::downgrade(&mixer);
        std::thread::Builder::new()
            .name("streamo-audio".into())
            .spawn(move || {
                // Un bloque cada 21 ms: QoS interactiva para despertar a tiempo.
                platform::process::set_thread_qos(platform::process::ThreadQos::UserInteractive);
                let origin = Instant::now();
                let block_ns = BLOCK_FRAMES as u128 * 1_000_000_000;
                let boundary = |i: u64| {
                    origin + Duration::from_nanos((u128::from(i) * block_ns / u128::from(SAMPLE_RATE)) as u64)
                };
                let mut index = 0;
                let mut mix = vec![0f32; BLOCK_FRAMES * CHANNELS];
                loop {
                    let deadline = boundary(index + 1);
                    let now = Instant::now();
                    if deadline > now {
                        std::thread::sleep(deadline - now);
                    }
                    let Some(mixer) = weak.upgrade() else { break };
                    if !mixer.running.load(Ordering::Relaxed) {
                        break;
                    }
                    let now = Instant::now();
                    let discontinuity = now.saturating_duration_since(deadline) > Duration::from_millis(250);
                    if discontinuity {
                        // Se retoma el último bloque completo, incluso tras la suspensión del Mac.
                        let elapsed = now.saturating_duration_since(origin).as_nanos();
                        index = ((elapsed * u128::from(SAMPLE_RATE) / block_ns) as u64).saturating_sub(1);
                    }
                    mixer.process(&mut mix, boundary(index), discontinuity);
                    index += 1;
                }
            })
            .expect("spawn audio thread");
        mixer
    }

    fn process(&self, mix: &mut [f32], block_time: Instant, discontinuity: bool) {
        mix.fill(0.0);
        let prev_mic = self.mic.latest_peak();
        let prev_sys = self.system.latest_peak();
        let mut any_input = self.mic.mix_into_with_sidechain(mix, block_time, prev_mic, prev_sys);
        let cur_mic = self.mic.latest_peak();
        any_input |= self.system.mix_into_with_sidechain(mix, block_time, cur_mic, prev_sys);
        self.media.lock().retain(|input| {
            let Some(input) = input.upgrade() else { return false };
            any_input |= input.mix_into_with_sidechain(mix, block_time, cur_mic, prev_sys);
            true
        });
        // Camino rápido para bloques mudos: si ninguna entrada aportó señal (o sólo entregó
        // ceros exactos; `s != 0.0` devuelve true para NaN/Inf) y el limitador ya drenó su
        // cola (`LIMITER_LOOKAHEAD` + release), omitimos limitador y bucle `soft_clip`.
        let input_silent = !any_input || !mix.iter().any(|&s| s != 0.0);
        let (frames, _) = mix.as_chunks_mut::<CHANNELS>();
        let active = {
            let mut limiter = self.limiter.lock();
            if discontinuity {
                limiter.reset();
            }
            limiter.process_with_hint(frames, input_silent)
        };
        if active {
            // Tras el limitador no debería actuar nunca; queda como red (y filtra NaN).
            let master_gain = if self.master_muted.load(Ordering::Relaxed) {
                0.0
            } else {
                load_f32(&self.master_volume).clamp(0.0, 2.0)
            };
            let mut peak = [0f32; 2];
            for frame in frames {
                for ch in 0..CHANNELS {
                    let s = soft_clip(frame[ch] * master_gain);
                    frame[ch] = s;
                    peak[ch] = peak[ch].max(s.abs());
                }
            }
            for (ch, &p) in peak.iter().enumerate() {
                if p > load_f32(&self.master_peak[ch]) {
                    store_f32(&self.master_peak[ch], p);
                }
            }
        }
        for encoding in self.encodings.lock().iter_mut() {
            encoding.encode(mix, block_time, discontinuity);
        }
    }

    /// Añade una entrada a la mezcla mientras siga viva.
    pub fn add_input(&self, input: &Arc<AudioInput>) {
        self.media.lock().push(Arc::downgrade(input));
    }

    pub fn set_master_volume(&self, volume: f32) {
        store_f32(&self.master_volume, volume.clamp(0.0, 2.0));
    }

    pub fn set_master_muted(&self, muted: bool) {
        self.master_muted.store(muted, Ordering::Relaxed);
    }

    pub fn take_master_peak(&self) -> (f32, f32) {
        (
            f32::from_bits(self.master_peak[0].swap(0, Ordering::Relaxed)),
            f32::from_bits(self.master_peak[1].swap(0, Ordering::Relaxed)),
        )
    }

    pub fn start_encoding(&self, bitrate_kbps: u32, sink: AudioSinkFn) -> Result<Instant> {
        let mut encoding = Encoding::new(SAMPLE_RATE, bitrate_kbps, Instant::now(), sink)?;
        // Crear el codificador lleva unos ms: el reloj empieza después.
        let started = Instant::now();
        encoding.started = started;
        *self.encodings.lock() = vec![encoding];
        Ok(started)
    }

    /// Codifica el mismo audio también a `rate` Hz, con el mismo reloj, hasta
    /// `stop_encoding`. No hace nada si ya se codifica a esa frecuencia.
    pub fn add_rate(&self, rate: u32, bitrate_kbps: u32, sink: AudioSinkFn) -> Result<()> {
        let started = {
            let encodings = self.encodings.lock();
            match encodings.first() {
                Some(first) if encodings.iter().all(|e| e.rate != rate) => first.started,
                _ => return Ok(()),
            }
        };
        let encoding = Encoding::new(rate, bitrate_kbps, started, sink)?;
        let mut encodings = self.encodings.lock();
        // Puede haber cambiado mientras se creaba el codificador.
        if encodings.first().is_some_and(|e| e.started == started) && encodings.iter().all(|e| e.rate != rate) {
            encodings.push(encoding);
        }
        Ok(())
    }

    pub(super) fn resync(&self, at: Instant) {
        for enc in self.encodings.lock().iter_mut() {
            // mix_into descarta las muestras vencidas por su PTS. Las futuras
            // ya están alineadas y pueden cruzar la resincronización sin un corte.
            enc.resync_at = Some(at);
        }
    }

    pub fn stop_encoding(&self) {
        self.encodings.lock().clear();
    }

    pub fn shutdown(&self) {
        self.running.store(false, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_noise(bitrate_kbps: u32) -> (usize, usize) {
        let mut enc = aac_encoder(SAMPLE_RATE, bitrate_kbps).expect("encoder");
        let (mut produced, mut bytes) = (0, 0);
        let mut seed = 0x2545_F491u32;
        for _ in 0..60 {
            let pcm: Vec<f32> = (0..BLOCK_FRAMES * CHANNELS)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    (seed as f32 / u32::MAX as f32 - 0.5) * 0.8
                })
                .collect();
            if let Some(aac) = enc.encode(&pcm).unwrap() {
                produced += 1;
                bytes += aac.len();
            }
        }
        (produced, bytes / produced.max(1))
    }

    #[test]
    fn aac_encodes_blocks_at_requested_bitrate() {
        let (produced, avg_low) = encode_noise(96);
        assert!(produced >= 58, "sólo {produced} paquetes AAC");
        let (_, avg_high) = encode_noise(256);
        // 96 kbps ≈ 256 bytes/paquete; 256 kbps ≈ 683 bytes/paquete.
        assert!((180..330).contains(&avg_low), "96 kbps → {avg_low} bytes");
        assert!((520..800).contains(&avg_high), "256 kbps → {avg_high} bytes");
    }

    #[test]
    fn master_mute_and_volume_control_output() {
        let mixer = Mixer {
            mic: Arc::default(),
            system: Arc::default(),
            media: Mutex::default(),
            encodings: Mutex::default(),
            limiter: Mutex::default(),
            master_volume: AtomicU32::new(1.0f32.to_bits()),
            master_muted: AtomicBool::new(false),
            master_peak: Default::default(),
            running: AtomicBool::new(false),
        };
        let t0 = Instant::now();
        let mut mix = vec![0.0f32; BLOCK_FRAMES * CHANNELS];
        for i in 0..4 {
            mixer.mic.push_interleaved(&[0.4; BLOCK_FRAMES], 1, None);
            mixer.process(&mut mix, t0 + sample_duration(i * BLOCK_FRAMES), false);
        }
        let full_peak = mixer.take_master_peak().0;
        assert!(full_peak > 0.2, "expected non-zero unmuted peak, got {full_peak}");

        // Half master volume -> peak drops ~50%
        mixer.set_master_volume(0.5);
        mixer.mic.push_interleaved(&[0.4; BLOCK_FRAMES], 1, None);
        mixer.process(&mut mix, t0 + sample_duration(4 * BLOCK_FRAMES), false);
        let half_peak = mixer.take_master_peak().0;
        assert!(half_peak < full_peak * 0.65 && half_peak > full_peak * 0.35, "half={half_peak} full={full_peak}");

        // Muted master -> complete silence
        mixer.set_master_muted(true);
        mixer.mic.push_interleaved(&[0.4; BLOCK_FRAMES], 1, None);
        mixer.process(&mut mix, t0 + sample_duration(5 * BLOCK_FRAMES), false);
        assert_eq!(mixer.take_master_peak(), (0.0, 0.0));
        assert!(mix.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn aac_reanchors_to_session_time_after_repeated_mixer_stalls() {
        let mixer = Mixer {
            mic: Arc::default(), system: Arc::default(), media: Mutex::default(),
            encodings: Mutex::default(), limiter: Mutex::default(), master_volume: AtomicU32::new(1.0f32.to_bits()), master_muted: AtomicBool::new(false), master_peak: Default::default(), running: AtomicBool::new(false),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let epoch = mixer.start_encoding(160, Box::new(move |pkt| {
            if !pkt.header { tx.send(pkt.ts_ms).unwrap(); }
        })).unwrap();
        let mut mix = vec![0.; BLOCK_FRAMES * CHANNELS];
        let mut reference = None;
        for (i, start_ms) in [500u32, 8500, 60000].into_iter().enumerate() {
            for block in 0..16 {
                let time = epoch + Duration::from_millis(u64::from(start_ms))
                    + Duration::from_nanos(block * BLOCK_FRAMES as u64 * 1_000_000_000 / u64::from(SAMPLE_RATE));
                mixer.process(&mut mix, time, i != 0 && block == 0);
            }
            let pts: Vec<_> = rx.try_iter().map(|ts| i64::from(ts) - i64::from(start_ms)).collect();
            assert!(pts.len() >= 13);
            assert!(pts.windows(2).all(|w| matches!(w[1] - w[0], 21 | 22)));
            if let Some(reference) = &reference {
                assert_eq!(&pts, reference, "cada recuperación conserva el mismo desfase con el vídeo");
            } else {
                reference = Some(pts);
            }
        }
    }

    /// Instagram recibe el audio a 44,1 kHz: el mismo, con el mismo reloj.
    #[test]
    fn a_second_rate_keeps_the_clock_of_the_first() {
        let mixer = Mixer {
            mic: Arc::default(), system: Arc::default(), media: Mutex::default(),
            encodings: Mutex::default(), limiter: Mutex::default(), master_volume: AtomicU32::new(1.0f32.to_bits()), master_muted: AtomicBool::new(false), master_peak: Default::default(), running: AtomicBool::new(false),
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let tx2 = tx.clone();
        let epoch = mixer.start_encoding(160, Box::new(move |pkt| tx.send(pkt).unwrap())).unwrap();
        for _ in 0..2 {
            let tx = tx2.clone();
            mixer.add_rate(44_100, 160, Box::new(move |pkt| tx.send(pkt).unwrap())).unwrap();
        }
        assert_eq!(mixer.encodings.lock().len(), 2, "una sola vez por frecuencia");
        let mut mix = vec![0.; BLOCK_FRAMES * CHANNELS];
        for i in 0..60 * u64::from(SAMPLE_RATE) / BLOCK_FRAMES as u64 {
            mixer.process(&mut mix, epoch + sample_duration_u64(i * BLOCK_FRAMES as u64), false);
        }
        let packets: Vec<_> = rx.try_iter().collect();
        assert_eq!(packets.iter().filter(|p| p.header).count(), 1, "la cabecera es la de 48 kHz");
        let last = [0, 1].map(|track| {
            let pts: Vec<_> = packets.iter().filter(|p| !p.header && p.track == track).map(|p| p.ts_ms).collect();
            let steps = if track == 0 { [21, 22] } else { [23, 24] };
            assert!(pts.windows(2).all(|w| steps.contains(&(w[1] - w[0]))), "sin huecos ni solapes");
            *pts.last().unwrap()
        });
        assert!(last[0].abs_diff(last[1]) < 60, "{last:?}");
    }

    #[test]
    fn manual_resync_keeps_shared_aac_continuous_for_recording() {
        let encode = |resync: bool| {
            let mixer = Mixer {
                mic: Arc::default(), system: Arc::default(), media: Mutex::default(),
                encodings: Mutex::default(), limiter: Mutex::default(), master_volume: AtomicU32::new(1.0f32.to_bits()), master_muted: AtomicBool::new(false), master_peak: Default::default(), running: AtomicBool::new(false),
            };
            let (tx, rx) = std::sync::mpsc::channel();
            let epoch = mixer.start_encoding(160, Box::new(move |pkt| {
                if !pkt.header { tx.send(pkt.ts_ms).unwrap(); }
            })).unwrap();
            let mut mix = vec![0.; BLOCK_FRAMES * CHANNELS];
            for i in 0..60 {
                let at = epoch + Duration::from_nanos(i * BLOCK_FRAMES as u64 * 1_000_000_000 / u64::from(SAMPLE_RATE));
                mixer.mic.push_interleaved(&[0.25; BLOCK_FRAMES], 1, Some(at));
                if resync && matches!(i, 15 | 30 | 31) {
                    mixer.resync(at + Duration::from_millis(1));
                }
                mixer.process(&mut mix, at, false);
                // El primer bloque empieza con la anticipación del limitador en silencio.
                let skip = if i == 0 { LIMITER_LOOKAHEAD * CHANNELS } else { 0 };
                assert!(mix[skip..].iter().all(|s| *s == 0.25));
            }
            rx.try_iter().collect::<Vec<_>>()
        };
        let reference = encode(false);
        let resynced = encode(true);
        assert!(reference.len() >= 55);
        assert_eq!(resynced.len(), reference.len());
        assert!(resynced.iter().zip(reference).all(|(ts, expected)| ts.abs_diff(expected) <= 1));
    }

    #[test]
    fn timed_samples_absorb_callback_jitter_without_clicks_and_keep_real_gaps() {
        let block = Instant::now();
        // Simula paquetes de 512 muestras con jitter típico de ScreenCaptureKit/CoreMedia (±3 muestras):
        // la señal debe salir exactamente continua, sin ceros insertados ni muestras recortadas.
        let input = AudioInput::default();
        let total = BLOCK_FRAMES * 4;
        let signal: Vec<f32> = (0..total).map(|i| ((i as f32) * 0.05).sin() * 0.5).collect();
        let jitters: [i64; 8] = [0, 2, -1, 3, -2, 1, -3, 2];
        for (idx, chunk) in signal.as_chunks::<512>().0.iter().enumerate() {
            let nominal = idx as i64 * 512 + jitters[idx % jitters.len()];
            let at = if nominal >= 0 {
                block + sample_duration(nominal as usize)
            } else {
                block - sample_duration((-nominal) as usize)
            };
            input.push_interleaved(chunk, 1, Some(at));
        }
        let mut mix = vec![0.; total * CHANNELS];
        for (i, part) in mix.as_chunks_mut::<{ BLOCK_FRAMES * CHANNELS }>().0.iter_mut().enumerate() {
            assert!(input.mix_into(part, block + sample_duration(i * BLOCK_FRAMES)));
        }
        let expected: Vec<f32> = signal.iter().flat_map(|&v| [v, v]).collect();
        assert_eq!(mix, expected, "el jitter de captura no debe insertar ceros ni recortar muestras");

        // Desfase inicial de fase, hueco real (> JITTER_TOLERANCE) con rampa suave y pausa larga.
        for shift in [0, 1, 317, 1023] {
            let input = AudioInput::default();
            let at = |sample| Some(block + sample_duration(sample));
            let real_gap = JITTER_TOLERANCE + 40;
            input.push_interleaved(&[0.5; 40], 1, at(shift));
            input.push_interleaved(&[0.4; 40], 1, at(shift + 40 + real_gap));
            let blocks = (shift + 80 + real_gap).div_ceil(BLOCK_FRAMES);
            let mut mix = vec![0.; blocks * BLOCK_FRAMES * CHANNELS];
            for (i, part) in mix.as_chunks_mut::<{ BLOCK_FRAMES * CHANNELS }>().0.iter_mut().enumerate() {
                input.mix_into(part, block + sample_duration(i * BLOCK_FRAMES));
            }
            let frame = |idx: usize| mix[idx * 2];
            assert!((frame(shift) - 0.5).abs() < 1e-6);
            // Antes del hueco real hace fade-out a 0 y al volver hace fade-in hasta 0.4.
            assert!(frame(shift + 39).abs() < 1e-6, "rampa de salida antes del hueco");
            assert!(frame(shift + 40 + real_gap).abs() < 1e-6, "rampa de entrada tras el hueco");
            assert!((frame(shift + 40 + real_gap + 39) - 0.4).abs() < 1e-6);
            input.push_interleaved(&[0.8; 128], 1, at(blocks * BLOCK_FRAMES));
            let resume = block + Duration::from_secs(4);
            input.push_interleaved(&[0.9; 64], 1, Some(resume));
            let mut resumed = [0.; 128];
            input.mix_into(&mut resumed, resume);
            assert!(resumed[0].abs() < 1e-6 && (resumed[126] - 0.9).abs() < 1e-6);
        }
    }

    #[test]
    fn clock_drift_is_absorbed_one_sample_at_a_time_without_dips() {
        // Un dispositivo que entrega muestras un 0,1 % más rápido (y otro más
        // lento) que el reloj del sistema durante 40 s: sin corrección acumularía
        // 40 ms y se cortaría con fundido; corregido, una señal continua sale intacta.
        for drift in [1.001f64, 0.999] {
            let input = AudioInput::default();
            let origin = Instant::now();
            let packet = 480usize;
            let lead = Duration::from_millis(50);
            let mut sent = 0usize;
            let mut produced = 0usize;
            let mut out = Vec::new();
            for block in 0..(40 * SAMPLE_RATE as usize / BLOCK_FRAMES) {
                let block_time = origin + sample_duration(block * BLOCK_FRAMES);
                loop {
                    // Hora del sistema del paquete `sent`: su primera muestra según el reloj del dispositivo.
                    let at = origin + Duration::from_secs_f64(produced as f64 / (SAMPLE_RATE as f64 * drift));
                    if at > block_time + lead {
                        break;
                    }
                    input.push_interleaved(&[0.5; 480], 1, Some(at));
                    sent += 1;
                    produced += packet;
                }
                let mut mix = vec![0.; BLOCK_FRAMES * CHANNELS];
                input.mix_into(&mut mix, block_time);
                out.push(mix);
            }
            assert!(sent > 3900);
            for (i, mix) in out.iter().enumerate().skip(1) {
                assert!(mix.iter().all(|&v| (v - 0.5).abs() < 1e-6), "deriva {drift}: hueco en el bloque {i}");
            }
            let buffered = input.buf.lock().samples.len();
            assert!(buffered < JITTER_TOLERANCE * 3, "deriva {drift}: {buffered} muestras en cola");
        }
    }

    #[test]
    fn a_mic_on_one_channel_is_heard_on_both() {
        let input = AudioInput::microphone();
        let voice = |i: usize| ((i as f32) * 0.07).sin() * 0.3;
        let origin = Instant::now();
        let at = |packet: usize| origin + sample_duration(packet * 480);
        // Un segundo y medio de voz sólo por la izquierda (la derecha, mudo).
        for packet in 0..150 {
            let left: Vec<f32> = (0..480).map(|i| voice(packet * 480 + i)).collect();
            input.push_planar(&left, &[0.0; 480], at(packet));
        }
        let buf = input.buf.lock();
        let last = buf.samples.back().unwrap();
        assert_eq!(last[0], last[1], "tras 1 s se oye por los dos canales");
        assert!(buf.samples.iter().rev().take(100).any(|s| s[1].abs() > 0.1), "la derecha lleva la voz");
        drop(buf);
        // Un micro estéreo de verdad no se toca.
        let stereo = AudioInput::microphone();
        for packet in 0..150 {
            let l: Vec<f32> = (0..480).map(|i| voice(packet * 480 + i)).collect();
            let r: Vec<f32> = l.iter().map(|v| v * 0.5).collect();
            stereo.push_planar(&l, &r, at(packet));
        }
        let buf = stereo.buf.lock();
        let last = buf.samples.back().unwrap();
        assert!((last[1] - last[0] * 0.5).abs() < 1e-6);
        // Otras entradas (audio del sistema) nunca se tocan.
        let system = AudioInput::default();
        for packet in 0..150 {
            let left: Vec<f32> = (0..480).map(|i| voice(packet * 480 + i)).collect();
            system.push_planar(&left, &[0.0; 480], at(packet));
        }
        assert!(system.buf.lock().samples.iter().all(|s| s[1] == 0.0));
    }

    #[test]
    fn soft_clip_matches_the_reference_curve() {
        let reference = |s: f32| {
            let a = s.abs();
            if a > 0.9 { s.signum() * (0.9 + 0.1 * ((a - 0.9) / (a - 0.9 + 0.1))) } else { s }
        };
        for i in -40_000..=40_000 {
            let s = i as f32 / 10_000.0;
            assert_eq!(soft_clip(s).to_bits(), reference(s).to_bits(), "{s}");
        }
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(soft_clip(bad), 0.0, "{bad} no llega al codificador");
        }
        for s in [1e3, 1e9, f32::MAX] {
            assert_eq!(soft_clip(s).to_bits(), reference(s).to_bits());
            assert!(soft_clip(s) <= 1.0 && soft_clip(-s) >= -1.0);
        }
    }

    #[test]
    fn input_mixes_and_reports_peaks() {
        let input = AudioInput::default();
        let mut mix = vec![0f32; BLOCK_FRAMES * CHANNELS];
        assert!(!input.mix_into(&mut mix, Instant::now()), "sin datos no debe mezclar");
        input.push_interleaved(&vec![0.5f32; BLOCK_FRAMES * 3], 1, None);
        input.set_volume(0.5);
        assert!(input.mix_into(&mut mix, Instant::now()));
        assert!((mix[0] - 0.25).abs() < 1e-6 && (mix[1] - 0.25).abs() < 1e-6);
        let (l, r) = input.take_peak();
        assert!((l - 0.25).abs() < 1e-6 && (r - 0.25).abs() < 1e-6);
        input.set_muted(true);
        mix.fill(0.0);
        input.mix_into(&mut mix, Instant::now());
        assert_eq!(mix[0], 0.0);
    }

    #[test]
    fn media_inputs_mix_until_dropped() {
        let mixer = Mixer {
            mic: Arc::new(AudioInput::default()),
            system: Arc::new(AudioInput::default()),
            media: Mutex::new(Vec::new()),
            encodings: Mutex::default(),
            limiter: Mutex::default(),
            master_volume: AtomicU32::new(1.0f32.to_bits()),
            master_muted: AtomicBool::new(false),
            master_peak: [AtomicU32::new(0), AtomicU32::new(0)],
            running: AtomicBool::new(false),
        };
        let input = Arc::new(AudioInput::default());
        mixer.add_input(&input);
        input.push_interleaved(&vec![0.25f32; BLOCK_FRAMES * 6], 2, None);
        let mut mix = vec![0f32; BLOCK_FRAMES * CHANNELS];
        mixer.process(&mut mix, Instant::now(), false);
        // Sale con la anticipación del limitador.
        assert!((mix[LIMITER_LOOKAHEAD * CHANNELS] - 0.25).abs() < 1e-6, "el audio del vídeo debe sonar");
        drop(input);
        mixer.process(&mut mix, Instant::now(), false);
        assert!(mixer.media.lock().is_empty(), "la entrada soltada debe salir de la mezcla");
    }

    #[test]
    fn master_peak_follows_input_volume() {
        // La salida se mide después del volumen de cada entrada: es lo que se emite.
        let mixer = Mixer {
            mic: Arc::new(AudioInput::default()),
            system: Arc::new(AudioInput::default()),
            media: Mutex::new(Vec::new()),
            encodings: Mutex::default(),
            limiter: Mutex::default(),
            master_volume: AtomicU32::new(1.0f32.to_bits()),
            master_muted: AtomicBool::new(false),
            master_peak: [AtomicU32::new(0), AtomicU32::new(0)],
            running: AtomicBool::new(false),
        };
        let mut mix = vec![0f32; BLOCK_FRAMES * CHANNELS];
        mixer.mic.push_interleaved(&vec![0.4f32; BLOCK_FRAMES * 8], 1, None);
        mixer.process(&mut mix, Instant::now(), false);
        let (full, _) = mixer.take_master_peak();
        assert!((full - 0.4).abs() < 1e-6);
        // Cada cambio se nota en el bloque siguiente: el limitador retrasa la
        // salida y el primero todavía arrastra la cola del anterior.
        mixer.mic.set_volume(0.5);
        mixer.process(&mut mix, Instant::now(), false);
        mixer.take_master_peak();
        mixer.process(&mut mix, Instant::now(), false);
        let (half, _) = mixer.take_master_peak();
        assert!((half - 0.2).abs() < 1e-6, "con el micro al 50 % la salida marca {half}");
        mixer.mic.set_muted(true);
        mixer.process(&mut mix, Instant::now(), false);
        mixer.take_master_peak();
        mixer.process(&mut mix, Instant::now(), false);
        assert_eq!(mixer.take_master_peak(), (0., 0.));
        assert!(mixer.limiter.lock().is_settled(), "tras drenar la cola muda el limitador debe asentarse");
    }

    #[test]
    fn mixer_silent_fast_path_sanitizes_nan_and_settles_after_tail() {
        let mixer = Mixer {
            mic: Arc::new(AudioInput::default()),
            system: Arc::new(AudioInput::default()),
            media: Mutex::new(Vec::new()),
            encodings: Mutex::default(),
            limiter: Mutex::default(),
            master_volume: AtomicU32::new(1.0f32.to_bits()),
            master_muted: AtomicBool::new(false),
            master_peak: [AtomicU32::new(0), AtomicU32::new(0)],
            running: AtomicBool::new(false),
        };
        let mut mix = vec![1.0f32; BLOCK_FRAMES * CHANNELS];
        assert!(mixer.limiter.lock().is_settled());
        mixer.process(&mut mix, Instant::now(), false);
        assert!(mix.iter().all(|&s| s == 0.0));
        assert!(mixer.limiter.lock().is_settled());

        // Un NaN inyectado por un driver defectuoso nunca puede activar el fast-path.
        mixer.system.push_interleaved(&vec![f32::NAN; BLOCK_FRAMES * 6], 2, None);
        mixer.process(&mut mix, Instant::now(), false);
        assert!(mix.iter().all(|s| s.is_finite()), "NaN debe quedar saneado a 0.0");
    }

    #[test]
    fn hot_microphone_is_limited_and_reported_as_clipping() {
        // Un grito que ya llega recortado del micro, con el volumen a +3,5 dB
        // y el audio del sistema sumando encima: nada sale por encima de −1 dBFS.
        let mixer = Mixer {
            mic: Arc::new(AudioInput::microphone()),
            system: Arc::new(AudioInput::default()),
            media: Mutex::new(Vec::new()),
            encodings: Mutex::default(),
            limiter: Mutex::default(),
            master_volume: AtomicU32::new(1.0f32.to_bits()),
            master_muted: AtomicBool::new(false),
            master_peak: [AtomicU32::new(0), AtomicU32::new(0)],
            running: AtomicBool::new(false),
        };
        mixer.mic.set_voice_processing(true);
        mixer.mic.set_volume(1.5);
        assert!(!mixer.mic.clipping());
        let shout: Vec<f32> = (0..BLOCK_FRAMES * 4)
            .map(|i| (1.6 * (std::f32::consts::TAU * 220.0 * i as f32 / SAMPLE_RATE as f32).sin()).clamp(-1.0, 1.0))
            .collect();
        let mut mix = vec![0f32; BLOCK_FRAMES * CHANNELS];
        for _ in 0..3 {
            mixer.mic.push_interleaved(&shout, 1, None);
            mixer.system.push_interleaved(&vec![0.5; BLOCK_FRAMES * 8], 2, None);
            for _ in 0..4 {
                mixer.process(&mut mix, Instant::now(), false);
                let peak = mix.iter().fold(0f32, |m, s| m.max(s.abs()));
                assert!(peak <= super::super::voice::LIMITER_CEILING + 1e-5, "pico {peak}");
            }
        }
        assert!(mixer.mic.clipping(), "el recorte de la entrada se avisa");
        // El audio del sistema no se vigila: no es una entrada con ganancia que bajar.
        assert!(!mixer.system.clipping());
    }

    #[test]
    fn mixes_in_order_when_the_ring_buffer_wraps() {
        let input = AudioInput::default();
        let mut mix = vec![0f32; BLOCK_FRAMES * CHANNELS];
        // Llenar y vaciar a destiempo hace que el búfer circular dé la vuelta.
        let block = |l: f32, r: f32, frames: usize| -> Vec<f32> { (0..frames).flat_map(|_| [l, r]).collect() };
        for round in 0..20 {
            input.push_interleaved(&block(0.1, 0.9, BLOCK_FRAMES + 333), 2, None);
            mix.fill(0.0);
            if input.mix_into(&mut mix, Instant::now()) {
                assert!(mix.chunks(2).all(|f| f == [0.1, 0.9]), "ronda {round}: L/R intercalados en orden");
                let (l, r) = input.take_peak();
                assert!((l - 0.1).abs() < 1e-6 && (r - 0.9).abs() < 1e-6, "picos por canal: {l} {r}");
            }
        }
    }

    #[test]
    fn resample_changes_length_and_keeps_both_channels() {
        let input = AudioInput::default();
        input.push_resampled(441, 44_100, None, |i| [i as f32 / 441., -(i as f32) / 441.]);
        let mut buf = input.buf.lock();
        let out = buf.samples.make_contiguous().as_flattened();
        assert_eq!(out.len(), 480 * CHANNELS);
        assert!(out.as_chunks::<2>().0.iter().all(|pair| pair[0] == -pair[1]));
        assert!(out.as_chunks::<2>().0.iter().map(|pair| pair[0]).is_sorted());
        assert!((out[240 * CHANNELS] - 0.5).abs() < 0.01);
    }

    #[test]
    fn resampling_is_independent_of_capture_packet_size() {
        let input = AudioInput::default();
        let whole = AudioInput::default();
        let sample = |n: usize| [(n as f32 * 0.17).sin(); 2];
        for rate in [44100, 96000] {
            whole.clear();
            input.clear();
            whole.push_resampled(2000, rate, None, sample);
            for start in (0..2000).step_by(7) {
                input.push_resampled((2000 - start).min(7), rate, None, |i| sample(start + i));
            }
            assert_eq!(input.buf.lock().samples, whole.buf.lock().samples);
            assert_eq!(input.buf.lock().samples.len(), 2000 * SAMPLE_RATE as usize / rate as usize);
        }
    }

    #[test]
    fn oversized_audio_keeps_the_same_tail_without_growing_the_ring() {
        let input = AudioInput::default();
        input.push_interleaved(&[0.25; 100], 1, None);
        let packet: Vec<_> = (0..MAX_BUFFERED * 3).map(|i| i as f32).collect();
        input.push_interleaved(&packet, 2, None);
        let mut buf = input.buf.lock();
        assert!(buf.samples.capacity() <= MAX_BUFFERED);
        assert_eq!(buf.samples.make_contiguous().as_flattened(), &packet[packet.len() - MAX_BUFFERED..]);
    }

    #[test]
    fn input_caps_latency() {
        let input = AudioInput::default();
        for _ in 0..100 {
            input.push_interleaved(&vec![0.1f32; BLOCK_FRAMES * 2], 2, None);
        }
        assert!(input.buf.lock().samples.len() <= MAX_BUFFERED);
    }

    #[test]
    fn monotonic_sample_clock_prevents_burst_artifacts_and_preserves_sine_continuity() {
        // Simula entregas en ráfaga de 480 frames (10 ms a 48 kHz) con reloj monotónico
        // por muestras (como `pa_stream` en Linux): no debe haber huecos, deslizamientos
        // ni fundidos espurios, y la onda senoidal debe salir intacta hasta el codificador AAC.
        let input = AudioInput::default();
        let origin = Instant::now();
        let chunk_frames = 480usize;
        let total_chunks = 16usize; // 7680 frames = 160 ms
        let mut expected = Vec::with_capacity(chunk_frames * total_chunks);
        let mut delivered = 0u64;

        for c in 0..total_chunks {
            let mut pkt = Vec::with_capacity(chunk_frames * CHANNELS);
            for i in 0..chunk_frames {
                let idx = c * chunk_frames + i;
                let s = (std::f32::consts::TAU * 440.0 * idx as f32 / SAMPLE_RATE as f32).sin() * 0.5;
                expected.push(s);
                pkt.push(s);
                pkt.push(s);
            }
            let ts = origin + sample_duration_u64(delivered);
            input.push_interleaved(&pkt, CHANNELS, Some(ts));
            delivered += chunk_frames as u64;
        }

        let buf = input.buf.lock();
        assert_eq!(buf.samples.len(), expected.len(), "no deben insertarse ni descartarse muestras");
        for (i, (&got, &want)) in buf.samples.iter().zip(expected.iter()).enumerate() {
            assert!(
                (got[0] - want).abs() < 1e-6 && (got[1] - want).abs() < 1e-6,
                "discontinuidad o fundido espurio en muestra {i}: got={got:?}, want={want}"
            );
        }
        drop(buf);

        // Además comprobamos que los bloques mezclados se codifican limpiamente a AAC-LC.
        let mut mix = vec![0.0f32; BLOCK_FRAMES * CHANNELS];
        let mut enc = platform::aac::AacEncoder::new(SAMPLE_RATE, SAMPLE_RATE, CHANNELS as u32, BLOCK_FRAMES as u32, 160_000)
            .expect("codificador AAC");
        let mut packets = 0usize;
        let mut block_time = origin + sample_duration(PRIME_LEVEL);
        for _ in 0..5 {
            mix.fill(0.0);
            if input.mix_into(&mut mix, block_time)
                && let Some(pkt) = enc.encode(&mix).expect("encode AAC")
            {
                assert!(!pkt.is_empty());
                packets += 1;
            }
            block_time += sample_duration(BLOCK_FRAMES);
        }
        assert!(packets >= 3, "esperaba >=3 paquetes AAC limpios, obtuvo {packets}");
    }

    #[test]
    fn playout_margin_prevents_underrun_zeros_in_realtime_mixer_blocks() {
        // Reproduce el ciclo real del mezclador (`block_time = now - 21,33 ms`) con
        // captura en bloques de 480 frames (10 ms) + `CAPTURE_PLAYOUT` (50 ms): ningún
        // bloque mezclado tras el cebado puede tener ceros por subdesbordamiento.
        let playout = super::super::devices::CAPTURE_PLAYOUT;
        let input = AudioInput::default();
        let start = Instant::now();
        let mut produced_frames = 0u64;
        let mut mix = vec![0.0f32; BLOCK_FRAMES * CHANNELS];
        let mut active_blocks = 0usize;

        for tick in 0..30u64 {
            let now = start + sample_duration_u64((tick + 1) * BLOCK_FRAMES as u64);
            // Llegan bloques de 480 frames hasta cubrir `now` (en ráfagas de 2-3 por tick).
            while start + sample_duration_u64(produced_frames + 480) <= now {
                let mut pkt = Vec::with_capacity(480 * CHANNELS);
                for i in 0..480 {
                    let s = 0.25 + 0.1 * ((produced_frames + i as u64) as f32 * 0.05).sin();
                    pkt.push(s);
                    pkt.push(s);
                }
                let ts = start + sample_duration_u64(produced_frames) + playout;
                input.push_interleaved(&pkt, CHANNELS, Some(ts));
                produced_frames += 480;
            }
            let block_time = start + sample_duration_u64(tick * BLOCK_FRAMES as u64);
            mix.fill(0.0);
            if input.mix_into(&mut mix, block_time) {
                active_blocks += 1;
                // A partir del 2º bloque activo (el 1º puede empezar a mitad del bloque al vencer `playout`),
                // todas las 1024 muestras deben ser no nulas (cero huecos de silencio).
                if active_blocks >= 2 {
                    assert!(
                        mix.iter().all(|&v| v.abs() > 0.05),
                        "hueco de ceros por subdesbordamiento en el bloque activo {active_blocks}"
                    );
                }
            }
        }
        assert!(active_blocks >= 20, "esperaba >=20 bloques continuos, obtuvo {active_blocks}");
    }

    #[test]
    fn linux_scheduler_jitter_and_50ppm_drift_produce_click_free_sine() {
        // Simula 20 s de onda senoidal a 440 Hz con jitter realista del planificador
        // de Linux (1–15 ms en captura y en `block_time`) + deriva de reloj de ±50 ppm.
        // Verifica: cero huecos a cero, cero saltos/chasquidos ("puntos") y cola acotada.
        for drift in [1.00005f64, 0.99995f64] {
            let input = AudioInput::default();
            let origin = Instant::now();
            let packet = 480usize;
            let lead = Duration::from_millis(50);
            let mut produced = 0u64;
            let total_blocks = 20 * SAMPLE_RATE as usize / BLOCK_FRAMES;
            let mut prev_sample: Option<f32> = None;
            let mut active_blocks = 0usize;
            let mut max_delta = 0.0f32;
            // Derivada máxima de sin(2*pi*440*t)*0.5 a 48 kHz ≈ 0.0288 por muestra.
            let max_allowed_delta = 0.055f32;
            // Patrón determinista de jitter de 1–15 ms (en microsegundos).
            let jitter_us: [i64; 11] = [0, 3_200, -1_800, 11_500, -4_500, 14_800, -2_100, 7_400, -6_000, 9_100, 1_500];

            for block in 0..total_blocks {
                let nominal_block = origin + sample_duration(block * BLOCK_FRAMES);
                // Jitter realista en `block_time` (hasta ±8 ms)
                let b_jit = jitter_us[(block * 3) % jitter_us.len()] / 2;
                let block_time = if b_jit >= 0 {
                    nominal_block + Duration::from_micros(b_jit as u64)
                } else {
                    nominal_block.checked_sub(Duration::from_micros((-b_jit) as u64)).unwrap_or(nominal_block)
                };

                loop {
                    let pkt_nominal = origin + Duration::from_secs_f64(produced as f64 / (SAMPLE_RATE as f64 * drift));
                    if pkt_nominal > nominal_block + lead {
                        break;
                    }
                    let p_jit = jitter_us[(produced as usize / packet) % jitter_us.len()];
                    let at = if p_jit >= 0 {
                        pkt_nominal + Duration::from_micros(p_jit as u64)
                    } else {
                        pkt_nominal.checked_sub(Duration::from_micros((-p_jit) as u64)).unwrap_or(pkt_nominal)
                    };
                    let mut pkt = Vec::with_capacity(packet * CHANNELS);
                    for i in 0..packet {
                        let s = (std::f32::consts::TAU * 440.0 * (produced + i as u64) as f32 / SAMPLE_RATE as f32)
                            .sin()
                            * 0.5;
                        pkt.push(s);
                        pkt.push(s);
                    }
                    input.push_interleaved(&pkt, CHANNELS, Some(at));
                    produced += packet as u64;
                }

                let mut mix = vec![0.0f32; BLOCK_FRAMES * CHANNELS];
                if input.mix_into(&mut mix, block_time) {
                    active_blocks += 1;
                    if active_blocks >= 2 {
                        let mut consecutive_zeros = 0usize;
                        for frame in mix.as_chunks::<CHANNELS>().0 {
                            let s = frame[0];
                            if s.abs() < 1e-6 {
                                consecutive_zeros += 1;
                                assert!(
                                    consecutive_zeros < 4,
                                    "hueco de ceros detectado en bloque {block} (deriva {drift})"
                                );
                            } else {
                                consecutive_zeros = 0;
                            }
                            if let Some(prev) = prev_sample {
                                let d = (s - prev).abs();
                                max_delta = max_delta.max(d);
                                assert!(
                                    d <= max_allowed_delta,
                                    "chasquido/salto en bloque {block} (deriva {drift}): delta={d} (prev={prev}, cur={s})"
                                );
                            }
                            prev_sample = Some(s);
                        }
                    }
                }
            }
            assert!(active_blocks > 800, "esperaba >800 bloques activos, obtuvo {active_blocks}");
            assert!(
                max_delta <= max_allowed_delta,
                "deriva {drift}: delta máximo {max_delta} supera {max_allowed_delta}"
            );
            let buffered = input.buf.lock().samples.len();
            assert!(buffered < JITTER_TOLERANCE * 2, "deriva {drift}: cola {buffered} muestras");
        }
    }
}
