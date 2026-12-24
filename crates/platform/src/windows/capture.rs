//! Captura de pantalla, ventanas y cámara en Windows 10/11.
//!
//! - **Pantalla y ventanas**: Windows.Graphics.Capture (`wgc.rs`) + `EnumDisplayMonitors` / `EnumWindows`.
//! - **Cámaras web**: Media Foundation (`mf_camera.rs`).
//! - **Micrófonos y audio del sistema**: WASAPI (`audio.rs`).

use crate::frame::FrameBuffer;
use crate::windows::audio;
use crate::windows::display::active_display_details;
use crate::windows::mf_camera::{self, MfCamera};
use crate::windows::wgc::{self, WgcStream};
use std::collections::HashMap;
use std::sync::Arc;

/// Código reservado para parada iniciada por el usuario.
pub const USER_STOPPED: isize = -3817;

/// Callback de entrega de fotogramas capturados.
pub type FrameCallback = Arc<dyn Fn(FrameBuffer) + Send + Sync>;

/// Permiso de cámara (`video`) o micrófono.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    Authorized,
    NotDetermined,
    Denied,
}

pub fn permission(_video: bool) -> Permission {
    Permission::Authorized
}

pub fn request_permission(_video: bool, then: impl Fn(bool) + Send + 'static) {
    then(true);
}

pub fn uses_portal_window_picker() -> bool {
    false
}

pub fn get_portal_restore_token(_is_window: bool, _target_id: u32) -> Option<String> {
    None
}

pub fn set_portal_restore_token(_is_window: bool, _target_id: u32, _token: Option<&str>) {}

pub fn clear_portal_restore_token(_is_window: bool, _target_id: u32) {}

pub fn screen_permission() -> bool {
    true
}

pub fn request_screen_permission() -> bool {
    true
}

/// Pantalla enumerable en Windows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Display {
    pub id: u32,
    pub uuid: String,
    pub name: String,
    pub width: u32,
    pub height: u32,
}

/// Ventana enumerable en Windows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
    pub id: u32,
    pub title: String,
    pub app: String,
    pub width: u32,
    pub height: u32,
}

/// Pantallas y ventanas disponibles para capturar.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Shareable {
    pub displays: Vec<Display>,
    pub windows: Vec<Window>,
}

/// Lista pantallas activas (`EnumDisplayMonitors`) y ventanas visibles capturables (`EnumWindows`).
pub fn list_shareable() -> Shareable {
    let displays = active_display_details()
        .into_iter()
        .map(|d| Display {
            id: d.id,
            uuid: d.uuid,
            name: d.name,
            width: d.width,
            height: d.height,
        })
        .collect();
    let windows = wgc::list_windows();
    Shareable { displays, windows }
}

/// Nombres legibles de las pantallas activas por `id`.
pub fn display_names() -> HashMap<u32, String> {
    active_display_details()
        .into_iter()
        .map(|d| (d.id, d.name))
        .collect()
}

/// Identificador de la pantalla principal (primera pantalla activa o 0).
pub fn main_display_id() -> u32 {
    active_display_details().first().map_or(0, |d| d.id)
}

/// Dispositivo de captura (cámara o micrófono).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub id: String,
    pub name: String,
}

/// Cámaras (`video == true`) o micrófonos disponibles.
pub fn list_devices(video: bool) -> Vec<Device> {
    if video {
        mf_camera::list_cameras()
    } else {
        audio::list_microphones()
    }
}

/// Dispositivo predeterminado del sistema.
pub fn default_device(video: bool) -> Option<Device> {
    if video {
        list_devices(true).into_iter().next()
    } else {
        audio::default_microphone()
    }
}

/// Identificador del dispositivo `id` (o del predeterminado) si está conectado.
pub fn connected_device_id(video: bool, id: Option<&str>) -> Option<String> {
    if video {
        mf_camera::connected_camera_id(id)
    } else {
        audio::connected_microphone_id(id)
    }
}

/// Destino de una captura de pantalla o ventana.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScreenTarget {
    Display { id: u32, cursor: bool },
    Window(u32),
    SystemAudio,
}

/// Opciones iniciales de un flujo de captura de pantalla/ventana.
#[derive(Clone, Copy, Debug)]
pub struct ScreenStreamOptions {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

/// Flujo activo de captura de pantalla o ventana en Windows (WGC).
pub struct ScreenStream(WgcStream);

impl ScreenStream {
    pub fn start(
        target: ScreenTarget,
        options: ScreenStreamOptions,
        on_frame: FrameCallback,
    ) -> Option<Self> {
        WgcStream::start(target, options.fps, on_frame).map(Self)
    }

    pub fn set_fps(&self, fps: u32) {
        self.0.set_fps(fps);
    }

    pub fn stopped_by_system(&self) -> Option<isize> {
        self.0.stopped_by_system()
    }

    pub fn stop(&self) {
        self.0.stop();
    }

    pub fn restore_token(&self) -> Option<&str> {
        None
    }
}

/// Flujo activo de cámara web en Windows (Media Foundation).
pub struct CameraStream(MfCamera);

impl CameraStream {
    pub fn start(
        device_id: Option<&str>,
        target_height: u32,
        target_fps: u32,
        on_frame: FrameCallback,
    ) -> Option<Self> {
        MfCamera::start(device_id, target_height, target_fps, on_frame).map(Self)
    }

    pub fn start_with_config(
        device_id: Option<&str>,
        config: &crate::camera_config::CameraConfig,
        target_height: u32,
        target_fps: u32,
        on_frame: FrameCallback,
    ) -> Option<Self> {
        Self::start(
            device_id,
            config.height.unwrap_or(target_height),
            config.fps.unwrap_or(target_fps),
            on_frame,
        )
    }

    pub fn device_id(&self) -> &str {
        self.0.device_id()
    }

    pub fn is_running(&self) -> bool {
        self.0.is_running()
    }

    pub fn device_connected(&self) -> bool {
        self.0.device_connected()
    }

    pub fn set_paused(&self, paused: bool) {
        self.0.set_paused(paused);
    }

    pub fn stop(&self) {
        self.0.stop();
    }
}
