//! Captura de audio nativa de PipeWire (`libpipewire-0.3.so.0` vía `dlopen`).
//!
//! Soporta:
//! - **Application Audio Capture (PipeWire)**: nodos `Stream/Output/Audio`.
//! - **Audio Input Capture (PipeWire)**: nodos `Audio/Source` y `Audio/Source/Virtual`.
//! - **Audio Output Capture (PipeWire)**: monitor de nodos `Audio/Sink` (`stream.capture.sink=true`).

use crate::audio_sources::AudioSourceDevice;
use crate::linux::audio::{AudioCallback, MonotonicSampleClock};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const PW_VERSION_CORE_EVENTS: u32 = 1;
const PW_VERSION_REGISTRY_EVENTS: u32 = 0;
const PW_VERSION_STREAM_EVENTS: u32 = 2;

const PW_DIRECTION_INPUT: u32 = 0;
const PW_ID_ANY: u32 = u32::MAX;
const PW_STREAM_FLAG_AUTOCONNECT: u32 = 1 << 0;
const PW_STREAM_FLAG_MAP_BUFFERS: u32 = 1 << 2;
const PW_STREAM_FLAG_RT_PROCESS: u32 = 1 << 4;

const PW_STREAM_STATE_ERROR: c_int = -1;
const PW_STREAM_STATE_UNCONNECTED: c_int = 0;
const PW_STREAM_STATE_STREAMING: c_int = 3;

const SPA_TYPE_ID: u32 = 3;
const SPA_TYPE_INT: u32 = 4;
const SPA_TYPE_ARRAY: u32 = 13;
const SPA_TYPE_OBJECT: u32 = 15;
const SPA_TYPE_OBJECT_FORMAT: u32 = 262_147;
const SPA_PARAM_ENUM_FORMAT: u32 = 3;

const SPA_FORMAT_MEDIA_TYPE: u32 = 1;
const SPA_FORMAT_MEDIA_SUBTYPE: u32 = 2;
const SPA_FORMAT_AUDIO_FORMAT: u32 = 65_537;
const SPA_FORMAT_AUDIO_RATE: u32 = 65_539;
const SPA_FORMAT_AUDIO_CHANNELS: u32 = 65_540;
const SPA_FORMAT_AUDIO_POSITION: u32 = 65_541;

const SPA_MEDIA_TYPE_AUDIO: u32 = 1;
const SPA_MEDIA_SUBTYPE_RAW: u32 = 1;
const SPA_AUDIO_FORMAT_F32: u32 = 0x11b; // SPA_AUDIO_FORMAT_F32_LE (interleaved f32, verified <spa/param/audio/raw.h>)
const SPA_AUDIO_CHANNEL_FL: u32 = 3;
const SPA_AUDIO_CHANNEL_FR: u32 = 4;

const TARGET_RATE: u32 = 48_000;
const TARGET_CHANNELS: u32 = 2;

#[repr(C)]
struct SpaChunk {
    offset: u32,
    size: u32,
    stride: i32,
    flags: i32,
}

#[repr(C)]
struct SpaData {
    type_: u32,
    flags: u32,
    fd: i64,
    mapoffset: u32,
    maxsize: u32,
    data: *mut c_void,
    chunk: *mut SpaChunk,
}

#[repr(C)]
struct SpaBuffer {
    n_metas: u32,
    n_datas: u32,
    metas: *mut c_void,
    datas: *mut SpaData,
}

#[repr(C)]
struct PwBuffer {
    buffer: *mut SpaBuffer,
    user_data: *mut c_void,
    size: u64,
    requested: u64,
    time: u64,
}

#[repr(C)]
struct SpaHook {
    opaque: [u8; 48],
}

#[repr(C)]
struct SpaDictItem {
    key: *const c_char,
    value: *const c_char,
}

#[repr(C)]
struct SpaDict {
    flags: u32,
    n_items: u32,
    items: *const SpaDictItem,
}

#[repr(C)]
struct SpaCallbacks {
    funcs: *const c_void,
    data: *mut c_void,
}

#[repr(C)]
struct SpaInterface {
    type_: *const c_char,
    version: u32,
    cb: SpaCallbacks,
}

#[repr(C)]
struct PwProxy {
    iface: SpaInterface,
}

#[repr(C)]
struct PwCoreMethods {
    version: u32,
    add_listener: Option<
        unsafe extern "C" fn(
            object: *mut c_void,
            listener: *mut SpaHook,
            events: *const PwCoreEvents,
            data: *mut c_void,
        ) -> c_int,
    >,
    hello: Option<unsafe extern "C" fn(*mut c_void, u32) -> c_int>,
    sync: Option<unsafe extern "C" fn(*mut c_void, u32, c_int) -> c_int>,
    pong: Option<unsafe extern "C" fn(*mut c_void, u32, c_int) -> c_int>,
    error: Option<unsafe extern "C" fn(*mut c_void, u32, c_int, c_int, *const c_char) -> c_int>,
    get_registry: Option<unsafe extern "C" fn(*mut c_void, u32, usize) -> *mut c_void>,
}

#[repr(C)]
struct PwCoreEvents {
    version: u32,
    info: Option<unsafe extern "C" fn(*mut c_void, *const c_void)>,
    done: Option<unsafe extern "C" fn(*mut c_void, u32, c_int)>,
    ping: Option<unsafe extern "C" fn(*mut c_void, u32, c_int)>,
    error: Option<unsafe extern "C" fn(*mut c_void, u32, c_int, c_int, *const c_char)>,
    remove_id: Option<unsafe extern "C" fn(*mut c_void, u32)>,
    bound_id: Option<unsafe extern "C" fn(*mut c_void, u32, u32)>,
    add_mem: Option<unsafe extern "C" fn(*mut c_void, u32, u32, c_int, u32)>,
    remove_mem: Option<unsafe extern "C" fn(*mut c_void, u32)>,
    bound_props: Option<unsafe extern "C" fn(*mut c_void, u32, u32, *const SpaDict)>,
}

#[repr(C)]
struct PwRegistryMethods {
    version: u32,
    add_listener: Option<
        unsafe extern "C" fn(
            object: *mut c_void,
            listener: *mut SpaHook,
            events: *const PwRegistryEvents,
            data: *mut c_void,
        ) -> c_int,
    >,
}

#[repr(C)]
struct PwRegistryEvents {
    version: u32,
    global: Option<
        unsafe extern "C" fn(
            data: *mut c_void,
            id: u32,
            permissions: u32,
            type_: *const c_char,
            version: u32,
            props: *const SpaDict,
        ),
    >,
    global_remove: Option<unsafe extern "C" fn(data: *mut c_void, id: u32)>,
}

#[repr(C)]
struct PwStreamEvents {
    version: u32,
    destroy: Option<unsafe extern "C" fn(*mut c_void)>,
    state_changed: Option<unsafe extern "C" fn(*mut c_void, c_int, c_int, *const c_char)>,
    control_info: Option<unsafe extern "C" fn(*mut c_void, u32, *const c_void)>,
    io_changed: Option<unsafe extern "C" fn(*mut c_void, u32, *mut c_void, u32)>,
    param_changed: Option<unsafe extern "C" fn(*mut c_void, u32, *const c_void)>,
    add_buffer: Option<unsafe extern "C" fn(*mut c_void, *mut PwBuffer)>,
    remove_buffer: Option<unsafe extern "C" fn(*mut c_void, *mut PwBuffer)>,
    process: Option<unsafe extern "C" fn(*mut c_void)>,
    drained: Option<unsafe extern "C" fn(*mut c_void)>,
    command: Option<unsafe extern "C" fn(*mut c_void, *const c_void)>,
    trigger_done: Option<unsafe extern "C" fn(*mut c_void)>,
}

enum PwMainLoop {}
enum PwThreadLoop {}
enum PwLoop {}
enum PwContext {}
enum PwCore {}
enum PwProperties {}
enum PwStream {}

struct PwAudioLib {
    _handle: *mut c_void,
    pw_init: unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char),
    pw_main_loop_new: unsafe extern "C" fn(*const SpaDict) -> *mut PwMainLoop,
    pw_main_loop_destroy: unsafe extern "C" fn(*mut PwMainLoop),
    pw_main_loop_get_loop: unsafe extern "C" fn(*mut PwMainLoop) -> *mut PwLoop,
    pw_main_loop_run: unsafe extern "C" fn(*mut PwMainLoop) -> c_int,
    pw_main_loop_quit: unsafe extern "C" fn(*mut PwMainLoop) -> c_int,
    pw_loop_enter: Option<unsafe extern "C" fn(*mut PwLoop)>,
    pw_loop_iterate: Option<unsafe extern "C" fn(*mut PwLoop, c_int) -> c_int>,
    pw_loop_leave: Option<unsafe extern "C" fn(*mut PwLoop)>,
    pw_thread_loop_new: unsafe extern "C" fn(*const c_char, *const SpaDict) -> *mut PwThreadLoop,
    pw_thread_loop_destroy: unsafe extern "C" fn(*mut PwThreadLoop),
    pw_thread_loop_get_loop: unsafe extern "C" fn(*mut PwThreadLoop) -> *mut PwLoop,
    pw_thread_loop_start: unsafe extern "C" fn(*mut PwThreadLoop) -> c_int,
    pw_thread_loop_stop: unsafe extern "C" fn(*mut PwThreadLoop),
    pw_thread_loop_lock: unsafe extern "C" fn(*mut PwThreadLoop),
    pw_thread_loop_unlock: unsafe extern "C" fn(*mut PwThreadLoop),
    pw_context_new: unsafe extern "C" fn(*mut PwLoop, *mut PwProperties, usize) -> *mut PwContext,
    pw_context_destroy: unsafe extern "C" fn(*mut PwContext),
    pw_context_connect: unsafe extern "C" fn(*mut PwContext, *mut PwProperties, usize) -> *mut PwCore,
    pw_core_disconnect: unsafe extern "C" fn(*mut PwCore) -> c_int,
    pw_proxy_destroy: unsafe extern "C" fn(*mut c_void),
    pw_properties_new: unsafe extern "C" fn(*const c_char, ...) -> *mut PwProperties,
    pw_properties_set: unsafe extern "C" fn(*mut PwProperties, *const c_char, *const c_char) -> c_int,
    pw_stream_new: unsafe extern "C" fn(*mut PwCore, *const c_char, *mut PwProperties) -> *mut PwStream,
    pw_stream_add_listener:
        unsafe extern "C" fn(*mut PwStream, *mut SpaHook, *const PwStreamEvents, *mut c_void),
    pw_stream_connect: unsafe extern "C" fn(*mut PwStream, u32, u32, u32, *mut *const c_void, u32) -> c_int,
    pw_stream_disconnect: unsafe extern "C" fn(*mut PwStream) -> c_int,
    pw_stream_destroy: unsafe extern "C" fn(*mut PwStream),
    pw_stream_dequeue_buffer: unsafe extern "C" fn(*mut PwStream) -> *mut PwBuffer,
    pw_stream_queue_buffer: unsafe extern "C" fn(*mut PwStream, *mut PwBuffer) -> c_int,
}

// SAFETY: `PwAudioLib` sólo almacena punteros a símbolos de `libpipewire-0.3.so.0`
// cargados con `dlopen` (nunca descargados).
unsafe impl Send for PwAudioLib {}
// SAFETY: ver arriba.
unsafe impl Sync for PwAudioLib {}

unsafe fn load_sym<T>(handle: *mut c_void, name: &'static [u8]) -> Option<T> {
    // SAFETY: `handle` es un handle válido de `dlopen` y `name` termina en `\0`.
    let sym = unsafe { libc::dlsym(handle, name.as_ptr().cast()) };
    if sym.is_null() {
        return None;
    }
    // SAFETY: el llamador garantiza que `T` coincide con la firma C del símbolo.
    Some(unsafe { std::mem::transmute_copy(&sym) })
}

fn pw_audio_lib() -> Option<&'static PwAudioLib> {
    static LIB: OnceLock<Option<PwAudioLib>> = OnceLock::new();
    LIB.get_or_init(|| {
        let mut handle = std::ptr::null_mut();
        for &name in &[b"libpipewire-0.3.so.0\0".as_slice(), b"libpipewire-0.3.so\0".as_slice()] {
            // SAFETY: `name` termina en NUL y flags válidos.
            handle = unsafe { libc::dlopen(name.as_ptr().cast(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            if !handle.is_null() {
                break;
            }
        }
        if handle.is_null() {
            return None;
        }
        // SAFETY: los nombres coinciden con la ABI pública de `libpipewire-0.3`.
        let lib = unsafe {
            PwAudioLib {
                _handle: handle,
                pw_init: load_sym(handle, b"pw_init\0")?,
                pw_main_loop_new: load_sym(handle, b"pw_main_loop_new\0")?,
                pw_main_loop_destroy: load_sym(handle, b"pw_main_loop_destroy\0")?,
                pw_main_loop_get_loop: load_sym(handle, b"pw_main_loop_get_loop\0")?,
                pw_main_loop_run: load_sym(handle, b"pw_main_loop_run\0")?,
                pw_main_loop_quit: load_sym(handle, b"pw_main_loop_quit\0")?,
                pw_loop_enter: load_sym(handle, b"pw_loop_enter\0"),
                pw_loop_iterate: load_sym(handle, b"pw_loop_iterate\0"),
                pw_loop_leave: load_sym(handle, b"pw_loop_leave\0"),
                pw_thread_loop_new: load_sym(handle, b"pw_thread_loop_new\0")?,
                pw_thread_loop_destroy: load_sym(handle, b"pw_thread_loop_destroy\0")?,
                pw_thread_loop_get_loop: load_sym(handle, b"pw_thread_loop_get_loop\0")?,
                pw_thread_loop_start: load_sym(handle, b"pw_thread_loop_start\0")?,
                pw_thread_loop_stop: load_sym(handle, b"pw_thread_loop_stop\0")?,
                pw_thread_loop_lock: load_sym(handle, b"pw_thread_loop_lock\0")?,
                pw_thread_loop_unlock: load_sym(handle, b"pw_thread_loop_unlock\0")?,
                pw_context_new: load_sym(handle, b"pw_context_new\0")?,
                pw_context_destroy: load_sym(handle, b"pw_context_destroy\0")?,
                pw_context_connect: load_sym(handle, b"pw_context_connect\0")?,
                pw_core_disconnect: load_sym(handle, b"pw_core_disconnect\0")?,
                pw_proxy_destroy: load_sym(handle, b"pw_proxy_destroy\0")?,
                pw_properties_new: load_sym(handle, b"pw_properties_new\0")?,
                pw_properties_set: load_sym(handle, b"pw_properties_set\0")?,
                pw_stream_new: load_sym(handle, b"pw_stream_new\0")?,
                pw_stream_add_listener: load_sym(handle, b"pw_stream_add_listener\0")?,
                pw_stream_connect: load_sym(handle, b"pw_stream_connect\0")?,
                pw_stream_disconnect: load_sym(handle, b"pw_stream_disconnect\0")?,
                pw_stream_destroy: load_sym(handle, b"pw_stream_destroy\0")?,
                pw_stream_dequeue_buffer: load_sym(handle, b"pw_stream_dequeue_buffer\0")?,
                pw_stream_queue_buffer: load_sym(handle, b"pw_stream_queue_buffer\0")?,
            }
        };
        // SAFETY: `pw_init(NULL, NULL)` es seguro e idempotente en PipeWire 0.3.
        unsafe { (lib.pw_init)(std::ptr::null_mut(), std::ptr::null_mut()) };
        Some(lib)
    })
    .as_ref()
}

/// Tipo de captura de audio PipeWire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PwAudioKind {
    App,
    Input,
    Output,
}

unsafe fn dict_lookup(props: *const SpaDict, target: &str) -> Option<String> {
    if props.is_null() {
        return None;
    }
    // SAFETY: `props` es válido durante el callback `global` de PipeWire.
    let dict = unsafe { &*props };
    if dict.items.is_null() || dict.n_items == 0 {
        return None;
    }
    // SAFETY: `items` apunta a `n_items` elementos contiguos de `SpaDictItem`.
    let items = unsafe { std::slice::from_raw_parts(dict.items, dict.n_items as usize) };
    for item in items {
        if item.key.is_null() || item.value.is_null() {
            continue;
        }
        // SAFETY: cadenas C válidas entregadas por PipeWire.
        let Ok(key) = unsafe { CStr::from_ptr(item.key) }.to_str() else {
            continue;
        };
        if key == target {
            // SAFETY: ver arriba.
            let val = unsafe { CStr::from_ptr(item.value) }.to_string_lossy().trim().to_string();
            return (!val.is_empty()).then_some(val);
        }
    }
    None
}

struct EnumCtx {
    lib: &'static PwAudioLib,
    main_loop: *mut PwMainLoop,
    kind: PwAudioKind,
    sync_seq: c_int,
    done: bool,
    devices: Vec<AudioSourceDevice>,
    clients: Vec<AudioSourceDevice>,
}

fn is_ignored_app(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower.is_empty()
        || lower.contains("streamo")
        || matches!(
            lower.as_str(),
            "pipewire"
                | "pipewire-pulse"
                | "wireplumber"
                | "xdg-desktop-portal"
                | "xdg-desktop-portal-kde"
                | "xdg-desktop-portal-gtk"
                | "xdg-desktop-portal-gnome"
                | "kwin_wayland"
                | "kwin_x11"
                | "plasmashell"
                | "plasma-pa"
                | "kded6"
                | "kded5"
                | "pulseaudio"
                | "pactl"
                | "pw-dump"
                | "wpctl"
                | "mute"
        )
}

unsafe extern "C" fn on_registry_global(
    data: *mut c_void,
    id: u32,
    _permissions: u32,
    type_: *const c_char,
    _version: u32,
    props: *const SpaDict,
) {
    crate::from_system(|| {
    if data.is_null() || type_.is_null() || props.is_null() {
        return;
    }
    // SAFETY: `type_` es una cadena C válida entregada por PipeWire.
    let Ok(obj_type) = unsafe { CStr::from_ptr(type_) }.to_str() else {
        return;
    };
    // SAFETY: `data` es `&mut EnumCtx` válido mientras corre `pw_main_loop_run`.
    let ctx = unsafe { &mut *data.cast::<EnumCtx>() };

    // En modo App, también recolectamos `PipeWire:Interface:Client` para mostrar aplicaciones
    // conectadas aunque no estén reproduciendo sonido en este instante.
    if obj_type == "PipeWire:Interface:Client" && ctx.kind == PwAudioKind::App {
        // SAFETY: `props` es válido en este callback.
        let app_name = unsafe { dict_lookup(props, "application.name") };
        // SAFETY: `props` es válido en este callback.
        let app_bin = unsafe { dict_lookup(props, "application.process.binary") };
        let Some(label) = app_name.or(app_bin) else { return };
        if is_ignored_app(&label) {
            return;
        }
        if !ctx.clients.iter().any(|c| c.id.eq_ignore_ascii_case(&label)) {
            ctx.clients.push(AudioSourceDevice {
                id: label.clone(),
                name: format!("{label} (App)"),
                detail: "PipeWire Client".into(),
            });
        }
        return;
    }

    if obj_type != "PipeWire:Interface:Node" {
        return;
    }
    // SAFETY: `props` es un `SpaDict` válido en este callback.
    let media_class = unsafe { dict_lookup(props, "media.class") }.unwrap_or_default();
    let matches = match ctx.kind {
        PwAudioKind::App => media_class == "Stream/Output/Audio",
        PwAudioKind::Input => media_class == "Audio/Source" || media_class == "Audio/Source/Virtual",
        PwAudioKind::Output => media_class == "Audio/Sink",
    };
    if !matches {
        return;
    }
    // SAFETY: `props` es válido en este callback.
    let node_name = unsafe { dict_lookup(props, "node.name") }.unwrap_or_else(|| id.to_string());
    // SAFETY: `props` es válido en este callback.
    let object_serial = unsafe { dict_lookup(props, "object.serial") }.unwrap_or_else(|| id.to_string());
    // SAFETY: `props` es válido en este callback.
    let node_desc = unsafe { dict_lookup(props, "node.description") };
    // SAFETY: `props` es válido en este callback.
    let app_name = unsafe { dict_lookup(props, "application.name") };
    // SAFETY: `props` es válido en este callback.
    let media_name = unsafe { dict_lookup(props, "media.name") };
    // SAFETY: `props` es válido en este callback.
    let app_bin = unsafe { dict_lookup(props, "application.process.binary") };

    // Ignorar nuestros propios streams de captura de Streamo.
    if app_name.as_deref().is_some_and(is_ignored_app)
        || node_name.to_ascii_lowercase().contains("streamo")
    {
        return;
    }

    match ctx.kind {
        PwAudioKind::App => {
            let app = app_name
                .clone()
                .or(node_desc.clone())
                .or(app_bin.clone())
                .unwrap_or_else(|| node_name.clone());
            let det = media_name.clone().unwrap_or_else(|| node_name.clone());
            let display = match media_name.as_deref() {
                Some(m) if !m.is_empty() && !m.eq_ignore_ascii_case(&app) => format!("{app} — {m}"),
                _ => app,
            };
            // Usamos `object.serial` como `target.object` exacto del nodo PipeWire para distinguir
            // múltiples pestañas/streams de la misma aplicación.
            if !ctx.devices.iter().any(|d| d.id == object_serial) {
                ctx.devices.push(AudioSourceDevice { id: object_serial, name: display, detail: det });
            }
        }
        PwAudioKind::Input | PwAudioKind::Output => {
            let label = node_desc.unwrap_or_else(|| node_name.clone());
            if !ctx.devices.iter().any(|d| d.id == node_name) {
                ctx.devices.push(AudioSourceDevice { id: node_name, name: label, detail: media_class });
            }
        }
    }
    });
}

unsafe extern "C" fn on_core_done(data: *mut c_void, _id: u32, seq: c_int) {
    crate::from_system(|| {
        if data.is_null() {
            return;
        }
        // SAFETY: `data` es `&mut EnumCtx` válido durante el bucle de enumeración.
        let ctx = unsafe { &mut *data.cast::<EnumCtx>() };
        if seq == ctx.sync_seq {
            ctx.done = true;
            // SAFETY: `main_loop` es válido en el hilo del main loop.
            unsafe { (ctx.lib.pw_main_loop_quit)(ctx.main_loop) };
        }
    });
}

unsafe extern "C" fn on_core_error(
    data: *mut c_void,
    _id: u32,
    _seq: c_int,
    res: c_int,
    message: *const c_char,
) {
    crate::from_system(|| {
        if data.is_null() {
            return;
        }
        if !message.is_null() {
            // SAFETY: `message` es una cadena C válida entregada por PipeWire.
            let msg = unsafe { CStr::from_ptr(message) }.to_string_lossy();
            log::debug!("PipeWire core error durante enumeración ({res}): {msg}");
        }
        // SAFETY: `data` es `&mut EnumCtx` válido durante el bucle de enumeración.
        let ctx = unsafe { &mut *data.cast::<EnumCtx>() };
        ctx.done = true;
        // SAFETY: `main_loop` es válido en el hilo del main loop.
        unsafe { (ctx.lib.pw_main_loop_quit)(ctx.main_loop) };
    });
}

/// Enumera los nodos de audio PipeWire según `kind` (`App`, `Input`, `Output`).
pub(crate) fn list_pw_audio_nodes(kind: PwAudioKind) -> Vec<AudioSourceDevice> {
    let Some(lib) = pw_audio_lib() else {
        return Vec::new();
    };
    // SAFETY: `pw_main_loop_new(NULL)` crea un main loop local a esta llamada.
    let ml = unsafe { (lib.pw_main_loop_new)(std::ptr::null()) };
    if ml.is_null() {
        return Vec::new();
    }
    // SAFETY: `ml` es válido.
    let lp = unsafe { (lib.pw_main_loop_get_loop)(ml) };
    // SAFETY: `lp` es válido.
    let context = unsafe { (lib.pw_context_new)(lp, std::ptr::null_mut(), 0) };
    if context.is_null() {
        // SAFETY: limpieza en ruta de error.
        unsafe { (lib.pw_main_loop_destroy)(ml) };
        return Vec::new();
    }
    // SAFETY: `context` es válido.
    let core = unsafe { (lib.pw_context_connect)(context, std::ptr::null_mut(), 0) };
    if core.is_null() {
        // SAFETY: limpieza en ruta de error.
        unsafe {
            (lib.pw_context_destroy)(context);
            (lib.pw_main_loop_destroy)(ml);
        }
        return Vec::new();
    }

    let mut enum_ctx = EnumCtx {
        lib,
        main_loop: ml,
        kind,
        sync_seq: -1,
        done: false,
        devices: Vec::new(),
        clients: Vec::new(),
    };

    // SAFETY: `core` es un `pw_proxy` válido con `PwCoreMethods` en `iface.cb.funcs`.
    let core_proxy = core.cast::<PwProxy>();
    // SAFETY: lectura de la tabla de métodos del core de PipeWire.
    let core_methods = unsafe { (*core_proxy).iface.cb.funcs.cast::<PwCoreMethods>() };
    // SAFETY: `core_methods` pertenece a `core`.
    let registry = unsafe {
        (*core_methods)
            .get_registry
            .map(|f| f((*core_proxy).iface.cb.data, 3, 0))
            .unwrap_or(std::ptr::null_mut())
    };
    if registry.is_null() {
        // SAFETY: limpieza en ruta de error.
        unsafe {
            (lib.pw_core_disconnect)(core);
            (lib.pw_context_destroy)(context);
            (lib.pw_main_loop_destroy)(ml);
        }
        return Vec::new();
    }

    let mut reg_hook = SpaHook { opaque: [0u8; 48] };
    let reg_events = PwRegistryEvents {
        version: PW_VERSION_REGISTRY_EVENTS,
        global: Some(on_registry_global),
        global_remove: None,
    };
    let mut core_hook = SpaHook { opaque: [0u8; 48] };
    let core_events = PwCoreEvents {
        version: PW_VERSION_CORE_EVENTS,
        info: None,
        done: Some(on_core_done),
        ping: None,
        error: Some(on_core_error),
        remove_id: None,
        bound_id: None,
        add_mem: None,
        remove_mem: None,
        bound_props: None,
    };

    let reg_proxy = registry.cast::<PwProxy>();
    // SAFETY: `reg_proxy` es el registro válido devuelto por `get_registry`.
    let reg_methods = unsafe { (*reg_proxy).iface.cb.funcs.cast::<PwRegistryMethods>() };
    // SAFETY: `reg_hook`, `reg_events` y `enum_ctx` viven más que el bucle de enumeración.
    unsafe {
        if let Some(add_reg) = (*reg_methods).add_listener {
            add_reg((*reg_proxy).iface.cb.data, &mut reg_hook, &reg_events, (&raw mut enum_ctx).cast());
        }
        if let Some(add_core) = (*core_methods).add_listener {
            add_core((*core_proxy).iface.cb.data, &mut core_hook, &core_events, (&raw mut enum_ctx).cast());
        }
        if let Some(sync_fn) = (*core_methods).sync {
            enum_ctx.sync_seq = sync_fn((*core_proxy).iface.cb.data, 0, 0);
        }
    }

    if enum_ctx.sync_seq >= 0 {
        if let (Some(enter), Some(iterate), Some(leave)) =
            (lib.pw_loop_enter, lib.pw_loop_iterate, lib.pw_loop_leave)
            && !lp.is_null()
        {
            let deadline = Instant::now() + Duration::from_secs(2);
            // SAFETY: `lp` es el `pw_loop` válido del main loop local en este hilo.
            unsafe { enter(lp) };
            while !enum_ctx.done && Instant::now() < deadline {
                // SAFETY: iteración acotada (50 ms) mientras `enum_ctx` y los hooks siguen vivos.
                let res = unsafe { iterate(lp, 50) };
                if res < 0 && res != -libc::EINTR {
                    break;
                }
            }
            // SAFETY: empareja `pw_loop_enter(lp)` en el mismo hilo.
            unsafe { leave(lp) };
        } else {
            // SAFETY: respaldo si `libpipewire` no exporta `pw_loop_iterate`.
            unsafe { (lib.pw_main_loop_run)(ml) };
        }
    }

    // SAFETY: liberamos proxy de registro, core, contexto y main loop en orden inverso.
    unsafe {
        (lib.pw_proxy_destroy)(registry);
        (lib.pw_core_disconnect)(core);
        (lib.pw_context_destroy)(context);
        (lib.pw_main_loop_destroy)(ml);
    }

    enum_ctx.devices.sort_by_key(|a| a.name.to_lowercase());
    match kind {
        PwAudioKind::App => {
            // Si una misma aplicación tiene varios streams activos (p. ej. varias pestañas de Zen/Firefox),
            // añadimos el serial para distinguirlos en el desplegable.
            let mut name_counts: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
            for d in &enum_ctx.devices {
                *name_counts.entry(d.name.clone()).or_insert(0) += 1;
            }
            for d in &mut enum_ctx.devices {
                if name_counts.get(&d.name).copied().unwrap_or(0) > 1 {
                    d.name = format!("{} (#{})", d.name, d.id);
                }
            }
            enum_ctx.clients.sort_by_key(|a| a.name.to_lowercase());
            for c in enum_ctx.clients {
                if !enum_ctx.devices.iter().any(|d| d.name.eq_ignore_ascii_case(&c.id)) {
                    enum_ctx.devices.push(c);
                }
            }
        }
        PwAudioKind::Input => {
            enum_ctx.devices.insert(
                0,
                AudioSourceDevice {
                    id: "default".into(),
                    name: "Default PipeWire Input".into(),
                    detail: "default".into(),
                },
            );
        }
        PwAudioKind::Output => {
            enum_ctx.devices.insert(
                0,
                AudioSourceDevice {
                    id: "default".into(),
                    name: "Default PipeWire Output".into(),
                    detail: "default".into(),
                },
            );
        }
    }
    enum_ctx.devices
}

/// Construye un SPA pod de formato de audio F32 intercalado (48 kHz estéreo).
fn build_audio_format_pod() -> Vec<u8> {
    let mut buf: Vec<u8> = Vec::with_capacity(160);
    let push_u32 = |b: &mut Vec<u8>, v: u32| b.extend_from_slice(&v.to_ne_bytes());
    let align8 = |b: &mut Vec<u8>| {
        while !b.len().is_multiple_of(8) {
            b.push(0);
        }
    };
    let push_prop_id = |b: &mut Vec<u8>, key: u32, id_val: u32| {
        push_u32(b, key);
        push_u32(b, 0);
        push_u32(b, 4);
        push_u32(b, SPA_TYPE_ID);
        push_u32(b, id_val);
        align8(b);
    };
    let push_prop_int = |b: &mut Vec<u8>, key: u32, int_val: i32| {
        push_u32(b, key);
        push_u32(b, 0);
        push_u32(b, 4);
        push_u32(b, SPA_TYPE_INT);
        push_u32(b, int_val as u32);
        align8(b);
    };

    push_u32(&mut buf, 0); // tamaño del objeto (se rellena al final)
    push_u32(&mut buf, SPA_TYPE_OBJECT);
    push_u32(&mut buf, SPA_TYPE_OBJECT_FORMAT);
    push_u32(&mut buf, SPA_PARAM_ENUM_FORMAT);

    push_prop_id(&mut buf, SPA_FORMAT_MEDIA_TYPE, SPA_MEDIA_TYPE_AUDIO);
    push_prop_id(&mut buf, SPA_FORMAT_MEDIA_SUBTYPE, SPA_MEDIA_SUBTYPE_RAW);
    push_prop_id(&mut buf, SPA_FORMAT_AUDIO_FORMAT, SPA_AUDIO_FORMAT_F32);
    push_prop_int(&mut buf, SPA_FORMAT_AUDIO_RATE, TARGET_RATE as i32);
    push_prop_int(&mut buf, SPA_FORMAT_AUDIO_CHANNELS, TARGET_CHANNELS as i32);
    // Mapa explícito `[FL, FR]` para que `channelmix` de PipeWire duplique fuentes MONO a ambos oídos.
    push_u32(&mut buf, SPA_FORMAT_AUDIO_POSITION);
    push_u32(&mut buf, 0);
    push_u32(&mut buf, 8 + 2 * 4); // sizeof(spa_pod_array_body) + 2 * sizeof(u32)
    push_u32(&mut buf, SPA_TYPE_ARRAY);
    push_u32(&mut buf, 4); // child.size
    push_u32(&mut buf, SPA_TYPE_ID); // child.type
    push_u32(&mut buf, SPA_AUDIO_CHANNEL_FL);
    push_u32(&mut buf, SPA_AUDIO_CHANNEL_FR);
    align8(&mut buf);

    let body_size = (buf.len() - 8) as u32;
    buf[0..4].copy_from_slice(&body_size.to_ne_bytes());
    buf
}

struct PwAudioState {
    lib: &'static PwAudioLib,
    stream: *mut PwStream,
    callback: AudioCallback,
    clock: MonotonicSampleClock,
    scratch: Vec<f32>,
    state: Arc<AtomicI32>,
    running: Arc<AtomicBool>,
}

// SAFETY: `PwAudioState` sólo se accede desde los callbacks del `pw_thread_loop`.
unsafe impl Send for PwAudioState {}

unsafe extern "C" fn on_audio_state_changed(
    data: *mut c_void,
    _old: c_int,
    new_state: c_int,
    error: *const c_char,
) {
    crate::from_system(|| {
        if data.is_null() {
            return;
        }
        // SAFETY: `data` es el puntero al `Box<PwAudioState>` vivo mientras existe el stream.
        let st = unsafe { &mut *data.cast::<PwAudioState>() };
        st.state.store(new_state, Ordering::Release);
        st.running.store(new_state == PW_STREAM_STATE_STREAMING, Ordering::Release);
        if new_state == PW_STREAM_STATE_ERROR && !error.is_null() {
            // SAFETY: `error` es una cadena C válida entregada por PipeWire.
            let msg = unsafe { CStr::from_ptr(error) }.to_string_lossy();
            log::warn!("PipeWire audio stream error: {msg}");
        }
    });
}

unsafe extern "C" fn on_audio_process(data: *mut c_void) {
    crate::from_system(|| {
    if data.is_null() {
        return;
    }
    // SAFETY: `data` es el puntero a `PwAudioState` en el hilo del `pw_thread_loop`.
    let st = unsafe { &mut *data.cast::<PwAudioState>() };
    if st.stream.is_null() {
        return;
    }
    // SAFETY: `st.stream` es un stream PipeWire válido en el hilo del loop.
    let pw_buf = unsafe { (st.lib.pw_stream_dequeue_buffer)(st.stream) };
    if pw_buf.is_null() {
        return;
    }
    // SAFETY: `pw_buf` fue devuelto por `pw_stream_dequeue_buffer`.
    let spa_buf = unsafe { (*pw_buf).buffer };
    if !spa_buf.is_null() {
        // SAFETY: `spa_buf` pertenece a `pw_buf`.
        let n_datas = unsafe { (*spa_buf).n_datas };
        // SAFETY: ver arriba.
        let datas = unsafe { (*spa_buf).datas };
        if n_datas > 0 && !datas.is_null() {
            // SAFETY: índice 0 < n_datas.
            let d0 = unsafe { &*datas };
            if !d0.data.is_null() && !d0.chunk.is_null() {
                // SAFETY: `d0.chunk` pertenece a `d0`.
                let chunk = unsafe { &*d0.chunk };
                let offset = chunk.offset as usize;
                let size = chunk.size as usize;
                let max = d0.maxsize as usize;
                if size >= 8 && offset.saturating_add(size) <= max {
                    let n_floats = size / std::mem::size_of::<f32>();
                    let n_frames = n_floats / TARGET_CHANNELS as usize;
                    if n_frames > 0 {
                        // SAFETY: `offset + n_floats * 4 <= maxsize` y `d0.data` es memoria mapeada válida.
                        let raw_ptr = unsafe { d0.data.cast::<u8>().add(offset) };
                        let total_samples = n_frames * TARGET_CHANNELS as usize;
                        st.scratch.clear();
                        if st.scratch.capacity() < total_samples {
                            st.scratch.reserve(total_samples - st.scratch.len());
                        }
                        // SAFETY: copia segura sin requisito de alineación de `raw_ptr`.
                        let bytes = unsafe { std::slice::from_raw_parts(raw_ptr, total_samples * 4) };
                        for &chunk4 in bytes.as_chunks::<4>().0 {
                            st.scratch.push(f32::from_ne_bytes(chunk4));
                        }
                        let ts = st.clock.timestamp_for(n_frames, Instant::now(), Duration::from_millis(10));
                        (st.callback)(&st.scratch, TARGET_CHANNELS as usize, TARGET_RATE, Some(ts));
                    }
                }
            }
        }
    }
    // SAFETY: devolvemos siempre el buffer a PipeWire.
    unsafe { (st.lib.pw_stream_queue_buffer)(st.stream, pw_buf) };
    });
}

/// Runtime compartido (`pw_thread_loop` + `pw_context` + `pw_core`) para todas las fuentes de
/// audio PipeWire activas: evita duplicar hilos `"streamo-pw-aud"` / `data-loop` y conexiones al
/// daemon cuando hay varias fuentes PipeWire en escena.
struct SharedPwAudioRuntime {
    lib: &'static PwAudioLib,
    thread_loop: *mut PwThreadLoop,
    context: *mut PwContext,
    core: *mut PwCore,
}

// SAFETY: Todos los accesos a `core`/`stream` se serializan bajo `pw_thread_loop_lock` y la
// destrucción ocurre en `Drop` una vez destruidos todos los streams asociados.
unsafe impl Send for SharedPwAudioRuntime {}
// SAFETY: ver arriba.
unsafe impl Sync for SharedPwAudioRuntime {}

impl SharedPwAudioRuntime {
    fn acquire(lib: &'static PwAudioLib) -> Option<Arc<Self>> {
        static SHARED: OnceLock<std::sync::Mutex<std::sync::Weak<SharedPwAudioRuntime>>> = OnceLock::new();
        let store = SHARED.get_or_init(|| std::sync::Mutex::new(std::sync::Weak::new()));
        let mut guard = store.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.upgrade() {
            return Some(existing);
        }
        let loop_name = CString::new("streamo-pw-aud").ok()?;
        // SAFETY: `loop_name` es una cadena C válida.
        let thread_loop = unsafe { (lib.pw_thread_loop_new)(loop_name.as_ptr(), std::ptr::null()) };
        if thread_loop.is_null() {
            return None;
        }
        // SAFETY: `thread_loop` es válido.
        let pw_loop = unsafe { (lib.pw_thread_loop_get_loop)(thread_loop) };
        // SAFETY: `pw_loop` pertenece a `thread_loop`.
        let context = unsafe { (lib.pw_context_new)(pw_loop, std::ptr::null_mut(), 0) };
        if context.is_null() {
            // SAFETY: limpieza en ruta de error.
            unsafe { (lib.pw_thread_loop_destroy)(thread_loop) };
            return None;
        }
        // SAFETY: `context` es válido.
        let core = unsafe { (lib.pw_context_connect)(context, std::ptr::null_mut(), 0) };
        if core.is_null() {
            // SAFETY: limpieza en ruta de error.
            unsafe {
                (lib.pw_context_destroy)(context);
                (lib.pw_thread_loop_destroy)(thread_loop);
            }
            return None;
        }
        // SAFETY: arranca el hilo único compartido de PipeWire audio.
        if unsafe { (lib.pw_thread_loop_start)(thread_loop) } < 0 {
            // SAFETY: limpieza en ruta de error.
            unsafe {
                (lib.pw_core_disconnect)(core);
                (lib.pw_context_destroy)(context);
                (lib.pw_thread_loop_destroy)(thread_loop);
            }
            return None;
        }
        let runtime = Arc::new(Self { lib, thread_loop, context, core });
        *guard = Arc::downgrade(&runtime);
        Some(runtime)
    }
}

impl Drop for SharedPwAudioRuntime {
    fn drop(&mut self) {
        // SAFETY: todos los `PipeWireAudioStream` que usaban `self.core` ya destruyeron sus
        // `pw_stream` antes de soltar su `Arc<SharedPwAudioRuntime>`.
        unsafe {
            (self.lib.pw_thread_loop_stop)(self.thread_loop);
            let _ = (self.lib.pw_core_disconnect)(self.core);
            (self.lib.pw_context_destroy)(self.context);
            (self.lib.pw_thread_loop_destroy)(self.thread_loop);
        }
    }
}

/// Stream activo de captura de audio nativo de PipeWire.
pub(crate) struct PipeWireAudioStream {
    runtime: Arc<SharedPwAudioRuntime>,
    stream: *mut PwStream,
    _hook: Box<SpaHook>,
    _events: Box<PwStreamEvents>,
    state_ptr: *mut PwAudioState,
    running: Arc<AtomicBool>,
    stopped: AtomicBool,
}

// SAFETY: `PipeWireAudioStream` sincroniza su creación y parada con `pw_thread_loop_lock`.
unsafe impl Send for PipeWireAudioStream {}
// SAFETY: ver arriba.
unsafe impl Sync for PipeWireAudioStream {}

impl PipeWireAudioStream {
    pub(crate) fn start(kind: PwAudioKind, target_id: &str, callback: AudioCallback) -> Option<Self> {
        let lib = pw_audio_lib()?;
        let runtime = SharedPwAudioRuntime::acquire(lib)?;
        let stream_name = match kind {
            PwAudioKind::App => c"Streamo App Audio",
            PwAudioKind::Input => c"Streamo PipeWire Input",
            PwAudioKind::Output => c"Streamo PipeWire Output",
        };
        // SAFETY: `pw_properties_new` variadic terminado en NULL.
        let props = unsafe {
            (lib.pw_properties_new)(
                c"media.type".as_ptr(),
                c"Audio".as_ptr(),
                c"media.category".as_ptr(),
                c"Capture".as_ptr(),
                c"media.role".as_ptr(),
                c"Production".as_ptr(),
                c"application.name".as_ptr(),
                c"Streamo".as_ptr(),
                c"audio.channels".as_ptr(),
                c"2".as_ptr(),
                c"audio.position".as_ptr(),
                c"FL,FR".as_ptr(),
                std::ptr::null::<c_char>(),
            )
        };
        if props.is_null() {
            return None;
        }
        if matches!(kind, PwAudioKind::Output | PwAudioKind::App) {
            // SAFETY: `props` es válido.
            unsafe {
                (lib.pw_properties_set)(props, c"stream.capture.sink".as_ptr(), c"true".as_ptr());
            }
        }
        let trimmed = target_id.trim();
        if !trimmed.is_empty()
            && !trimmed.eq_ignore_ascii_case("default")
            && let Ok(target_c) = CString::new(trimmed)
        {
            // SAFETY: `props` y `target_c` son válidos.
            unsafe {
                (lib.pw_properties_set)(props, c"target.object".as_ptr(), target_c.as_ptr());
            }
        }

        let running = Arc::new(AtomicBool::new(false));
        let state_code = Arc::new(AtomicI32::new(PW_STREAM_STATE_UNCONNECTED));
        let state = Box::new(PwAudioState {
            lib,
            stream: std::ptr::null_mut(),
            callback,
            clock: MonotonicSampleClock::new(TARGET_RATE),
            scratch: Vec::with_capacity(2048),
            state: state_code.clone(),
            running: running.clone(),
        });
        let state_ptr = Box::into_raw(state);

        let mut hook = Box::new(SpaHook { opaque: [0u8; 48] });
        let events = Box::new(PwStreamEvents {
            version: PW_VERSION_STREAM_EVENTS,
            destroy: None,
            state_changed: Some(on_audio_state_changed),
            control_info: None,
            io_changed: None,
            param_changed: None,
            add_buffer: None,
            remove_buffer: None,
            process: Some(on_audio_process),
            drained: None,
            command: None,
            trigger_done: None,
        });

        let pod = build_audio_format_pod();
        let mut params: [*const c_void; 1] = [pod.as_ptr().cast()];
        let flags = PW_STREAM_FLAG_AUTOCONNECT | PW_STREAM_FLAG_MAP_BUFFERS | PW_STREAM_FLAG_RT_PROCESS;

        // SAFETY: serializamos la creación, registro de listeners y conexión bajo `pw_thread_loop_lock`.
        let stream = unsafe {
            (lib.pw_thread_loop_lock)(runtime.thread_loop);
            let stream = (lib.pw_stream_new)(runtime.core, stream_name.as_ptr(), props);
            if stream.is_null() {
                (lib.pw_thread_loop_unlock)(runtime.thread_loop);
                drop(Box::from_raw(state_ptr));
                return None;
            }
            (*state_ptr).stream = stream;
            (lib.pw_stream_add_listener)(stream, &mut *hook, &*events, state_ptr.cast());
            let rc = (lib.pw_stream_connect)(stream, PW_DIRECTION_INPUT, PW_ID_ANY, flags, params.as_mut_ptr(), 1);
            if rc < 0 {
                log::warn!("PipeWire audio: pw_stream_connect falló (rc={rc})");
                (lib.pw_stream_destroy)(stream);
                (lib.pw_thread_loop_unlock)(runtime.thread_loop);
                drop(Box::from_raw(state_ptr));
                return None;
            }
            (lib.pw_thread_loop_unlock)(runtime.thread_loop);
            stream
        };

        // Esperamos brevemente a que conecte o reporte error.
        let deadline = Instant::now() + Duration::from_millis(800);
        while Instant::now() < deadline {
            let s = state_code.load(Ordering::Acquire);
            if s == PW_STREAM_STATE_STREAMING {
                break;
            }
            if s == PW_STREAM_STATE_ERROR {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }

        Some(Self {
            runtime,
            stream,
            _hook: hook,
            _events: events,
            state_ptr,
            running,
            stopped: AtomicBool::new(false),
        })
    }

    pub(crate) fn is_running(&self) -> bool {
        !self.stopped.load(Ordering::Relaxed) && self.running.load(Ordering::Acquire)
    }

    pub(crate) fn stop(&self) {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        // SAFETY: desconectamos y destruimos el stream bajo `pw_thread_loop_lock` antes de
        // liberar `state_ptr`; el runtime compartido sólo se detiene al soltar el último `Arc`.
        unsafe {
            (self.runtime.lib.pw_thread_loop_lock)(self.runtime.thread_loop);
            let _ = (self.runtime.lib.pw_stream_disconnect)(self.stream);
            (self.runtime.lib.pw_stream_destroy)(self.stream);
            (self.runtime.lib.pw_thread_loop_unlock)(self.runtime.thread_loop);
            drop(Box::from_raw(self.state_ptr));
        }
    }
}

impl Drop for PipeWireAudioStream {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_format_pod_is_aligned_and_non_empty() {
        let pod = build_audio_format_pod();
        assert!(pod.len() >= 48);
        assert_eq!(pod.len() % 8, 0);
        let body_size = u32::from_ne_bytes([pod[0], pod[1], pod[2], pod[3]]) as usize;
        assert_eq!(body_size, pod.len() - 8);
        // Debe incluir `SPA_FORMAT_AUDIO_POSITION` con `[FL, FR]` para upmix mono -> estéreo.
        let words: Vec<u32> = pod
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&c| u32::from_ne_bytes(c))
            .collect();
        let pos_idx = words
            .iter()
            .position(|&w| w == SPA_FORMAT_AUDIO_POSITION)
            .expect("SPA_FORMAT_AUDIO_POSITION missing in format pod");
        assert_eq!(words[pos_idx + 3], SPA_TYPE_ARRAY);
        assert_eq!(words[pos_idx + 5], SPA_TYPE_ID);
        assert_eq!(words[pos_idx + 6], SPA_AUDIO_CHANNEL_FL);
        assert_eq!(words[pos_idx + 7], SPA_AUDIO_CHANNEL_FR);
    }

    #[test]
    fn pipewire_audio_enumeration_does_not_panic() {
        let _ = list_pw_audio_nodes(PwAudioKind::App);
        let _ = list_pw_audio_nodes(PwAudioKind::Input);
        let _ = list_pw_audio_nodes(PwAudioKind::Output);
    }

    #[test]
    fn multiple_pw_audio_streams_share_single_thread_loop() {
        let cb1: AudioCallback = Arc::new(|_, _, _, _| {});
        let cb2: AudioCallback = Arc::new(|_, _, _, _| {});
        let Some(s1) = PipeWireAudioStream::start(PwAudioKind::Output, "default", cb1) else {
            return;
        };
        let Some(s2) = PipeWireAudioStream::start(PwAudioKind::Input, "default", cb2) else {
            s1.stop();
            return;
        };
        assert!(
            Arc::ptr_eq(&s1.runtime, &s2.runtime),
            "múltiples streams PipeWire audio deben compartir el mismo pw_thread_loop"
        );
        s2.stop();
        s1.stop();
    }
}
