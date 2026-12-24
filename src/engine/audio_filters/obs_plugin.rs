// SPDX-License-Identifier: GPL-3.0-only
//! Real-time audio filter adapter bridging third-party OBS audio filters (`filter_audio`)
//! hosted in `streamo-obs-host` into Streamo's [`super::AudioFilter`] rack.

use super::{AudioFilter, CHANNELS};
use crate::plugins::PluginManager;

pub struct ObsAudioFilter {
    filter_id: Option<u64>,
    scratch_in: Vec<f32>,
}

impl ObsAudioFilter {
    pub fn new(obs_id: &str, name: &str, settings_json: &str) -> Self {
        let settings: serde_json::Value =
            serde_json::from_str(settings_json).unwrap_or_else(|_| serde_json::json!({}));
        let filter_id = if obs_id.is_empty() {
            None
        } else {
            let mgr = PluginManager::global();
            match mgr.host().create_audio_filter(obs_id, name, settings) {
                Ok(id) => Some(id),
                Err(e) => {
                    log::warn!("OBS audio filter `{obs_id}` failed to instantiate: {e}");
                    None
                }
            }
        };
        Self { filter_id, scratch_in: Vec::new() }
    }
}

impl AudioFilter for ObsAudioFilter {
    fn process(&mut self, samples: &mut [[f32; CHANNELS]], _sidechain_peak: f32) {
        let Some(filter_id) = self.filter_id else { return };
        if samples.is_empty() {
            return;
        }
        self.scratch_in.clear();
        self.scratch_in.reserve(samples.len() * 2);
        for frame in samples.iter() {
            self.scratch_in.push(frame[0]);
            self.scratch_in.push(frame[1]);
        }
        let mgr = PluginManager::global();
        if let Ok(out) =
            mgr.host().process_audio_filter(filter_id, 48_000, 2, self.scratch_in.clone())
            && out.len() >= samples.len() * 2
        {
            for (i, frame) in samples.iter_mut().enumerate() {
                let l = out[i * 2];
                let r = out[i * 2 + 1];
                frame[0] = if l.is_finite() { l.clamp(-16.0, 16.0) } else { 0.0 };
                frame[1] = if r.is_finite() { r.clamp(-16.0, 16.0) } else { 0.0 };
            }
        }
    }
}

impl Drop for ObsAudioFilter {
    fn drop(&mut self) {
        if let Some(id) = self.filter_id.take() {
            PluginManager::global().host().destroy_audio_filter(id);
        }
    }
}
