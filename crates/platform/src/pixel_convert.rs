//! Conversión compartida de fotogramas de captura (Linux V4L2 / Windows WGC y Media Foundation).
//!
//! Módulo 100% seguro que convierte formatos nativos de cámaras y capturadores de pantalla
//! (`NV12`, `YUY2`/`YUYV`, `BGRA8`, `XBGR32`/`RGB32`, `BGR24`, `RGB24`, `MJPEG`) en
//! `FrameBuffer` del pool, junto con utilidades puras de selección de modo y filtrado de ventanas.

use crate::frame::FrameBufferMut;

/// Copia un fotograma NV12 (plano Y + plano UV intercalado) a `dst`.
pub(crate) fn copy_nv12_into(
    dst: &mut FrameBufferMut,
    raw: &[u8],
    width: usize,
    height: usize,
    stride: usize,
) -> bool {
    let src_stride = stride.max(width);
    let y_size = src_stride.saturating_mul(height);
    let uv_height = height.div_ceil(2);
    let uv_row = width.div_ceil(2) * 2;
    if width == 0 || height == 0 || raw.len() < y_size.saturating_add(src_stride.saturating_mul(uv_height)) {
        return false;
    }
    let Some(mut lock) = dst.lock() else { return false };
    {
        let Some(mut plane) = lock.plane_mut(0) else { return false };
        for y in 0..height {
            let src_row = &raw[y * src_stride..y * src_stride + width];
            plane.row_mut(y, width).copy_from_slice(src_row);
        }
    }
    {
        let Some(mut plane) = lock.plane_mut(1) else { return false };
        for y in 0..uv_height {
            let off = y_size + y * src_stride;
            let src_row = &raw[off..off + uv_row];
            plane.row_mut(y, uv_row).copy_from_slice(src_row);
        }
    }
    true
}

/// Convierte YUYV / YUY2 (4:2:2) a NV12 (4:2:0 bi-planar) promediando el croma en pares de filas.
pub(crate) fn yuyv_to_nv12(
    dst: &mut FrameBufferMut,
    raw: &[u8],
    width: usize,
    height: usize,
    stride: usize,
) -> bool {
    let src_stride = stride.max(width * 2);
    if raw.len() < src_stride.saturating_mul(height) || width < 2 || height < 2 {
        return false;
    }
    let Some(mut lock) = dst.lock() else { return false };
    {
        let Some(mut y_plane) = lock.plane_mut(0) else { return false };
        for y in 0..height {
            let src = &raw[y * src_stride..y * src_stride + width * 2];
            let out = y_plane.row_mut(y, width);
            for x in 0..width {
                out[x] = src[x * 2];
            }
        }
    }
    let uv_height = height / 2;
    let pairs = width / 2;
    {
        let Some(mut uv_plane) = lock.plane_mut(1) else { return false };
        for cy in 0..uv_height {
            let r0 = &raw[(cy * 2) * src_stride..(cy * 2) * src_stride + pairs * 4];
            let r1 = &raw[(cy * 2 + 1) * src_stride..(cy * 2 + 1) * src_stride + pairs * 4];
            let out = uv_plane.row_mut(cy, pairs * 2);
            for cx in 0..pairs {
                let i = cx * 4;
                out[cx * 2] = (u16::from(r0[i + 1]) + u16::from(r1[i + 1])).div_ceil(2) as u8;
                out[cx * 2 + 1] = (u16::from(r0[i + 3]) + u16::from(r1[i + 3])).div_ceil(2) as u8;
            }
        }
    }
    true
}

/// Copia BGRA8 (con opción de forzar alfa=255 e invertir verticalmente filas bottom-up).
#[allow(dead_code)]
pub(crate) fn copy_bgra8_into(
    dst: &mut FrameBufferMut,
    raw: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    force_opaque: bool,
    flip_y: bool,
) -> bool {
    let row_bytes = width.saturating_mul(4);
    let src_stride = stride.max(row_bytes);
    if width == 0 || height == 0 || raw.len() < src_stride.saturating_mul(height) {
        return false;
    }
    let Some(mut lock) = dst.lock() else { return false };
    let Some(mut plane) = lock.plane_mut(0) else { return false };
    for y in 0..height {
        let src_y = if flip_y { height - 1 - y } else { y };
        let src = &raw[src_y * src_stride..src_y * src_stride + row_bytes];
        let out = plane.row_mut(y, row_bytes);
        if force_opaque {
            for x in 0..width {
                out[x * 4] = src[x * 4];
                out[x * 4 + 1] = src[x * 4 + 1];
                out[x * 4 + 2] = src[x * 4 + 2];
                out[x * 4 + 3] = 255;
            }
        } else {
            out.copy_from_slice(src);
        }
    }
    true
}

/// Convierte BGR24 a BGRA8 opaco (con opción `flip_y` para buffers DIB bottom-up en Windows).
pub(crate) fn bgr24_to_bgra8(
    dst: &mut FrameBufferMut,
    raw: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    flip_y: bool,
) -> bool {
    let src_stride = stride.max(width * 3);
    if width == 0 || height == 0 || raw.len() < src_stride.saturating_mul(height) {
        return false;
    }
    let Some(mut lock) = dst.lock() else { return false };
    let Some(mut plane) = lock.plane_mut(0) else { return false };
    for y in 0..height {
        let src_y = if flip_y { height - 1 - y } else { y };
        let src = &raw[src_y * src_stride..src_y * src_stride + width * 3];
        let out = plane.row_mut(y, width * 4);
        for x in 0..width {
            out[x * 4] = src[x * 3];
            out[x * 4 + 1] = src[x * 3 + 1];
            out[x * 4 + 2] = src[x * 3 + 2];
            out[x * 4 + 3] = 255;
        }
    }
    true
}

/// Convierte RGB24 a BGRA8 opaco (con opción `flip_y`).
pub(crate) fn rgb24_to_bgra8(
    dst: &mut FrameBufferMut,
    raw: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    flip_y: bool,
) -> bool {
    let src_stride = stride.max(width * 3);
    if width == 0 || height == 0 || raw.len() < src_stride.saturating_mul(height) {
        return false;
    }
    let Some(mut lock) = dst.lock() else { return false };
    let Some(mut plane) = lock.plane_mut(0) else { return false };
    for y in 0..height {
        let src_y = if flip_y { height - 1 - y } else { y };
        let src = &raw[src_y * src_stride..src_y * src_stride + width * 3];
        let out = plane.row_mut(y, width * 4);
        for x in 0..width {
            out[x * 4] = src[x * 3 + 2];
            out[x * 4 + 1] = src[x * 3 + 1];
            out[x * 4 + 2] = src[x * 3];
            out[x * 4 + 3] = 255;
        }
    }
    true
}

/// Decodifica un fotograma MJPEG a BGRA8 opaco.
pub(crate) fn mjpeg_to_bgra8(
    dst: &mut FrameBufferMut,
    raw: &[u8],
    width: usize,
    height: usize,
) -> bool {
    let Ok(img) = image::load_from_memory_with_format(raw, image::ImageFormat::Jpeg) else {
        return false;
    };
    let rgba = img.to_rgba8();
    let copy_w = (rgba.width() as usize).min(width);
    let copy_h = (rgba.height() as usize).min(height);
    let src_stride = rgba.width() as usize * 4;
    let src_bytes = rgba.as_raw();
    let Some(mut lock) = dst.lock() else { return false };
    let Some(mut plane) = lock.plane_mut(0) else { return false };
    for y in 0..copy_h {
        let src = &src_bytes[y * src_stride..y * src_stride + copy_w * 4];
        let out = plane.row_mut(y, copy_w * 4);
        for x in 0..copy_w {
            out[x * 4] = src[x * 4 + 2];
            out[x * 4 + 1] = src[x * 4 + 1];
            out[x * 4 + 2] = src[x * 4];
            out[x * 4 + 3] = 255;
        }
    }
    true
}

/// Desempaqueta un atributo de 64 bits de Media Foundation (`MF_MT_FRAME_SIZE`, `MF_MT_FRAME_RATE`).
#[allow(dead_code)]
#[inline]
pub(crate) fn unpack_u32_pair(packed: u64) -> (u32, u32) {
    ((packed >> 32) as u32, packed as u32)
}

/// Puntúa un modo de cámara candidato (mayor es mejor).
///
/// Prioriza formatos nativos sin recompresión (`NV12` > `YUY2` > `MJPEG` > `RGB32` > `RGB24`),
/// resolución cercana a `target_height` (preferiblemente `>= target_height` sin exceder 4K) y
/// tasa de fotogramas cercana a `target_fps`.
#[allow(dead_code)]
pub(crate) fn score_camera_mode(
    width: u32,
    height: u32,
    fps_num: u32,
    fps_den: u32,
    target_height: u32,
    target_fps: u32,
    format_rank: u8,
) -> u64 {
    if width == 0 || height == 0 || fps_den == 0 {
        return 0;
    }
    let fps = (fps_num as f64 / fps_den as f64).clamp(1.0, 240.0);
    let goal_h = target_height.clamp(360, 2160) as i64;
    let goal_fps = target_fps.clamp(15, 60) as f64;

    let h_diff = (height as i64 - goal_h).unsigned_abs().min(4000);
    let meets_h = u64::from(height >= target_height.clamp(360, 2160));
    let meets_fps = u64::from(fps + 0.5 >= goal_fps);
    let fps_diff = (fps - goal_fps).abs().min(200.0) as u64;

    let res_score = 4000 - h_diff;
    let fps_score = 200 - fps_diff;
    (u64::from(format_rank) << 24)
        | (meets_h << 23)
        | (meets_fps << 22)
        | (res_score << 8)
        | fps_score
}

/// Determina si una ventana Win32 es elegible para captura de ventana.
#[allow(dead_code)]
pub(crate) fn is_capturable_window(
    visible: bool,
    iconic: bool,
    cloaked: bool,
    tool_window: bool,
    width: u32,
    height: u32,
    title: &str,
) -> bool {
    visible
        && !iconic
        && !cloaked
        && !tool_window
        && width >= 64
        && height >= 64
        && !title.trim().is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{ColorMatrix, FrameBufferPool, PixelFormat};

    #[test]
    fn copy_bgra8_supports_bottom_up_flip_and_opaque_alpha() {
        let pool = FrameBufferPool::new(2, 2, PixelFormat::Bgra8, ColorMatrix::Bt601Full).unwrap();
        let mut dst = pool.next_mut().unwrap();
        // Fila 0 (inferior en DIB): [1,2,3,0], [4,5,6,0]
        // Fila 1 (superior en DIB): [10,20,30,128], [40,50,60,64]
        let raw = vec![
            1, 2, 3, 0, 4, 5, 6, 0,
            10, 20, 30, 128, 40, 50, 60, 64,
        ];
        assert!(copy_bgra8_into(&mut dst, &raw, 2, 2, 8, true, true));
        let frame = dst.into_shared();
        let lock = frame.lock_read().unwrap();
        let plane = lock.plane(0).unwrap();
        assert_eq!(plane.row(0, 8), &[10, 20, 30, 255, 40, 50, 60, 255]);
        assert_eq!(plane.row(1, 8), &[1, 2, 3, 255, 4, 5, 6, 255]);
    }

    #[test]
    fn unpacks_mf_u64_attributes() {
        let packed = (1920u64 << 32) | 1080u64;
        assert_eq!(unpack_u32_pair(packed), (1920, 1080));
        let rate = (30000u64 << 32) | 1001u64;
        assert_eq!(unpack_u32_pair(rate), (30000, 1001));
    }

    #[test]
    fn prefers_nv12_matching_target_height_and_fps() {
        let nv12_1080_30 = score_camera_mode(1920, 1080, 30, 1, 1080, 30, 5);
        let yuy2_1080_30 = score_camera_mode(1920, 1080, 30, 1, 1080, 30, 4);
        let nv12_480_15 = score_camera_mode(640, 480, 15, 1, 1080, 30, 5);
        assert!(nv12_1080_30 > yuy2_1080_30);
        assert!(nv12_1080_30 > nv12_480_15);
    }

    #[test]
    fn filters_cloaked_iconic_and_tiny_windows() {
        assert!(is_capturable_window(true, false, false, false, 1280, 720, "Streamo"));
        assert!(!is_capturable_window(false, false, false, false, 1280, 720, "Hidden"));
        assert!(!is_capturable_window(true, true, false, false, 1280, 720, "Minimized"));
        assert!(!is_capturable_window(true, false, true, false, 1280, 720, "UWP Cloaked"));
        assert!(!is_capturable_window(true, false, false, true, 1280, 720, "Tooltip"));
        assert!(!is_capturable_window(true, false, false, false, 32, 32, "Tiny"));
        assert!(!is_capturable_window(true, false, false, false, 1280, 720, "   "));
    }
}
