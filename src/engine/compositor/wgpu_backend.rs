//! Backend de composición GPU multiplataforma con `wgpu` + WGSL (Linux y Windows).
//!
//! Comparte el mismo modelo de capas y uniformes que el backend Metal de macOS:
//! - `Target::Program` renderiza directamente a planos NV12 BT.709 rango vídeo (`R8Unorm` + `Rg8Unorm`).
//! - `Target::Preview(w, h)` renderiza a BGRA8 (`Bgra8Unorm`) listo para `gpui::RenderImage`.
//! - Las transiciones y la previsualización derivada del programa se encadenan en un único
//!   `CommandEncoder` sin vueltas intermedias por CPU.

use super::{
    CompositorBackend, FULL_REGION, Format, Layer, LayerContent, LayerFrame, MEASURE_METAL, METAL_NS, SCALED_PREVIEWS,
    Target, Uniforms,
};
use crate::engine::gpu::Renderer;
use crate::engine::sys::{ColorMatrix, FrameBufferMut, FrameBufferPool, PixelBuffer, PixelFormat};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::Instant;

const SHADERS_WGSL: &str = include_str!("shaders.wgsl");
const INITIAL_UNIFORM_SLOTS: usize = 256;

/// Exclusión mutua para la inicialización de instancia, adaptador y dispositivo `wgpu`.
static GPU_INIT: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Recursos `wgpu` compartibles entre los lienzos horizontal y vertical.
#[derive(Clone)]
pub struct WgpuResources {
    inner: Arc<WgpuResourcesInner>,
}

struct WgpuResourcesInner {
    device: wgpu::Device,
    queue: wgpu::Queue,
    adapter_name: String,
    adapter_backend: String,
    uniform_bgl: wgpu::BindGroupLayout,
    textures_bgl: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    pipeline_bgra: wgpu::RenderPipeline,
    pipeline_y: wgpu::RenderPipeline,
    pipeline_cbcr: wgpu::RenderPipeline,
    dummy_view: wgpu::TextureView,
    dummy_bg: wgpu::BindGroup,
    uniform_stride: usize,
}

impl WgpuResources {
    fn request_adapter_for(backends: wgpu::Backends, force_fallback: bool) -> Option<wgpu::Adapter> {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = backends;
        let instance = wgpu::Instance::new(desc);
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: if force_fallback {
                wgpu::PowerPreference::LowPower
            } else {
                wgpu::PowerPreference::HighPerformance
            },
            compatible_surface: None,
            force_fallback_adapter: force_fallback,
            ..Default::default()
        }))
        .ok()
    }

    fn select_adapter() -> Option<wgpu::Adapter> {
        #[cfg(target_os = "linux")]
        {
            if let Some(explicit) = wgpu::Backends::from_env() {
                return Self::request_adapter_for(explicit, false)
                    .or_else(|| Self::request_adapter_for(explicit, true));
            }
            // En Linux probamos primero sólo `Backends::VULKAN` para no inicializar EGL/GLES ni
            // arrastrar `libgallium`/`libLLVM` (~119 MB RSS + ~10 hilos Mesa) cuando existe GPU Vulkan.
            let vk_hw = Self::request_adapter_for(wgpu::Backends::VULKAN, false);
            if vk_hw.as_ref().is_some_and(|a| a.get_info().device_type != wgpu::DeviceType::Cpu) {
                return vk_hw;
            }
            Self::request_adapter_for(wgpu::Backends::GL, false)
                .filter(|a| a.get_info().device_type != wgpu::DeviceType::Cpu)
                .or(vk_hw)
                .or_else(|| Self::request_adapter_for(wgpu::Backends::VULKAN, true))
                .or_else(|| Self::request_adapter_for(wgpu::Backends::GL, true))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let backends = wgpu::Backends::from_env().unwrap_or_else(wgpu::Backends::all);
            Self::request_adapter_for(backends, false).or_else(|| Self::request_adapter_for(backends, true))
        }
    }

    /// Inicializa `wgpu` (adaptador hardware con respaldo automático por software, p. ej. Lavapipe/WARP).
    pub fn prepare() -> Option<Self> {
        let start = Instant::now();
        // Cargar los drivers (Vulkan/EGL/Mesa → libLLVM) desde varios hilos a la vez
        // aborta el proceso ("Option registered more than once"): serializa el arranque.
        let gpu_init = GPU_INIT.lock().unwrap_or_else(|e| e.into_inner());
        let adapter = Self::select_adapter()?;
        let info = adapter.get_info();
        let mut required_features = wgpu::Features::empty();
        #[cfg(target_os = "linux")]
        {
            if adapter.features().contains(wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF) {
                required_features |= wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF;
            }
            platform::dmabuf::register_vulkan_dmabuf_modifiers(&adapter);
        }
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("streamo-compositor"),
            required_features,
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            ..Default::default()
        }))
        .ok()?;
        drop(gpu_init);

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("streamo-compositor-wgsl"),
            source: wgpu::ShaderSource::Wgsl(SHADERS_WGSL.into()),
        });

        let uniform_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("compositor-uniform-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<Uniforms>() as u64),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let tex_entry = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let textures_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("compositor-textures-bgl"),
            entries: &[tex_entry(0), tex_entry(1), tex_entry(2)],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("compositor-pipeline-layout"),
            bind_group_layouts: &[Some(&uniform_bgl), Some(&textures_bgl)],
            immediate_size: 0,
        });

        let pipeline_bgra = build_pipeline(&device, &pipeline_layout, &shader, wgpu::TextureFormat::Bgra8Unorm);
        let pipeline_y = build_pipeline(&device, &pipeline_layout, &shader, wgpu::TextureFormat::R8Unorm);
        let pipeline_cbcr = build_pipeline(&device, &pipeline_layout, &shader, wgpu::TextureFormat::Rg8Unorm);

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("compositor-linear-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });

        let dummy = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("compositor-dummy-1x1"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            dummy.as_image_copy(),
            &[0, 0, 0, 0],
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: Some(1) },
            wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        );
        let dummy_view = dummy.create_view(&wgpu::TextureViewDescriptor::default());
        let dummy_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("compositor-dummy-textures"),
            layout: &textures_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&dummy_view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&dummy_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&dummy_view) },
            ],
        });

        let min_align = device.limits().min_uniform_buffer_offset_alignment.max(1) as usize;
        let uniform_size = std::mem::size_of::<Uniforms>();
        let uniform_stride = uniform_size.div_ceil(min_align) * min_align;

        log::info!(
            "Compositor wgpu: {} ({} / {:?})",
            info.name,
            backend_label(info.backend),
            info.device_type
        );
        if crate::engine::frame_timings_enabled() {
            log::info!(
                "Preparación wgpu ({} / {}): {:.2} ms",
                info.name,
                info.backend.to_str(),
                start.elapsed().as_secs_f64() * 1000.0
            );
        }

        Some(Self {
            inner: Arc::new(WgpuResourcesInner {
                device,
                queue,
                adapter_name: info.name,
                adapter_backend: backend_label(info.backend).to_owned(),
                uniform_bgl,
                textures_bgl,
                sampler,
                pipeline_bgra,
                pipeline_y,
                pipeline_cbcr,
                dummy_view,
                dummy_bg,
                uniform_stride,
            }),
        })
    }
}

fn backend_label(backend: wgpu::Backend) -> &'static str {
    match backend {
        wgpu::Backend::Vulkan => "Vulkan",
        wgpu::Backend::Dx12 => "DX12",
        wgpu::Backend::Metal => "Metal",
        wgpu::Backend::Gl => "OpenGL",
        wgpu::Backend::BrowserWebGpu => "WebGPU",
        wgpu::Backend::Noop => "Noop",
    }
}

fn build_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    let blend = wgpu::BlendState {
        color: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
            operation: wgpu::BlendOperation::Add,
        },
        alpha: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
            operation: wgpu::BlendOperation::Add,
        },
    };
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("compositor-layer-pipeline"),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("layer_vertex"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("layer_fragment"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(blend),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

/// Textura raster persistente con su vista y `BindGroup` precalculados (cero asignaciones por frame).
pub(super) struct CachedRasterTexture {
    _texture: wgpu::Texture,
    view: wgpu::TextureView,
    bg: wgpu::BindGroup,
}

#[derive(Clone)]
pub(super) struct CachedRenderTarget {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    bg: wgpu::BindGroup,
    width: u32,
    height: u32,
}

#[derive(Clone)]
pub(super) struct CachedNv12Target {
    y: CachedRenderTarget,
    cbcr: CachedRenderTarget,
    bg: wgpu::BindGroup,
}

/// Texturas GPU ya renderizadas que pueden reutilizarse como entrada de un pase posterior.
#[derive(Clone)]
pub(super) enum RenderedTarget {
    Bgra(CachedRenderTarget),
    Nv12(CachedNv12Target),
}

struct CachedUploadTexture {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    width: u32,
    height: u32,
    format: wgpu::TextureFormat,
}

struct LiveUploadSlot {
    tex0: CachedUploadTexture,
    tex1: Option<CachedUploadTexture>,
    person: Option<CachedUploadTexture>,
    bg: wgpu::BindGroup,
    last_frame_id: u64,
    last_person_id: u64,
}

struct BgraReadback {
    staging: wgpu::Buffer,
    width: u32,
    height: u32,
    bytes_per_row: u32,
}

enum OutputReadback {
    Bgra(BgraReadback),
    Nv12 {
        staging_y: wgpu::Buffer,
        staging_cbcr: wgpu::Buffer,
        width: u32,
        height: u32,
        y_bpr: u32,
        c_bpr: u32,
    },
}

/// Envío `wgpu` encolado en la GPU, pendiente de lectura a `FrameBuffer`.
pub struct WgpuPendingRender {
    output: OutputReadback,
    preview: Option<BgraReadback>,
    submission: wgpu::SubmissionIndex,
    pending_maps: Vec<std::sync::mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>>,
    started: Instant,
}

struct PreparedDraw {
    uniforms: Uniforms,
    textures_bg: wgpu::BindGroup,
}

const MAX_POOLED_STAGING_BUFFERS: usize = 8;
#[cfg(target_os = "linux")]
const MAX_CACHED_DMABUF_TEXTURES: usize = 8;
#[cfg(target_os = "linux")]
const DMABUF_CACHE_STALE_FRAMES: u64 = 180;

#[cfg(target_os = "linux")]
struct CachedDmaBufTexture {
    key: platform::dmabuf::DmaBufCacheKey,
    _texture: wgpu::Texture,
    view: wgpu::TextureView,
    bg_no_person: wgpu::BindGroup,
    last_used_frame: u64,
}

/// Backend de composición basado en `wgpu` para un lienzo.
pub(super) struct WgpuBackend {
    res: WgpuResources,
    canvas: (u32, u32),
    out_pool: Option<FrameBufferPool>,
    preview_pool: Option<FrameBufferPool>,
    uniform_buf: wgpu::Buffer,
    uniform_bg: wgpu::BindGroup,
    uniform_capacity: usize,
    uniform_staging: Vec<u8>,
    /// Ranuras persistentes para texturas de fuentes en vivo (`BGRA8` / `NV12` + máscara persona).
    live_slots: Vec<LiveUploadSlot>,
    live_slot_cursor: usize,
    /// Caché LRU de texturas DMA-BUF importadas por identidad estable del búfer PipeWire.
    #[cfg(target_os = "linux")]
    dmabuf_cache: Vec<CachedDmaBufTexture>,
    #[cfg(target_os = "linux")]
    dmabuf_frame_seq: u64,
    /// Ranuras persistentes para máscaras de persona en capas no-Live.
    person_slots: Vec<CachedUploadTexture>,
    person_slot_cursor: usize,
    /// Pool reutilizable de render targets BGRA8 y NV12 (cero asignaciones GPU en estado estacionario).
    bgra_targets: Vec<(bool, CachedRenderTarget)>,
    nv12_targets: Vec<(bool, CachedNv12Target)>,
    /// Anillo reutilizable de buffers `MAP_READ` para readback sin asignaciones por frame.
    staging_pool: Vec<wgpu::Buffer>,
    warned_format: bool,
}

impl WgpuBackend {
    fn create_uniform_buffer(res: &WgpuResourcesInner, slots: usize) -> (wgpu::Buffer, wgpu::BindGroup) {
        let size = (slots * res.uniform_stride) as u64;
        let buf = res.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("compositor-uniforms"),
            size,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bg = res.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("compositor-uniform-bg"),
            layout: &res.uniform_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &buf,
                        offset: 0,
                        size: wgpu::BufferSize::new(std::mem::size_of::<Uniforms>() as u64),
                    }),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&res.sampler),
                },
            ],
        });
        (buf, bg)
    }

    fn ensure_uniform_capacity(&mut self, needed_slots: usize) {
        if needed_slots <= self.uniform_capacity {
            return;
        }
        let next_cap = needed_slots.next_power_of_two().max(INITIAL_UNIFORM_SLOTS);
        let (buf, bg) = Self::create_uniform_buffer(&self.res.inner, next_cap);
        self.uniform_buf = buf;
        self.uniform_bg = bg;
        self.uniform_capacity = next_cap;
    }

    fn push_uniform(&mut self, uniforms: &Uniforms) -> u32 {
        let stride = self.res.inner.uniform_stride;
        let offset = self.uniform_staging.len();
        let bytes = bytemuck::bytes_of(uniforms);
        self.uniform_staging.extend_from_slice(bytes);
        if stride > bytes.len() {
            self.uniform_staging.resize(offset + stride, 0);
        }
        offset as u32
    }

    fn make_texture_bind_group(
        &self,
        tex0: Option<&wgpu::TextureView>,
        tex1: Option<&wgpu::TextureView>,
        person: Option<&wgpu::TextureView>,
    ) -> wgpu::BindGroup {
        let dummy = &self.res.inner.dummy_view;
        let v0 = tex0.unwrap_or(dummy);
        let v1 = tex1.or(tex0).unwrap_or(dummy);
        let vp = person.unwrap_or(dummy);
        self.res.inner.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("compositor-layer-textures"),
            layout: &self.res.inner.textures_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(v0) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(v1) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(vp) },
            ],
        })
    }

    fn reset_frame_caches(&mut self) {
        self.live_slot_cursor = 0;
        self.person_slot_cursor = 0;
        #[cfg(target_os = "linux")]
        {
            self.dmabuf_frame_seq = self.dmabuf_frame_seq.wrapping_add(1);
            let now = self.dmabuf_frame_seq;
            self.dmabuf_cache.retain(|e| now.saturating_sub(e.last_used_frame) <= DMABUF_CACHE_STALE_FRAMES);
        }
        for (in_use, _) in &mut self.bgra_targets {
            *in_use = false;
        }
        for (in_use, _) in &mut self.nv12_targets {
            *in_use = false;
        }
    }

    fn upload_plane_new(
        &self,
        plane: &platform::frame::Plane<'_>,
        format: wgpu::TextureFormat,
        label: &str,
    ) -> Option<CachedUploadTexture> {
        let (w, h) = (u32::try_from(plane.width).ok()?, u32::try_from(plane.height).ok()?);
        if w == 0 || h == 0 {
            return None;
        }
        let bpr = u32::try_from(plane.stride).ok()?;
        let required = plane.stride.checked_mul(plane.height)?;
        if plane.data.len() < required {
            return None;
        }
        let texture = self.res.inner.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        self.res.inner.queue.write_texture(
            texture.as_image_copy(),
            &plane.data[..required],
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(bpr), rows_per_image: Some(h) },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        Some(CachedUploadTexture { texture, view, width: w, height: h, format })
    }

    #[cfg(target_os = "linux")]
    fn upload_dmabuf_slot(
        &mut self,
        dmabuf: &platform::dmabuf::DmaBufHandle,
        person: Option<(u64, &platform::frame::Plane<'_>)>,
    ) -> Option<wgpu::BindGroup> {
        let person_plane = person.map(|(_, p)| p);
        if let Some(key) = dmabuf.cache_key() {
            let now = self.dmabuf_frame_seq;
            let hit_idx = if let Some(idx) = self.dmabuf_cache.iter().position(|e| e.key == key) {
                self.dmabuf_cache[idx].last_used_frame = now;
                idx
            } else {
                let texture = platform::dmabuf::import_dmabuf_texture(&self.res.inner.device, dmabuf)?;
                let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
                let bg_no_person = self.make_texture_bind_group(Some(&view), None, None);
                if self.dmabuf_cache.len() >= MAX_CACHED_DMABUF_TEXTURES
                    && let Some((evict_idx, _)) =
                        self.dmabuf_cache.iter().enumerate().min_by_key(|(_, e)| e.last_used_frame)
                {
                    self.dmabuf_cache.swap_remove(evict_idx);
                }
                self.dmabuf_cache.push(CachedDmaBufTexture {
                    key,
                    _texture: texture,
                    view,
                    bg_no_person,
                    last_used_frame: now,
                });
                self.dmabuf_cache.len() - 1
            };
            if let Some(mp) = person_plane {
                let view = self.dmabuf_cache[hit_idx].view.clone();
                let pv = self.upload_person_slot(mp)?;
                return Some(self.make_texture_bind_group(Some(&view), None, Some(&pv)));
            }
            return Some(self.dmabuf_cache[hit_idx].bg_no_person.clone());
        }

        let idx = self.live_slot_cursor;
        let frame_id = dmabuf.frame_id();
        let person_id = person.map_or(0, |(id, _)| id);
        let (w, h) = (u32::try_from(dmabuf.width()).ok()?, u32::try_from(dmabuf.height()).ok()?);
        if idx < self.live_slots.len() {
            let mut recreated = false;
            {
                let res = &self.res;
                let slot = &mut self.live_slots[idx];
                let same_frame = frame_id != 0
                    && slot.last_frame_id == frame_id
                    && slot.tex0.width == w
                    && slot.tex0.height == h
                    && slot.tex0.format == wgpu::TextureFormat::Bgra8Unorm
                    && slot.tex1.is_none();
                if !same_frame {
                    let texture = platform::dmabuf::import_dmabuf_texture(&res.inner.device, dmabuf)?;
                    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
                    slot.tex0 = CachedUploadTexture {
                        texture,
                        view,
                        width: w,
                        height: h,
                        format: wgpu::TextureFormat::Bgra8Unorm,
                    };
                    slot.tex1 = None;
                    slot.last_frame_id = frame_id;
                    recreated = true;
                }
                let same_person = match (&slot.person, person_plane) {
                    (Some(tp), Some(pp)) => {
                        person_id != 0
                            && slot.last_person_id == person_id
                            && tp.width as usize == pp.width
                            && tp.height as usize == pp.height
                    }
                    (None, None) => true,
                    _ => false,
                };
                if !same_person {
                    recreated |= Self::upload_opt_plane_cached_with(
                        res,
                        &mut slot.person,
                        person_plane,
                        wgpu::TextureFormat::R8Unorm,
                        "compositor-person-mask",
                    )?;
                    slot.last_person_id = person_id;
                }
                if recreated {
                    slot.bg = Self::make_texture_bind_group_with(
                        res,
                        Some(&slot.tex0.view),
                        None,
                        slot.person.as_ref().map(|t| &t.view),
                    );
                }
            }
            self.live_slot_cursor += 1;
            return Some(self.live_slots[idx].bg.clone());
        }

        let texture = platform::dmabuf::import_dmabuf_texture(&self.res.inner.device, dmabuf)?;
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let tex0 = CachedUploadTexture {
            texture,
            view,
            width: w,
            height: h,
            format: wgpu::TextureFormat::Bgra8Unorm,
        };
        let person_tex = match person_plane {
            Some(mp) => Some(self.upload_plane_new(mp, wgpu::TextureFormat::R8Unorm, "compositor-person-mask")?),
            None => None,
        };
        let bg = self.make_texture_bind_group(
            Some(&tex0.view),
            None,
            person_tex.as_ref().map(|t| &t.view),
        );
        self.live_slots.push(LiveUploadSlot {
            tex0,
            tex1: None,
            person: person_tex,
            bg: bg.clone(),
            last_frame_id: frame_id,
            last_person_id: person_id,
        });
        self.live_slot_cursor += 1;
        Some(bg)
    }

    fn upload_live_slot(
        &mut self,
        frame_id: u64,
        p0: &platform::frame::Plane<'_>,
        fmt0: wgpu::TextureFormat,
        label0: &str,
        p1: Option<(&platform::frame::Plane<'_>, wgpu::TextureFormat, &str)>,
        person: Option<(u64, &platform::frame::Plane<'_>)>,
    ) -> Option<wgpu::BindGroup> {
        let idx = self.live_slot_cursor;
        let person_id = person.map_or(0, |(id, _)| id);
        let person_plane = person.map(|(_, p)| p);
        if idx < self.live_slots.len() {
            let mut recreated = false;
            {
                let res = &self.res;
                let slot = &mut self.live_slots[idx];
                let same_frame = frame_id != 0
                    && slot.last_frame_id == frame_id
                    && slot.tex0.width as usize == p0.width
                    && slot.tex0.height as usize == p0.height
                    && slot.tex0.format == fmt0
                    && match (&slot.tex1, p1) {
                        (Some(t1), Some((pl1, f1, _))) => {
                            t1.width as usize == pl1.width && t1.height as usize == pl1.height && t1.format == f1
                        }
                        (None, None) => true,
                        _ => false,
                    };
                if !same_frame {
                    recreated |= Self::upload_plane_cached_with(res, &mut slot.tex0, p0, fmt0, label0)?;
                    recreated |= match p1 {
                        Some((plane1, fmt1, label1)) => {
                            Self::upload_opt_plane_cached_with(res, &mut slot.tex1, Some(plane1), fmt1, label1)?
                        }
                        None => {
                            if slot.tex1.is_some() {
                                slot.tex1 = None;
                                true
                            } else {
                                false
                            }
                        }
                    };
                    slot.last_frame_id = frame_id;
                }
                let same_person = match (&slot.person, person_plane) {
                    (Some(tp), Some(pp)) => {
                        person_id != 0
                            && slot.last_person_id == person_id
                            && tp.width as usize == pp.width
                            && tp.height as usize == pp.height
                    }
                    (None, None) => true,
                    _ => false,
                };
                if !same_person {
                    recreated |= Self::upload_opt_plane_cached_with(
                        res,
                        &mut slot.person,
                        person_plane,
                        wgpu::TextureFormat::R8Unorm,
                        "compositor-person-mask",
                    )?;
                    slot.last_person_id = person_id;
                }
                if recreated {
                    slot.bg = Self::make_texture_bind_group_with(
                        res,
                        Some(&slot.tex0.view),
                        slot.tex1.as_ref().map(|t| &t.view),
                        slot.person.as_ref().map(|t| &t.view),
                    );
                }
            }
            self.live_slot_cursor += 1;
            return Some(self.live_slots[idx].bg.clone());
        }

        let tex0 = self.upload_plane_new(p0, fmt0, label0)?;
        let tex1 = match p1 {
            Some((plane1, fmt1, label1)) => Some(self.upload_plane_new(plane1, fmt1, label1)?),
            None => None,
        };
        let person_tex = match person_plane {
            Some(mp) => Some(self.upload_plane_new(mp, wgpu::TextureFormat::R8Unorm, "compositor-person-mask")?),
            None => None,
        };
        let bg = self.make_texture_bind_group(
            Some(&tex0.view),
            tex1.as_ref().map(|t| &t.view),
            person_tex.as_ref().map(|t| &t.view),
        );
        self.live_slots.push(LiveUploadSlot {
            tex0,
            tex1,
            person: person_tex,
            bg: bg.clone(),
            last_frame_id: frame_id,
            last_person_id: person_id,
        });
        self.live_slot_cursor += 1;
        Some(bg)
    }

    fn upload_plane_cached_with(
        res: &WgpuResources,
        cached: &mut CachedUploadTexture,
        plane: &platform::frame::Plane<'_>,
        format: wgpu::TextureFormat,
        label: &str,
    ) -> Option<bool> {
        let (w, h) = (u32::try_from(plane.width).ok()?, u32::try_from(plane.height).ok()?);
        if w == 0 || h == 0 {
            return None;
        }
        let bpr = u32::try_from(plane.stride).ok()?;
        let required = plane.stride.checked_mul(plane.height)?;
        if plane.data.len() < required {
            return None;
        }
        if cached.width == w && cached.height == h && cached.format == format {
            res.inner.queue.write_texture(
                cached.texture.as_image_copy(),
                &plane.data[..required],
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(bpr), rows_per_image: Some(h) },
                wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            );
            return Some(false);
        }
        let texture = res.inner.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        res.inner.queue.write_texture(
            texture.as_image_copy(),
            &plane.data[..required],
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(bpr), rows_per_image: Some(h) },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        *cached = CachedUploadTexture { texture, view, width: w, height: h, format };
        Some(true)
    }

    fn upload_opt_plane_cached_with(
        res: &WgpuResources,
        slot: &mut Option<CachedUploadTexture>,
        plane: Option<&platform::frame::Plane<'_>>,
        format: wgpu::TextureFormat,
        label: &str,
    ) -> Option<bool> {
        match (slot.as_mut(), plane) {
            (Some(existing), Some(p)) => Self::upload_plane_cached_with(res, existing, p, format, label),
            (None, Some(p)) => {
                let (w, h) = (u32::try_from(p.width).ok()?, u32::try_from(p.height).ok()?);
                if w == 0 || h == 0 {
                    return None;
                }
                let bpr = u32::try_from(p.stride).ok()?;
                let required = p.stride.checked_mul(p.height)?;
                if p.data.len() < required {
                    return None;
                }
                let texture = res.inner.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                });
                let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
                res.inner.queue.write_texture(
                    texture.as_image_copy(),
                    &p.data[..required],
                    wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(bpr), rows_per_image: Some(h) },
                    wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                );
                *slot = Some(CachedUploadTexture { texture, view, width: w, height: h, format });
                Some(true)
            }
            (Some(_), None) => {
                *slot = None;
                Some(true)
            }
            (None, None) => Some(false),
        }
    }

    fn make_texture_bind_group_with(
        res: &WgpuResources,
        tex0: Option<&wgpu::TextureView>,
        tex1: Option<&wgpu::TextureView>,
        person: Option<&wgpu::TextureView>,
    ) -> wgpu::BindGroup {
        let dummy = &res.inner.dummy_view;
        let v0 = tex0.unwrap_or(dummy);
        let v1 = tex1.or(tex0).unwrap_or(dummy);
        let vp = person.unwrap_or(dummy);
        res.inner.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("compositor-layer-textures"),
            layout: &res.inner.textures_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(v0) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(v1) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(vp) },
            ],
        })
    }

    fn upload_person_slot(&mut self, plane: &platform::frame::Plane<'_>) -> Option<wgpu::TextureView> {
        let idx = self.person_slot_cursor;
        if idx < self.person_slots.len() {
            Self::upload_plane_cached_with(
                &self.res,
                &mut self.person_slots[idx],
                plane,
                wgpu::TextureFormat::R8Unorm,
                "compositor-person-mask",
            )?;
            self.person_slot_cursor += 1;
            return Some(self.person_slots[idx].view.clone());
        }
        let tex = self.upload_plane_new(plane, wgpu::TextureFormat::R8Unorm, "compositor-person-mask")?;
        let view = tex.view.clone();
        self.person_slots.push(tex);
        self.person_slot_cursor += 1;
        Some(view)
    }

    fn create_render_texture(&self, width: u32, height: u32, format: wgpu::TextureFormat, label: &str) -> CachedRenderTarget {
        let texture = self.res.inner.device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bg = self.make_texture_bind_group(Some(&view), None, None);
        CachedRenderTarget { texture, view, bg, width, height }
    }

    fn acquire_bgra_target(&mut self, width: u32, height: u32) -> CachedRenderTarget {
        for (in_use, target) in &mut self.bgra_targets {
            if !*in_use && target.width == width && target.height == height {
                *in_use = true;
                return target.clone();
            }
        }
        // Evict unused mismatched-size targets so window/preview resizes do not leak VRAM.
        self.bgra_targets
            .retain(|(in_use, target)| *in_use || (target.width == width && target.height == height));
        let target = self.create_render_texture(width, height, wgpu::TextureFormat::Bgra8Unorm, "compositor-out-bgra");
        self.bgra_targets.push((true, target.clone()));
        target
    }

    fn acquire_nv12_target(&mut self, width: u32, height: u32) -> CachedNv12Target {
        for (in_use, target) in &mut self.nv12_targets {
            if !*in_use && target.y.width == width && target.y.height == height {
                *in_use = true;
                return target.clone();
            }
        }
        let y = self.create_render_texture(width, height, wgpu::TextureFormat::R8Unorm, "compositor-out-y");
        let cbcr = self.create_render_texture(width / 2, height / 2, wgpu::TextureFormat::Rg8Unorm, "compositor-out-cbcr");
        let bg = self.make_texture_bind_group(Some(&y.view), Some(&cbcr.view), None);
        let target = CachedNv12Target { y, cbcr, bg };
        self.nv12_targets.push((true, target.clone()));
        target
    }

    fn acquire_staging_buffer(&mut self, size: u64, label: &str) -> wgpu::Buffer {
        if let Some(pos) = self.staging_pool.iter().position(|b| b.size() == size) {
            return self.staging_pool.swap_remove(pos);
        }
        if let Some(pos) = self
            .staging_pool
            .iter()
            .position(|b| b.size() >= size && b.size() <= size.saturating_mul(2))
        {
            return self.staging_pool.swap_remove(pos);
        }
        self.res.inner.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        })
    }

    fn recycle_staging_buffer(&mut self, buf: wgpu::Buffer) {
        if self.staging_pool.len() < MAX_POOLED_STAGING_BUFFERS {
            self.staging_pool.push(buf);
        }
    }

    fn target_dimensions(&self, target: Target) -> Option<(u32, u32)> {
        match target {
            Target::Program => {
                let (w, h) = self.canvas;
                if w < 2 || h < 2 {
                    return None;
                }
                Some((w & !1, h & !1))
            }
            Target::Preview(pw, ph) => Some((pw.max(2) & !1, ph.max(2) & !1)),
        }
    }

    fn prepare_draws(&mut self, layers: &[Layer], dst_width: u32) -> (u32, Vec<PreparedDraw>) {
        let (cw, ch) = (self.canvas.0.max(1) as f32, self.canvas.1.max(1) as f32);
        let k = dst_width as f32 / cw;

        let background = layers.iter().enumerate().rev().find_map(|(i, layer)| {
            let LayerContent::Color(rgb) = layer.content else { return None };
            (layer.opacity >= 1.0
                && layer.fx.shadow.is_none()
                && layer.fx.shape.is_none()
                && layer.fx.person.is_none()
                && layer.x <= 0.0
                && layer.y <= 0.0
                && layer.x + layer.w >= cw
                && layer.y + layer.h >= ch)
                .then_some((i + 1, rgb))
        });
        let (first, bg_rgb) = background.unwrap_or((0, 0));
        let layers = &layers[first..];

        let mut prepared = Vec::with_capacity(layers.len());
        for layer in layers {
            if layer.x >= cw || layer.y >= ch || layer.x + layer.w <= 0.0 || layer.y + layer.h <= 0.0 {
                continue;
            }
            let mut uniforms = Uniforms {
                rect: [
                    layer.x / cw * 2.0 - 1.0,
                    1.0 - layer.y / ch * 2.0,
                    (layer.x + layer.w) / cw * 2.0 - 1.0,
                    1.0 - (layer.y + layer.h) / ch * 2.0,
                ],
                color: [0.0; 4],
                decode: [0.0, 1.0, 1.0, layer.opacity.clamp(0.0, 1.0)],
                region: layer.region,
                modes: [0, 1, 0, 0],
                shape: [0.0; 4],
                quad: [layer.w * k, layer.h * k, 0.0, 0.0],
                border: [0.0; 4],
                fx: [0, 0, 0, i32::from(layer.region != FULL_REGION)],
            };
            if let Some(shape) = layer.fx.shape {
                uniforms.fx[0] = i32::from(layer.fx.shadow.is_none());
                uniforms.shape = [shape.w * k, shape.h * k, shape.radius * k, shape.border * k];
                uniforms.border = [
                    ((shape.border_rgb >> 16) & 0xFF) as f32 / 255.0,
                    ((shape.border_rgb >> 8) & 0xFF) as f32 / 255.0,
                    (shape.border_rgb & 0xFF) as f32 / 255.0,
                    1.0,
                ];
            }
            if let Some((clear, opaque)) = layer.fx.fade
                && (opaque - clear).abs() > 0.0001
            {
                uniforms.fx[0] = 2;
                uniforms.shape[0] = clear;
                uniforms.shape[1] = (opaque - clear).recip();
            }
            if let Some((progress, softness)) = layer.fx.luma_wipe {
                uniforms.fx[0] = 3;
                uniforms.shape[0] = progress;
                uniforms.shape[1] = softness;
            }
            if let Some((blur, alpha)) = layer.fx.shadow {
                uniforms.fx[2] = 1;
                uniforms.quad[2] = blur * k;
                uniforms.quad[3] = alpha;
            }

            match &layer.content {
                LayerContent::Color(rgb) => {
                    uniforms.color = [
                        ((rgb >> 16) & 0xFF) as f32 / 255.0,
                        ((rgb >> 8) & 0xFF) as f32 / 255.0,
                        (rgb & 0xFF) as f32 / 255.0,
                        1.0,
                    ];
                    let person_view = layer.fx.person.as_ref().and_then(|mask| {
                        let lock = mask.lock_read()?;
                        let plane = lock.plane(0)?;
                        let view = self.upload_person_slot(&plane)?;
                        uniforms.fx[1] = 1;
                        Some(view)
                    });
                    let textures_bg = match person_view.as_ref() {
                        Some(pv) => self.make_texture_bind_group(None, None, Some(pv)),
                        None => self.res.inner.dummy_bg.clone(),
                    };
                    prepared.push(PreparedDraw { uniforms, textures_bg });
                }
                LayerContent::Rendered(RenderedTarget::Bgra(rt), _) => {
                    uniforms.modes[0] = 1;
                    let person_view = layer.fx.person.as_ref().and_then(|mask| {
                        let lock = mask.lock_read()?;
                        let plane = lock.plane(0)?;
                        let view = self.upload_person_slot(&plane)?;
                        uniforms.fx[1] = 1;
                        Some(view)
                    });
                    let textures_bg = match person_view.as_ref() {
                        Some(pv) => self.make_texture_bind_group(Some(&rt.view), None, Some(pv)),
                        None => rt.bg.clone(),
                    };
                    prepared.push(PreparedDraw { uniforms, textures_bg });
                }
                LayerContent::Rendered(RenderedTarget::Nv12(rt), format) => {
                    uniforms.set_nv12(!format.bt709, format.video_range, false);
                    let person_view = layer.fx.person.as_ref().and_then(|mask| {
                        let lock = mask.lock_read()?;
                        let plane = lock.plane(0)?;
                        let view = self.upload_person_slot(&plane)?;
                        uniforms.fx[1] = 1;
                        Some(view)
                    });
                    let textures_bg = match person_view.as_ref() {
                        Some(pv) => self.make_texture_bind_group(Some(&rt.y.view), Some(&rt.cbcr.view), Some(pv)),
                        None => rt.bg.clone(),
                    };
                    prepared.push(PreparedDraw { uniforms, textures_bg });
                }
                LayerContent::Frame(LayerFrame::Raster(raster)) => {
                    let cached = match raster.texture.get() {
                        Some(cached) => cached,
                        None => {
                            let Some(lock) = raster.buffer.lock_read() else { continue };
                            let Some(plane) = lock.plane(0) else { continue };
                            let Some(up) =
                                self.upload_plane_new(&plane, wgpu::TextureFormat::Bgra8Unorm, "compositor-raster-bgra")
                            else {
                                continue;
                            };
                            let bg = self.make_texture_bind_group(Some(&up.view), None, None);
                            let _ = raster.texture.set(CachedRasterTexture { _texture: up.texture, view: up.view, bg });
                            let Some(cached) = raster.texture.get() else { continue };
                            cached
                        }
                    };
                    uniforms.modes[0] = 1;
                    let person_view = layer.fx.person.as_ref().and_then(|mask| {
                        let lock = mask.lock_read()?;
                        let plane = lock.plane(0)?;
                        let view = self.upload_person_slot(&plane)?;
                        uniforms.fx[1] = 1;
                        Some(view)
                    });
                    let textures_bg = match person_view.as_ref() {
                        Some(pv) => self.make_texture_bind_group(Some(&cached.view), None, Some(pv)),
                        None => cached.bg.clone(),
                    };
                    prepared.push(PreparedDraw { uniforms, textures_bg });
                }
                LayerContent::Frame(LayerFrame::Live(frame, _)) => match frame.pixel_format() {
                    Some(PixelFormat::Bgra8) => {
                        let person_id = layer.fx.person.as_ref().map_or(0, |m| m.frame_id());
                        let person_lock = layer.fx.person.as_ref().and_then(|m| m.lock_read());
                        let person_plane = person_lock.as_ref().and_then(|l| l.plane(0));
                        if person_plane.is_some() {
                            uniforms.fx[1] = 1;
                        }
                        #[cfg(target_os = "linux")]
                        let dmabuf_bg = frame.dmabuf().and_then(|dmabuf| {
                            self.upload_dmabuf_slot(dmabuf, person_plane.as_ref().map(|p| (person_id, p)))
                        });
                        #[cfg(not(target_os = "linux"))]
                        let dmabuf_bg: Option<wgpu::BindGroup> = None;

                        let textures_bg = match dmabuf_bg {
                            Some(bg) => bg,
                            None => {
                                let Some(lock) = frame.lock_read() else { continue };
                                let Some(plane) = lock.plane(0) else { continue };
                                let Some(bg) = self.upload_live_slot(
                                    frame.frame_id(),
                                    &plane,
                                    wgpu::TextureFormat::Bgra8Unorm,
                                    "compositor-live-bgra",
                                    None,
                                    person_plane.as_ref().map(|p| (person_id, p)),
                                ) else {
                                    continue;
                                };
                                bg
                            }
                        };
                        uniforms.modes[0] = 1;
                        uniforms.modes[1] =
                            1 | (i32::from(frame.is_p3()) << 1) | (i32::from(frame.is_opaque()) << 2);
                        prepared.push(PreparedDraw { uniforms, textures_bg });
                    }
                    Some(PixelFormat::Nv12) => {
                        let Some(lock) = frame.lock_read() else { continue };
                        let (Some(py), Some(pc)) = (lock.plane(0), lock.plane(1)) else { continue };
                        let person_id = layer.fx.person.as_ref().map_or(0, |m| m.frame_id());
                        let person_lock = layer.fx.person.as_ref().and_then(|m| m.lock_read());
                        let person_plane = person_lock.as_ref().and_then(|l| l.plane(0));
                        if person_plane.is_some() {
                            uniforms.fx[1] = 1;
                        }
                        let Some(textures_bg) = self.upload_live_slot(
                            frame.frame_id(),
                            &py,
                            wgpu::TextureFormat::R8Unorm,
                            "compositor-live-y",
                            Some((&pc, wgpu::TextureFormat::Rg8Unorm, "compositor-live-cbcr")),
                            person_plane.as_ref().map(|p| (person_id, p)),
                        ) else {
                            continue;
                        };
                        let video_range = !frame.color_matrix().is_full_range();
                        uniforms.set_nv12(frame.is_bt601(), video_range, frame.is_p3());
                        prepared.push(PreparedDraw { uniforms, textures_bg });
                    }
                    other => {
                        if !self.warned_format {
                            self.warned_format = true;
                            log::warn!("Formato de píxel no soportado en una fuente wgpu: {other:?}");
                        }
                    }
                },
            }
        }
        (bg_rgb, prepared)
    }

    fn encode_bgra(
        &mut self,
        layers: &[Layer],
        width: u32,
        height: u32,
        encoder: &mut wgpu::CommandEncoder,
    ) -> CachedRenderTarget {
        let (bg_rgb, prepared) = self.prepare_draws(layers, width);
        let target = self.acquire_bgra_target(width, height);
        let clear = wgpu::Color {
            r: f64::from((bg_rgb >> 16) & 0xFF) / 255.0,
            g: f64::from((bg_rgb >> 8) & 0xFF) / 255.0,
            b: f64::from(bg_rgb & 0xFF) / 255.0,
            a: 1.0,
        };

        let mut offsets = Vec::with_capacity(prepared.len());
        for draw in &prepared {
            let mut u = draw.uniforms;
            u.modes[2] = 0; // BGRA8
            u.modes[3] = 0;
            offsets.push(self.push_uniform(&u));
        }

        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("compositor-pass-bgra"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &target.view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(clear), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.res.inner.pipeline_bgra);
        for (draw, offset) in prepared.iter().zip(offsets) {
            pass.set_bind_group(0, &self.uniform_bg, &[offset]);
            pass.set_bind_group(1, &draw.textures_bg, &[]);
            pass.draw(0..6, 0..1);
        }
        drop(pass);
        target
    }

    fn encode_nv12(
        &mut self,
        layers: &[Layer],
        width: u32,
        height: u32,
        format: Format,
        encoder: &mut wgpu::CommandEncoder,
    ) -> CachedNv12Target {
        let (bg_rgb, prepared) = self.prepare_draws(layers, width);
        let target = self.acquire_nv12_target(width, height);

        let flags = i32::from(format.bt709) | (i32::from(format.video_range) << 1);
        let [bg_y, bg_cb, bg_cr] = format.background(bg_rgb);

        let mut offsets_y = Vec::with_capacity(prepared.len());
        let mut offsets_c = Vec::with_capacity(prepared.len());
        for draw in &prepared {
            let mut uy = draw.uniforms;
            uy.modes[2] = 1;
            uy.modes[3] = flags;
            offsets_y.push(self.push_uniform(&uy));

            let mut uc = draw.uniforms;
            uc.modes[2] = 2;
            uc.modes[3] = flags;
            offsets_c.push(self.push_uniform(&uc));
        }

        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("compositor-pass-y"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target.y.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color { r: bg_y, g: 0.0, b: 0.0, a: 1.0 }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.res.inner.pipeline_y);
            for (draw, offset) in prepared.iter().zip(offsets_y) {
                pass.set_bind_group(0, &self.uniform_bg, &[offset]);
                pass.set_bind_group(1, &draw.textures_bg, &[]);
                pass.draw(0..6, 0..1);
            }
        }

        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("compositor-pass-cbcr"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target.cbcr.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color { r: bg_cb, g: bg_cr, b: 0.0, a: 1.0 }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.res.inner.pipeline_cbcr);
            for (draw, offset) in prepared.iter().zip(offsets_c) {
                pass.set_bind_group(0, &self.uniform_bg, &[offset]);
                pass.set_bind_group(1, &draw.textures_bg, &[]);
                pass.draw(0..6, 0..1);
            }
        }

        target
    }

    fn encode_target(
        &mut self,
        layers: &[Layer],
        target: Target,
        encoder: &mut wgpu::CommandEncoder,
    ) -> Option<(RenderedTarget, u32, u32)> {
        let (w, h) = self.target_dimensions(target)?;
        let rendered = match target {
            Target::Program => RenderedTarget::Nv12(self.encode_nv12(layers, w, h, target.format(), encoder)),
            Target::Preview(..) => RenderedTarget::Bgra(self.encode_bgra(layers, w, h, encoder)),
        };
        Some((rendered, w, h))
    }

    fn enqueue_texture_readback(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        tex: &wgpu::Texture,
        width: u32,
        height: u32,
        bytes_per_pixel: u32,
        label: &str,
    ) -> (wgpu::Buffer, u32) {
        let unpadded_bpr = width * bytes_per_pixel;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded_bpr = unpadded_bpr.div_ceil(align) * align;
        let size = u64::from(padded_bpr) * u64::from(height);
        let staging = self.acquire_staging_buffer(size, label);
        encoder.copy_texture_to_buffer(
            tex.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bpr),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        (staging, padded_bpr)
    }

    #[allow(clippy::too_many_arguments)]
    fn commit_encoded(
        &mut self,
        rendered: RenderedTarget,
        width: u32,
        height: u32,
        target: Target,
        preview_size: Option<(u32, u32)>,
        mut encoder: wgpu::CommandEncoder,
        started: Instant,
    ) -> Option<WgpuPendingRender> {
        let preview = preview_size.map(|(pw, ph)| {
            let (pw, ph) = (pw.max(2) & !1, ph.max(2) & !1);
            let layer = Layer {
                content: LayerContent::Rendered(rendered.clone(), target.format()),
                x: 0.0,
                y: 0.0,
                w: self.canvas.0.max(1) as f32,
                h: self.canvas.1.max(1) as f32,
                opacity: 1.0,
                region: FULL_REGION,
                fx: Default::default(),
            };
            let preview_tex = self.encode_bgra(&[layer], pw, ph, &mut encoder);
            let (staging, bytes_per_row) =
                self.enqueue_texture_readback(&mut encoder, &preview_tex.texture, pw, ph, 4, "compositor-readback-preview");
            BgraReadback { staging, width: pw, height: ph, bytes_per_row }
        });

        let output = match rendered {
            RenderedTarget::Bgra(rt) => {
                let (staging, bytes_per_row) =
                    self.enqueue_texture_readback(&mut encoder, &rt.texture, width, height, 4, "compositor-readback-bgra");
                OutputReadback::Bgra(BgraReadback { staging, width, height, bytes_per_row })
            }
            RenderedTarget::Nv12(rt) => {
                let (staging_y, y_bpr) =
                    self.enqueue_texture_readback(&mut encoder, &rt.y.texture, width, height, 1, "compositor-readback-y");
                let (staging_cbcr, c_bpr) = self.enqueue_texture_readback(
                    &mut encoder,
                    &rt.cbcr.texture,
                    width / 2,
                    height / 2,
                    2,
                    "compositor-readback-cbcr",
                );
                OutputReadback::Nv12 { staging_y, staging_cbcr, width, height, y_bpr, c_bpr }
            }
        };

        if !self.uniform_staging.is_empty() {
            self.res.inner.queue.write_buffer(&self.uniform_buf, 0, &self.uniform_staging);
        }
        let submission = self.res.inner.queue.submit(std::iter::once(encoder.finish()));

        // Inicia `map_async` inmediatamente tras enviar a la GPU para que el mapeo esté listo
        // al completar el frame (cero espera cuando se solapa con el siguiente tick en doble búfer).
        let mut pending_maps = Vec::with_capacity(3);
        let request_map = |buf: &wgpu::Buffer, out: &mut Vec<std::sync::mpsc::Receiver<Result<(), wgpu::BufferAsyncError>>>| {
            let (tx, rx) = std::sync::mpsc::channel();
            buf.slice(..).map_async(wgpu::MapMode::Read, move |res| {
                let _ = tx.send(res);
            });
            out.push(rx);
        };
        match &output {
            OutputReadback::Bgra(rb) => request_map(&rb.staging, &mut pending_maps),
            OutputReadback::Nv12 { staging_y, staging_cbcr, .. } => {
                request_map(staging_y, &mut pending_maps);
                request_map(staging_cbcr, &mut pending_maps);
            }
        }
        if let Some(prev) = &preview {
            request_map(&prev.staging, &mut pending_maps);
        }

        Some(WgpuPendingRender { output, preview, submission, pending_maps, started })
    }

    fn readback_bgra(&mut self, rb: BgraReadback, use_preview_pool: bool) -> Option<PixelBuffer> {
        let pool = if use_preview_pool { &mut self.preview_pool } else { &mut self.out_pool };
        if pool.as_ref().is_none_or(|p| {
            p.width() != rb.width || p.height() != rb.height || p.pixel_format() != PixelFormat::Bgra8
        }) {
            *pool = FrameBufferPool::new(rb.width, rb.height, PixelFormat::Bgra8, ColorMatrix::Bt601Full);
        }
        let Some(mut frame) = pool.as_ref().and_then(FrameBufferPool::next_mut).or_else(|| {
            FrameBufferMut::new(rb.width, rb.height, PixelFormat::Bgra8, ColorMatrix::Bt601Full)
        }) else {
            rb.staging.unmap();
            self.recycle_staging_buffer(rb.staging);
            return None;
        };
        let copied = {
            let slice = rb.staging.slice(..);
            match slice.get_mapped_range() {
                Ok(mapped) => {
                    if let Some(mut lock) = frame.lock()
                        && let Some(mut plane) = lock.plane_mut(0)
                    {
                        let row_bytes = (rb.width as usize) * 4;
                        let src_bpr = rb.bytes_per_row as usize;
                        let h = rb.height as usize;
                        let total = src_bpr.saturating_mul(h);
                        if src_bpr == plane.stride && mapped.len() >= total && plane.data.len() >= total {
                            plane.data[..total].copy_from_slice(&mapped[..total]);
                        } else {
                            for y in 0..h {
                                let src = &mapped[y * src_bpr..y * src_bpr + row_bytes];
                                plane.row_mut(y, row_bytes).copy_from_slice(src);
                            }
                        }
                        true
                    } else {
                        false
                    }
                }
                Err(_) => false,
            }
        };
        rb.staging.unmap();
        self.recycle_staging_buffer(rb.staging);
        copied.then(|| frame.into_shared())
    }

    fn readback_nv12(
        &mut self,
        staging_y: wgpu::Buffer,
        staging_cbcr: wgpu::Buffer,
        width: u32,
        height: u32,
        y_bpr: u32,
        c_bpr: u32,
    ) -> Option<PixelBuffer> {
        if self.out_pool.as_ref().is_none_or(|p| {
            p.width() != width || p.height() != height || p.pixel_format() != PixelFormat::Nv12
        }) {
            self.out_pool = FrameBufferPool::new(width, height, PixelFormat::Nv12, ColorMatrix::Bt709Video);
        }
        let Some(mut frame) = self.out_pool.as_ref().and_then(FrameBufferPool::next_mut).or_else(|| {
            FrameBufferMut::new(width, height, PixelFormat::Nv12, ColorMatrix::Bt709Video)
        }) else {
            staging_y.unmap();
            staging_cbcr.unmap();
            self.recycle_staging_buffer(staging_y);
            self.recycle_staging_buffer(staging_cbcr);
            return None;
        };
        let copied = match (staging_y.slice(..).get_mapped_range(), staging_cbcr.slice(..).get_mapped_range()) {
            (Ok(map_y), Ok(map_c)) => {
                if let Some(mut lock) = frame.lock() {
                    let ok_y = if let Some(mut py) = lock.plane_mut(0) {
                        let row_bytes = width as usize;
                        let src_bpr = y_bpr as usize;
                        let h = height as usize;
                        let total = src_bpr.saturating_mul(h);
                        if src_bpr == py.stride && map_y.len() >= total && py.data.len() >= total {
                            py.data[..total].copy_from_slice(&map_y[..total]);
                        } else {
                            for y in 0..h {
                                py.row_mut(y, row_bytes).copy_from_slice(&map_y[y * src_bpr..y * src_bpr + row_bytes]);
                            }
                        }
                        true
                    } else {
                        false
                    };
                    let ok_c = if let Some(mut pc) = lock.plane_mut(1) {
                        let cw = (width / 2) as usize;
                        let ch = (height / 2) as usize;
                        let row_bytes = cw * 2;
                        let src_bpr = c_bpr as usize;
                        let total = src_bpr.saturating_mul(ch);
                        if src_bpr == pc.stride && map_c.len() >= total && pc.data.len() >= total {
                            pc.data[..total].copy_from_slice(&map_c[..total]);
                        } else {
                            for y in 0..ch {
                                pc.row_mut(y, row_bytes).copy_from_slice(&map_c[y * src_bpr..y * src_bpr + row_bytes]);
                            }
                        }
                        true
                    } else {
                        false
                    };
                    ok_y && ok_c
                } else {
                    false
                }
            }
            _ => false,
        };
        staging_y.unmap();
        staging_cbcr.unmap();
        self.recycle_staging_buffer(staging_y);
        self.recycle_staging_buffer(staging_cbcr);
        copied.then(|| frame.into_shared())
    }
}

impl CompositorBackend for WgpuBackend {
    type Resources = WgpuResources;
    type Rendered = RenderedTarget;
    type RasterTexture = CachedRasterTexture;
    type Pending = WgpuPendingRender;

    fn prepare() -> Option<Self::Resources> {
        WgpuResources::prepare()
    }

    fn new(resources: Self::Resources) -> Self {
        let (uniform_buf, uniform_bg) = Self::create_uniform_buffer(&resources.inner, INITIAL_UNIFORM_SLOTS);
        let stride = resources.inner.uniform_stride;
        Self {
            res: resources,
            canvas: (0, 0),
            out_pool: None,
            preview_pool: None,
            uniform_buf,
            uniform_bg,
            uniform_capacity: INITIAL_UNIFORM_SLOTS,
            uniform_staging: Vec::with_capacity(INITIAL_UNIFORM_SLOTS * stride),
            live_slots: Vec::new(),
            live_slot_cursor: 0,
            #[cfg(target_os = "linux")]
            dmabuf_cache: Vec::with_capacity(MAX_CACHED_DMABUF_TEXTURES),
            #[cfg(target_os = "linux")]
            dmabuf_frame_seq: 0,
            person_slots: Vec::new(),
            person_slot_cursor: 0,
            bgra_targets: Vec::new(),
            nv12_targets: Vec::new(),
            staging_pool: Vec::new(),
            warned_format: false,
        }
    }

    fn renderer(&self) -> Renderer {
        Renderer::Wgpu {
            name: self.res.inner.adapter_name.clone(),
            backend: self.res.inner.adapter_backend.clone(),
        }
    }

    fn set_canvas(&mut self, width: u32, height: u32) {
        if self.canvas != (width, height) {
            self.canvas = (width, height);
            self.out_pool = None;
            self.nv12_targets.clear();
            self.bgra_targets.clear();
            self.staging_pool.clear();
        }
    }

    fn release_unused_pools(&mut self, program: bool, preview: bool) {
        if !program {
            self.out_pool = None;
            self.nv12_targets.clear();
        }
        if !preview {
            self.preview_pool = None;
            self.bgra_targets.clear();
        }
        if !program || !preview {
            self.staging_pool.clear();
        }
        #[cfg(target_os = "linux")]
        if !program && !preview {
            self.dmabuf_cache.clear();
        }
    }

    fn finish_transition(&self) {
        for pool in self.out_pool.iter().chain(&self.preview_pool) {
            pool.release_unused();
        }
    }

    fn share_with(&mut self, _other: &Self) {}

    fn submit_frame(
        &mut self,
        layers: &[Layer],
        target: Target,
        preview_size: Option<(u32, u32)>,
    ) -> Option<Self::Pending> {
        let started = Instant::now();
        self.reset_frame_caches();
        self.uniform_staging.clear();
        self.ensure_uniform_capacity(layers.len().saturating_mul(2).saturating_add(4));
        let mut encoder = self.res.inner.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("compositor-frame"),
        });
        let (rendered, width, height) = self.encode_target(layers, target, &mut encoder)?;
        self.commit_encoded(rendered, width, height, target, preview_size, encoder, started)
    }

    fn submit_transition(
        &mut self,
        first: &[Layer],
        second: Option<&[Layer]>,
        effect: &super::TransitionEffect,
        target: Target,
        preview_size: Option<(u32, u32)>,
    ) -> Option<Self::Pending> {
        let started = Instant::now();
        self.reset_frame_caches();
        let total_layers = first.len() + second.map_or(0, |s| s.len()) + 4;
        self.uniform_staging.clear();
        self.ensure_uniform_capacity(total_layers.saturating_mul(2).saturating_add(4));
        let mut encoder = self.res.inner.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("compositor-transition"),
        });
        let (first_rendered, _, _) = self.encode_target(first, target, &mut encoder)?;
        let second_rendered = match second {
            Some(layers) => Some(self.encode_target(layers, target, &mut encoder)?.0),
            None => None,
        };
        let format = target.format();
        let blend_layers = super::build_transition_layers(
            LayerContent::Rendered(first_rendered, format),
            second_rendered.map(|tex| LayerContent::Rendered(tex, format)),
            self.canvas,
            effect,
        );
        let (final_rendered, width, height) = self.encode_target(&blend_layers, target, &mut encoder)?;
        self.commit_encoded(final_rendered, width, height, target, preview_size, encoder, started)
    }

    fn complete_render(&mut self, pending: Self::Pending) -> Option<(PixelBuffer, Option<PixelBuffer>)> {
        // Primero comprobación no bloqueante: en doble búfer el frame N-1 ya terminó durante el sleep.
        let _ = self.res.inner.device.poll(wgpu::PollType::Poll);
        let mut remaining = Vec::new();
        for rx in pending.pending_maps {
            match rx.try_recv() {
                Ok(Ok(())) => {}
                Ok(Err(_)) | Err(std::sync::mpsc::TryRecvError::Disconnected) => return None,
                Err(std::sync::mpsc::TryRecvError::Empty) => remaining.push(rx),
            }
        }
        if !remaining.is_empty() {
            let _ = self.res.inner.device.poll(wgpu::PollType::Wait {
                submission_index: Some(pending.submission),
                timeout: None,
            });
            for rx in remaining {
                rx.recv().ok().and_then(Result::ok)?;
            }
        }

        let has_preview = pending.preview.is_some();
        let out_frame = match pending.output {
            OutputReadback::Bgra(rb) => self.readback_bgra(rb, true)?,
            OutputReadback::Nv12 { staging_y, staging_cbcr, width, height, y_bpr, c_bpr } => {
                self.readback_nv12(staging_y, staging_cbcr, width, height, y_bpr, c_bpr)?
            }
        };
        let preview_frame = match pending.preview {
            Some(rb) => Some(self.readback_bgra(rb, true)?),
            None => None,
        };

        if MEASURE_METAL.load(Relaxed) {
            METAL_NS.fetch_add(pending.started.elapsed().as_nanos() as u64, Relaxed);
            if has_preview {
                SCALED_PREVIEWS.fetch_add(1, Relaxed);
            }
        }

        Some((out_frame, preview_frame))
    }
}
