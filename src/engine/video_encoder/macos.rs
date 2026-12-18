//! Backend de codificación de vídeo con VideoToolbox para macOS.

use super::{CallbackCtx, VideoEncoderBackend, VideoEncoderConfig};
use crate::engine::sys::{BufferPool, ColorMatrix, PixelBuffer, as_cfdict, dict, set_bool};
use crate::config::{EncoderKind, H264Profile, RateControl};
use anyhow::{Result, bail};
use objc2_core_foundation::{CFArray, CFBoolean, CFNumber, CFType};
use objc2_core_media::{CMSampleBuffer, CMTime, CMTimeFlags, kCMVideoCodecType_H264, kCMVideoCodecType_HEVC};
use objc2_core_video::kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange;
use platform::cm::SampleBufferExt;
use platform::consts::*;
use platform::vt::CompressionSession;
use std::sync::Arc;
use std::sync::atomic::Ordering;

pub(super) struct MacBackend {
    session: Arc<CompressionSession>,
    /// La sesión acepta `ConstantBitRate` (si no, va por bitrate medio con límites).
    cbr: bool,
    /// VideoToolbox confirma que codifica el chip (`None`: no lo informa).
    hardware: Option<bool>,
    rate_control: RateControl,
    real_time: bool,
}

impl VideoEncoderBackend for MacBackend {
    fn hardware(&self) -> Option<bool> {
        self.hardware
    }

    fn set_bitrate(&self, kbps: u32) -> bool {
        let bps = (u64::from(kbps.clamp(100, 500_000)) * 1000).min(i32::MAX as u64) as i32;
        if self.cbr {
            self.session.set(kVTCompressionPropertyKey_ConstantBitRate(), &CFNumber::new_i32(bps)) == 0
        } else {
            set_average(&self.session, bps, self.rate_control, self.real_time)
        }
    }

    fn encode_frame(&self, frame: &PixelBuffer, pts_ms: u64, duration_ms: u64, force_keyframe: bool) -> i32 {
        let pts = CMTime { value: pts_ms as i64, timescale: 1000, flags: CMTimeFlags::Valid, epoch: 0 };
        let duration =
            CMTime { value: duration_ms as i64, timescale: 1000, flags: CMTimeFlags::Valid, epoch: 0 };
        let props = force_keyframe.then(|| {
            let d = dict();
            set_bool(&d, kVTEncodeFrameOptionKey_ForceKeyFrame(), true);
            d
        });
        self.session.encode(&frame.0, pts, duration, props.as_ref().map(as_cfdict))
    }

    fn invalidate(&self) {
        self.session.invalidate();
    }
}

/// Bitrate medio con un límite duro por ventana de 1 s.
fn set_average(s: &CompressionSession, bps: i32, rate_control: RateControl, real_time: bool) -> bool {
    let ok = s.set(kVTCompressionPropertyKey_AverageBitRate(), &CFNumber::new_i32(bps)) == 0;
    let factor = match (rate_control, real_time) {
        (RateControl::Cbr, _) => 1.15,
        (RateControl::Abr, true) => 1.5,
        (RateControl::Abr, false) => 2.0,
    };
    let bytes = CFNumber::new_i64(((bps as f64 * factor / 8.0).max(1.0)) as i64);
    let secs = CFNumber::new_f64(1.0);
    let limits = CFArray::<CFType>::from_objects(&[&**bytes, &**secs]);
    s.set(kVTCompressionPropertyKey_DataRateLimits(), &limits);
    ok
}

/// Lo que VideoToolbox dice que usa de verdad la sesión.
fn using_hardware(s: &CompressionSession) -> Option<bool> {
    let value = s.get(kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder())?;
    value.downcast_ref::<CFBoolean>().map(|b| b.as_bool())
}

/// Crea y configura una sesión VideoToolbox que publica en `ctx`.
pub(super) fn open_backend(
    cfg: &VideoEncoderConfig,
    input_size: (u32, u32),
    kbps: u32,
    ctx: &Arc<CallbackCtx>,
) -> Result<(Arc<dyn VideoEncoderBackend>, u64)> {
    let trace_timings = crate::engine::frame_timings_enabled();
    let start = trace_timings.then(std::time::Instant::now);
    let hevc = cfg.kind.is_hevc();
    let codec = if hevc { kCMVideoCodecType_HEVC } else { kCMVideoCodecType_H264 };
    let spec = dict();
    match cfg.kind {
        EncoderKind::H264Hardware | EncoderKind::HevcHardware => {
            set_bool(&spec, kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder(), true);
            set_bool(&spec, kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder(), true);
        }
        EncoderKind::H264Software => {
            set_bool(&spec, kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder(), false);
        }
    }
    let generation = ctx.generation.load(Ordering::Acquire) + 1;
    let callback_ctx = ctx.clone();
    let session = CompressionSession::new(
        cfg.width as i32,
        cfg.height as i32,
        codec,
        Some(as_cfdict(&spec)),
        // Los frames salen del pool NV12 del compositor con este tamaño.
        Some((input_size.0, input_size.1, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange)),
        move |sample| on_output(&callback_ctx, generation, sample),
    );
    let session = match session {
        Ok(session) => session,
        Err(status) => bail!(
            "{}",
            trf!(
                "No se pudo crear el codificador {} (VideoToolbox {status})",
                "Could not create the {} encoder (VideoToolbox {status})",
                cfg.kind.label()
            )
        ),
    };
    let s = &session;
    let bps = (u64::from(kbps.clamp(100, 500_000)) * 1000).min(i32::MAX as u64) as i32;
    let fps = cfg.fps.clamp(1, 1000) as i32;
    s.set(kVTCompressionPropertyKey_RealTime(), CFBoolean::new(cfg.real_time));
    // Evita que VideoToolbox sacrifique nitidez por velocidad o ahorro de energía.
    s.set(kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality(), CFBoolean::new(false));
    s.set(kVTCompressionPropertyKey_MaximizePowerEfficiency(), CFBoolean::new(false));
    s.set(kVTCompressionPropertyKey_AllowFrameReordering(), CFBoolean::new(false));
    let profile = if hevc {
        kVTProfileLevel_HEVC_Main_AutoLevel()
    } else {
        match cfg.profile {
            H264Profile::Baseline => kVTProfileLevel_H264_Baseline_AutoLevel(),
            H264Profile::Main => kVTProfileLevel_H264_Main_AutoLevel(),
            H264Profile::High => kVTProfileLevel_H264_High_AutoLevel(),
        }
    };
    s.set(kVTCompressionPropertyKey_ProfileLevel(), profile);
    if !hevc && cfg.profile != H264Profile::Baseline {
        s.set(kVTCompressionPropertyKey_H264EntropyMode(), kVTH264EntropyMode_CABAC());
    }
    s.set(kVTCompressionPropertyKey_ExpectedFrameRate(), &CFNumber::new_i32(fps));
    let key_sec = cfg.keyframe_sec.clamp(1, 10) as i32 + 1;
    s.set(kVTCompressionPropertyKey_MaxKeyFrameInterval(), &CFNumber::new_i32(fps * key_sec));
    s.set(kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration(), &CFNumber::new_f64(key_sec as f64));
    s.set(kVTCompressionPropertyKey_ColorPrimaries(), kCVImageBufferColorPrimaries_ITU_R_709_2());
    s.set(kVTCompressionPropertyKey_TransferFunction(), kCVImageBufferTransferFunction_sRGB());
    s.set(kVTCompressionPropertyKey_YCbCrMatrix(), kCVImageBufferYCbCrMatrix_ITU_R_709_2());

    let quality_ok = cfg.quality.is_some_and(|q| {
        s.set(kVTCompressionPropertyKey_Quality(), &CFNumber::new_f32(q.clamp(0.1, 1.0))) == 0
    });
    let cbr = !quality_ok
        && cfg.rate_control == RateControl::Cbr
        && s.set(kVTCompressionPropertyKey_ConstantBitRate(), &CFNumber::new_i32(bps)) == 0;
    if !quality_ok && !cbr {
        set_average(s, bps, cfg.rate_control, cfg.real_time);
    }
    s.prepare();
    let hardware = using_hardware(s);
    if cfg.kind != EncoderKind::H264Software && hardware == Some(false) {
        log::warn!("VideoToolbox: {} no usa el codificador por hardware", cfg.kind.label());
    }
    let ready = trace_timings.then(std::time::Instant::now);
    warm_up(s, input_size, fps);
    if let (Some(start), Some(ready)) = (start, ready) {
        log::info!(
            "VideoToolbox {}×{}: preparar={:.2} ms precalentar={:.2} ms",
            cfg.width,
            cfg.height,
            ready.saturating_duration_since(start).as_secs_f64() * 1000.0,
            ready.elapsed().as_secs_f64() * 1000.0,
        );
    }
    Ok((
        Arc::new(MacBackend {
            session: Arc::new(session),
            cbr,
            hardware,
            rate_control: cfg.rate_control,
            real_time: cfg.real_time,
        }),
        generation,
    ))
}

/// El primer envío puede inicializar el Media Engine incluso después de
/// PrepareToEncodeFrames. Lo hacemos antes de publicar la sesión al compositor.
fn warm_up(session: &CompressionSession, (w, h): (u32, u32), fps: i32) {
    let frame = BufferPool::new(w, h, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, ColorMatrix::Bt709)
        .and_then(|pool| pool.next());
    let Some(frame) = frame else {
        log::warn!("No se pudo reservar el frame de precalentamiento de VideoToolbox");
        return;
    };
    let pts = CMTime { value: -1, timescale: fps, flags: CMTimeFlags::Valid, epoch: 0 };
    let duration = CMTime { value: 1, ..pts };
    let status = session.warm_up(&frame.0, pts, duration);
    if status != 0 {
        log::warn!("VideoToolbox no pudo precalentar el codificador ({status})");
    }
}

/// Cada muestra codificada (o fallida) de VideoToolbox.
fn on_output(ctx: &CallbackCtx, generation: u64, sample: Result<&CMSampleBuffer, i32>) {
    let sample = match sample {
        Ok(sample) => sample,
        Err(status) => {
            ctx.record_error(generation, status);
            return;
        }
    };
    let len = sample.data_len();
    let pts_ms = time_ms(sample.pts());
    let dts = sample.dts();
    let dts_ms = if dts.flags.contains(CMTimeFlags::Valid) { time_ms(dts) } else { pts_ms };
    let keyframe = sample.is_keyframe();
    let config = if keyframe { sample.format_atom(if ctx.hevc { "hvcC" } else { "avcC" }) } else { None };
    ctx.emit_packet(generation, pts_ms, dts_ms, keyframe, config.as_deref(), len, |body| {
        sample.append_data(body, len)
    });
}

fn time_ms(t: CMTime) -> i64 {
    if t.timescale <= 0 {
        return 0;
    }
    (t.value as i128 * 1000 / t.timescale as i128) as i64
}
