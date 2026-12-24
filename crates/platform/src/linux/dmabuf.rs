//! Importación zero-copy de fotogramas Linux `DMA-BUF` (PipeWire/Wayland) directamente en `wgpu` (Vulkan).
//!
//! Cuando KWin / Mutter / Hyprland entregan un búfer `SPA_DATA_DmaBuf` con un modificador DRM
//! monoplano soportado por la GPU Vulkan, este módulo encapsula el descriptor sin `mmap` ni copias
//! CPU y lo importa directamente como `wgpu::Texture` mediante `VK_EXT_external_memory_dma_buf` y
//! `VK_EXT_image_drm_format_modifier`.

use crate::frame::cpu::{CpuFrame, CpuFrameMut};
use crate::frame::{ColorMatrix, PixelFormat};
use ash::vk;
use libc::c_int;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

/// Modificador DRM lineal estándar (`DRM_FORMAT_MOD_LINEAR`).
pub const DRM_FORMAT_MOD_LINEAR: u64 = 0;

/// Bit alto reservado para IDs de fotogramas DMA-BUF (evita colisión con `CpuFrame`).
static NEXT_DMABUF_FRAME_ID: AtomicU64 = AtomicU64::new((1u64 << 63) | 1);

/// Modificadores DRM monoplanos soportados por el dispositivo Vulkan activo para `BGRA8`/`BGRx`.
static SUPPORTED_MODIFIERS: OnceLock<RwLock<Vec<u64>>> = OnceLock::new();
static MODIFIERS_READY: OnceLock<(Mutex<bool>, Condvar)> = OnceLock::new();

fn modifiers_store() -> &'static RwLock<Vec<u64>> {
    SUPPORTED_MODIFIERS.get_or_init(|| RwLock::new(Vec::new()))
}

fn modifiers_ready() -> &'static (Mutex<bool>, Condvar) {
    MODIFIERS_READY.get_or_init(|| (Mutex::new(false), Condvar::new()))
}

fn mark_modifiers_ready() {
    let (lock, cv) = modifiers_ready();
    if let Ok(mut ready) = lock.lock() {
        *ready = true;
        cv.notify_all();
    }
}

/// Espera brevemente a que `WgpuResources::prepare` registre los modificadores Vulkan DMA-BUF
/// antes de conectar PipeWire, evitando condiciones de carrera en el arranque.
pub fn wait_for_vulkan_dmabuf_modifiers(timeout: Duration) -> Vec<u64> {
    if dmabuf_disabled() {
        return Vec::new();
    }
    let (lock, cv) = modifiers_ready();
    if let Ok(mut ready) = lock.lock() {
        let deadline = Instant::now() + timeout;
        while !*ready {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                break;
            }
            match cv.wait_timeout(ready, rem) {
                Ok((guard, res)) => {
                    ready = guard;
                    if res.timed_out() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    }
    supported_dmabuf_modifiers()
}

/// Comprueba si el usuario desactivó explícitamente el transporte DMA-BUF zero-copy.
pub fn dmabuf_disabled() -> bool {
    static DISABLED: OnceLock<bool> = OnceLock::new();
    *DISABLED.get_or_init(|| std::env::var("STREAMO_DISABLE_DMABUF").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true")))
}

/// Consulta los modificadores DRM monoplanos compatibles con muestreo Vulkan (`BGRA8`)
/// en `adapter` y los registra globalmente para la negociación `SPA_PARAM_EnumFormat` de PipeWire.
pub fn register_vulkan_dmabuf_modifiers(adapter: &wgpu::Adapter) -> Vec<u64> {
    if dmabuf_disabled() {
        log::info!("PipeWire DMA-BUF zero-copy desactivado por STREAMO_DISABLE_DMABUF");
        mark_modifiers_ready();
        return Vec::new();
    }
    if !adapter.features().contains(wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF) {
        log::info!("Adaptador Vulkan sin VULKAN_EXTERNAL_MEMORY_DMA_BUF; se usará MemFd");
        mark_modifiers_ready();
        return Vec::new();
    }

    // SAFETY: `adapter` es un `wgpu::Adapter` válido y no retenemos ninguna referencia HAL fuera del bloque.
    let modifiers = unsafe {
        adapter.as_hal::<wgpu::hal::api::Vulkan>().map(|hal_adapter| {
            let instance = hal_adapter.shared_instance().raw_instance();
            let phd = hal_adapter.raw_physical_device();

            // Primera llamada: obtener la cantidad de modificadores DRM disponibles.
            let mut mod_list = vk::DrmFormatModifierPropertiesListEXT::default();
            let mut props2 = vk::FormatProperties2::default().push_next(&mut mod_list);
            // SAFETY: `phd` e `instance` son handles Vulkan válidos vivos durante `hal_adapter`.
            instance.get_physical_device_format_properties2(phd, vk::Format::B8G8R8A8_UNORM, &mut props2);

            let count = mod_list.drm_format_modifier_count as usize;
            if count == 0 {
                return Vec::new();
            }

            let mut entries = vec![vk::DrmFormatModifierPropertiesEXT::default(); count];
            let mut mod_list2 = vk::DrmFormatModifierPropertiesListEXT::default()
                .drm_format_modifier_properties(&mut entries);
            let mut props2_fill = vk::FormatProperties2::default().push_next(&mut mod_list2);
            // SAFETY: `entries` vive durante toda la llamada y su longitud coincide con `count`.
            instance.get_physical_device_format_properties2(phd, vk::Format::B8G8R8A8_UNORM, &mut props2_fill);

            let filled = (mod_list2.drm_format_modifier_count as usize).min(entries.len());
            let mut supported = Vec::new();
            for entry in &entries[..filled] {
                // `wgpu_hal::vulkan::Device::texture_from_dmabuf_fd` soporta DMA-BUFs monoplanos.
                if entry.drm_format_modifier_plane_count == 1
                    && entry
                        .drm_format_modifier_tiling_features
                        .contains(vk::FormatFeatureFlags::SAMPLED_IMAGE)
                {
                    supported.push(entry.drm_format_modifier);
                }
            }
            // Priorizamos modificadores nativos (tiled VRAM sin detiling) dejando LINEAR al final.
            supported.sort_by_key(|&m| if m == DRM_FORMAT_MOD_LINEAR { 1u8 } else { 0u8 });
            supported.dedup();
            supported
        })
    }
    .unwrap_or_default();

    if let Ok(mut guard) = modifiers_store().write() {
        *guard = modifiers.clone();
    }
    mark_modifiers_ready();
    if !modifiers.is_empty() {
        let has_linear = modifiers.contains(&DRM_FORMAT_MOD_LINEAR);
        log::info!(
            "Vulkan DMA-BUF zero-copy listo: {} modificadores DRM monoplanos (linear={has_linear})",
            modifiers.len()
        );
    }
    modifiers
}

/// Devuelve la lista registrada de modificadores DRM monoplanos compatibles con Vulkan.
pub fn supported_dmabuf_modifiers() -> Vec<u64> {
    if dmabuf_disabled() {
        return Vec::new();
    }
    modifiers_store().read().map(|g| g.clone()).unwrap_or_default()
}

/// Clave estable que identifica la memoria DMA-BUF subyacente y su layout para cachear
/// texturas Vulkan importadas cuando PipeWire recicla los mismos `spa_buffer`s.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DmaBufCacheKey {
    pub dev: u64,
    pub ino: u64,
    pub buffer_id: u64,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub offset: u32,
    pub drm_modifier: u64,
    pub format: PixelFormat,
}

fn fd_dev_ino(raw_fd: c_int) -> (u64, u64) {
    let mut st = std::mem::MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: `raw_fd` es un descriptor de archivo abierto válido y `st.as_mut_ptr()` apunta a `libc::stat`.
    if unsafe { libc::fstat(raw_fd, st.as_mut_ptr()) } == 0 {
        // SAFETY: `fstat` devolvió 0, inicializando por completo la estructura `libc::stat`.
        let st = unsafe { st.assume_init() };
        if st.st_ino != 0 {
            #[allow(clippy::unnecessary_cast)]
            return (st.st_dev as u64, st.st_ino as u64);
        }
    }
    (0, 0)
}

struct DmaBufInner {
    fd: OwnedFd,
    width: u32,
    height: u32,
    stride: u32,
    offset: u32,
    drm_modifier: u64,
    format: PixelFormat,
    matrix: ColorMatrix,
    opaque: bool,
    frame_id: u64,
    cache_key: Option<DmaBufCacheKey>,
    cpu_fallback: OnceLock<Option<CpuFrame>>,
}

impl std::fmt::Debug for DmaBufInner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DmaBufHandle")
            .field("fd", &self.fd.as_raw_fd())
            .field("width", &self.width)
            .field("height", &self.height)
            .field("stride", &self.stride)
            .field("offset", &self.offset)
            .field("drm_modifier", &format_args!("0x{:x}", self.drm_modifier))
            .field("format", &self.format)
            .field("opaque", &self.opaque)
            .finish()
    }
}

/// Fotograma respaldado por un descriptor `DMA-BUF` en VRAM (sin copia en CPU).
#[derive(Clone, Debug)]
pub struct DmaBufHandle {
    inner: Arc<DmaBufInner>,
}

impl PartialEq for DmaBufHandle {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }
}

impl Eq for DmaBufHandle {}

impl DmaBufHandle {
    /// Duplica un descriptor `DMA-BUF` (`F_DUPFD_CLOEXEC`) y crea un handle gestionado por `Arc`.
    #[allow(clippy::too_many_arguments)]
    pub fn from_raw_fd(
        raw_fd: c_int,
        width: u32,
        height: u32,
        stride: u32,
        offset: u32,
        drm_modifier: u64,
        format: PixelFormat,
        matrix: ColorMatrix,
        opaque: bool,
    ) -> Option<Self> {
        Self::from_raw_fd_with_buffer_id(
            raw_fd,
            0,
            width,
            height,
            stride,
            offset,
            drm_modifier,
            format,
            matrix,
            opaque,
        )
    }

    /// Duplica un descriptor `DMA-BUF` asociando un `buffer_id` estable del productor
    /// (p. ej. `(stream_id, spa_buffer)` en PipeWire) además del `(st_dev, st_ino)` del kernel.
    #[allow(clippy::too_many_arguments)]
    pub fn from_raw_fd_with_buffer_id(
        raw_fd: c_int,
        buffer_id: u64,
        width: u32,
        height: u32,
        stride: u32,
        offset: u32,
        drm_modifier: u64,
        format: PixelFormat,
        matrix: ColorMatrix,
        opaque: bool,
    ) -> Option<Self> {
        if raw_fd < 0 || width == 0 || height == 0 || stride == 0 {
            return None;
        }
        // SAFETY: `raw_fd` es un descriptor de archivo válido durante el callback PipeWire;
        // `F_DUPFD_CLOEXEC` crea una copia independiente con `FD_CLOEXEC`.
        let dup_fd = unsafe { libc::fcntl(raw_fd, libc::F_DUPFD_CLOEXEC, 0) };
        if dup_fd < 0 {
            return None;
        }
        // SAFETY: `dup_fd` es un descriptor recién creado y propiedad exclusiva de este `OwnedFd`.
        let fd = unsafe { OwnedFd::from_raw_fd(dup_fd) };
        let (dev, ino) = fd_dev_ino(fd.as_raw_fd());
        let cache_key = (ino != 0).then_some(DmaBufCacheKey {
            dev,
            ino,
            buffer_id,
            width,
            height,
            stride,
            offset,
            drm_modifier,
            format,
        });
        let frame_id = NEXT_DMABUF_FRAME_ID.fetch_add(1, Ordering::Relaxed);
        Some(Self {
            inner: Arc::new(DmaBufInner {
                fd,
                width,
                height,
                stride,
                offset,
                drm_modifier,
                format,
                matrix,
                opaque,
                frame_id,
                cache_key,
                cpu_fallback: OnceLock::new(),
            }),
        })
    }

    pub fn width(&self) -> usize {
        self.inner.width as usize
    }

    pub fn height(&self) -> usize {
        self.inner.height as usize
    }

    pub fn stride(&self) -> u32 {
        self.inner.stride
    }

    pub fn offset(&self) -> u32 {
        self.inner.offset
    }

    pub fn drm_modifier(&self) -> u64 {
        self.inner.drm_modifier
    }

    pub fn pixel_format(&self) -> PixelFormat {
        self.inner.format
    }

    pub fn color_matrix(&self) -> ColorMatrix {
        self.inner.matrix
    }

    pub fn is_opaque(&self) -> bool {
        self.inner.opaque
    }

    pub fn frame_id(&self) -> u64 {
        self.inner.frame_id
    }

    /// Identidad estable del búfer DMA-BUF para reutilizar la textura Vulkan importada.
    pub fn cache_key(&self) -> Option<DmaBufCacheKey> {
        self.inner.cache_key
    }

    fn dup_owned_fd(&self) -> Option<OwnedFd> {
        // SAFETY: `self.inner.fd` permanece abierto mientras exista `self.inner`.
        let dup_fd = unsafe { libc::fcntl(self.inner.fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        if dup_fd < 0 {
            return None;
        }
        // SAFETY: `dup_fd` es un descriptor recién duplicado y propiedad exclusiva del `OwnedFd`.
        Some(unsafe { OwnedFd::from_raw_fd(dup_fd) })
    }

    /// Respaldo perezoso para lectura CPU (sólo en DMA-BUFs lineales `DRM_FORMAT_MOD_LINEAR`).
    pub(crate) fn cpu_fallback(&self) -> Option<&CpuFrame> {
        self.inner
            .cpu_fallback
            .get_or_init(|| mmap_linear_dmabuf(self))
            .as_ref()
    }
}

/// Importa un `DmaBufHandle` monoplano (`BGRA8` / `BGRx`) como `wgpu::Texture` sin copiar por CPU.
pub fn import_dmabuf_texture(device: &wgpu::Device, handle: &DmaBufHandle) -> Option<wgpu::Texture> {
    if !device.features().contains(wgpu::Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF) {
        return None;
    }
    let wgpu_format = match handle.pixel_format() {
        PixelFormat::Bgra8 => wgpu::TextureFormat::Bgra8Unorm,
        _ => return None,
    };
    let dup_fd = handle.dup_owned_fd()?;
    let extent = wgpu::Extent3d {
        width: handle.inner.width,
        height: handle.inner.height,
        depth_or_array_layers: 1,
    };
    let hal_desc = wgpu::hal::TextureDescriptor {
        label: Some("compositor-dmabuf-bgra"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu_format,
        usage: wgpu::wgt::TextureUses::RESOURCE | wgpu::wgt::TextureUses::COPY_SRC,
        memory_flags: wgpu::hal::MemoryFlags::empty(),
        view_formats: Vec::new(),
    };
    let wgpu_desc = wgpu::TextureDescriptor {
        label: Some("compositor-dmabuf-bgra"),
        size: extent,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu_format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    };

    // SAFETY: `device` soporta `VULKAN_EXTERNAL_MEMORY_DMA_BUF`, `dup_fd` es un DMA-BUF monoplano
    // válido cuyo layout coincide con `handle` (negociado vía PipeWire con modificadores consultados
    // en este mismo adaptador). En caso de error `texture_from_dmabuf_fd` cierra `dup_fd`.
    let hal_tex = unsafe {
        let hal_dev = device.as_hal::<wgpu::hal::api::Vulkan>()?;
        hal_dev
            .texture_from_dmabuf_fd(
                dup_fd,
                &hal_desc,
                handle.drm_modifier(),
                u64::from(handle.stride()),
                u64::from(handle.offset()),
            )
            .ok()?
    };

    // SAFETY: `hal_tex` acaba de ser creado por `hal_dev` en este mismo `device`; los búferes
    // DMA-BUF exportados por compositores Wayland llegan en `VK_IMAGE_LAYOUT_GENERAL`, al que
    // corresponde `TextureUses::COPY_SRC | TextureUses::RESOURCE` en `wgpu-hal`.
    let texture = unsafe {
        device.create_texture_from_hal::<wgpu::hal::api::Vulkan>(
            hal_tex,
            &wgpu_desc,
            wgpu::wgt::TextureUses::COPY_SRC | wgpu::wgt::TextureUses::RESOURCE,
        )
    };
    Some(texture)
}

#[repr(C)]
struct DmaBufSync {
    flags: u64,
}

const DMA_BUF_SYNC_READ: u64 = 1 << 0;
const DMA_BUF_SYNC_START: u64 = 0;
const DMA_BUF_SYNC_END: u64 = 1 << 2;
const DMA_BUF_IOCTL_SYNC: libc::c_ulong = 0x4008_6200;

fn mmap_linear_dmabuf(handle: &DmaBufHandle) -> Option<CpuFrame> {
    if handle.drm_modifier() != DRM_FORMAT_MOD_LINEAR || handle.pixel_format() != PixelFormat::Bgra8 {
        return None;
    }
    let w = handle.inner.width as usize;
    let h = handle.inner.height as usize;
    let stride = handle.inner.stride as usize;
    let offset = handle.inner.offset as usize;
    let row_bytes = w.checked_mul(4)?;
    if stride < row_bytes {
        return None;
    }
    let required = offset.checked_add((h - 1).checked_mul(stride)?.checked_add(row_bytes)?)?;
    let fd = handle.inner.fd.as_raw_fd();

    let sync_start = DmaBufSync { flags: DMA_BUF_SYNC_START | DMA_BUF_SYNC_READ };
    // SAFETY: `fd` es un DMA-BUF abierto válido y `sync_start` coincide con `struct dma_buf_sync`.
    let _ = unsafe { libc::ioctl(fd, DMA_BUF_IOCTL_SYNC, &sync_start) };

    // SAFETY: `fd` es un DMA-BUF válido; mapeamos `required` bytes de sólo lectura.
    let mapped = unsafe { libc::mmap(std::ptr::null_mut(), required, libc::PROT_READ, libc::MAP_SHARED, fd, 0) };
    let out = if mapped != libc::MAP_FAILED && !mapped.is_null() {
        let mut frame = CpuFrameMut::new(handle.inner.width, handle.inner.height, PixelFormat::Bgra8, handle.color_matrix());
        let ok = if let Some(ref mut f) = frame {
            f.set_opaque(handle.is_opaque());
            // SAFETY: `mapped` tiene `required` bytes legibles hasta `munmap`.
            let src = unsafe { std::slice::from_raw_parts((mapped as *const u8).add(offset), required - offset) };
            if let Some(mut lock) = f.lock()
                && let Some(mut plane) = lock.plane_mut(0)
            {
                for y in 0..h {
                    plane.row_mut(y, row_bytes).copy_from_slice(&src[y * stride..y * stride + row_bytes]);
                }
                true
            } else {
                false
            }
        } else {
            false
        };
        // SAFETY: `mapped` y `required` coinciden con el `mmap` anterior.
        unsafe { libc::munmap(mapped, required) };
        if ok { frame.map(CpuFrameMut::into_shared) } else { None }
    } else {
        None
    };

    let sync_end = DmaBufSync { flags: DMA_BUF_SYNC_END | DMA_BUF_SYNC_READ };
    // SAFETY: cierra el acceso CPU sobre el DMA-BUF.
    let _ = unsafe { libc::ioctl(fd, DMA_BUF_IOCTL_SYNC, &sync_end) };
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;

    #[test]
    fn dmabuf_cache_key_is_stable_across_recycled_frames_with_distinct_frame_ids() {
        let path = std::env::temp_dir().join(format!("streamo-dmabuf-key-test-{}.bin", std::process::id()));
        let file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&path)
            .expect("create temp fd");
        let raw = file.as_raw_fd();

        let a = DmaBufHandle::from_raw_fd_with_buffer_id(
            raw,
            0x1234,
            1920,
            1080,
            7680,
            0,
            DRM_FORMAT_MOD_LINEAR,
            PixelFormat::Bgra8,
            ColorMatrix::Bt709Video,
            true,
        )
        .expect("handle a");
        let b = DmaBufHandle::from_raw_fd_with_buffer_id(
            raw,
            0x1234,
            1920,
            1080,
            7680,
            0,
            DRM_FORMAT_MOD_LINEAR,
            PixelFormat::Bgra8,
            ColorMatrix::Bt709Video,
            true,
        )
        .expect("handle b");
        let resized = DmaBufHandle::from_raw_fd_with_buffer_id(
            raw,
            0x1234,
            1280,
            720,
            5120,
            0,
            DRM_FORMAT_MOD_LINEAR,
            PixelFormat::Bgra8,
            ColorMatrix::Bt709Video,
            true,
        )
        .expect("handle resized");

        assert_ne!(a.frame_id(), b.frame_id(), "cada frame debe mantener frame_id único");
        assert_ne!(a, b, "Arc::ptr_eq sigue distinguiendo fotogramas");
        assert!(a.cache_key().is_some());
        assert_eq!(a.cache_key(), b.cache_key(), "el mismo búfer reciclado comparte cache_key");
        assert_ne!(a.cache_key(), resized.cache_key(), "un cambio de geometría invalida la clave");

        drop(file);
        let _ = std::fs::remove_file(path);
    }
}
