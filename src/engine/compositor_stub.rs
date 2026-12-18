//! Stub del compositor para plataformas sin backend Metal (Linux/Windows).
//! Se sustituirá por el backend `wgpu` en `BL-011` (`XP-07`).

use super::sys::PixelBuffer;
use crate::config::{ChatHighlight, ChatMessage, ChatOverlayStyle, Countdown, Scene, TwitchAlert};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64};

pub(crate) static MEASURE_METAL: AtomicBool = AtomicBool::new(false);
pub(crate) static METAL_NS: AtomicU64 = AtomicU64::new(0);
pub(crate) static SCALED_PREVIEWS: AtomicU64 = AtomicU64::new(0);

/// Frame de una fuente y, si se le quita el fondo, la máscara de la persona.
pub struct SourceFrame {
    pub stamp: u64,
    pub frame: PixelBuffer,
    pub person: Option<PixelBuffer>,
}

/// Capa resuelta (stub hasta `BL-011`).
#[derive(Clone, Default)]
pub struct Layer;

/// Dónde se renderiza: programa o preview.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Target {
    Program,
    Preview(u32, u32),
}

/// Recursos gráficos del compositor (stub hasta `BL-011`).
#[derive(Clone)]
pub struct MetalResources;

impl MetalResources {
    pub fn prepare() -> Option<Self> {
        None
    }
}

/// Render pendiente (stub hasta `BL-011`).
pub struct PendingRender;

/// Capas exclusivas de Twitch (stub hasta `BL-011`).
pub struct TwitchLayers {
    pub layers: Vec<Layer>,
    pub preview_only: bool,
}

/// Compositor stub para plataformas no-macOS hasta `BL-011`.
pub struct Compositor {
    pub native_sizes: HashMap<u64, (f32, f32)>,
    pub chat_rect: Option<(f32, f32, f32, f32)>,
}

impl Compositor {
    pub fn new(_metal: MetalResources) -> Self {
        Self { native_sizes: HashMap::new(), chat_rect: None }
    }

    pub fn renderer(&self) -> super::gpu::Renderer {
        super::gpu::Renderer::Failed
    }

    pub fn set_canvas(&mut self, _width: u32, _height: u32) {}

    pub fn release_unused_pools(&mut self, _program: bool, _preview: bool) {}

    pub fn finish_transition(&self) {}

    pub fn share_images(&mut self, _other: &Compositor) {}

    pub fn trim_hidden(&self, _now: std::time::Instant) {}

    pub fn clear_images(&self) {}

    pub fn retain_sources(&mut self, _keep: &HashMap<u64, bool>, _chat: Option<Arc<ChatHighlight>>) {}

    pub fn take_sizes_changed(&mut self) -> bool {
        false
    }

    #[cfg(test)]
    pub fn compose(&mut self, _scene: &Scene, _frame_for: impl FnMut(usize) -> Option<SourceFrame>) -> Vec<Layer> {
        Vec::new()
    }

    pub fn recycle_layers(&mut self, _layers: Vec<Layer>) {}

    pub fn compose_at(
        &mut self,
        _scene: &Scene,
        _now_ms: u64,
        _frame_for: impl FnMut(usize) -> Option<SourceFrame>,
    ) -> Vec<Layer> {
        Vec::new()
    }

    pub fn poll_images(&self) {}

    pub fn waiting_for_images(&self) -> bool {
        false
    }

    pub fn has_fresh_images(&self) -> bool {
        false
    }

    pub fn set_clock(&mut self, _tick: std::time::Instant) {}

    pub fn animating(&self) -> bool {
        false
    }

    pub fn update_feeds(&mut self, _messages: &Arc<Vec<ChatMessage>>, _live: bool) -> bool {
        false
    }

    pub fn needs_chat_settle(&self) -> bool {
        false
    }

    pub fn set_twitch_alert(&mut self, _alert: Option<Arc<TwitchAlert>>) {}

    pub fn take_twitch_layers(&mut self) -> Option<TwitchLayers> {
        None
    }

    pub fn recycle_alert_layers(&mut self, _layers: Vec<Layer>) {}

    pub fn append_live_alert(&mut self, _layers: &mut Vec<Layer>) {}

    pub fn needs_alert_variant(&self, _twitch_only: bool) -> bool {
        false
    }

    pub fn render(&mut self, _layers: &[Layer], _target: Target) -> Option<PixelBuffer> {
        None
    }

    pub fn render_frame(
        &mut self,
        _layers: &[Layer],
        _target: Target,
        _preview_size: Option<(u32, u32)>,
    ) -> Option<(PixelBuffer, Option<PixelBuffer>)> {
        None
    }

    pub fn submit_frame(
        &mut self,
        _layers: &[Layer],
        _target: Target,
        _preview_size: Option<(u32, u32)>,
    ) -> Option<PendingRender> {
        None
    }

    #[cfg(test)]
    pub fn render_transition(
        &mut self,
        _first: &[Layer],
        _second: Option<&[Layer]>,
        _opacity: f32,
        _target: Target,
        _preview_size: Option<(u32, u32)>,
    ) -> Option<(PixelBuffer, Option<PixelBuffer>)> {
        None
    }

    pub fn submit_transition(
        &mut self,
        _first: &[Layer],
        _second: Option<&[Layer]>,
        _opacity: f32,
        _target: Target,
        _preview_size: Option<(u32, u32)>,
    ) -> Option<PendingRender> {
        None
    }

    pub fn complete_render(&mut self, _pending: PendingRender) -> Option<(PixelBuffer, Option<PixelBuffer>)> {
        None
    }

    pub fn full_layer(&self, _frame: PixelBuffer, _opacity: f32) -> Layer {
        Layer
    }

    pub fn render_preview_from_output(&mut self, _output: &PixelBuffer, _pw: u32, _ph: u32) -> Option<PixelBuffer> {
        None
    }
}

pub(super) fn direct_preview(_frame: &PixelBuffer, _w: u32, _h: u32) -> bool {
    false
}

pub fn image_size(_path: &str) -> Option<(f32, f32)> {
    None
}

pub fn chat_size(_chat: &ChatHighlight, _style: &ChatOverlayStyle, _max_width: f32) -> Option<(f32, f32)> {
    None
}

pub fn countdown_size(_countdown: &Countdown) -> Option<(f32, f32)> {
    None
}
