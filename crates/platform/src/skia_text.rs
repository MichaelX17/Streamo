//! Rasterización 2D multiplataforma (Linux y Windows) con `cosmic-text` + `tiny-skia`.
//!
//! Produce bitmaps BGRA8 premultiplicados (y `FrameBuffer`s compatibles con el
//! compositor `wgpu`), con soporte de cifras tabulares, emojis en color,
//! rectángulos redondeados, recortes de avatares/emotes y sombras suaves.

use crate::frame::{ColorMatrix, FrameBuffer, FrameBufferPool, PixelFormat};
use crate::raster::{FontDesign, FontSpec, Point, Rect, RichTextSpec, TextAlign};
use cosmic_text::{
    Align, Attrs, Buffer, Family, FeatureTag, FontFeatures, FontSystem, Metrics, Shaping, Style, SwashCache,
    SwashContent, Weight, Wrap,
};
use std::sync::{Arc, LazyLock, Mutex};
use tiny_skia::{
    Color, FillRule, FilterQuality, Mask, Paint, Path, PathBuilder, Pixmap, PixmapPaint, PremultipliedColorU8,
    Transform,
};

const MAX_DIM: usize = 16384;

/// Imagen BGRA8 premultiplicada en sRGB, en memoria de CPU.
#[derive(Clone)]
pub struct Bitmap {
    width: usize,
    height: usize,
    data: Vec<u8>,
}

impl Bitmap {
    /// Crea un `Bitmap` validando dimensiones y longitud del buffer BGRA8.
    pub fn new(width: usize, height: usize, data: Vec<u8>) -> Option<Self> {
        if width == 0 || height == 0 || width > MAX_DIM || height > MAX_DIM {
            return None;
        }
        let expected = width.checked_mul(height)?.checked_mul(4)?;
        if data.len() != expected {
            return None;
        }
        Some(Self { width, height, data })
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// Píxeles de la fila `y` (BGRA8 premultiplicado), contando desde arriba.
    pub fn row(&self, y: usize) -> Option<&[u8]> {
        self.data.chunks_exact(self.width * 4).nth(y)
    }

    /// Copia el bitmap a un `FrameBuffer` BGRA8 reutilizando `pool` si coincide el tamaño.
    pub fn to_frame_buffer(&self, pool: &mut Option<FrameBufferPool>) -> Option<FrameBuffer> {
        let (w32, h32) = (u32::try_from(self.width).ok()?, u32::try_from(self.height).ok()?);
        let reuse = pool.as_ref().is_some_and(|p| p.width() == w32 && p.height() == h32);
        if !reuse {
            *pool = FrameBufferPool::new(w32, h32, PixelFormat::Bgra8, ColorMatrix::Bt709Video);
        }
        let mut frame = pool.as_ref()?.next_mut()?;
        {
            let mut lock = frame.lock()?;
            let mut plane = lock.plane_mut(0)?;
            let row_bytes = self.width * 4;
            for y in 0..self.height {
                let src = self.row(y)?;
                plane.row_mut(y, row_bytes).copy_from_slice(src);
            }
        }
        Some(frame.into_shared())
    }
}

/// Imagen decodificada en memoria lista para pintar en tarjetas (avatares, emotes, logos).
pub type RasterImage = Arc<Bitmap>;

/// Decodifica una imagen desde bytes (PNG, JPEG, WebP, GIF) a BGRA8 premultiplicado.
pub fn decode_image(bytes: &[u8]) -> Option<RasterImage> {
    if bytes.is_empty() {
        return None;
    }
    let img = image::load_from_memory(bytes).ok()?;
    rgba_image_to_bitmap(img.to_rgba8()).map(Arc::new)
}

/// Carga y decodifica un archivo de imagen desde disco a BGRA8 premultiplicado.
pub fn load_image_file(path: &str) -> Option<RasterImage> {
    let img = image::open(path).ok()?;
    rgba_image_to_bitmap(img.to_rgba8()).map(Arc::new)
}

/// Lee las dimensiones `(ancho, alto)` de un archivo de imagen sin decodificar píxeles.
pub fn image_file_size(path: &str) -> Option<(u32, u32)> {
    image::image_dimensions(path).ok()
}

fn rgba_image_to_bitmap(rgba: image::RgbaImage) -> Option<Bitmap> {
    let (w, h) = (rgba.width() as usize, rgba.height() as usize);
    if w == 0 || h == 0 || w > MAX_DIM || h > MAX_DIM {
        return None;
    }
    let raw = rgba.into_raw();
    let mut bgra = Vec::with_capacity(raw.len());
    for px in raw.as_chunks::<4>().0 {
        let a = px[3] as u16;
        let r = ((px[0] as u16 * a + 127) / 255) as u8;
        let g = ((px[1] as u16 * a + 127) / 255) as u8;
        let b = ((px[2] as u16 * a + 127) / 255) as u8;
        bgra.extend_from_slice(&[b, g, r, px[3]]);
    }
    Bitmap::new(w, h, bgra)
}

struct FontEngine {
    font_system: FontSystem,
    swash_cache: SwashCache,
}

static FONT_ENGINE: LazyLock<Mutex<FontEngine>> = LazyLock::new(|| {
    let font_system = FontSystem::new();
    let swash_cache = SwashCache::new();
    Mutex::new(FontEngine { font_system, swash_cache })
});

fn make_attrs(spec: FontSpec) -> Attrs<'static> {
    let family = match spec.design {
        FontDesign::System | FontDesign::Rounded => Family::SansSerif,
        FontDesign::Mono => Family::Monospace,
        FontDesign::Serif => Family::Serif,
    };
    let mut attrs = Attrs::new().family(family).weight(Weight(spec.weight.css_weight()));
    if spec.tabular_digits {
        let mut features = FontFeatures::new();
        features.set(FeatureTag::new(b"tnum"), 1);
        attrs = attrs.font_features(features);
    }
    attrs
}

fn line_metrics(size: f64) -> Metrics {
    let font_size = size.clamp(4.0, 2000.0) as f32;
    let line_height = (font_size * 1.25).ceil().max(1.0);
    Metrics::new(font_size, line_height)
}

fn shape_buffer(font_system: &mut FontSystem, text: &str, spec: FontSpec) -> Buffer {
    let metrics = line_metrics(spec.size);
    let mut buffer = Buffer::new(font_system, metrics);
    buffer.set_size(None, None);
    let attrs = make_attrs(spec);
    buffer.set_text(text, &attrs, Shaping::Advanced, None);
    buffer.shape_until_scroll(font_system, false);
    buffer
}

fn measure_buffer_raw(buffer: &Buffer, fallback_height: f64) -> (f64, f64) {
    let mut max_w = 0.0_f64;
    let mut max_h = 0.0_f64;
    for run in buffer.layout_runs() {
        let w = (run.line_w as f64).max(0.0);
        max_w = max_w.max(w);
        max_h = max_h.max((run.line_top + run.line_height) as f64);
    }
    if max_h <= 0.0 {
        max_h = fallback_height;
    }
    (max_w, max_h)
}

/// Si la fuente activa no aplica cifras tabulares (`tnum`) de forma uniforme,
/// devuelve el ancho máximo de los dígitos `'0'..='9'` para alinearlos en celda fija.
fn tabular_digit_cell(font_system: &mut FontSystem, spec: FontSpec) -> Option<f64> {
    if !spec.tabular_digits {
        return None;
    }
    let w1 = measure_buffer_raw(&shape_buffer(font_system, "1", spec), 0.0).0;
    let w8 = measure_buffer_raw(&shape_buffer(font_system, "8", spec), 0.0).0;
    if (w1 - w8).abs() < 0.05 {
        return None;
    }
    let mut max_w = w1.max(w8);
    for d in ['0', '2', '3', '4', '5', '6', '7', '9'] {
        let mut buf = [0u8; 4];
        let s = d.encode_utf8(&mut buf);
        max_w = max_w.max(measure_buffer_raw(&shape_buffer(font_system, s, spec), 0.0).0);
    }
    (max_w > 0.0).then_some(max_w.ceil())
}

/// Bloque de texto medido y listo para pintar sobre una tarjeta.
#[derive(Clone, Debug)]
pub struct TextLayout {
    text: String,
    spec: FontSpec,
    rgb: u32,
    width: f64,
    height: f64,
    digit_cell: Option<f64>,
}

impl TextLayout {
    /// Mide `text` con la fuente `spec` y color `rgb` (`0xRRGGBB`).
    pub fn measure(text: &str, spec: FontSpec, rgb: u32) -> Option<Self> {
        if text.is_empty() {
            return None;
        }
        let mut engine = FONT_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        let metrics = line_metrics(spec.size);
        let digit_cell = if spec.tabular_digits && text.bytes().any(|b| b.is_ascii_digit()) {
            tabular_digit_cell(&mut engine.font_system, spec)
        } else {
            None
        };
        let (width, height) = if let Some(cell) = digit_cell {
            measure_tabular_text(&mut engine.font_system, text, spec, cell, metrics.line_height as f64)
        } else {
            let buffer = shape_buffer(&mut engine.font_system, text, spec);
            measure_buffer_raw(&buffer, metrics.line_height as f64)
        };
        // Respaldo si el entorno carece totalmente de fuentes instaladas.
        let width = if width > 0.0 { width } else { text.chars().count() as f64 * (spec.size * 0.55) };
        let height = height.max(metrics.line_height as f64);
        Some(Self { text: text.to_string(), spec, rgb, width, height, digit_cell })
    }

    pub fn width(&self) -> f64 {
        self.width
    }

    pub fn height(&self) -> f64 {
        self.height
    }
}

fn measure_tabular_text(
    font_system: &mut FontSystem,
    text: &str,
    spec: FontSpec,
    cell: f64,
    line_height: f64,
) -> (f64, f64) {
    let mut max_w = 0.0_f64;
    let mut lines = 0usize;
    for line in text.split('\n') {
        lines += 1;
        let mut w = 0.0;
        let mut chunk = String::new();
        for ch in line.chars() {
            if ch.is_ascii_digit() {
                if !chunk.is_empty() {
                    w += measure_buffer_raw(&shape_buffer(font_system, &chunk, spec), line_height).0;
                    chunk.clear();
                }
                w += cell;
            } else {
                chunk.push(ch);
            }
        }
        if !chunk.is_empty() {
            w += measure_buffer_raw(&shape_buffer(font_system, &chunk, spec), line_height).0;
        }
        max_w = max_w.max(w);
    }
    (max_w, (lines.max(1) as f64) * line_height)
}

/// Rectángulo redondeado relleno de color sRGB.
pub struct FillSpec {
    pub rect: Rect,
    pub rgb: u32,
    pub alpha: f64,
    pub radius: f64,
}

/// Imagen embebida dentro de una tarjeta (con recorte redondeado opcional).
pub struct ImageDraw {
    pub image: RasterImage,
    pub rect: Rect,
    pub radius: f64,
}

/// Texto posicionado dentro de una tarjeta (origen abajo-izquierda).
pub struct TextDraw {
    pub layout: TextLayout,
    pub origin: Point,
}

/// Descripción completa de una tarjeta 2D (coordenadas abajo-izquierda, igual que macOS).
pub struct CardSpec {
    pub size: (f64, f64),
    pub fills: Vec<FillSpec>,
    pub images: Vec<ImageDraw>,
    pub texts: Vec<TextDraw>,
    pub shadow: f64,
}

/// Rasteriza `card` a un `Bitmap` BGRA8 premultiplicado.
pub fn rasterize_card(card: &CardSpec) -> Option<Bitmap> {
    let (wf, hf) = (card.size.0.ceil(), card.size.1.ceil());
    if !(wf.is_finite() && hf.is_finite()) || wf < 1.0 || hf < 1.0 || wf > MAX_DIM as f64 || hf > MAX_DIM as f64 {
        return None;
    }
    let (w, h) = (wf as u32, hf as u32);
    let mut pixmap = Pixmap::new(w, h)?;

    // 1. Fondos redondeados.
    for fill in &card.fills {
        paint_rounded_rect(&mut pixmap, fill, hf);
    }

    // 2. Contenido (imágenes y textos), con sombra opcional.
    if card.shadow > 0.0 && (!card.images.is_empty() || !card.texts.is_empty()) {
        let mut fg = Pixmap::new(w, h)?;
        paint_foreground(&mut fg, card, hf);
        composite_drop_shadow(&mut pixmap, &fg, card.shadow);
        pixmap.draw_pixmap(0, 0, fg.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
    } else {
        paint_foreground(&mut pixmap, card, hf);
    }

    // 3. Swizzle premultiplicado RGBA8 -> premultiplicado BGRA8.
    let rgba = pixmap.data();
    let mut bgra = Vec::with_capacity(rgba.len());
    for px in rgba.as_chunks::<4>().0 {
        bgra.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
    }
    Bitmap::new(w as usize, h as usize, bgra)
}

/// Lista las familias tipográficas instaladas en el sistema (ordenadas alfabéticamente).
pub fn list_system_fonts() -> Vec<String> {
    let engine = FONT_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
    let mut families: Vec<String> = engine
        .font_system
        .db()
        .faces()
        .filter_map(|face| face.families.first().map(|(name, _)| name.clone()))
        .collect();
    families.sort_unstable();
    families.dedup();
    families
}

/// Rasteriza un texto enriquecido (Text FreeType 2) con selección de fuente, negrita/cursiva,
/// alineación, ajuste de línea (`word_wrap`), contorno (`outline`) y sombra (`drop_shadow`).
pub fn rasterize_rich_text(spec: &RichTextSpec) -> Option<Bitmap> {
    if spec.text.is_empty() {
        return None;
    }
    let mut engine = FONT_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
    let font_size = spec.size.clamp(8.0, 1000.0);
    let metrics = line_metrics(font_size as f64);
    let mut buffer = Buffer::new(&mut engine.font_system, metrics);
    if spec.word_wrap && spec.wrap_width > 0 {
        buffer.set_wrap(Wrap::WordOrGlyph);
        buffer.set_size(Some(spec.wrap_width as f32), None);
    } else {
        buffer.set_wrap(Wrap::None);
        buffer.set_size(None, None);
    }

    let family_name = spec.font_family.as_deref().map(str::trim).filter(|s| !s.is_empty());
    let family = family_name.map_or(Family::SansSerif, Family::Name);
    let weight = if spec.bold { Weight::BOLD } else { Weight::NORMAL };
    let style = if spec.italic { Style::Italic } else { Style::Normal };
    let attrs = Attrs::new().family(family).weight(weight).style(style);
    let ct_align = match spec.align {
        TextAlign::Left => Align::Left,
        TextAlign::Center => Align::Center,
        TextAlign::Right => Align::Right,
    };
    buffer.set_text(&spec.text, &attrs, Shaping::Advanced, Some(ct_align));
    buffer.shape_until_scroll(&mut engine.font_system, false);

    let (raw_w, raw_h) = measure_buffer_raw(&buffer, metrics.line_height as f64);
    let text_w = if spec.word_wrap && spec.wrap_width > 0 {
        (spec.wrap_width as f64).max(raw_w)
    } else {
        raw_w.max(font_size as f64 * 0.5)
    };
    let text_h = raw_h.max(metrics.line_height as f64);

    let outline_r = if spec.outline { spec.outline_size.clamp(0.0, 24.0).ceil() as i32 } else { 0 };
    let (sh_x, sh_y) = if spec.drop_shadow {
        (spec.shadow_offset_x.clamp(-64.0, 64.0).round() as i32, spec.shadow_offset_y.clamp(-64.0, 64.0).round() as i32)
    } else {
        (0, 0)
    };

    let pad_left = outline_r + (-sh_x).max(0) + 2;
    let pad_right = outline_r + sh_x.max(0) + 2;
    let pad_top = outline_r + (-sh_y).max(0) + 2;
    let pad_bottom = outline_r + sh_y.max(0) + 2;

    let w = (text_w.ceil() as i32 + pad_left + pad_right).clamp(1, MAX_DIM as i32) as usize;
    let h = (text_h.ceil() as i32 + pad_top + pad_bottom).clamp(1, MAX_DIM as i32) as usize;

    // 1. Rasterizamos el texto principal en `fg_pixmap` (RGBA premultiplicado).
    let mut fg_pixmap = Pixmap::new(w as u32, h as u32)?;
    let (r, g, b) = (((spec.rgb >> 16) & 0xFF) as u8, ((spec.rgb >> 8) & 0xFF) as u8, (spec.rgb & 0xFF) as u8);
    let FontEngine { font_system, swash_cache } = &mut *engine;
    {
        let pixels = fg_pixmap.pixels_mut();
        let pw = w as i32;
        let ph = h as i32;
        for run in buffer.layout_runs() {
            let align_dx = if spec.word_wrap && spec.wrap_width > 0 {
                0.0
            } else {
                match spec.align {
                    TextAlign::Left => 0.0,
                    TextAlign::Center => ((text_w as f32 - run.line_w) * 0.5).max(0.0),
                    TextAlign::Right => (text_w as f32 - run.line_w).max(0.0),
                }
            };
            for glyph in run.glyphs.iter() {
                let physical = glyph.physical((pad_left as f32 + align_dx, pad_top as f32 + run.line_y), 1.0);
                let Some(image) = swash_cache.get_image_uncached(font_system, physical.cache_key) else {
                    continue;
                };
                let gx = physical.x + image.placement.left;
                let gy = physical.y - image.placement.top;
                let gw = image.placement.width as i32;
                let gh = image.placement.height as i32;
                if gw <= 0 || gh <= 0 {
                    continue;
                }
                match image.content {
                    SwashContent::Mask => {
                        for row in 0..gh {
                            let dy = gy + row;
                            if dy < 0 || dy >= ph {
                                continue;
                            }
                            for col in 0..gw {
                                let dx = gx + col;
                                if dx < 0 || dx >= pw {
                                    continue;
                                }
                                let a = image.data[(row * gw + col) as usize];
                                if a == 0 {
                                    continue;
                                }
                                let dst = &mut pixels[(dy * pw + dx) as usize];
                                *dst = blend_over_straight(*dst, r, g, b, a);
                            }
                        }
                    }
                    SwashContent::Color => {
                        for row in 0..gh {
                            let dy = gy + row;
                            if dy < 0 || dy >= ph {
                                continue;
                            }
                            for col in 0..gw {
                                let dx = gx + col;
                                if dx < 0 || dx >= pw {
                                    continue;
                                }
                                let off = ((row * gw + col) * 4) as usize;
                                if off + 4 > image.data.len() {
                                    continue;
                                }
                                let a = image.data[off + 3];
                                if a == 0 {
                                    continue;
                                }
                                let dst = &mut pixels[(dy * pw + dx) as usize];
                                *dst = blend_over_straight(*dst, image.data[off], image.data[off + 1], image.data[off + 2], a);
                            }
                        }
                    }
                    SwashContent::SubpixelMask => {
                        for row in 0..gh {
                            let dy = gy + row;
                            if dy < 0 || dy >= ph {
                                continue;
                            }
                            for col in 0..gw {
                                let dx = gx + col;
                                if dx < 0 || dx >= pw {
                                    continue;
                                }
                                let off = ((row * gw + col) * 3) as usize;
                                if off + 3 > image.data.len() {
                                    continue;
                                }
                                let a = ((image.data[off] as u16 + image.data[off + 1] as u16 + image.data[off + 2] as u16)
                                    / 3) as u8;
                                if a == 0 {
                                    continue;
                                }
                                let dst = &mut pixels[(dy * pw + dx) as usize];
                                *dst = blend_over_straight(*dst, r, g, b, a);
                            }
                        }
                    }
                }
            }
        }
    }

    // 2. Componer sombra + contorno + texto principal.
    let mut out_pixmap = Pixmap::new(w as u32, h as u32)?;
    let fg_pixels = fg_pixmap.pixels();

    if spec.drop_shadow {
        let (sr, sg, sb) = (
            ((spec.shadow_rgb >> 16) & 0xFF) as u8,
            ((spec.shadow_rgb >> 8) & 0xFF) as u8,
            (spec.shadow_rgb & 0xFF) as u8,
        );
        let out_px = out_pixmap.pixels_mut();
        for y in 0..h {
            let sy = y as i32 - sh_y;
            if sy < 0 || sy >= h as i32 {
                continue;
            }
            for x in 0..w {
                let sx = x as i32 - sh_x;
                if sx < 0 || sx >= w as i32 {
                    continue;
                }
                let a = fg_pixels[sy as usize * w + sx as usize].alpha();
                if a > 0 {
                    let sa = ((a as u16 * 190) / 255) as u8;
                    out_px[y * w + x] = blend_over_straight(out_px[y * w + x], sr, sg, sb, sa);
                }
            }
        }
    }

    if outline_r > 0 {
        let (or, og, ob) = (
            ((spec.outline_rgb >> 16) & 0xFF) as u8,
            ((spec.outline_rgb >> 8) & 0xFF) as u8,
            (spec.outline_rgb & 0xFF) as u8,
        );
        let r2 = outline_r * outline_r;
        let out_px = out_pixmap.pixels_mut();
        for y in 0..h {
            for x in 0..w {
                let mut max_a = 0u8;
                let y0 = (y as i32 - outline_r).max(0) as usize;
                let y1 = (y as i32 + outline_r).min(h as i32 - 1) as usize;
                let x0 = (x as i32 - outline_r).max(0) as usize;
                let x1 = (x as i32 + outline_r).min(w as i32 - 1) as usize;
                for ny in y0..=y1 {
                    let dy = ny as i32 - y as i32;
                    for nx in x0..=x1 {
                        let dx = nx as i32 - x as i32;
                        if dx * dx + dy * dy <= r2 {
                            let a = fg_pixels[ny * w + nx].alpha();
                            if a > max_a {
                                max_a = a;
                                if max_a == 255 {
                                    break;
                                }
                            }
                        }
                    }
                    if max_a == 255 {
                        break;
                    }
                }
                if max_a > 0 {
                    out_px[y * w + x] = blend_over_straight(out_px[y * w + x], or, og, ob, max_a);
                }
            }
        }
    }

    out_pixmap.draw_pixmap(0, 0, fg_pixmap.as_ref(), &PixmapPaint::default(), Transform::identity(), None);

    let rgba = out_pixmap.data();
    let mut bgra = Vec::with_capacity(rgba.len());
    for px in rgba.as_chunks::<4>().0 {
        bgra.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
    }
    Bitmap::new(w, h, bgra)
}

fn paint_foreground(pixmap: &mut Pixmap, card: &CardSpec, card_h: f64) {
    for img in &card.images {
        paint_image(pixmap, img, card_h);
    }
    if !card.texts.is_empty() {
        let mut engine = FONT_ENGINE.lock().unwrap_or_else(|e| e.into_inner());
        for text in &card.texts {
            let top = card_h - text.origin.y - text.layout.height.ceil();
            paint_text(pixmap, &mut engine, &text.layout, text.origin.x, top);
        }
    }
}

fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, radius: f32) -> Option<Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let r = radius.clamp(0.0, (w.min(h)) * 0.5);
    let mut pb = PathBuilder::new();
    if r <= 0.01 {
        pb.push_rect(tiny_skia::Rect::from_xywh(x, y, w, h)?);
        return pb.finish();
    }
    // Aproximación cúbica estándar de cuarto de círculo: k = 4/3 * (sqrt(2) - 1) ≈ 0.55228475.
    let k = r * 0.552_284_8;
    let right = x + w;
    let bottom = y + h;
    pb.move_to(x + r, y);
    pb.line_to(right - r, y);
    pb.cubic_to(right - r + k, y, right, y + r - k, right, y + r);
    pb.line_to(right, bottom - r);
    pb.cubic_to(right, bottom - r + k, right - r + k, bottom, right - r, bottom);
    pb.line_to(x + r, bottom);
    pb.cubic_to(x + r - k, bottom, x, bottom - r + k, x, bottom - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

fn paint_rounded_rect(pixmap: &mut Pixmap, fill: &FillSpec, card_h: f64) {
    let alpha = fill.alpha.clamp(0.0, 1.0) as f32;
    if alpha <= 0.0 || fill.rect.w <= 0.0 || fill.rect.h <= 0.0 {
        return;
    }
    let y_tl = (card_h - fill.rect.y - fill.rect.h) as f32;
    let Some(path) = rounded_rect_path(fill.rect.x as f32, y_tl, fill.rect.w as f32, fill.rect.h as f32, fill.radius as f32) else {
        return;
    };
    let r = ((fill.rgb >> 16) & 0xFF) as f32 / 255.0;
    let g = ((fill.rgb >> 8) & 0xFF) as f32 / 255.0;
    let b = (fill.rgb & 0xFF) as f32 / 255.0;
    let mut paint = Paint { anti_alias: true, ..Paint::default() };
    paint.set_color(Color::from_rgba(r, g, b, alpha).unwrap_or(Color::TRANSPARENT));
    pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
}

fn paint_image(pixmap: &mut Pixmap, img: &ImageDraw, card_h: f64) {
    if img.rect.w <= 0.0 || img.rect.h <= 0.0 || img.image.width == 0 || img.image.height == 0 {
        return;
    }
    let (sw, sh) = (img.image.width as u32, img.image.height as u32);
    let Some(mut src) = Pixmap::new(sw, sh) else { return };
    for (dst_px, src_px) in src.data_mut().as_chunks_mut::<4>().0.iter_mut().zip(img.image.data.as_chunks::<4>().0) {
        // BGRA premultiplicado -> RGBA premultiplicado.
        dst_px[0] = src_px[2];
        dst_px[1] = src_px[1];
        dst_px[2] = src_px[0];
        dst_px[3] = src_px[3];
    }
    let y_tl = (card_h - img.rect.y - img.rect.h) as f32;
    let x_tl = img.rect.x as f32;
    let sx = img.rect.w as f32 / sw as f32;
    let sy = img.rect.h as f32 / sh as f32;
    let transform = Transform::from_row(sx, 0.0, 0.0, sy, x_tl, y_tl);
    let paint = PixmapPaint { quality: FilterQuality::Bilinear, ..PixmapPaint::default() };

    let mask = if img.radius > 0.0 {
        let mut mask = Mask::new(pixmap.width(), pixmap.height());
        if let (Some(m), Some(path)) = (
            mask.as_mut(),
            rounded_rect_path(x_tl, y_tl, img.rect.w as f32, img.rect.h as f32, img.radius as f32),
        ) {
            m.fill_path(&path, FillRule::Winding, true, Transform::identity());
        }
        mask
    } else {
        None
    };
    pixmap.draw_pixmap(0, 0, src.as_ref(), &paint, transform, mask.as_ref());
}

fn paint_text(pixmap: &mut Pixmap, engine: &mut FontEngine, layout: &TextLayout, x_tl: f64, y_tl: f64) {
    let rgb = [((layout.rgb >> 16) & 0xFF) as u8, ((layout.rgb >> 8) & 0xFF) as u8, (layout.rgb & 0xFF) as u8];
    if let Some(cell) = layout.digit_cell {
        let lh = line_metrics(layout.spec.size).line_height as f64;
        for (line_idx, line) in layout.text.split('\n').enumerate() {
            let mut x = x_tl;
            let y = y_tl + (line_idx as f64) * lh;
            let mut chunk = String::new();
            for ch in line.chars() {
                if ch.is_ascii_digit() {
                    if !chunk.is_empty() {
                        let buf = shape_buffer(&mut engine.font_system, &chunk, layout.spec);
                        let w = measure_buffer_raw(&buf, lh).0;
                        paint_buffer(pixmap, engine, &buf, (x, y), rgb);
                        x += w;
                        chunk.clear();
                    }
                    let mut utf8 = [0u8; 4];
                    let s = ch.encode_utf8(&mut utf8);
                    let buf = shape_buffer(&mut engine.font_system, s, layout.spec);
                    let dw = measure_buffer_raw(&buf, lh).0;
                    let pad = ((cell - dw) * 0.5).max(0.0);
                    paint_buffer(pixmap, engine, &buf, (x + pad, y), rgb);
                    x += cell;
                } else {
                    chunk.push(ch);
                }
            }
            if !chunk.is_empty() {
                let buf = shape_buffer(&mut engine.font_system, &chunk, layout.spec);
                paint_buffer(pixmap, engine, &buf, (x, y), rgb);
            }
        }
        return;
    }
    let buffer = shape_buffer(&mut engine.font_system, &layout.text, layout.spec);
    paint_buffer(pixmap, engine, &buffer, (x_tl, y_tl), rgb);
}

fn paint_buffer(
    pixmap: &mut Pixmap,
    engine: &mut FontEngine,
    buffer: &Buffer,
    (origin_x, origin_y): (f64, f64),
    [r, g, b]: [u8; 3],
) {
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let pixels = pixmap.pixels_mut();
    for run in buffer.layout_runs() {
        for glyph in run.glyphs.iter() {
            let physical = glyph.physical((origin_x as f32, (origin_y as f32) + run.line_y), 1.0);
            let Some(image) = engine.swash_cache.get_image(&mut engine.font_system, physical.cache_key) else {
                continue;
            };
            let gx = physical.x + image.placement.left;
            let gy = physical.y - image.placement.top;
            let gw = image.placement.width as i32;
            let gh = image.placement.height as i32;
            if gw <= 0 || gh <= 0 {
                continue;
            }
            match image.content {
                SwashContent::Mask => {
                    for row in 0..gh {
                        let dy = gy + row;
                        if dy < 0 || dy >= ph {
                            continue;
                        }
                        for col in 0..gw {
                            let dx = gx + col;
                            if dx < 0 || dx >= pw {
                                continue;
                            }
                            let a = image.data[(row * gw + col) as usize];
                            if a == 0 {
                                continue;
                            }
                            let dst = &mut pixels[(dy * pw + dx) as usize];
                            *dst = blend_over_straight(*dst, r, g, b, a);
                        }
                    }
                }
                SwashContent::Color => {
                    for row in 0..gh {
                        let dy = gy + row;
                        if dy < 0 || dy >= ph {
                            continue;
                        }
                        for col in 0..gw {
                            let dx = gx + col;
                            if dx < 0 || dx >= pw {
                                continue;
                            }
                            let off = ((row * gw + col) * 4) as usize;
                            if off + 4 > image.data.len() {
                                continue;
                            }
                            let a = image.data[off + 3];
                            if a == 0 {
                                continue;
                            }
                            let dst = &mut pixels[(dy * pw + dx) as usize];
                            *dst = blend_over_straight(*dst, image.data[off], image.data[off + 1], image.data[off + 2], a);
                        }
                    }
                }
                SwashContent::SubpixelMask => {
                    for row in 0..gh {
                        let dy = gy + row;
                        if dy < 0 || dy >= ph {
                            continue;
                        }
                        for col in 0..gw {
                            let dx = gx + col;
                            if dx < 0 || dx >= pw {
                                continue;
                            }
                            let off = ((row * gw + col) * 3) as usize;
                            if off + 3 > image.data.len() {
                                continue;
                            }
                            let a = ((image.data[off] as u16 + image.data[off + 1] as u16 + image.data[off + 2] as u16)
                                / 3) as u8;
                            if a == 0 {
                                continue;
                            }
                            let dst = &mut pixels[(dy * pw + dx) as usize];
                            *dst = blend_over_straight(*dst, r, g, b, a);
                        }
                    }
                }
            }
        }
    }
}

/// Compone un píxel sRGB no-premultiplicado `(sr, sg, sb, sa)` sobre `dst` premultiplicado.
#[inline]
fn blend_over_straight(dst: PremultipliedColorU8, sr: u8, sg: u8, sb: u8, sa: u8) -> PremultipliedColorU8 {
    let sa16 = sa as u16;
    let inv = 255 - sa16;
    let sp_r = (sr as u16 * sa16 + 127) / 255;
    let sp_g = (sg as u16 * sa16 + 127) / 255;
    let sp_b = (sb as u16 * sa16 + 127) / 255;
    let out_r = (sp_r + (dst.red() as u16 * inv + 127) / 255).min(255) as u8;
    let out_g = (sp_g + (dst.green() as u16 * inv + 127) / 255).min(255) as u8;
    let out_b = (sp_b + (dst.blue() as u16 * inv + 127) / 255).min(255) as u8;
    let out_a = (sa16 + (dst.alpha() as u16 * inv + 127) / 255).min(255) as u8;
    PremultipliedColorU8::from_rgba(out_r.min(out_a), out_g.min(out_a), out_b.min(out_a), out_a)
        .unwrap_or(PremultipliedColorU8::TRANSPARENT)
}

/// Desenfoque separable rápido del canal alfa de `fg` para proyectar sombra negra suave.
fn composite_drop_shadow(dst: &mut Pixmap, fg: &Pixmap, blur: f64) {
    let w = fg.width() as usize;
    let h = fg.height() as usize;
    let radius = (blur * 0.5).round().clamp(1.0, 24.0) as usize;
    let dy = (blur * 0.25).round() as isize;
    let mut alpha: Vec<u8> = fg.pixels().iter().map(|p| p.alpha()).collect();
    let mut tmp = vec![0u8; w * h];
    box_blur_h(&alpha, &mut tmp, w, h, radius);
    box_blur_v(&tmp, &mut alpha, w, h, radius);

    let dst_pixels = dst.pixels_mut();
    for y in 0..h {
        let sy = y as isize - dy;
        if sy < 0 || sy >= h as isize {
            continue;
        }
        let src_row = (sy as usize) * w;
        let dst_row = y * w;
        for x in 0..w {
            let a = ((alpha[src_row + x] as u16 * 230 + 127) / 255) as u8;
            if a == 0 {
                continue;
            }
            dst_pixels[dst_row + x] = blend_over_straight(dst_pixels[dst_row + x], 0, 0, 0, a);
        }
    }
}

fn box_blur_h(src: &[u8], dst: &mut [u8], w: usize, h: usize, r: usize) {
    let window = (r * 2 + 1) as u32;
    for y in 0..h {
        let row = y * w;
        let mut sum = 0u32;
        for dx in 0..=r {
            sum += src[row + dx.min(w - 1)] as u32;
        }
        sum += src[row] as u32 * r as u32;
        for x in 0..w {
            dst[row + x] = (sum / window) as u8;
            let add_x = (x + r + 1).min(w - 1);
            let sub_x = x.saturating_sub(r);
            sum = sum + src[row + add_x] as u32 - src[row + sub_x] as u32;
        }
    }
}

fn box_blur_v(src: &[u8], dst: &mut [u8], w: usize, h: usize, r: usize) {
    let window = (r * 2 + 1) as u32;
    for x in 0..w {
        let mut sum = 0u32;
        for dy in 0..=r {
            sum += src[dy.min(h - 1) * w + x] as u32;
        }
        sum += src[x] as u32 * r as u32;
        for y in 0..h {
            dst[y * w + x] = (sum / window) as u8;
            let add_y = (y + r + 1).min(h - 1);
            let sub_y = y.saturating_sub(r);
            sum = sum + src[add_y * w + x] as u32 - src[sub_y * w + x] as u32;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::raster::FontWeight;

    fn has_visible_pixels(bitmap: &Bitmap) -> bool {
        bitmap.data().as_chunks::<4>().0.iter().any(|px| px[3] > 0)
    }

    #[test]
    fn text_layout_and_card_produce_non_empty_bgra() {
        let spec = FontSpec::new(42.0, FontWeight::Bold, FontDesign::System);
        let layout = TextLayout::measure("Hola Streamo", spec, 0xFFFFFF).expect("layout");
        assert!(layout.width() > 20.0 && layout.height() > 20.0);

        let card = CardSpec {
            size: (layout.width().ceil() + 32.0, layout.height().ceil() + 24.0),
            fills: vec![FillSpec {
                rect: Rect::new(0.0, 0.0, layout.width().ceil() + 32.0, layout.height().ceil() + 24.0),
                rgb: 0x18181B,
                alpha: 0.92,
                radius: 12.0,
            }],
            images: Vec::new(),
            texts: vec![TextDraw { layout, origin: Point::new(16.0, 12.0) }],
            shadow: 4.0,
        };
        let bitmap = rasterize_card(&card).expect("bitmap");
        assert!(has_visible_pixels(&bitmap));

        let mut pool = None;
        let frame = bitmap.to_frame_buffer(&mut pool).expect("frame");
        assert_eq!(frame.pixel_format(), Some(PixelFormat::Bgra8));
        assert_eq!((frame.width(), frame.height()), (bitmap.width(), bitmap.height()));
    }

    #[test]
    fn tabular_digits_have_uniform_width() {
        for design in [FontDesign::System, FontDesign::Mono, FontDesign::Rounded, FontDesign::Serif] {
            let spec = FontSpec::new(64.0, FontWeight::Bold, design).with_tabular_digits();
            let ones = TextLayout::measure("11:11", spec, 0xFFFFFF).expect("ones");
            let eights = TextLayout::measure("88:88", spec, 0xFFFFFF).expect("eights");
            assert!(
                (ones.width() - eights.width()).abs() < 1.0,
                "{design:?}: 11:11 ({}) != 88:88 ({})",
                ones.width(),
                eights.width()
            );
        }
    }

    #[test]
    fn emoji_text_rasterizes_without_panic() {
        let spec = FontSpec::new(32.0, FontWeight::Medium, FontDesign::System);
        let layout = TextLayout::measure("⭐ ¡Hola! 🔥 🎁", spec, 0xFFFFFF).expect("emoji layout");
        let card = CardSpec {
            size: (layout.width().ceil() + 8.0, layout.height().ceil() + 8.0),
            fills: Vec::new(),
            images: Vec::new(),
            texts: vec![TextDraw { layout, origin: Point::new(4.0, 4.0) }],
            shadow: 0.0,
        };
        let bitmap = rasterize_card(&card).expect("emoji bitmap");
        assert!(bitmap.width() > 0 && bitmap.height() > 0);
    }

    #[test]
    fn rich_text_with_outline_shadow_and_wrap_rasterizes() {
        let spec = RichTextSpec {
            text: "Streamo FreeType 2 rich text test".into(),
            font_family: None,
            size: 36.0,
            rgb: 0xFFFFFF,
            bold: true,
            italic: true,
            align: TextAlign::Center,
            word_wrap: true,
            wrap_width: 240,
            outline: true,
            outline_size: 3.0,
            outline_rgb: 0x000000,
            drop_shadow: true,
            shadow_offset_x: 4.0,
            shadow_offset_y: 4.0,
            shadow_rgb: 0x111111,
        };
        let bmp = rasterize_rich_text(&spec).expect("rich text bitmap");
        assert!(bmp.width() >= 240 && bmp.height() > 36);
        let _ = list_system_fonts();
    }
}
