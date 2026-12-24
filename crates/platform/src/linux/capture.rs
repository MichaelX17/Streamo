//! Captura de pantalla, ventanas y cámara en Linux.
//!
//! - **Pantalla y ventanas**: XDG Desktop Portal (`ashpd`) + PipeWire (`libpipewire-0.3.so.0`
//!   cargado dinámicamente), con respaldo directo X11 (`x11rb`) cuando el portal no está
//!   disponible en una sesión X11.
//! - **Cámaras web**: V4L2 (`/dev/video*`) vía ioctls nativos del kernel Linux.
//! - **Micrófonos y audio del sistema**: PipeWire/PulseAudio (`audio.rs`).

use crate::camera_config::{CameraBackend, CameraConfig};
use crate::frame::FrameBuffer;
use crate::linux::audio;
use crate::linux::display::active_display_details;
use crate::linux::pipewire::PipeWireVideoStream;
use crate::linux::portal::{PortalError, PortalSession, open_camera, open_screencast};
use crate::linux::v4l2::{self, V4l2Camera};
use crate::linux::x11_capture::{self, X11CaptureStream};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// Devuelve `true` si la sesión gráfica actual es Wayland.
pub fn is_wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
        || std::env::var("XDG_SESSION_TYPE").is_ok_and(|v| v.eq_ignore_ascii_case("wayland"))
}

/// En Wayland, las ventanas se seleccionan mediante el diálogo nativo de XDG Desktop Portal
/// (X11/XWayland sólo ve aplicaciones XWayland como Steam).
pub fn uses_portal_window_picker() -> bool {
    is_wayland()
}

fn portal_token_key(is_window: bool, target_id: u32) -> String {
    if is_window { format!("window:{target_id}") } else { format!("display:{target_id}") }
}

fn portal_tokens_path() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("STREAMO_CONFIG_DIR")
        && !dir.is_empty()
    {
        return Some(PathBuf::from(dir).join("portal_tokens.tsv"));
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("streamo").join("portal_tokens.tsv"))
}

fn portal_token_store() -> &'static Mutex<HashMap<String, String>> {
    static STORE: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    STORE.get_or_init(|| {
        let mut map = HashMap::new();
        if let Some(path) = portal_tokens_path()
            && let Ok(text) = std::fs::read_to_string(path)
        {
            for line in text.lines() {
                if let Some((k, v)) = line.split_once('\t')
                    && !k.is_empty()
                    && !v.is_empty()
                {
                    map.insert(k.to_string(), v.to_string());
                }
            }
        }
        Mutex::new(map)
    })
}

fn persist_portal_tokens(map: &HashMap<String, String>) {
    let Some(path) = portal_tokens_path() else { return };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut out = String::new();
    let mut entries: Vec<(&String, &String)> = map.iter().collect();
    entries.sort_by(|a, b| a.0.cmp(b.0));
    for (k, v) in entries {
        out.push_str(k);
        out.push('\t');
        out.push_str(v);
        out.push('\n');
    }
    let _ = std::fs::write(path, out);
}

/// Obtiene el `restore_token` del portal guardado para un destino de pantalla/ventana.
pub fn get_portal_restore_token(is_window: bool, target_id: u32) -> Option<String> {
    let key = portal_token_key(is_window, target_id);
    portal_token_store().lock().ok()?.get(&key).cloned()
}

/// Registra o elimina un `restore_token` del portal para un destino de pantalla/ventana.
pub fn set_portal_restore_token(is_window: bool, target_id: u32, token: Option<&str>) {
    let key = portal_token_key(is_window, target_id);
    if let Ok(mut map) = portal_token_store().lock() {
        match token.filter(|t| !t.is_empty()) {
            Some(tok) => {
                map.insert(key, tok.to_string());
            }
            None => {
                map.remove(&key);
            }
        }
        persist_portal_tokens(&map);
    }
}

/// Borra el `restore_token` guardado para forzar que el portal vuelva a mostrar el selector.
pub fn clear_portal_restore_token(is_window: bool, target_id: u32) {
    set_portal_restore_token(is_window, target_id, None);
}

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
    let windows = if is_wayland() {
        // En Wayland las ventanas nativas no son visibles para X11/XWayland; la selección
        // se realiza mediante XDG Desktop Portal (`uses_portal_window_picker() == true`).
        Vec::new()
    } else {
        x11_capture::list_x11_windows()
    };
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
    restore_token: Option<String>,
}

impl ScreenStream {
    pub fn start(
        target: ScreenTarget,
        options: ScreenStreamOptions,
        on_frame: FrameCallback,
    ) -> Option<Self> {
        let (is_window, target_id, cursor, x11_window) = match target {
            ScreenTarget::Display { id, cursor } => (false, id, cursor, None),
            ScreenTarget::Window(id) => (true, id, true, Some(id)),
            ScreenTarget::SystemAudio => {
                return None;
            }
        };

        let saved_token = get_portal_restore_token(is_window, target_id);
        match open_screencast(is_window, cursor, saved_token.as_deref()) {
            Ok(portal) => {
                let token = portal.restore_token.clone();
                if let Some(ref tok) = token {
                    set_portal_restore_token(is_window, target_id, Some(tok));
                }
                if let Some(stream) =
                    PipeWireVideoStream::connect(portal.pw_fd, portal.node_id, options.fps, on_frame.clone())
                {
                    return Some(Self {
                        backend: ScreenBackend::PipeWire { stream, _portal: portal.session },
                        stopped: AtomicIsize::new(0),
                        restore_token: token,
                    });
                }
                if is_wayland() {
                    log::error!(
                        "PipeWire no pudo conectarse al stream del portal en Wayland; se evita el respaldo XWayland en negro"
                    );
                    return None;
                }
                log::warn!("PipeWire no pudo conectarse al stream del portal; probando respaldo X11");
            }
            Err(PortalError::UserCancelled) => {
                return Some(Self {
                    backend: ScreenBackend::Cancelled,
                    stopped: AtomicIsize::new(USER_STOPPED),
                    restore_token: None,
                });
            }
            Err(PortalError::Unavailable(reason)) => {
                if is_wayland() {
                    log::error!(
                        "XDG Desktop Portal no disponible en Wayland ({reason}); se evita el respaldo XWayland en negro"
                    );
                    return None;
                }
                log::info!("XDG Desktop Portal no disponible ({reason}); probando respaldo X11");
            }
        }

        if is_wayland() {
            return None;
        }

        let x11 = X11CaptureStream::start(x11_window, options.fps, on_frame)?;
        Some(Self {
            backend: ScreenBackend::X11(x11),
            stopped: AtomicIsize::new(0),
            restore_token: None,
        })
    }

    pub fn restore_token(&self) -> Option<&str> {
        self.restore_token.as_deref()
    }

    pub fn set_fps(&self, fps: u32) {
        match &self.backend {
            ScreenBackend::PipeWire { stream, .. } => stream.set_fps(fps),
            ScreenBackend::X11(x11) => x11.set_fps(fps),
            ScreenBackend::Cancelled => {}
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
        match &self.backend {
            ScreenBackend::PipeWire { stream, .. } => stream.stop(),
            ScreenBackend::X11(x11) => x11.stop(),
            ScreenBackend::Cancelled => {}
        }
    }
}

enum CameraBackendInner {
    V4l2(V4l2Camera),
    PipeWire { stream: PipeWireVideoStream, paused: Arc<std::sync::atomic::AtomicBool> },
}

/// Flujo activo de captura de cámara web (V4L2 o PipeWire Camera Portal BETA) en Linux.
pub struct CameraStream {
    device_id: String,
    inner: CameraBackendInner,
}

impl CameraStream {
    pub fn start(
        device_id: Option<&str>,
        target_height: u32,
        target_fps: u32,
        on_frame: FrameCallback,
    ) -> Option<Self> {
        Self::start_with_config(device_id, &CameraConfig::default(), target_height, target_fps, on_frame)
    }

    pub fn start_with_config(
        device_id: Option<&str>,
        config: &CameraConfig,
        target_height: u32,
        target_fps: u32,
        on_frame: FrameCallback,
    ) -> Option<Self> {
        if config.backend == CameraBackend::PipeWire
            || device_id.is_some_and(|id| id.starts_with("pipewire:"))
        {
            let pw_fd = match open_camera() {
                Ok(fd) => fd,
                Err(PortalError::UserCancelled) => {
                    log::info!("XDG Camera Portal cancelado por el usuario");
                    return None;
                }
                Err(PortalError::Unavailable(reason)) => {
                    log::warn!("XDG Camera Portal no disponible ({reason})");
                    return None;
                }
            };
            let paused = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let paused_cb = paused.clone();
            let cb: FrameCallback = Arc::new(move |frame| {
                if !paused_cb.load(Ordering::Relaxed) {
                    on_frame(frame);
                }
            });
            let stream = PipeWireVideoStream::connect_camera(pw_fd, config.fps.unwrap_or(target_fps).max(1), cb)?;
            return Some(Self {
                device_id: device_id.unwrap_or("pipewire:camera").to_string(),
                inner: CameraBackendInner::PipeWire { stream, paused },
            });
        }
        let inner = V4l2Camera::start_with_config(device_id, config, target_height, target_fps, on_frame)?;
        let device_id = inner.device_id().to_string();
        Some(Self { device_id, inner: CameraBackendInner::V4l2(inner) })
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    pub fn is_running(&self) -> bool {
        match &self.inner {
            CameraBackendInner::V4l2(v) => v.is_running(),
            CameraBackendInner::PipeWire { stream, .. } => stream.stopped_by_system().is_none(),
        }
    }

    pub fn device_connected(&self) -> bool {
        match &self.inner {
            CameraBackendInner::V4l2(v) => v.device_connected(),
            CameraBackendInner::PipeWire { stream, .. } => stream.stopped_by_system().is_none(),
        }
    }

    pub fn set_paused(&self, paused: bool) {
        match &self.inner {
            CameraBackendInner::V4l2(v) => v.set_paused(paused),
            CameraBackendInner::PipeWire { paused: p, .. } => p.store(paused, Ordering::Relaxed),
        }
    }

    pub fn stop(&self) {
        match &self.inner {
            CameraBackendInner::V4l2(v) => v.stop(),
            CameraBackendInner::PipeWire { stream, .. } => stream.stop(),
        }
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
