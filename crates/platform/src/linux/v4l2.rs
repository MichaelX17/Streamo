//! Captura de cámaras web en Linux mediante V4L2 (`/dev/video*`).
//!
//! Usa directamente las ioctls estables del kernel Linux (`<linux/videodev2.h>`)
//! sobre `libc`, evitando dependencias de compilación como `libclang`/`bindgen`.

use crate::frame::{ColorMatrix, FrameBuffer, FrameBufferPool, PixelFormat};
use crate::linux::capture::{Device, FrameCallback};
use std::ffi::CString;
use std::fs;
use std::os::fd::RawFd;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

// ---------- Constantes y estructuras ABI de V4L2 (Linux x86_64/aarch64) ----------

const V4L2_BUF_TYPE_VIDEO_CAPTURE: u32 = 1;
const V4L2_MEMORY_MMAP: u32 = 1;
const V4L2_FIELD_ANY: u32 = 0;

const V4L2_CAP_VIDEO_CAPTURE: u32 = 0x0000_0001;
const V4L2_CAP_STREAMING: u32 = 0x0400_0000;
const V4L2_CAP_DEVICE_CAPS: u32 = 0x8000_0000;

const fn fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    (a as u32) | ((b as u32) << 8) | ((c as u32) << 16) | ((d as u32) << 24)
}

const V4L2_PIX_FMT_NV12: u32 = fourcc(b'N', b'V', b'1', b'2');
const V4L2_PIX_FMT_YUYV: u32 = fourcc(b'Y', b'U', b'Y', b'V');
const V4L2_PIX_FMT_MJPEG: u32 = fourcc(b'M', b'J', b'P', b'G');
const V4L2_PIX_FMT_BGR24: u32 = fourcc(b'B', b'G', b'R', b'3');
const V4L2_PIX_FMT_RGB24: u32 = fourcc(b'R', b'G', b'B', b'3');
const V4L2_PIX_FMT_XBGR32: u32 = fourcc(b'X', b'R', b'2', b'4');

const VIDIOC_QUERYCAP: libc::Ioctl = 0x8068_5600u32 as libc::Ioctl;
const VIDIOC_S_FMT: libc::Ioctl = 0xC0D0_5605u32 as libc::Ioctl;
const VIDIOC_S_PARM: libc::Ioctl = 0xC0CC_5616u32 as libc::Ioctl;
const VIDIOC_REQBUFS: libc::Ioctl = 0xC014_5608u32 as libc::Ioctl;
const VIDIOC_QUERYBUF: libc::Ioctl = 0xC058_5609u32 as libc::Ioctl;
const VIDIOC_QBUF: libc::Ioctl = 0xC058_560Fu32 as libc::Ioctl;
const VIDIOC_DQBUF: libc::Ioctl = 0xC058_5611u32 as libc::Ioctl;
const VIDIOC_STREAMON: libc::Ioctl = 0x4004_5612u32 as libc::Ioctl;
const VIDIOC_STREAMOFF: libc::Ioctl = 0x4004_5613u32 as libc::Ioctl;

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Capability {
    driver: [u8; 16],
    card: [u8; 32],
    bus_info: [u8; 32],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2PixFormat {
    width: u32,
    height: u32,
    pixelformat: u32,
    field: u32,
    bytesperline: u32,
    sizeimage: u32,
    colorspace: u32,
    priv_field: u32,
    flags: u32,
    enc: u32,
    quantization: u32,
    xfer_func: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
union V4l2FormatFmt {
    pix: V4l2PixFormat,
    /// En `<linux/videodev2.h>`, `v4l2_window` contiene punteros, alineando la unión a `usize`.
    _align_ptr: *const libc::c_void,
    raw_data: [u8; 200],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Format {
    type_: u32,
    fmt: V4l2FormatFmt,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Fract {
    numerator: u32,
    denominator: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2CaptureParm {
    capability: u32,
    capturemode: u32,
    timeperframe: V4l2Fract,
    extendedmode: u32,
    readbuffers: u32,
    reserved: [u32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
union V4l2StreamParmUnion {
    capture: V4l2CaptureParm,
    raw_data: [u8; 200],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2StreamParm {
    type_: u32,
    parm: V4l2StreamParmUnion,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2RequestBuffers {
    count: u32,
    type_: u32,
    memory: u32,
    capabilities: u32,
    flags: u8,
    reserved: [u8; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Timecode {
    type_: u32,
    flags: u32,
    frames: u8,
    seconds: u8,
    minutes: u8,
    hours: u8,
    userbits: [u8; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
union V4l2BufferM {
    offset: u32,
    userptr: libc::c_ulong,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Buffer {
    index: u32,
    type_: u32,
    bytesused: u32,
    flags: u32,
    field: u32,
    timestamp: libc::timeval,
    timecode: V4l2Timecode,
    sequence: u32,
    memory: u32,
    m: V4l2BufferM,
    length: u32,
    reserved2: u32,
    request_fd: i32,
}

fn cstr_from_bytes(buf: &[u8]) -> String {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).trim().to_string()
}

fn effective_caps(cap: &V4l2Capability) -> u32 {
    if (cap.capabilities & V4L2_CAP_DEVICE_CAPS) != 0 {
        cap.device_caps
    } else {
        cap.capabilities
    }
}

fn is_video_capture_node(cap: &V4l2Capability) -> bool {
    let caps = effective_caps(cap);
    (caps & V4L2_CAP_VIDEO_CAPTURE) != 0 && (caps & V4L2_CAP_STREAMING) != 0
}

fn open_v4l2_fd(path: &str, nonblock: bool) -> Option<RawFd> {
    let cpath = CString::new(path).ok()?;
    let flags = libc::O_RDWR | libc::O_CLOEXEC | if nonblock { libc::O_NONBLOCK } else { 0 };
    // SAFETY: `cpath` es una cadena C válida terminada en nulo.
    let fd = unsafe { libc::open(cpath.as_ptr(), flags) };
    (fd >= 0).then_some(fd)
}

fn query_cap(fd: RawFd) -> Option<V4l2Capability> {
    // SAFETY: `V4l2Capability` es un struct POD C válido con ceros.
    let mut cap: V4l2Capability = unsafe { std::mem::zeroed() };
    // SAFETY: `fd` es un descriptor V4L2 abierto y `cap` apunta a un `v4l2_capability` válido.
    let rc = unsafe { libc::ioctl(fd, VIDIOC_QUERYCAP, &mut cap) };
    (rc == 0).then_some(cap)
}

/// Enumera las cámaras V4L2 con capacidad de captura de vídeo en `/dev/video*`.
pub(crate) fn list_cameras() -> Vec<Device> {
    let Ok(entries) = fs::read_dir("/dev") else {
        return Vec::new();
    };
    let mut paths: Vec<(u32, String)> = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(num_str) = name.strip_prefix("video") else { continue };
        let Ok(num) = num_str.parse::<u32>() else { continue };
        paths.push((num, format!("/dev/{name}")));
    }
    paths.sort_by_key(|(num, _)| *num);

    let mut devices = Vec::new();
    for (_, path) in paths {
        let Some(fd) = open_v4l2_fd(&path, true) else { continue };
        let cap = query_cap(fd);
        // SAFETY: `fd` fue devuelto por `open_v4l2_fd` y no se vuelve a usar.
        unsafe { libc::close(fd) };
        let Some(cap) = cap else { continue };
        if !is_video_capture_node(&cap) {
            continue;
        }
        let card = cstr_from_bytes(&cap.card);
        let name = if card.is_empty() { path.clone() } else { card };
        devices.push(Device { id: path, name });
    }
    devices
}

pub(crate) fn connected_camera_id(id: Option<&str>) -> Option<String> {
    let cameras = list_cameras();
    match id {
        Some(wanted) if !wanted.is_empty() => {
            cameras.into_iter().find(|d| d.id == wanted).map(|d| d.id)
        }
        _ => cameras.into_iter().next().map(|d| d.id),
    }
}

struct MappedBuf {
    ptr: *mut libc::c_void,
    len: usize,
}

// SAFETY: Los punteros `mmap` pertenecen exclusivamente al hilo de captura y sólo se liberan en su `Drop`.
unsafe impl Send for MappedBuf {}

impl Drop for MappedBuf {
    fn drop(&mut self) {
        if !self.ptr.is_null() && self.len > 0 {
            // SAFETY: `self.ptr` y `self.len` provienen de `libc::mmap` con éxito.
            unsafe {
                libc::munmap(self.ptr, self.len);
            }
        }
    }
}

pub(crate) struct V4l2Camera {
    device_id: String,
    running: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl V4l2Camera {
    pub(crate) fn start(
        device_id: Option<&str>,
        target_height: u32,
        target_fps: u32,
        on_frame: FrameCallback,
    ) -> Option<Self> {
        let resolved_id = connected_camera_id(device_id)?;
        let fd = open_v4l2_fd(&resolved_id, true)?;
        let cap = query_cap(fd);
        if !cap.as_ref().is_some_and(is_video_capture_node) {
            // SAFETY: `fd` es un descriptor válido abierto arriba.
            unsafe { libc::close(fd) };
            return None;
        }

        let (width, height, pixfmt, stride) = match negotiate_format(fd, target_height) {
            Some(fmt) => fmt,
            None => {
                // SAFETY: `fd` es un descriptor válido abierto arriba.
                unsafe { libc::close(fd) };
                return None;
            }
        };
        set_framerate(fd, target_fps.max(1));

        let buffers = match setup_mmap_buffers(fd, 4) {
            Some(bufs) => bufs,
            None => {
                // SAFETY: `fd` es un descriptor válido abierto arriba.
                unsafe { libc::close(fd) };
                return None;
            }
        };

        let mut buf_type = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        // SAFETY: `fd` tiene buffers mapeados y encolados; `VIDIOC_STREAMON` espera un puntero a `u32`.
        let rc = unsafe { libc::ioctl(fd, VIDIOC_STREAMON, &mut buf_type) };
        if rc != 0 {
            drop(buffers);
            // SAFETY: `fd` es un descriptor válido abierto arriba.
            unsafe { libc::close(fd) };
            return None;
        }

        let running = Arc::new(AtomicBool::new(true));
        let paused = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::new(AtomicBool::new(false));
        let (running2, paused2, cancelled2) = (running.clone(), paused.clone(), cancelled.clone());
        let dev_log = resolved_id.clone();

        let thread = std::thread::Builder::new()
            .name("streamo-v4l2".into())
            .spawn(move || {
                capture_loop(fd, buffers, width, height, pixfmt, stride, running2, paused2, cancelled2, on_frame, &dev_log);
            })
            .ok()?;

        Some(Self {
            device_id: resolved_id,
            running,
            paused,
            cancelled,
            thread: Some(thread),
        })
    }

    pub(crate) fn device_id(&self) -> &str {
        &self.device_id
    }

    pub(crate) fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    pub(crate) fn device_connected(&self) -> bool {
        Path::new(&self.device_id).exists()
    }

    pub(crate) fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }

    pub(crate) fn stop(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

impl Drop for V4l2Camera {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn negotiate_format(fd: RawFd, target_height: u32) -> Option<(u32, u32, u32, usize)> {
    let want_h = target_height.clamp(360, 1080);
    let want_w = (want_h * 16 / 9).clamp(640, 1920);
    let preferred = [
        V4L2_PIX_FMT_NV12,
        V4L2_PIX_FMT_YUYV,
        V4L2_PIX_FMT_MJPEG,
        V4L2_PIX_FMT_BGR24,
        V4L2_PIX_FMT_RGB24,
        V4L2_PIX_FMT_XBGR32,
    ];
    for fourcc in preferred {
        // SAFETY: `V4l2Format` es un tipo C POD inicializable a cero.
        let mut fmt: V4l2Format = unsafe { std::mem::zeroed() };
        fmt.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        fmt.fmt.pix = V4l2PixFormat {
            width: want_w,
            height: want_h,
            pixelformat: fourcc,
            field: V4L2_FIELD_ANY,
            bytesperline: 0,
            sizeimage: 0,
            colorspace: 0,
            priv_field: 0,
            flags: 0,
            enc: 0,
            quantization: 0,
            xfer_func: 0,
        };
        // SAFETY: `fd` es un descriptor V4L2 válido y `fmt` es un `v4l2_format` válido.
        if unsafe { libc::ioctl(fd, VIDIOC_S_FMT, &mut fmt) } == 0 {
            // SAFETY: El tipo es `V4L2_BUF_TYPE_VIDEO_CAPTURE`, por lo que el campo activo es `pix`.
            let pix = unsafe { fmt.fmt.pix };
            if pix.width > 0 && pix.height > 0 && preferred.contains(&pix.pixelformat) {
                return Some((pix.width, pix.height, pix.pixelformat, pix.bytesperline as usize));
            }
        }
    }
    None
}

fn set_framerate(fd: RawFd, fps: u32) {
    // SAFETY: `V4l2StreamParm` es un tipo C POD inicializable a cero.
    let mut parm: V4l2StreamParm = unsafe { std::mem::zeroed() };
    parm.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
    parm.parm.capture.timeperframe = V4l2Fract { numerator: 1, denominator: fps.max(1) };
    // SAFETY: `fd` es un descriptor V4L2 válido y `parm` es un `v4l2_streamparm` válido.
    let _ = unsafe { libc::ioctl(fd, VIDIOC_S_PARM, &mut parm) };
}

fn setup_mmap_buffers(fd: RawFd, count: u32) -> Option<Vec<MappedBuf>> {
    let mut req = V4l2RequestBuffers {
        count,
        type_: V4L2_BUF_TYPE_VIDEO_CAPTURE,
        memory: V4L2_MEMORY_MMAP,
        capabilities: 0,
        flags: 0,
        reserved: [0; 3],
    };
    // SAFETY: `fd` es un descriptor V4L2 válido y `req` apunta a `v4l2_requestbuffers`.
    if unsafe { libc::ioctl(fd, VIDIOC_REQBUFS, &mut req) } != 0 || req.count == 0 {
        return None;
    }

    let mut mapped = Vec::with_capacity(req.count as usize);
    for idx in 0..req.count {
        // SAFETY: `V4l2Buffer` es POD C.
        let mut buf: V4l2Buffer = unsafe { std::mem::zeroed() };
        buf.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        buf.memory = V4L2_MEMORY_MMAP;
        buf.index = idx;
        // SAFETY: `fd` es un descriptor V4L2 válido y `buf` apunta a `v4l2_buffer`.
        if unsafe { libc::ioctl(fd, VIDIOC_QUERYBUF, &mut buf) } != 0 {
            return None;
        }
        // SAFETY: `buf.memory == V4L2_MEMORY_MMAP`, por lo que `m.offset` es el campo activo.
        let offset = unsafe { buf.m.offset } as libc::off_t;
        let len = buf.length as usize;
        // SAFETY: `fd`, `len` y `offset` provienen de `VIDIOC_QUERYBUF` para el buffer MMAP `idx`.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd,
                offset,
            )
        };
        if ptr == libc::MAP_FAILED {
            return None;
        }
        mapped.push(MappedBuf { ptr, len });

        // SAFETY: `fd` es válido y `buf` identifica el buffer recién mapeado.
        if unsafe { libc::ioctl(fd, VIDIOC_QBUF, &mut buf) } != 0 {
            return None;
        }
    }
    Some(mapped)
}

#[allow(clippy::too_many_arguments)]
fn capture_loop(
    fd: RawFd,
    buffers: Vec<MappedBuf>,
    width: u32,
    height: u32,
    pixfmt: u32,
    stride: usize,
    running: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
    on_frame: FrameCallback,
    dev_log: &str,
) {
    let out_fmt = match pixfmt {
        V4L2_PIX_FMT_NV12 | V4L2_PIX_FMT_YUYV => PixelFormat::Nv12,
        _ => PixelFormat::Bgra8,
    };
    let Some(pool) = FrameBufferPool::new(width, height, out_fmt, ColorMatrix::Bt601Full) else {
        running.store(false, Ordering::Relaxed);
        // SAFETY: `fd` pertenece exclusivamente a este hilo.
        unsafe { libc::close(fd) };
        return;
    };

    while !cancelled.load(Ordering::Relaxed) {
        let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        // SAFETY: `pfd` es un `pollfd` válido en la pila para un único descriptor.
        let ready = unsafe { libc::poll(&mut pfd, 1, 100) };
        if ready < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            log::warn!("Error en poll V4L2 ({dev_log}): {err}");
            break;
        }
        if ready == 0 {
            continue;
        }
        if (pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0 {
            log::warn!("Cámara V4L2 desconectada ({dev_log})");
            break;
        }

        // SAFETY: `V4l2Buffer` es POD C.
        let mut buf: V4l2Buffer = unsafe { std::mem::zeroed() };
        buf.type_ = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        buf.memory = V4L2_MEMORY_MMAP;
        // SAFETY: `fd` es un descriptor V4L2 en streaming y `buf` es válido.
        if unsafe { libc::ioctl(fd, VIDIOC_DQBUF, &mut buf) } != 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::WouldBlock {
                continue;
            }
            log::warn!("Error en VIDIOC_DQBUF ({dev_log}): {err}");
            break;
        }

        let idx = buf.index as usize;
        if !paused.load(Ordering::Relaxed) && idx < buffers.len() {
            let mapped = &buffers[idx];
            let used = (buf.bytesused as usize).min(mapped.len);
            // SAFETY: `mapped.ptr` es memoria MMAP válida de al menos `used` bytes hasta `VIDIOC_QBUF`.
            let raw = unsafe { std::slice::from_raw_parts(mapped.ptr as *const u8, used) };
            if let Some(frame) = decode_v4l2_frame(&pool, raw, width as usize, height as usize, pixfmt, stride) {
                on_frame(frame);
            }
        }

        // SAFETY: Devuelve el buffer desencolado al kernel V4L2.
        if unsafe { libc::ioctl(fd, VIDIOC_QBUF, &mut buf) } != 0 {
            break;
        }
    }

    let mut buf_type = V4L2_BUF_TYPE_VIDEO_CAPTURE;
    // SAFETY: Detiene el streaming antes de desmapear los buffers y cerrar el descriptor.
    let _ = unsafe { libc::ioctl(fd, VIDIOC_STREAMOFF, &mut buf_type) };
    drop(buffers);
    // SAFETY: `fd` pertenece exclusivamente a este hilo y ya no hay buffers mapeados.
    unsafe { libc::close(fd) };
    running.store(false, Ordering::Relaxed);
}

fn decode_v4l2_frame(
    pool: &FrameBufferPool,
    raw: &[u8],
    width: usize,
    height: usize,
    pixfmt: u32,
    stride: usize,
) -> Option<FrameBuffer> {
    use crate::pixel_convert;
    let mut dst = pool.next_mut()?;
    let ok = match pixfmt {
        V4L2_PIX_FMT_NV12 => pixel_convert::copy_nv12_into(&mut dst, raw, width, height, stride),
        V4L2_PIX_FMT_YUYV => pixel_convert::yuyv_to_nv12(&mut dst, raw, width, height, stride),
        V4L2_PIX_FMT_BGR24 => pixel_convert::bgr24_to_bgra8(&mut dst, raw, width, height, stride, false),
        V4L2_PIX_FMT_RGB24 => pixel_convert::rgb24_to_bgra8(&mut dst, raw, width, height, stride, false),
        V4L2_PIX_FMT_XBGR32 => pixel_convert::copy_bgra8_into(&mut dst, raw, width, height, stride, true, false),
        V4L2_PIX_FMT_MJPEG => pixel_convert::mjpeg_to_bgra8(&mut dst, raw, width, height),
        _ => false,
    };
    ok.then(|| dst.into_shared())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v4l2_abi_struct_sizes_match_linux_kernel_headers() {
        assert_eq!(std::mem::size_of::<V4l2Capability>(), 104);
        assert_eq!(std::mem::size_of::<V4l2Format>(), 208);
        assert_eq!(std::mem::size_of::<V4l2StreamParm>(), 204);
        assert_eq!(std::mem::size_of::<V4l2RequestBuffers>(), 20);
        assert_eq!(std::mem::size_of::<V4l2Buffer>(), 88);
    }

    #[test]
    fn filters_metadata_only_v4l2_nodes() {
        // SAFETY: `V4l2Capability` es POD C.
        let mut cap: V4l2Capability = unsafe { std::mem::zeroed() };
        cap.capabilities = V4L2_CAP_VIDEO_CAPTURE | V4L2_CAP_STREAMING | V4L2_CAP_DEVICE_CAPS;
        cap.device_caps = V4L2_CAP_STREAMING; // Sin VIDEO_CAPTURE (nodo de metadatos)
        assert!(!is_video_capture_node(&cap));

        cap.device_caps = V4L2_CAP_VIDEO_CAPTURE | V4L2_CAP_STREAMING;
        assert!(is_video_capture_node(&cap));
    }

    #[test]
    fn converts_yuyv_to_nv12_accurately() {
        let pool = FrameBufferPool::new(4, 2, PixelFormat::Nv12, ColorMatrix::Bt601Full).unwrap();
        // 4x2 YUYV: fila 0 = (Y=10,U=100,Y=20,V=200), (Y=30,U=120,Y=40,V=220)
        //           fila 1 = (Y=50,U=104,Y=60,V=204), (Y=70,U=124,Y=80,V=224)
        let raw = vec![
            10, 100, 20, 200, 30, 120, 40, 220,
            50, 104, 60, 204, 70, 124, 80, 224,
        ];
        let frame = decode_v4l2_frame(&pool, &raw, 4, 2, V4L2_PIX_FMT_YUYV, 8).unwrap();
        let guard = frame.lock_read().unwrap();
        assert_eq!(guard.plane(0).unwrap().row(0, 4), &[10, 20, 30, 40]);
        assert_eq!(guard.plane(0).unwrap().row(1, 4), &[50, 60, 70, 80]);
        assert_eq!(guard.plane(1).unwrap().row(0, 4), &[102, 202, 122, 222]);
    }

    #[test]
    fn converts_rgb24_to_bgra8() {
        let pool = FrameBufferPool::new(2, 1, PixelFormat::Bgra8, ColorMatrix::Bt601Full).unwrap();
        let raw = vec![10, 20, 30, 40, 50, 60];
        let frame = decode_v4l2_frame(&pool, &raw, 2, 1, V4L2_PIX_FMT_RGB24, 6).unwrap();
        let guard = frame.lock_read().unwrap();
        assert_eq!(guard.plane(0).unwrap().row(0, 8), &[30, 20, 10, 255, 60, 50, 40, 255]);
    }
}
