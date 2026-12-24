// SPDX-License-Identifier: GPL-3.0-only
//! Engine integration for OBS plugins:
//! - [`ObsPluginPlayer`]: live OBS source (`TalkTure`, etc.) publishing BGRA8 `FrameBuffer`s
//!   into a [`FrameSlot`] at up to 60 fps from `streamo-obs-host` shared memory.
//! - [`mirror_audio_block`] / [`sync_mirrored_audio_sources`]: lock-free, non-blocking audio
//!   mirror feeding Streamo's Mic, System Audio, and scene `AudioSource` PCM into virtual
//!   `obs_source_t` nodes inside `streamo-obs-host` so `obs_volmeter_t` reacts in real time.

use super::capture::FrameSlot;
use crate::config::{ObsPluginSourceConfig, ObsVideoFilterConfig};
use crate::plugins::PluginManager;
use crossbeam_channel::{Sender, bounded};
use platform::frame::{ColorMatrix, FrameBufferPool, PixelFormat};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

static AUDIO_MIRROR_ACTIVE: AtomicBool = AtomicBool::new(false);

struct AudioMirrorPacket {
    name: String,
    samples: Vec<f32>,
}

static AUDIO_MIRROR_TX: OnceLock<Sender<AudioMirrorPacket>> = OnceLock::new();

fn mirror_tx() -> &'static Sender<AudioMirrorPacket> {
    AUDIO_MIRROR_TX.get_or_init(|| {
        let (tx, rx) = bounded::<AudioMirrorPacket>(24);
        platform::process::spawn_detached("streamo-obs-audio-mirror", move || {
            let mgr = PluginManager::global();
            while let Ok(pkt) = rx.recv() {
                mgr.push_audio(&pkt.name, 48_000, 2, pkt.samples);
            }
        });
        tx
    })
}

/// Fast atomic check called from the real-time audio path before touching the mirror channel.
#[inline]
pub fn is_audio_mirror_active() -> bool {
    AUDIO_MIRROR_ACTIVE.load(Ordering::Relaxed)
}

/// Register/update the list of mirrored Streamo audio source names in `streamo-obs-host`.
pub fn sync_mirrored_audio_sources(names: Vec<String>) {
    let mgr = PluginManager::global();
    let has_loaded_plugins = mgr
        .plugins()
        .iter()
        .any(|p| p.enabled && p.status == crate::plugins::PluginStatus::Loaded);
    AUDIO_MIRROR_ACTIVE.store(has_loaded_plugins && !names.is_empty(), Ordering::Relaxed);
    if has_loaded_plugins {
        mgr.sync_audio_sources(names);
    }
}

/// Non-blocking audio tap: forwards stereo 48 kHz samples to `streamo-obs-host`.
/// Uses the zero-allocation binary `ShmAudioRing` fast path on Unix, falling back to the
/// bounded background queue on platforms without `mmap` SHM so the RT audio thread never blocks.
pub fn mirror_audio_block(name: &str, stereo_frames: &[[f32; 2]]) {
    if !is_audio_mirror_active() || stereo_frames.is_empty() {
        return;
    }
    if PluginManager::global().try_push_audio_stereo(name, 48_000, stereo_frames) {
        return;
    }
    let mut flat = Vec::with_capacity(stereo_frames.len() * 2);
    for frame in stereo_frames {
        flat.push(frame[0]);
        flat.push(frame[1]);
    }
    let _ = mirror_tx().try_send(AudioMirrorPacket { name: name.to_string(), samples: flat });
}

/// Live OBS plugin source worker publishing BGRA8 frames into a Streamo [`FrameSlot`].
pub struct ObsPluginPlayer {
    cancelled: Arc<AtomicBool>,
}

impl ObsPluginPlayer {
    pub fn start(
        config: ObsPluginSourceConfig,
        slot: Arc<FrameSlot>,
        consuming: Arc<AtomicBool>,
    ) -> Self {
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        platform::process::spawn_detached("streamo-obs-source", move || {
            let mgr = PluginManager::global();
            let settings = config.settings_value();
            let source_name = if config.display_name.is_empty() {
                config.obs_id.clone()
            } else {
                config.display_name.clone()
            };
            let instance_id = match mgr.create_source(&config.obs_id, &source_name, settings) {
                Ok(id) => id,
                Err(e) => {
                    log::warn!("OBS plugin source `{}` failed to create: {e}", config.obs_id);
                    return;
                }
            };
            AUDIO_MIRROR_ACTIVE.store(true, Ordering::Relaxed);

            let mut pool: Option<(u32, u32, FrameBufferPool)> = None;
            let mut shm_scratch: Vec<u8> = Vec::new();
            let mut last_throttle: Option<(u32, bool)> = None;
            while !stop.load(Ordering::Relaxed) {
                let target_fps = slot.max_fps.load(Ordering::Relaxed);
                let paused = !consuming.load(Ordering::Relaxed) || slot.standby.load(Ordering::Relaxed);
                let effective_fps = if target_fps > 0 { target_fps.clamp(1, 60) } else { 30 };
                let throttle = (effective_fps, paused);
                if last_throttle != Some(throttle) {
                    mgr.set_render_throttle(effective_fps, paused);
                    last_throttle = Some(throttle);
                }
                let interval = if paused {
                    Duration::from_millis(100)
                } else {
                    Duration::from_micros(1_000_000 / u64::from(effective_fps))
                };
                let tick_start = Instant::now();

                if !paused
                    && let Some((_seq, width, height)) = mgr.poll_source_frame_into(instance_id, &mut shm_scratch)
                {
                    let needs_new_pool = pool
                        .as_ref()
                        .is_none_or(|(pw, ph, _)| *pw != width || *ph != height);
                    if needs_new_pool {
                        pool = FrameBufferPool::new(
                            width,
                            height,
                            PixelFormat::Bgra8,
                            ColorMatrix::Bt709Video,
                        )
                        .map(|p| (width, height, p));
                    }
                    if let Some((_, _, ref mut p)) = pool
                        && let Some(mut buf) = p.next_mut()
                    {
                        let copied = if let Some(mut lock) = buf.lock()
                            && let Some(mut plane) = lock.plane_mut(0)
                        {
                            let row_bytes = (width as usize) * 4;
                            let total = row_bytes.saturating_mul(height as usize);
                            if plane.stride == row_bytes && total <= shm_scratch.len() && total <= plane.data.len() {
                                plane.data[..total].copy_from_slice(&shm_scratch[..total]);
                            } else {
                                for y in 0..(height as usize) {
                                    let s = y * row_bytes;
                                    if s + row_bytes <= shm_scratch.len() {
                                        plane
                                            .row_mut(y, row_bytes)
                                            .copy_from_slice(&shm_scratch[s..s + row_bytes]);
                                    }
                                }
                            }
                            true
                        } else {
                            false
                        };
                        if copied {
                            slot.publish(crate::engine::sys::into_pixel_buffer(buf.into_shared()));
                        }
                    }
                }

                let elapsed = tick_start.elapsed();
                if let Some(rem) = interval.checked_sub(elapsed) {
                    std::thread::sleep(rem);
                }
            }
            mgr.destroy_source(instance_id);
        });
        Self { cancelled }
    }
}

impl Drop for ObsPluginPlayer {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

/// Asynchronous OBS `gs_effect` video filter chain runner attached to a capture's [`FrameSlot`].
/// Runs off the compositor thread so third-party shaders never stall Streamo's 60 fps render loop.
pub struct ObsVideoFilterRunner {
    pub config: Vec<ObsVideoFilterConfig>,
    pub output: Arc<FrameSlot>,
    cancelled: Arc<AtomicBool>,
}

impl ObsVideoFilterRunner {
    pub fn start(
        input: Arc<FrameSlot>,
        config: Vec<ObsVideoFilterConfig>,
        consuming: Arc<AtomicBool>,
    ) -> Self {
        let output = Arc::new(FrameSlot::default());
        let out_slot = output.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        let filters = config.clone();

        platform::process::spawn_detached("streamo-obs-vfilter", move || {
            let mgr = PluginManager::global();
            let mut active_ids: Vec<u64> = Vec::new();
            for f in filters.iter().filter(|f| f.enabled && !f.obs_id.is_empty()) {
                let settings: serde_json::Value =
                    serde_json::from_str(&f.settings_json).unwrap_or_else(|_| serde_json::json!({}));
                match mgr.host().create_video_filter(&f.obs_id, &f.name, settings) {
                    Ok(fid) => active_ids.push(fid),
                    Err(e) => log::warn!("OBS video filter `{}` failed to create: {e}", f.obs_id),
                }
            }
            if active_ids.is_empty() {
                return;
            }

            let mut last_gen = 0u64;
            let mut pool: Option<(u32, u32, FrameBufferPool)> = None;
            let mut bgra_buf: Vec<u8> = Vec::new();

            while !stop.load(Ordering::Relaxed) {
                if !consuming.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                let cur_gen = input.generation();
                if cur_gen == 0 || cur_gen == last_gen {
                    std::thread::sleep(Duration::from_millis(8));
                    continue;
                }
                let Some((pixel_buf, _stamp)) = input.stamped() else {
                    std::thread::sleep(Duration::from_millis(8));
                    continue;
                };
                last_gen = cur_gen;

                let fb = &pixel_buf;
                if fb.known_pixel_format() != Some(PixelFormat::Bgra8) {
                    // Pass through non-BGRA frames unchanged until a BGRA frame arrives.
                    out_slot.publish(pixel_buf);
                    continue;
                }
                let (w, h) = (fb.width() as u32, fb.height() as u32);
                if w == 0 || h == 0 || w > 4096 || h > 4096 {
                    continue;
                }
                let row_bytes = (w as usize) * 4;
                let total = row_bytes * (h as usize);
                bgra_buf.resize(total, 0);
                let extracted = if let Some(lock) = fb.lock_read()
                    && let Some(plane) = lock.plane(0)
                {
                    for y in 0..(h as usize) {
                        let d = y * row_bytes;
                        bgra_buf[d..d + row_bytes].copy_from_slice(plane.row(y, row_bytes));
                    }
                    true
                } else {
                    false
                };
                if !extracted {
                    continue;
                }

                let mut current = std::mem::take(&mut bgra_buf);
                let mut cur_w = w;
                let mut cur_h = h;
                let mut ok = true;
                for &fid in &active_ids {
                    match mgr.host().process_video_filter_frame(fid, cur_w, cur_h, &current) {
                        Ok(out_frame) => {
                            cur_w = out_frame.width;
                            cur_h = out_frame.height;
                            current = out_frame.bgra;
                        }
                        Err(e) => {
                            log::debug!("OBS video filter {fid} frame error: {e}");
                            ok = false;
                            break;
                        }
                    }
                }
                if ok && cur_w > 0 && cur_h > 0 {
                    let needs_pool = pool
                        .as_ref()
                        .is_none_or(|(pw, ph, _)| *pw != cur_w || *ph != cur_h);
                    if needs_pool {
                        pool = FrameBufferPool::new(
                            cur_w,
                            cur_h,
                            PixelFormat::Bgra8,
                            ColorMatrix::Bt709Video,
                        )
                        .map(|p| (cur_w, cur_h, p));
                    }
                    if let Some((_, _, ref mut p)) = pool
                        && let Some(mut dst_fb) = p.next_mut()
                    {
                        let copied = if let Some(mut lock) = dst_fb.lock()
                            && let Some(mut plane) = lock.plane_mut(0)
                        {
                            let rb = (cur_w as usize) * 4;
                            for y in 0..(cur_h as usize) {
                                let s = y * rb;
                                if s + rb <= current.len() {
                                    plane.row_mut(y, rb).copy_from_slice(&current[s..s + rb]);
                                }
                            }
                            true
                        } else {
                            false
                        };
                        if copied {
                            out_slot.publish(crate::engine::sys::into_pixel_buffer(dst_fb.into_shared()));
                        }
                    }
                }
                bgra_buf = current;
            }

            for fid in active_ids {
                mgr.host().destroy_video_filter(fid);
            }
        });

        Self { config, output, cancelled }
    }
}

impl Drop for ObsVideoFilterRunner {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}
