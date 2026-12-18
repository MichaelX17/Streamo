//! Stub de enumeración y captura de dispositivos para plataformas no-macOS.
//! Se implementará por plataforma en `BL-013` (Linux), `BL-014` (Windows) y `BL-015` (Audio).

use super::audio::AudioInput;
use super::capture::{DisplayRef, FrameSlot};
use crate::config::VideoSettings;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

static HIDE_NOTIFICATIONS: AtomicBool = AtomicBool::new(true);

pub fn screen_permission() -> bool {
    true
}

pub fn request_screen_permission() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq)]
pub struct DisplayInfo {
    pub id: u32,
    pub uuid: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WindowInfo {
    pub id: u32,
    pub title: String,
    pub app: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShareableContent {
    pub displays: Vec<DisplayInfo>,
    pub windows: Vec<WindowInfo>,
}

pub fn list_shareable() -> ShareableContent {
    ShareableContent::default()
}

pub fn display_names() -> HashMap<u32, String> {
    HashMap::new()
}

pub fn main_display_id() -> u32 {
    0
}

pub fn list_cameras() -> Vec<DeviceInfo> {
    Vec::new()
}

pub fn list_microphones() -> Vec<DeviceInfo> {
    Vec::new()
}

pub fn default_microphone() -> Option<DeviceInfo> {
    None
}

pub fn name_from_unique_id(_id: &str) -> Option<String> {
    None
}

pub fn set_hide_notifications(on: bool) {
    HIDE_NOTIFICATIONS.store(on, Ordering::Relaxed);
}

#[derive(Clone, Debug)]
pub enum ScreenTarget {
    Display { display: DisplayRef, cursor: bool },
    Window(u32),
    SystemAudio,
}

pub struct ScreenCapture;

impl ScreenCapture {
    pub fn start(
        _target: ScreenTarget,
        _slot: Option<Arc<FrameSlot>>,
        _audio: Option<Arc<AudioInput>>,
        _video: &VideoSettings,
        _active: Option<Arc<AtomicBool>>,
    ) -> Self {
        Self
    }
}

pub struct AvCapture {
    camera: bool,
}

impl AvCapture {
    pub fn camera(_device_id: &str, _slot: Arc<FrameSlot>, _canvas: (u32, u32), _active: Arc<AtomicBool>) -> Self {
        Self { camera: true }
    }

    pub fn microphone(_device_id: Option<&str>, _input: Arc<AudioInput>) -> Self {
        Self { camera: false }
    }

    pub fn needs_restart(&self, _follow_default: bool) -> bool {
        false
    }

    pub fn is_camera(&self) -> bool {
        self.camera
    }
}
