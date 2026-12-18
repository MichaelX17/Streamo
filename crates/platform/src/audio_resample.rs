//! Utilidades compartidas de remuestreo PCM y conversión a `i16` para AAC en Linux/Windows.
//!
//! El mezclador entrega bloques fijos (`frames_per_packet`, p. ej. 1024) a 48 kHz;
//! cuando un destino pide otra frecuencia (p. ej. 44,1 kHz para Instagram), este
//! remuestreador lineal con fase racional exacta mantiene el reloj sincronizado
//! sin deriva y acumula muestras hasta completar bloques exactos para el codificador.

use std::collections::VecDeque;

/// Remuestreador y acumulador PCM `f32 -> i16` para bloques de longitud fija.
pub(crate) struct PcmBlockQueue {
    in_rate: u32,
    out_rate: u32,
    channels: usize,
    frames_per_packet: usize,
    /// Posición de la siguiente muestra de salida en unidades de `1 / out_rate`
    /// de muestra de entrada (cuando `in_rate != out_rate`).
    next_pos: i64,
    prev_frame: Vec<f32>,
    initialized: bool,
    fifo: VecDeque<i16>,
}

impl PcmBlockQueue {
    pub(crate) fn new(in_rate: u32, out_rate: u32, channels: usize, frames_per_packet: usize) -> Self {
        Self {
            in_rate,
            out_rate,
            channels,
            frames_per_packet,
            next_pos: 0,
            prev_frame: vec![0.0; channels],
            initialized: false,
            fifo: VecDeque::with_capacity(frames_per_packet * channels * 2),
        }
    }

    pub(crate) fn reset(&mut self) {
        self.next_pos = 0;
        self.prev_frame.fill(0.0);
        self.initialized = false;
        self.fifo.clear();
    }

    /// Inserta un bloque intercalado de `f32` (`frames_per_packet * channels` muestras).
    pub(crate) fn push_f32(&mut self, pcm: &[f32]) {
        let ch = self.channels;
        if ch == 0 || pcm.len() < ch {
            return;
        }
        let in_frames = pcm.len() / ch;
        if self.in_rate == self.out_rate {
            self.fifo.reserve(pcm.len());
            for &s in pcm {
                self.fifo.push_back(f32_to_i16(s));
            }
            return;
        }

        let unit = i64::from(self.out_rate);
        let step = i64::from(self.in_rate);
        if !self.initialized {
            self.prev_frame.copy_from_slice(&pcm[..ch]);
            self.next_pos = 0;
            self.initialized = true;
        }

        let first = self.next_pos;
        let end = (in_frames as i64 - 1) * unit;
        let count = if first <= end { (end - first) / step + 1 } else { 0 };
        self.fifo.reserve((count as usize) * ch);

        for i in 0..count {
            let pos = first + i * step;
            let idx = pos.div_euclid(unit);
            let frac = pos.rem_euclid(unit) as f32 / unit as f32;
            let idx_b = ((idx + 1) as usize).min(in_frames - 1);
            for c in 0..ch {
                let a = if idx < 0 { self.prev_frame[c] } else { sanitize(pcm[idx as usize * ch + c]) };
                let b = sanitize(pcm[idx_b * ch + c]);
                let sample = a + (b - a) * frac;
                self.fifo.push_back(f32_to_i16(sample));
            }
        }

        self.next_pos = first + count * step - in_frames as i64 * unit;
        let last_off = (in_frames - 1) * ch;
        for c in 0..ch {
            self.prev_frame[c] = sanitize(pcm[last_off + c]);
        }
    }

    /// Extrae exactamente un bloque (`frames_per_packet * channels` muestras `i16`) si hay suficientes.
    pub(crate) fn pop_block(&mut self, dst: &mut Vec<i16>) -> bool {
        let needed = self.frames_per_packet * self.channels;
        if self.fifo.len() < needed {
            return false;
        }
        dst.clear();
        dst.reserve(needed);
        for _ in 0..needed {
            if let Some(s) = self.fifo.pop_front() {
                dst.push(s);
            }
        }
        true
    }
}

#[inline(always)]
fn sanitize(s: f32) -> f32 {
    if s.is_finite() { s } else { 0.0 }
}

#[inline(always)]
pub(crate) fn f32_to_i16(s: f32) -> i16 {
    let clamped = sanitize(s).clamp(-1.0, 1.0);
    (clamped * 32767.0).round() as i16
}

/// Construye los 2 bytes de `AudioSpecificConfig` (ISO 14496-3) para AAC-LC.
pub(crate) fn aac_lc_audio_specific_config(sample_rate: u32, channels: u32) -> Option<[u8; 2]> {
    let freq_idx: u8 = match sample_rate {
        96_000 => 0,
        88_200 => 1,
        64_000 => 2,
        48_000 => 3,
        44_100 => 4,
        32_000 => 5,
        24_000 => 6,
        22_050 => 7,
        16_000 => 8,
        12_000 => 9,
        11_025 => 10,
        8_000 => 11,
        7_350 => 12,
        _ => return None,
    };
    if !(1..=7).contains(&channels) {
        return None;
    }
    let aot: u16 = 2; // AAC-LC
    let bits = (aot << 11) | (u16::from(freq_idx) << 7) | ((channels as u16) << 3);
    Some(bits.to_be_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_specific_config_matches_flv_constants() {
        assert_eq!(aac_lc_audio_specific_config(48_000, 2), Some([0x11, 0x90]));
        assert_eq!(aac_lc_audio_specific_config(44_100, 2), Some([0x12, 0x10]));
        assert_eq!(aac_lc_audio_specific_config(12_345, 2), None);
    }

    #[test]
    fn pcm_queue_preserves_rate_ratio_over_long_stream() {
        let mut q = PcmBlockQueue::new(48_000, 44_100, 2, 1024);
        let block = vec![0.25f32; 1024 * 2];
        let mut out = Vec::new();
        let mut produced = 0usize;
        // 480 bloques a 48 kHz ≈ 441 bloques a 44,1 kHz.
        for _ in 0..480 {
            q.push_f32(&block);
            while q.pop_block(&mut out) {
                assert_eq!(out.len(), 1024 * 2);
                produced += 1;
            }
        }
        assert!((440..=442).contains(&produced), "esperaba ~441 bloques, obtuvo {produced}");
    }
}
