//! Captura de pantalla, ventanas y cámara en Linux.
//!
//! - **Pantalla y ventanas**: XDG Desktop Portal (`ashpd`) + PipeWire (`libpipewire-0.3.so.0`
//!   cargado dinámicamente), con respaldo directo X11 (`x11rb`) cuando el portal no está
//!   disponible en una sesión X11.
//! - **Cámaras web**: V4L2 (`/dev/video*`) vía ioctls nativos del kernel Linux.
//! - **Micrófonos y audio del sistema**: PipeWire/PulseAudio (`audio.rs`).

use crate::frame::FrameBuffer;
use crate::linux::audio;
use crate::linux::display::active_display_details;
use crate::linux::pipewire::PipeWireVideoStream;
use crate::linux::portal::{PortalError, PortalSession, open_screencast};
use crate::linux::v4l2::{self, V4l2Camera};
use crate::linux::x11_capture::{self, X11CaptureStream};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering};

/// Código reservado para parada iniciada por el usuario (p. ej. diálogo del portal cancelado).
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
    // En Linux el acceso a `/dev/video*` y PipeWire lo gestiona el sistema/portal sin prompt previo.
    Permission::Authorized
}

pub fn request_permission(_video: bool, then: impl Fn(bool) + Send + 'static) {
    then(true);
}

pub fn screen_permission() -> bool {
    true
}

pub fn request_screen_permission() -> bool {
    true
}

/// Pantalla enumerable en Linux.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Display {
    pub id: u32,
    pub uuid: String,
    pub name: String,
    pub width: u32,
    pub height: u32,
}

/// Ventana enumerable en Linux (X11/XWayland).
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

/// Lista pantallas (DRM sysfs, con respaldo X11) y ventanas (X11/XWayland).
pub fn list_shareable() -> Shareable {
    let mut displays: Vec<Display> = active_display_details()
        .into_iter()
        .map(|d| Display {
            id: d.id,
            uuid: d.uuid,
            name: d.name,
            width: d.width,
            height: d.height,
        })
        .collect();
    if displays.is_empty()
        && let Some(fallback) = x11_capture::fallback_x11_display()
    {
        displays.push(fallback);
    }
    let windows = x11_capture::list_x11_windows();
    Shareable { displays, windows }
}

/// Nombres legibles de las pantallas activas por `id`.
pub fn display_names() -> HashMap<u32, String> {
    list_shareable()
        .displays
        .into_iter()
        .map(|d| (d.id, d.name))
        .collect()
}

/// Identificador de la pantalla principal (primera pantalla activa o 0).
pub fn main_display_id() -> u32 {
    list_shareable().displays.first().map_or(0, |d| d.id)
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
        v4l2::list_cameras()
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
        v4l2::connected_camera_id(id)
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

enum ScreenBackend {
    PipeWire {
        stream: PipeWireVideoStream,
        _portal: PortalSession,
    },
    X11(X11CaptureStream),
    Cancelled,
}

/// Flujo activo de captura de pantalla o ventana en Linux.
pub struct ScreenStream {
    backend: ScreenBackend,
    stopped: AtomicIsize,
}

impl ScreenStream {
    pub fn start(
        target: ScreenTarget,
        options: ScreenStreamOptions,
        on_frame: FrameCallback,
    ) -> Option<Self> {
        let (is_window, cursor, x11_window) = match target {
            ScreenTarget::Display { cursor, .. } => (false, cursor, None),
            ScreenTarget::Window(id) => (true, true, Some(id)),
            ScreenTarget::SystemAudio => {
                // El audio del sistema en Linux se implementará en `BL-015` (`XP-11`).
                return None;
            }
        };

        match open_screencast(is_window, cursor) {
            Ok(portal) => {
                if let Some(stream) =
                    PipeWireVideoStream::connect(portal.pw_fd, portal.node_id, options.fps, on_frame.clone())
                {
                    return Some(Self {
                        backend: ScreenBackend::PipeWire { stream, _portal: portal.session },
                        stopped: AtomicIsize::new(0),
                    });
                }
                log::warn!("PipeWire no pudo conectarse al stream del portal; probando respaldo X11");
            }
            Err(PortalError::UserCancelled) => {
                return Some(Self {
                    backend: ScreenBackend::Cancelled,
                    stopped: AtomicIsize::new(USER_STOPPED),
                });
            }
            Err(PortalError::Unavailable(reason)) => {
                log::info!("XDG Desktop Portal no disponible ({reason}); probando respaldo X11");
            }
        }

        let x11 = X11CaptureStream::start(x11_window, options.fps, on_frame)?;
        Some(Self {
            backend: ScreenBackend::X11(x11),
            stopped: AtomicIsize::new(0),
        })
    }

    pub fn set_fps(&self, fps: u32) {
        if let ScreenBackend::X11(x11) = &self.backend {
            x11.set_fps(fps);
        }
    }

    pub fn stopped_by_system(&self) -> Option<isize> {
        let direct = self.stopped.load(Ordering::Relaxed);
        if direct != 0 {
            return Some(direct);
        }
        match &self.backend {
            ScreenBackend::PipeWire { stream, .. } => stream.stopped_by_system(),
            ScreenBackend::X11(x11) => x11.stopped_by_system(),
            ScreenBackend::Cancelled => Some(USER_STOPPED),
        }
    }

    pub fn stop(&self) {
        if let ScreenBackend::X11(x11) = &self.backend {
            x11.stop();
        }
    }
}

/// Flujo activo de captura de cámara web (V4L2) en Linux.
pub struct CameraStream {
    inner: V4l2Camera,
}

impl CameraStream {
    pub fn start(
        device_id: Option<&str>,
        target_height: u32,
        target_fps: u32,
        on_frame: FrameCallback,
    ) -> Option<Self> {
        let inner = V4l2Camera::start(device_id, target_height, target_fps, on_frame)?;
        Some(Self { inner })
    }

    pub fn device_id(&self) -> &str {
        self.inner.device_id()
    }

    pub fn is_running(&self) -> bool {
        self.inner.is_running()
    }

    pub fn device_connected(&self) -> bool {
        self.inner.device_connected()
    }

    pub fn set_paused(&self, paused: bool) {
        self.inner.set_paused(paused);
    }

    pub fn stop(&self) {
        self.inner.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_capture_enumeration_is_safe_and_consistent() {
        assert_eq!(permission(true), Permission::Authorized);
        assert!(screen_permission());
        let shareable = list_shareable();
        let names = display_names();
        for display in &shareable.displays {
            assert!(names.contains_key(&display.id));
            assert!(display.width > 0 && display.height > 0);
        }
        if let Some(first) = shareable.displays.first() {
            assert_eq!(main_display_id(), first.id);
        }
        // Enumerar cámaras V4L2 nunca debe fallar aunque no haya hardware conectado.
        let cameras = list_cameras_for_test();
        if let Some(cam) = cameras.first() {
            assert_eq!(connected_device_id(true, Some(&cam.id)).as_deref(), Some(cam.id.as_str()));
        }
        assert_eq!(connected_device_id(true, Some("/dev/video99999")), None);
    }

    fn list_cameras_for_test() -> Vec<Device> {
        list_devices(true)
    }
}
