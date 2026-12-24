//! Respaldo de `FrameBuffer` para Windows.
//!
//! Usa buffers CPU gestionados por `Arc` con reciclaje en pool. En fases
//! posteriores (`XP-07` / `XP-10`) podrá ampliarse para transportar handles
//! compartidos DXGI con Windows.Graphics.Capture y `wgpu` sin cambiar la API
//! pública de `platform::frame`.

use crate::frame::cpu::{CpuFrame, CpuFrameMut, CpuFramePool, CpuReadLock, CpuWriteLock};
use crate::frame::{ColorMatrix, PixelFormat, Plane, PlaneMut};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BackendFrame(CpuFrame);

impl BackendFrame {
    pub(crate) fn width(&self) -> usize {
        self.0.width()
    }

    pub(crate) fn height(&self) -> usize {
        self.0.height()
    }

    pub(crate) fn pixel_format(&self) -> Option<PixelFormat> {
        self.0.pixel_format()
    }

    pub(crate) fn is_planar(&self) -> bool {
        self.0.is_planar()
    }

    pub(crate) fn color_matrix(&self) -> ColorMatrix {
        self.0.color_matrix()
    }

    pub(crate) fn is_bt601(&self) -> bool {
        self.0.is_bt601()
    }

    pub(crate) fn is_p3(&self) -> bool {
        self.0.is_p3()
    }

    pub(crate) fn is_opaque(&self) -> bool {
        self.0.is_opaque()
    }

    pub(crate) fn frame_id(&self) -> u64 {
        self.0.frame_id()
    }

    pub(crate) fn lock_read(&self) -> Option<BackendReadLock<'_>> {
        self.0.lock_read().map(BackendReadLock)
    }

    pub(crate) fn into_tight_bgra_vec(self) -> Result<(u32, u32, Vec<u8>), Self> {
        self.0.into_tight_bgra_vec().map_err(Self)
    }
}

pub(crate) struct BackendReadLock<'a>(CpuReadLock<'a>);

impl BackendReadLock<'_> {
    pub(crate) fn plane(&self, index: usize) -> Option<Plane<'_>> {
        self.0.plane(index)
    }
}

#[derive(Debug)]
pub(crate) struct BackendFrameMut(CpuFrameMut);

impl BackendFrameMut {
    pub(crate) fn new(width: u32, height: u32, format: PixelFormat, matrix: ColorMatrix) -> Option<Self> {
        CpuFrameMut::new(width, height, format, matrix).map(Self)
    }

    pub(crate) fn width(&self) -> usize {
        self.0.width()
    }

    pub(crate) fn height(&self) -> usize {
        self.0.height()
    }

    pub(crate) fn pixel_format(&self) -> Option<PixelFormat> {
        self.0.pixel_format()
    }

    pub(crate) fn color_matrix(&self) -> ColorMatrix {
        self.0.color_matrix()
    }

    pub(crate) fn set_opaque(&mut self, opaque: bool) {
        self.0.set_opaque(opaque);
    }

    pub(crate) fn lock(&mut self) -> Option<BackendWriteLock<'_>> {
        self.0.lock().map(BackendWriteLock)
    }

    pub(crate) fn into_shared(self) -> BackendFrame {
        BackendFrame(self.0.into_shared())
    }
}

pub(crate) struct BackendWriteLock<'a>(CpuWriteLock<'a>);

impl BackendWriteLock<'_> {
    pub(crate) fn plane_mut(&mut self, index: usize) -> Option<PlaneMut<'_>> {
        self.0.plane_mut(index)
    }
}

pub(crate) struct BackendPool(CpuFramePool);

impl BackendPool {
    pub(crate) fn new(width: u32, height: u32, format: PixelFormat, matrix: ColorMatrix) -> Option<Self> {
        CpuFramePool::new(width, height, format, matrix).map(Self)
    }

    pub(crate) fn width(&self) -> u32 {
        self.0.width()
    }

    pub(crate) fn height(&self) -> u32 {
        self.0.height()
    }

    pub(crate) fn pixel_format(&self) -> PixelFormat {
        self.0.pixel_format()
    }

    pub(crate) fn color_matrix(&self) -> ColorMatrix {
        self.0.color_matrix()
    }

    pub(crate) fn release_unused(&self) {
        self.0.release_unused();
    }

    pub(crate) fn next(&self) -> Option<BackendFrame> {
        self.0.next().map(BackendFrame)
    }

    pub(crate) fn next_mut(&self) -> Option<BackendFrameMut> {
        self.0.next_mut().map(BackendFrameMut)
    }
}
