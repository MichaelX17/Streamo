//! Host de filtros VST 2.x apoyado en `platform::vst2`.

use super::{AudioFilter, CHANNELS};
use crate::engine::audio::SAMPLE_RATE;
use std::path::Path;

pub struct Vst2Filter {
    plugin: Option<platform::vst2::Vst2Plugin>,
}

impl Vst2Filter {
    pub fn new(path: &str, params: &[f32], chunk_b64: Option<&str>) -> Self {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return Self { plugin: None };
        }
        match platform::vst2::Vst2Plugin::load(Path::new(trimmed), SAMPLE_RATE as f32, 1024) {
            Ok(mut plugin) => {
                if let Some(encoded) = chunk_b64
                    && let Some(bytes) = decode_chunk_b64(encoded)
                {
                    plugin.set_chunk(&bytes);
                }
                let n = plugin.num_params().min(params.len());
                for (i, &val) in params.iter().take(n).enumerate() {
                    plugin.set_parameter(i, val);
                }
                Self { plugin: Some(plugin) }
            }
            Err(e) => {
                log::warn!("No se pudo cargar el plugin VST2 `{trimmed}`: {e}");
                Self { plugin: None }
            }
        }
    }
}

impl AudioFilter for Vst2Filter {
    fn process(&mut self, samples: &mut [[f32; CHANNELS]], _sidechain_peak: f32) {
        if let Some(plugin) = self.plugin.as_mut() {
            plugin.process_stereo(samples);
        }
    }
}

const B64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Codifica un chunk binario de estado VST2 en Base64 estándar (RFC 4648).
#[allow(dead_code)]
pub fn encode_chunk_b64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let (chunks, rem) = bytes.as_chunks::<3>();
    for c in chunks {
        let n = ((c[0] as u32) << 16) | ((c[1] as u32) << 8) | (c[2] as u32);
        out.push(B64_TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(B64_TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(B64_TABLE[((n >> 6) & 0x3F) as usize] as char);
        out.push(B64_TABLE[(n & 0x3F) as usize] as char);
    }
    match rem {
        [a] => {
            let n = (*a as u32) << 16;
            out.push(B64_TABLE[((n >> 18) & 0x3F) as usize] as char);
            out.push(B64_TABLE[((n >> 12) & 0x3F) as usize] as char);
            out.push('=');
            out.push('=');
        }
        [a, b] => {
            let n = ((*a as u32) << 16) | ((*b as u32) << 8);
            out.push(B64_TABLE[((n >> 18) & 0x3F) as usize] as char);
            out.push(B64_TABLE[((n >> 12) & 0x3F) as usize] as char);
            out.push(B64_TABLE[((n >> 6) & 0x3F) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

/// Decodifica un chunk de estado VST2 en Base64 estándar (RFC 4648).
pub fn decode_chunk_b64(s: &str) -> Option<Vec<u8>> {
    let mut vals = Vec::with_capacity(s.len());
    let mut padding = 0usize;
    for b in s.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            padding += 1;
            continue;
        }
        if padding > 0 {
            return None;
        }
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        vals.push(v);
    }
    if padding > 2 || (vals.len() % 4 == 1) {
        return None;
    }
    if padding > 0 && !(vals.len() + padding).is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity((vals.len() * 3) / 4);
    let (chunks, rem) = vals.as_chunks::<4>();
    for c in chunks {
        out.push((c[0] << 2) | (c[1] >> 4));
        out.push((c[1] << 4) | (c[2] >> 2));
        out.push((c[2] << 6) | c[3]);
    }
    match rem {
        [a, b] => {
            out.push((a << 2) | (b >> 4));
        }
        [a, b, c] => {
            out.push((a << 2) | (b >> 4));
            out.push((b << 4) | (c >> 2));
        }
        [] => {}
        _ => return None,
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_b64_roundtrip() {
        let cases: &[&[u8]] = &[
            b"",
            b"a",
            b"ab",
            b"abc",
            b"VST2 preset chunk\x00\x01\xfe\xff",
            &[0u8, 1, 2, 127, 128, 254, 255],
        ];
        for &raw in cases {
            let enc = encode_chunk_b64(raw);
            let dec = decode_chunk_b64(&enc).expect("valid base64");
            assert_eq!(dec.as_slice(), raw);
        }
        assert_eq!(encode_chunk_b64(b"Man"), "TWFu");
        assert_eq!(encode_chunk_b64(b"Ma"), "TWE=");
        assert_eq!(encode_chunk_b64(b"M"), "TQ==");
        // Unpadded input is also accepted.
        assert_eq!(decode_chunk_b64("TQ").as_deref(), Some(b"M".as_slice()));
    }

    #[test]
    fn chunk_b64_rejects_invalid() {
        assert!(decode_chunk_b64("!!!").is_none());
        assert!(decode_chunk_b64("A").is_none());
        assert!(decode_chunk_b64("TQ=A").is_none());
        assert!(decode_chunk_b64("TQ===").is_none());
    }
}
