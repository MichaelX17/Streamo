//! Codificador de vídeo para Linux con soporte de aceleración por hardware
//! (NVENC, VA-API, QSV) y respaldo automático por software (`libx264`,
//! `libopenh264`, `libx265`) a través de `ffmpeg` en tubería de baja latencia.
//!
//! Usar la tubería de `ffmpeg` evita fragilidad de ABI entre versiones mayores
//! de `libavcodec` (`so.58`..`so.63`) y dependencias de compilación C/clang,
//! entregando unidades NAL en formato AVCC/HVCC + `avcC`/`hvcC` compatibles
//! con `src/engine/flv.rs`, `rtmp.rs` y `recorder.rs`.

pub use crate::video_encode::{
    EncodedFrame, EncodedFrameCallback, VideoCodec, VideoEncoderParams, VideoProfile, VideoRateControl,
};

use crate::frame::FrameBuffer;
use crate::video_encode::{NaluPacker, extract_nv12_tight};
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum FfmpegCodec {
    H264Nvenc,
    H264Vaapi,
    H264Qsv,
    Libx264,
    Libopenh264,
    HevcNvenc,
    HevcVaapi,
    HevcQsv,
    Libx265,
}

impl FfmpegCodec {
    fn ffmpeg_name(self) -> &'static str {
        match self {
            Self::H264Nvenc => "h264_nvenc",
            Self::H264Vaapi => "h264_vaapi",
            Self::H264Qsv => "h264_qsv",
            Self::Libx264 => "libx264",
            Self::Libopenh264 => "libopenh264",
            Self::HevcNvenc => "hevc_nvenc",
            Self::HevcVaapi => "hevc_vaapi",
            Self::HevcQsv => "hevc_qsv",
            Self::Libx265 => "libx265",
        }
    }

    fn is_hardware(self) -> bool {
        matches!(
            self,
            Self::H264Nvenc
                | Self::H264Vaapi
                | Self::H264Qsv
                | Self::HevcNvenc
                | Self::HevcVaapi
                | Self::HevcQsv
        )
    }

    fn is_hevc(self) -> bool {
        matches!(self, Self::HevcNvenc | Self::HevcVaapi | Self::HevcQsv | Self::Libx265)
    }

    fn is_vaapi(self) -> bool {
        matches!(self, Self::H264Vaapi | Self::HevcVaapi)
    }
}

#[derive(Clone, Debug)]
struct ResolvedBackend {
    codec: FfmpegCodec,
    vaapi_device: Option<String>,
}

/// Lista de codificadores anunciados por el binario `ffmpeg` del sistema (cacheada).
fn available_ffmpeg_encoders() -> &'static str {
    static LIST: OnceLock<String> = OnceLock::new();
    LIST.get_or_init(|| {
        Command::new("ffmpeg")
            .args(["-hide_banner", "-encoders"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default()
    })
}

fn first_vaapi_render_node() -> Option<String> {
    for idx in 128..136 {
        let path = format!("/dev/dri/renderD{idx}");
        if Path::new(&path).exists() {
            return Some(path);
        }
    }
    None
}

fn probe_backend(codec: FfmpegCodec) -> Option<ResolvedBackend> {
    static CACHE: OnceLock<Mutex<HashMap<FfmpegCodec, Option<ResolvedBackend>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock()
        && let Some(cached) = guard.get(&codec)
    {
        return cached.clone();
    }

    let encoders = available_ffmpeg_encoders();
    let name = codec.ffmpeg_name();
    let present = encoders.lines().any(|line| line.split_whitespace().nth(1) == Some(name));
    let resolved = if !present {
        None
    } else if !codec.is_hardware() {
        Some(ResolvedBackend { codec, vaapi_device: None })
    } else {
        let vaapi_device = if codec.is_vaapi() {
            let dev = first_vaapi_render_node()?;
            Some(dev)
        } else {
            None
        };
        let mut cmd = Command::new("ffmpeg");
        cmd.args(["-hide_banner", "-loglevel", "error", "-nostdin"]);
        if let Some(ref dev) = vaapi_device {
            cmd.args(["-vaapi_device", dev]);
        }
        cmd.args([
            "-f", "rawvideo", "-pix_fmt", "nv12", "-s", "128x128", "-r", "30", "-i", "/dev/zero",
            "-frames:v", "1",
        ]);
        if vaapi_device.is_some() {
            cmd.args(["-vf", "format=nv12,hwupload"]);
        }
        cmd.args(["-c:v", name, "-f", "null", "-"]);
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        let ok = cmd.status().is_ok_and(|s| s.success());
        ok.then_some(ResolvedBackend { codec, vaapi_device })
    };

    if let Ok(mut guard) = cache.lock() {
        guard.insert(codec, resolved.clone());
    }
    resolved
}

fn select_backend(params: &VideoEncoderParams) -> Result<ResolvedBackend, i32> {
    let candidates: &[FfmpegCodec] = match (params.codec, params.prefer_hardware, params.allow_software_fallback) {
        (VideoCodec::H264, true, true) => &[
            FfmpegCodec::H264Nvenc,
            FfmpegCodec::H264Vaapi,
            FfmpegCodec::H264Qsv,
            FfmpegCodec::Libx264,
            FfmpegCodec::Libopenh264,
        ],
        (VideoCodec::H264, true, false) => &[
            FfmpegCodec::H264Nvenc,
            FfmpegCodec::H264Vaapi,
            FfmpegCodec::H264Qsv,
        ],
        (VideoCodec::H264, false, _) => &[FfmpegCodec::Libx264, FfmpegCodec::Libopenh264],
        (VideoCodec::Hevc, true, true) => &[
            FfmpegCodec::HevcNvenc,
            FfmpegCodec::HevcVaapi,
            FfmpegCodec::HevcQsv,
            FfmpegCodec::Libx265,
        ],
        (VideoCodec::Hevc, true, false) => &[
            FfmpegCodec::HevcNvenc,
            FfmpegCodec::HevcVaapi,
            FfmpegCodec::HevcQsv,
        ],
        (VideoCodec::Hevc, false, _) => &[FfmpegCodec::Libx265],
    };

    for &candidate in candidates {
        if let Some(resolved) = probe_backend(candidate) {
            return Ok(resolved);
        }
    }
    Err(-1)
}

struct RunningProcess {
    child: Child,
    stdin: Option<ChildStdin>,
    reader: Option<JoinHandle<()>>,
    pts_queue: Arc<Mutex<VecDeque<i64>>>,
    frames_in_proc: u64,
}

impl RunningProcess {
    fn stop_and_drain(mut self) {
        // Cerrar stdin indica EOF a ffmpeg para que vacíe el último frame.
        drop(self.stdin.take());
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        let _ = self.child.wait();
    }

    fn kill_immediately(mut self) {
        drop(self.stdin.take());
        let _ = self.child.kill();
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        let _ = self.child.wait();
    }
}

struct EncoderState {
    proc: Option<RunningProcess>,
    nv12_scratch: Vec<u8>,
}

/// Codificador de vídeo nativo para Linux.
pub struct PlatformVideoEncoder {
    params: VideoEncoderParams,
    backend: ResolvedBackend,
    width: u32,
    height: u32,
    gop_frames: u64,
    bitrate_kbps: AtomicU32,
    needs_reopen: AtomicBool,
    invalidated: AtomicBool,
    callback: Arc<EncodedFrameCallback>,
    state: Mutex<EncoderState>,
}

impl PlatformVideoEncoder {
    pub fn new(params: &VideoEncoderParams, callback: EncodedFrameCallback) -> Result<Self, i32> {
        let width = (params.width & !1).max(2);
        let height = (params.height & !1).max(2);
        let fps = params.fps.clamp(1, 1000);
        let gop_frames = u64::from(fps) * u64::from(params.keyframe_sec.clamp(1, 10));
        let backend = select_backend(params)?;
        let callback = Arc::new(callback);
        let bitrate = params.bitrate_kbps.clamp(100, 500_000);

        let proc = spawn_ffmpeg(&backend, params, width, height, bitrate, callback.clone())?;
        log::info!(
            "Linux video encoder: {} ({}×{} @ {} fps, hardware={})",
            backend.codec.ffmpeg_name(),
            width,
            height,
            fps,
            backend.codec.is_hardware(),
        );

        Ok(Self {
            params: params.clone(),
            backend,
            width,
            height,
            gop_frames: gop_frames.max(1),
            bitrate_kbps: AtomicU32::new(bitrate),
            needs_reopen: AtomicBool::new(false),
            invalidated: AtomicBool::new(false),
            callback,
            state: Mutex::new(EncoderState {
                proc: Some(proc),
                nv12_scratch: Vec::with_capacity((width as usize) * (height as usize) * 3 / 2),
            }),
        })
    }

    /// Informa si el codificador activo usa aceleración por hardware.
    pub fn hardware(&self) -> Option<bool> {
        Some(self.backend.codec.is_hardware())
    }

    /// Actualiza el bitrate objetivo (se aplica al reabrir la sesión en el siguiente frame).
    pub fn set_bitrate(&self, kbps: u32) -> bool {
        let clamped = kbps.clamp(100, 500_000);
        let prev = self.bitrate_kbps.swap(clamped, Ordering::Relaxed);
        if prev != clamped {
            self.needs_reopen.store(true, Ordering::Release);
        }
        true
    }

    /// Codifica un `FrameBuffer` (NV12 o BGRA8) con marca temporal `pts_ms`.
    pub fn encode_frame(
        &self,
        frame: &FrameBuffer,
        pts_ms: u64,
        _duration_ms: u64,
        force_keyframe: bool,
    ) -> Result<(), i32> {
        if self.invalidated.load(Ordering::Acquire) {
            return Err(-12903);
        }

        let mut guard = self.state.lock().map_err(|_| -1)?;
        if !extract_nv12_tight(frame, self.width, self.height, &mut guard.nv12_scratch) {
            return Err(-50);
        }

        let out_of_schedule_keyframe = force_keyframe
            && guard.proc.as_ref().is_some_and(|p| p.frames_in_proc > 0 && !p.frames_in_proc.is_multiple_of(self.gop_frames));

        if self.needs_reopen.swap(false, Ordering::AcqRel) || out_of_schedule_keyframe || guard.proc.is_none() {
            if let Some(old) = guard.proc.take() {
                old.stop_and_drain();
            }
            let kbps = self.bitrate_kbps.load(Ordering::Relaxed);
            guard.proc = Some(spawn_ffmpeg(
                &self.backend,
                &self.params,
                self.width,
                self.height,
                kbps,
                self.callback.clone(),
            )?);
        }

        let EncoderState { proc: proc_slot, nv12_scratch } = &mut *guard;
        let Some(proc) = proc_slot.as_mut() else {
            return Err(-1);
        };
        if let Ok(mut q) = proc.pts_queue.lock() {
            q.push_back(pts_ms as i64);
        }
        let write_ok = if let Some(stdin) = proc.stdin.as_mut() {
            stdin.write_all(nv12_scratch).is_ok()
        } else {
            false
        };
        if !write_ok {
            if let Ok(mut q) = proc.pts_queue.lock() {
                let _ = q.pop_back();
            }
            if let Some(dead) = proc_slot.take() {
                dead.kill_immediately();
            }
            return Err(-12911);
        }
        proc.frames_in_proc = proc.frames_in_proc.saturating_add(1);
        Ok(())
    }

    /// Vacía los frames pendientes esperando al hilo lector.
    pub fn flush(&self) {
        if let Ok(mut guard) = self.state.lock()
            && let Some(proc) = guard.proc.take()
        {
            proc.stop_and_drain();
        }
    }

    /// Invalida la sesión (equivalente a `VTCompressionSessionInvalidate`).
    pub fn invalidate(&self) {
        self.invalidated.store(true, Ordering::Release);
        if let Ok(mut guard) = self.state.lock()
            && let Some(proc) = guard.proc.take()
        {
            proc.kill_immediately();
        }
    }
}

impl Drop for PlatformVideoEncoder {
    fn drop(&mut self) {
        self.flush();
    }
}

fn spawn_ffmpeg(
    backend: &ResolvedBackend,
    params: &VideoEncoderParams,
    width: u32,
    height: u32,
    bitrate_kbps: u32,
    callback: Arc<EncodedFrameCallback>,
) -> Result<RunningProcess, i32> {
    let fps = params.fps.clamp(1, 1000);
    let gop = (fps * params.keyframe_sec.clamp(1, 10)).max(1);
    let hevc = backend.codec.is_hevc();

    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-hide_banner", "-loglevel", "error"]);
    if let Some(ref dev) = backend.vaapi_device {
        cmd.args(["-vaapi_device", dev]);
    }
    cmd.args([
        "-f",
        "rawvideo",
        "-pix_fmt",
        "nv12",
        "-s:v",
        &format!("{width}x{height}"),
        "-r",
        &fps.to_string(),
        "-color_primaries",
        "bt709",
        "-color_trc",
        "iec61966-2-1",
        "-colorspace",
        "bt709",
        "-color_range",
        "tv",
        "-i",
        "pipe:0",
    ]);

    if backend.vaapi_device.is_some() {
        cmd.args(["-vf", "format=nv12,hwupload"]);
    }

    cmd.args(["-c:v", backend.codec.ffmpeg_name()]);
    cmd.args(["-g", &gop.to_string(), "-keyint_min", &gop.to_string(), "-bf", "0"]);

    if !hevc {
        let profile = match params.profile {
            VideoProfile::Baseline => "baseline",
            VideoProfile::Main => "main",
            VideoProfile::High => "high",
        };
        if backend.codec != FfmpegCodec::Libopenh264 {
            cmd.args(["-profile:v", profile]);
        }
    }

    let kbps_str = format!("{bitrate_kbps}k");
    match backend.codec {
        FfmpegCodec::Libx264 => {
            cmd.args(["-preset", if params.real_time { "veryfast" } else { "fast" }]);
            if params.real_time {
                cmd.args(["-tune", "zerolatency"]);
            }
            cmd.args(["-sc_threshold", "0"]);
            if let Some(q) = params.quality {
                let crf = ((1.0 - q.clamp(0.1, 1.0)) * 30.0 + 14.0).round() as u32;
                cmd.args(["-crf", &crf.to_string()]);
                cmd.args(["-x264-params", "repeat-headers=1:aud=1"]);
            } else if params.rate_control == VideoRateControl::Cbr {
                cmd.args(["-b:v", &kbps_str, "-minrate", &kbps_str, "-maxrate", &kbps_str, "-bufsize", &kbps_str]);
                cmd.args(["-x264-params", "nal-hrd=cbr:force-cfr=1:repeat-headers=1:aud=1"]);
            } else {
                let max_k = format!("{}k", (u64::from(bitrate_kbps) * 3 / 2).max(100));
                let buf_k = format!("{}k", (u64::from(bitrate_kbps) * 2).max(200));
                cmd.args(["-b:v", &kbps_str, "-maxrate", &max_k, "-bufsize", &buf_k]);
                cmd.args(["-x264-params", "repeat-headers=1:aud=1"]);
            }
        }
        FfmpegCodec::Libx265 => {
            cmd.args(["-preset", if params.real_time { "ultrafast" } else { "fast" }]);
            if params.real_time {
                cmd.args(["-tune", "zerolatency"]);
            }
            let x265_params = format!(
                "repeat-headers=1:aud=1:bframes=0:keyint={gop}:min-keyint={gop}:scenecut=0:log-level=error"
            );
            cmd.args(["-x265-params", &x265_params]);
            if let Some(q) = params.quality {
                let crf = ((1.0 - q.clamp(0.1, 1.0)) * 30.0 + 16.0).round() as u32;
                cmd.args(["-crf", &crf.to_string()]);
            } else {
                cmd.args(["-b:v", &kbps_str, "-maxrate", &kbps_str, "-bufsize", &kbps_str]);
            }
        }
        FfmpegCodec::H264Nvenc | FfmpegCodec::HevcNvenc => {
            cmd.args(["-preset", if params.real_time { "p4" } else { "p5" }, "-aud", "1"]);
            if params.real_time {
                cmd.args(["-tune", "ull", "-zerolatency", "1", "-delay", "0"]);
            }
            if params.rate_control == VideoRateControl::Cbr && params.quality.is_none() {
                cmd.args(["-rc", "cbr", "-b:v", &kbps_str, "-maxrate", &kbps_str, "-bufsize", &kbps_str]);
            } else {
                cmd.args(["-rc", "vbr", "-b:v", &kbps_str]);
            }
        }
        FfmpegCodec::H264Vaapi | FfmpegCodec::HevcVaapi => {
            cmd.args(["-aud", "1", "-idr_interval", "0"]);
            if params.rate_control == VideoRateControl::Cbr && params.quality.is_none() {
                cmd.args(["-rc_mode", "CBR", "-b:v", &kbps_str, "-maxrate", &kbps_str, "-bufsize", &kbps_str]);
            } else {
                cmd.args(["-b:v", &kbps_str]);
            }
        }
        FfmpegCodec::H264Qsv | FfmpegCodec::HevcQsv | FfmpegCodec::Libopenh264 => {
            cmd.args(["-b:v", &kbps_str]);
        }
    }

    // Inserta delimitadores de unidad de acceso (AUD) sólo en backends sin opción nativa `-aud 1`.
    if matches!(backend.codec, FfmpegCodec::H264Qsv | FfmpegCodec::HevcQsv | FfmpegCodec::Libopenh264) {
        cmd.args(["-bsf:v", if hevc { "hevc_metadata=aud=insert" } else { "h264_metadata=aud=insert" }]);
    }

    cmd.args([
        "-color_primaries",
        "bt709",
        "-color_trc",
        "iec61966-2-1",
        "-colorspace",
        "bt709",
        "-color_range",
        "tv",
        "-flush_packets",
        "1",
        "-f",
        if hevc { "hevc" } else { "h264" },
        "pipe:1",
    ]);

    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = cmd.spawn().map_err(|_| -1)?;
    let stdin = child.stdin.take().ok_or(-1)?;
    let stdout = child.stdout.take().ok_or(-1)?;

    let pts_queue = Arc::new(Mutex::new(VecDeque::<i64>::new()));
    let q_reader = pts_queue.clone();
    let reader = std::thread::Builder::new()
        .name("streamo-venc-read".into())
        .spawn(move || read_annex_b_stream(stdout, hevc, q_reader, callback))
        .map_err(|_| -1)?;

    Ok(RunningProcess { child, stdin: Some(stdin), reader: Some(reader), pts_queue, frames_in_proc: 0 })
}

/// Lee un flujo Annex-B delimitado por AUD (o por fronteras de unidad de acceso)
/// y entrega cada frame empaquetado como AVCC/HVCC al callback.
fn read_annex_b_stream<R: Read>(
    mut reader: R,
    hevc: bool,
    pts_queue: Arc<Mutex<VecDeque<i64>>>,
    callback: Arc<EncodedFrameCallback>,
) {
    let mut packer = NaluPacker::new(hevc);
    let mut pending = Vec::<u8>::with_capacity(64 * 1024);
    let mut buf = [0u8; 32 * 1024];

    let emit = |au: &[u8], packer: &mut NaluPacker, pts_queue: &Mutex<VecDeque<i64>>, cb: &EncodedFrameCallback| {
        if au.is_empty() {
            return;
        }
        let (data, keyframe, config) = packer.pack_access_unit(au);
        if data.is_empty() {
            return;
        }
        let pts_ms = pts_queue.lock().ok().and_then(|mut q| q.pop_front()).unwrap_or(0);
        cb(Ok(EncodedFrame { pts_ms, dts_ms: pts_ms, keyframe, config, data }));
    };

    loop {
        match reader.read(&mut buf) {
            Ok(0) => {
                emit(&pending, &mut packer, &pts_queue, &callback);
                break;
            }
            Ok(n) => {
                pending.extend_from_slice(&buf[..n]);
                while let Some(split_pos) = find_next_aud_boundary(&pending, hevc) {
                    let au = pending[..split_pos].to_vec();
                    pending.drain(..split_pos);
                    emit(&au, &mut packer, &pts_queue, &callback);
                }
            }
            Err(_) => {
                emit(&pending, &mut packer, &pts_queue, &callback);
                break;
            }
        }
    }
}

/// Busca el segundo Access Unit Delimiter (AUD) dentro de `buf` para separar la
/// unidad de acceso completa que precede a ese delimitador.
fn find_next_aud_boundary(buf: &[u8], hevc: bool) -> Option<usize> {
    let mut i = 0;
    let mut seen_any_vcl = false;
    while i + 4 <= buf.len() {
        let sc_len = if buf[i] == 0 && buf[i + 1] == 0 {
            if buf[i + 2] == 1 {
                3
            } else if i + 4 < buf.len() && buf[i + 2] == 0 && buf[i + 3] == 1 {
                4
            } else {
                0
            }
        } else {
            0
        };
        if sc_len > 0 {
            let nal_pos = i + sc_len;
            if nal_pos < buf.len() {
                let is_aud = if hevc {
                    ((buf[nal_pos] >> 1) & 0x3F) == 35
                } else {
                    (buf[nal_pos] & 0x1F) == 9
                };
                if is_aud && seen_any_vcl {
                    return Some(i);
                }
                let is_vcl = if hevc {
                    ((buf[nal_pos] >> 1) & 0x3F) <= 31
                } else {
                    matches!(buf[nal_pos] & 0x1F, 1..=5)
                };
                if is_vcl {
                    seen_any_vcl = true;
                }
            }
            i += sc_len;
        } else {
            i += 1;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{ColorMatrix, FrameBufferPool, PixelFormat};

    #[test]
    fn aud_splitter_separates_two_h264_access_units() {
        let stream = [
            0, 0, 0, 1, 0x09, 0x10, // AUD 1
            0, 0, 0, 1, 0x67, 0x64, 0x00, 0x1F, // SPS
            0, 0, 0, 1, 0x68, 0xEE, 0x3C, // PPS
            0, 0, 0, 1, 0x65, 0x88, 0x84, // IDR
            0, 0, 0, 1, 0x09, 0x30, // AUD 2
            0, 0, 0, 1, 0x41, 0x9A, // P-slice
        ];
        let pos = find_next_aud_boundary(&stream, false).expect("second AUD");
        assert_eq!(&stream[pos..pos + 6], &[0, 0, 0, 1, 0x09, 0x30]);
    }

    #[test]
    fn encodes_synthetic_nv12_frames_to_avcc_h264() {
        if available_ffmpeg_encoders().is_empty() {
            return;
        }
        let params = VideoEncoderParams {
            width: 320,
            height: 180,
            fps: 30,
            bitrate_kbps: 600,
            keyframe_sec: 1,
            codec: VideoCodec::H264,
            prefer_hardware: false,
            allow_software_fallback: true,
            profile: VideoProfile::High,
            rate_control: VideoRateControl::Cbr,
            real_time: true,
            quality: None,
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let encoder = PlatformVideoEncoder::new(&params, Box::new(move |res| {
            let _ = tx.send(res);
        }))
        .expect("linux encoder init");
        assert_eq!(encoder.hardware(), Some(false));

        let pool = FrameBufferPool::new(320, 180, PixelFormat::Nv12, ColorMatrix::Bt709Video).unwrap();
        let frame = pool.next().unwrap();
        for i in 0..10u64 {
            encoder.encode_frame(&frame, i * 33, 33, i == 0).unwrap();
        }
        drop(encoder);

        let frames: Vec<EncodedFrame> = rx.into_iter().map(|r| r.unwrap()).collect();
        assert_eq!(frames.len(), 10);
        assert!(frames[0].keyframe);
        assert!(frames[0].config.as_ref().is_some_and(|c| c.len() > 7 && c[0] == 1));
        assert!(frames.iter().all(|f| !f.data.is_empty()));
    }
}
