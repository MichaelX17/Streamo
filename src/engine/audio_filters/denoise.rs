//! Supresión de ruido: RNNoise (puro Rust vía `nnnoiseless`) y Speex (`libspeexdsp` vía `platform::speex`).

use super::{AudioFilter, CHANNELS};
use crate::engine::audio::SAMPLE_RATE;

/// RNNoise procesa frames exactos de 480 muestras (10 ms a 48 kHz).
const FRAME_SIZE: usize = nnnoiseless::DenoiseState::FRAME_SIZE;

// ----- 9. RNNoise (`nnnoiseless`) -----

pub struct RnnoiseFilter {
    states: [Box<nnnoiseless::DenoiseState<'static>>; CHANNELS],
    in_buf: [[f32; FRAME_SIZE]; CHANNELS],
    out_buf: [[f32; FRAME_SIZE]; CHANNELS],
    pos: usize,
    primed: bool,
}

impl RnnoiseFilter {
    pub fn new() -> Self {
        Self {
            states: [nnnoiseless::DenoiseState::new(), nnnoiseless::DenoiseState::new()],
            in_buf: [[0.0; FRAME_SIZE]; CHANNELS],
            out_buf: [[0.0; FRAME_SIZE]; CHANNELS],
            pos: 0,
            primed: false,
        }
    }
}

impl AudioFilter for RnnoiseFilter {
    fn process(&mut self, samples: &mut [[f32; CHANNELS]], _sidechain_peak: f32) {
        const SCALE: f32 = 32768.0;
        const INV_SCALE: f32 = 1.0 / 32768.0;

        for frame in samples.iter_mut() {
            let idx = self.pos;
            self.in_buf[0][idx] = (frame[0] * SCALE).clamp(-32768.0, 32767.0);
            self.in_buf[1][idx] = (frame[1] * SCALE).clamp(-32768.0, 32767.0);

            if self.primed {
                frame[0] = (self.out_buf[0][idx] * INV_SCALE).clamp(-1.0, 1.0);
                frame[1] = (self.out_buf[1][idx] * INV_SCALE).clamp(-1.0, 1.0);
            }

            self.pos += 1;
            if self.pos == FRAME_SIZE {
                for ch in 0..CHANNELS {
                    let mut tmp = [0.0f32; FRAME_SIZE];
                    self.states[ch].process_frame(&mut tmp, &self.in_buf[ch]);
                    self.out_buf[ch] = tmp;
                }
                self.pos = 0;
                self.primed = true;
            }
        }
    }

    fn reset(&mut self) {
        self.states = [nnnoiseless::DenoiseState::new(), nnnoiseless::DenoiseState::new()];
        self.in_buf = [[0.0; FRAME_SIZE]; CHANNELS];
        self.out_buf = [[0.0; FRAME_SIZE]; CHANNELS];
        self.pos = 0;
        self.primed = false;
    }
}

// ----- 10. Speex (`libspeexdsp` vía `platform::speex`) -----

pub struct SpeexFilter {
    states: Option<[platform::speex::SpeexDenoiser; CHANNELS]>,
    in_buf: [[i16; FRAME_SIZE]; CHANNELS],
    out_buf: [[i16; FRAME_SIZE]; CHANNELS],
    pos: usize,
    primed: bool,
    suppression_db: i32,
}

impl SpeexFilter {
    pub fn new(suppression_db: i32) -> Self {
        let clamped = suppression_db.clamp(-60, 0);
        let states = match (
            platform::speex::SpeexDenoiser::new(FRAME_SIZE, SAMPLE_RATE, clamped),
            platform::speex::SpeexDenoiser::new(FRAME_SIZE, SAMPLE_RATE, clamped),
        ) {
            (Ok(l), Ok(r)) => Some([l, r]),
            (Err(e), _) | (_, Err(e)) => {
                log::warn!("Filtro Speex en bypass (libspeexdsp no disponible): {e}");
                None
            }
        };
        Self {
            states,
            in_buf: [[0; FRAME_SIZE]; CHANNELS],
            out_buf: [[0; FRAME_SIZE]; CHANNELS],
            pos: 0,
            primed: false,
            suppression_db: clamped,
        }
    }
}

impl AudioFilter for SpeexFilter {
    fn process(&mut self, samples: &mut [[f32; CHANNELS]], _sidechain_peak: f32) {
        let Some(states) = self.states.as_mut() else {
            return;
        };
        const SCALE: f32 = 32767.0;
        const INV_SCALE: f32 = 1.0 / 32768.0;

        for frame in samples.iter_mut() {
            let idx = self.pos;
            self.in_buf[0][idx] = (frame[0] * SCALE).clamp(-32768.0, 32767.0) as i16;
            self.in_buf[1][idx] = (frame[1] * SCALE).clamp(-32768.0, 32767.0) as i16;

            if self.primed {
                frame[0] = f32::from(self.out_buf[0][idx]) * INV_SCALE;
                frame[1] = f32::from(self.out_buf[1][idx]) * INV_SCALE;
            }

            self.pos += 1;
            if self.pos == FRAME_SIZE {
                for (ch, state) in states.iter_mut().enumerate() {
                    self.out_buf[ch] = self.in_buf[ch];
                    state.process_i16(&mut self.out_buf[ch]);
                }
                self.pos = 0;
                self.primed = true;
            }
        }
    }

    fn reset(&mut self) {
        *self = Self::new(self.suppression_db);
    }
}
