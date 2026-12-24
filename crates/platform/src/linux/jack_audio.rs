//! Cliente de entrada JACK en Linux mediante `dlopen("libjack.so.0")`.
//!
//! Registra dos puertos de entrada de audio (`in_1`, `in_2`) y transfiere las
//! muestras desde el callback en tiempo real de JACK a un hilo consumidor
//! mediante un anillo SPSC libre de cerrojos y sin asignaciones.

use crate::audio_sources::AudioSourceDevice;
use crate::linux::audio::{AudioCallback, MonotonicSampleClock};
use crate::linux::process::{ThreadQos, set_thread_qos};
use std::ffi::{CStr, CString, c_char, c_int, c_ulong, c_void};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const JACK_NO_START_SERVER: c_int = 0x01;
const JACK_PORT_IS_INPUT: c_ulong = 0x01;
const JACK_PORT_IS_OUTPUT: c_ulong = 0x02;
const JACK_PORT_IS_PHYSICAL: c_ulong = 0x04;

/// Capacidad del anillo SPSC (potencia de dos, ~682 ms a 48 kHz estéreo).
const RING_CAP: usize = 65_536;
const RING_MASK: usize = RING_CAP - 1;

enum JackClient {}
enum JackPort {}

type JackProcessCb = unsafe extern "C" fn(nframes: u32, arg: *mut c_void) -> c_int;
type JackShutdownCb = unsafe extern "C" fn(arg: *mut c_void);

struct JackLib {
    _handle: *mut c_void,
    client_open: unsafe extern "C" fn(*const c_char, c_int, *mut c_int) -> *mut JackClient,
    client_close: unsafe extern "C" fn(*mut JackClient) -> c_int,
    activate: unsafe extern "C" fn(*mut JackClient) -> c_int,
    deactivate: unsafe extern "C" fn(*mut JackClient) -> c_int,
    get_sample_rate: unsafe extern "C" fn(*mut JackClient) -> u32,
    port_register: unsafe extern "C" fn(*mut JackClient, *const c_char, *const c_char, c_ulong, c_ulong) -> *mut JackPort,
    port_name: unsafe extern "C" fn(*const JackPort) -> *const c_char,
    port_get_buffer: unsafe extern "C" fn(*mut JackPort, u32) -> *mut c_void,
    set_process_callback: unsafe extern "C" fn(*mut JackClient, JackProcessCb, *mut c_void) -> c_int,
    on_shutdown: unsafe extern "C" fn(*mut JackClient, JackShutdownCb, *mut c_void),
    get_ports: unsafe extern "C" fn(*mut JackClient, *const c_char, *const c_char, c_ulong) -> *mut *const c_char,
    connect: unsafe extern "C" fn(*mut JackClient, *const c_char, *const c_char) -> c_int,
    free: unsafe extern "C" fn(*mut c_void),
}

// SAFETY: `JackLib` sólo contiene punteros de función inmutables cargados con `dlopen`.
unsafe impl Send for JackLib {}
// SAFETY: ver arriba.
unsafe impl Sync for JackLib {}

unsafe fn load_sym<T>(handle: *mut c_void, name: &'static [u8]) -> Option<T> {
    // SAFETY: `handle` es un handle válido de `dlopen` y `name` termina en `\0`.
    let sym = unsafe { libc::dlsym(handle, name.as_ptr().cast()) };
    if sym.is_null() {
        return None;
    }
    // SAFETY: el llamador garantiza que `T` coincide con la firma C del símbolo.
    Some(unsafe { std::mem::transmute_copy(&sym) })
}

fn jack_lib() -> Option<&'static JackLib> {
    static LIB: OnceLock<Option<JackLib>> = OnceLock::new();
    LIB.get_or_init(|| {
        let mut handle = std::ptr::null_mut();
        for &name in &[
            b"/usr/lib/pipewire-0.3/jack/libjack.so.0\0".as_slice(),
            b"/usr/lib64/pipewire-0.3/jack/libjack.so.0\0".as_slice(),
            b"/usr/lib/x86_64-linux-gnu/pipewire-0.3/jack/libjack.so.0\0".as_slice(),
            b"libjack.so.0\0".as_slice(),
            b"libjack.so\0".as_slice(),
        ] {
            // SAFETY: `name` termina en NUL y flags válidos.
            handle = unsafe { libc::dlopen(name.as_ptr().cast(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            if !handle.is_null() {
                break;
            }
        }
        if handle.is_null() {
            return None;
        }
        // SAFETY: los nombres coinciden con la ABI pública de `libjack.so.0`.
        unsafe {
            Some(JackLib {
                _handle: handle,
                client_open: load_sym(handle, b"jack_client_open\0")?,
                client_close: load_sym(handle, b"jack_client_close\0")?,
                activate: load_sym(handle, b"jack_activate\0")?,
                deactivate: load_sym(handle, b"jack_deactivate\0")?,
                get_sample_rate: load_sym(handle, b"jack_get_sample_rate\0")?,
                port_register: load_sym(handle, b"jack_port_register\0")?,
                port_name: load_sym(handle, b"jack_port_name\0")?,
                port_get_buffer: load_sym(handle, b"jack_port_get_buffer\0")?,
                set_process_callback: load_sym(handle, b"jack_set_process_callback\0")?,
                on_shutdown: load_sym(handle, b"jack_on_shutdown\0")?,
                get_ports: load_sym(handle, b"jack_get_ports\0")?,
                connect: load_sym(handle, b"jack_connect\0")?,
                free: load_sym(handle, b"jack_free\0")?,
            })
        }
    })
    .as_ref()
}

/// Anillo SPSC libre de cerrojos (escritor único en callback RT de JACK, lector único en hilo consumidor).
struct SpscRing {
    buf: Box<[std::cell::UnsafeCell<f32>]>,
    write: AtomicUsize,
    read: AtomicUsize,
}

// SAFETY: garantizado por disciplina SPSC (el productor sólo escribe en `[write..read+cap]` y
// publica con `Release`; el consumidor sólo lee en `[read..write]` tras `Acquire`).
unsafe impl Send for SpscRing {}
// SAFETY: ver arriba.
unsafe impl Sync for SpscRing {}

impl SpscRing {
    fn new() -> Self {
        let mut v = Vec::with_capacity(RING_CAP);
        for _ in 0..RING_CAP {
            v.push(std::cell::UnsafeCell::new(0.0));
        }
        Self { buf: v.into_boxed_slice(), write: AtomicUsize::new(0), read: AtomicUsize::new(0) }
    }

    fn push_stereo(&self, left: &[f32], right: &[f32]) {
        let frames = left.len().min(right.len());
        let mut w = self.write.load(Ordering::Relaxed);
        let r = self.read.load(Ordering::Acquire);
        let free = RING_CAP.saturating_sub(w.wrapping_sub(r));
        let to_write_frames = frames.min(free / 2);
        for i in 0..to_write_frames {
            // SAFETY: acceso exclusivo del productor a las ranuras libres del anillo.
            unsafe {
                *self.buf[w & RING_MASK].get() = left[i];
                *self.buf[(w + 1) & RING_MASK].get() = right[i];
            }
            w = w.wrapping_add(2);
        }
        self.write.store(w, Ordering::Release);
    }

    fn pop_into(&self, out: &mut Vec<f32>, max_samples: usize) -> usize {
        out.clear();
        let w = self.write.load(Ordering::Acquire);
        let mut r = self.read.load(Ordering::Relaxed);
        let avail = w.wrapping_sub(r) & !1;
        let take = avail.min(max_samples & !1);
        for _ in 0..take {
            // SAFETY: acceso exclusivo del consumidor a las ranuras ya publicadas.
            let sample = unsafe { *self.buf[r & RING_MASK].get() };
            out.push(sample);
            r = r.wrapping_add(1);
        }
        self.read.store(r, Ordering::Release);
        take
    }
}

struct JackRtState {
    lib: &'static JackLib,
    port_l: *mut JackPort,
    port_r: *mut JackPort,
    ring: Arc<SpscRing>,
    running: Arc<AtomicBool>,
}

// SAFETY: sólo se accede desde los callbacks del hilo RT de JACK.
unsafe impl Send for JackRtState {}

unsafe extern "C" fn jack_process_cb(nframes: u32, arg: *mut c_void) -> c_int {
    crate::from_system_or(0, || {
        if arg.is_null() || nframes == 0 {
            return 0;
        }
        // SAFETY: `arg` es el puntero a `JackRtState` vivo mientras el cliente JACK está activo.
        let st = unsafe { &*arg.cast::<JackRtState>() };
        // SAFETY: `port_l` y `port_r` son puertos JACK válidos de este cliente.
        let ptr_l = unsafe { (st.lib.port_get_buffer)(st.port_l, nframes).cast::<f32>() };
        // SAFETY: ver arriba.
        let ptr_r = unsafe { (st.lib.port_get_buffer)(st.port_r, nframes).cast::<f32>() };
        if ptr_l.is_null() || ptr_r.is_null() {
            return 0;
        }
        // SAFETY: JACK garantiza `nframes` muestras float32 contiguas en cada puerto.
        let left = unsafe { std::slice::from_raw_parts(ptr_l, nframes as usize) };
        // SAFETY: ver arriba.
        let right = unsafe { std::slice::from_raw_parts(ptr_r, nframes as usize) };
        st.ring.push_stereo(left, right);
        0
    })
}

unsafe extern "C" fn jack_shutdown_cb(arg: *mut c_void) {
    crate::from_system(|| {
        if arg.is_null() {
            return;
        }
        // SAFETY: `arg` es el puntero a `JackRtState` vivo mientras el cliente JACK existe.
        let st = unsafe { &*arg.cast::<JackRtState>() };
        st.running.store(false, Ordering::Release);
    });
}

/// Enumera clientes/puertos de salida JACK disponibles (autoconexión física primero).
pub(crate) fn list_jack_devices() -> Vec<AudioSourceDevice> {
    let mut out = vec![
        AudioSourceDevice {
            id: "system".into(),
            name: "JACK Physical Capture (Auto-connect)".into(),
            detail: "Auto-connect to physical capture ports".into(),
        },
        AudioSourceDevice {
            id: "manual".into(),
            name: "JACK Input Client (Manual Routing)".into(),
            detail: "Connect ports in qpwgraph / Carla / Patchage".into(),
        },
    ];
    let Some(lib) = jack_lib() else {
        return out;
    };
    let mut status: c_int = 0;
    // SAFETY: cliente efímero sin arrancar servidor JACK si no está corriendo.
    let client = unsafe { (lib.client_open)(c"StreamoProbe".as_ptr(), JACK_NO_START_SERVER, &mut status) };
    if client.is_null() {
        return out;
    }
    // SAFETY: `client` es válido; consulta puertos de salida de audio disponibles.
    let ports = unsafe {
        (lib.get_ports)(client, std::ptr::null(), c"32 bit float mono audio".as_ptr(), JACK_PORT_IS_OUTPUT)
    };
    if !ports.is_null() {
        let mut cur = ports;
        // SAFETY: `ports` es un array terminado en NULL devuelto por JACK.
        while unsafe { !(*cur).is_null() } {
            // SAFETY: `*cur` es una cadena C válida.
            let name = unsafe { CStr::from_ptr(*cur) }.to_string_lossy().to_string();
            let prefix = name.split(':').next().unwrap_or(&name).to_string();
            if !prefix.is_empty()
                && !prefix.eq_ignore_ascii_case("StreamoProbe")
                && !out.iter().any(|d| d.id == prefix)
            {
                out.push(AudioSourceDevice {
                    id: prefix.clone(),
                    name: format!("JACK: {prefix}"),
                    detail: name,
                });
            }
            // SAFETY: avanzamos en el array terminado en NULL.
            cur = unsafe { cur.add(1) };
        }
        // SAFETY: `ports` fue asignado por `jack_get_ports`.
        unsafe { (lib.free)(ports.cast()) };
    }
    // SAFETY: cerramos el cliente efímero.
    unsafe { (lib.client_close)(client) };
    out
}

/// Cliente JACK activo con puertos estéreo `in_1` / `in_2`.
pub(crate) struct JackAudioStream {
    lib: &'static JackLib,
    client: *mut JackClient,
    rt_state_ptr: *mut JackRtState,
    stop_flag: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    stopped: AtomicBool,
    thread: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}

// SAFETY: `JackAudioStream` cierra el cliente JACK y el hilo consumidor de forma sincronizada.
unsafe impl Send for JackAudioStream {}
// SAFETY: ver arriba.
unsafe impl Sync for JackAudioStream {}

impl JackAudioStream {
    pub(crate) fn start(target_id: &str, callback: AudioCallback) -> Option<Self> {
        let lib = jack_lib()?;
        let client_name = CString::new("Streamo JACK In").ok()?;
        let mut status: c_int = 0;
        // SAFETY: `client_name` es una cadena C válida.
        let client = unsafe { (lib.client_open)(client_name.as_ptr(), JACK_NO_START_SERVER, &mut status) };
        if client.is_null() {
            log::warn!("JACK: no se pudo abrir cliente (status=0x{status:x})");
            return None;
        }
        let audio_type = c"32 bit float mono audio";
        // SAFETY: `client` es válido.
        let port_l = unsafe { (lib.port_register)(client, c"in_1".as_ptr(), audio_type.as_ptr(), JACK_PORT_IS_INPUT, 0) };
        // SAFETY: `client` es válido.
        let port_r = unsafe { (lib.port_register)(client, c"in_2".as_ptr(), audio_type.as_ptr(), JACK_PORT_IS_INPUT, 0) };
        if port_l.is_null() || port_r.is_null() {
            // SAFETY: limpieza en ruta de error.
            unsafe { (lib.client_close)(client) };
            return None;
        }
        // SAFETY: `client` es válido.
        let sample_rate = unsafe { (lib.get_sample_rate)(client) }.max(8_000);
        let ring = Arc::new(SpscRing::new());
        let running = Arc::new(AtomicBool::new(true));
        let stop_flag = Arc::new(AtomicBool::new(false));

        let rt_state = Box::new(JackRtState {
            lib,
            port_l,
            port_r,
            ring: ring.clone(),
            running: running.clone(),
        });
        let rt_state_ptr = Box::into_raw(rt_state);

        // SAFETY: `rt_state_ptr` vive hasta después de `jack_deactivate` + `jack_client_close`.
        unsafe {
            (lib.set_process_callback)(client, jack_process_cb, rt_state_ptr.cast());
            (lib.on_shutdown)(client, jack_shutdown_cb, rt_state_ptr.cast());
        }
        // SAFETY: activamos el cliente JACK tras registrar puertos y callbacks.
        if unsafe { (lib.activate)(client) } != 0 {
            // SAFETY: limpieza en ruta de error.
            unsafe {
                (lib.client_close)(client);
                drop(Box::from_raw(rt_state_ptr));
            }
            return None;
        }

        // Autoconexión opcional si `target_id` no es `"manual"`.
        let trimmed = target_id.trim();
        if !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("manual") {
            let flags = if trimmed.eq_ignore_ascii_case("system") {
                JACK_PORT_IS_PHYSICAL | JACK_PORT_IS_OUTPUT
            } else {
                JACK_PORT_IS_OUTPUT
            };
            let pattern = if trimmed.eq_ignore_ascii_case("system") {
                None
            } else {
                CString::new(format!("^{trimmed}:")).ok()
            };
            let pat_ptr = pattern.as_ref().map_or(std::ptr::null(), |p| p.as_ptr());
            // SAFETY: `client` está activo y `pat_ptr` es NULL o una cadena C válida.
            let src_ports = unsafe { (lib.get_ports)(client, pat_ptr, audio_type.as_ptr(), flags) };
            if !src_ports.is_null() {
                // SAFETY: `port_l` y `port_r` son puertos registrados de `client`.
                let dst_l = unsafe { (lib.port_name)(port_l) };
                // SAFETY: ver arriba.
                let dst_r = unsafe { (lib.port_name)(port_r) };
                // SAFETY: leemos hasta los 2 primeros puertos del array terminado en NULL.
                unsafe {
                    if !(*src_ports).is_null() && !dst_l.is_null() {
                        let _ = (lib.connect)(client, *src_ports, dst_l);
                        let second = *src_ports.add(1);
                        if !second.is_null() && !dst_r.is_null() {
                            let _ = (lib.connect)(client, second, dst_r);
                        } else if !dst_r.is_null() {
                            let _ = (lib.connect)(client, *src_ports, dst_r);
                        }
                    }
                    (lib.free)(src_ports.cast());
                }
            }
        }

        let stop_t = stop_flag.clone();
        let running_t = running.clone();
        let thread = match std::thread::Builder::new()
            .name("streamo-jack".into())
            .spawn(move || {
                set_thread_qos(ThreadQos::UserInteractive);
                let mut clock = MonotonicSampleClock::new(sample_rate);
                let mut scratch = Vec::with_capacity(4096);
                let latency = Duration::from_millis(10);
                while !stop_t.load(Ordering::Relaxed) && running_t.load(Ordering::Acquire) {
                    let n = ring.pop_into(&mut scratch, 2048);
                    if n >= 2 {
                        let frames = n / 2;
                        let ts = clock.timestamp_for(frames, Instant::now(), latency);
                        callback(&scratch[..n], 2, sample_rate, Some(ts));
                    } else {
                        std::thread::sleep(Duration::from_millis(3));
                    }
                }
            }) {
            Ok(t) => t,
            Err(e) => {
                log::warn!("No se pudo lanzar el hilo consumidor de JACK: {e}");
                // SAFETY: desactivamos y cerramos `client` antes de liberar `rt_state_ptr`.
                unsafe {
                    (lib.deactivate)(client);
                    (lib.client_close)(client);
                    drop(Box::from_raw(rt_state_ptr));
                }
                return None;
            }
        };

        Some(Self {
            lib,
            client,
            rt_state_ptr,
            stop_flag,
            running,
            stopped: AtomicBool::new(false),
            thread: std::sync::Mutex::new(Some(thread)),
        })
    }

    pub(crate) fn is_running(&self) -> bool {
        !self.stopped.load(Ordering::Relaxed) && self.running.load(Ordering::Acquire)
    }

    pub(crate) fn stop(&self) {
        if self.stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        self.stop_flag.store(true, Ordering::Relaxed);
        self.running.store(false, Ordering::Release);
        if let Ok(mut guard) = self.thread.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
        // SAFETY: desactivamos y cerramos el cliente JACK antes de liberar `rt_state_ptr`.
        unsafe {
            let _ = (self.lib.deactivate)(self.client);
            let _ = (self.lib.client_close)(self.client);
            drop(Box::from_raw(self.rt_state_ptr));
        }
    }
}

impl Drop for JackAudioStream {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spsc_ring_preserves_stereo_samples() {
        let ring = SpscRing::new();
        let l = [0.25f32, 0.5, -0.25, -0.5];
        let r = [0.1f32, 0.2, 0.3, 0.4];
        ring.push_stereo(&l, &r);
        let mut out = Vec::new();
        let n = ring.pop_into(&mut out, 64);
        assert_eq!(n, 8);
        assert_eq!(out, vec![0.25, 0.1, 0.5, 0.2, -0.25, 0.3, -0.5, 0.4]);
    }

    #[test]
    fn jack_enumeration_does_not_panic() {
        let devices = list_jack_devices();
        assert!(devices.len() >= 2);
    }
}
