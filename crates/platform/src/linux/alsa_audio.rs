//! Captura de dispositivos ALSA en Linux mediante `dlopen("libasound.so.2")`.
//!
//! Enumera dispositivos PCM de entrada con `snd_device_name_hint` y captura en un
//! hilo dedicado con `snd_pcm_readi` (FLOAT_LE con respaldo S16_LE y recuperación XRUN).

use crate::audio_sources::AudioSourceDevice;
use crate::linux::audio::{AudioCallback, MonotonicSampleClock};
use crate::linux::process::{ThreadQos, set_thread_qos};
use std::ffi::{CStr, CString, c_char, c_int, c_long, c_uint, c_ulong, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::{Duration, Instant};

const SND_PCM_STREAM_CAPTURE: c_int = 1;
const SND_PCM_FORMAT_S16_LE: c_int = 2;
const SND_PCM_FORMAT_FLOAT_LE: c_int = 14;
const SND_PCM_ACCESS_RW_INTERLEAVED: c_int = 3;

const TARGET_RATE: u32 = 48_000;
const PERIOD_FRAMES: usize = 480;

enum SndPcm {}

struct AlsaLib {
    _handle: *mut c_void,
    device_name_hint: unsafe extern "C" fn(c_int, *const c_char, *mut *mut *mut c_void) -> c_int,
    device_name_free_hint: unsafe extern "C" fn(*mut *mut c_void) -> c_int,
    device_name_get_hint: unsafe extern "C" fn(*const c_void, *const c_char) -> *mut c_char,
    pcm_open: unsafe extern "C" fn(*mut *mut SndPcm, *const c_char, c_int, c_int) -> c_int,
    pcm_close: unsafe extern "C" fn(*mut SndPcm) -> c_int,
    pcm_set_params: unsafe extern "C" fn(*mut SndPcm, c_int, c_int, c_uint, c_uint, c_int, c_uint) -> c_int,
    pcm_prepare: unsafe extern "C" fn(*mut SndPcm) -> c_int,
    pcm_readi: unsafe extern "C" fn(*mut SndPcm, *mut c_void, c_ulong) -> c_long,
    pcm_recover: unsafe extern "C" fn(*mut SndPcm, c_int, c_int) -> c_int,
}

// SAFETY: `AlsaLib` sólo almacena punteros a símbolos de `libasound.so.2` cargados con `dlopen`.
unsafe impl Send for AlsaLib {}
// SAFETY: ver arriba.
unsafe impl Sync for AlsaLib {}

unsafe fn load_sym<T>(handle: *mut c_void, name: &'static [u8]) -> Option<T> {
    // SAFETY: `handle` es un handle válido de `dlopen` y `name` termina en `\0`.
    let sym = unsafe { libc::dlsym(handle, name.as_ptr().cast()) };
    if sym.is_null() {
        return None;
    }
    // SAFETY: el llamador garantiza que `T` coincide con la firma C del símbolo.
    Some(unsafe { std::mem::transmute_copy(&sym) })
}

fn alsa_lib() -> Option<&'static AlsaLib> {
    static LIB: OnceLock<Option<AlsaLib>> = OnceLock::new();
    LIB.get_or_init(|| {
        let mut handle = std::ptr::null_mut();
        for &name in &[b"libasound.so.2\0".as_slice(), b"libasound.so\0".as_slice()] {
            // SAFETY: `name` termina en NUL y flags válidos.
            handle = unsafe { libc::dlopen(name.as_ptr().cast(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            if !handle.is_null() {
                break;
            }
        }
        if handle.is_null() {
            return None;
        }
        // SAFETY: los símbolos corresponden a la ABI pública de `libasound.so.2`.
        unsafe {
            Some(AlsaLib {
                _handle: handle,
                device_name_hint: load_sym(handle, b"snd_device_name_hint\0")?,
                device_name_free_hint: load_sym(handle, b"snd_device_name_free_hint\0")?,
                device_name_get_hint: load_sym(handle, b"snd_device_name_get_hint\0")?,
                pcm_open: load_sym(handle, b"snd_pcm_open\0")?,
                pcm_close: load_sym(handle, b"snd_pcm_close\0")?,
                pcm_set_params: load_sym(handle, b"snd_pcm_set_params\0")?,
                pcm_prepare: load_sym(handle, b"snd_pcm_prepare\0")?,
                pcm_readi: load_sym(handle, b"snd_pcm_readi\0")?,
                pcm_recover: load_sym(handle, b"snd_pcm_recover\0")?,
            })
        }
    })
    .as_ref()
}

unsafe fn get_hint_string(lib: &AlsaLib, hint: *const c_void, id: &'static CStr) -> Option<String> {
    // SAFETY: `hint` es un elemento no nulo devuelto por `snd_device_name_hint`.
    let raw = unsafe { (lib.device_name_get_hint)(hint, id.as_ptr()) };
    if raw.is_null() {
        return None;
    }
    // SAFETY: `raw` es una cadena C válida asignada por ALSA con `malloc`.
    let s = unsafe { CStr::from_ptr(raw) }.to_string_lossy().trim().to_string();
    // SAFETY: `snd_device_name_get_hint` exige liberar el puntero con `libc::free`.
    unsafe { libc::free(raw.cast()) };
    (!s.is_empty()).then_some(s)
}

/// Enumera los dispositivos PCM de captura ALSA disponibles.
pub(crate) fn list_alsa_devices() -> Vec<AudioSourceDevice> {
    let Some(lib) = alsa_lib() else {
        return Vec::new();
    };
    let mut hints: *mut *mut c_void = std::ptr::null_mut();
    // SAFETY: `hints` es un puntero de salida válido para `snd_device_name_hint`.
    if unsafe { (lib.device_name_hint)(-1, c"pcm".as_ptr(), &mut hints) } != 0 || hints.is_null() {
        return vec![AudioSourceDevice {
            id: "default".into(),
            name: "Default ALSA Device".into(),
            detail: "default".into(),
        }];
    }

    let mut out = Vec::new();
    let mut cur = hints;
    // SAFETY: `hints` es un array terminado en NULL devuelto por ALSA.
    while unsafe { !(*cur).is_null() } {
        // SAFETY: `*cur` es un elemento válido del array.
        let hint = unsafe { *cur };
        // SAFETY: `hint` es válido hasta `snd_device_name_free_hint`.
        let ioid = unsafe { get_hint_string(lib, hint, c"IOID") };
        if ioid.as_deref() != Some("Output")
            // SAFETY: `hint` es válido hasta `snd_device_name_free_hint`.
            && let Some(name_id) = unsafe { get_hint_string(lib, hint, c"NAME") }
            && name_id != "null"
        {
            // SAFETY: ver arriba.
            let desc = unsafe { get_hint_string(lib, hint, c"DESC") }
                .map(|d| d.lines().next().unwrap_or(&d).trim().to_string())
                .filter(|d| !d.is_empty())
                .unwrap_or_else(|| name_id.clone());
            out.push(AudioSourceDevice { id: name_id.clone(), name: desc, detail: name_id });
        }
        // SAFETY: avanzamos al siguiente puntero del array terminado en NULL.
        cur = unsafe { cur.add(1) };
    }
    // SAFETY: `hints` fue asignado por `snd_device_name_hint`.
    unsafe { (lib.device_name_free_hint)(hints) };

    if let Some(pos) = out.iter().position(|d| d.id == "default") {
        let first = out.remove(pos);
        out.insert(0, first);
    } else {
        out.insert(
            0,
            AudioSourceDevice {
                id: "default".into(),
                name: "Default ALSA Device".into(),
                detail: "default".into(),
            },
        );
    }
    out
}

/// Stream de captura ALSA en hilo dedicado.
pub(crate) struct AlsaAudioStream {
    stop_flag: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    thread: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl AlsaAudioStream {
    pub(crate) fn start(device_id: &str, callback: AudioCallback) -> Option<Self> {
        let lib = alsa_lib()?;
        let dev = if device_id.trim().is_empty() { "default" } else { device_id.trim() };
        let dev_cstr = CString::new(dev).ok()?;
        let stop_flag = Arc::new(AtomicBool::new(false));
        let running = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::sync_channel::<bool>(1);

        let stop_t = stop_flag.clone();
        let running_t = running.clone();
        let dev_log = dev.to_string();

        let thread = std::thread::Builder::new()
            .name("streamo-alsa".into())
            .spawn(move || {
                set_thread_qos(ThreadQos::UserInteractive);
                let mut pcm: *mut SndPcm = std::ptr::null_mut();
                // SAFETY: `pcm` y `dev_cstr` son válidos.
                let rc = unsafe { (lib.pcm_open)(&mut pcm, dev_cstr.as_ptr(), SND_PCM_STREAM_CAPTURE, 0) };
                if rc < 0 || pcm.is_null() {
                    log::warn!("ALSA: no se pudo abrir `{dev_log}` (rc={rc})");
                    let _ = ready_tx.send(false);
                    return;
                }

                // Intentar FLOAT_LE/S16_LE en estéreo y, si el dispositivo es mono (p. ej. micrófono USB), caer a 1 canal.
                let configs = [
                    (SND_PCM_FORMAT_FLOAT_LE, true, 2u32),
                    (SND_PCM_FORMAT_S16_LE, false, 2u32),
                    (SND_PCM_FORMAT_FLOAT_LE, true, 1u32),
                    (SND_PCM_FORMAT_S16_LE, false, 1u32),
                ];
                let mut negotiated: Option<(bool, u32)> = None;
                for (fmt, is_f32, ch) in configs {
                    // SAFETY: `pcm` es un handle ALSA abierto.
                    let prc = unsafe {
                        (lib.pcm_set_params)(
                            pcm,
                            fmt,
                            SND_PCM_ACCESS_RW_INTERLEAVED,
                            ch,
                            TARGET_RATE,
                            1,
                            20_000,
                        )
                    };
                    if prc >= 0 {
                        negotiated = Some((is_f32, ch));
                        break;
                    }
                }
                let Some((use_float, channels)) = negotiated else {
                    log::warn!("ALSA: snd_pcm_set_params falló en `{dev_log}`");
                    // SAFETY: limpieza en ruta de error.
                    unsafe { (lib.pcm_close)(pcm) };
                    let _ = ready_tx.send(false);
                    return;
                };
                // SAFETY: `pcm` configurado, listo para preparar.
                let _ = unsafe { (lib.pcm_prepare)(pcm) };
                running_t.store(true, Ordering::Release);
                let _ = ready_tx.send(true);

                let ch_usize = channels as usize;
                let mut clock = MonotonicSampleClock::new(TARGET_RATE);
                let mut f32_buf = vec![0.0f32; PERIOD_FRAMES * ch_usize];
                let mut i16_buf = vec![0i16; PERIOD_FRAMES * ch_usize];
                let latency = Duration::from_millis(20);

                while !stop_t.load(Ordering::Relaxed) {
                    let read_frames = if use_float {
                        // SAFETY: `f32_buf` tiene capacidad para `PERIOD_FRAMES * ch_usize` muestras f32.
                        unsafe { (lib.pcm_readi)(pcm, f32_buf.as_mut_ptr().cast(), PERIOD_FRAMES as c_ulong) }
                    } else {
                        // SAFETY: `i16_buf` tiene capacidad para `PERIOD_FRAMES * ch_usize` muestras i16.
                        unsafe { (lib.pcm_readi)(pcm, i16_buf.as_mut_ptr().cast(), PERIOD_FRAMES as c_ulong) }
                    };
                    if read_frames < 0 {
                        // SAFETY: recuperación de XRUN / suspensión ALSA.
                        let rec = unsafe { (lib.pcm_recover)(pcm, read_frames as c_int, 1) };
                        if rec < 0 {
                            log::warn!("ALSA: lectura interrumpida en `{dev_log}` (rc={rec})");
                            break;
                        }
                        continue;
                    }
                    let frames = read_frames as usize;
                    if frames == 0 {
                        continue;
                    }
                    let count = frames * ch_usize;
                    if !use_float {
                        for i in 0..count {
                            f32_buf[i] = i16_buf[i] as f32 / 32768.0;
                        }
                    }
                    let ts = clock.timestamp_for(frames, Instant::now(), latency);
                    callback(&f32_buf[..count], ch_usize, TARGET_RATE, Some(ts));
                }

                running_t.store(false, Ordering::Release);
                // SAFETY: cerramos `pcm` al salir del hilo.
                unsafe { (lib.pcm_close)(pcm) };
            })
            .ok()?;

        match ready_rx.recv_timeout(Duration::from_secs(2)) {
            Ok(true) => Some(Self { stop_flag, running, thread: std::sync::Mutex::new(Some(thread)) }),
            _ => {
                stop_flag.store(true, Ordering::Relaxed);
                let _ = thread.join();
                None
            }
        }
    }

    pub(crate) fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    pub(crate) fn stop(&self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Ok(mut guard) = self.thread.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for AlsaAudioStream {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alsa_enumeration_does_not_panic() {
        let _ = list_alsa_devices();
    }
}
