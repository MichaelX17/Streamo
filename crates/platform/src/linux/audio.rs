//! Captura de micrófono y audio del sistema (loopback) en Linux vía PipeWire/PulseAudio.
//!
//! Carga dinámicamente `libpulse.so.0` mediante `dlopen` (sin `libpulse-simple`)
//! para evitar dependencias de compilación `bindgen`/`clang`, usar callbacks
//! asíncronos `pa_stream` con reloj monotónico por muestras y funcionar de forma
//! transparente tanto bajo **PipeWire** (`pipewire-pulse`) como bajo **PulseAudio**.

use crate::linux::capture::Device;
use crate::linux::process::{ThreadQos, set_thread_qos};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::{Duration, Instant};

/// Callback de entrega de muestras PCM float32 intercaladas.
/// Parámetros: `(samples, channels, sample_rate, capture_time)`.
pub type AudioCallback = Arc<dyn Fn(&[f32], usize, u32, Option<Instant>) + Send + Sync>;

const TARGET_RATE: u32 = 48_000;
const TARGET_CHANNELS: u8 = 2;
/// Bloques de 10 ms a 48 kHz (480 frames estéreo = 3840 bytes).
const BLOCK_FRAMES: usize = 480;

#[cfg(target_endian = "little")]
const PA_SAMPLE_FLOAT32NE: i32 = 5;
#[cfg(target_endian = "big")]
const PA_SAMPLE_FLOAT32NE: i32 = 6;

const PA_CONTEXT_READY: i32 = 4;
const PA_CONTEXT_FAILED: i32 = 5;
const PA_CONTEXT_TERMINATED: i32 = 6;
const PA_STREAM_READY: i32 = 2;
const PA_STREAM_FAILED: i32 = 3;
const PA_STREAM_TERMINATED: i32 = 4;
const PA_STREAM_INTERPOLATE_TIMING: i32 = 2;
const PA_STREAM_AUTO_TIMING_UPDATE: i32 = 8;
const PA_STREAM_ADJUST_LATENCY: i32 = 8192;
const PA_OPERATION_RUNNING: i32 = 0;
const PA_INVALID_INDEX: u32 = u32::MAX;
const PA_CHANNELS_MAX: usize = 32;

#[repr(C)]
#[derive(Clone, Copy)]
struct PaSampleSpec {
    format: i32,
    rate: u32,
    channels: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PaChannelMap {
    channels: u8,
    map: [i32; PA_CHANNELS_MAX],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PaCVolume {
    channels: u8,
    values: [u32; PA_CHANNELS_MAX],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PaBufferAttr {
    maxlength: u32,
    tlength: u32,
    prebuf: u32,
    minreq: u32,
    fragsize: u32,
}

#[repr(C)]
struct PaSourceInfo {
    name: *const c_char,
    index: u32,
    description: *const c_char,
    sample_spec: PaSampleSpec,
    channel_map: PaChannelMap,
    owner_module: u32,
    volume: PaCVolume,
    mute: c_int,
    monitor_of_sink: u32,
    monitor_of_sink_name: *const c_char,
}

#[repr(C)]
struct PaServerInfo {
    user_name: *const c_char,
    host_name: *const c_char,
    server_version: *const c_char,
    server_name: *const c_char,
    sample_spec: PaSampleSpec,
    default_sink_name: *const c_char,
    default_source_name: *const c_char,
}

enum PaMainloop {}
enum PaMainloopApi {}
enum PaContext {}
enum PaOperation {}
enum PaStream {}

type PaSourceInfoCb = unsafe extern "C" fn(*mut PaContext, *const PaSourceInfo, c_int, *mut c_void);
type PaServerInfoCb = unsafe extern "C" fn(*mut PaContext, *const PaServerInfo, *mut c_void);
type PaStreamRequestCb = unsafe extern "C" fn(*mut PaStream, usize, *mut c_void);

struct PulseApi {
    _lib_pulse: *mut c_void,
    mainloop_new: unsafe extern "C" fn() -> *mut PaMainloop,
    mainloop_free: unsafe extern "C" fn(*mut PaMainloop),
    mainloop_get_api: unsafe extern "C" fn(*mut PaMainloop) -> *mut PaMainloopApi,
    mainloop_prepare: unsafe extern "C" fn(*mut PaMainloop, c_int) -> c_int,
    mainloop_poll: unsafe extern "C" fn(*mut PaMainloop) -> c_int,
    mainloop_dispatch: unsafe extern "C" fn(*mut PaMainloop) -> c_int,
    context_new: unsafe extern "C" fn(*mut PaMainloopApi, *const c_char) -> *mut PaContext,
    context_unref: unsafe extern "C" fn(*mut PaContext),
    context_connect: unsafe extern "C" fn(*mut PaContext, *const c_char, c_int, *const c_void) -> c_int,
    context_disconnect: unsafe extern "C" fn(*mut PaContext),
    context_get_state: unsafe extern "C" fn(*const PaContext) -> c_int,
    context_get_source_info_list: unsafe extern "C" fn(*mut PaContext, PaSourceInfoCb, *mut c_void) -> *mut PaOperation,
    context_get_server_info: unsafe extern "C" fn(*mut PaContext, PaServerInfoCb, *mut c_void) -> *mut PaOperation,
    operation_get_state: unsafe extern "C" fn(*const PaOperation) -> c_int,
    operation_unref: unsafe extern "C" fn(*mut PaOperation),
    stream_new: unsafe extern "C" fn(*mut PaContext, *const c_char, *const PaSampleSpec, *const c_void) -> *mut PaStream,
    stream_unref: unsafe extern "C" fn(*mut PaStream),
    stream_connect_record: unsafe extern "C" fn(*mut PaStream, *const c_char, *const PaBufferAttr, c_int) -> c_int,
    stream_disconnect: unsafe extern "C" fn(*mut PaStream) -> c_int,
    stream_get_state: unsafe extern "C" fn(*const PaStream) -> c_int,
    stream_set_read_callback: unsafe extern "C" fn(*mut PaStream, Option<PaStreamRequestCb>, *mut c_void),
    stream_peek: unsafe extern "C" fn(*mut PaStream, *mut *const c_void, *mut usize) -> c_int,
    stream_drop: unsafe extern "C" fn(*mut PaStream) -> c_int,
    stream_get_latency: unsafe extern "C" fn(*mut PaStream, *mut u64, *mut c_int) -> c_int,
}

// SAFETY: `PulseApi` sólo almacena punteros a bibliotecas compartidas abiertas con
// `dlopen` (nunca se descargan) y punteros a funciones C inmutables.
unsafe impl Send for PulseApi {}
// SAFETY: ver arriba.
unsafe impl Sync for PulseApi {}

unsafe fn load_sym<T>(handle: *mut c_void, name: &'static [u8]) -> Option<T> {
    // SAFETY: `handle` es un handle válido de `dlopen` y `name` termina en `\0`.
    let sym = unsafe { libc::dlsym(handle, name.as_ptr().cast()) };
    if sym.is_null() {
        return None;
    }
    // SAFETY: el llamador garantiza que `T` coincide con la firma C del símbolo.
    Some(unsafe { std::mem::transmute_copy(&sym) })
}

fn pulse_api() -> Option<&'static PulseApi> {
    static API: OnceLock<Option<PulseApi>> = OnceLock::new();
    API.get_or_init(|| {
        let open_first = |names: &[&[u8]]| -> *mut c_void {
            for &name in names {
                // SAFETY: `name` termina en NUL y `RTLD_NOW | RTLD_LOCAL` son flags válidos.
                let h = unsafe { libc::dlopen(name.as_ptr().cast(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
                if !h.is_null() {
                    return h;
                }
            }
            std::ptr::null_mut()
        };
        let lib_pulse = open_first(&[b"libpulse.so.0\0", b"libpulse.so\0"]);
        if lib_pulse.is_null() {
            return None;
        }
        // SAFETY: los nombres de símbolos coinciden con la ABI pública de `libpulse.so.0`.
        unsafe {
            Some(PulseApi {
                _lib_pulse: lib_pulse,
                mainloop_new: load_sym(lib_pulse, b"pa_mainloop_new\0")?,
                mainloop_free: load_sym(lib_pulse, b"pa_mainloop_free\0")?,
                mainloop_get_api: load_sym(lib_pulse, b"pa_mainloop_get_api\0")?,
                mainloop_prepare: load_sym(lib_pulse, b"pa_mainloop_prepare\0")?,
                mainloop_poll: load_sym(lib_pulse, b"pa_mainloop_poll\0")?,
                mainloop_dispatch: load_sym(lib_pulse, b"pa_mainloop_dispatch\0")?,
                context_new: load_sym(lib_pulse, b"pa_context_new\0")?,
                context_unref: load_sym(lib_pulse, b"pa_context_unref\0")?,
                context_connect: load_sym(lib_pulse, b"pa_context_connect\0")?,
                context_disconnect: load_sym(lib_pulse, b"pa_context_disconnect\0")?,
                context_get_state: load_sym(lib_pulse, b"pa_context_get_state\0")?,
                context_get_source_info_list: load_sym(lib_pulse, b"pa_context_get_source_info_list\0")?,
                context_get_server_info: load_sym(lib_pulse, b"pa_context_get_server_info\0")?,
                operation_get_state: load_sym(lib_pulse, b"pa_operation_get_state\0")?,
                operation_unref: load_sym(lib_pulse, b"pa_operation_unref\0")?,
                stream_new: load_sym(lib_pulse, b"pa_stream_new\0")?,
                stream_unref: load_sym(lib_pulse, b"pa_stream_unref\0")?,
                stream_connect_record: load_sym(lib_pulse, b"pa_stream_connect_record\0")?,
                stream_disconnect: load_sym(lib_pulse, b"pa_stream_disconnect\0")?,
                stream_get_state: load_sym(lib_pulse, b"pa_stream_get_state\0")?,
                stream_set_read_callback: load_sym(lib_pulse, b"pa_stream_set_read_callback\0")?,
                stream_peek: load_sym(lib_pulse, b"pa_stream_peek\0")?,
                stream_drop: load_sym(lib_pulse, b"pa_stream_drop\0")?,
                stream_get_latency: load_sym(lib_pulse, b"pa_stream_get_latency\0")?,
            })
        }
    })
    .as_ref()
}

struct PulseSnapshot {
    microphones: Vec<Device>,
    monitors: Vec<Device>,
    default_source: Option<String>,
    default_sink: Option<String>,
}

struct IntrospectState {
    microphones: Vec<Device>,
    monitors: Vec<Device>,
    default_source: Option<String>,
    default_sink: Option<String>,
    sources_done: bool,
    server_done: bool,
}

unsafe fn cstr_to_string(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: el llamador garantiza que `ptr` es una cadena C válida terminada en NUL.
    let s = unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned();
    (!s.is_empty()).then_some(s)
}

unsafe extern "C" fn on_source_info(_ctx: *mut PaContext, info: *const PaSourceInfo, eol: c_int, userdata: *mut c_void) {
    crate::from_system(|| {
        if userdata.is_null() {
            return;
        }
        // SAFETY: `userdata` apunta al `IntrospectState` en el stack de `query_pulse_snapshot`.
        let state = unsafe { &mut *(userdata.cast::<IntrospectState>()) };
        if eol != 0 || info.is_null() {
            state.sources_done = true;
            return;
        }
        // SAFETY: `info` es un puntero válido provisto por PulseAudio durante el callback.
        let src = unsafe { &*info };
        // SAFETY: `src.name` y `src.description` son cadenas C válidas o nulas.
        let Some(id) = (unsafe { cstr_to_string(src.name) }) else {
            return;
        };
        // SAFETY: ver arriba.
        let name = unsafe { cstr_to_string(src.description) }.unwrap_or_else(|| id.clone());
        let dev = Device { id, name };
        if src.monitor_of_sink == PA_INVALID_INDEX {
            state.microphones.push(dev);
        } else {
            state.monitors.push(dev);
        }
    });
}

unsafe extern "C" fn on_server_info(_ctx: *mut PaContext, info: *const PaServerInfo, userdata: *mut c_void) {
    crate::from_system(|| {
        if userdata.is_null() {
            return;
        }
        // SAFETY: `userdata` apunta al `IntrospectState` en el stack de `query_pulse_snapshot`.
        let state = unsafe { &mut *(userdata.cast::<IntrospectState>()) };
        if !info.is_null() {
            // SAFETY: `info` es un puntero válido provisto por PulseAudio durante el callback.
            let srv = unsafe { &*info };
            // SAFETY: `default_sink_name` y `default_source_name` son cadenas C válidas o nulas.
            state.default_sink = unsafe { cstr_to_string(srv.default_sink_name) };
            // SAFETY: ver arriba.
            state.default_source = unsafe { cstr_to_string(srv.default_source_name) };
        }
        state.server_done = true;
    });
}

fn pump_mainloop(api: &PulseApi, ml: *mut PaMainloop, timeout_usec: c_int) -> bool {
    // SAFETY: `ml` es un `pa_mainloop` válido en el hilo actual.
    unsafe {
        if (api.mainloop_prepare)(ml, timeout_usec) < 0 {
            return false;
        }
        if (api.mainloop_poll)(ml) < 0 {
            return false;
        }
        (api.mainloop_dispatch)(ml) >= 0
    }
}

fn query_pulse_snapshot() -> Option<PulseSnapshot> {
    let api = pulse_api()?;
    // SAFETY: `pa_mainloop_new` crea un mainloop nuevo propiedad de esta función.
    let ml = unsafe { (api.mainloop_new)() };
    if ml.is_null() {
        return None;
    }
    // SAFETY: `ml` es válido y no nulo.
    let ml_api = unsafe { (api.mainloop_get_api)(ml) };
    let app_name = c"Streamo";
    // SAFETY: `ml_api` y `app_name` son válidos.
    let ctx = unsafe { (api.context_new)(ml_api, app_name.as_ptr()) };
    if ctx.is_null() {
        // SAFETY: `ml` es válido.
        unsafe { (api.mainloop_free)(ml) };
        return None;
    }

    let deadline = Instant::now() + Duration::from_millis(800);
    // SAFETY: `ctx` es válido; `server = NULL` conecta al servidor por defecto.
    let connect_rc = unsafe { (api.context_connect)(ctx, std::ptr::null(), 0, std::ptr::null()) };
    if connect_rc < 0 {
        // SAFETY: `ctx` y `ml` son válidos.
        unsafe {
            (api.context_unref)(ctx);
            (api.mainloop_free)(ml);
        }
        return None;
    }

    let mut ready = false;
    while Instant::now() < deadline {
        // SAFETY: `ctx` es válido.
        let st = unsafe { (api.context_get_state)(ctx) };
        if st == PA_CONTEXT_READY {
            ready = true;
            break;
        }
        if st == PA_CONTEXT_FAILED || st == PA_CONTEXT_TERMINATED {
            break;
        }
        if !pump_mainloop(api, ml, 25_000) {
            break;
        }
    }

    let mut state = IntrospectState {
        microphones: Vec::new(),
        monitors: Vec::new(),
        default_source: None,
        default_sink: None,
        sources_done: false,
        server_done: false,
    };

    if ready {
        let user = (&raw mut state).cast::<c_void>();
        // SAFETY: `ctx` está en `PA_CONTEXT_READY` y `state` vive hasta que terminen las operaciones.
        let op_srv = unsafe { (api.context_get_server_info)(ctx, on_server_info, user) };
        // SAFETY: ídem.
        let op_src = unsafe { (api.context_get_source_info_list)(ctx, on_source_info, user) };

        while Instant::now() < deadline && !(state.server_done && state.sources_done) {
            let srv_running = !op_srv.is_null()
                // SAFETY: `op_srv` es una operación válida.
                && unsafe { (api.operation_get_state)(op_srv) } == PA_OPERATION_RUNNING;
            let src_running = !op_src.is_null()
                // SAFETY: `op_src` es una operación válida.
                && unsafe { (api.operation_get_state)(op_src) } == PA_OPERATION_RUNNING;
            if !srv_running && !src_running {
                break;
            }
            if !pump_mainloop(api, ml, 25_000) {
                break;
            }
        }

        if !op_srv.is_null() {
            // SAFETY: `op_srv` es una operación válida.
            unsafe { (api.operation_unref)(op_srv) };
        }
        if !op_src.is_null() {
            // SAFETY: `op_src` es una operación válida.
            unsafe { (api.operation_unref)(op_src) };
        }
    }

    // SAFETY: `ctx` y `ml` son válidos y se liberan exactamente una vez.
    unsafe {
        (api.context_disconnect)(ctx);
        (api.context_unref)(ctx);
        (api.mainloop_free)(ml);
    }

    ready.then_some(PulseSnapshot {
        microphones: state.microphones,
        monitors: state.monitors,
        default_source: state.default_source,
        default_sink: state.default_sink,
    })
}

/// Lista los micrófonos activos (excluyendo fuentes `.monitor` de loopback).
pub fn list_microphones() -> Vec<Device> {
    query_pulse_snapshot().map_or_else(Vec::new, |s| s.microphones)
}

/// Micrófono predeterminado del sistema.
pub fn default_microphone() -> Option<Device> {
    let snap = query_pulse_snapshot()?;
    if let Some(def) = &snap.default_source
        && let Some(found) = snap.microphones.iter().find(|d| &d.id == def)
    {
        return Some(found.clone());
    }
    snap.microphones.into_iter().next()
}

/// Identificador del micrófono `wanted` (o del predeterminado) si está conectado.
pub fn connected_microphone_id(wanted: Option<&str>) -> Option<String> {
    let snap = query_pulse_snapshot()?;
    if let Some(id) = wanted {
        return snap.microphones.into_iter().find(|d| d.id == id).map(|d| d.id);
    }
    if let Some(def) = &snap.default_source
        && snap.microphones.iter().any(|d| &d.id == def)
    {
        return Some(def.clone());
    }
    snap.microphones.into_iter().next().map(|d| d.id)
}

pub fn list_pulse_inputs() -> Vec<Device> {
    let Some(snap) = query_pulse_snapshot() else {
        return Vec::new();
    };
    let mut mics = snap.microphones;
    if let Some(def) = &snap.default_source
        && let Some(pos) = mics.iter().position(|d| &d.id == def)
    {
        let first = mics.remove(pos);
        mics.insert(0, first);
    }
    mics
}

pub fn list_pulse_outputs() -> Vec<Device> {
    let Some(snap) = query_pulse_snapshot() else {
        return Vec::new();
    };
    let mut mons = snap.monitors;
    if let Some(sink) = &snap.default_sink {
        let candidate = format!("{sink}.monitor");
        if let Some(pos) = mons.iter().position(|d| d.id == candidate) {
            let first = mons.remove(pos);
            mons.insert(0, first);
        }
    }
    mons
}

fn default_monitor_source() -> Option<String> {
    let snap = query_pulse_snapshot()?;
    if let Some(sink) = &snap.default_sink {
        let candidate = format!("{sink}.monitor");
        if snap.monitors.iter().any(|m| m.id == candidate) {
            return Some(candidate);
        }
        if !sink.is_empty() {
            return Some(candidate);
        }
    }
    snap.monitors.into_iter().next().map(|m| m.id)
}

/// Reloj monotónico por muestras para la captura asíncrona `pa_stream`.
///
/// Evita que el jitter de ráfagas del planificador del SO (20–40 ms) dispare
/// falsos `DRIFT_SLIP` / `JITTER_TOLERANCE` en `AudioInput::append`, al tiempo
/// que se reancla automáticamente si el equipo se suspende o PipeWire pausa el flujo.
pub(crate) struct MonotonicSampleClock {
    sample_rate: u32,
    origin: Option<Instant>,
    samples_delivered: u64,
}

impl MonotonicSampleClock {
    /// Desfase máximo contra el reloj del sistema antes de reanclar (p. ej. suspensión).
    const RESYNC_THRESHOLD: Duration = Duration::from_millis(250);

    pub(crate) fn new(sample_rate: u32) -> Self {
        Self { sample_rate: sample_rate.max(1), origin: None, samples_delivered: 0 }
    }

    fn samples_to_duration(&self, samples: u64) -> Duration {
        Duration::from_nanos((u128::from(samples) * 1_000_000_000 / u128::from(self.sample_rate)) as u64)
    }

    pub(crate) fn timestamp_for(&mut self, frames: usize, wall_now: Instant, latency: Duration) -> Instant {
        let captured = wall_now.checked_sub(latency).unwrap_or(wall_now);
        let origin = *self.origin.get_or_insert(captured);
        let mut ts = origin + self.samples_to_duration(self.samples_delivered);
        let drift = if ts >= captured {
            ts.saturating_duration_since(captured)
        } else {
            captured.saturating_duration_since(ts)
        };
        if drift > Self::RESYNC_THRESHOLD {
            self.origin = Some(captured);
            self.samples_delivered = 0;
            ts = captured;
        }
        self.samples_delivered = self.samples_delivered.saturating_add(frames as u64);
        ts
    }

    fn advance_hole(&mut self, frames: usize) {
        self.samples_delivered = self.samples_delivered.saturating_add(frames as u64);
    }
}

struct StreamReadState {
    api: &'static PulseApi,
    on_audio: AudioCallback,
    stop_flag: Arc<AtomicBool>,
    clock: MonotonicSampleClock,
    scratch: Vec<f32>,
    remainder: Vec<u8>,
}

unsafe extern "C" fn on_stream_read(stream: *mut PaStream, _nbytes: usize, userdata: *mut c_void) {
    crate::from_system(|| {
        if stream.is_null() || userdata.is_null() {
            return;
        }
        // SAFETY: `userdata` apunta al `Box<StreamReadState>` vivo mientras `stream` tenga este callback.
        let state = unsafe { &mut *(userdata.cast::<StreamReadState>()) };
        let frame_bytes = usize::from(TARGET_CHANNELS) * size_of::<f32>();

        loop {
            if state.stop_flag.load(Ordering::Relaxed) {
                break;
            }
            let mut data: *const c_void = std::ptr::null();
            let mut nbytes: usize = 0;
            // SAFETY: `stream` es válido durante el callback y `data`/`nbytes` son punteros locales.
            let rc = unsafe { (state.api.stream_peek)(stream, &mut data, &mut nbytes) };
            if rc < 0 || nbytes == 0 {
                break;
            }
            if data.is_null() {
                // Hueco reportado por PulseAudio/PipeWire: avanzamos el reloj de muestras.
                let hole_frames = nbytes / frame_bytes;
                if hole_frames > 0 {
                    state.clock.advance_hole(hole_frames);
                }
                // SAFETY: `pa_stream_peek` devolvió `nbytes > 0` con `data == NULL`; debe llamarse `drop`.
                unsafe { (state.api.stream_drop)(stream) };
                continue;
            }

            let mut latency_usec: u64 = 0;
            let mut negative: c_int = 0;
            // SAFETY: `stream` es válido y los punteros de salida son locales.
            let lat_rc = unsafe { (state.api.stream_get_latency)(stream, &mut latency_usec, &mut negative) };
            let latency = if lat_rc == 0 && negative == 0 {
                // Acotamos la resta de latencia a 20 ms para que `captured + CAPTURE_PLAYOUT` (50 ms)
                // mantenga siempre al menos 30 ms de colchón por delante del reloj del mezclador.
                Duration::from_micros(latency_usec.min(20_000))
            } else {
                Duration::ZERO
            };

            // SAFETY: `pa_stream_peek` garantiza `nbytes` legibles en `data` hasta `pa_stream_drop`.
            let raw = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), nbytes) };
            let total_bytes = state.remainder.len() + raw.len();
            let usable_frames = total_bytes / frame_bytes;
            let usable_bytes = usable_frames * frame_bytes;

            if usable_frames > 0 {
                let sample_count = usable_frames * usize::from(TARGET_CHANNELS);
                state.scratch.resize(sample_count, 0.0);
                let dst_bytes = state.scratch.as_mut_ptr().cast::<u8>();
                let rem_len = state.remainder.len();
                let from_raw = usable_bytes - rem_len;
                // SAFETY: `state.scratch` tiene exactamente `usable_bytes` bytes escribibles;
                // copiamos los bytes residuales + el prefijo de `raw` para garantizar alineación `f32`.
                unsafe {
                    if rem_len > 0 {
                        std::ptr::copy_nonoverlapping(state.remainder.as_ptr(), dst_bytes, rem_len);
                    }
                    std::ptr::copy_nonoverlapping(raw.as_ptr(), dst_bytes.add(rem_len), from_raw);
                }
                state.remainder.clear();
                state.remainder.extend_from_slice(&raw[from_raw..]);

                let ts = state.clock.timestamp_for(usable_frames, Instant::now(), latency);
                (state.on_audio)(&state.scratch, usize::from(TARGET_CHANNELS), TARGET_RATE, Some(ts));
            } else {
                state.remainder.extend_from_slice(raw);
            }

            // SAFETY: libera el fragmento devuelto por `pa_stream_peek`.
            unsafe { (state.api.stream_drop)(stream) };
        }
    });
}

/// Flujo activo de captura de audio (micrófono o loopback del sistema).
pub struct AudioCaptureStream {
    device_id: String,
    is_monitor: bool,
    stop_flag: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    thread: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl AudioCaptureStream {
    /// Inicia la captura de un micrófono (o el predeterminado si `device_id` es `None`).
    pub fn start_microphone(device_id: Option<&str>, on_audio: AudioCallback) -> Option<Self> {
        let resolved = connected_microphone_id(device_id).or_else(|| device_id.map(str::to_string))?;
        Self::start_source(resolved, "Microphone", "streamo-mic", false, on_audio)
    }

    /// Inicia la captura de audio del sistema (loopback del sink predeterminado).
    pub fn start_system_audio(on_audio: AudioCallback) -> Option<Self> {
        let monitor = default_monitor_source()?;
        Self::start_source(monitor, "System Audio", "streamo-sysaud", true, on_audio)
    }

    /// Ejecuta la captura de audio del sistema de forma bloqueante en el hilo llamador hasta
    /// que `stop_flag` sea `true` o el flujo se desconecte. Evita el hilo supervisor redundante.
    /// Devuelve `true` si el flujo llegó a abrirse y transmitir.
    pub fn run_system_audio_blocking(stop_flag: Arc<AtomicBool>, on_audio: AudioCallback) -> bool {
        let Some(monitor) = default_monitor_source() else {
            return false;
        };
        let running = AtomicBool::new(false);
        Self::run_source_blocking(&monitor, "System Audio", stop_flag, &running, None, on_audio)
    }

    /// Inicia una fuente de entrada PulseAudio seleccionable por dispositivo.
    pub fn start_pulse_input(device_id: &str, on_audio: AudioCallback) -> Option<Self> {
        let trimmed = device_id.trim();
        let opt = (!trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("default")).then_some(trimmed);
        Self::start_microphone(opt, on_audio)
    }

    /// Inicia una fuente de salida (monitor) PulseAudio seleccionable por dispositivo.
    pub fn start_pulse_output(device_id: &str, on_audio: AudioCallback) -> Option<Self> {
        let trimmed = device_id.trim();
        let monitor = if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
            default_monitor_source()?
        } else {
            trimmed.to_string()
        };
        Self::start_source(monitor, "PulseAudio Output", "streamo-pa-out", true, on_audio)
    }

    fn run_source_blocking(
        source_id: &str,
        stream_label: &'static str,
        stop_flag: Arc<AtomicBool>,
        running: &AtomicBool,
        ready_tx: Option<mpsc::SyncSender<bool>>,
        on_audio: AudioCallback,
    ) -> bool {
        let Some(api) = pulse_api() else {
            if let Some(tx) = ready_tx {
                let _ = tx.send(false);
            }
            return false;
        };
        let (Ok(dev_cstr), Ok(label_cstr)) = (CString::new(source_id), CString::new(stream_label)) else {
            if let Some(tx) = ready_tx {
                let _ = tx.send(false);
            }
            return false;
        };

        // SAFETY: `pa_mainloop_new` crea un mainloop dedicado a este hilo.
        let ml = unsafe { (api.mainloop_new)() };
        if ml.is_null() {
            if let Some(tx) = ready_tx {
                let _ = tx.send(false);
            }
            return false;
        }
        // SAFETY: `ml` es válido.
        let ml_api = unsafe { (api.mainloop_get_api)(ml) };
        // SAFETY: `ml_api` y `c"Streamo"` son válidos.
        let ctx = unsafe { (api.context_new)(ml_api, c"Streamo".as_ptr()) };
        if ctx.is_null() {
            // SAFETY: limpieza en ruta de error.
            unsafe { (api.mainloop_free)(ml) };
            if let Some(tx) = ready_tx {
                let _ = tx.send(false);
            }
            return false;
        }
        // SAFETY: `ctx` es válido.
        if unsafe { (api.context_connect)(ctx, std::ptr::null(), 0, std::ptr::null()) } < 0 {
            // SAFETY: limpieza en ruta de error.
            unsafe {
                (api.context_unref)(ctx);
                (api.mainloop_free)(ml);
            }
            if let Some(tx) = ready_tx {
                let _ = tx.send(false);
            }
            return false;
        }

        let deadline = Instant::now() + Duration::from_millis(1500);
        let mut ctx_ready = false;
        while !stop_flag.load(Ordering::Relaxed) && Instant::now() < deadline {
            // SAFETY: `ctx` es válido.
            let st = unsafe { (api.context_get_state)(ctx) };
            if st == PA_CONTEXT_READY {
                ctx_ready = true;
                break;
            }
            if st == PA_CONTEXT_FAILED || st == PA_CONTEXT_TERMINATED {
                break;
            }
            if !pump_mainloop(api, ml, 20_000) {
                break;
            }
        }
        if !ctx_ready {
            log::warn!("PulseAudio/PipeWire: contexto no listo para `{source_id}`");
            // SAFETY: limpieza en ruta de error.
            unsafe {
                (api.context_disconnect)(ctx);
                (api.context_unref)(ctx);
                (api.mainloop_free)(ml);
            }
            if let Some(tx) = ready_tx {
                let _ = tx.send(false);
            }
            return false;
        }

        let ss = PaSampleSpec {
            format: PA_SAMPLE_FLOAT32NE,
            rate: TARGET_RATE,
            channels: TARGET_CHANNELS,
        };
        // SAFETY: `ctx`, `label_cstr` y `ss` son válidos.
        let stream = unsafe { (api.stream_new)(ctx, label_cstr.as_ptr(), &ss, std::ptr::null()) };
        if stream.is_null() {
            log::warn!("PulseAudio/PipeWire: pa_stream_new falló para `{source_id}`");
            // SAFETY: limpieza en ruta de error.
            unsafe {
                (api.context_disconnect)(ctx);
                (api.context_unref)(ctx);
                (api.mainloop_free)(ml);
            }
            if let Some(tx) = ready_tx {
                let _ = tx.send(false);
            }
            return false;
        }

        let mut read_state = Box::new(StreamReadState {
            api,
            on_audio,
            stop_flag: stop_flag.clone(),
            clock: MonotonicSampleClock::new(TARGET_RATE),
            scratch: Vec::with_capacity(BLOCK_FRAMES * usize::from(TARGET_CHANNELS) * 2),
            remainder: Vec::with_capacity(16),
        });
        let user = (&mut *read_state as *mut StreamReadState).cast::<c_void>();
        // SAFETY: `read_state` vive en el heap hasta después de desconectar y liberar `stream`.
        unsafe { (api.stream_set_read_callback)(stream, Some(on_stream_read), user) };

        let frag_bytes = (BLOCK_FRAMES * usize::from(TARGET_CHANNELS) * size_of::<f32>()) as u32;
        let attr = PaBufferAttr {
            maxlength: u32::MAX,
            tlength: u32::MAX,
            prebuf: u32::MAX,
            minreq: u32::MAX,
            fragsize: frag_bytes,
        };
        let flags = PA_STREAM_ADJUST_LATENCY | PA_STREAM_AUTO_TIMING_UPDATE | PA_STREAM_INTERPOLATE_TIMING;
        // SAFETY: `stream`, `dev_cstr` y `attr` son válidos.
        let connect_rc = unsafe { (api.stream_connect_record)(stream, dev_cstr.as_ptr(), &attr, flags) };
        if connect_rc < 0 {
            log::warn!("PulseAudio/PipeWire: no se pudo conectar `{source_id}` (rc={connect_rc})");
            // SAFETY: limpieza en ruta de error antes de soltar `read_state`.
            unsafe {
                (api.stream_set_read_callback)(stream, None, std::ptr::null_mut());
                (api.stream_unref)(stream);
                (api.context_disconnect)(ctx);
                (api.context_unref)(ctx);
                (api.mainloop_free)(ml);
            }
            drop(read_state);
            if let Some(tx) = ready_tx {
                let _ = tx.send(false);
            }
            return false;
        }

        let stream_deadline = Instant::now() + Duration::from_millis(1500);
        let mut stream_ready = false;
        while !stop_flag.load(Ordering::Relaxed) && Instant::now() < stream_deadline {
            // SAFETY: `stream` es válido.
            let st = unsafe { (api.stream_get_state)(stream) };
            if st == PA_STREAM_READY {
                stream_ready = true;
                break;
            }
            if st == PA_STREAM_FAILED || st == PA_STREAM_TERMINATED {
                break;
            }
            if !pump_mainloop(api, ml, 20_000) {
                break;
            }
        }

        if !stream_ready {
            log::warn!("PulseAudio/PipeWire: stream no listo para `{source_id}`");
            // SAFETY: limpieza en ruta de error antes de soltar `read_state`.
            unsafe {
                (api.stream_set_read_callback)(stream, None, std::ptr::null_mut());
                (api.stream_disconnect)(stream);
                (api.stream_unref)(stream);
                (api.context_disconnect)(ctx);
                (api.context_unref)(ctx);
                (api.mainloop_free)(ml);
            }
            drop(read_state);
            if let Some(tx) = ready_tx {
                let _ = tx.send(false);
            }
            return false;
        }

        running.store(true, Ordering::Relaxed);
        if let Some(tx) = ready_tx {
            let _ = tx.send(true);
        }

        while !stop_flag.load(Ordering::Relaxed) {
            // SAFETY: `ctx` y `stream` son válidos en este hilo.
            let (ctx_st, st_st) = unsafe { ((api.context_get_state)(ctx), (api.stream_get_state)(stream)) };
            if ctx_st == PA_CONTEXT_FAILED
                || ctx_st == PA_CONTEXT_TERMINATED
                || st_st == PA_STREAM_FAILED
                || st_st == PA_STREAM_TERMINATED
            {
                log::warn!("PulseAudio/PipeWire: stream interrumpido en `{source_id}`");
                break;
            }
            if !pump_mainloop(api, ml, 20_000) {
                break;
            }
        }

        running.store(false, Ordering::Relaxed);
        // SAFETY: desactivamos callback y liberamos stream/context/mainloop antes de soltar `read_state`.
        unsafe {
            (api.stream_set_read_callback)(stream, None, std::ptr::null_mut());
            (api.stream_disconnect)(stream);
            (api.stream_unref)(stream);
            (api.context_disconnect)(ctx);
            (api.context_unref)(ctx);
            (api.mainloop_free)(ml);
        }
        drop(read_state);
        true
    }

    fn start_source(
        source_id: String,
        stream_label: &'static str,
        thread_name: &'static str,
        is_monitor: bool,
        on_audio: AudioCallback,
    ) -> Option<Self> {
        let _ = pulse_api()?;
        let stop_flag = Arc::new(AtomicBool::new(false));
        let running = Arc::new(AtomicBool::new(false));

        let (ready_tx, ready_rx) = mpsc::sync_channel::<bool>(1);
        let stop_t = stop_flag.clone();
        let running_t = running.clone();
        let source_for_thread = source_id.clone();

        let thread = std::thread::Builder::new()
            .name(thread_name.into())
            .spawn(move || {
                set_thread_qos(ThreadQos::UserInteractive);
                Self::run_source_blocking(
                    &source_for_thread,
                    stream_label,
                    stop_t,
                    &running_t,
                    Some(ready_tx),
                    on_audio,
                );
            })
            .ok()?;

        match ready_rx.recv_timeout(Duration::from_secs(2)) {
            Ok(true) => Some(Self {
                device_id: source_id,
                is_monitor,
                stop_flag,
                running,
                thread: std::sync::Mutex::new(Some(thread)),
            }),
            _ => {
                stop_flag.store(true, Ordering::Relaxed);
                let _ = thread.join();
                None
            }
        }
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    pub fn device_connected(&self) -> bool {
        if self.is_monitor {
            return self.is_running();
        }
        connected_microphone_id(Some(&self.device_id)).is_some()
    }

    pub fn stop(&self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Ok(mut guard) = self.thread.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for AudioCaptureStream {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::offset_of;

    #[test]
    fn pulse_abi_layouts_match_system_headers() {
        assert_eq!(size_of::<PaSampleSpec>(), 12);
        assert_eq!(size_of::<PaChannelMap>(), 132);
        assert_eq!(size_of::<PaCVolume>(), 132);
        assert_eq!(size_of::<PaBufferAttr>(), 20);
        assert_eq!(offset_of!(PaSourceInfo, name), 0);
        assert_eq!(offset_of!(PaSourceInfo, description), 16);
        assert_eq!(offset_of!(PaSourceInfo, monitor_of_sink), 308);
        assert_eq!(offset_of!(PaSourceInfo, monitor_of_sink_name), 312);
        assert_eq!(offset_of!(PaServerInfo, default_sink_name), 48);
        assert_eq!(offset_of!(PaServerInfo, default_source_name), 56);
    }

    #[test]
    fn microphone_enumeration_does_not_panic() {
        let mics = list_microphones();
        for mic in &mics {
            assert!(!mic.id.is_empty());
            assert!(!mic.name.is_empty());
        }
        let _ = default_microphone();
    }

    #[test]
    fn monotonic_sample_clock_absorbs_os_bursts_and_resyncs_after_suspend() {
        let mut clock = MonotonicSampleClock::new(48_000);
        let t0 = Instant::now();
        let latency = Duration::from_millis(10);
        // 4 bloques de 480 frames (10 ms cada uno) entregados en una sola ráfaga de 0,1 ms.
        let mut stamps = Vec::new();
        for i in 0..4u64 {
            let wall = t0 + Duration::from_micros(i * 30);
            stamps.push(clock.timestamp_for(480, wall, latency));
        }
        for pair in stamps.windows(2) {
            assert_eq!(pair[1].duration_since(pair[0]), Duration::from_millis(10));
        }
        // Un salto de >250 ms (suspensión del sistema) reancla el reloj.
        let after_suspend = t0 + Duration::from_secs(2);
        let resynced = clock.timestamp_for(480, after_suspend, latency);
        assert_eq!(resynced, after_suspend - latency);
    }
}
