//! Lectura de archivos de vídeo y audio en macOS (envoltorio sobre `AVAssetReader`).

use crate::cm::{SampleBufferExt, seconds};
use crate::frame::FrameBuffer;
use crate::macos::av::{Asset, Reader};
use objc2::rc::Retained;
use objc2_core_media::CMSampleBuffer;
use std::time::Duration;

const MAX_DURATION_SECS: f64 = 1.0e7;

fn sample_pts(sample: &CMSampleBuffer) -> Duration {
    let secs = seconds(sample.pts());
    let valid = secs.is_finite() && (0.0..MAX_DURATION_SECS).contains(&secs);
    Duration::from_secs_f64(if valid { secs } else { 0.0 })
}

/// Devuelve `true` si `path` es una URL de stream de red.
pub fn is_network_url(path: &str) -> bool {
    let lower = path.trim().to_ascii_lowercase();
    lower.starts_with("rtmp://")
        || lower.starts_with("rtmps://")
        || lower.starts_with("rtsp://")
        || lower.starts_with("rtsps://")
        || lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("srt://")
}

/// Opciones de lectura de `MediaReader`.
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

/// Archivo audiovisual abierto con `AVURLAsset`.
pub struct MediaAsset(Asset);

impl MediaAsset {
    pub fn open(path: &str) -> Self {
        Self(Asset::open(path))
    }

    pub fn duration_secs(&self) -> f64 {
        self.0.duration_secs()
    }

    pub fn has_audio(&self) -> bool {
        self.0.has_audio()
    }

    pub fn has_video(&self) -> bool {
        self.0.video_geometry().is_some()
    }

    /// Tamaño de presentación `(ancho, alto)` teniendo en cuenta la rotación del vídeo.
    pub fn video_size(&self) -> Option<(f32, f32)> {
        objc2::rc::autoreleasepool(|_| {
            let (size, turn) = self.0.video_geometry()?;
            let rotated = turn.b.abs() > 0.5 && turn.c.abs() > 0.5;
            let (w, h) = if rotated { (size.height, size.width) } else { (size.width, size.height) };
            (w > 0.0 && h > 0.0).then_some((w as f32, h as f32))
        })
    }

    pub fn reader(&self, start: Duration, with_video: bool, audio_rate: u32, channels: u32) -> Result<MediaReader, String> {
        self.0.reader(start, with_video, audio_rate, channels).map(MediaReader)
    }

    pub fn reader_with_options(
        &self,
        start: Duration,
        with_video: bool,
        audio_rate: u32,
        channels: u32,
        _opts: MediaReaderOptions,
    ) -> Result<MediaReader, String> {
        self.reader(start, with_video, audio_rate, channels)
    }
}

/// Una pasada de lectura por el archivo con `AVAssetReader`.
pub struct MediaReader(Reader);

impl MediaReader {
    pub fn has_audio(&self) -> bool {
        self.0.has_audio()
    }

    pub fn has_video(&self) -> bool {
        self.0.has_video()
    }

    pub fn next_video(&self) -> Option<VideoSample> {
        self.0.next_video().map(VideoSample)
    }

    pub fn next_audio(&self) -> Option<AudioSample> {
        self.0.next_audio().map(AudioSample)
    }

    pub fn finish(&self) -> Option<String> {
        self.0.finish()
    }
}

/// Fotograma de vídeo decodificado (`CMSampleBuffer`).
pub struct VideoSample(Retained<CMSampleBuffer>);

impl VideoSample {
    pub fn pts(&self) -> Duration {
        sample_pts(&self.0)
    }

    pub fn into_image(self) -> Option<FrameBuffer> {
        self.0.image().map(FrameBuffer::from_pixel_buffer)
    }
}

/// Bloque de audio PCM decodificado (`CMSampleBuffer`).
pub struct AudioSample(Retained<CMSampleBuffer>);

impl AudioSample {
    pub fn pts(&self) -> Duration {
        sample_pts(&self.0)
    }

    pub fn sample_count(&self) -> usize {
        self.0.sample_count()
    }

    pub fn copy_f32(&self, out: &mut Vec<f32>) -> bool {
        self.0.copy_f32(out)
    }
}
