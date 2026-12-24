//! Abstracción OS-agnóstica de buffers de fotogramas (`FrameBuffer`), formatos
//! de píxel (`PixelFormat`) y pools de buffers.
//!
//! - En **macOS**, `FrameBuffer` envuelve un `CVPixelBuffer` sin copia,
//!   preservando el intercambio por `IOSurface` con Metal, VideoToolbox y GPUI.
//! - En **Linux** y **Windows**, `FrameBuffer` se respalda con buffers de bytes
//!   gestionados por `Arc` con reciclaje en pool (ampliable más adelante a
//!   DMA-BUF en Linux y handles compartidos DXGI en Windows).

/// Formato de píxel soportado de forma multiplataforma.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PixelFormat {
    /// BGRA empaquetado de 32 bits (8 bits por canal).
    Bgra8,
    /// YCbCr 4:2:0 bi-planar de 8 bits (plano 0: luma Y; plano 1: croma UV intercalado).
    Nv12,
    /// Un solo canal de 8 bits (máscaras de segmentación / escala de grises).
    R8,
}

impl PixelFormat {
    /// Indica si el formato almacena los datos en múltiples planos.
    pub const fn is_planar(self) -> bool {
        matches!(self, Self::Nv12)
    }

    /// Número de planos del formato.
    pub const fn plane_count(self) -> usize {
        match self {
            Self::Bgra8 | Self::R8 => 1,
            Self::Nv12 => 2,
        }
    }

    /// Dimensiones `(ancho_en_muestras, alto_en_filas, bytes_mínimos_por_fila)` del plano `plane`.
    pub fn plane_dimensions(self, width: usize, height: usize, plane: usize) -> Option<(usize, usize, usize)> {
        match (self, plane) {
            (Self::Bgra8, 0) => Some((width, height, width.checked_mul(4)?)),
            (Self::R8, 0) => Some((width, height, width)),
            (Self::Nv12, 0) => Some((width, height, width)),
            (Self::Nv12, 1) => {
                let cw = width.div_ceil(2);
                let ch = height.div_ceil(2);
                Some((cw, ch, cw.checked_mul(2)?))
            }
            _ => None,
        }
    }

    /// Constante CoreVideo (`OSType`) equivalente para esta combinación de formato y matriz.
    #[cfg(target_os = "macos")]
    pub fn to_cv_pixel_format(self, matrix: ColorMatrix) -> u32 {
        use objc2_core_video::{
            kCVPixelFormatType_32BGRA, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
            kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, kCVPixelFormatType_OneComponent8,
        };
        match self {
            Self::Bgra8 => kCVPixelFormatType_32BGRA,
            Self::Nv12 => match matrix {
                ColorMatrix::Bt601Full => kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
                ColorMatrix::Bt709Video => kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            },
            Self::R8 => kCVPixelFormatType_OneComponent8,
        }
    }

    /// Convierte un FourCC de CoreVideo al `PixelFormat` correspondiente, si es soportado.
    #[cfg(target_os = "macos")]
    pub fn from_cv_pixel_format(fourcc: u32) -> Option<Self> {
        use objc2_core_video::{
            kCVPixelFormatType_32BGRA, kCVPixelFormatType_420YpCbCr8BiPlanarFullRange,
            kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, kCVPixelFormatType_OneComponent8,
        };
        if fourcc == kCVPixelFormatType_32BGRA {
            Some(Self::Bgra8)
        } else if fourcc == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
            || fourcc == kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
        {
            Some(Self::Nv12)
        } else if fourcc == kCVPixelFormatType_OneComponent8 {
            Some(Self::R8)
        } else {
            None
        }
    }
}

/// Matriz de color y rango asociados a un fotograma YCbCr.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ColorMatrix {
    /// BT.601 rango completo (habitual en cámaras y previsualizaciones).
    Bt601Full,
    /// BT.709 rango vídeo (estándar de emisión HD).
    Bt709Video,
}

impl ColorMatrix {
    pub const fn is_bt601(self) -> bool {
        matches!(self, Self::Bt601Full)
    }

    pub const fn is_full_range(self) -> bool {
        matches!(self, Self::Bt601Full)
    }
}

/// Vista de sólo lectura de un plano dentro de un `FrameBuffer` bloqueado.
pub struct Plane<'a> {
    pub data: &'a [u8],
    pub stride: usize,
    pub width: usize,
    pub height: usize,
}

impl Plane<'_> {
    /// Los primeros `len` bytes de la fila `y` (recortados si no caben).
    pub fn row(&self, y: usize, len: usize) -> &[u8] {
        let start = y.saturating_mul(self.stride).min(self.data.len());
        let end = start.saturating_add(len.min(self.stride)).min(self.data.len());
        &self.data[start..end]
    }
}

/// Vista editable de un plano dentro de un `FrameBufferMut` bloqueado.
pub struct PlaneMut<'a> {
    pub data: &'a mut [u8],
    pub stride: usize,
    pub width: usize,
    pub height: usize,
}

impl PlaneMut<'_> {
    /// Los primeros `len` bytes mutables de la fila `y` (recortados si no caben).
    pub fn row_mut(&mut self, y: usize, len: usize) -> &mut [u8] {
        let start = y.saturating_mul(self.stride).min(self.data.len());
        let end = start.saturating_add(len.min(self.stride)).min(self.data.len());
        &mut self.data[start..end]
    }
}

/// Respaldo CPU con reciclaje en pool compartido entre Linux y Windows
/// (y probado también en tests en cualquier sistema).
#[cfg(any(not(target_os = "macos"), test))]
pub(crate) mod cpu {
    use super::{ColorMatrix, PixelFormat, Plane, PlaneMut};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, Weak};

    const MAX_DIM: u32 = 16_384;
    const ROW_ALIGNMENT: usize = 64;
    /// Máximo de buffers ociosos por pool (3 buffers bastan para doble búfer + escritor asíncrono).
    const MAX_POOLED_BUFFERS: usize = 3;
    static NEXT_FRAME_ID: AtomicU64 = AtomicU64::new(1);

    #[derive(Clone, Copy, Debug)]
    struct PlaneLayout {
        offset: usize,
        len: usize,
        stride: usize,
        width: usize,
        height: usize,
    }

    #[derive(Clone, Copy, Debug)]
    struct BufferLayout {
        width: usize,
        height: usize,
        format: PixelFormat,
        planes: [Option<PlaneLayout>; 2],
        total_bytes: usize,
    }

    fn align_up(value: usize, align: usize) -> Option<usize> {
        let rem = value % align;
        if rem == 0 {
            Some(value)
        } else {
            value.checked_add(align - rem)
        }
    }

    impl BufferLayout {
        fn compute(width: u32, height: u32, format: PixelFormat) -> Option<Self> {
            if !(1..=MAX_DIM).contains(&width) || !(1..=MAX_DIM).contains(&height) {
                return None;
            }
            let (w, h) = (width as usize, height as usize);
            let mut planes = [None; 2];
            let mut offset = 0usize;
            for (idx, slot) in planes.iter_mut().enumerate().take(format.plane_count()) {
                let (pw, ph, min_row) = format.plane_dimensions(w, h, idx)?;
                let stride = align_up(min_row, ROW_ALIGNMENT)?;
                let len = stride.checked_mul(ph)?;
                *slot = Some(PlaneLayout { offset, len, stride, width: pw, height: ph });
                offset = offset.checked_add(len)?;
            }
            Some(Self { width: w, height: h, format, planes, total_bytes: offset })
        }
    }

    struct Storage {
        data: Option<Vec<u8>>,
        layout: BufferLayout,
        matrix: ColorMatrix,
        opaque: bool,
        frame_id: u64,
        pool: Option<Weak<Mutex<Vec<Vec<u8>>>>>,
    }

    impl Storage {
        fn bytes(&self) -> &[u8] {
            self.data.as_deref().unwrap_or(&[])
        }

        fn bytes_mut(&mut self) -> &mut [u8] {
            self.data.as_deref_mut().unwrap_or(&mut [])
        }
    }

    impl Drop for Storage {
        fn drop(&mut self) {
            let Some(buf) = self.data.take() else { return };
            let Some(pool) = self.pool.as_ref().and_then(Weak::upgrade) else { return };
            if let Ok(mut free) = pool.lock()
                && free.len() < MAX_POOLED_BUFFERS
            {
                free.push(buf);
            }
        }
    }

    impl std::fmt::Debug for Storage {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("CpuStorage")
                .field("width", &self.layout.width)
                .field("height", &self.layout.height)
                .field("format", &self.layout.format)
                .field("matrix", &self.matrix)
                .finish()
        }
    }

    #[derive(Clone, Debug)]
    pub(crate) struct CpuFrame {
        storage: Arc<Storage>,
    }

    impl PartialEq for CpuFrame {
        fn eq(&self, other: &Self) -> bool {
            Arc::ptr_eq(&self.storage, &other.storage)
        }
    }

    impl Eq for CpuFrame {}

    impl CpuFrame {
        pub(crate) fn width(&self) -> usize {
            self.storage.layout.width
        }

        pub(crate) fn height(&self) -> usize {
            self.storage.layout.height
        }

        pub(crate) fn pixel_format(&self) -> Option<PixelFormat> {
            Some(self.storage.layout.format)
        }

        pub(crate) fn is_planar(&self) -> bool {
            self.storage.layout.format.is_planar()
        }

        pub(crate) fn color_matrix(&self) -> ColorMatrix {
            self.storage.matrix
        }

        pub(crate) fn is_bt601(&self) -> bool {
            self.storage.matrix.is_bt601()
        }

        pub(crate) fn is_p3(&self) -> bool {
            false
        }

        pub(crate) fn is_opaque(&self) -> bool {
            self.storage.opaque
        }

        pub(crate) fn frame_id(&self) -> u64 {
            self.storage.frame_id
        }

        pub(crate) fn lock_read(&self) -> Option<CpuReadLock<'_>> {
            Some(CpuReadLock { storage: &self.storage })
        }

        /// Transfiere sin copia el `Vec<u8>` subyacente cuando este `CpuFrame` es dueño único
        /// (`Arc::strong_count == 1`), tiene formato `Bgra8` y no tiene relleno de stride.
        pub(crate) fn into_tight_bgra_vec(self) -> Result<(u32, u32, Vec<u8>), Self> {
            if self.storage.layout.format != PixelFormat::Bgra8 {
                return Err(self);
            }
            let Some(p0) = self.storage.layout.planes[0] else {
                return Err(self);
            };
            let Some(row_bytes) = p0.width.checked_mul(4) else {
                return Err(self);
            };
            let Some(total_bytes) = row_bytes.checked_mul(p0.height) else {
                return Err(self);
            };
            let (Ok(w), Ok(h)) = (u32::try_from(p0.width), u32::try_from(p0.height)) else {
                return Err(self);
            };
            if w == 0 || h == 0 || p0.offset != 0 || p0.stride != row_bytes || p0.len != total_bytes {
                return Err(self);
            }
            match Arc::try_unwrap(self.storage) {
                Ok(mut storage) => match storage.data.take() {
                    Some(mut vec) if vec.len() >= total_bytes => {
                        vec.truncate(total_bytes);
                        Ok((w, h, vec))
                    }
                    other => {
                        storage.data = other;
                        Err(Self { storage: Arc::new(storage) })
                    }
                },
                Err(storage) => Err(Self { storage }),
            }
        }
    }

    pub(crate) struct CpuReadLock<'a> {
        storage: &'a Storage,
    }

    impl CpuReadLock<'_> {
        pub(crate) fn plane(&self, index: usize) -> Option<Plane<'_>> {
            let p = (*self.storage.layout.planes.get(index)?)?;
            let data = self.storage.bytes().get(p.offset..p.offset + p.len)?;
            Some(Plane { data, stride: p.stride, width: p.width, height: p.height })
        }
    }

    #[derive(Debug)]
    pub(crate) struct CpuFrameMut {
        storage: Storage,
    }

    impl CpuFrameMut {
        pub(crate) fn new(width: u32, height: u32, format: PixelFormat, matrix: ColorMatrix) -> Option<Self> {
            let layout = BufferLayout::compute(width, height, format)?;
            let data = vec![0u8; layout.total_bytes];
            Some(Self {
                storage: Storage { data: Some(data), layout, matrix, opaque: false, frame_id: 0, pool: None },
            })
        }

        pub(crate) fn width(&self) -> usize {
            self.storage.layout.width
        }

        pub(crate) fn height(&self) -> usize {
            self.storage.layout.height
        }

        pub(crate) fn pixel_format(&self) -> Option<PixelFormat> {
            Some(self.storage.layout.format)
        }

        pub(crate) fn color_matrix(&self) -> ColorMatrix {
            self.storage.matrix
        }

        pub(crate) fn set_opaque(&mut self, opaque: bool) {
            self.storage.opaque = opaque;
        }

        pub(crate) fn lock(&mut self) -> Option<CpuWriteLock<'_>> {
            Some(CpuWriteLock { storage: &mut self.storage })
        }

        pub(crate) fn into_shared(mut self) -> CpuFrame {
            self.storage.frame_id = NEXT_FRAME_ID.fetch_add(1, Ordering::Relaxed);
            CpuFrame { storage: Arc::new(self.storage) }
        }
    }

    pub(crate) struct CpuWriteLock<'a> {
        storage: &'a mut Storage,
    }

    impl CpuWriteLock<'_> {
        pub(crate) fn plane_mut(&mut self, index: usize) -> Option<PlaneMut<'_>> {
            let p = (*self.storage.layout.planes.get(index)?)?;
            let data = self.storage.bytes_mut().get_mut(p.offset..p.offset + p.len)?;
            Some(PlaneMut { data, stride: p.stride, width: p.width, height: p.height })
        }
    }

    pub(crate) struct CpuFramePool {
        layout: BufferLayout,
        width: u32,
        height: u32,
        matrix: ColorMatrix,
        free: Arc<Mutex<Vec<Vec<u8>>>>,
    }

    impl CpuFramePool {
        pub(crate) fn new(width: u32, height: u32, format: PixelFormat, matrix: ColorMatrix) -> Option<Self> {
            let layout = BufferLayout::compute(width, height, format)?;
            Some(Self {
                layout,
                width,
                height,
                matrix,
                free: Arc::new(Mutex::new(Vec::new())),
            })
        }

        pub(crate) fn width(&self) -> u32 {
            self.width
        }

        pub(crate) fn height(&self) -> u32 {
            self.height
        }

        pub(crate) fn pixel_format(&self) -> PixelFormat {
            self.layout.format
        }

        pub(crate) fn color_matrix(&self) -> ColorMatrix {
            self.matrix
        }

        pub(crate) fn release_unused(&self) {
            if let Ok(mut free) = self.free.lock() {
                free.clear();
            }
        }

        pub(crate) fn next(&self) -> Option<CpuFrame> {
            self.next_mut().map(CpuFrameMut::into_shared)
        }

        pub(crate) fn next_mut(&self) -> Option<CpuFrameMut> {
            let mut buf = self.free.lock().ok().and_then(|mut free| free.pop());
            if let Some(existing) = buf.as_mut() {
                if existing.len() != self.layout.total_bytes {
                    existing.resize(self.layout.total_bytes, 0);
                }
            } else {
                buf = Some(vec![0u8; self.layout.total_bytes]);
            }
            Some(CpuFrameMut {
                storage: Storage {
                    data: buf,
                    layout: self.layout,
                    matrix: self.matrix,
                    opaque: false,
                    frame_id: 0,
                    pool: Some(Arc::downgrade(&self.free)),
                },
            })
        }

        #[cfg(test)]
        pub(crate) fn cached_count(&self) -> usize {
            self.free.lock().map(|f| f.len()).unwrap_or(0)
        }
    }
}

#[cfg(target_os = "macos")]
mod backend {
    use super::{ColorMatrix, PixelFormat, Plane, PlaneMut};
    use crate::macos::cv;

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(super) struct BackendFrame(pub(super) cv::PixelBuffer);

    impl BackendFrame {
        pub(super) fn width(&self) -> usize {
            self.0.width()
        }

        pub(super) fn height(&self) -> usize {
            self.0.height()
        }

        pub(super) fn pixel_format(&self) -> Option<PixelFormat> {
            self.0.known_pixel_format()
        }

        pub(super) fn is_planar(&self) -> bool {
            self.0.is_planar()
        }

        pub(super) fn color_matrix(&self) -> ColorMatrix {
            self.0.color_matrix()
        }

        pub(super) fn is_bt601(&self) -> bool {
            self.0.is_bt601()
        }

        pub(super) fn is_p3(&self) -> bool {
            self.0.is_p3()
        }

        pub(super) fn is_opaque(&self) -> bool {
            false
        }

        pub(super) fn frame_id(&self) -> u64 {
            0
        }

        pub(super) fn lock_read(&self) -> Option<BackendReadLock<'_>> {
            self.0.lock_read().map(BackendReadLock)
        }
    }

    pub(super) struct BackendReadLock<'a>(cv::ReadLock<'a>);

    impl BackendReadLock<'_> {
        pub(super) fn plane(&self, index: usize) -> Option<Plane<'_>> {
            let p = self.0.plane(index)?;
            Some(Plane { data: p.data, stride: p.stride, width: p.width, height: p.height })
        }
    }

    #[derive(Debug)]
    pub(super) struct BackendFrameMut {
        inner: cv::PixelBufferMut,
        matrix: ColorMatrix,
    }

    impl BackendFrameMut {
        pub(super) fn new(width: u32, height: u32, format: PixelFormat, matrix: ColorMatrix) -> Option<Self> {
            BackendPool::new(width, height, format, matrix)?.next_mut()
        }

        pub(super) fn width(&self) -> usize {
            self.inner.width()
        }

        pub(super) fn height(&self) -> usize {
            self.inner.height()
        }

        pub(super) fn pixel_format(&self) -> Option<PixelFormat> {
            self.inner.known_pixel_format()
        }

        pub(super) fn color_matrix(&self) -> ColorMatrix {
            self.matrix
        }

        pub(super) fn set_opaque(&mut self, _opaque: bool) {}

        pub(super) fn lock(&mut self) -> Option<BackendWriteLock<'_>> {
            self.inner.lock().map(BackendWriteLock)
        }

        pub(super) fn into_shared(self) -> BackendFrame {
            BackendFrame(self.inner.into_shared())
        }
    }

    pub(super) struct BackendWriteLock<'a>(cv::WriteLock<'a>);

    impl BackendWriteLock<'_> {
        pub(super) fn plane_mut(&mut self, index: usize) -> Option<PlaneMut<'_>> {
            let p = self.0.plane_mut(index)?;
            Some(PlaneMut { data: p.data, stride: p.stride, width: p.width, height: p.height })
        }
    }

    pub(super) struct BackendPool {
        pool: cv::BufferPool,
        format: PixelFormat,
        matrix: ColorMatrix,
    }

    impl BackendPool {
        pub(super) fn new(width: u32, height: u32, format: PixelFormat, matrix: ColorMatrix) -> Option<Self> {
            let cv_matrix = match matrix {
                ColorMatrix::Bt601Full => cv::ColorMatrix::Bt601,
                ColorMatrix::Bt709Video => cv::ColorMatrix::Bt709,
            };
            let pool = cv::BufferPool::new(width, height, format.to_cv_pixel_format(matrix), cv_matrix)?;
            Some(Self { pool, format, matrix })
        }

        pub(super) fn width(&self) -> u32 {
            self.pool.width
        }

        pub(super) fn height(&self) -> u32 {
            self.pool.height
        }

        pub(super) fn pixel_format(&self) -> PixelFormat {
            self.format
        }

        pub(super) fn color_matrix(&self) -> ColorMatrix {
            self.matrix
        }

        pub(super) fn release_unused(&self) {
            self.pool.release_unused();
        }

        pub(super) fn next(&self) -> Option<BackendFrame> {
            self.pool.next().map(BackendFrame)
        }

        pub(super) fn next_mut(&self) -> Option<BackendFrameMut> {
            self.pool
                .next_mut()
                .map(|inner| BackendFrameMut { inner, matrix: self.matrix })
        }
    }
}

#[cfg(target_os = "linux")]
use crate::linux::frame as backend;

#[cfg(target_os = "windows")]
use crate::windows::frame as backend;

/// Fotograma inmutable, clonable y compartible entre hilos (`Send + Sync`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FrameBuffer(backend::BackendFrame);

impl FrameBuffer {
    pub fn width(&self) -> usize {
        self.0.width()
    }

    pub fn height(&self) -> usize {
        self.0.height()
    }

    /// Formato de píxel del buffer (`None` únicamente en formatos nativos desconocidos).
    pub fn pixel_format(&self) -> Option<PixelFormat> {
        self.0.pixel_format()
    }

    /// Alias de `pixel_format()` para compatibilidad uniforme con `cv::PixelBuffer`.
    pub fn known_pixel_format(&self) -> Option<PixelFormat> {
        self.pixel_format()
    }

    pub fn is_planar(&self) -> bool {
        self.0.is_planar()
    }

    pub fn color_matrix(&self) -> ColorMatrix {
        self.0.color_matrix()
    }

    pub fn is_bt601(&self) -> bool {
        self.0.is_bt601()
    }

    pub fn is_p3(&self) -> bool {
        self.0.is_p3()
    }

    /// True si el formato original no tiene canal alfa útil (p. ej. `BGRx` de PipeWire)
    /// y la GPU debe tratar el alfa como `1.0` sin reescribir píxeles en CPU.
    pub fn is_opaque(&self) -> bool {
        self.0.is_opaque()
    }

    /// Identificador monotónico único asignado al congelar el fotograma (0 en backends sin ID).
    /// Permite a `wgpu` omitir `queue.write_texture` cuando el mismo fotograma se compone varias veces.
    pub fn frame_id(&self) -> u64 {
        self.0.frame_id()
    }

    /// Bloquea el buffer para lectura desde la CPU.
    pub fn lock_read(&self) -> Option<ReadLock<'_>> {
        self.0.lock_read().map(ReadLock)
    }

    /// Transfiere sin copia el `Vec<u8>` BGRA8 contiguo cuando este `FrameBuffer` es el único
    /// propietario (`Arc::strong_count == 1`) y su stride coincide con `width * 4`.
    #[cfg(not(target_os = "macos"))]
    pub fn into_tight_bgra_vec(self) -> Result<(u32, u32, Vec<u8>), Self> {
        self.0.into_tight_bgra_vec().map_err(Self)
    }

    /// Envuelve un fotograma Linux `DMA-BUF` en VRAM sin copia en CPU.
    #[cfg(target_os = "linux")]
    pub fn from_dmabuf(handle: crate::linux::dmabuf::DmaBufHandle) -> Self {
        Self(backend::BackendFrame::from_dmabuf(handle))
    }

    /// Devuelve el handle `DMA-BUF` subyacente si este fotograma reside en VRAM (zero-copy).
    #[cfg(target_os = "linux")]
    pub fn dmabuf(&self) -> Option<&crate::linux::dmabuf::DmaBufHandle> {
        self.0.dmabuf()
    }

    /// Envuelve un `cv::PixelBuffer` existente sin copiar.
    #[cfg(target_os = "macos")]
    pub fn from_pixel_buffer(buf: crate::macos::cv::PixelBuffer) -> Self {
        Self(backend::BackendFrame(buf))
    }

    /// Extrae el `cv::PixelBuffer` subyacente sin copiar.
    #[cfg(target_os = "macos")]
    pub fn into_pixel_buffer(self) -> crate::macos::cv::PixelBuffer {
        self.0.0
    }

    /// Referencia al `cv::PixelBuffer` subyacente.
    #[cfg(target_os = "macos")]
    pub fn as_pixel_buffer(&self) -> &crate::macos::cv::PixelBuffer {
        &self.0.0
    }

    /// Referencia al `CVPixelBuffer` subyacente (zero-copy para Metal y GPUI).
    #[cfg(target_os = "macos")]
    pub fn as_cv_pixel_buffer(&self) -> &objc2_core_video::CVPixelBuffer {
        self.0.0.as_cv_pixel_buffer()
    }
}

#[cfg(target_os = "macos")]
impl From<crate::macos::cv::PixelBuffer> for FrameBuffer {
    fn from(buf: crate::macos::cv::PixelBuffer) -> Self {
        Self::from_pixel_buffer(buf)
    }
}

#[cfg(target_os = "macos")]
impl From<FrameBuffer> for crate::macos::cv::PixelBuffer {
    fn from(frame: FrameBuffer) -> Self {
        frame.into_pixel_buffer()
    }
}

/// Memoria de un `FrameBuffer` bloqueada para lectura.
pub struct ReadLock<'a>(backend::BackendReadLock<'a>);

impl ReadLock<'_> {
    /// Plano `index` (`0` en formatos no planares).
    pub fn plane(&self, index: usize) -> Option<Plane<'_>> {
        self.0.plane(index)
    }
}

/// Fotograma con propiedad única que puede escribirse desde la CPU antes de publicarlo.
#[derive(Debug)]
pub struct FrameBufferMut(backend::BackendFrameMut);

impl FrameBufferMut {
    /// Asigna un fotograma independiente (sin pool) para escritura desde la CPU.
    pub fn new(width: u32, height: u32, format: PixelFormat, matrix: ColorMatrix) -> Option<Self> {
        backend::BackendFrameMut::new(width, height, format, matrix).map(Self)
    }

    pub fn width(&self) -> usize {
        self.0.width()
    }

    pub fn height(&self) -> usize {
        self.0.height()
    }

    pub fn pixel_format(&self) -> Option<PixelFormat> {
        self.0.pixel_format()
    }

    pub fn color_matrix(&self) -> ColorMatrix {
        self.0.color_matrix()
    }

    /// Marca el fotograma como totalmente opaco (`BGRx`), evitando reescribir el canal alfa en CPU.
    pub fn set_opaque(&mut self, opaque: bool) {
        self.0.set_opaque(opaque);
    }

    /// Bloquea el buffer para escritura desde la CPU.
    pub fn lock(&mut self) -> Option<WriteLock<'_>> {
        self.0.lock().map(WriteLock)
    }

    /// Congela el buffer ya escrito y lo convierte en un `FrameBuffer` compartible.
    pub fn into_shared(self) -> FrameBuffer {
        FrameBuffer(self.0.into_shared())
    }
}

/// Memoria de un `FrameBufferMut` bloqueada para escritura.
pub struct WriteLock<'a>(backend::BackendWriteLock<'a>);

impl WriteLock<'_> {
    /// Plano `index` editable (`0` en formatos no planares).
    pub fn plane_mut(&mut self, index: usize) -> Option<PlaneMut<'_>> {
        self.0.plane_mut(index)
    }
}

/// Pool multiplataforma de fotogramas reciclables.
pub struct FrameBufferPool(backend::BackendPool);

impl FrameBufferPool {
    pub fn new(width: u32, height: u32, format: PixelFormat, matrix: ColorMatrix) -> Option<Self> {
        backend::BackendPool::new(width, height, format, matrix).map(Self)
    }

    pub fn width(&self) -> u32 {
        self.0.width()
    }

    pub fn height(&self) -> u32 {
        self.0.height()
    }

    pub fn pixel_format(&self) -> PixelFormat {
        self.0.pixel_format()
    }

    pub fn color_matrix(&self) -> ColorMatrix {
        self.0.color_matrix()
    }

    /// Libera los buffers ociosos retenidos por el pool.
    pub fn release_unused(&self) {
        self.0.release_unused();
    }

    /// Obtiene un fotograma compartido del pool.
    pub fn next(&self) -> Option<FrameBuffer> {
        self.0.next().map(FrameBuffer)
    }

    /// Obtiene un fotograma único y editable del pool.
    pub fn next_mut(&self) -> Option<FrameBufferMut> {
        self.0.next_mut().map(FrameBufferMut)
    }
}

// Garantía estática de que los tipos públicos cumplen los contratos de concurrencia.
const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    fn assert_send<T: Send>() {}
    assert_send_sync::<FrameBuffer>();
    assert_send_sync::<FrameBufferPool>();
    assert_send::<FrameBufferMut>();
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra8_write_and_readback() {
        let mut frame = FrameBufferMut::new(4, 3, PixelFormat::Bgra8, ColorMatrix::Bt709Video).unwrap();
        assert_eq!(frame.width(), 4);
        assert_eq!(frame.height(), 3);
        assert_eq!(frame.pixel_format(), Some(PixelFormat::Bgra8));
        assert_eq!(frame.color_matrix(), ColorMatrix::Bt709Video);

        {
            let mut lock = frame.lock().unwrap();
            let mut plane = lock.plane_mut(0).unwrap();
            assert_eq!(plane.width, 4);
            assert_eq!(plane.height, 3);
            assert!(plane.stride >= 16);
            plane.row_mut(1, 16).copy_from_slice(&[10, 20, 30, 255, 1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255]);
            assert!(lock.plane_mut(1).is_none());
        }

        let shared = frame.into_shared();
        assert!(!shared.is_planar());
        assert!(!shared.is_bt601());
        let lock = shared.lock_read().unwrap();
        let plane = lock.plane(0).unwrap();
        assert_eq!(&plane.row(1, 4), &[10, 20, 30, 255]);
        assert!(lock.plane(1).is_none());
    }

    #[test]
    fn nv12_two_planes_write_and_readback() {
        let mut frame = FrameBufferMut::new(5, 3, PixelFormat::Nv12, ColorMatrix::Bt601Full).unwrap();
        {
            let mut lock = frame.lock().unwrap();
            {
                let mut y = lock.plane_mut(0).unwrap();
                assert_eq!((y.width, y.height), (5, 3));
                y.row_mut(2, 5).copy_from_slice(&[16, 64, 128, 200, 235]);
            }
            {
                let mut uv = lock.plane_mut(1).unwrap();
                assert_eq!((uv.width, uv.height), (3, 2));
                uv.row_mut(1, 6).copy_from_slice(&[128, 128, 90, 180, 110, 140]);
            }
            assert!(lock.plane_mut(2).is_none());
        }

        let shared = frame.into_shared();
        assert!(shared.is_planar());
        assert!(shared.is_bt601());
        assert_eq!(shared.pixel_format(), Some(PixelFormat::Nv12));

        let lock = shared.lock_read().unwrap();
        assert_eq!(lock.plane(0).unwrap().row(2, 5), &[16, 64, 128, 200, 235]);
        assert_eq!(lock.plane(1).unwrap().row(1, 6), &[128, 128, 90, 180, 110, 140]);
        assert!(lock.plane(2).is_none());
    }

    #[test]
    fn r8_mask_write_and_readback() {
        let mut frame = FrameBufferMut::new(8, 4, PixelFormat::R8, ColorMatrix::Bt709Video).unwrap();
        {
            let mut lock = frame.lock().unwrap();
            let mut plane = lock.plane_mut(0).unwrap();
            plane.row_mut(0, 8).copy_from_slice(&[0, 32, 64, 96, 128, 192, 224, 255]);
        }
        let shared = frame.into_shared();
        assert!(!shared.is_planar());
        assert_eq!(shared.pixel_format(), Some(PixelFormat::R8));
        let lock = shared.lock_read().unwrap();
        assert_eq!(lock.plane(0).unwrap().row(0, 8), &[0, 32, 64, 96, 128, 192, 224, 255]);
    }

    #[test]
    fn rejects_invalid_dimensions() {
        assert!(FrameBufferMut::new(0, 16, PixelFormat::Bgra8, ColorMatrix::Bt709Video).is_none());
        assert!(FrameBufferMut::new(16, 0, PixelFormat::Bgra8, ColorMatrix::Bt709Video).is_none());
        assert!(FrameBufferMut::new(20_000, 16, PixelFormat::Bgra8, ColorMatrix::Bt709Video).is_none());
        assert!(FrameBufferPool::new(0, 10, PixelFormat::Nv12, ColorMatrix::Bt601Full).is_none());
    }

    #[test]
    fn clone_identity_and_cross_thread_sharing() {
        let pool = FrameBufferPool::new(16, 16, PixelFormat::Bgra8, ColorMatrix::Bt709Video).unwrap();
        let a = pool.next().unwrap();
        let b = pool.next().unwrap();
        assert_eq!(a, a.clone());
        assert_ne!(a, b);

        let a_clone = a.clone();
        let handle = std::thread::spawn(move || (a_clone.width(), a_clone.height(), a_clone.pixel_format()));
        assert_eq!(handle.join().unwrap(), (16, 16, Some(PixelFormat::Bgra8)));
    }

    #[test]
    fn cpu_pool_recycles_and_releases_unused_buffers() {
        let pool = cpu::CpuFramePool::new(16, 16, PixelFormat::Bgra8, ColorMatrix::Bt709Video).unwrap();
        assert_eq!(pool.cached_count(), 0);
        let f1 = pool.next().unwrap();
        let f1_clone = f1.clone();
        drop(f1);
        assert_eq!(pool.cached_count(), 0, "still referenced by clone");
        drop(f1_clone);
        assert_eq!(pool.cached_count(), 1, "returned to pool when last reference drops");

        let _reused = pool.next().unwrap();
        assert_eq!(pool.cached_count(), 0, "reused from free list");
        drop(_reused);
        assert_eq!(pool.cached_count(), 1);
        pool.release_unused();
        assert_eq!(pool.cached_count(), 0);
    }
}
