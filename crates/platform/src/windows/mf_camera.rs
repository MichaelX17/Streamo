//! Captura de cámaras web en Windows 10/11 mediante Media Foundation (`IMFSourceReader`).

use crate::frame::{ColorMatrix, FrameBuffer, FrameBufferPool, PixelFormat};
use crate::pixel_convert::{
    bgr24_to_bgra8, copy_bgra8_into, copy_nv12_into, mjpeg_to_bgra8, score_camera_mode,
    unpack_u32_pair, yuyv_to_nv12,
};
use crate::windows::capture::{Device, FrameCallback};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFAttributes, IMFMediaSource, IMFMediaType, IMFSample, IMFSourceReader,
    MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
    MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK, MF_MT_DEFAULT_STRIDE,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_SUBTYPE, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED,
    MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR, MF_VERSION, MFCreateAttributes,
    MFCreateSourceReaderFromMediaSource, MFEnumDeviceSources, MFSTARTUP_NOSOCKET, MFShutdown,
    MFStartup, MFVideoFormat_ARGB32, MFVideoFormat_MJPG, MFVideoFormat_NV12, MFVideoFormat_RGB24,
    MFVideoFormat_RGB32, MFVideoFormat_YUY2,
};
use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::core::{GUID, PWSTR};

/// Guardia RAII para inicializar COM y Media Foundation en un hilo.
struct MfGuard {
    com_init: bool,
    mf_init: bool,
}

impl MfGuard {
    fn init() -> Option<Self> {
        // SAFETY: Inicializa COM multihilo en este hilo.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let com_init = hr == S_OK || hr == S_FALSE;
        if !com_init && hr != RPC_E_CHANGED_MODE {
            return None;
        }
        // SAFETY: `MFStartup` es ref-counted internamente por Media Foundation.
        if unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }.is_err() {
            if com_init {
                // SAFETY: Emparejado con `CoInitializeEx` exitoso arriba.
                unsafe { CoUninitialize() };
            }
            return None;
        }
        Some(Self { com_init, mf_init: true })
    }
}

impl Drop for MfGuard {
    fn drop(&mut self) {
        if self.mf_init {
            // SAFETY: Emparejado 1:1 con `MFStartup`.
            let _ = unsafe { MFShutdown() };
        }
        if self.com_init {
            // SAFETY: Emparejado 1:1 con `CoInitializeEx`.
            unsafe { CoUninitialize() };
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MfPixelKind {
    Nv12,
    Yuy2,
    Mjpg,
    Rgb32,
    Rgb24,
}

impl MfPixelKind {
    fn from_subtype(guid: GUID) -> Option<(Self, u8)> {
        if guid == MFVideoFormat_NV12 {
            Some((Self::Nv12, 5))
        } else if guid == MFVideoFormat_YUY2 {
            Some((Self::Yuy2, 4))
        } else if guid == MFVideoFormat_MJPG {
            Some((Self::Mjpg, 3))
        } else if guid == MFVideoFormat_RGB32 || guid == MFVideoFormat_ARGB32 {
            Some((Self::Rgb32, 2))
        } else if guid == MFVideoFormat_RGB24 {
            Some((Self::Rgb24, 1))
        } else {
            None
        }
    }

    fn output_format(self) -> PixelFormat {
        match self {
            Self::Nv12 | Self::Yuy2 => PixelFormat::Nv12,
            Self::Mjpg | Self::Rgb32 | Self::Rgb24 => PixelFormat::Bgra8,
        }
    }
}

struct ActiveFormat {
    width: u32,
    height: u32,
    kind: MfPixelKind,
    stride: usize,
    flip_y: bool,
}

fn read_allocated_string(attrs: &IMFActivate, key: &GUID) -> Option<String> {
    let mut ptr = PWSTR::null();
    let mut len: u32 = 0;
    // SAFETY: `ptr` y `len` son punteros de salida válidos; `MF` asigna con `CoTaskMemAlloc`.
    unsafe { attrs.GetAllocatedString(key, &mut ptr, &mut len) }.ok()?;
    if ptr.is_null() {
        return None;
    }
    // SAFETY: `GetAllocatedString` devuelve `len` unidades UTF-16 válidas antes del NUL.
    let text = unsafe {
        let slice = std::slice::from_raw_parts(ptr.0, len as usize);
        String::from_utf16_lossy(slice)
    };
    // SAFETY: `ptr` fue asignado por `CoTaskMemAlloc` en `GetAllocatedString`.
    unsafe { CoTaskMemFree(Some(ptr.0.cast::<c_void>())) };
    Some(text)
}

fn enum_video_activates() -> Vec<(Device, IMFActivate)> {
    let mut attrs: Option<IMFAttributes> = None;
    // SAFETY: `attrs` es un puntero de salida válido.
    if unsafe { MFCreateAttributes(&mut attrs, 1) }.is_err() {
        return Vec::new();
    }
    let Some(attrs) = attrs else { return Vec::new() };
    // SAFETY: Atributo estándar de enumeración de dispositivos de vídeo en Media Foundation.
    if unsafe {
        attrs.SetGUID(
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE,
            &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID,
        )
    }
    .is_err()
    {
        return Vec::new();
    }

    let mut raw_list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count: u32 = 0;
    // SAFETY: `raw_list` y `count` son punteros de salida válidos; `MFEnumDeviceSources` asigna con `CoTaskMemAlloc`.
    if unsafe { MFEnumDeviceSources(&attrs, &mut raw_list, &mut count) }.is_err() {
        return Vec::new();
    }
    if raw_list.is_null() || count == 0 {
        if !raw_list.is_null() {
            // SAFETY: Libera el arreglo vacío asignado por `MFEnumDeviceSources`.
            unsafe { CoTaskMemFree(Some(raw_list.cast::<c_void>())) };
        }
        return Vec::new();
    }

    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count as usize {
        // SAFETY: `MFEnumDeviceSources` inicializó `count` ranuras `Option<IMFActivate>` consecutivas;
        // movemos la propiedad fuera del arreglo antes de liberar el bloque con `CoTaskMemFree`.
        let maybe_act = unsafe { std::ptr::read(raw_list.add(i)) };
        let Some(act) = maybe_act else { continue };
        let Some(id) = read_allocated_string(&act, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let name = read_allocated_string(&act, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("Camera {}", out.len() + 1));
        out.push((Device { id, name }, act));
    }
    // SAFETY: Todas las interfaces fueron movidas a `out` o descartadas; liberamos el arreglo COM.
    unsafe { CoTaskMemFree(Some(raw_list.cast::<c_void>())) };
    out
}

/// Enumera las cámaras web conectadas mediante Media Foundation.
pub(crate) fn list_cameras() -> Vec<Device> {
    let Some(_guard) = MfGuard::init() else {
        return Vec::new();
    };
    enum_video_activates().into_iter().map(|(dev, _)| dev).collect()
}

/// Devuelve el identificador de la cámara `wanted` (o la predeterminada) si está conectada.
pub(crate) fn connected_camera_id(wanted: Option<&str>) -> Option<String> {
    let cameras = list_cameras();
    if let Some(id) = wanted {
        cameras.into_iter().find(|c| c.id == id).map(|c| c.id)
    } else {
        cameras.into_iter().next().map(|c| c.id)
    }
}

fn read_media_format(mt: &IMFMediaType) -> Option<ActiveFormat> {
    // SAFETY: Consulta atributos estándar del `IMFMediaType` activo.
    let subtype = unsafe { mt.GetGUID(&MF_MT_SUBTYPE) }.ok()?;
    let (kind, _) = MfPixelKind::from_subtype(subtype)?;
    // SAFETY: `MF_MT_FRAME_SIZE` empaqueta `(width << 32) | height`.
    let (width, height) = unpack_u32_pair(unsafe { mt.GetUINT64(&MF_MT_FRAME_SIZE) }.ok()?);
    if width == 0 || height == 0 {
        return None;
    }
    // SAFETY: `MF_MT_DEFAULT_STRIDE` es un `i32` con signo almacenado en `u32` (negativo = bottom-up DIB).
    let raw_stride = unsafe { mt.GetUINT32(&MF_MT_DEFAULT_STRIDE) }.ok().map(|v| v as i32).unwrap_or(0);
    let flip_y = raw_stride < 0;
    let stride = raw_stride.unsigned_abs() as usize;
    Some(ActiveFormat { width, height, kind, stride, flip_y })
}

fn select_best_media_type(
    reader: &IMFSourceReader,
    target_height: u32,
    target_fps: u32,
) -> Option<ActiveFormat> {
    let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    let mut best: Option<(u64, IMFMediaType)> = None;

    for idx in 0..128u32 {
        // SAFETY: Itera los tipos nativos del primer stream de vídeo hasta `MF_E_NO_MORE_TYPES`.
        let Ok(mt) = (unsafe { reader.GetNativeMediaType(stream, idx) }) else {
            break;
        };
        // SAFETY: Consulta subtipo, resolución y framerate del `IMFMediaType`.
        let Ok(subtype) = (unsafe { mt.GetGUID(&MF_MT_SUBTYPE) }) else { continue };
        let Some((_, rank)) = MfPixelKind::from_subtype(subtype) else { continue };
        // SAFETY: `MF_MT_FRAME_SIZE` es un atributo `u64` estándar.
        let Ok(size) = (unsafe { mt.GetUINT64(&MF_MT_FRAME_SIZE) }) else { continue };
        let (w, h) = unpack_u32_pair(size);
        // SAFETY: `MF_MT_FRAME_RATE` es un atributo `u64` estándar `(num << 32) | den`.
        let (fps_num, fps_den) = unsafe { mt.GetUINT64(&MF_MT_FRAME_RATE) }
            .map(unpack_u32_pair)
            .unwrap_or((30, 1));
        let score = score_camera_mode(w, h, fps_num, fps_den, target_height, target_fps, rank);
        if best.as_ref().is_none_or(|(s, _)| score > *s) {
            best = Some((score, mt));
        }
    }

    if let Some((_, mt)) = best {
        // SAFETY: Configura el tipo de medio nativo seleccionado en el `IMFSourceReader`.
        let _ = unsafe { reader.SetCurrentMediaType(stream, None, &mt) };
    }
    // SAFETY: Lee el tipo de medio efectivo configurado por Media Foundation.
    let current = unsafe { reader.GetCurrentMediaType(stream) }.ok()?;
    read_media_format(&current)
}

fn decode_mf_sample(pool: &FrameBufferPool, sample: &IMFSample, fmt: &ActiveFormat) -> Option<FrameBuffer> {
    // SAFETY: Convierte el sample a un buffer contiguo válido mientras `buf` siga vivo.
    let buf = unsafe { sample.ConvertToContiguousBuffer() }.ok()?;
    let mut ptr: *mut u8 = std::ptr::null_mut();
    let mut cur_len: u32 = 0;
    // SAFETY: Bloquea la memoria CPU del buffer hasta `buf.Unlock()`.
    unsafe { buf.Lock(&mut ptr, None, Some(&mut cur_len)) }.ok()?;

    let frame = if !ptr.is_null() && cur_len > 0 {
        // SAFETY: `ptr` es válido para lectura durante `cur_len` bytes hasta `Unlock`.
        let raw = unsafe { std::slice::from_raw_parts(ptr as *const u8, cur_len as usize) };
        let (w, h) = (fmt.width as usize, fmt.height as usize);
        pool.next_mut().and_then(|mut dst| {
            let ok = match fmt.kind {
                MfPixelKind::Nv12 => copy_nv12_into(&mut dst, raw, w, h, fmt.stride),
                MfPixelKind::Yuy2 => yuyv_to_nv12(&mut dst, raw, w, h, fmt.stride),
                MfPixelKind::Rgb32 => copy_bgra8_into(&mut dst, raw, w, h, fmt.stride, true, fmt.flip_y),
                MfPixelKind::Rgb24 => bgr24_to_bgra8(&mut dst, raw, w, h, fmt.stride, fmt.flip_y),
                MfPixelKind::Mjpg => mjpeg_to_bgra8(&mut dst, raw, w, h),
            };
            ok.then(|| dst.into_shared())
        })
    } else {
        None
    };

    // SAFETY: Emparejado con `buf.Lock` exitoso arriba.
    let _ = unsafe { buf.Unlock() };
    frame
}

/// Flujo activo de cámara web en Windows vía Media Foundation.
pub(crate) struct MfCamera {
    id: String,
    running: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl MfCamera {
    pub(crate) fn start(
        device_id: Option<&str>,
        target_height: u32,
        target_fps: u32,
        on_frame: FrameCallback,
    ) -> Option<Self> {
        let wanted = device_id.map(str::to_string);
        let running = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::sync_channel::<Option<String>>(1);

        let r2 = running.clone();
        let p2 = paused.clone();
        let c2 = cancelled.clone();
        let worker = std::thread::Builder::new()
            .name("streamo-mf-camera".into())
            .spawn(move || {
                camera_worker(wanted, target_height, target_fps, r2, p2, c2, on_frame, tx);
            })
            .ok()?;

        match rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Some(opened_id)) => Some(Self {
                id: opened_id,
                running,
                paused,
                cancelled,
                worker: Mutex::new(Some(worker)),
            }),
            _ => {
                cancelled.store(true, Ordering::Relaxed);
                let _ = worker.join();
                None
            }
        }
    }

    pub(crate) fn device_id(&self) -> &str {
        &self.id
    }

    pub(crate) fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    pub(crate) fn device_connected(&self) -> bool {
        connected_camera_id(Some(&self.id)).is_some()
    }

    pub(crate) fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    pub(crate) fn stop(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
        if let Ok(mut guard) = self.worker.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for MfCamera {
    fn drop(&mut self) {
        self.stop();
    }
}

#[allow(clippy::too_many_arguments)]
fn camera_worker(
    wanted: Option<String>,
    target_height: u32,
    target_fps: u32,
    running: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
    on_frame: FrameCallback,
    ready_tx: std::sync::mpsc::SyncSender<Option<String>>,
) {
    let Some(_guard) = MfGuard::init() else {
        let _ = ready_tx.send(None);
        return;
    };

    let activates = enum_video_activates();
    let selected = if let Some(ref want) = wanted {
        activates.into_iter().find(|(d, _)| d.id == *want)
    } else {
        activates.into_iter().next()
    };
    let Some((device, activate)) = selected else {
        let _ = ready_tx.send(None);
        return;
    };

    // SAFETY: Activa el `IMFMediaSource` del dispositivo de captura enumerado.
    let Ok(source) = (unsafe { activate.ActivateObject::<IMFMediaSource>() }) else {
        let _ = ready_tx.send(None);
        return;
    };

    let mut reader_attrs: Option<IMFAttributes> = None;
    // SAFETY: Crea atributos opcionales para `IMFSourceReader`.
    if unsafe { MFCreateAttributes(&mut reader_attrs, 1) }.is_ok()
        && let Some(ref ra) = reader_attrs
    {
        // SAFETY: Habilita el procesador de vídeo de Media Foundation como respaldo.
        let _ = unsafe { ra.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1) };
    }

    // SAFETY: `source` es un `IMFMediaSource` recién activado.
    let Ok(reader) = (unsafe { MFCreateSourceReaderFromMediaSource(&source, reader_attrs.as_ref()) }) else {
        // SAFETY: Libera el dispositivo antes de salir.
        let _ = unsafe { source.Shutdown() };
        let _ = ready_tx.send(None);
        return;
    };

    let Some(mut fmt) = select_best_media_type(&reader, target_height, target_fps) else {
        // SAFETY: Libera el dispositivo antes de salir.
        let _ = unsafe { source.Shutdown() };
        let _ = ready_tx.send(None);
        return;
    };
    let Some(mut pool) = FrameBufferPool::new(
        fmt.width,
        fmt.height,
        fmt.kind.output_format(),
        ColorMatrix::Bt601Full,
    ) else {
        // SAFETY: Libera el dispositivo antes de salir.
        let _ = unsafe { source.Shutdown() };
        let _ = ready_tx.send(None);
        return;
    };

    running.store(true, Ordering::Relaxed);
    let _ = ready_tx.send(Some(device.id.clone()));

    let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
    let err_flags = (MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_ENDOFSTREAM.0) as u32;
    let fmt_changed = MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32;

    while !cancelled.load(Ordering::Relaxed) {
        if paused.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }
        let mut flags: u32 = 0;
        let mut sample: Option<IMFSample> = None;
        // SAFETY: Lee síncronamente el siguiente fotograma del primer stream de vídeo.
        let res = unsafe {
            reader.ReadSample(stream, 0, None, Some(&mut flags), None, Some(&mut sample))
        };
        if res.is_err() || (flags & err_flags) != 0 {
            log::warn!("Cámara Media Foundation detenida o desconectada ({})", device.name);
            break;
        }
        if (flags & fmt_changed) != 0 {
            // SAFETY: Actualiza el formato activo cuando la cámara cambia resolución/subtipo.
            if let Ok(current) = unsafe { reader.GetCurrentMediaType(stream) }
                && let Some(next_fmt) = read_media_format(&current)
                && let Some(next_pool) = FrameBufferPool::new(
                    next_fmt.width,
                    next_fmt.height,
                    next_fmt.kind.output_format(),
                    ColorMatrix::Bt601Full,
                )
            {
                fmt = next_fmt;
                pool = next_pool;
            }
        }
        if let Some(sample) = sample
            && !paused.load(Ordering::Relaxed)
            && let Some(frame) = decode_mf_sample(&pool, &sample, &fmt)
        {
            on_frame(frame);
        }
    }

    drop(reader);
    // SAFETY: Detiene el `IMFMediaSource` tras soltar el `IMFSourceReader`.
    let _ = unsafe { source.Shutdown() };
    running.store(false, Ordering::Relaxed);
}
