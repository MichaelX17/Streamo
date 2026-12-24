//! Tipos compartidos y utilidades puras (Annex-B ↔ AVCC/HVCC, `avcC`/`hvcC`,
//! empaquetado/escalado NV12) para los codificadores de vídeo de Linux y Windows.

use crate::frame::{FrameBuffer, PixelFormat};

/// Códec de vídeo soportado por los codificadores nativos.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoCodec {
    H264,
    Hevc,
}

/// Perfil H.264 solicitado al codificador.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoProfile {
    Baseline,
    Main,
    High,
}

/// Modo de control de tasa.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoRateControl {
    Cbr,
    Abr,
}

/// Parámetros de configuración del codificador de plataforma.
#[derive(Clone, Debug)]
pub struct VideoEncoderParams {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub keyframe_sec: u32,
    pub codec: VideoCodec,
    pub prefer_hardware: bool,
    pub allow_software_fallback: bool,
    pub profile: VideoProfile,
    pub rate_control: VideoRateControl,
    pub real_time: bool,
    pub quality: Option<f32>,
}

/// Paquete de vídeo ya codificado en formato AVCC/HVCC listo para FLV/RTMP/MP4.
#[derive(Clone, Debug)]
pub struct EncodedFrame {
    pub pts_ms: i64,
    pub dts_ms: i64,
    pub keyframe: bool,
    /// `AVCDecoderConfigurationRecord` (`avcC`) o `HEVCDecoderConfigurationRecord` (`hvcC`).
    pub config: Option<Vec<u8>>,
    /// Unidades NAL con prefijo de longitud big-endian de 4 bytes (AVCC/HVCC).
    pub data: Vec<u8>,
}

/// Callback de entrega de paquetes codificados (o error del codificador).
pub type EncodedFrameCallback = Box<dyn Fn(Result<EncodedFrame, i32>) + Send + Sync>;

/// Estado acumulativo de conjuntos de parámetros para convertir Annex-B a AVCC/HVCC.
#[derive(Default, Clone, Debug)]
pub struct NaluPacker {
    hevc: bool,
    vps: Option<Vec<u8>>,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
}

impl NaluPacker {
    pub fn new(hevc: bool) -> Self {
        Self { hevc, vps: None, sps: None, pps: None }
    }

    /// Alimenta una unidad de acceso en formato Annex-B y devuelve:
    /// `(avcc_o_hvcc_bytes, es_keyframe, registro_avcC_o_hvcC_si_disponible)`.
    pub fn pack_access_unit(&mut self, annex_b: &[u8]) -> (Vec<u8>, bool, Option<Vec<u8>>) {
        let mut out = Vec::with_capacity(annex_b.len() + 16);
        let mut keyframe = false;

        for nalu in split_annex_b(annex_b) {
            if nalu.is_empty() {
                continue;
            }
            if self.hevc {
                if nalu.len() < 2 {
                    continue;
                }
                let nal_type = (nalu[0] >> 1) & 0x3F;
                match nal_type {
                    32 => {
                        self.vps = Some(nalu.to_vec());
                        continue;
                    }
                    33 => {
                        self.sps = Some(nalu.to_vec());
                        continue;
                    }
                    34 => {
                        self.pps = Some(nalu.to_vec());
                        continue;
                    }
                    // Access Unit Delimiter: innecesario en HVCC.
                    35 => continue,
                    // BLA / IDR / CRA (IRAP): puntos de acceso aleatorio.
                    16..=21 => keyframe = true,
                    _ => {}
                }
            } else {
                let nal_type = nalu[0] & 0x1F;
                match nal_type {
                    7 => {
                        self.sps = Some(nalu.to_vec());
                        continue;
                    }
                    8 => {
                        self.pps = Some(nalu.to_vec());
                        continue;
                    }
                    // Access Unit Delimiter: innecesario en AVCC.
                    9 => continue,
                    5 => keyframe = true,
                    _ => {}
                }
            }

            if let Ok(len) = u32::try_from(nalu.len()) {
                out.extend_from_slice(&len.to_be_bytes());
                out.extend_from_slice(nalu);
            }
        }

        let config = if keyframe { self.decoder_config() } else { None };
        (out, keyframe, config)
    }

    /// Construye `avcC` o `hvcC` con los últimos conjuntos de parámetros vistos.
    pub fn decoder_config(&self) -> Option<Vec<u8>> {
        if self.hevc {
            build_hvcc_record(self.vps.as_deref()?, self.sps.as_deref()?, self.pps.as_deref()?)
        } else {
            build_avcc_record(self.sps.as_deref()?, self.pps.as_deref()?)
        }
    }
}

/// Divide un flujo Annex-B (`0x000001` o `0x00000001`) en slices de unidades NAL sin códigos de inicio.
pub fn split_annex_b(data: &[u8]) -> Vec<&[u8]> {
    let mut nalus = Vec::new();
    let mut i = 0;
    let len = data.len();

    // Avanza al primer código de inicio.
    let mut start = None;
    while i + 3 <= len {
        let sc_len = if data[i] == 0 && data[i + 1] == 0 {
            if data[i + 2] == 1 {
                3
            } else if i + 3 < len && data[i + 2] == 0 && data[i + 3] == 1 {
                4
            } else {
                0
            }
        } else {
            0
        };
        if sc_len > 0 {
            if let Some(s) = start {
                // Recorta ceros de relleno finales que pertenecen al código de inicio siguiente.
                let mut end = i;
                while end > s && data[end - 1] == 0 {
                    end -= 1;
                }
                if end > s {
                    nalus.push(&data[s..end]);
                }
            }
            i += sc_len;
            start = Some(i);
        } else {
            i += 1;
        }
    }
    if let Some(s) = start
        && s < len
    {
        nalus.push(&data[s..len]);
    }
    nalus
}

/// Construye un `AVCDecoderConfigurationRecord` (ISO 14496-15 §5.2.4.1.1) a partir de SPS y PPS.
pub fn build_avcc_record(sps: &[u8], pps: &[u8]) -> Option<Vec<u8>> {
    if sps.len() < 4 || pps.is_empty() || sps.len() > u16::MAX as usize || pps.len() > u16::MAX as usize {
        return None;
    }
    let mut out = Vec::with_capacity(11 + sps.len() + pps.len());
    out.push(1); // configurationVersion
    out.push(sps[1]); // AVCProfileIndication
    out.push(sps[2]); // profile_compatibility
    out.push(sps[3]); // AVCLevelIndication
    out.push(0xFF); // reserved(6=1) + lengthSizeMinusOne(2=3 => 4 bytes)
    out.push(0xE1); // reserved(3=1) + numOfSequenceParameterSets(5=1)
    out.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    out.extend_from_slice(sps);
    out.push(1); // numOfPictureParameterSets
    out.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    out.extend_from_slice(pps);
    Some(out)
}

/// Elimina bytes de prevención de emulación (`0x00 0x00 0x03` -> `0x00 0x00`) de un NAL RBSP.
fn strip_epb(nalu: &[u8]) -> Vec<u8> {
    let mut rbsp = Vec::with_capacity(nalu.len());
    let mut zeros = 0u8;
    for &b in nalu {
        if zeros == 2 && b == 0x03 {
            zeros = 0;
            continue;
        }
        rbsp.push(b);
        if b == 0 {
            zeros = zeros.saturating_add(1);
        } else {
            zeros = 0;
        }
    }
    rbsp
}

/// Construye un `HEVCDecoderConfigurationRecord` (ISO 14496-15 §8.3.3.1.2) a partir de VPS, SPS y PPS.
pub fn build_hvcc_record(vps: &[u8], sps: &[u8], pps: &[u8]) -> Option<Vec<u8>> {
    if vps.len() < 2
        || sps.len() < 2
        || pps.len() < 2
        || vps.len() > u16::MAX as usize
        || sps.len() > u16::MAX as usize
        || pps.len() > u16::MAX as usize
    {
        return None;
    }

    // Extrae `profile_tier_level` de los primeros bytes del SPS RBSP (tras cabecera NAL de 2 bytes + 1 byte de flags).
    let sps_rbsp = strip_epb(sps);
    let (profile_space_tier_idc, compat_flags, constraint_flags, level_idc) = if sps_rbsp.len() >= 15 {
        let p = sps_rbsp[3];
        let compat = [sps_rbsp[4], sps_rbsp[5], sps_rbsp[6], sps_rbsp[7]];
        let constraint = [sps_rbsp[8], sps_rbsp[9], sps_rbsp[10], sps_rbsp[11], sps_rbsp[12], sps_rbsp[13]];
        let level = sps_rbsp[14];
        (p, compat, constraint, level)
    } else {
        // Valores seguros por defecto: Main profile (1), Level 4.0 (120).
        (1u8, [0x60, 0, 0, 0], [0x90, 0, 0, 0, 0, 0], 120u8)
    };

    let mut out = Vec::with_capacity(23 + 15 + vps.len() + sps.len() + pps.len());
    out.push(1); // configurationVersion
    out.push(profile_space_tier_idc);
    out.extend_from_slice(&compat_flags);
    out.extend_from_slice(&constraint_flags);
    out.push(level_idc);
    out.extend_from_slice(&[0xF0, 0x00]); // min_spatial_segmentation_idc = 0
    out.push(0xFC); // parallelismType = 0
    out.push(0xFD); // chromaFormat = 1 (4:2:0)
    out.push(0xF8); // bitDepthLumaMinus8 = 0
    out.push(0xF8); // bitDepthChromaMinus8 = 0
    out.extend_from_slice(&[0x00, 0x00]); // avgFrameRate = 0
    // constantFrameRate(2)=0, numTemporalLayers(3)=1, temporalIdNested(1)=1, lengthSizeMinusOne(2)=3 (4 bytes)
    out.push(0x0F);
    out.push(3); // numOfArrays: VPS, SPS, PPS

    for (nal_type, nalu) in [(32u8, vps), (33u8, sps), (34u8, pps)] {
        out.push(0x80 | nal_type); // array_completeness=1
        out.extend_from_slice(&1u16.to_be_bytes());
        out.extend_from_slice(&(nalu.len() as u16).to_be_bytes());
        out.extend_from_slice(nalu);
    }
    Some(out)
}

/// Empaqueta un `FrameBuffer` (`Nv12` o `Bgra8`) en un buffer NV12 compacto de `dst_w × dst_h`
/// (plano Y de `dst_w * dst_h` bytes seguido del plano UV de `dst_w * (dst_h / 2)` bytes).
/// Si las dimensiones difieren, aplica un escalado rápido por vecino más cercano.
pub fn extract_nv12_tight(frame: &FrameBuffer, dst_w: u32, dst_h: u32, out: &mut Vec<u8>) -> bool {
    let dw = (dst_w & !1) as usize;
    let dh = (dst_h & !1) as usize;
    if dw == 0 || dh == 0 {
        return false;
    }
    let y_size = dw.saturating_mul(dh);
    let uv_size = dw.saturating_mul(dh / 2);
    let total = y_size.saturating_add(uv_size);
    out.resize(total, 0);

    let Some(lock) = frame.lock_read() else {
        return false;
    };
    let sw = frame.width();
    let sh = frame.height();
    if sw == 0 || sh == 0 {
        return false;
    }

    match frame.pixel_format() {
        Some(PixelFormat::Nv12) => {
            let Some(y_plane) = lock.plane(0) else {
                return false;
            };
            let Some(uv_plane) = lock.plane(1) else {
                return false;
            };
            let (y_dst, uv_dst) = out.split_at_mut(y_size);
            if sw == dw && sh == dh {
                if y_plane.stride == dw && y_plane.data.len() >= y_size {
                    y_dst.copy_from_slice(&y_plane.data[..y_size]);
                } else {
                    for row in 0..dh {
                        let src = y_plane.row(row, dw);
                        if src.len() < dw {
                            return false;
                        }
                        y_dst[row * dw..(row + 1) * dw].copy_from_slice(src);
                    }
                }
                if uv_plane.stride == dw && uv_plane.data.len() >= uv_size {
                    uv_dst.copy_from_slice(&uv_plane.data[..uv_size]);
                } else {
                    for row in 0..(dh / 2) {
                        let src = uv_plane.row(row, dw);
                        if src.len() < dw {
                            return false;
                        }
                        uv_dst[row * dw..(row + 1) * dw].copy_from_slice(src);
                    }
                }
            } else {
                for dy in 0..dh {
                    let sy = (dy * sh / dh).min(sh - 1);
                    let src = y_plane.row(sy, sw);
                    if src.len() < sw {
                        return false;
                    }
                    let dst_row = &mut y_dst[dy * dw..(dy + 1) * dw];
                    for (dx, px) in dst_row.iter_mut().enumerate() {
                        let sx = (dx * sw / dw).min(sw - 1);
                        *px = src[sx];
                    }
                }
                let src_cw = sw.div_ceil(2);
                let src_ch = sh.div_ceil(2);
                let dst_cw = dw / 2;
                let dst_ch = dh / 2;
                for dy in 0..dst_ch {
                    let sy = (dy * src_ch / dst_ch).min(src_ch - 1);
                    let src = uv_plane.row(sy, src_cw * 2);
                    if src.len() < src_cw * 2 {
                        return false;
                    }
                    let dst_row = &mut uv_dst[dy * dw..(dy + 1) * dw];
                    for dx in 0..dst_cw {
                        let sx = (dx * src_cw / dst_cw).min(src_cw - 1);
                        dst_row[dx * 2] = src[sx * 2];
                        dst_row[dx * 2 + 1] = src[sx * 2 + 1];
                    }
                }
            }
            true
        }
        Some(PixelFormat::Bgra8) => {
            let Some(bgra) = lock.plane(0) else {
                return false;
            };
            let (y_dst, uv_dst) = out.split_at_mut(y_size);
            // BT.709 rango vídeo (Y: 16..235, UV: 16..240).
            for dy in 0..dh {
                let sy = (dy * sh / dh).min(sh - 1);
                let row = bgra.row(sy, sw * 4);
                if row.len() < sw * 4 {
                    return false;
                }
                for dx in 0..dw {
                    let sx = (dx * sw / dw).min(sw - 1);
                    let b = i32::from(row[sx * 4]);
                    let g = i32::from(row[sx * 4 + 1]);
                    let r = i32::from(row[sx * 4 + 2]);
                    let y = ((47 * r + 157 * g + 16 * b + 128) >> 8) + 16;
                    y_dst[dy * dw + dx] = y.clamp(16, 235) as u8;
                    if (dy & 1) == 0 && (dx & 1) == 0 {
                        let u = ((-26 * r - 87 * g + 112 * b + 128) >> 8) + 128;
                        let v = ((112 * r - 102 * g - 10 * b + 128) >> 8) + 128;
                        let uv_idx = (dy / 2) * dw + dx;
                        uv_dst[uv_idx] = u.clamp(16, 240) as u8;
                        uv_dst[uv_idx + 1] = v.clamp(16, 240) as u8;
                    }
                }
            }
            true
        }
        Some(PixelFormat::R8) | None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{ColorMatrix, FrameBufferPool};

    #[test]
    fn splits_annex_b_3_and_4_byte_start_codes() {
        let stream = [
            0x00, 0x00, 0x00, 0x01, 0x67, 0x64, 0x00, 0x1F, // SPS
            0x00, 0x00, 0x01, 0x68, 0xEE, 0x3C, // PPS
            0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, // IDR
        ];
        let nalus = split_annex_b(&stream);
        assert_eq!(nalus.len(), 3);
        assert_eq!(nalus[0], &[0x67, 0x64, 0x00, 0x1F]);
        assert_eq!(nalus[1], &[0x68, 0xEE, 0x3C]);
        assert_eq!(nalus[2], &[0x65, 0x88, 0x84]);
    }

    #[test]
    fn nalu_packer_builds_avcc_and_strips_parameter_sets() {
        let mut packer = NaluPacker::new(false);
        let idr_au = [
            0x00, 0x00, 0x00, 0x01, 0x09, 0x10, // AUD
            0x00, 0x00, 0x00, 0x01, 0x67, 0x64, 0x00, 0x1F, 0xAC, // SPS
            0x00, 0x00, 0x00, 0x01, 0x68, 0xEE, 0x3C, 0x80, // PPS
            0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x21, // IDR
        ];
        let (data, keyframe, config) = packer.pack_access_unit(&idr_au);
        assert!(keyframe);
        let avcc = config.expect("avcC config");
        assert_eq!(avcc[0], 1);
        assert_eq!(&avcc[1..4], &[0x64, 0x00, 0x1F]);
        assert_eq!(avcc[4], 0xFF);
        // Sólo el IDR con prefijo de 4 bytes.
        assert_eq!(data, &[0, 0, 0, 4, 0x65, 0x88, 0x84, 0x21]);

        let p_au = [0x00, 0x00, 0x01, 0x41, 0x9A, 0x02];
        let (p_data, p_key, p_cfg) = packer.pack_access_unit(&p_au);
        assert!(!p_key);
        assert!(p_cfg.is_none());
        assert_eq!(p_data, &[0, 0, 0, 3, 0x41, 0x9A, 0x02]);
    }

    #[test]
    fn nalu_packer_builds_hvcc_for_hevc_irap() {
        let mut packer = NaluPacker::new(true);
        let vps = [0x40, 0x01, 0x0C, 0x01];
        let sps = [0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00, 0x78];
        let pps = [0x44, 0x01, 0xC1, 0x72];
        let idr = [0x26, 0x01, 0xAF, 0x01]; // nal_type = 19 (IDR_W_RADL)
        let mut au = Vec::new();
        for n in [vps.as_slice(), sps.as_slice(), pps.as_slice(), idr.as_slice()] {
            au.extend_from_slice(&[0, 0, 0, 1]);
            au.extend_from_slice(n);
        }
        let (data, keyframe, config) = packer.pack_access_unit(&au);
        assert!(keyframe);
        let hvcc = config.expect("hvcC config");
        assert_eq!(hvcc[0], 1);
        assert_eq!(hvcc[1], 0x01); // profile_idc=1 (Main)
        assert_eq!(hvcc[22], 3); // 3 arrays (VPS, SPS, PPS)
        assert_eq!(data, &[0, 0, 0, 4, 0x26, 0x01, 0xAF, 0x01]);
    }

    #[test]
    fn extracts_and_scales_nv12_and_bgra8_frames() {
        let pool = FrameBufferPool::new(8, 6, PixelFormat::Nv12, ColorMatrix::Bt709Video).unwrap();
        let mut frame = pool.next_mut().unwrap();
        {
            let mut lock = frame.lock().unwrap();
            lock.plane_mut(0).unwrap().data.fill(120);
            lock.plane_mut(1).unwrap().data.fill(128);
        }
        let shared = frame.into_shared();
        let mut out = Vec::new();
        assert!(extract_nv12_tight(&shared, 4, 4, &mut out));
        assert_eq!(out.len(), 4 * 4 * 3 / 2);
        assert!(out[..16].iter().all(|&b| b == 120));
        assert!(out[16..].iter().all(|&b| b == 128));

        let bgra_pool = FrameBufferPool::new(4, 4, PixelFormat::Bgra8, ColorMatrix::Bt601Full).unwrap();
        let mut bgra = bgra_pool.next_mut().unwrap();
        {
            let mut lock = bgra.lock().unwrap();
            let p = lock.plane_mut(0).unwrap();
            for chunk in p.data.as_chunks_mut::<4>().0 {
                chunk.copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        assert!(extract_nv12_tight(&bgra.into_shared(), 4, 4, &mut out));
        assert_eq!(out.len(), 24);
        assert!(out[..16].iter().all(|&y| y >= 230));
    }
}
