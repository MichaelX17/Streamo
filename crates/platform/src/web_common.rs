//! Tipos y utilidades compartidas para las fuentes de navegador (`platform::web`).

#[cfg(any(not(target_os = "macos"), test))]
use crate::frame::{FrameBuffer, FrameBufferPool};
use std::fmt;

/// Error al abrir o inicializar una página web fuera de pantalla.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebError {
    /// Falta el runtime web del sistema o no hay servidor gráfico disponible
    /// (p. ej. `libwebkit2gtk-4.1` en Linux o Edge WebView2 en Windows).
    RuntimeUnavailable(String),
    /// La URL proporcionada no es válida.
    InvalidUrl(String),
    /// Error al crear la ventana o vista web fuera de pantalla.
    InitFailed(String),
}

impl fmt::Display for WebError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RuntimeUnavailable(msg) => write!(f, "runtime web no disponible: {msg}"),
            Self::InvalidUrl(msg) => write!(f, "URL no válida: {msg}"),
            Self::InitFailed(msg) => write!(f, "no se pudo inicializar la página web: {msg}"),
        }
    }
}

impl std::error::Error for WebError {}

/// Valida mínimamente una URL antes de pasarla al motor web del sistema.
pub(crate) fn validate_url(url: &str) -> Result<(), WebError> {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.as_bytes().contains(&0) {
        return Err(WebError::InvalidUrl("URL vacía o con carácter nulo".into()));
    }
    if let Some(rest) = trimmed.strip_prefix("file://") {
        if rest.is_empty() {
            return Err(WebError::InvalidUrl("ruta de archivo vacía".into()));
        }
        return Ok(());
    }
    if trimmed.contains("://") || trimmed.starts_with("about:") || trimmed.starts_with("data:") {
        Ok(())
    } else {
        Err(WebError::InvalidUrl("falta el esquema de la URL".into()))
    }
}

/// Convierte un buffer RGBA8 recto (no premultiplicado) a un `FrameBuffer` BGRA8
/// premultiplicado tomado de `pool`. Si las dimensiones origen y destino difieren,
/// copia la región de intersección y rellena el resto con transparente `(0,0,0,0)`.
#[cfg(any(not(target_os = "macos"), test))]
pub(crate) fn rgba_to_premultiplied_bgra_frame(
    rgba: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    pool: &FrameBufferPool,
) -> Option<FrameBuffer> {
    let src_w = src_w as usize;
    let src_h = src_h as usize;
    let dst_w = dst_w as usize;
    let dst_h = dst_h as usize;
    if src_w == 0 || src_h == 0 || rgba.len() < src_w.checked_mul(src_h)?.checked_mul(4)? {
        return None;
    }
    let mut frame = pool.next_mut()?;
    {
        let mut lock = frame.lock()?;
        let mut plane = lock.plane_mut(0)?;
        let copy_w = src_w.min(dst_w);
        let copy_h = src_h.min(dst_h);
        if copy_w < dst_w || copy_h < dst_h {
            plane.data.fill(0);
        }
        let dst_row_bytes = copy_w * 4;
        for y in 0..copy_h {
            let src_row = &rgba[y * src_w * 4..y * src_w * 4 + dst_row_bytes];
            let dst_row = plane.row_mut(y, dst_row_bytes);
            if dst_row.len() < dst_row_bytes {
                return None;
            }
            for (s, d) in src_row.as_chunks::<4>().0.iter().zip(dst_row.as_chunks_mut::<4>().0.iter_mut()) {
                let a = u16::from(s[3]);
                if a == 255 {
                    d[0] = s[2];
                    d[1] = s[1];
                    d[2] = s[0];
                    d[3] = 255;
                } else if a == 0 {
                    d.fill(0);
                } else {
                    d[0] = ((u16::from(s[2]) * a + 127) / 255) as u8;
                    d[1] = ((u16::from(s[1]) * a + 127) / 255) as u8;
                    d[2] = ((u16::from(s[0]) * a + 127) / 255) as u8;
                    d[3] = s[3];
                }
            }
        }
    }
    Some(frame.into_shared())
}

/// Decodifica una imagen PNG (como la devuelta por `ICoreWebView2::CapturePreview`)
/// en un `FrameBuffer` BGRA8 premultiplicado del `pool`.
#[cfg(not(target_os = "macos"))]
#[allow(dead_code)] // Usado en Windows WebView2 y verificado en tests en Linux.
pub(crate) fn decode_png_to_bgra_frame(
    png_bytes: &[u8],
    dst_w: u32,
    dst_h: u32,
    pool: &FrameBufferPool,
) -> Option<FrameBuffer> {
    let img = image::load_from_memory_with_format(png_bytes, image::ImageFormat::Png).ok()?;
    let rgba = img.into_rgba8();
    let (w, h) = rgba.dimensions();
    rgba_to_premultiplied_bgra_frame(rgba.as_raw(), w, h, dst_w, dst_h, pool)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{ColorMatrix, PixelFormat};

    #[test]
    fn validate_url_checks_schemes_and_nul() {
        assert!(validate_url("https://example.com/overlay").is_ok());
        assert!(validate_url("file:///tmp/test.html").is_ok());
        assert!(validate_url("data:text/html,<h1>hi</h1>").is_ok());
        assert!(validate_url("about:blank").is_ok());
        assert!(matches!(validate_url(""), Err(WebError::InvalidUrl(_))));
        assert!(matches!(validate_url("file://"), Err(WebError::InvalidUrl(_))));
        assert!(matches!(validate_url("example.com"), Err(WebError::InvalidUrl(_))));
        assert!(matches!(validate_url("https://a.com/\0b"), Err(WebError::InvalidUrl(_))));
    }

    #[test]
    fn rgba_to_premultiplied_bgra_preserves_transparency_and_premultiplies() {
        let pool = FrameBufferPool::new(2, 1, PixelFormat::Bgra8, ColorMatrix::Bt709Video).unwrap();
        // Pixel 0: RGBA(200, 100, 50, 128) -> premul B=25, G=50, R=100, A=128
        // Pixel 1: RGBA(255, 255, 255, 0)  -> premul (0, 0, 0, 0)
        let rgba = [200, 100, 50, 128, 255, 255, 255, 0];
        let frame = rgba_to_premultiplied_bgra_frame(&rgba, 2, 1, 2, 1, &pool).unwrap();
        let lock = frame.lock_read().unwrap();
        let plane = lock.plane(0).unwrap();
        let row = plane.row(0, 8);
        assert_eq!(&row[0..4], &[25, 50, 100, 128]);
        assert_eq!(&row[4..8], &[0, 0, 0, 0]);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn decode_png_to_bgra_frame_roundtrips_transparent_png() {
        use image::{ImageBuffer, ImageFormat, Rgba};
        use std::io::Cursor;

        let img: ImageBuffer<Rgba<u8>, Vec<u8>> = ImageBuffer::from_fn(4, 2, |x, _y| {
            if x < 2 { Rgba([0, 0, 0, 0]) } else { Rgba([10, 180, 240, 255]) }
        });
        let mut png = Vec::new();
        img.write_to(&mut Cursor::new(&mut png), ImageFormat::Png).unwrap();

        let pool = FrameBufferPool::new(4, 2, PixelFormat::Bgra8, ColorMatrix::Bt709Video).unwrap();
        let frame = decode_png_to_bgra_frame(&png, 4, 2, &pool).unwrap();
        let lock = frame.lock_read().unwrap();
        let plane = lock.plane(0).unwrap();
        let row = plane.row(0, 16);
        assert_eq!(&row[0..4], &[0, 0, 0, 0]);
        assert_eq!(&row[8..12], &[240, 180, 10, 255]);
    }
}
