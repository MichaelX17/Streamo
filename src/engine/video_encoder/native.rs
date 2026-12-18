//! Backend de codificación de vídeo multiplataforma (Linux VA-API/NVENC/x264 y
//! Windows Media Foundation) apoyado en `platform::encoder::PlatformVideoEncoder`.

use super::{CallbackCtx, VideoEncoderBackend, VideoEncoderConfig};
use crate::config::{EncoderKind, H264Profile, RateControl};
use crate::engine::sys::PixelBuffer;
use anyhow::{Result, bail};
use platform::encoder::{
    PlatformVideoEncoder, VideoCodec, VideoEncoderParams, VideoProfile, VideoRateControl,
};
use std::sync::Arc;
use std::sync::atomic::Ordering;

pub(super) struct NativeBackend {
    encoder: PlatformVideoEncoder,
}

impl VideoEncoderBackend for NativeBackend {
    fn hardware(&self) -> Option<bool> {
        self.encoder.hardware()
    }

    fn set_bitrate(&self, kbps: u32) -> bool {
        self.encoder.set_bitrate(kbps)
    }

    fn encode_frame(&self, frame: &PixelBuffer, pts_ms: u64, duration_ms: u64, force_keyframe: bool) -> i32 {
        match self.encoder.encode_frame(frame, pts_ms, duration_ms, force_keyframe) {
            Ok(()) => 0,
            Err(code) => code,
        }
    }

    fn invalidate(&self) {
        self.encoder.invalidate();
    }
}

pub(super) fn open_backend(
    cfg: &VideoEncoderConfig,
    _input_size: (u32, u32),
    kbps: u32,
    ctx: &Arc<CallbackCtx>,
) -> Result<(Arc<dyn VideoEncoderBackend>, u64)> {
    let params = VideoEncoderParams {
        width: cfg.width,
        height: cfg.height,
        fps: cfg.fps,
        bitrate_kbps: kbps,
        keyframe_sec: cfg.keyframe_sec,
        codec: if cfg.kind.is_hevc() { VideoCodec::Hevc } else { VideoCodec::H264 },
        prefer_hardware: !matches!(cfg.kind, EncoderKind::H264Software),
        allow_software_fallback: true,
        profile: match cfg.profile {
            H264Profile::Baseline => VideoProfile::Baseline,
            H264Profile::Main => VideoProfile::Main,
            H264Profile::High => VideoProfile::High,
        },
        rate_control: match cfg.rate_control {
            RateControl::Cbr => VideoRateControl::Cbr,
            RateControl::Abr => VideoRateControl::Abr,
        },
        real_time: cfg.real_time,
        quality: cfg.quality,
    };

    let generation = ctx.generation.load(Ordering::Acquire) + 1;
    let callback_ctx = ctx.clone();
    let encoder = match PlatformVideoEncoder::new(
        &params,
        Box::new(move |res| match res {
            Ok(pkt) => {
                let len = pkt.data.len();
                callback_ctx.emit_packet(
                    generation,
                    pkt.pts_ms,
                    pkt.dts_ms,
                    pkt.keyframe,
                    pkt.config.as_deref(),
                    len,
                    |body| {
                        body.extend_from_slice(&pkt.data);
                        true
                    },
                );
            }
            Err(code) => {
                callback_ctx.record_error(generation, code);
            }
        }),
    ) {
        Ok(enc) => enc,
        Err(status) => bail!(
            "{}",
            trf!(
                "No se pudo crear el codificador {} (código {status})",
                "Could not create the {} encoder (error {status})",
                cfg.kind.label()
            )
        ),
    };

    if cfg.kind != EncoderKind::H264Software && encoder.hardware() == Some(false) {
        log::warn!("Codificador nativo: {} usa respaldo por software", cfg.kind.label());
    }

    Ok((Arc::new(NativeBackend { encoder }), generation))
}
