//! Los 8 filtros DSP integrados con paridad OBS:
//! Gain, Invert Polarity, 3-Band EQ, Noise Gate, Compressor (con sidechain),
//! Upward Compressor, Expander (Expander/Gate) y Limiter.

use super::{AudioFilter, CHANNELS};
use crate::config::ExpanderPreset;
use crate::engine::audio::SAMPLE_RATE;

#[inline]
fn db_to_gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

#[inline]
fn gain_to_db(gain: f32) -> f32 {
    20.0 * gain.max(1e-6).log10()
}

#[inline]
fn time_coef(ms: f32) -> f32 {
    let ms = ms.max(0.1);
    (-1.0 / (ms * 0.001 * SAMPLE_RATE as f32)).exp()
}

// ----- 1. Gain -----

pub struct GainFilter {
    target_gain: f32,
    current_gain: f32,
    smooth: f32,
}

impl GainFilter {
    pub fn new(db: f32) -> Self {
        let g = db_to_gain(db.clamp(-30.0, 30.0));
        Self { target_gain: g, current_gain: g, smooth: time_coef(5.0) }
    }
}

impl AudioFilter for GainFilter {
    fn process(&mut self, samples: &mut [[f32; CHANNELS]], _sidechain_peak: f32) {
        let a = self.smooth;
        let target = self.target_gain;
        for frame in samples.iter_mut() {
            self.current_gain = a * self.current_gain + (1.0 - a) * target;
            frame[0] *= self.current_gain;
            frame[1] *= self.current_gain;
        }
    }
}

// ----- 2. Invert Polarity -----

pub struct InvertPolarityFilter;

impl AudioFilter for InvertPolarityFilter {
    fn process(&mut self, samples: &mut [[f32; CHANNELS]], _sidechain_peak: f32) {
        for frame in samples.iter_mut() {
            frame[0] = -frame[0];
            frame[1] = -frame[1];
        }
    }
}

// ----- 3. 3-Band Equalizer (Low Shelf 200 Hz, Peaking 1 kHz, High Shelf 4 kHz) -----

#[derive(Clone, Copy)]
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    z: [[f64; 2]; CHANNELS],
}

impl Biquad {
    fn identity() -> Self {
        Self { b: [1.0, 0.0, 0.0], a: [0.0, 0.0], z: [[0.0; 2]; CHANNELS] }
    }

    fn low_shelf(freq_hz: f64, gain_db: f64) -> Self {
        if gain_db.abs() < 0.01 {
            return Self::identity();
        }
        let a = 10f64.powf(gain_db / 40.0);
        let w0 = std::f64::consts::TAU * freq_hz / f64::from(SAMPLE_RATE);
        let cos = w0.cos();
        let sin = w0.sin();
        let alpha = sin / 2.0 * std::f64::consts::SQRT_2;
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
        let a0 = (a + 1.0) + (a - 1.0) * cos + two_sqrt_a_alpha;
        let b0 = a * ((a + 1.0) - (a - 1.0) * cos + two_sqrt_a_alpha) / a0;
        let b1 = 2.0 * a * ((a - 1.0) - (a + 1.0) * cos) / a0;
        let b2 = a * ((a + 1.0) - (a - 1.0) * cos - two_sqrt_a_alpha) / a0;
        let a1 = -2.0 * ((a - 1.0) + (a + 1.0) * cos) / a0;
        let a2 = ((a + 1.0) + (a - 1.0) * cos - two_sqrt_a_alpha) / a0;
        Self { b: [b0, b1, b2], a: [a1, a2], z: [[0.0; 2]; CHANNELS] }
    }

    fn peaking(freq_hz: f64, q: f64, gain_db: f64) -> Self {
        if gain_db.abs() < 0.01 {
            return Self::identity();
        }
        let a = 10f64.powf(gain_db / 40.0);
        let w0 = std::f64::consts::TAU * freq_hz / f64::from(SAMPLE_RATE);
        let cos = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
        let a0 = 1.0 + alpha / a;
        let b0 = (1.0 + alpha * a) / a0;
        let b1 = (-2.0 * cos) / a0;
        let b2 = (1.0 - alpha * a) / a0;
        let a1 = (-2.0 * cos) / a0;
        let a2 = (1.0 - alpha / a) / a0;
        Self { b: [b0, b1, b2], a: [a1, a2], z: [[0.0; 2]; CHANNELS] }
    }

    fn high_shelf(freq_hz: f64, gain_db: f64) -> Self {
        if gain_db.abs() < 0.01 {
            return Self::identity();
        }
        let a = 10f64.powf(gain_db / 40.0);
        let w0 = std::f64::consts::TAU * freq_hz / f64::from(SAMPLE_RATE);
        let cos = w0.cos();
        let sin = w0.sin();
        let alpha = sin / 2.0 * std::f64::consts::SQRT_2;
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
        let a0 = (a + 1.0) - (a - 1.0) * cos + two_sqrt_a_alpha;
        let b0 = a * ((a + 1.0) + (a - 1.0) * cos + two_sqrt_a_alpha) / a0;
        let b1 = -2.0 * a * ((a - 1.0) + (a + 1.0) * cos) / a0;
        let b2 = a * ((a + 1.0) + (a - 1.0) * cos - two_sqrt_a_alpha) / a0;
        let a1 = 2.0 * ((a - 1.0) - (a + 1.0) * cos) / a0;
        let a2 = ((a + 1.0) - (a - 1.0) * cos - two_sqrt_a_alpha) / a0;
        Self { b: [b0, b1, b2], a: [a1, a2], z: [[0.0; 2]; CHANNELS] }
    }

    fn reset(&mut self) {
        self.z = [[0.0; 2]; CHANNELS];
    }

    #[inline(always)]
    fn process_frame(&mut self, frame: &mut [f32; CHANNELS]) {
        for (ch, sample) in frame.iter_mut().enumerate() {
            let x = f64::from(*sample);
            let y = self.b[0] * x + self.z[ch][0];
            self.z[ch][0] = self.b[1] * x - self.a[0] * y + self.z[ch][1];
            self.z[ch][1] = self.b[2] * x - self.a[1] * y;
            *sample = y as f32;
        }
    }
}

pub struct ThreeBandEqFilter {
    low: Biquad,
    mid: Biquad,
    high: Biquad,
}

impl ThreeBandEqFilter {
    pub fn new(low_db: f32, mid_db: f32, high_db: f32) -> Self {
        Self {
            low: Biquad::low_shelf(200.0, f64::from(low_db.clamp(-20.0, 20.0))),
            mid: Biquad::peaking(1000.0, 1.0, f64::from(mid_db.clamp(-20.0, 20.0))),
            high: Biquad::high_shelf(4000.0, f64::from(high_db.clamp(-20.0, 20.0))),
        }
    }
}

impl AudioFilter for ThreeBandEqFilter {
    fn process(&mut self, samples: &mut [[f32; CHANNELS]], _sidechain_peak: f32) {
        for frame in samples.iter_mut() {
            self.low.process_frame(frame);
            self.mid.process_frame(frame);
            self.high.process_frame(frame);
        }
    }

    fn reset(&mut self) {
        self.low.reset();
        self.mid.reset();
        self.high.reset();
    }
}

// ----- 4. Noise Gate -----

pub struct NoiseGateFilter {
    close_thresh: f32,
    open_thresh: f32,
    attack_step: f32,
    release_step: f32,
    hold_samples: usize,
    is_open: bool,
    hold_counter: usize,
    attenuation: f32,
}

impl NoiseGateFilter {
    pub fn new(close_db: f32, open_db: f32, attack_ms: f32, hold_ms: f32, release_ms: f32) -> Self {
        let close = close_db.clamp(-96.0, 0.0);
        let open = open_db.clamp(close, 0.0);
        let sr = SAMPLE_RATE as f32;
        let attack_samples = (attack_ms.clamp(1.0, 1000.0) * 0.001 * sr).max(1.0);
        let release_samples = (release_ms.clamp(1.0, 1000.0) * 0.001 * sr).max(1.0);
        let hold_samples = (hold_ms.clamp(0.0, 2000.0) * 0.001 * sr) as usize;
        Self {
            close_thresh: db_to_gain(close),
            open_thresh: db_to_gain(open),
            attack_step: 1.0 / attack_samples,
            release_step: 1.0 / release_samples,
            hold_samples,
            is_open: false,
            hold_counter: 0,
            attenuation: 0.0,
        }
    }
}

impl AudioFilter for NoiseGateFilter {
    fn process(&mut self, samples: &mut [[f32; CHANNELS]], _sidechain_peak: f32) {
        for frame in samples.iter_mut() {
            let level = frame[0].abs().max(frame[1].abs());
            if level >= self.open_thresh {
                self.is_open = true;
                self.hold_counter = self.hold_samples;
            } else if level < self.close_thresh {
                if self.hold_counter > 0 {
                    self.hold_counter -= 1;
                } else {
                    self.is_open = false;
                }
            } else if self.is_open {
                self.hold_counter = self.hold_samples;
            }

            if self.is_open {
                self.attenuation = (self.attenuation + self.attack_step).min(1.0);
            } else {
                self.attenuation = (self.attenuation - self.release_step).max(0.0);
            }
            frame[0] *= self.attenuation;
            frame[1] *= self.attenuation;
        }
    }

    fn gain_reduction_db(&self) -> f32 {
        if self.attenuation >= 0.999 { 0.0 } else { gain_to_db(self.attenuation).max(-60.0) }
    }

    fn reset(&mut self) {
        self.is_open = false;
        self.hold_counter = 0;
        self.attenuation = 0.0;
    }
}

// ----- 5. Compressor (con Sidechain Ducking opcional) -----

pub struct CompressorFilter {
    ratio: f32,
    threshold_db: f32,
    attack: f32,
    release: f32,
    output_gain: f32,
    use_sidechain: bool,
    envelope_db: f32,
    last_gr_db: f32,
}

impl CompressorFilter {
    pub fn new(
        ratio: f32,
        threshold_db: f32,
        attack_ms: f32,
        release_ms: f32,
        output_gain_db: f32,
        use_sidechain: bool,
    ) -> Self {
        Self {
            ratio: ratio.clamp(1.0, 32.0),
            threshold_db: threshold_db.clamp(-60.0, 0.0),
            attack: time_coef(attack_ms.clamp(1.0, 500.0)),
            release: time_coef(release_ms.clamp(1.0, 2000.0)),
            output_gain: db_to_gain(output_gain_db.clamp(-32.0, 32.0)),
            use_sidechain,
            envelope_db: -96.0,
            last_gr_db: 0.0,
        }
    }
}

impl AudioFilter for CompressorFilter {
    fn process(&mut self, samples: &mut [[f32; CHANNELS]], sidechain_peak: f32) {
        let slope = 1.0 - 1.0 / self.ratio;
        for frame in samples.iter_mut() {
            let detector = if self.use_sidechain {
                sidechain_peak
            } else {
                frame[0].abs().max(frame[1].abs())
            };
            let level_db = gain_to_db(detector);
            let coef = if level_db > self.envelope_db { self.attack } else { self.release };
            self.envelope_db = coef * self.envelope_db + (1.0 - coef) * level_db;

            let over = (self.envelope_db - self.threshold_db).max(0.0);
            let gr_db = -over * slope;
            self.last_gr_db = gr_db;
            let gain = db_to_gain(gr_db) * self.output_gain;
            frame[0] *= gain;
            frame[1] *= gain;
        }
    }

    fn gain_reduction_db(&self) -> f32 {
        self.last_gr_db
    }

    fn reset(&mut self) {
        self.envelope_db = -96.0;
        self.last_gr_db = 0.0;
    }
}

// ----- 6. Upward Compressor -----

pub struct UpwardCompressorFilter {
    ratio: f32,
    threshold_db: f32,
    attack: f32,
    release: f32,
    output_gain: f32,
    envelope_db: f32,
}

impl UpwardCompressorFilter {
    pub fn new(ratio: f32, threshold_db: f32, attack_ms: f32, release_ms: f32, output_gain_db: f32) -> Self {
        Self {
            ratio: ratio.clamp(1.0, 32.0),
            threshold_db: threshold_db.clamp(-60.0, 0.0),
            attack: time_coef(attack_ms.clamp(1.0, 500.0)),
            release: time_coef(release_ms.clamp(1.0, 2000.0)),
            output_gain: db_to_gain(output_gain_db.clamp(-32.0, 32.0)),
            envelope_db: -96.0,
        }
    }
}

impl AudioFilter for UpwardCompressorFilter {
    fn process(&mut self, samples: &mut [[f32; CHANNELS]], _sidechain_peak: f32) {
        let slope = 1.0 - 1.0 / self.ratio;
        for frame in samples.iter_mut() {
            let level = frame[0].abs().max(frame[1].abs());
            let level_db = gain_to_db(level);
            let coef = if level_db > self.envelope_db { self.attack } else { self.release };
            self.envelope_db = coef * self.envelope_db + (1.0 - coef) * level_db;

            // Sólo realza señales por encima del suelo de ruido (-75 dB) y por debajo del umbral.
            let boost_db = if self.envelope_db > -75.0 && self.envelope_db < self.threshold_db {
                ((self.threshold_db - self.envelope_db) * slope).min(24.0)
            } else {
                0.0
            };
            let gain = db_to_gain(boost_db) * self.output_gain;
            frame[0] *= gain;
            frame[1] *= gain;
        }
    }

    fn reset(&mut self) {
        self.envelope_db = -96.0;
    }
}

// ----- 7. Expander (Expander / Gate presets) -----

pub struct ExpanderFilter {
    ratio: f32,
    threshold_db: f32,
    attack: f32,
    release: f32,
    output_gain: f32,
    envelope_db: f32,
    last_gr_db: f32,
}

impl ExpanderFilter {
    pub fn new(
        preset: ExpanderPreset,
        ratio: f32,
        threshold_db: f32,
        attack_ms: f32,
        release_ms: f32,
        output_gain_db: f32,
    ) -> Self {
        let effective_ratio = match preset {
            ExpanderPreset::Expander => ratio.clamp(1.0, 20.0),
            ExpanderPreset::Gate => ratio.max(10.0).clamp(1.0, 20.0),
        };
        Self {
            ratio: effective_ratio,
            threshold_db: threshold_db.clamp(-60.0, 0.0),
            attack: time_coef(attack_ms.clamp(1.0, 500.0)),
            release: time_coef(release_ms.clamp(1.0, 2000.0)),
            output_gain: db_to_gain(output_gain_db.clamp(-32.0, 32.0)),
            envelope_db: -96.0,
            last_gr_db: 0.0,
        }
    }
}

impl AudioFilter for ExpanderFilter {
    fn process(&mut self, samples: &mut [[f32; CHANNELS]], _sidechain_peak: f32) {
        let slope = self.ratio - 1.0;
        for frame in samples.iter_mut() {
            let level = frame[0].abs().max(frame[1].abs());
            let level_db = gain_to_db(level);
            let coef = if level_db > self.envelope_db { self.attack } else { self.release };
            self.envelope_db = coef * self.envelope_db + (1.0 - coef) * level_db;

            let below = (self.threshold_db - self.envelope_db).max(0.0);
            let gr_db = (-below * slope).max(-60.0);
            self.last_gr_db = gr_db;
            let gain = db_to_gain(gr_db) * self.output_gain;
            frame[0] *= gain;
            frame[1] *= gain;
        }
    }

    fn gain_reduction_db(&self) -> f32 {
        self.last_gr_db
    }

    fn reset(&mut self) {
        self.envelope_db = -96.0;
        self.last_gr_db = 0.0;
    }
}

// ----- 8. Limiter (extiende el concepto de `voice::Limiter` con umbral/release configurables) -----

pub struct LimiterFilter {
    ceiling: f32,
    release: f32,
    gain: f32,
    last_gr_db: f32,
}

impl LimiterFilter {
    pub fn new(threshold_db: f32, release_ms: f32) -> Self {
        Self {
            ceiling: db_to_gain(threshold_db.clamp(-60.0, 0.0)),
            release: time_coef(release_ms.clamp(1.0, 1000.0)),
            gain: 1.0,
            last_gr_db: 0.0,
        }
    }
}

impl AudioFilter for LimiterFilter {
    fn process(&mut self, samples: &mut [[f32; CHANNELS]], _sidechain_peak: f32) {
        for frame in samples.iter_mut() {
            let peak = frame[0].abs().max(frame[1].abs());
            let target = if peak > self.ceiling { self.ceiling / peak } else { 1.0 };
            if target < self.gain {
                self.gain = target;
            } else {
                self.gain = self.release * self.gain + (1.0 - self.release) * target;
            }
            self.last_gr_db = if self.gain >= 0.999 { 0.0 } else { gain_to_db(self.gain) };
            frame[0] *= self.gain;
            frame[1] *= self.gain;
        }
    }

    fn gain_reduction_db(&self) -> f32 {
        self.last_gr_db
    }

    fn reset(&mut self) {
        self.gain = 1.0;
        self.last_gr_db = 0.0;
    }
}
