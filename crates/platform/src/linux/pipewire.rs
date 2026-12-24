//! Flujo de vídeo PipeWire cargado dinámicamente (`libpipewire-0.3.so.0`).
//!
//! Conecta al descriptor `OwnedFd` devuelto por XDG Desktop Portal (`ScreenCast`),
//! negocia un formato de vídeo crudo (BGRx/BGRA/RGBx/RGBA/NV12) mediante SPA pods
//! y entrega `FrameBuffer` reciclados desde un `FrameBufferPool`.

use crate::frame::{ColorMatrix, FrameBuffer, FrameBufferPool, PixelFormat};
use crate::linux::capture::FrameCallback;
use crate::linux::dmabuf::{DmaBufHandle, wait_for_vulkan_dmabuf_modifiers};
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::os::fd::{IntoRawFd, OwnedFd};
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

// ---------- Constantes ABI de PipeWire / SPA ----------

const PW_VERSION_STREAM_EVENTS: u32 = 2;
const PW_DIRECTION_INPUT: u32 = 0;
const PW_STREAM_FLAG_AUTOCONNECT: u32 = 1 << 0;
const PW_STREAM_FLAG_MAP_BUFFERS: u32 = 1 << 2;

const PW_STREAM_STATE_ERROR: c_int = -1;
const PW_STREAM_STATE_UNCONNECTED: c_int = 0;
const PW_STREAM_STATE_STREAMING: c_int = 3;

const SPA_TYPE_ID: u32 = 3;
const SPA_TYPE_INT: u32 = 4;
const SPA_TYPE_LONG: u32 = 5;
const SPA_TYPE_RECTANGLE: u32 = 10;
const SPA_TYPE_FRACTION: u32 = 11;
const SPA_TYPE_OBJECT: u32 = 15;
const SPA_TYPE_CHOICE: u32 = 19;

const SPA_POD_PROP_FLAG_MANDATORY: u32 = 1 << 3;

const SPA_TYPE_OBJECT_FORMAT: u32 = 262_147;
const SPA_TYPE_OBJECT_PARAM_BUFFERS: u32 = 262_148;
const SPA_PARAM_ENUM_FORMAT: u32 = 3;
const SPA_PARAM_FORMAT: u32 = 4;
const SPA_PARAM_BUFFERS: u32 = 5;

const SPA_PARAM_BUFFERS_BUFFERS: u32 = 1;
const SPA_PARAM_BUFFERS_BLOCKS: u32 = 2;
const SPA_PARAM_BUFFERS_DATA_TYPE: u32 = 6;

const SPA_DATA_MEM_PTR: u32 = 1;
const SPA_DATA_MEM_FD: u32 = 2;
const SPA_DATA_DMA_BUF: u32 = 3;

const DMA_BUF_SYNC_READ: u64 = 1 << 0;
const DMA_BUF_SYNC_START: u64 = 0 << 2;
const DMA_BUF_SYNC_END: u64 = 1 << 2;
const DMA_BUF_IOCTL_SYNC: libc::c_ulong = 0x4008_6200;

#[repr(C)]
struct DmaBufSync {
    flags: u64,
}

const SPA_FORMAT_MEDIA_TYPE: u32 = 1;
const SPA_FORMAT_MEDIA_SUBTYPE: u32 = 2;
const SPA_FORMAT_VIDEO_FORMAT: u32 = 131_073;
const SPA_FORMAT_VIDEO_MODIFIER: u32 = 131_074;
const SPA_FORMAT_VIDEO_SIZE: u32 = 131_075;
const SPA_FORMAT_VIDEO_FRAMERATE: u32 = 131_076;
const SPA_FORMAT_VIDEO_MAX_FRAMERATE: u32 = 131_077;

const SPA_MEDIA_TYPE_VIDEO: u32 = 2;
const SPA_MEDIA_SUBTYPE_RAW: u32 = 1;

const SPA_CHOICE_RANGE: u32 = 1;
const SPA_CHOICE_ENUM: u32 = 3;

pub(crate) const SPA_VIDEO_FORMAT_RGBX: u32 = 7;
pub(crate) const SPA_VIDEO_FORMAT_BGRX: u32 = 8;
pub(crate) const SPA_VIDEO_FORMAT_RGBA: u32 = 11;
pub(crate) const SPA_VIDEO_FORMAT_BGRA: u32 = 12;
pub(crate) const SPA_VIDEO_FORMAT_NV12: u32 = 23;

const SPA_CHUNK_FLAG_CORRUPTED: i32 = 1 << 0;
const SPA_CHUNK_FLAG_EMPTY: i32 = 1 << 1;

// ---------- Estructuras ABI de PipeWire / SPA ----------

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

// ---------- Carga dinámica de `libpipewire-0.3.so.0` ----------

struct PwLib {
    _handle: *mut c_void,
    pw_init: unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char),
    pw_thread_loop_new: unsafe extern "C" fn(*const c_char, *const c_void) -> *mut c_void,
    pw_thread_loop_get_loop: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    pw_thread_loop_start: unsafe extern "C" fn(*mut c_void) -> c_int,
    pw_thread_loop_stop: unsafe extern "C" fn(*mut c_void),
    pw_thread_loop_lock: unsafe extern "C" fn(*mut c_void),
    pw_thread_loop_unlock: unsafe extern "C" fn(*mut c_void),
    pw_thread_loop_destroy: unsafe extern "C" fn(*mut c_void),
    pw_context_new: unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> *mut c_void,
    pw_context_connect_fd: unsafe extern "C" fn(*mut c_void, c_int, *mut c_void, usize) -> *mut c_void,
    pw_context_destroy: unsafe extern "C" fn(*mut c_void),
    pw_core_disconnect: unsafe extern "C" fn(*mut c_void) -> c_int,
    pw_properties_new_string: unsafe extern "C" fn(*const c_char) -> *mut c_void,
    pw_stream_new: unsafe extern "C" fn(*mut c_void, *const c_char, *mut c_void) -> *mut c_void,
    pw_stream_add_listener: unsafe extern "C" fn(*mut c_void, *mut SpaHook, *const PwStreamEvents, *mut c_void),
    pw_stream_connect: unsafe extern "C" fn(*mut c_void, u32, u32, u32, *mut *const c_void, u32) -> c_int,
    pw_stream_update_params: unsafe extern "C" fn(*mut c_void, *mut *const c_void, u32) -> c_int,
    pw_stream_disconnect: unsafe extern "C" fn(*mut c_void) -> c_int,
    pw_stream_destroy: unsafe extern "C" fn(*mut c_void),
    pw_stream_dequeue_buffer: unsafe extern "C" fn(*mut c_void) -> *mut PwBuffer,
    pw_stream_queue_buffer: unsafe extern "C" fn(*mut c_void, *mut PwBuffer) -> c_int,
}

// SAFETY: `PwLib` sólo contiene punteros de función inmutables cargados de `libpipewire-0.3.so.0`.
unsafe impl Send for PwLib {}
// SAFETY: `PwLib` es inmutable tras su inicialización con `OnceLock`.
unsafe impl Sync for PwLib {}

fn load_pw_lib() -> Option<&'static PwLib> {
    static LIB: OnceLock<Option<PwLib>> = OnceLock::new();
    LIB.get_or_init(|| {
        let name = c"libpipewire-0.3.so.0";
        // SAFETY: `dlopen` con nombre C literal válido y `RTLD_LAZY | RTLD_LOCAL`.
        let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        if handle.is_null() {
            return None;
        }
        macro_rules! sym {
            ($sym:literal, $ty:ty) => {{
                // SAFETY: `handle` es un manejador `dlopen` válido y `$sym` termina en nulo.
                let ptr = unsafe { libc::dlsym(handle, concat!($sym, "\0").as_ptr().cast()) };
                if ptr.is_null() {
                    // SAFETY: Cerramos el handle si falta un símbolo requerido.
                    unsafe { libc::dlclose(handle) };
                    return None;
                }
                // SAFETY: El tipo coincide con la firma C oficial de `libpipewire-0.3`.
                unsafe { std::mem::transmute::<*mut c_void, $ty>(ptr) }
            }};
        }
        let lib = PwLib {
            _handle: handle,
            pw_init: sym!("pw_init", unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char)),
            pw_thread_loop_new: sym!("pw_thread_loop_new", unsafe extern "C" fn(*const c_char, *const c_void) -> *mut c_void),
            pw_thread_loop_get_loop: sym!("pw_thread_loop_get_loop", unsafe extern "C" fn(*mut c_void) -> *mut c_void),
            pw_thread_loop_start: sym!("pw_thread_loop_start", unsafe extern "C" fn(*mut c_void) -> c_int),
            pw_thread_loop_stop: sym!("pw_thread_loop_stop", unsafe extern "C" fn(*mut c_void)),
            pw_thread_loop_lock: sym!("pw_thread_loop_lock", unsafe extern "C" fn(*mut c_void)),
            pw_thread_loop_unlock: sym!("pw_thread_loop_unlock", unsafe extern "C" fn(*mut c_void)),
            pw_thread_loop_destroy: sym!("pw_thread_loop_destroy", unsafe extern "C" fn(*mut c_void)),
            pw_context_new: sym!("pw_context_new", unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> *mut c_void),
            pw_context_connect_fd: sym!("pw_context_connect_fd", unsafe extern "C" fn(*mut c_void, c_int, *mut c_void, usize) -> *mut c_void),
            pw_context_destroy: sym!("pw_context_destroy", unsafe extern "C" fn(*mut c_void)),
            pw_core_disconnect: sym!("pw_core_disconnect", unsafe extern "C" fn(*mut c_void) -> c_int),
            pw_properties_new_string: sym!("pw_properties_new_string", unsafe extern "C" fn(*const c_char) -> *mut c_void),
            pw_stream_new: sym!("pw_stream_new", unsafe extern "C" fn(*mut c_void, *const c_char, *mut c_void) -> *mut c_void),
            pw_stream_add_listener: sym!("pw_stream_add_listener", unsafe extern "C" fn(*mut c_void, *mut SpaHook, *const PwStreamEvents, *mut c_void)),
            pw_stream_connect: sym!("pw_stream_connect", unsafe extern "C" fn(*mut c_void, u32, u32, u32, *mut *const c_void, u32) -> c_int),
            pw_stream_update_params: sym!("pw_stream_update_params", unsafe extern "C" fn(*mut c_void, *mut *const c_void, u32) -> c_int),
            pw_stream_disconnect: sym!("pw_stream_disconnect", unsafe extern "C" fn(*mut c_void) -> c_int),
            pw_stream_destroy: sym!("pw_stream_destroy", unsafe extern "C" fn(*mut c_void)),
            pw_stream_dequeue_buffer: sym!("pw_stream_dequeue_buffer", unsafe extern "C" fn(*mut c_void) -> *mut PwBuffer),
            pw_stream_queue_buffer: sym!("pw_stream_queue_buffer", unsafe extern "C" fn(*mut c_void, *mut PwBuffer) -> c_int),
        };
        // SAFETY: `pw_init(NULL, NULL)` es seguro de llamar una sola vez bajo `OnceLock`.
        unsafe { (lib.pw_init)(std::ptr::null_mut(), std::ptr::null_mut()) };
        Some(lib)
    }).as_ref()
}

// ---------- Construcción y parseo de SPA Pods (Rust seguro) ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NegotiatedVideoFormat {
    pub spa_format: u32,
    pub width: u32,
    pub height: u32,
    pub modifier: Option<u64>,
}

fn push_u32(buf: &mut Vec<u8>, v: u32) {
    buf.extend_from_slice(&v.to_ne_bytes());
}

fn push_u64(buf: &mut Vec<u8>, v: u64) {
    buf.extend_from_slice(&v.to_ne_bytes());
}

fn pad8(buf: &mut Vec<u8>) {
    while !buf.len().is_multiple_of(8) {
        buf.push(0);
    }
}

/// Construye un pod `SPA_PARAM_EnumFormat` (opcionalmente con modificadores DRM para DMA-BUF zero-copy).
pub(crate) fn build_video_enum_format_pod_with_modifiers(max_fps: u32, modifiers: Option<&[u64]>) -> Vec<u8> {
    let mut pod = Vec::with_capacity(320);
    // Cabecera de `spa_pod_object`: size (parcheado al final), type = Object, body.type = Format, body.id = EnumFormat
    push_u32(&mut pod, 0);
    push_u32(&mut pod, SPA_TYPE_OBJECT);
    push_u32(&mut pod, SPA_TYPE_OBJECT_FORMAT);
    push_u32(&mut pod, SPA_PARAM_ENUM_FORMAT);

    // Prop: mediaType = video (Id)
    push_u32(&mut pod, SPA_FORMAT_MEDIA_TYPE);
    push_u32(&mut pod, 0); // flags
    push_u32(&mut pod, 4); // pod.size
    push_u32(&mut pod, SPA_TYPE_ID);
    push_u32(&mut pod, SPA_MEDIA_TYPE_VIDEO);
    pad8(&mut pod);

    // Prop: mediaSubtype = raw (Id)
    push_u32(&mut pod, SPA_FORMAT_MEDIA_SUBTYPE);
    push_u32(&mut pod, 0);
    push_u32(&mut pod, 4);
    push_u32(&mut pod, SPA_TYPE_ID);
    push_u32(&mut pod, SPA_MEDIA_SUBTYPE_RAW);
    pad8(&mut pod);

    // Prop: video format = Choice(Enum, Id)
    let dmabuf_formats = [
        SPA_VIDEO_FORMAT_BGRX, // default
        SPA_VIDEO_FORMAT_BGRX,
        SPA_VIDEO_FORMAT_BGRA,
    ];
    let cpu_formats = [
        SPA_VIDEO_FORMAT_BGRX, // default
        SPA_VIDEO_FORMAT_BGRX,
        SPA_VIDEO_FORMAT_BGRA,
        SPA_VIDEO_FORMAT_RGBX,
        SPA_VIDEO_FORMAT_RGBA,
        SPA_VIDEO_FORMAT_NV12,
    ];
    let formats: &[u32] = if modifiers.is_some_and(|m| !m.is_empty()) {
        &dmabuf_formats
    } else {
        &cpu_formats
    };
    push_u32(&mut pod, SPA_FORMAT_VIDEO_FORMAT);
    push_u32(&mut pod, 0);
    // spa_pod_choice_body: type(4) + flags(4) + child.size(4) + child.type(4) + N*4
    push_u32(&mut pod, 16 + (formats.len() as u32) * 4);
    push_u32(&mut pod, SPA_TYPE_CHOICE);
    push_u32(&mut pod, SPA_CHOICE_ENUM);
    push_u32(&mut pod, 0);
    push_u32(&mut pod, 4);
    push_u32(&mut pod, SPA_TYPE_ID);
    for &f in formats {
        push_u32(&mut pod, f);
    }
    pad8(&mut pod);

    // Prop opcional: video modifier = Choice(Enum, Long) con MANDATORY (sólo para DMA-BUF Vulkan).
    if let Some(mods) = modifiers
        && !mods.is_empty()
    {
        let count = 1 + mods.len(); // [default, m0, m1, ...]
        push_u32(&mut pod, SPA_FORMAT_VIDEO_MODIFIER);
        push_u32(&mut pod, SPA_POD_PROP_FLAG_MANDATORY);
        push_u32(&mut pod, 16 + (count as u32) * 8);
        push_u32(&mut pod, SPA_TYPE_CHOICE);
        push_u32(&mut pod, SPA_CHOICE_ENUM);
        push_u32(&mut pod, 0);
        push_u32(&mut pod, 8);
        push_u32(&mut pod, SPA_TYPE_LONG);
        push_u64(&mut pod, mods[0]); // default
        for &m in mods {
            push_u64(&mut pod, m);
        }
        pad8(&mut pod);
    }

    // Prop: video size = Choice(Range, Rectangle: default=1920x1080, min=1x1, max=8192x8192)
    push_u32(&mut pod, SPA_FORMAT_VIDEO_SIZE);
    push_u32(&mut pod, 0);
    push_u32(&mut pod, 16 + 3 * 8);
    push_u32(&mut pod, SPA_TYPE_CHOICE);
    push_u32(&mut pod, SPA_CHOICE_RANGE);
    push_u32(&mut pod, 0);
    push_u32(&mut pod, 8);
    push_u32(&mut pod, SPA_TYPE_RECTANGLE);
    for (w, h) in [(1920u32, 1080u32), (1, 1), (8192, 8192)] {
        push_u32(&mut pod, w);
        push_u32(&mut pod, h);
    }
    pad8(&mut pod);

    // Prop: framerate = Choice(Range, Fraction: default=0/1 (VFR Wayland), min=0/1, max=fps/1)
    // Acotar el máximo a `fps/1` evita que monitores 144–240 Hz entreguen 120–180 fps innecesarios.
    let fps = max_fps.clamp(1, 120);
    push_u32(&mut pod, SPA_FORMAT_VIDEO_FRAMERATE);
    push_u32(&mut pod, 0);
    push_u32(&mut pod, 16 + 3 * 8);
    push_u32(&mut pod, SPA_TYPE_CHOICE);
    push_u32(&mut pod, SPA_CHOICE_RANGE);
    push_u32(&mut pod, 0);
    push_u32(&mut pod, 8);
    push_u32(&mut pod, SPA_TYPE_FRACTION);
    for (num, denom) in [(0u32, 1u32), (0, 1), (fps, 1)] {
        push_u32(&mut pod, num);
        push_u32(&mut pod, denom);
    }
    pad8(&mut pod);

    // Prop: maxFramerate = Choice(Range, Fraction: default=fps/1, min=1/1, max=fps/1)
    push_u32(&mut pod, SPA_FORMAT_VIDEO_MAX_FRAMERATE);
    push_u32(&mut pod, 0);
    push_u32(&mut pod, 16 + 3 * 8);
    push_u32(&mut pod, SPA_TYPE_CHOICE);
    push_u32(&mut pod, SPA_CHOICE_RANGE);
    push_u32(&mut pod, 0);
    push_u32(&mut pod, 8);
    push_u32(&mut pod, SPA_TYPE_FRACTION);
    for (num, denom) in [(fps, 1u32), (1, 1), (fps, 1)] {
        push_u32(&mut pod, num);
        push_u32(&mut pod, denom);
    }
    pad8(&mut pod);

    let body_size = (pod.len() - 8) as u32;
    pod[0..4].copy_from_slice(&body_size.to_ne_bytes());
    pod
}

/// Construye un pod `SPA_PARAM_EnumFormat` estándar sin modificadores (respaldo CPU MemFd/MemPtr).
pub(crate) fn build_video_enum_format_pod(max_fps: u32) -> Vec<u8> {
    build_video_enum_format_pod_with_modifiers(max_fps, None)
}

/// Construye un pod `SPA_PARAM_Buffers` negociando `SPA_DATA_MemFd | SPA_DATA_MemPtr`
/// para que los compositores Wayland (KWin, Mutter, Hyprland) asignen búferes
/// legibles en CPU sin atascarse ni enviar DMA-BUFs con modificadores propietarios.
pub(crate) fn build_video_buffers_pod(fmt: NegotiatedVideoFormat) -> Vec<u8> {
    let mut pod = Vec::with_capacity(128);
    push_u32(&mut pod, 0);
    push_u32(&mut pod, SPA_TYPE_OBJECT);
    push_u32(&mut pod, SPA_TYPE_OBJECT_PARAM_BUFFERS);
    push_u32(&mut pod, SPA_PARAM_BUFFERS);

    // Prop: buffers = Choice(Range, Int: default=4, min=2, max=16)
    push_u32(&mut pod, SPA_PARAM_BUFFERS_BUFFERS);
    push_u32(&mut pod, 0);
    push_u32(&mut pod, 16 + 3 * 4);
    push_u32(&mut pod, SPA_TYPE_CHOICE);
    push_u32(&mut pod, SPA_CHOICE_RANGE);
    push_u32(&mut pod, 0);
    push_u32(&mut pod, 4);
    push_u32(&mut pod, SPA_TYPE_INT);
    for count in [4u32, 2, 16] {
        push_u32(&mut pod, count);
    }
    pad8(&mut pod);

    // Prop: blocks = 1 para RGB/BGR empaquetado (en NV12 dejamos 1..=2 bloques).
    if fmt.spa_format == SPA_VIDEO_FORMAT_NV12 {
        push_u32(&mut pod, SPA_PARAM_BUFFERS_BLOCKS);
        push_u32(&mut pod, 0);
        push_u32(&mut pod, 16 + 3 * 4);
        push_u32(&mut pod, SPA_TYPE_CHOICE);
        push_u32(&mut pod, SPA_CHOICE_RANGE);
        push_u32(&mut pod, 0);
        push_u32(&mut pod, 4);
        push_u32(&mut pod, SPA_TYPE_INT);
        for blocks in [1u32, 1, 2] {
            push_u32(&mut pod, blocks);
        }
        pad8(&mut pod);
    } else {
        push_u32(&mut pod, SPA_PARAM_BUFFERS_BLOCKS);
        push_u32(&mut pod, 0);
        push_u32(&mut pod, 4);
        push_u32(&mut pod, SPA_TYPE_INT);
        push_u32(&mut pod, 1);
        pad8(&mut pod);
    }

    // Prop: dataType = DMA-BUF (+ respaldo MemFd|MemPtr) si negociamos modificador DRM; si no, MemFd|MemPtr.
    let data_types: u32 = if fmt.modifier.is_some() {
        (1 << SPA_DATA_DMA_BUF) | (1 << SPA_DATA_MEM_FD) | (1 << SPA_DATA_MEM_PTR)
    } else {
        (1 << SPA_DATA_MEM_FD) | (1 << SPA_DATA_MEM_PTR)
    };
    push_u32(&mut pod, SPA_PARAM_BUFFERS_DATA_TYPE);
    push_u32(&mut pod, 0);
    push_u32(&mut pod, 4);
    push_u32(&mut pod, SPA_TYPE_INT);
    push_u32(&mut pod, data_types);
    pad8(&mut pod);

    let body_size = (pod.len() - 8) as u32;
    pod[0..4].copy_from_slice(&body_size.to_ne_bytes());
    pod
}

fn read_u32(bytes: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_ne_bytes(bytes.get(off..off + 4)?.try_into().ok()?))
}

fn read_u64(bytes: &[u8], off: usize) -> Option<u64> {
    Some(u64::from_ne_bytes(bytes.get(off..off + 8)?.try_into().ok()?))
}

/// Parsea un pod `SPA_PARAM_Format` para extraer formato de píxel, ancho, alto y modificador DRM.
pub(crate) fn parse_video_format_pod(bytes: &[u8]) -> Option<NegotiatedVideoFormat> {
    if bytes.len() < 16 {
        return None;
    }
    let body_size = read_u32(bytes, 0)? as usize;
    let pod_type = read_u32(bytes, 4)?;
    if pod_type != SPA_TYPE_OBJECT || 8 + body_size > bytes.len() {
        return None;
    }
    let obj_type = read_u32(bytes, 8)?;
    if obj_type != SPA_TYPE_OBJECT_FORMAT {
        return None;
    }

    let mut format = None;
    let mut size = None;
    let mut modifier = None;
    let mut off = 16usize;
    let end = 8 + body_size;
    while off + 16 <= end {
        let key = read_u32(bytes, off)?;
        let _flags = read_u32(bytes, off + 4)?;
        let val_size = read_u32(bytes, off + 8)? as usize;
        let val_type = read_u32(bytes, off + 12)?;
        let val_off = off + 16;
        if val_off + val_size > end {
            break;
        }
        match key {
            SPA_FORMAT_VIDEO_FORMAT if val_type == SPA_TYPE_ID && val_size >= 4 => {
                format = read_u32(bytes, val_off);
            }
            SPA_FORMAT_VIDEO_FORMAT if val_type == SPA_TYPE_CHOICE && val_size >= 20 => {
                if read_u32(bytes, val_off + 12) == Some(SPA_TYPE_ID) {
                    format = read_u32(bytes, val_off + 16);
                }
            }
            SPA_FORMAT_VIDEO_MODIFIER if val_type == SPA_TYPE_LONG && val_size >= 8 => {
                modifier = read_u64(bytes, val_off);
            }
            SPA_FORMAT_VIDEO_MODIFIER if val_type == SPA_TYPE_CHOICE && val_size >= 24 => {
                if read_u32(bytes, val_off + 12) == Some(SPA_TYPE_LONG) {
                    modifier = read_u64(bytes, val_off + 16);
                }
            }
            SPA_FORMAT_VIDEO_SIZE if val_type == SPA_TYPE_RECTANGLE && val_size >= 8 => {
                if let (Some(w), Some(h)) = (read_u32(bytes, val_off), read_u32(bytes, val_off + 4)) {
                    size = Some((w, h));
                }
            }
            SPA_FORMAT_VIDEO_SIZE if val_type == SPA_TYPE_CHOICE && val_size >= 24 => {
                if read_u32(bytes, val_off + 12) == Some(SPA_TYPE_RECTANGLE)
                    && let (Some(w), Some(h)) = (read_u32(bytes, val_off + 16), read_u32(bytes, val_off + 20))
                {
                    size = Some((w, h));
                }
            }
            _ => {}
        }
        let step = (16 + val_size).div_ceil(8) * 8;
        off = off.saturating_add(step);
    }

    let (spa_format, (width, height)) = (format?, size?);
    if width == 0 || height == 0 {
        return None;
    }
    Some(NegotiatedVideoFormat { spa_format, width, height, modifier })
}

// ---------- Conversión de píxeles PipeWire -> FrameBuffer ----------

pub(crate) fn copy_pipewire_frame(
    pool: &FrameBufferPool,
    src: &[u8],
    stride: usize,
    fmt: NegotiatedVideoFormat,
) -> Option<FrameBuffer> {
    let (w, h) = (fmt.width as usize, fmt.height as usize);
    if w == 0 || h == 0 {
        return None;
    }
    let mut dst = pool.next_mut()?;
    let is_bgrx = fmt.spa_format == SPA_VIDEO_FORMAT_BGRX;
    if is_bgrx {
        // Evita reescribir el canal alfa de millones de píxeles en CPU: el shader GPU fuerza `a = 1.0`.
        dst.set_opaque(true);
    }
    let ok = {
        let mut lock = dst.lock()?;
        match fmt.spa_format {
            SPA_VIDEO_FORMAT_BGRX | SPA_VIDEO_FORMAT_BGRA => {
                let row_bytes = w * 4;
                let s = stride.max(row_bytes);
                let required = (h - 1).saturating_mul(s).saturating_add(row_bytes);
                if src.len() < required {
                    return None;
                }
                let mut plane = lock.plane_mut(0)?;
                let full_bytes = h.saturating_mul(s);
                if s == plane.stride && src.len() >= full_bytes && plane.data.len() >= full_bytes {
                    plane.data[..full_bytes].copy_from_slice(&src[..full_bytes]);
                } else {
                    for y in 0..h {
                        let src_row = &src[y * s..y * s + row_bytes];
                        let dst_row = plane.row_mut(y, row_bytes);
                        dst_row.copy_from_slice(src_row);
                    }
                }
                true
            }
            SPA_VIDEO_FORMAT_RGBX | SPA_VIDEO_FORMAT_RGBA => {
                let row_bytes = w * 4;
                let s = stride.max(row_bytes);
                let required = (h - 1).saturating_mul(s).saturating_add(row_bytes);
                if src.len() < required {
                    return None;
                }
                let force_opaque = fmt.spa_format == SPA_VIDEO_FORMAT_RGBX;
                let mut plane = lock.plane_mut(0)?;
                for y in 0..h {
                    let src_row = &src[y * s..y * s + row_bytes];
                    let dst_row = plane.row_mut(y, row_bytes);
                    for (d, s_px) in dst_row.as_chunks_mut::<4>().0.iter_mut().zip(src_row.as_chunks::<4>().0) {
                        d[0] = s_px[2];
                        d[1] = s_px[1];
                        d[2] = s_px[0];
                        d[3] = if force_opaque { 255 } else { s_px[3] };
                    }
                }
                true
            }
            SPA_VIDEO_FORMAT_NV12 => {
                let s = stride.max(w);
                let y_bytes = s.saturating_mul(h);
                let uv_h = h.div_ceil(2);
                let uv_row = w.div_ceil(2) * 2;
                let required = y_bytes
                    .saturating_add(uv_h.saturating_sub(1).saturating_mul(s))
                    .saturating_add(uv_row);
                if src.len() < required {
                    return None;
                }
                {
                    let mut plane = lock.plane_mut(0)?;
                    if s == plane.stride && src.len() >= y_bytes && plane.data.len() >= y_bytes {
                        plane.data[..y_bytes].copy_from_slice(&src[..y_bytes]);
                    } else {
                        for y in 0..h {
                            plane.row_mut(y, w).copy_from_slice(&src[y * s..y * s + w]);
                        }
                    }
                }
                {
                    let mut plane = lock.plane_mut(1)?;
                    let uv_full = uv_h.saturating_mul(s);
                    if s == plane.stride
                        && src.len() >= y_bytes.saturating_add(uv_full)
                        && plane.data.len() >= uv_full
                    {
                        plane.data[..uv_full].copy_from_slice(&src[y_bytes..y_bytes + uv_full]);
                    } else {
                        for y in 0..uv_h {
                            let off = y_bytes + y * s;
                            plane.row_mut(y, uv_row).copy_from_slice(&src[off..off + uv_row]);
                        }
                    }
                }
                true
            }
            _ => false,
        }
    };
    ok.then(|| dst.into_shared())
}

// ---------- Estado del stream PipeWire ----------

static NEXT_PW_STREAM_ID: AtomicU64 = AtomicU64::new(1);

struct StreamState {
    stream_id: u64,
    lib: &'static PwLib,
    stream: *mut c_void,
    on_frame: FrameCallback,
    format: Mutex<Option<(NegotiatedVideoFormat, Option<FrameBufferPool>)>>,
    started: Instant,
    target_fps: AtomicU32,
    last_accepted_ns: AtomicU64,
    stopped_code: AtomicI32,
    had_streaming: AtomicU32,
    logged_first_frame: AtomicU32,
    logged_drop: AtomicU32,
}

impl StreamState {
    /// Puerta de cadencia previa a cualquier `mmap`/`memcpy`/`dup`: si el productor Wayland
    /// envía frames por encima de `target_fps` (p. ej. 180 Hz en idle 30 fps o ventana oculta 1 fps),
    /// se descartan inmediatamente devolviendo el búfer a PipeWire con coste cero.
    fn frame_due(&self) -> bool {
        let fps = self.target_fps.load(Ordering::Relaxed).clamp(1, 120);
        // 85 % del periodo nominal tolera jitter de vsync sin descartar frames legítimos a 60 fps.
        let min_interval_ns = (850_000_000u64 / u64::from(fps)).max(1);
        let now_ns = self.started.elapsed().as_nanos() as u64;
        let prev = self.last_accepted_ns.load(Ordering::Relaxed);
        if prev != 0 && now_ns.saturating_sub(prev) < min_interval_ns {
            return false;
        }
        self.last_accepted_ns.store(now_ns, Ordering::Relaxed);
        true
    }
}

// SAFETY: El puntero `stream` sólo se accede desde el hilo de PipeWire (o bajo `pw_thread_loop_lock`).
unsafe impl Send for StreamState {}
// SAFETY: Los campos mutables están protegidos por `Mutex` o atómicos; `stream` sólo en el loop PipeWire.
unsafe impl Sync for StreamState {}

unsafe extern "C" fn on_state_changed(
    data: *mut c_void,
    _old: c_int,
    state: c_int,
    error: *const c_char,
) {
    crate::from_system(|| {
        if data.is_null() {
            return;
        }
        // SAFETY: `data` es un puntero válido a `StreamState` mantenido vivo por `PipeWireVideoStream`.
        let st = unsafe { &*(data as *const StreamState) };
        log::info!("PipeWire stream state: {_old} -> {state}");
        if state == PW_STREAM_STATE_STREAMING {
            st.had_streaming.store(1, Ordering::Relaxed);
        } else if state == PW_STREAM_STATE_ERROR {
            let msg = if error.is_null() {
                "error desconocido"
            } else {
                // SAFETY: PipeWire pasa una cadena C terminada en nulo cuando `error != NULL`.
                unsafe { CStr::from_ptr(error) }.to_str().unwrap_or("error")
            };
            log::warn!("PipeWire stream en error: {msg}");
            st.stopped_code.store(-1, Ordering::Relaxed);
        } else if state == PW_STREAM_STATE_UNCONNECTED && st.had_streaming.load(Ordering::Relaxed) != 0 {
            st.stopped_code.store(-2, Ordering::Relaxed);
        }
    });
}

unsafe extern "C" fn on_param_changed(data: *mut c_void, id: u32, param: *const c_void) {
    crate::from_system(|| {
        if data.is_null() || param.is_null() || id != SPA_PARAM_FORMAT {
            return;
        }
        // SAFETY: `data` es un puntero válido a `StreamState`.
        let st = unsafe { &*(data as *const StreamState) };
        // SAFETY: `param` apunta a un `spa_pod` válido de al menos 8 bytes (`size`, `type`).
        let header = unsafe { std::slice::from_raw_parts(param as *const u8, 8) };
        let Some(body_size) = read_u32(header, 0) else { return };
        let total = (body_size as usize).saturating_add(8);
        if total > (1 << 20) {
            return;
        }
        // SAFETY: PipeWire garantiza que el pod tiene `8 + body_size` bytes legibles durante el callback.
        let pod_bytes = unsafe { std::slice::from_raw_parts(param as *const u8, total) };
        let Some(fmt) = parse_video_format_pod(pod_bytes) else {
            log::warn!("PipeWire: no se pudo parsear SPA_PARAM_Format (total={total} bytes)");
            return;
        };
        // Con DMA-BUF diferimos la creación del pool CPU (evita reservar ~45–60 MB en RAM si nunca se usa).
        let pool = if fmt.modifier.is_some() {
            None
        } else {
            let pixel_format = if fmt.spa_format == SPA_VIDEO_FORMAT_NV12 {
                PixelFormat::Nv12
            } else {
                PixelFormat::Bgra8
            };
            FrameBufferPool::new(fmt.width, fmt.height, pixel_format, ColorMatrix::Bt709Video)
        };
        if let Ok(mut guard) = st.format.lock() {
            *guard = Some((fmt, pool));
        }
        log::info!(
            "PipeWire: formato negociado {}x{} (spa_format={}, modifier={:?}); enviando SPA_PARAM_Buffers",
            fmt.width,
            fmt.height,
            fmt.spa_format,
            fmt.modifier.map(|m| format!("0x{m:x}"))
        );
        if !st.stream.is_null() {
            let buffers_pod = build_video_buffers_pod(fmt);
            let mut param_ptr: *const c_void = buffers_pod.as_ptr().cast();
            // SAFETY: `st.stream` es válido en el hilo del loop PipeWire y `param_ptr` apunta
            // a un `spa_pod` alineado a 8 bytes que vive durante `pw_stream_update_params`.
            let rc = unsafe { (st.lib.pw_stream_update_params)(st.stream, &mut param_ptr, 1) };
            if rc < 0 {
                log::warn!("PipeWire: pw_stream_update_params(Buffers) devolvió {rc}");
            }
        }
    });
}

/// Copia un fotograma desde un `SpaData` ya mapeado (`d0.data != NULL`) o mapeando
/// temporalmente un `SPA_DATA_MemFd` / `SPA_DATA_DmaBuf` con `mmap` (+ `DMA_BUF_IOCTL_SYNC`).
/// En el camino rápido DMA-BUF con modificador DRM negociado devuelve un `FrameBuffer`
/// respaldado directamente por VRAM sin `mmap` ni copias CPU.
fn read_spa_data_frame(
    st: &StreamState,
    buffer_id: u64,
    n_datas: u32,
    d0: &SpaData,
    offset: usize,
    size: usize,
    stride: usize,
) -> Option<FrameBuffer> {
    // Camino rápido zero-copy: DMA-BUF monoplano con modificador DRM compatible con Vulkan.
    if d0.type_ == SPA_DATA_DMA_BUF && d0.fd >= 0 && n_datas == 1 {
        let negotiated = st.format.lock().ok().and_then(|g| g.as_ref().map(|(f, _)| *f));
        if let Some(fmt) = negotiated
            && let Some(modifier) = fmt.modifier
            && matches!(fmt.spa_format, SPA_VIDEO_FORMAT_BGRX | SPA_VIDEO_FORMAT_BGRA)
        {
            let row_bytes = (fmt.width as usize).saturating_mul(4);
            let effective_stride = stride.max(row_bytes);
            let total_offset = (d0.mapoffset as usize).saturating_add(offset);
            if let (Ok(stride_u32), Ok(offset_u32)) = (u32::try_from(effective_stride), u32::try_from(total_offset))
                && let Some(handle) = DmaBufHandle::from_raw_fd_with_buffer_id(
                    d0.fd as c_int,
                    buffer_id,
                    fmt.width,
                    fmt.height,
                    stride_u32,
                    offset_u32,
                    modifier,
                    PixelFormat::Bgra8,
                    ColorMatrix::Bt709Video,
                    fmt.spa_format == SPA_VIDEO_FORMAT_BGRX,
                )
            {
                return Some(FrameBuffer::from_dmabuf(handle));
            }
        }
    }

    let copy_slice = |slice: &[u8]| {
        st.format.lock().ok().and_then(|mut guard| {
            let (fmt, pool_opt) = guard.as_mut()?;
            let fmt_copy = *fmt;
            if pool_opt.is_none() {
                let pixel_format = if fmt_copy.spa_format == SPA_VIDEO_FORMAT_NV12 {
                    PixelFormat::Nv12
                } else {
                    PixelFormat::Bgra8
                };
                *pool_opt = FrameBufferPool::new(
                    fmt_copy.width,
                    fmt_copy.height,
                    pixel_format,
                    ColorMatrix::Bt709Video,
                );
            }
            let pool = pool_opt.as_ref()?;
            copy_pipewire_frame(pool, slice, stride, fmt_copy)
        })
    };

    if !d0.data.is_null() {
        // SAFETY: `d0.data` está mapeado por `PW_STREAM_FLAG_MAP_BUFFERS` con `d0.maxsize` bytes
        // y el llamador acotó `offset + size <= d0.maxsize`.
        let slice = unsafe { std::slice::from_raw_parts((d0.data as *const u8).add(offset), size) };
        return copy_slice(slice);
    }

    let is_dmabuf = d0.type_ == SPA_DATA_DMA_BUF;
    if (d0.type_ != SPA_DATA_MEM_FD && !is_dmabuf) || d0.fd < 0 {
        return None;
    }

    let fd = d0.fd as c_int;
    let map_offset = d0.mapoffset as usize;
    let map_len = map_offset.saturating_add(d0.maxsize as usize);
    if map_len == 0 || map_offset.saturating_add(offset).saturating_add(size) > map_len {
        return None;
    }

    if is_dmabuf {
        let sync_start = DmaBufSync { flags: DMA_BUF_SYNC_START | DMA_BUF_SYNC_READ };
        // SAFETY: `fd` es un descriptor DMA-BUF válido del `spa_buffer` activo y `sync_start`
        // tiene el layout exacto de `struct dma_buf_sync`.
        let _ = unsafe { libc::ioctl(fd, DMA_BUF_IOCTL_SYNC, &sync_start) };
    }

    // SAFETY: `fd` es un MemFd o DMA-BUF válido; mapeamos `map_len` bytes de sólo lectura.
    let mapped = unsafe { libc::mmap(std::ptr::null_mut(), map_len, libc::PROT_READ, libc::MAP_SHARED, fd, 0) };
    let frame = if mapped != libc::MAP_FAILED && !mapped.is_null() {
        // SAFETY: `mapped` tiene `map_len` bytes legibles y ya validamos que `map_offset + offset + size <= map_len`.
        let slice = unsafe { std::slice::from_raw_parts((mapped as *const u8).add(map_offset + offset), size) };
        let res = copy_slice(slice);
        // SAFETY: `mapped` y `map_len` coinciden con el `mmap` anterior.
        unsafe { libc::munmap(mapped, map_len) };
        res
    } else {
        None
    };

    if is_dmabuf {
        let sync_end = DmaBufSync { flags: DMA_BUF_SYNC_END | DMA_BUF_SYNC_READ };
        // SAFETY: `fd` sigue vivo durante el callback y cierra la sincronización DMA-BUF.
        let _ = unsafe { libc::ioctl(fd, DMA_BUF_IOCTL_SYNC, &sync_end) };
    }

    frame
}

unsafe extern "C" fn on_process(data: *mut c_void) {
    crate::from_system(|| {
        if data.is_null() {
            return;
        }
        // SAFETY: `data` es un puntero válido a `StreamState`.
        let st = unsafe { &*(data as *const StreamState) };
        if st.stream.is_null() {
            return;
        }
        // SAFETY: `st.stream` es el `pw_stream` activo en el hilo del loop de PipeWire.
        let pw_buf = unsafe { (st.lib.pw_stream_dequeue_buffer)(st.stream) };
        if pw_buf.is_null() {
            return;
        }
        // SAFETY: `pw_buf` no es nulo y es propiedad del consumidor hasta `pw_stream_queue_buffer`.
        let spa_buf = unsafe { (*pw_buf).buffer };
        if !spa_buf.is_null() && st.frame_due() {
            // SAFETY: `spa_buf` es un `spa_buffer` válido.
            let (n_datas, datas_ptr) = unsafe { ((*spa_buf).n_datas, (*spa_buf).datas) };
            if n_datas > 0 && !datas_ptr.is_null() {
                // SAFETY: `datas_ptr` tiene al menos `n_datas >= 1` elementos `spa_data`.
                let d0 = unsafe { &*datas_ptr };
                if !d0.chunk.is_null() {
                    // SAFETY: `d0.chunk` es un `spa_chunk` válido.
                    let chunk = unsafe { &*d0.chunk };
                    let bad = (chunk.flags & (SPA_CHUNK_FLAG_CORRUPTED | SPA_CHUNK_FLAG_EMPTY)) != 0;
                    let offset = (chunk.offset as usize).min(d0.maxsize as usize);
                    let avail = (d0.maxsize as usize).saturating_sub(offset);
                    let size = (chunk.size as usize).min(avail);
                    let has_data = size > 0 || (d0.type_ == SPA_DATA_DMA_BUF && d0.fd >= 0);
                    if !bad && has_data {
                        let stride = chunk.stride.max(0) as usize;
                        let buffer_id = st.stream_id.rotate_left(32) ^ (spa_buf as usize as u64);
                        if let Some(frame) = read_spa_data_frame(st, buffer_id, n_datas, d0, offset, size, stride) {
                            if st.logged_first_frame.swap(1, Ordering::Relaxed) == 0 {
                                log::info!(
                                    "PipeWire: primer frame recibido (type={}, dmabuf={}, data_null={}, fd={}, stride={}, size={})",
                                    d0.type_,
                                    frame.dmabuf().is_some(),
                                    d0.data.is_null(),
                                    d0.fd,
                                    stride,
                                    size
                                );
                            }
                            (st.on_frame)(frame);
                        } else if st.logged_drop.swap(1, Ordering::Relaxed) == 0 {
                            log::warn!(
                                "PipeWire: frame descartado (type={}, data_null={}, fd={}, maxsize={}, offset={}, size={}, stride={})",
                                d0.type_,
                                d0.data.is_null(),
                                d0.fd,
                                d0.maxsize,
                                offset,
                                size,
                                stride
                            );
                        }
                    }
                }
            }
        }
        // SAFETY: Devuelve `pw_buf` a PipeWire tras procesarlo.
        unsafe { (st.lib.pw_stream_queue_buffer)(st.stream, pw_buf) };
    });
}

pub(crate) struct PipeWireVideoStream {
    lib: &'static PwLib,
    thread_loop: *mut c_void,
    context: *mut c_void,
    core: *mut c_void,
    stream: *mut c_void,
    _hook: Box<SpaHook>,
    _events: Box<PwStreamEvents>,
    state: Box<StreamState>,
}

// SAFETY: Los punteros PipeWire se gestionan siempre bajo `pw_thread_loop_lock` y se destruyen en `Drop`.
unsafe impl Send for PipeWireVideoStream {}
// SAFETY: El acceso externo sólo lee atómicos de `StreamState`.
unsafe impl Sync for PipeWireVideoStream {}

impl PipeWireVideoStream {
    pub(crate) fn connect(
        pw_fd: OwnedFd,
        node_id: u32,
        max_fps: u32,
        on_frame: FrameCallback,
    ) -> Option<Self> {
        Self::connect_with_props(
            pw_fd,
            node_id,
            max_fps,
            "streamo-screencast",
            c"media.type=Video media.category=Capture media.role=Screen",
            on_frame,
        )
    }

    pub(crate) fn connect_camera(pw_fd: OwnedFd, max_fps: u32, on_frame: FrameCallback) -> Option<Self> {
        Self::connect_with_props(
            pw_fd,
            u32::MAX,
            max_fps,
            "streamo-camera",
            c"media.type=Video media.category=Capture media.role=Camera",
            on_frame,
        )
    }

    fn connect_with_props(
        pw_fd: OwnedFd,
        node_id: u32,
        max_fps: u32,
        stream_label: &str,
        props_str: &CStr,
        on_frame: FrameCallback,
    ) -> Option<Self> {
        let lib = load_pw_lib()?;
        let loop_name = CString::new("streamo-pw").ok()?;
        // SAFETY: `loop_name` es una cadena C válida.
        let thread_loop = unsafe { (lib.pw_thread_loop_new)(loop_name.as_ptr(), std::ptr::null()) };
        if thread_loop.is_null() {
            return None;
        }
        // SAFETY: `thread_loop` es válido.
        let raw_loop = unsafe { (lib.pw_thread_loop_get_loop)(thread_loop) };
        // SAFETY: `raw_loop` pertenece a `thread_loop`.
        let context = unsafe { (lib.pw_context_new)(raw_loop, std::ptr::null_mut(), 0) };
        if context.is_null() {
            // SAFETY: Limpieza en ruta de error.
            unsafe { (lib.pw_thread_loop_destroy)(thread_loop) };
            return None;
        }
        // PipeWire toma posesión del descriptor al conectarse.
        let raw_fd = pw_fd.into_raw_fd();
        // SAFETY: `context` es válido y `raw_fd` es el descriptor PipeWire entregado por el Portal.
        let core = unsafe { (lib.pw_context_connect_fd)(context, raw_fd, std::ptr::null_mut(), 0) };
        if core.is_null() {
            // SAFETY: Limpieza en ruta de error; `pw_context_connect_fd` cierra o no tomó el fd si falla.
            unsafe {
                libc::close(raw_fd);
                (lib.pw_context_destroy)(context);
                (lib.pw_thread_loop_destroy)(thread_loop);
            }
            return None;
        }

        let Ok(stream_name) = CString::new(stream_label) else {
            // SAFETY: Limpieza en ruta de error; `core`, `context` y `thread_loop` son válidos.
            unsafe {
                (lib.pw_core_disconnect)(core);
                (lib.pw_context_destroy)(context);
                (lib.pw_thread_loop_destroy)(thread_loop);
            }
            return None;
        };
        // SAFETY: `props_str` es una cadena C válida terminada en nulo; `pw_stream_new` toma posesión de `props`.
        let props = unsafe { (lib.pw_properties_new_string)(props_str.as_ptr()) };
        // SAFETY: `core`, `stream_name` y `props` son válidos.
        let stream = unsafe { (lib.pw_stream_new)(core, stream_name.as_ptr(), props) };
        if stream.is_null() {
            // SAFETY: Limpieza en ruta de error.
            unsafe {
                (lib.pw_core_disconnect)(core);
                (lib.pw_context_destroy)(context);
                (lib.pw_thread_loop_destroy)(thread_loop);
            }
            return None;
        }

        let mut state = Box::new(StreamState {
            stream_id: NEXT_PW_STREAM_ID.fetch_add(1, Ordering::Relaxed),
            lib,
            stream,
            on_frame,
            format: Mutex::new(None),
            started: Instant::now(),
            target_fps: AtomicU32::new(max_fps.clamp(1, 120)),
            last_accepted_ns: AtomicU64::new(0),
            stopped_code: AtomicI32::new(0),
            had_streaming: AtomicU32::new(0),
            logged_first_frame: AtomicU32::new(0),
            logged_drop: AtomicU32::new(0),
        });
        let mut hook = Box::new(SpaHook { opaque: [0; 48] });
        let events = Box::new(PwStreamEvents {
            version: PW_VERSION_STREAM_EVENTS,
            destroy: None,
            state_changed: Some(on_state_changed),
            control_info: None,
            io_changed: None,
            param_changed: Some(on_param_changed),
            add_buffer: None,
            remove_buffer: None,
            process: Some(on_process),
            drained: None,
            command: None,
            trigger_done: None,
        });

        let state_ptr = (&mut *state as *mut StreamState).cast::<c_void>();
        // SAFETY: `hook`, `events` y `state` viven en `Box` dentro de `PipeWireVideoStream` mientras exista `stream`.
        unsafe { (lib.pw_stream_add_listener)(stream, &mut *hook, &*events, state_ptr) };

        let dmabuf_mods = wait_for_vulkan_dmabuf_modifiers(Duration::from_millis(400));
        let dmabuf_pod = (!dmabuf_mods.is_empty())
            .then(|| build_video_enum_format_pod_with_modifiers(max_fps, Some(&dmabuf_mods)));
        let fallback_pod = build_video_enum_format_pod(max_fps);
        let mut param_ptrs: Vec<*const c_void> = Vec::with_capacity(2);
        if let Some(ref pod) = dmabuf_pod {
            param_ptrs.push(pod.as_ptr().cast());
        }
        param_ptrs.push(fallback_pod.as_ptr().cast());
        let flags = PW_STREAM_FLAG_AUTOCONNECT | PW_STREAM_FLAG_MAP_BUFFERS;
        // SAFETY: `param_ptrs` apunta a `spa_pod` alineados y vivos durante `pw_stream_connect`.
        let rc = unsafe {
            (lib.pw_stream_connect)(
                stream,
                PW_DIRECTION_INPUT,
                node_id,
                flags,
                param_ptrs.as_mut_ptr(),
                param_ptrs.len() as u32,
            )
        };
        log::info!(
            "PipeWire: pw_stream_connect(node_id={node_id}, fps={max_fps}, dmabuf_mods={}) -> rc={rc}",
            dmabuf_mods.len()
        );
        if rc < 0 {
            // SAFETY: Limpieza en ruta de error.
            unsafe {
                (lib.pw_stream_destroy)(stream);
                (lib.pw_core_disconnect)(core);
                (lib.pw_context_destroy)(context);
                (lib.pw_thread_loop_destroy)(thread_loop);
            }
            return None;
        }

        // SAFETY: Arranca el hilo interno del bucle de eventos de PipeWire.
        if unsafe { (lib.pw_thread_loop_start)(thread_loop) } != 0 {
            // SAFETY: Limpieza en ruta de error.
            unsafe {
                (lib.pw_stream_disconnect)(stream);
                (lib.pw_stream_destroy)(stream);
                (lib.pw_core_disconnect)(core);
                (lib.pw_context_destroy)(context);
                (lib.pw_thread_loop_destroy)(thread_loop);
            }
            return None;
        }

        Some(Self {
            lib,
            thread_loop,
            context,
            core,
            stream,
            _hook: hook,
            _events: events,
            state,
        })
    }

    pub(crate) fn set_fps(&self, fps: u32) {
        self.state.target_fps.store(fps.clamp(1, 120), Ordering::Relaxed);
    }

    pub(crate) fn stop(&self) {
        // SAFETY: Bloqueamos el hilo PipeWire para desconectar el stream de forma segura.
        unsafe {
            (self.lib.pw_thread_loop_lock)(self.thread_loop);
            (self.lib.pw_stream_disconnect)(self.stream);
            (self.lib.pw_thread_loop_unlock)(self.thread_loop);
        }
    }

    pub(crate) fn stopped_by_system(&self) -> Option<isize> {
        let code = self.state.stopped_code.load(Ordering::Relaxed);
        (code != 0).then_some(code as isize)
    }
}

impl Drop for PipeWireVideoStream {
    fn drop(&mut self) {
        // SAFETY: Bloqueamos el hilo PipeWire para destruir stream/core/context en orden seguro.
        unsafe {
            (self.lib.pw_thread_loop_lock)(self.thread_loop);
            (self.lib.pw_stream_disconnect)(self.stream);
            (self.lib.pw_stream_destroy)(self.stream);
            (self.lib.pw_core_disconnect)(self.core);
            (self.lib.pw_context_destroy)(self.context);
            (self.lib.pw_thread_loop_unlock)(self.thread_loop);
            (self.lib.pw_thread_loop_stop)(self.thread_loop);
            (self.lib.pw_thread_loop_destroy)(self.thread_loop);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipewire_abi_struct_sizes_match_headers() {
        assert_eq!(std::mem::size_of::<PwStreamEvents>(), 96);
        assert_eq!(std::mem::size_of::<SpaHook>(), 48);
        assert_eq!(std::mem::size_of::<SpaBuffer>(), 24);
        assert_eq!(std::mem::size_of::<SpaData>(), 40);
        assert_eq!(std::mem::size_of::<SpaChunk>(), 16);
        assert_eq!(std::mem::size_of::<PwBuffer>(), 40);
    }

    #[test]
    fn builds_aligned_enum_format_pod() {
        let pod = build_video_enum_format_pod(60);
        assert_eq!(pod.len() % 8, 0);
        assert_eq!(read_u32(&pod, 0).unwrap() as usize, pod.len() - 8);
        assert_eq!(read_u32(&pod, 4).unwrap(), SPA_TYPE_OBJECT);
        assert_eq!(read_u32(&pod, 8).unwrap(), SPA_TYPE_OBJECT_FORMAT);
        assert_eq!(read_u32(&pod, 12).unwrap(), SPA_PARAM_ENUM_FORMAT);
    }

    #[test]
    fn parses_negotiated_format_pod_and_swizzles_rgba_to_bgra() {
        let mut pod = Vec::new();
        push_u32(&mut pod, 0);
        push_u32(&mut pod, SPA_TYPE_OBJECT);
        push_u32(&mut pod, SPA_TYPE_OBJECT_FORMAT);
        push_u32(&mut pod, SPA_PARAM_FORMAT);
        // format = RGBA
        push_u32(&mut pod, SPA_FORMAT_VIDEO_FORMAT);
        push_u32(&mut pod, 0);
        push_u32(&mut pod, 4);
        push_u32(&mut pod, SPA_TYPE_ID);
        push_u32(&mut pod, SPA_VIDEO_FORMAT_RGBA);
        pad8(&mut pod);
        // size = 2x1
        push_u32(&mut pod, SPA_FORMAT_VIDEO_SIZE);
        push_u32(&mut pod, 0);
        push_u32(&mut pod, 8);
        push_u32(&mut pod, SPA_TYPE_RECTANGLE);
        push_u32(&mut pod, 2);
        push_u32(&mut pod, 1);
        pad8(&mut pod);
        let body = (pod.len() - 8) as u32;
        pod[0..4].copy_from_slice(&body.to_ne_bytes());

        let fmt = parse_video_format_pod(&pod).unwrap();
        assert_eq!(fmt, NegotiatedVideoFormat { spa_format: SPA_VIDEO_FORMAT_RGBA, width: 2, height: 1, modifier: None });

        let pool = FrameBufferPool::new(2, 1, PixelFormat::Bgra8, ColorMatrix::Bt709Video).unwrap();
        let src = [10u8, 20, 30, 200, 40, 50, 60, 255];
        let frame = copy_pipewire_frame(&pool, &src, 8, fmt).unwrap();
        let guard = frame.lock_read().unwrap();
        assert_eq!(guard.plane(0).unwrap().row(0, 8), &[30, 20, 10, 200, 60, 50, 40, 255]);
    }

    #[test]
    fn builds_aligned_buffers_pod_and_accepts_unpadded_last_row() {
        let fmt = NegotiatedVideoFormat { spa_format: SPA_VIDEO_FORMAT_BGRX, width: 2, height: 2, modifier: None };
        let pod = build_video_buffers_pod(fmt);
        assert_eq!(pod.len() % 8, 0);
        assert_eq!(read_u32(&pod, 0).unwrap() as usize, pod.len() - 8);
        assert_eq!(read_u32(&pod, 8).unwrap(), SPA_TYPE_OBJECT_PARAM_BUFFERS);
        assert_eq!(read_u32(&pod, 12).unwrap(), SPA_PARAM_BUFFERS);

        // Stride = 16 bytes (8 bytes píxeles + 8 bytes relleno), pero la última fila
        // no incluye el relleno final: tamaño total = 16 + 8 = 24 bytes (< 16 * 2 = 32).
        let pool = FrameBufferPool::new(2, 2, PixelFormat::Bgra8, ColorMatrix::Bt709Video).unwrap();
        let mut src = vec![0u8; 24];
        src[0..8].copy_from_slice(&[1, 2, 3, 0, 4, 5, 6, 0]);
        src[16..24].copy_from_slice(&[7, 8, 9, 0, 10, 11, 12, 0]);
        let frame = copy_pipewire_frame(&pool, &src, 16, fmt).expect("última fila sin padding");
        assert!(frame.is_opaque(), "BGRx debe marcarse opaco para evitar bucle alfa en CPU");
        let guard = frame.lock_read().unwrap();
        assert_eq!(guard.plane(0).unwrap().row(0, 8), &[1, 2, 3, 0, 4, 5, 6, 0]);
        assert_eq!(guard.plane(0).unwrap().row(1, 8), &[7, 8, 9, 0, 10, 11, 12, 0]);
    }

    #[test]
    fn builds_and_parses_dmabuf_modifier_pods() {
        let mods = [0x0200_0000_0000_0001u64, 0u64];
        let pod = build_video_enum_format_pod_with_modifiers(60, Some(&mods));
        assert_eq!(pod.len() % 8, 0);
        assert_eq!(read_u32(&pod, 0).unwrap() as usize, pod.len() - 8);

        let mut fmt_pod = Vec::new();
        push_u32(&mut fmt_pod, 0);
        push_u32(&mut fmt_pod, SPA_TYPE_OBJECT);
        push_u32(&mut fmt_pod, SPA_TYPE_OBJECT_FORMAT);
        push_u32(&mut fmt_pod, SPA_PARAM_FORMAT);
        push_u32(&mut fmt_pod, SPA_FORMAT_VIDEO_FORMAT);
        push_u32(&mut fmt_pod, 0);
        push_u32(&mut fmt_pod, 4);
        push_u32(&mut fmt_pod, SPA_TYPE_ID);
        push_u32(&mut fmt_pod, SPA_VIDEO_FORMAT_BGRX);
        pad8(&mut fmt_pod);
        push_u32(&mut fmt_pod, SPA_FORMAT_VIDEO_MODIFIER);
        push_u32(&mut fmt_pod, 0);
        push_u32(&mut fmt_pod, 8);
        push_u32(&mut fmt_pod, SPA_TYPE_LONG);
        push_u64(&mut fmt_pod, 0x0200_0000_0000_0001);
        pad8(&mut fmt_pod);
        push_u32(&mut fmt_pod, SPA_FORMAT_VIDEO_SIZE);
        push_u32(&mut fmt_pod, 0);
        push_u32(&mut fmt_pod, 8);
        push_u32(&mut fmt_pod, SPA_TYPE_RECTANGLE);
        push_u32(&mut fmt_pod, 2560);
        push_u32(&mut fmt_pod, 1440);
        pad8(&mut fmt_pod);
        let body = (fmt_pod.len() - 8) as u32;
        fmt_pod[0..4].copy_from_slice(&body.to_ne_bytes());

        let parsed = parse_video_format_pod(&fmt_pod).expect("formato DMA-BUF");
        assert_eq!(
            parsed,
            NegotiatedVideoFormat {
                spa_format: SPA_VIDEO_FORMAT_BGRX,
                width: 2560,
                height: 1440,
                modifier: Some(0x0200_0000_0000_0001),
            }
        );
        let buf_pod = build_video_buffers_pod(parsed);
        assert_eq!(buf_pod.len() % 8, 0);
    }
}
