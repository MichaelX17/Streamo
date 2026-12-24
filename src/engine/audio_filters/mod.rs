//! Rack de filtros de audio en tiempo real (100% seguro, sin bloqueos en el hilo de audio).

pub mod denoise;
pub mod dsp;
pub mod obs_plugin;
pub mod vst2;

use crate::config::{AudioChannelTarget, AudioFilterConfig, AudioFilterKind};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

pub const CHANNELS: usize = 2;

/// Telemetría en tiempo real de un rack de filtros (leída por la UI sin bloquear el hilo de audio).
#[derive(Clone, Copy, Debug, Default)]
pub struct FilterTelemetry {
    /// Pico tras los filtros (lineal `0.0..=2.0`).
    pub output_peak: f32,
    /// Reducción de ganancia total activa (dB ≤ 0.0, p. ej. `-6.5`).
    pub gain_reduction_db: f32,
}

#[derive(Default)]
pub struct FilterTelemetryAtomics {
    output_peak: AtomicU32,
    gain_reduction_db: AtomicU32,
}

impl FilterTelemetryAtomics {
    pub fn update(&self, output_peak: f32, gain_reduction_db: f32) {
        self.output_peak.store(output_peak.to_bits(), Ordering::Relaxed);
        self.gain_reduction_db.store(gain_reduction_db.to_bits(), Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> FilterTelemetry {
        FilterTelemetry {
            output_peak: f32::from_bits(self.output_peak.load(Ordering::Relaxed)),
            gain_reduction_db: f32::from_bits(self.gain_reduction_db.load(Ordering::Relaxed)),
        }
    }
}

/// Interfaz común de todos los filtros de audio en tiempo real.
pub trait AudioFilter: Send {
    /// Procesa un bloque estéreo in-place. `sidechain_peak` es el pico lineal del
    /// canal de sidechain (si aplica, p. ej. Micrófono al comprimir Audio del sistema).
    fn process(&mut self, samples: &mut [[f32; CHANNELS]], sidechain_peak: f32);

    /// Reducción de ganancia actual en dB (`<= 0.0`, 0.0 si no aplica).
    fn gain_reduction_db(&self) -> f32 {
        0.0
    }

    /// Reinicia el estado interno (al cambiar de escena o reactivar la entrada).
    fn reset(&mut self) {}
}

struct RackSlot {
    enabled: bool,
    sidechain: Option<AudioChannelTarget>,
    filter: Box<dyn AudioFilter>,
}

/// Cadena ordenada de filtros aplicada a una [`super::audio::AudioInput`].
pub struct FilterRack {
    slots: Vec<RackSlot>,
    telemetry: Arc<FilterTelemetryAtomics>,
}

impl FilterRack {
    pub fn from_configs(configs: &[AudioFilterConfig], telemetry: Arc<FilterTelemetryAtomics>) -> Self {
        let slots = configs
            .iter()
            .map(|cfg| {
                let sidechain = match &cfg.kind {
                    AudioFilterKind::Compressor { sidechain_source, .. } => *sidechain_source,
                    _ => None,
                };
                RackSlot {
                    enabled: cfg.enabled,
                    sidechain,
                    filter: build_filter(&cfg.kind),
                }
            })
            .collect();
        Self { slots, telemetry }
    }

    pub fn is_empty(&self) -> bool {
        self.slots.iter().all(|s| !s.enabled)
    }

    pub fn reset(&mut self) {
        for slot in &mut self.slots {
            slot.filter.reset();
        }
        self.telemetry.update(0.0, 0.0);
    }

    /// Procesa el bloque estéreo por todos los filtros activos y actualiza la telemetría.
    pub fn process(&mut self, samples: &mut [[f32; CHANNELS]], mic_peak: f32, system_peak: f32) {
        let mut total_gr_db = 0.0f32;
        for slot in &mut self.slots {
            if !slot.enabled {
                continue;
            }
            let sc = match slot.sidechain {
                Some(AudioChannelTarget::Mic) => mic_peak,
                Some(AudioChannelTarget::System) => system_peak,
                None => 0.0,
            };
            slot.filter.process(samples, sc);
            total_gr_db += slot.filter.gain_reduction_db().min(0.0);
        }
        let mut out_peak = 0.0f32;
        for frame in samples.iter() {
            out_peak = out_peak.max(frame[0].abs()).max(frame[1].abs());
        }
        self.telemetry.update(out_peak, total_gr_db);
    }
}

pub fn build_filter(kind: &AudioFilterKind) -> Box<dyn AudioFilter> {
    match kind {
        AudioFilterKind::Gain { db } => Box::new(dsp::GainFilter::new(*db)),
        AudioFilterKind::InvertPolarity => Box::new(dsp::InvertPolarityFilter),
        AudioFilterKind::ThreeBandEq { low_db, mid_db, high_db } => {
            Box::new(dsp::ThreeBandEqFilter::new(*low_db, *mid_db, *high_db))
        }
        AudioFilterKind::NoiseGate {
            close_threshold_db,
            open_threshold_db,
            attack_ms,
            hold_ms,
            release_ms,
        } => Box::new(dsp::NoiseGateFilter::new(
            *close_threshold_db,
            *open_threshold_db,
            *attack_ms,
            *hold_ms,
            *release_ms,
        )),
        AudioFilterKind::Compressor {
            ratio,
            threshold_db,
            attack_ms,
            release_ms,
            output_gain_db,
            sidechain_source,
        } => Box::new(dsp::CompressorFilter::new(
            *ratio,
            *threshold_db,
            *attack_ms,
            *release_ms,
            *output_gain_db,
            sidechain_source.is_some(),
        )),
        AudioFilterKind::UpwardCompressor {
            ratio,
            threshold_db,
            attack_ms,
            release_ms,
            output_gain_db,
        } => Box::new(dsp::UpwardCompressorFilter::new(
            *ratio,
            *threshold_db,
            *attack_ms,
            *release_ms,
            *output_gain_db,
        )),
        AudioFilterKind::Expander {
            preset,
            ratio,
            threshold_db,
            attack_ms,
            release_ms,
            output_gain_db,
        } => Box::new(dsp::ExpanderFilter::new(
            *preset,
            *ratio,
            *threshold_db,
            *attack_ms,
            *release_ms,
            *output_gain_db,
        )),
        AudioFilterKind::Limiter { threshold_db, release_ms } => {
            Box::new(dsp::LimiterFilter::new(*threshold_db, *release_ms))
        }
        AudioFilterKind::NoiseSuppressionRnnoise => Box::new(denoise::RnnoiseFilter::new()),
        AudioFilterKind::NoiseSuppressionSpeex { suppression_db } => {
            Box::new(denoise::SpeexFilter::new(*suppression_db))
        }
        AudioFilterKind::Vst2 { path, params, chunk_b64 } => {
            Box::new(vst2::Vst2Filter::new(path, params, chunk_b64.as_deref()))
        }
        AudioFilterKind::ObsPlugin { obs_id, display_name, settings_json, .. } => {
            Box::new(obs_plugin::ObsAudioFilter::new(obs_id, display_name, settings_json))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ExpanderPreset;

    fn sine_block(frames: usize, freq: f32, amp: f32) -> Vec<[f32; 2]> {
        (0..frames)
            .map(|i| {
                let s = (std::f32::consts::TAU * freq * i as f32 / 48_000.0).sin() * amp;
                [s, s]
            })
            .collect()
    }

    #[test]
    fn dsp_filters_process_cleanly_and_report_gain_reduction() {
        // 1. Gain (+6 dB ~ 2x)
        let mut g = dsp::GainFilter::new(6.0206);
        let mut blk = vec![[0.25f32, -0.25]; 1024];
        g.process(&mut blk, 0.0);
        assert!((blk[1023][0] - 0.5).abs() < 0.02);

        // 2. Invert Polarity
        let mut inv = dsp::InvertPolarityFilter;
        let mut blk = vec![[0.4f32, -0.3]; 16];
        inv.process(&mut blk, 0.0);
        assert!((blk[0][0] + 0.4).abs() < 1e-6 && (blk[0][1] - 0.3).abs() < 1e-6);

        // 3. 3-Band EQ (boosts 1 kHz mid band)
        let mut eq = dsp::ThreeBandEqFilter::new(0.0, 12.0, 0.0);
        let orig = sine_block(1024, 1000.0, 0.2);
        let mut boosted = orig.clone();
        eq.process(&mut boosted, 0.0);
        let rms_orig: f32 = orig.iter().skip(256).map(|f| f[0] * f[0]).sum();
        let rms_boost: f32 = boosted.iter().skip(256).map(|f| f[0] * f[0]).sum();
        assert!(rms_boost > rms_orig * 3.0);

        // 4. Noise Gate (closes on silence, opens on loud signal)
        let mut ng = dsp::NoiseGateFilter::new(-32.0, -26.0, 5.0, 10.0, 20.0);
        let mut quiet = vec![[0.001f32, 0.001]; 1024];
        ng.process(&mut quiet, 0.0);
        assert!(quiet[1023][0].abs() < 1e-5);
        assert!(ng.gain_reduction_db() < -20.0);

        let mut loud = vec![[0.5f32, 0.5]; 2048];
        ng.process(&mut loud, 0.0);
        assert!(loud[2047][0] > 0.45);

        // 5. Compressor + Sidechain Ducking
        let mut cmp = dsp::CompressorFilter::new(10.0, -20.0, 2.0, 50.0, 0.0, true);
        let mut music = vec![[0.5f32, 0.5]; 2048];
        cmp.process(&mut music, 0.8);
        assert!(music[2047][0] < 0.2, "sidechain should duck music");
        assert!(cmp.gain_reduction_db() < -5.0);

        // 6. Upward Compressor boosts quiet signal below threshold
        let mut ucmp = dsp::UpwardCompressorFilter::new(4.0, -20.0, 2.0, 50.0, 0.0);
        let mut soft = vec![[0.01f32, 0.01]; 2048];
        ucmp.process(&mut soft, 0.0);
        assert!(soft[2047][0] > 0.02);

        // 7. Expander attenuates below threshold
        let mut exp = dsp::ExpanderFilter::new(ExpanderPreset::Expander, 4.0, -20.0, 2.0, 50.0, 0.0);
        let mut below = vec![[0.02f32, 0.02]; 2048];
        exp.process(&mut below, 0.0);
        assert!(below[2047][0] < 0.01);
        assert!(exp.gain_reduction_db() < -3.0);

        // 8. Limiter caps peaks at -6 dB (~0.501)
        let mut lim = dsp::LimiterFilter::new(-6.0, 60.0);
        let mut hot = vec![[0.95f32, -0.95]; 512];
        lim.process(&mut hot, 0.0);
        assert!(hot.iter().all(|f| f[0].abs() <= 0.51 && f[1].abs() <= 0.51));
        assert!(lim.gain_reduction_db() < -3.0);
    }

    #[test]
    fn rnnoise_speex_vst2_and_rack_bypass_work_safely() {
        // RNNoise processes multi-frame blocks with finite output
        let mut rn = denoise::RnnoiseFilter::new();
        let mut blk = sine_block(1440, 440.0, 0.2);
        rn.process(&mut blk, 0.0);
        assert!(blk.iter().all(|f| f[0].is_finite() && f[1].is_finite()));

        // Speex initializes or gracefully falls back to passthrough without panic
        let mut sp = denoise::SpeexFilter::new(-30);
        let mut blk2 = sine_block(960, 440.0, 0.2);
        sp.process(&mut blk2, 0.0);
        assert!(blk2.iter().all(|f| f[0].is_finite() && f[1].is_finite()));

        // VST2 with empty/missing path passes through cleanly
        let mut v = vst2::Vst2Filter::new("/nonexistent/plugin.so", &[], None);
        let mut blk3 = vec![[0.3f32, -0.3]; 128];
        v.process(&mut blk3, 0.0);
        assert_eq!(blk3[0], [0.3, -0.3]);

        // FilterRack bypass + telemetry
        let tel = Arc::new(FilterTelemetryAtomics::default());
        let mut f1 = AudioFilterConfig::new(AudioFilterKind::InvertPolarity);
        f1.enabled = false;
        let f2 = AudioFilterConfig::new(AudioFilterKind::Limiter { threshold_db: -6.0, release_ms: 50.0 });
        let mut rack = FilterRack::from_configs(&[f1, f2], tel.clone());
        let mut samples = vec![[0.9f32, 0.9]; 512];
        rack.process(&mut samples, 0.0, 0.0);
        assert!(samples[511][0] > 0.0 && samples[511][0] <= 0.51, "bypassed invert must not negate, limiter must cap");
        let snap = tel.snapshot();
        assert!(snap.gain_reduction_db < -2.0);
        assert!(snap.output_peak > 0.4);
    }
}
