//! Captura de micrófono y audio del sistema (loopback) en Linux vía PipeWire/PulseAudio.
//!
//! Carga dinámicamente `libpulse.so.0` y `libpulse-simple.so.0` mediante `dlopen`
//! para evitar dependencias de compilación `bindgen`/`clang` y funcionar de forma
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

const PA_STREAM_RECORD: i32 = 2;
const PA_CONTEXT_READY: i32 = 4;
const PA_CONTEXT_FAILED: i32 = 5;
const PA_CONTEXT_TERMINATED: i32 = 6;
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
enum PaSimple {}

type PaSourceInfoCb = unsafe extern "C" fn(*mut PaContext, *const PaSourceInfo, c_int, *mut c_void);
type PaServerInfoCb = unsafe extern "C" fn(*mut PaContext, *const PaServerInfo, *mut c_void);

struct PulseApi {
    _lib_pulse: *mut c_void,
    _lib_simple: *mut c_void,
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
    simple_new: unsafe extern "C" fn(
        *const c_char,
        *const c_char,
        c_int,
        *const c_char,
        *const c_char,
        *const PaSampleSpec,
        *const c_void,
        *const PaBufferAttr,
        *mut c_int,
    ) -> *mut PaSimple,
    simple_read: unsafe extern "C" fn(*mut PaSimple, *mut c_void, usize, *mut c_int) -> c_int,
    simple_free: unsafe extern "C" fn(*mut PaSimple),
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
        let lib_simple = open_first(&[b"libpulse-simple.so.0\0", b"libpulse-simple.so\0"]);
        if lib_pulse.is_null() || lib_simple.is_null() {
            if !lib_pulse.is_null() {
                // SAFETY: handle abierto por `dlopen` en esta función.
                unsafe { libc::dlclose(lib_pulse) };
            }
            if !lib_simple.is_null() {
                // SAFETY: handle abierto por `dlopen` en esta función.
                unsafe { libc::dlclose(lib_simple) };
            }
            return None;
        }
        // SAFETY: los nombres de símbolos coinciden con la ABI de `libpulse.so.0` y `libpulse-simple.so.0`.
        unsafe {
            Some(PulseApi {
                _lib_pulse: lib_pulse,
                _lib_simple: lib_simple,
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
                simple_new: load_sym(lib_simple, b"pa_simple_new\0")?,
                simple_read: load_sym(lib_simple, b"pa_simple_read\0")?,
                simple_free: load_sym(lib_simple, b"pa_simple_free\0")?,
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
        Self::start_source(resolved, "Microphone", false, on_audio)
    }

    /// Inicia la captura de audio del sistema (loopback del sink predeterminado).
    pub fn start_system_audio(on_audio: AudioCallback) -> Option<Self> {
        let monitor = default_monitor_source()?;
        Self::start_source(monitor, "System Audio", true, on_audio)
    }

    fn start_source(
        source_id: String,
        stream_label: &'static str,
        is_monitor: bool,
        on_audio: AudioCallback,
    ) -> Option<Self> {
        let api = pulse_api()?;
        let dev_cstr = CString::new(source_id.as_str()).ok()?;
        let label_cstr = CString::new(stream_label).ok()?;
        let stop_flag = Arc::new(AtomicBool::new(false));
        let running = Arc::new(AtomicBool::new(false));

        let (ready_tx, ready_rx) = mpsc::sync_channel::<bool>(1);
        let stop_t = stop_flag.clone();
        let running_t = running.clone();
        let source_for_log = source_id.clone();

        let thread = std::thread::Builder::new()
            .name(if is_monitor { "streamo-sysaudio".into() } else { "streamo-mic".into() })
            .spawn(move || {
                set_thread_qos(ThreadQos::UserInteractive);
                let ss = PaSampleSpec {
                    format: PA_SAMPLE_FLOAT32NE,
                    rate: TARGET_RATE,
                    channels: TARGET_CHANNELS,
                };
                let frag_bytes = (BLOCK_FRAMES * usize::from(TARGET_CHANNELS) * size_of::<f32>()) as u32;
                let attr = PaBufferAttr {
                    maxlength: u32::MAX,
                    tlength: u32::MAX,
                    prebuf: u32::MAX,
                    minreq: u32::MAX,
                    fragsize: frag_bytes,
                };
                let mut err: c_int = 0;
                // SAFETY: todas las cadenas terminan en NUL y `ss`/`attr`/`err` son válidos.
                let simple = unsafe {
                    (api.simple_new)(
                        std::ptr::null(),
                        c"Streamo".as_ptr(),
                        PA_STREAM_RECORD,
                        dev_cstr.as_ptr(),
                        label_cstr.as_ptr(),
                        &ss,
                        std::ptr::null(),
                        &attr,
                        &mut err,
                    )
                };
                if simple.is_null() {
                    log::warn!("PulseAudio/PipeWire: no se pudo abrir `{source_for_log}` (err={err})");
                    let _ = ready_tx.send(false);
                    return;
                }
                running_t.store(true, Ordering::Relaxed);
                let _ = ready_tx.send(true);

                let mut buf = [0.0f32; BLOCK_FRAMES * TARGET_CHANNELS as usize];
                let byte_len = size_of_val(&buf);
                while !stop_t.load(Ordering::Relaxed) {
                    let mut read_err: c_int = 0;
                    // SAFETY: `simple` es válido y `buf` tiene exactamente `byte_len` bytes escribibles.
                    let rc = unsafe { (api.simple_read)(simple, buf.as_mut_ptr().cast(), byte_len, &mut read_err) };
                    if rc < 0 {
                        if !stop_t.load(Ordering::Relaxed) {
                            log::warn!("PulseAudio/PipeWire: lectura interrumpida en `{source_for_log}` (err={read_err})");
                        }
                        break;
                    }
                    if stop_t.load(Ordering::Relaxed) {
                        break;
                    }
                    on_audio(&buf, usize::from(TARGET_CHANNELS), TARGET_RATE, Some(Instant::now()));
                }
                running_t.store(false, Ordering::Relaxed);
                // SAFETY: `simple` es válido y se libera exactamente una vez al salir del hilo.
                unsafe { (api.simple_free)(simple) };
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
}
