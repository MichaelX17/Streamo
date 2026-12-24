//! Configuración y capacidades multiplataforma para cámaras web (V4L2 y PipeWire Camera Portal).

/// Backend de captura de cámara.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CameraBackend {
    #[default]
    V4l2,
    PipeWire,
}

/// Formato de píxel preferido para captura V4L2.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CameraPixelFormat {
    #[default]
    Auto,
    Mjpeg,
    Yuyv,
    Nv12,
}

/// Configuración opcional aplicada al abrir una cámara.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct CameraConfig {
    pub backend: CameraBackend,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<u32>,
    pub format: CameraPixelFormat,
    pub brightness: Option<i32>,
    pub contrast: Option<i32>,
    pub saturation: Option<i32>,
    pub exposure_auto: Option<bool>,
    pub exposure_abs: Option<i32>,
    pub white_balance_auto: Option<bool>,
    pub white_balance_temp: Option<i32>,
}

/// Rango y valor actual de un control de cámara (brillo, contraste, saturación, exposición, balance de blancos).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraControlRange {
    pub id: u32,
    pub name: String,
    pub min: i32,
    pub max: i32,
    pub step: i32,
    pub default: i32,
    pub current: i32,
}

/// Capacidades reportadas por una cámara V4L2.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CameraCapabilities {
    pub formats: Vec<CameraPixelFormat>,
    pub resolutions: Vec<(u32, u32)>,
    pub framerates: Vec<u32>,
    pub controls: Vec<CameraControlRange>,
}

/// Consulta formatos, resoluciones, FPS y controles de una cámara.
pub fn query_camera_capabilities(device_id: &str) -> CameraCapabilities {
    #[cfg(target_os = "linux")]
    {
        crate::linux::v4l2::query_camera_capabilities(device_id)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = device_id;
        CameraCapabilities::default()
    }
}

/// Aplica un control de cámara en caliente (V4L2 `VIDIOC_S_CTRL` en Linux).
pub fn set_camera_control(device_id: &str, control_id: u32, value: i32) -> bool {
    #[cfg(target_os = "linux")]
    {
        crate::linux::v4l2::set_camera_control(device_id, control_id, value)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (device_id, control_id, value);
        false
    }
}
