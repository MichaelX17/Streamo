//! Decodificación multiplataforma de archivos de vídeo y audio para Linux y
//! Windows respaldada por `ffprobe` y `ffmpeg`.
//!
//! Usa procesos `ffmpeg` independientes para vídeo (rawvideo NV12/BGRA con
//! cadencia constante) y audio (PCM float32 intercalado), evitando bloqueos
//! mutuos entre pistas, dependencias C/clang y fragilidad de ABI de `libav*`.

use crate::frame::{ColorMatrix, FrameBuffer, FrameBufferPool, PixelFormat};
use std::io::{self, Read};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::Mutex;
use std::time::Duration;

/// Duración máxima aceptable de una muestra o archivo (~115 días).
const MAX_DURATION_SECS: f64 = 1.0e7;
/// Muestras de audio por bloque entregado en `next_audio` (~21.3 ms a 48 kHz).
const AUDIO_CHUNK_FRAMES: usize = 1024;
/// Tasa de fotogramas por defecto si el contenedor no la declara.
const DEFAULT_FPS_NUM: u32 = 30;
const DEFAULT_FPS_DEN: u32 = 1;
/// Dimensiones máximas aceptadas para evitar asignaciones desproporcionadas.
const MAX_VIDEO_DIM: u32 = 16_384;

/// Oculta la ventana de consola al lanzar `ffmpeg`/`ffprobe` en Windows.
#[cfg(target_os = "windows")]
fn configure_command(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(target_os = "windows"))]
fn configure_command(_cmd: &mut Command) {}

#[derive(Clone, Debug, Default)]
struct ProbeInfo {
    duration_secs: f64,
    has_video: bool,
    has_audio: bool,
    video_width: u32,
    video_height: u32,
    fps_num: u32,
    fps_den: u32,
}

impl ProbeInfo {
    fn fps(&self) -> f64 {
        if self.fps_num > 0 && self.fps_den > 0 {
            let f = self.fps_num as f64 / self.fps_den as f64;
            if f.is_finite() && (1.0..=240.0).contains(&f) {
                return f;
            }
        }
        DEFAULT_FPS_NUM as f64 / DEFAULT_FPS_DEN as f64
    }

    fn fps_arg(&self) -> String {
        if self.fps_num > 0 && self.fps_den > 0 {
            let f = self.fps_num as f64 / self.fps_den as f64;
            if f.is_finite() && (1.0..=240.0).contains(&f) {
                return format!("{}/{}", self.fps_num, self.fps_den);
            }
        }
        format!("{DEFAULT_FPS_NUM}/{DEFAULT_FPS_DEN}")
    }
}

fn parse_ratio(s: &str) -> Option<(u32, u32)> {
    let (num, den) = s.trim().split_once('/')?;
    let n: u32 = num.parse().ok()?;
    let d: u32 = den.parse().ok()?;
    if n == 0 || d == 0 {
        return None;
    }
    let val = n as f64 / d as f64;
    (val.is_finite() && (1.0..=240.0).contains(&val)).then_some((n, d))
}

fn parse_ffprobe_output(stdout: &str) -> ProbeInfo {
    let mut info = ProbeInfo::default();
    let mut in_stream = false;
    let mut in_format = false;

    let mut codec_type = String::new();
    let mut width: u32 = 0;
    let mut height: u32 = 0;
    let mut avg_fps: Option<(u32, u32)> = None;
    let mut r_fps: Option<(u32, u32)> = None;
    let mut rotation: i32 = 0;
    let mut attached_pic = false;

    let finish_stream = |info: &mut ProbeInfo,
                         codec_type: &str,
                         width: u32,
                         height: u32,
                         avg_fps: Option<(u32, u32)>,
                         r_fps: Option<(u32, u32)>,
                         rotation: i32,
                         attached_pic: bool| {
        if codec_type == "video" && !attached_pic && !info.has_video && width > 0 && height > 0 {
            let rotated = (rotation.abs() % 180) == 90;
            let (w, h) = if rotated { (height, width) } else { (width, height) };
            if w <= MAX_VIDEO_DIM && h <= MAX_VIDEO_DIM {
                info.has_video = true;
                info.video_width = w;
                info.video_height = h;
                let (num, den) = avg_fps.or(r_fps).unwrap_or((DEFAULT_FPS_NUM, DEFAULT_FPS_DEN));
                info.fps_num = num;
                info.fps_den = den;
            }
        } else if codec_type == "audio" {
            info.has_audio = true;
        }
    };

    for raw in stdout.lines() {
        let line = raw.trim();
        match line {
            "[STREAM]" => {
                in_stream = true;
                codec_type.clear();
                width = 0;
                height = 0;
                avg_fps = None;
                r_fps = None;
                rotation = 0;
                attached_pic = false;
            }
            "[/STREAM]" => {
                if in_stream {
                    finish_stream(&mut info, &codec_type, width, height, avg_fps, r_fps, rotation, attached_pic);
                    in_stream = false;
                }
            }
            "[FORMAT]" => in_format = true,
            "[/FORMAT]" => in_format = false,
            _ => {
                let Some((key, val)) = line.split_once('=') else { continue };
                if in_stream {
                    match key {
                        "codec_type" => codec_type = val.to_string(),
                        "width" => width = val.parse().unwrap_or(0),
                        "height" => height = val.parse().unwrap_or(0),
                        "avg_frame_rate" => avg_fps = parse_ratio(val),
                        "r_frame_rate" => r_fps = parse_ratio(val),
                        "TAG:rotate" | "rotation" => {
                            if let Ok(deg) = val.parse::<f64>() {
                                rotation = deg.round() as i32;
                            }
                        }
                        "DISPOSITION:attached_pic" => attached_pic = val == "1",
                        _ => {}
                    }
                } else if in_format
                    && key == "duration"
                    && let Ok(secs) = val.parse::<f64>()
                    && secs.is_finite()
                    && secs > 0.0
                    && secs < MAX_DURATION_SECS
                {
                    info.duration_secs = secs;
                }
            }
        }
    }
    info
}

fn probe_file(path: &str) -> Result<ProbeInfo, String> {
    let mut cmd = Command::new("ffprobe");
    configure_command(&mut cmd);
    cmd.args([
        "-v",
        "error",
        "-show_entries",
        "format=duration:stream=codec_type,width,height,avg_frame_rate,r_frame_rate:stream_disposition=attached_pic:stream_tags=rotate:stream_side_data=rotation",
        "-of",
        "default=noprint_wrappers=0",
        path,
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    let output = cmd.output().map_err(|e| format!("No se pudo ejecutar ffprobe: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(if stderr.is_empty() {
            format!("ffprobe falló con estado {}", output.status)
        } else {
            format!("ffprobe: {stderr}")
        });
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(parse_ffprobe_output(&stdout))
}

/// Devuelve `true` si `path` es una URL de stream de red (RTMP, HLS, RTSP, HTTP, SRT, UDP, TCP).
pub fn is_network_url(path: &str) -> bool {
    let lower = path.trim().to_ascii_lowercase();
    lower.starts_with("rtmp://")
        || lower.starts_with("rtmps://")
        || lower.starts_with("rtsp://")
        || lower.starts_with("rtsps://")
        || lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("srt://")
        || lower.starts_with("udp://")
        || lower.starts_with("tcp://")
        || lower.starts_with("mms://")
}

/// Opciones de lectura de `MediaReader` (velocidad, decodificación hardware).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MediaReaderOptions {
    pub speed_percent: u32,
    pub hw_decode: bool,
}

impl Default for MediaReaderOptions {
    fn default() -> Self {
        Self { speed_percent: 100, hw_decode: false }
    }
}

/// Archivo audiovisual abierto mediante `ffprobe`/`ffmpeg`.
pub struct MediaAsset {
    path: String,
    probe: ProbeInfo,
    probe_error: Option<String>,
}

impl MediaAsset {
    pub fn open(path: &str) -> Self {
        if path.is_empty() {
            return Self {
                path: String::new(),
                probe: ProbeInfo::default(),
                probe_error: Some("Ruta de vídeo vacía".into()),
            };
        }
        match probe_file(path) {
            Ok(probe) => Self { path: path.to_string(), probe, probe_error: None },
            Err(err) => Self { path: path.to_string(), probe: ProbeInfo::default(), probe_error: Some(err) },
        }
    }

    /// Duración en segundos (0 si no se conoce).
    pub fn duration_secs(&self) -> f64 {
        self.probe.duration_secs
    }

    pub fn has_audio(&self) -> bool {
        self.probe.has_audio
    }

    pub fn has_video(&self) -> bool {
        self.probe.has_video
    }

    /// Tamaño de presentación `(ancho, alto)` de la primera pista de vídeo (con rotación aplicada).
    pub fn video_size(&self) -> Option<(f32, f32)> {
        if self.probe.has_video && self.probe.video_width > 0 && self.probe.video_height > 0 {
            Some((self.probe.video_width as f32, self.probe.video_height as f32))
        } else {
            None
        }
    }

    /// Abre una pasada de lectura desde `start`, con imagen si `with_video` y audio
    /// en PCM float32 intercalado a `audio_rate` Hz y `channels` canales.
    pub fn reader(&self, start: Duration, with_video: bool, audio_rate: u32, channels: u32) -> Result<MediaReader, String> {
        self.reader_with_options(start, with_video, audio_rate, channels, MediaReaderOptions::default())
    }

    /// Abre una pasada de lectura con opciones avanzadas (velocidad y decodificación hardware).
    pub fn reader_with_options(
        &self,
        start: Duration,
        with_video: bool,
        audio_rate: u32,
        channels: u32,
        opts: MediaReaderOptions,
    ) -> Result<MediaReader, String> {
        if !(8_000..=384_000).contains(&audio_rate) || !(1..=32).contains(&channels) {
            return Err("Formato PCM fuera de rango".into());
        }
        if let Some(err) = &self.probe_error {
            return Err(err.clone());
        }
        let want_video = with_video && self.probe.has_video;
        let want_audio = self.probe.has_audio;
        if !want_video && !want_audio {
            return Err("El archivo no tiene pistas de vídeo ni de audio".into());
        }

        let video = if want_video {
            Some(spawn_video_stream(&self.path, &self.probe, start, opts)?)
        } else {
            None
        };
        let audio = if want_audio {
            match spawn_audio_stream(&self.path, start, audio_rate, channels, opts) {
                Ok(stream) => Some(stream),
                Err(err) => {
                    if let Some(mut v) = video {
                        v.stop();
                    }
                    return Err(err);
                }
            }
        } else {
            None
        };

        Ok(MediaReader {
            has_video: video.is_some(),
            has_audio: audio.is_some(),
            video: Mutex::new(video),
            audio: Mutex::new(audio),
        })
    }
}

/// Fotograma de vídeo decodificado con su tiempo de presentación.
pub struct VideoSample {
    pts: Duration,
    frame: FrameBuffer,
}

impl VideoSample {
    pub fn pts(&self) -> Duration {
        self.pts
    }

    pub fn into_image(self) -> Option<FrameBuffer> {
        Some(self.frame)
    }
}

/// Bloque de audio PCM float32 intercalado con su tiempo de presentación.
pub struct AudioSample {
    pts: Duration,
    frames: usize,
    samples: Vec<f32>,
}

impl AudioSample {
    pub fn pts(&self) -> Duration {
        self.pts
    }

    pub fn sample_count(&self) -> usize {
        self.frames
    }

    pub fn copy_f32(&self, out: &mut Vec<f32>) -> bool {
        out.clear();
        out.extend_from_slice(&self.samples);
        true
    }
}

struct VideoStream {
    child: Child,
    stdout: Option<ChildStdout>,
    pool: FrameBufferPool,
    format: PixelFormat,
    width: usize,
    height: usize,
    scratch: Vec<u8>,
    start: Duration,
    fps: f64,
    frames_emitted: u64,
    eof: bool,
    stopped: bool,
}

impl VideoStream {
    fn next(&mut self) -> Option<VideoSample> {
        if self.eof {
            return None;
        }
        let stdout = self.stdout.as_mut()?;
        match read_exact_or_eof(stdout, &mut self.scratch) {
            Ok(true) => {}
            Ok(false) | Err(_) => {
                self.eof = true;
                return None;
            }
        }

        let mut buf = self.pool.next_mut()?;
        {
            let mut lock = buf.lock()?;
            match self.format {
                PixelFormat::Nv12 => {
                    let y_bytes = self.width * self.height;
                    {
                        let y_plane = lock.plane_mut(0)?;
                        for row in 0..self.height {
                            let src = &self.scratch[row * self.width..(row + 1) * self.width];
                            let dst = &mut y_plane.data[row * y_plane.stride..row * y_plane.stride + self.width];
                            dst.copy_from_slice(src);
                        }
                    }
                    {
                        let uv_plane = lock.plane_mut(1)?;
                        let uv_rows = self.height / 2;
                        let uv_row_bytes = self.width;
                        for row in 0..uv_rows {
                            let src_off = y_bytes + row * uv_row_bytes;
                            let src = &self.scratch[src_off..src_off + uv_row_bytes];
                            let dst = &mut uv_plane.data[row * uv_plane.stride..row * uv_plane.stride + uv_row_bytes];
                            dst.copy_from_slice(src);
                        }
                    }
                }
                PixelFormat::Bgra8 => {
                    let row_bytes = self.width * 4;
                    let plane = lock.plane_mut(0)?;
                    for row in 0..self.height {
                        let src = &self.scratch[row * row_bytes..(row + 1) * row_bytes];
                        let dst = &mut plane.data[row * plane.stride..row * plane.stride + row_bytes];
                        dst.copy_from_slice(src);
                    }
                }
                PixelFormat::R8 => return None,
            }
        }

        let pts = clamp_pts(self.start.as_secs_f64() + self.frames_emitted as f64 / self.fps);
        self.frames_emitted += 1;
        Some(VideoSample { pts, frame: buf.into_shared() })
    }

    fn finish(&mut self) -> Option<String> {
        if self.stopped {
            return None;
        }
        self.stopped = true;
        let finished_naturally = self.eof;
        self.stdout.take();
        reap_child(&mut self.child, finished_naturally)
    }

    fn stop(&mut self) {
        let _ = self.finish();
    }
}

impl Drop for VideoStream {
    fn drop(&mut self) {
        self.stop();
    }
}

struct AudioStream {
    child: Child,
    stdout: Option<ChildStdout>,
    channels: usize,
    sample_rate: u32,
    scratch: Vec<u8>,
    start: Duration,
    frames_emitted: u64,
    eof: bool,
    stopped: bool,
}

impl AudioStream {
    fn next(&mut self) -> Option<AudioSample> {
        if self.eof {
            return None;
        }
        let stdout = self.stdout.as_mut()?;
        let bytes_read = match read_chunk_or_eof(stdout, &mut self.scratch) {
            Ok(n) if n > 0 => n,
            _ => {
                self.eof = true;
                return None;
            }
        };
        let frame_bytes = self.channels * 4;
        let frames = bytes_read / frame_bytes;
        if frames == 0 {
            self.eof = true;
            return None;
        }
        let sample_count = frames * self.channels;
        let mut samples = Vec::with_capacity(sample_count);
        let (chunks, _) = self.scratch[..sample_count * 4].as_chunks::<4>();
        for chunk in chunks {
            samples.push(f32::from_le_bytes(*chunk));
        }
        let pts = clamp_pts(self.start.as_secs_f64() + self.frames_emitted as f64 / self.sample_rate as f64);
        self.frames_emitted += frames as u64;
        Some(AudioSample { pts, frames, samples })
    }

    fn finish(&mut self) -> Option<String> {
        if self.stopped {
            return None;
        }
        self.stopped = true;
        let finished_naturally = self.eof;
        self.stdout.take();
        reap_child(&mut self.child, finished_naturally)
    }

    fn stop(&mut self) {
        let _ = self.finish();
    }
}

impl Drop for AudioStream {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Una pasada de lectura sincronizada por el archivo.
pub struct MediaReader {
    has_video: bool,
    has_audio: bool,
    video: Mutex<Option<VideoStream>>,
    audio: Mutex<Option<AudioStream>>,
}

impl MediaReader {
    pub fn has_audio(&self) -> bool {
        self.has_audio
    }

    pub fn has_video(&self) -> bool {
        self.has_video
    }

    /// Siguiente fotograma (`None` al acabar o sin vídeo).
    pub fn next_video(&self) -> Option<VideoSample> {
        self.video.lock().ok()?.as_mut()?.next()
    }

    /// Siguiente bloque de audio (`None` al acabar o sin audio).
    pub fn next_audio(&self) -> Option<AudioSample> {
        self.audio.lock().ok()?.as_mut()?.next()
    }

    /// Termina la pasada: detiene los subprocesos y devuelve el error si falló.
    pub fn finish(&self) -> Option<String> {
        let video_err = self.video.lock().ok().and_then(|mut g| g.as_mut().and_then(VideoStream::finish));
        let audio_err = self.audio.lock().ok().and_then(|mut g| g.as_mut().and_then(AudioStream::finish));
        video_err.or(audio_err)
    }
}

fn add_network_input_args(cmd: &mut Command, path: &str) {
    let lower = path.trim().to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        cmd.args(["-reconnect", "1", "-reconnect_streamed", "1", "-reconnect_delay_max", "5"]);
    } else if lower.starts_with("rtsp://") || lower.starts_with("rtsps://") {
        cmd.args(["-rtsp_transport", "tcp"]);
    }
}

fn atempo_filter_chain(speed_percent: u32) -> Option<String> {
    let clamped = speed_percent.clamp(25, 400);
    if clamped == 100 {
        return None;
    }
    let mut factor = clamped as f64 / 100.0;
    let mut parts = Vec::new();
    while factor > 2.0 {
        parts.push("atempo=2.0".to_string());
        factor /= 2.0;
    }
    while factor < 0.5 {
        parts.push("atempo=0.5".to_string());
        factor /= 0.5;
    }
    parts.push(format!("atempo={factor:.4}"));
    Some(parts.join(","))
}

fn spawn_video_stream(
    path: &str,
    probe: &ProbeInfo,
    start: Duration,
    opts: MediaReaderOptions,
) -> Result<VideoStream, String> {
    let w = probe.video_width;
    let h = probe.video_height;
    let even = w.is_multiple_of(2) && h.is_multiple_of(2);
    let (format, pix_fmt, frame_bytes) = if even {
        let bytes = (w as usize)
            .checked_mul(h as usize)
            .and_then(|px| px.checked_mul(3))
            .map(|n| n / 2)
            .ok_or_else(|| "Dimensiones de vídeo fuera de rango".to_string())?;
        (PixelFormat::Nv12, "nv12", bytes)
    } else {
        let bytes = (w as usize)
            .checked_mul(h as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| "Dimensiones de vídeo fuera de rango".to_string())?;
        (PixelFormat::Bgra8, "bgra", bytes)
    };

    let pool = FrameBufferPool::new(w, h, format, ColorMatrix::Bt709Video)
        .ok_or_else(|| format!("No se pudo crear el pool de vídeo {w}x{h}"))?;

    let speed = opts.speed_percent.clamp(25, 400) as f64 / 100.0;
    let fps_arg = probe.fps_arg();
    let speed_prefix = if opts.speed_percent != 100 && !is_network_url(path) {
        format!("setpts=PTS/{speed:.4},")
    } else {
        String::new()
    };
    let vf = if format == PixelFormat::Nv12 {
        format!("{speed_prefix}fps={fps_arg},scale=out_color_matrix=bt709:out_range=tv")
    } else {
        format!("{speed_prefix}fps={fps_arg}")
    };

    let mut cmd = Command::new("ffmpeg");
    configure_command(&mut cmd);
    cmd.args(["-hide_banner", "-loglevel", "fatal", "-nostdin"]);
    if opts.hw_decode {
        cmd.args(["-hwaccel", "auto"]);
    }
    if is_network_url(path) {
        add_network_input_args(&mut cmd, path);
    } else if !start.is_zero() {
        cmd.args(["-ss", &format!("{:.6}", start.as_secs_f64())]);
    }
    cmd.args([
        "-i",
        path,
        "-map",
        "0:v:0",
        "-an",
        "-sn",
        "-dn",
        "-vf",
        &vf,
        "-f",
        "rawvideo",
        "-pix_fmt",
        pix_fmt,
        "pipe:1",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| format!("No se pudo lanzar ffmpeg (vídeo): {e}"))?;
    let stdout = child.stdout.take().ok_or_else(|| "ffmpeg (vídeo) sin stdout".to_string())?;

    Ok(VideoStream {
        child,
        stdout: Some(stdout),
        pool,
        format,
        width: w as usize,
        height: h as usize,
        scratch: vec![0u8; frame_bytes],
        start,
        fps: probe.fps(),
        frames_emitted: 0,
        eof: false,
        stopped: false,
    })
}

fn spawn_audio_stream(
    path: &str,
    start: Duration,
    audio_rate: u32,
    channels: u32,
    opts: MediaReaderOptions,
) -> Result<AudioStream, String> {
    let mut cmd = Command::new("ffmpeg");
    configure_command(&mut cmd);
    cmd.args(["-hide_banner", "-loglevel", "fatal", "-nostdin"]);
    if is_network_url(path) {
        add_network_input_args(&mut cmd, path);
    } else if !start.is_zero() {
        cmd.args(["-ss", &format!("{:.6}", start.as_secs_f64())]);
    }
    cmd.args(["-i", path, "-map", "0:a:0", "-vn", "-sn", "-dn"]);
    if !is_network_url(path)
        && let Some(af) = atempo_filter_chain(opts.speed_percent)
    {
        cmd.args(["-af", &af]);
    }
    cmd.args([
        "-f",
        "f32le",
        "-acodec",
        "pcm_f32le",
        "-ar",
        &audio_rate.to_string(),
        "-ac",
        &channels.to_string(),
        "pipe:1",
    ])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|e| format!("No se pudo lanzar ffmpeg (audio): {e}"))?;
    let stdout = child.stdout.take().ok_or_else(|| "ffmpeg (audio) sin stdout".to_string())?;

    let chunk_bytes = AUDIO_CHUNK_FRAMES * channels as usize * 4;
    Ok(AudioStream {
        child,
        stdout: Some(stdout),
        channels: channels as usize,
        sample_rate: audio_rate,
        scratch: vec![0u8; chunk_bytes],
        start,
        frames_emitted: 0,
        eof: false,
        stopped: false,
    })
}

fn clamp_pts(secs: f64) -> Duration {
    if secs.is_finite() && (0.0..MAX_DURATION_SECS).contains(&secs) {
        Duration::from_secs_f64(secs)
    } else {
        Duration::ZERO
    }
}

/// Lee exactamente `buf.len()` bytes; devuelve `Ok(false)` al llegar a EOF.
fn read_exact_or_eof(reader: &mut impl Read, buf: &mut [u8]) -> io::Result<bool> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => return Ok(false),
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

/// Rellena `buf` hasta completarlo o llegar a EOF, devolviendo el total de bytes leídos.
fn read_chunk_or_eof(reader: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

fn reap_child(child: &mut Child, finished_naturally: bool) -> Option<String> {
    if !finished_naturally {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    let mut stderr_text = String::new();
    if let Some(mut stderr) = child.stderr.take() {
        let _ = stderr.read_to_string(&mut stderr_text);
    }
    match child.wait() {
        Ok(status) if status.success() => None,
        Ok(status) => {
            let trimmed = stderr_text.trim();
            Some(if trimmed.is_empty() {
                format!("ffmpeg terminó con estado {status}")
            } else {
                format!("ffmpeg: {trimmed}")
            })
        }
        Err(e) => Some(format!("Error esperando a ffmpeg: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ffprobe_detects_streams_rotation_and_duration() {
        let sample = "\
[STREAM]
codec_type=video
width=1920
height=1080
r_frame_rate=30/1
avg_frame_rate=30000/1001
DISPOSITION:attached_pic=0
[SIDE_DATA]
rotation=-90
[/SIDE_DATA]
[/STREAM]
[STREAM]
codec_type=audio
r_frame_rate=0/0
avg_frame_rate=0/0
DISPOSITION:attached_pic=0
[/STREAM]
[FORMAT]
duration=12.500000
[/FORMAT]
";
        let info = parse_ffprobe_output(sample);
        assert!(info.has_video);
        assert!(info.has_audio);
        assert_eq!((info.video_width, info.video_height), (1080, 1920));
        assert_eq!((info.fps_num, info.fps_den), (30000, 1001));
        assert!((info.duration_secs - 12.5).abs() < 1e-6);
    }

    #[test]
    fn parse_ffprobe_ignores_attached_cover_art() {
        let sample = "\
[STREAM]
codec_type=audio
DISPOSITION:attached_pic=0
[/STREAM]
[STREAM]
codec_type=video
width=500
height=500
DISPOSITION:attached_pic=1
[/STREAM]
[FORMAT]
duration=42.0
[/FORMAT]
";
        let info = parse_ffprobe_output(sample);
        assert!(!info.has_video);
        assert!(info.has_audio);
        assert!((info.duration_secs - 42.0).abs() < 1e-6);
    }

    #[test]
    fn decode_synthetic_mp4_produces_synced_video_and_audio() {
        let path = std::env::temp_dir().join(format!("streamo_media_test_{}.mp4", std::process::id()));
        let path_str = path.to_string_lossy().to_string();

        let status = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc=duration=0.4:size=64x48:rate=25",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000:duration=0.4",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-movflags",
                "+faststart",
                &path_str,
            ])
            .status();

        let Ok(status) = status else {
            // ffmpeg no disponible en el entorno.
            return;
        };
        assert!(status.success(), "ffmpeg failed to generate synthetic test MP4");

        let asset = MediaAsset::open(&path_str);
        assert!(asset.has_video());
        assert!(asset.has_audio());
        assert_eq!(asset.video_size(), Some((64.0, 48.0)));
        assert!(asset.duration_secs() >= 0.35 && asset.duration_secs() <= 0.55);

        let reader = asset.reader(Duration::ZERO, true, 48_000, 2).expect("open MediaReader");
        assert!(reader.has_video());
        assert!(reader.has_audio());

        let mut video_frames = 0usize;
        let mut last_vpts = Duration::ZERO;
        while let Some(sample) = reader.next_video() {
            let pts = sample.pts();
            if video_frames > 0 {
                assert!(pts > last_vpts, "video PTS must be strictly increasing");
            }
            last_vpts = pts;
            let frame = sample.into_image().expect("video sample must contain FrameBuffer");
            assert_eq!((frame.width(), frame.height()), (64, 48));
            assert_eq!(frame.pixel_format(), Some(PixelFormat::Nv12));
            video_frames += 1;
        }
        assert!((8..=12).contains(&video_frames), "expected ~10 frames, got {video_frames}");

        let mut audio_frames = 0usize;
        let mut last_apts = Duration::ZERO;
        let mut pcm = Vec::new();
        let mut energy = 0.0f64;
        while let Some(sample) = reader.next_audio() {
            let pts = sample.pts();
            if audio_frames > 0 {
                assert!(pts >= last_apts, "audio PTS must be non-decreasing");
            }
            last_apts = pts;
            assert!(sample.copy_f32(&mut pcm));
            assert_eq!(pcm.len(), sample.sample_count() * 2);
            energy += pcm.iter().map(|&s| f64::from(s) * f64::from(s)).sum::<f64>();
            audio_frames += sample.sample_count();
        }
        assert!(audio_frames >= 15_000, "expected ~19200 stereo frames, got {audio_frames}");
        assert!(energy > 10.0, "expected audible sine energy, got {energy}");
        assert_eq!(reader.finish(), None);

        // Seek a mitad del archivo: los PTS arrancan desde ~0.2 s.
        let seek_start = Duration::from_millis(200);
        let seek_reader = asset.reader(seek_start, true, 48_000, 2).expect("open seek MediaReader");
        let first_video = seek_reader.next_video().expect("expected video frame after seek");
        assert!(first_video.pts() >= seek_start);
        assert_eq!(seek_reader.finish(), None);

        let _ = std::fs::remove_file(&path);
    }
}
