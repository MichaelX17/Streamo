//! Compositor de escenas en GPU (Metal en macOS, `wgpu` + WGSL en Linux y Windows).
//!
//! Este módulo concentra los tipos de capas, formato, uniformes y el trait
//! [`CompositorBackend`] compartidos por todos los sistemas operativos:
//! - En **macOS**, delega en `metal::MetalBackend` (IOSurfaces + CoreText/CoreImage).
//! - En **Linux y Windows**, usa `wgpu_backend::WgpuBackend` (Vulkan / DX12 / respaldo software),
//!   produciendo `NV12` BT.709 rango vídeo para programa y `BGRA8` para `gpui::RenderImage`.

use super::core;
#[cfg(target_os = "macos")]
mod metal;
#[cfg(not(target_os = "macos"))]
mod overlays;
#[cfg(not(target_os = "macos"))]
mod wgpu_backend;

use super::sys::PixelBuffer;
use std::sync::atomic::{AtomicBool, AtomicU64};

// Sólo para --selftest --measure-metal. Tiempo de ejecución de los comandos
// del compositor (sumado entre lienzos).
pub(crate) static MEASURE_METAL: AtomicBool = AtomicBool::new(false);
pub(crate) static METAL_NS: AtomicU64 = AtomicU64::new(0);
pub(crate) static SCALED_PREVIEWS: AtomicU64 = AtomicU64::new(0);

#[cfg(target_os = "macos")]
type ActiveBackend = metal::MetalBackend;
#[cfg(not(target_os = "macos"))]
type ActiveBackend = wgpu_backend::WgpuBackend;

/// Recursos gráficos compartibles entre lienzos (horizontal y vertical).
#[cfg(target_os = "macos")]
pub use metal::MetalResources;
/// Recursos gráficos compartibles entre lienzos (horizontal y vertical).
#[cfg(not(target_os = "macos"))]
pub use wgpu_backend::WgpuResources as MetalResources;

/// Envío GPU en vuelo pendiente de completarse.
#[cfg(target_os = "macos")]
pub use metal::PendingRender;
/// Envío GPU en vuelo pendiente de completarse.
#[cfg(not(target_os = "macos"))]
pub use wgpu_backend::WgpuPendingRender as PendingRender;

/// Interfaz común de los backends de composición GPU (Metal y `wgpu`).
pub(crate) trait CompositorBackend: Sized {
    /// Recursos compartibles entre lienzos (dispositivo, cola, pipelines).
    type Resources: Clone;
    /// Superficie o planos GPU ya renderizados para encadenar transiciones o preview.
    type Rendered: Clone;
    /// Textura GPU cacheada de una imagen rasterizada.
    type RasterTexture;
    /// Envío GPU en vuelo pendiente de completarse.
    type Pending;

    /// Prepara dispositivo, cola y pipelines de shaders.
    #[allow(dead_code)]
    fn prepare() -> Option<Self::Resources>;
    /// Crea un backend para un lienzo reutilizando `resources`.
    fn new(resources: Self::Resources) -> Self;
    /// Renderizador activo para diagnósticos de la interfaz.
    fn renderer(&self) -> super::gpu::Renderer;
    /// Actualiza la resolución del lienzo (invalida el pool de salida si cambió).
    fn set_canvas(&mut self, width: u32, height: u32);
    /// Libera pools y texturas temporales cuando un lienzo queda inactivo.
    fn release_unused_pools(&mut self, program: bool, preview: bool);
    /// Libera buffers sobrantes tras terminar una transición.
    fn finish_transition(&self);
    /// Comparte cachés internas con otro lienzo del mismo hilo.
    fn share_with(&mut self, other: &Self);
    /// Encola la composición de `layers` hacia `target` (con preview opcional).
    fn submit_frame(
        &mut self,
        layers: &[Layer],
        target: Target,
        preview_size: Option<(u32, u32)>,
    ) -> Option<Self::Pending>;
    /// Encola una transición entre `first` y `second` (o fundido a negro si `second` es `None`).
    fn submit_transition(
        &mut self,
        first: &[Layer],
        second: Option<&[Layer]>,
        effect: &TransitionEffect,
        target: Target,
        preview_size: Option<(u32, u32)>,
    ) -> Option<Self::Pending>;
    /// Espera a que termine un envío GPU y devuelve `(salida, preview_opcional)`.
    fn complete_render(&mut self, pending: Self::Pending) -> Option<(PixelBuffer, Option<PixelBuffer>)>;
}

#[repr(C)]
#[derive(Clone, Copy)]
#[cfg_attr(not(target_os = "macos"), derive(bytemuck::Pod, bytemuck::Zeroable))]
pub(super) struct Uniforms {
    pub(super) rect: [f32; 4],
    pub(super) color: [f32; 4],
    pub(super) decode: [f32; 4],
    pub(super) region: [f32; 4],
    pub(super) modes: [i32; 4],
    pub(super) shape: [f32; 4],
    pub(super) quad: [f32; 4],
    pub(super) border: [f32; 4],
    pub(super) fx: [i32; 4],
}

impl Uniforms {
    pub(super) fn set_nv12(&mut self, bt601: bool, video_range: bool, p3: bool) {
        self.modes[0] = 2;
        self.modes[1] = i32::from(!bt601) | (i32::from(p3) << 1);
        if video_range {
            self.decode[0] = 16.0 / 255.0;
            self.decode[1] = 255.0 / 219.0;
            self.decode[2] = 255.0 / 224.0;
        }
    }
}

#[derive(Clone)]
#[allow(clippy::large_enum_variant)]
pub(in crate::engine::compositor) enum LayerContent {
    Color(u32),
    Frame(LayerFrame),
    /// Planos/textura recién renderizados en el mismo comando GPU.
    Rendered(<ActiveBackend as CompositorBackend>::Rendered, Format),
}

#[derive(Clone)]
pub(in crate::engine::compositor) enum LayerFrame {
    Live(PixelBuffer, #[allow(dead_code)] Option<u64>),
    #[allow(dead_code)]
    Raster(std::rc::Rc<Raster>),
}

impl LayerFrame {
    pub(in crate::engine::compositor) fn buffer(&self) -> &PixelBuffer {
        match self {
            Self::Live(frame, _) => frame,
            Self::Raster(image) => &image.buffer,
        }
    }
}

/// Una textura GPU por imagen visible, compartida entre los dos lienzos.
/// Vive exactamente lo que la imagen rasterizada, nunca retiene una captura.
pub(in crate::engine::compositor) struct Raster {
    pub(in crate::engine::compositor) buffer: PixelBuffer,
    pub(in crate::engine::compositor) texture: std::cell::OnceCell<<ActiveBackend as CompositorBackend>::RasterTexture>,
}

/// Frame de una fuente y, si se le quita el fondo, la máscara de la persona.
pub struct SourceFrame {
    pub stamp: u64,
    pub frame: PixelBuffer,
    pub person: Option<PixelBuffer>,
}

/// Forma a la que se recorta una capa (px de lienzo).
#[derive(Clone, Copy)]
pub(super) struct Shape {
    pub(super) w: f32,
    pub(super) h: f32,
    pub(super) radius: f32,
    pub(super) border: f32,
    pub(super) border_rgb: u32,
}

/// Efecto de transición ya evaluado para el instante actual del compositor.
#[derive(Clone, Debug)]
pub enum TransitionEffect {
    Fade { opacity: f32 },
    Slide { direction: crate::config::TransitionDirection, progress: f32 },
    Swipe { direction: crate::config::TransitionDirection, progress: f32 },
    LumaWipe { progress: f32, softness: f32, mask: Option<PixelBuffer> },
    Stinger { progress: f32, cut_point: f32 },
}

/// Construye las 1–2 capas de mezcla final para cualquier [`TransitionEffect`] (compartido por wgpu y Metal).
pub(in crate::engine::compositor) fn build_transition_layers(
    first_content: LayerContent,
    second_content: Option<LayerContent>,
    canvas: (u32, u32),
    effect: &TransitionEffect,
) -> arrayvec::ArrayVec<Layer, 2> {
    use crate::config::TransitionDirection;
    let mut layers = arrayvec::ArrayVec::<Layer, 2>::new();
    let (cw, ch) = (canvas.0.max(1) as f32, canvas.1.max(1) as f32);
    let full = |content: LayerContent, x: f32, y: f32, w: f32, h: f32, opacity: f32, region: [f32; 4], fx: LayerFx| Layer {
        content,
        x,
        y,
        w,
        h,
        opacity,
        region,
        fx,
    };

    match effect {
        TransitionEffect::Fade { opacity } => {
            let first_opacity = if second_content.is_some() { 1.0 } else { *opacity };
            layers.push(full(first_content, 0.0, 0.0, cw, ch, first_opacity, FULL_REGION, LayerFx::default()));
            if let Some(second) = second_content {
                layers.push(full(second, 0.0, 0.0, cw, ch, *opacity, FULL_REGION, LayerFx::default()));
            }
        }
        TransitionEffect::Slide { direction, progress } => {
            let p = progress.clamp(0.0, 1.0);
            let ((x1, y1), (x2, y2)) = match direction {
                TransitionDirection::Left => ((-p * cw, 0.0), ((1.0 - p) * cw, 0.0)),
                TransitionDirection::Right => ((p * cw, 0.0), ((p - 1.0) * cw, 0.0)),
                TransitionDirection::Up => ((0.0, -p * ch), (0.0, (1.0 - p) * ch)),
                TransitionDirection::Down => ((0.0, p * ch), (0.0, (p - 1.0) * ch)),
            };
            layers.push(full(first_content, x1, y1, cw, ch, 1.0, FULL_REGION, LayerFx::default()));
            if let Some(second) = second_content {
                layers.push(full(second, x2, y2, cw, ch, 1.0, FULL_REGION, LayerFx::default()));
            }
        }
        TransitionEffect::Swipe { direction, progress } => {
            let p = progress.clamp(0.0, 1.0);
            layers.push(full(first_content, 0.0, 0.0, cw, ch, 1.0, FULL_REGION, LayerFx::default()));
            if let Some(second) = second_content
                && p > 0.0001
            {
                let (x, y, w, h, region) = match direction {
                    TransitionDirection::Left => ((1.0 - p) * cw, 0.0, p * cw, ch, [1.0 - p, 0.0, 1.0, 1.0]),
                    TransitionDirection::Right => (0.0, 0.0, p * cw, ch, [0.0, 0.0, p, 1.0]),
                    TransitionDirection::Up => (0.0, (1.0 - p) * ch, cw, p * ch, [0.0, 1.0 - p, 1.0, 1.0]),
                    TransitionDirection::Down => (0.0, 0.0, cw, p * ch, [0.0, 0.0, 1.0, p]),
                };
                layers.push(full(second, x, y, w, h, 1.0, region, LayerFx::default()));
            }
        }
        TransitionEffect::LumaWipe { progress, softness, mask } => {
            layers.push(full(first_content, 0.0, 0.0, cw, ch, 1.0, FULL_REGION, LayerFx::default()));
            if let Some(second) = second_content {
                let fx = LayerFx {
                    person: mask.clone(),
                    luma_wipe: Some((progress.clamp(0.0, 1.0), softness.clamp(0.01, 1.0))),
                    ..LayerFx::default()
                };
                layers.push(full(second, 0.0, 0.0, cw, ch, 1.0, FULL_REGION, fx));
            }
        }
        TransitionEffect::Stinger { progress, cut_point } => {
            if *progress < *cut_point || second_content.is_none() {
                layers.push(full(first_content, 0.0, 0.0, cw, ch, 1.0, FULL_REGION, LayerFx::default()));
            } else if let Some(second) = second_content {
                layers.push(full(second, 0.0, 0.0, cw, ch, 1.0, FULL_REGION, LayerFx::default()));
            }
        }
    }
    layers
}

#[derive(Clone, Default)]
pub(super) struct LayerFx {
    /// Máscara de la persona (quitar el fondo).
    pub(super) person: Option<PixelBuffer>,
    /// Recorta a esta forma (y dibuja su borde).
    pub(super) shape: Option<Shape>,
    /// Capa de sombra: desenfoque (px de lienzo) y opacidad. Usa `shape` (o la
    /// silueta de `person`) como forma.
    pub(super) shadow: Option<(f32, f32)>,
    /// Coordenadas verticales locales (0..1) del borde transparente y el opaco.
    pub(super) fade: Option<(f32, f32)>,
    /// Barrido por luminancia `(progreso 0..1, suavizado 0.01..1)`.
    pub(super) luma_wipe: Option<(f32, f32)>,
}

/// Una capa ya resuelta: contenido + rectángulo de destino en coordenadas de lienzo.
#[derive(Clone)]
pub struct Layer {
    pub(in crate::engine::compositor) content: LayerContent,
    pub(in crate::engine::compositor) x: f32,
    pub(in crate::engine::compositor) y: f32,
    pub(in crate::engine::compositor) w: f32,
    pub(in crate::engine::compositor) h: f32,
    pub(in crate::engine::compositor) opacity: f32,
    /// Parte del contenido que se dibuja (u0, v0, u1, v1).
    pub(in crate::engine::compositor) region: [f32; 4],
    pub(in crate::engine::compositor) fx: LayerFx,
}

pub(super) const FULL_REGION: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

/// Formato de color del buffer de destino.
#[derive(Clone, Copy)]
pub(super) struct Format {
    pub(super) bt709: bool,
    pub(super) video_range: bool,
}

impl Format {
    /// El mismo color opaco que escribe `to_target`, para el clear de cada plano.
    pub(super) fn background(self, rgb: u32) -> [f64; 3] {
        let r = ((rgb >> 16) & 255) as f32 / 255.0;
        let g = ((rgb >> 8) & 255) as f32 / 255.0;
        let b = (rgb & 255) as f32 / 255.0;
        let (y, cb, cr) = if self.bt709 {
            let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            (y, (b - y) / 1.8556, (r - y) / 1.5748)
        } else {
            let y = 0.299 * r + 0.587 * g + 0.114 * b;
            (y, (b - y) / 1.772, (r - y) / 1.402)
        };
        if self.video_range {
            [
                16.0 / 255.0 + y * (219.0 / 255.0),
                128.0 / 255.0 + cb * (224.0 / 255.0),
                128.0 / 255.0 + cr * (224.0 / 255.0),
            ]
            .map(f64::from)
        } else {
            [y, 0.5 + cb, 0.5 + cr].map(f64::from)
        }
    }
}

/// Dónde se renderiza: la salida de programa (lienzo completo, para el
/// codificador) o el preview (al tamaño exacto en pantalla).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Target {
    Program,
    Preview(u32, u32),
}

impl Target {
    pub(super) fn format(self) -> Format {
        match self {
            Target::Program => Format { bt709: true, video_range: true },
            Target::Preview(..) => Format { bt709: false, video_range: false },
        }
    }
}

/// Indica si el preview puede mostrar directamente el fotograma de salida sin un pase adicional.
/// En macOS GPUI pinta superficies NV12 directamente; en Linux/Windows necesita BGRA8.
pub(super) fn direct_preview(frame: &PixelBuffer, w: u32, h: u32) -> bool {
    let fits = frame.width() * 4 <= w as usize * 5 && frame.height() * 4 <= h as usize * 5;
    #[cfg(target_os = "macos")]
    {
        fits
    }
    #[cfg(not(target_os = "macos"))]
    {
        fits && frame.known_pixel_format() == Some(super::sys::PixelFormat::Bgra8)
    }
}

#[cfg(target_os = "macos")]
pub use metal::{Compositor, countdown_size, image_size};
#[cfg(all(target_os = "macos", test))]
pub use metal::chat_size;

#[cfg(not(target_os = "macos"))]
#[allow(unused_imports)]
pub use overlays::{Compositor, chat_size, countdown_size, image_size};

#[cfg(all(test, not(target_os = "macos")))]
mod wgpu_tests {
    use super::*;
    use crate::config::{Crop, Effects, Mask, Scene, Source, SourceKind};
    use crate::engine::gpu::Renderer;
    use crate::engine::sys::{ColorMatrix, FrameBufferMut, PixelFormat};

    fn make_bgra_frame(w: u32, h: u32, fill: impl Fn(u32, u32) -> [u8; 4]) -> PixelBuffer {
        let mut frame = FrameBufferMut::new(w, h, PixelFormat::Bgra8, ColorMatrix::Bt601Full).unwrap();
        {
            let mut lock = frame.lock().unwrap();
            let mut plane = lock.plane_mut(0).unwrap();
            for y in 0..h {
                let row = plane.row_mut(y as usize, (w * 4) as usize);
                for x in 0..w {
                    let px = fill(x, y);
                    let off = (x * 4) as usize;
                    row[off..off + 4].copy_from_slice(&px);
                }
            }
        }
        frame.into_shared()
    }

    fn make_nv12_bt709_frame(w: u32, h: u32, y_val: u8, cb_val: u8, cr_val: u8) -> PixelBuffer {
        let mut frame = FrameBufferMut::new(w, h, PixelFormat::Nv12, ColorMatrix::Bt709Video).unwrap();
        {
            let mut lock = frame.lock().unwrap();
            lock.plane_mut(0).unwrap().data.fill(y_val);
            let mut pc = lock.plane_mut(1).unwrap();
            let row_bytes = (w as usize / 2) * 2;
            for y in 0..(h as usize / 2) {
                let row = pc.row_mut(y, row_bytes);
                for pair in row.as_chunks_mut::<2>().0 {
                    pair[0] = cb_val;
                    pair[1] = cr_val;
                }
            }
        }
        frame.into_shared()
    }

    fn bgra_pixel(frame: &PixelBuffer, x: usize, y: usize) -> [u8; 4] {
        let lock = frame.lock_read().unwrap();
        let plane = lock.plane(0).unwrap();
        let row = plane.row(y, (x + 1) * 4);
        [row[x * 4], row[x * 4 + 1], row[x * 4 + 2], row[x * 4 + 3]]
    }

    fn nv12_pixel(frame: &PixelBuffer, x: usize, y: usize) -> (u8, u8, u8) {
        let lock = frame.lock_read().unwrap();
        let py = lock.plane(0).unwrap();
        let pc = lock.plane(1).unwrap();
        let luma = py.row(y, x + 1)[x];
        let cx = x / 2;
        let cy = y / 2;
        let chroma = pc.row(cy, (cx + 1) * 2);
        (luma, chroma[cx * 2], chroma[cx * 2 + 1])
    }

    fn make_source(id: u64, kind: SourceKind, w: f32, h: f32, opacity: f32, crop: Crop, effects: Effects) -> Source {
        Source {
            id,
            name: String::new(),
            kind,
            x: 0.0,
            y: 0.0,
            w,
            h,
            visible: true,
            locked: false,
            opacity,
            crop,
            effects,
            vertical: None,
            camera_settings: Default::default(),
            media_options: Default::default(),
            text_style: Default::default(),
            obs_video_filters: Vec::new(),
        }
    }

    fn color_source(id: u64, rgb: u32, w: f32, h: f32, opacity: f32) -> Source {
        make_source(id, SourceKind::Color { rgb }, w, h, opacity, Crop::default(), Effects::default())
    }

    fn make_scene(id: u64, name: &str, sources: Vec<Source>) -> Scene {
        Scene {
            id,
            name: name.into(),
            sources,
            visible: true,
            locked: false,
            color: None,
            transition_override: None,
        }
    }

    #[test]
    fn wgpu_solid_color_preview_and_nv12_program_conversion() {
        let res = MetalResources::prepare().expect("wgpu adapter (hardware or software fallback)");
        let mut comp = Compositor::new(res);
        assert!(matches!(comp.renderer(), Renderer::Wgpu { .. }));
        comp.set_canvas(64, 64);

        let rgb = 0x2080E0;
        let scene = make_scene(1, "solid", vec![color_source(1, rgb, 64.0, 64.0, 1.0)]);
        let layers = comp.compose(&scene, |_| None);

        // Preview directo en BGRA8.
        let preview = comp.render(&layers, Target::Preview(64, 64)).expect("preview BGRA8");
        assert_eq!(preview.pixel_format(), Some(PixelFormat::Bgra8));
        assert_eq!((preview.width(), preview.height()), (64, 64));
        let [b, g, r, a] = bgra_pixel(&preview, 32, 32);
        assert!((i32::from(r) - 0x20).abs() <= 2, "r={r}");
        assert!((i32::from(g) - 0x80).abs() <= 2, "g={g}");
        assert!((i32::from(b) - 0xE0).abs() <= 2, "b={b}");
        assert_eq!(a, 255);

        // Programa en NV12 BT.709 rango vídeo + preview escalado BGRA8 en un único envío.
        let (program, scaled) = comp.render_frame(&layers, Target::Program, Some((32, 32))).expect("program+preview");
        assert_eq!(program.pixel_format(), Some(PixelFormat::Nv12));
        assert_eq!(program.color_matrix(), ColorMatrix::Bt709Video);
        assert_eq!((program.width(), program.height()), (64, 64));

        let [exp_y, exp_cb, exp_cr] = Target::Program.format().background(rgb);
        let (y, cb, cr) = nv12_pixel(&program, 32, 32);
        assert!((f64::from(y) - exp_y * 255.0).abs() <= 3.0, "y={y} exp={}", exp_y * 255.0);
        assert!((f64::from(cb) - exp_cb * 255.0).abs() <= 3.0, "cb={cb} exp={}", exp_cb * 255.0);
        assert!((f64::from(cr) - exp_cr * 255.0).abs() <= 3.0, "cr={cr} exp={}", exp_cr * 255.0);

        let scaled = scaled.expect("scaled preview");
        assert_eq!(scaled.pixel_format(), Some(PixelFormat::Bgra8));
        assert_eq!((scaled.width(), scaled.height()), (32, 32));
        let [sb, sg, sr, sa] = bgra_pixel(&scaled, 16, 16);
        assert!((i32::from(sr) - 0x20).abs() <= 4, "sr={sr}");
        assert!((i32::from(sg) - 0x80).abs() <= 4, "sg={sg}");
        assert!((i32::from(sb) - 0xE0).abs() <= 4, "sb={sb}");
        assert_eq!(sa, 255);
    }

    #[test]
    fn wgpu_layer_alpha_blend_and_bgra_source() {
        let res = MetalResources::prepare().expect("wgpu adapter");
        let mut comp = Compositor::new(res);
        comp.set_canvas(64, 64);

        let red_frame = make_bgra_frame(64, 64, |_, _| [0, 0, 255, 255]);
        let scene = make_scene(
            2,
            "blend",
            vec![
                color_source(1, 0x0000FF, 64.0, 64.0, 1.0),
                make_source(
                    2,
                    SourceKind::Camera { device_id: "test".into() },
                    64.0,
                    64.0,
                    0.5,
                    Crop::default(),
                    Effects::default(),
                ),
            ],
        );
        let layers = comp.compose(&scene, |i| {
            (i == 1).then(|| SourceFrame { stamp: 1, frame: red_frame.clone(), person: None })
        });
        let out = comp.render(&layers, Target::Preview(64, 64)).expect("blended preview");
        let [b, g, r, a] = bgra_pixel(&out, 32, 32);
        assert!((i32::from(r) - 128).abs() <= 4, "r={r}");
        assert!(g <= 2, "g={g}");
        assert!((i32::from(b) - 128).abs() <= 4, "b={b}");
        assert_eq!(a, 255);
    }

    #[test]
    fn wgpu_crop_and_rounded_rect_mask() {
        let res = MetalResources::prepare().expect("wgpu adapter");
        let mut comp = Compositor::new(res);
        comp.set_canvas(64, 64);

        // Mitad izquierda verde, mitad derecha roja.
        let split = make_bgra_frame(64, 64, |x, _| if x < 32 { [0, 255, 0, 255] } else { [0, 0, 255, 255] });
        let scene = make_scene(
            3,
            "crop",
            vec![
                color_source(1, 0x000000, 64.0, 64.0, 1.0),
                make_source(
                    2,
                    SourceKind::Camera { device_id: "test".into() },
                    64.0,
                    64.0,
                    1.0,
                    Crop { left: 32.0, right: 0.0, top: 0.0, bottom: 0.0 },
                    Effects { mask: Mask::Rounded, radius: 16.0, ..Effects::default() },
                ),
            ],
        );
        let layers = comp.compose(&scene, |i| {
            (i == 1).then(|| SourceFrame { stamp: 2, frame: split.clone(), person: None })
        });
        let out = comp.render(&layers, Target::Preview(64, 64)).expect("cropped preview");

        // El centro de la imagen contenida (32x64 centrado -> x=16..48) debe ser rojo.
        let [cb, cg, cr, _] = bgra_pixel(&out, 32, 32);
        assert!(cr >= 245 && cg <= 10 && cb <= 10, "center bgra=({cb},{cg},{cr})");

        // La esquina superior izquierda del rectángulo recortado (x=17, y=1) debe quedar negra por el radio.
        let [kb, kg, kr, _] = bgra_pixel(&out, 17, 1);
        assert!(kr <= 10 && kg <= 10 && kb <= 10, "corner bgra=({kb},{kg},{kr})");
    }

    #[test]
    fn wgpu_nv12_source_transition_and_dual_canvas() {
        let res = MetalResources::prepare().expect("wgpu adapter");
        let mut main_comp = Compositor::new(res.clone());
        let mut vert_comp = Compositor::new(res);
        vert_comp.share_images(&main_comp);
        main_comp.set_canvas(64, 36);
        vert_comp.set_canvas(36, 64);

        // Rojo puro en NV12 BT.709 rango vídeo.
        let [ry, rcb, rcr] = Target::Program.format().background(0xFF0000);
        let nv12_red = make_nv12_bt709_frame(
            64,
            36,
            (ry * 255.0).round() as u8,
            (rcb * 255.0).round() as u8,
            (rcr * 255.0).round() as u8,
        );

        let scene_a = make_scene(
            4,
            "a",
            vec![make_source(
                1,
                SourceKind::Camera { device_id: "nv12".into() },
                64.0,
                36.0,
                1.0,
                Crop::default(),
                Effects::default(),
            )],
        );
        let scene_b = make_scene(5, "b", vec![color_source(2, 0x0000FF, 64.0, 36.0, 1.0)]);

        let layers_a =
            main_comp.compose(&scene_a, |_| Some(SourceFrame { stamp: 3, frame: nv12_red.clone(), person: None }));
        let layers_b = main_comp.compose(&scene_b, |_| None);
        let (prog, prev) = main_comp
            .render_transition(&layers_a, Some(&layers_b), &TransitionEffect::Fade { opacity: 0.5 }, Target::Program, Some((32, 18)))
            .expect("transition");
        assert_eq!((prog.width(), prog.height()), (64, 36));
        assert_eq!(prog.pixel_format(), Some(PixelFormat::Nv12));
        let prev = prev.expect("transition preview");
        assert_eq!((prev.width(), prev.height()), (32, 18));
        let [b, g, r, a] = bgra_pixel(&prev, 16, 9);
        assert!((i32::from(r) - 128).abs() <= 8, "r={r}");
        assert!(g <= 8, "g={g}");
        assert!((i32::from(b) - 128).abs() <= 8, "b={b}");
        assert_eq!(a, 255);

        // Lienzo vertical independiente compartiendo el mismo dispositivo wgpu.
        let v_scene = make_scene(6, "v", vec![color_source(3, 0x00FF00, 36.0, 64.0, 1.0)]);
        let v_layers = vert_comp.compose(&v_scene, |_| None);
        let v_out = vert_comp.render(&v_layers, Target::Preview(36, 64)).expect("vertical preview");
        assert_eq!((v_out.width(), v_out.height()), (36, 64));
        let [vb, vg, vr, _] = bgra_pixel(&v_out, 18, 32);
        assert!(vg >= 250 && vr <= 2 && vb <= 2, "vertical bgra=({vb},{vg},{vr})");
    }

    #[test]
    fn hidden_scene_renders_empty_black_output() {
        let res = MetalResources::prepare().expect("wgpu adapter");
        let mut comp = Compositor::new(res);
        comp.set_canvas(64, 64);
        let mut scene = make_scene(9, "hidden", vec![color_source(1, 0xFF0000, 64.0, 64.0, 1.0)]);
        scene.visible = false;
        let layers = comp.compose(&scene, |_| None);
        assert!(layers.is_empty(), "una escena oculta no debe producir capas");
        let preview = comp.render(&layers, Target::Preview(64, 64)).expect("preview");
        let [b, g, r, _] = bgra_pixel(&preview, 32, 32);
        assert_eq!((r, g, b), (0, 0, 0));
    }

    #[test]
    fn slide_swipe_luma_wipe_and_stinger_transitions_render_cleanly_on_wgpu() {
        use crate::config::TransitionDirection;
        let res = MetalResources::prepare().expect("wgpu adapter");
        let mut comp = Compositor::new(res);
        comp.set_canvas(64, 64);
        let red = make_scene(10, "red", vec![color_source(1, 0xFF0000, 64.0, 64.0, 1.0)]);
        let blue = make_scene(11, "blue", vec![color_source(2, 0x0000FF, 64.0, 64.0, 1.0)]);
        let l_red = comp.compose(&red, |_| None);
        let l_blue = comp.compose(&blue, |_| None);

        // Slide Left @ 50%: mitad izquierda roja, mitad derecha azul.
        let (slide, _) = comp
            .render_transition(
                &l_red,
                Some(&l_blue),
                &TransitionEffect::Slide { direction: TransitionDirection::Left, progress: 0.5 },
                Target::Preview(64, 64),
                None,
            )
            .expect("slide");
        let [b1, _, r1, _] = bgra_pixel(&slide, 10, 32);
        let [b2, _, r2, _] = bgra_pixel(&slide, 54, 32);
        assert!(r1 >= 250 && b1 <= 2, "slide left half red: r={r1} b={b1}");
        assert!(b2 >= 250 && r2 <= 2, "slide right half blue: r={r2} b={b2}");

        // Swipe Right @ 50%: mitad izquierda azul (entrante), mitad derecha roja (saliente).
        let (swipe, _) = comp
            .render_transition(
                &l_red,
                Some(&l_blue),
                &TransitionEffect::Swipe { direction: TransitionDirection::Right, progress: 0.5 },
                Target::Preview(64, 64),
                None,
            )
            .expect("swipe");
        let [b1, _, r1, _] = bgra_pixel(&swipe, 10, 32);
        let [b2, _, r2, _] = bgra_pixel(&swipe, 54, 32);
        assert!(b1 >= 250 && r1 <= 2, "swipe left half blue: r={r1} b={b1}");
        assert!(r2 >= 250 && b2 <= 2, "swipe right half red: r={r2} b={b2}");

        // LumaWipe @ 50% (gradiente diagonal): esquina sup-izq azul, esquina inf-der roja.
        let (luma, _) = comp
            .render_transition(
                &l_red,
                Some(&l_blue),
                &TransitionEffect::LumaWipe { progress: 0.5, softness: 0.1, mask: None },
                Target::Preview(64, 64),
                None,
            )
            .expect("luma wipe");
        let [b1, _, r1, _] = bgra_pixel(&luma, 4, 4);
        let [b2, _, r2, _] = bgra_pixel(&luma, 60, 60);
        assert!(b1 >= 240 && r1 <= 15, "luma top-left blue: r={r1} b={b1}");
        assert!(r2 >= 240 && b2 <= 15, "luma bottom-right red: r={r2} b={b2}");

        // Stinger: antes del punto de corte rojo; después azul.
        let (st_before, _) = comp
            .render_transition(
                &l_red,
                Some(&l_blue),
                &TransitionEffect::Stinger { progress: 0.2, cut_point: 0.5 },
                Target::Preview(64, 64),
                None,
            )
            .expect("stinger before");
        let (st_after, _) = comp
            .render_transition(
                &l_red,
                Some(&l_blue),
                &TransitionEffect::Stinger { progress: 0.8, cut_point: 0.5 },
                Target::Preview(64, 64),
                None,
            )
            .expect("stinger after");
        assert!(bgra_pixel(&st_before, 32, 32)[2] >= 250);
        assert!(bgra_pixel(&st_after, 32, 32)[0] >= 250);
    }
}
