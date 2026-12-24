//! Reproductor de presentaciones de imágenes (`SourceKind::ImageSlideShow`).
//!
//! Expande archivos y carpetas (`.png`, `.jpg`, `.jpeg`, `.webp`, `.gif`, `.bmp`),
//! soporta transiciones (`Cut`, `Fade`, `Slide`, `Swipe`), duración por diapositiva,
//! bucle, orden aleatorio, comportamiento de visibilidad y controles manuales.

use super::capture::FrameSlot;
use crate::config::{SlideShowConfig, SlideTransition, SlideVisibilityBehavior};
use platform::frame::{ColorMatrix, FrameBuffer, FrameBufferPool, PixelFormat};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI8, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const SUPPORTED_EXTS: &[&str] = &["png", "jpg", "jpeg", "webp", "gif", "bmp"];

/// Expande rutas de archivos y carpetas en una lista ordenada de imágenes válidas.
pub fn expand_slideshow_paths(paths: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for raw in paths {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let p = Path::new(trimmed);
        if p.is_file() {
            if is_supported_image(p) {
                out.push(trimmed.to_string());
            }
        } else if p.is_dir()
            && let Ok(entries) = std::fs::read_dir(p)
        {
            let mut dir_files: Vec<String> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|child| child.is_file() && is_supported_image(child))
                .map(|child| child.to_string_lossy().to_string())
                .collect();
            dir_files.sort();
            out.extend(dir_files);
        }
    }
    out
}

fn is_supported_image(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| SUPPORTED_EXTS.iter().any(|s| ext.eq_ignore_ascii_case(s)))
}

/// Controles en caliente de una presentación de imágenes.
pub struct SlideShowControl {
    paused: AtomicBool,
    /// +1 siguiente, -1 anterior, 2 reiniciar.
    command: AtomicI8,
    pub current_index: AtomicUsize,
    pub total_slides: AtomicUsize,
}

impl Default for SlideShowControl {
    fn default() -> Self {
        Self {
            paused: AtomicBool::new(false),
            command: AtomicI8::new(0),
            current_index: AtomicUsize::new(0),
            total_slides: AtomicUsize::new(0),
        }
    }
}

impl SlideShowControl {
    pub fn next(&self) {
        self.command.store(1, Ordering::Release);
    }
    pub fn prev(&self) {
        self.command.store(-1, Ordering::Release);
    }
    pub fn restart(&self) {
        self.command.store(2, Ordering::Release);
    }
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
    }
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }
}

/// Reproductor de presentación de imágenes en hilo dedicado; al soltarlo se detiene.
pub struct SlideShowPlayer {
    cancelled: Arc<AtomicBool>,
    _control: Arc<SlideShowControl>,
}

impl SlideShowPlayer {
    pub fn start(
        config: SlideShowConfig,
        slot: Arc<FrameSlot>,
        control: Arc<SlideShowControl>,
        visible: Arc<AtomicBool>,
    ) -> Self {
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        let ctl = control.clone();
        let spawned = std::thread::Builder::new()
            .name("streamo-slideshow".into())
            .spawn(move || run_slideshow(config, &slot, &ctl, &stop, &visible));
        if let Err(e) = spawned {
            log::warn!("No se pudo iniciar el hilo de presentación de imágenes: {e}");
        }
        Self { cancelled, _control: control }
    }
}

impl Drop for SlideShowPlayer {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

#[derive(Clone)]
struct DecodedSlide {
    width: usize,
    height: usize,
    bgra: Vec<u8>,
}

#[cfg(not(target_os = "macos"))]
fn load_slide(path: &str) -> Option<DecodedSlide> {
    let img = platform::text::load_image_file(path)?;
    Some(DecodedSlide { width: img.width(), height: img.height(), bgra: img.data().to_vec() })
}

#[cfg(target_os = "macos")]
fn load_slide(path: &str) -> Option<DecodedSlide> {
    let bytes = std::fs::read(path).ok()?;
    let img = platform::text::decode_image(&bytes)?;
    let bmp = platform::cg::Bitmap::from_image(&img)?;
    let (width, height) = (bmp.width(), bmp.height());
    Some(DecodedSlide { width, height, bgra: bmp.into_data() })
}

fn slide_to_frame(slide: &DecodedSlide, pool: &mut Option<FrameBufferPool>) -> Option<FrameBuffer> {
    let (w, h) = (slide.width as u32, slide.height as u32);
    if pool.as_ref().is_none_or(|p| p.width() != w || p.height() != h) {
        *pool = FrameBufferPool::new(w, h, PixelFormat::Bgra8, ColorMatrix::Bt709Video);
    }
    let mut frame = pool.as_ref()?.next_mut()?;
    {
        let mut lock = frame.lock()?;
        let mut plane = lock.plane_mut(0)?;
        let row_bytes = slide.width * 4;
        for y in 0..slide.height {
            let src = &slide.bgra[y * row_bytes..(y + 1) * row_bytes];
            plane.row_mut(y, row_bytes).copy_from_slice(src);
        }
    }
    Some(frame.into_shared())
}

fn sample_scaled(slide: &DecodedSlide, x: usize, y: usize, out_w: usize, out_h: usize) -> [u8; 4] {
    let sx = (x * slide.width / out_w.max(1)).min(slide.width.saturating_sub(1));
    let sy = (y * slide.height / out_h.max(1)).min(slide.height.saturating_sub(1));
    let off = (sy * slide.width + sx) * 4;
    [slide.bgra[off], slide.bgra[off + 1], slide.bgra[off + 2], slide.bgra[off + 3]]
}

fn blend_slides(
    from: &DecodedSlide,
    to: &DecodedSlide,
    transition: SlideTransition,
    t: f32,
    pool: &mut Option<FrameBufferPool>,
) -> Option<FrameBuffer> {
    let w = from.width.max(to.width).min(3840);
    let h = from.height.max(to.height).min(2160);
    if w == 0 || h == 0 {
        return None;
    }
    let (w32, h32) = (w as u32, h as u32);
    if pool.as_ref().is_none_or(|p| p.width() != w32 || p.height() != h32) {
        *pool = FrameBufferPool::new(w32, h32, PixelFormat::Bgra8, ColorMatrix::Bt709Video);
    }
    let mut frame = pool.as_ref()?.next_mut()?;
    let t = t.clamp(0.0, 1.0);
    let split_x = ((1.0 - t) * w as f32).round() as usize;
    let alpha_to = (t * 255.0).round() as u16;
    let alpha_from = 255u16.saturating_sub(alpha_to);

    {
        let mut lock = frame.lock()?;
        let mut plane = lock.plane_mut(0)?;
        let row_bytes = w * 4;
        for y in 0..h {
            let dst = plane.row_mut(y, row_bytes);
            for x in 0..w {
                let px = match transition {
                    SlideTransition::Cut => sample_scaled(to, x, y, w, h),
                    SlideTransition::Fade => {
                        let a = sample_scaled(from, x, y, w, h);
                        let b = sample_scaled(to, x, y, w, h);
                        [
                            ((a[0] as u16 * alpha_from + b[0] as u16 * alpha_to) / 255) as u8,
                            ((a[1] as u16 * alpha_from + b[1] as u16 * alpha_to) / 255) as u8,
                            ((a[2] as u16 * alpha_from + b[2] as u16 * alpha_to) / 255) as u8,
                            ((a[3] as u16 * alpha_from + b[3] as u16 * alpha_to) / 255) as u8,
                        ]
                    }
                    SlideTransition::Swipe => {
                        if x >= split_x {
                            sample_scaled(to, x, y, w, h)
                        } else {
                            sample_scaled(from, x, y, w, h)
                        }
                    }
                    SlideTransition::Slide => {
                        if x >= split_x {
                            sample_scaled(to, x - split_x, y, w, h)
                        } else {
                            sample_scaled(from, x + (w - split_x), y, w, h)
                        }
                    }
                };
                let off = x * 4;
                dst[off..off + 4].copy_from_slice(&px);
            }
        }
    }
    Some(frame.into_shared())
}

fn shuffle_order(len: usize, seed: u64) -> Vec<usize> {
    let mut order: Vec<usize> = (0..len).collect();
    let mut s = seed.max(1);
    for i in (1..len).rev() {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        let j = (s as usize) % (i + 1);
        order.swap(i, j);
    }
    order
}

fn run_slideshow(
    config: SlideShowConfig,
    slot: &FrameSlot,
    control: &SlideShowControl,
    cancelled: &AtomicBool,
    visible: &AtomicBool,
) {
    let files = expand_slideshow_paths(&config.paths);
    control.total_slides.store(files.len(), Ordering::Release);
    if files.is_empty() {
        return;
    }

    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(42, |d| d.as_nanos() as u64);
    let mut order: Vec<usize> = if config.randomize {
        shuffle_order(files.len(), seed)
    } else {
        (0..files.len()).collect()
    };

    let mut pos = 0usize;
    let mut pool: Option<FrameBufferPool> = None;
    let mut current_slide = load_slide(&files[order[pos]]);
    if let Some(slide) = &current_slide
        && let Some(frame) = slide_to_frame(slide, &mut pool)
    {
        slot.publish(crate::engine::sys::into_pixel_buffer(frame));
    }
    control.current_index.store(pos, Ordering::Release);

    let hold_dur = Duration::from_millis(config.slide_duration_ms.max(500) as u64);
    let trans_dur = Duration::from_millis(config.transition_ms.clamp(0, 5000) as u64);
    let mut elapsed = Duration::ZERO;
    let mut last_tick = Instant::now();
    let mut was_visible = visible.load(Ordering::Relaxed);

    while !cancelled.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(33));
        let now = Instant::now();
        let dt = now.saturating_duration_since(last_tick);
        last_tick = now;

        let is_vis = visible.load(Ordering::Relaxed);
        if !is_vis && config.visibility_behavior != SlideVisibilityBehavior::AlwaysPlay {
            if was_visible && config.visibility_behavior == SlideVisibilityBehavior::StopRestart {
                pos = 0;
                elapsed = Duration::ZERO;
                control.current_index.store(0, Ordering::Release);
                current_slide = load_slide(&files[order[pos]]);
                if let Some(slide) = &current_slide
                    && let Some(frame) = slide_to_frame(slide, &mut pool)
                {
                    slot.publish(crate::engine::sys::into_pixel_buffer(frame));
                }
            }
            was_visible = false;
            continue;
        }
        was_visible = is_vis;

        let cmd = control.command.swap(0, Ordering::AcqRel);
        let mut target_pos: Option<usize> = None;
        if cmd == 2 {
            pos = 0;
            elapsed = Duration::ZERO;
            target_pos = Some(0);
        } else if cmd == 1 {
            target_pos = Some((pos + 1) % order.len());
        } else if cmd == -1 {
            target_pos = Some(if pos == 0 { order.len() - 1 } else { pos - 1 });
        } else if !control.is_paused() && files.len() > 1 {
            elapsed += dt;
            if elapsed >= hold_dur {
                if pos + 1 < order.len() {
                    target_pos = Some(pos + 1);
                } else if config.looping {
                    if config.randomize {
                        order = shuffle_order(files.len(), seed.wrapping_add(now.elapsed().as_nanos() as u64));
                    }
                    target_pos = Some(0);
                }
            }
        }

        if let Some(next_pos) = target_pos {
            elapsed = Duration::ZERO;
            pos = next_pos;
            control.current_index.store(pos, Ordering::Release);
            let next_slide = load_slide(&files[order[pos]]);
            if let (Some(from), Some(to)) = (&current_slide, &next_slide)
                && config.transition != SlideTransition::Cut
                && !trans_dur.is_zero()
            {
                let start = Instant::now();
                while !cancelled.load(Ordering::Relaxed) {
                    let t = (start.elapsed().as_secs_f32() / trans_dur.as_secs_f32()).clamp(0.0, 1.0);
                    if let Some(frame) = blend_slides(from, to, config.transition, t, &mut pool) {
                        slot.publish(crate::engine::sys::into_pixel_buffer(frame));
                    }
                    if t >= 1.0 {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(33));
                }
            } else if let Some(to) = &next_slide
                && let Some(frame) = slide_to_frame(to, &mut pool)
            {
                slot.publish(crate::engine::sys::into_pixel_buffer(frame));
            }
            current_slide = next_slide;
            last_tick = Instant::now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expand_paths_discovers_images_in_directory() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("b.png"), b"").unwrap();
        std::fs::write(dir.path().join("a.JPG"), b"").unwrap();
        std::fs::write(dir.path().join("notes.txt"), b"").unwrap();
        let found = expand_slideshow_paths(&[dir.path().to_string_lossy().to_string()]);
        assert_eq!(found.len(), 2);
        assert!(found[0].ends_with("a.JPG"));
        assert!(found[1].ends_with("b.png"));
    }

    #[test]
    fn shuffle_order_is_a_valid_permutation() {
        let mut o = shuffle_order(10, 12345);
        o.sort();
        assert_eq!(o, (0..10).collect::<Vec<_>>());
    }
}
