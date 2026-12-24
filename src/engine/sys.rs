//! Utilidades comunes de temporización y buffers de fotogramas.

#[cfg(target_os = "macos")]
pub use platform::cf::{as_cfdict, dict, set_bool};
#[cfg(target_os = "macos")]
pub use platform::cv::{BufferPool, ColorMatrix, PixelBuffer};
#[cfg(not(target_os = "macos"))]
pub use platform::frame::{ColorMatrix, FrameBuffer as PixelBuffer};
#[cfg(any(not(target_os = "macos"), test))]
pub use platform::frame::FrameBufferMut;
pub use platform::frame::{
    ColorMatrix as FrameColorMatrix, FrameBuffer, FrameBufferPool, PixelFormat,
};

/// Convierte un `FrameBuffer` en `PixelBuffer` sin aviso `useless_conversion` en Linux/Windows
/// (donde ambos son el mismo tipo) preservando la conversión a `cv::PixelBuffer` en macOS.
#[inline]
#[allow(clippy::useless_conversion)]
pub fn into_pixel_buffer(frame: FrameBuffer) -> PixelBuffer {
    frame.into()
}

/// Convierte un `PixelBuffer` en `FrameBuffer` sin aviso `useless_conversion` en Linux/Windows.
#[inline]
#[allow(clippy::useless_conversion)]
pub fn into_frame_buffer(frame: PixelBuffer) -> FrameBuffer {
    frame.into()
}

/// Rejilla común de presentación. Calcula cada límite desde el origen para que
/// 60 fotogramas duren exactamente un segundo, también tras horas de emisión.
pub fn video_ticks(at: std::time::Instant, fps: u32) -> (u64, std::time::Instant, std::time::Instant) {
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    let origin = *ORIGIN.get_or_init(|| at);
    let fps = u128::from(fps.max(1));
    let index = at.saturating_duration_since(origin).as_nanos() * fps / 1_000_000_000;
    let boundary = |i: u128| origin + Duration::from_nanos((i * 1_000_000_000).div_ceil(fps) as u64);
    (index as u64, boundary(index), boundary(index + 1))
}

/// Tiempo monotónico en nanosegundos.
pub fn now_ns() -> u64 {
    use std::sync::OnceLock;
    use std::time::Instant;
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

/// ¿La imagen es negra (o casi)? Muestrea una rejilla de 48×27 puntos del plano
/// de luma (NV12) o de los colores (BGRA): barato, sólo para avisos.
pub fn is_black(frame: &PixelBuffer) -> bool {
    let (w, h) = (frame.width(), frame.height());
    if w == 0 || h == 0 {
        return false;
    }
    let planar = frame.is_planar();
    if !planar && frame.known_pixel_format() != Some(PixelFormat::Bgra8) {
        return false;
    }
    let Some(lock) = frame.lock_read() else { return false };
    let Some(plane) = lock.plane(0) else { return false };
    let bytes_per_pixel = if planar { 1 } else { 4 };
    for gy in 0..27 {
        let y = (gy * 2 + 1) * h / 54;
        for gx in 0..48 {
            let x = (gx * 2 + 1) * w / 96;
            let at = y * plane.stride + x * bytes_per_pixel;
            let value = if planar {
                plane.data.get(at).copied()
            } else {
                plane.data.get(at..at + 3).map(|px| px[0].max(px[1]).max(px[2]))
            };
            let Some(value) = value else { return false };
            // Negro en rango vídeo es 16; se deja margen para el ruido.
            if value > 30 {
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_black_detects_dark_and_lit_bgra8_frames() {
        let mut frame = FrameBufferMut::new(96, 54, PixelFormat::Bgra8, FrameColorMatrix::Bt709Video).unwrap();
        {
            let mut lock = frame.lock().unwrap();
            let plane = lock.plane_mut(0).unwrap();
            plane.data.fill(10);
        }
        let dark = into_pixel_buffer(frame.into_shared());
        assert!(is_black(&dark));

        let mut frame = FrameBufferMut::new(96, 54, PixelFormat::Bgra8, FrameColorMatrix::Bt709Video).unwrap();
        {
            let mut lock = frame.lock().unwrap();
            let mut plane = lock.plane_mut(0).unwrap();
            plane.data.fill(0);
            // Un solo píxel brillante en el punto de muestreo (0, 0) -> (x=1, y=1).
            let row = plane.row_mut(1, 8);
            row[4] = 0;
            row[5] = 0;
            row[6] = 128;
            row[7] = 255;
        }
        let lit = into_pixel_buffer(frame.into_shared());
        assert!(!is_black(&lit));
    }

    #[test]
    fn is_black_detects_dark_and_lit_nv12_frames_and_ignores_r8() {
        let mut frame = FrameBufferMut::new(96, 54, PixelFormat::Nv12, FrameColorMatrix::Bt709Video).unwrap();
        {
            let mut lock = frame.lock().unwrap();
            lock.plane_mut(0).unwrap().data.fill(16);
            lock.plane_mut(1).unwrap().data.fill(128);
        }
        assert!(is_black(&into_pixel_buffer(frame.into_shared())));

        let mut frame = FrameBufferMut::new(96, 54, PixelFormat::Nv12, FrameColorMatrix::Bt709Video).unwrap();
        {
            let mut lock = frame.lock().unwrap();
            let mut y = lock.plane_mut(0).unwrap();
            y.data.fill(16);
            y.row_mut(1, 2)[1] = 200;
        }
        assert!(!is_black(&into_pixel_buffer(frame.into_shared())));

        let r8 = FrameBufferMut::new(96, 54, PixelFormat::R8, FrameColorMatrix::Bt709Video)
            .unwrap()
            .into_shared();
        assert!(!is_black(&into_pixel_buffer(r8)));
    }
}
