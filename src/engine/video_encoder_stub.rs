//! Stub del codificador de vídeo para plataformas no-macOS hasta `BL-016` (`XP-12`).

use super::flv::MediaPacket;
use super::sys::PixelBuffer;
use crate::config::{EncoderKind, H264Profile, RateControl};
use anyhow::{Result, bail};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

#[derive(Clone, Debug)]
pub struct VideoEncoderConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub keyframe_sec: u32,
    pub kind: EncoderKind,
    pub profile: H264Profile,
    pub rate_control: RateControl,
    pub real_time: bool,
    pub quality: Option<f32>,
}

pub type PacketSink = Box<dyn Fn(MediaPacket) + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyframeNeed {
    Now,
    Recovery,
}

pub type KeyframeRequester = Arc<dyn Fn(Option<u8>, KeyframeNeed) + Send + Sync>;

#[derive(Clone, Copy, Debug)]
pub struct FrameTick {
    pub index: u64,
    pub fps: u32,
    pub align: u64,
}

pub struct KeyframeClock;

impl KeyframeClock {
    pub fn new() -> Arc<Self> {
        Arc::new(Self)
    }
}

pub struct VideoEncoder {
    bitrate_kbps: AtomicU32,
}

impl VideoEncoder {
    pub fn new(cfg: &VideoEncoderConfig, sink: PacketSink) -> Result<Self> {
        Self::new_track(cfg, 0, (cfg.width, cfg.height), sink)
    }

    pub fn new_track(cfg: &VideoEncoderConfig, track: u8, input_size: (u32, u32), sink: PacketSink) -> Result<Self> {
        Self::new_in_group(cfg, track, input_size, sink, KeyframeClock::new())
    }

    pub fn new_in_group(
        _cfg: &VideoEncoderConfig,
        _track: u8,
        _input_size: (u32, u32),
        _sink: PacketSink,
        _keyframes: Arc<KeyframeClock>,
    ) -> Result<Self> {
        bail!("Codificador de vídeo aún no implementado en esta plataforma (ver BL-016)")
    }

    pub fn hardware(&self) -> Option<bool> {
        None
    }

    pub fn bitrate_kbps(&self) -> u32 {
        self.bitrate_kbps.load(Ordering::Relaxed)
    }

    pub fn set_bitrate(&self, kbps: u32) -> bool {
        self.bitrate_kbps.store(kbps.clamp(100, 500_000), Ordering::Relaxed);
        false
    }

    pub fn request(&self, _need: KeyframeNeed) {}

    #[cfg(test)]
    pub fn encode(&self, _frame: &PixelBuffer, _pts_ms: u64, _duration_ms: u64) -> bool {
        false
    }

    pub fn encode_at(&self, _frame: &PixelBuffer, _pts_ms: u64, _duration_ms: u64, _tick: FrameTick) -> bool {
        false
    }

    pub fn frames_encoded(&self) -> u64 {
        0
    }

    pub fn frames_failed(&self) -> u64 {
        0
    }
}
