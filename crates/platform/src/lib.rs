// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Capa segura sobre los frameworks de macOS que usa Streamo.
//!
//! Todo el código `unsafe` del proyecto vive en este crate: llamadas FFI
//! (VideoToolbox, AudioToolbox, CoreMedia, IOKit, libc), métodos de
//! Objective-C que `objc2` todavía marca como `unsafe` (no auditados),
//! delegados (`define_class!`) y el acceso a la memoria de los `CVPixelBuffer`.
//!
//! Cada función pública es segura con cualquier argumento: los requisitos de
//! cada llamada se comprueban o se garantizan aquí, y cada bloque `unsafe`
//! explica por qué es correcto. La aplicación (`streamo`) declara
//! `#![forbid(unsafe_code)]` y sólo usa estas APIs.

#![deny(unsafe_op_in_unsafe_fn)]
#![warn(clippy::undocumented_unsafe_blocks)]

#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;

#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "linux")]
pub use linux::*;

#[cfg(target_os = "windows")]
pub mod windows;
#[cfg(target_os = "windows")]
pub use windows::*;

#[cfg(not(target_os = "macos"))]
pub(crate) mod audio_resample;
pub mod audio_sources;
pub mod camera_config;
#[cfg(not(target_os = "macos"))]
pub(crate) mod ffmpeg_media;
pub mod frame;
pub mod net;
#[cfg(not(target_os = "macos"))]
pub(crate) mod onnx_vision;
#[cfg(not(target_os = "macos"))]
pub(crate) mod pixel_convert;
pub mod raster;
pub mod speex;
pub mod vst2;
pub(crate) mod secrets_common;
#[cfg(not(target_os = "macos"))]
pub(crate) mod skia_text;
#[cfg(any(not(target_os = "macos"), test))]
pub mod video_encode;
pub(crate) mod vision_common;
pub(crate) mod web_common;

/// Clase de calidad de servicio (QoS) de un hilo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadQos {
    /// Plazos de cada frame o bloque de audio: núcleos de rendimiento y
    /// temporizadores sin holgura (un `sleep` despierta a su hora).
    UserInteractive,
    /// Trabajo que alguien espera (decodificar vídeo, enviar a la red).
    UserInitiated,
    /// Trabajo de fondo sin plazo estricto.
    Utility,
}

/// Estado térmico del equipo.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum ThermalState {
    #[default]
    Nominal,
    Fair,
    Serious,
    Critical,
}

/// Ámbito de una lectura de uso de GPU.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GpuUsageScope {
    /// Uso atribuido sólo a este proceso (p. ej. DRM `fdinfo` en Linux).
    PerProcess,
    /// Uso agregado de toda la GPU del sistema (`IOAccelerator` / `sysfs`).
    #[default]
    SystemWide,
}

/// Lectura de uso de GPU (%) junto con el ámbito de medición.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GpuUsage {
    pub percent: f32,
    pub scope: GpuUsageScope,
}

/// Ejecuta `f` dentro de un `autoreleasepool` en macOS y directamente en otros sistemas.
#[inline]
pub fn with_autorelease_pool<R>(f: impl FnOnce() -> R) -> R {
    #[cfg(target_os = "macos")]
    {
        objc2::rc::autoreleasepool(|_| f())
    }
    #[cfg(not(target_os = "macos"))]
    {
        f()
    }
}

/// Ejecuta código de Rust llamado desde el sistema (callbacks, delegados,
/// bloques) dentro de un `autoreleasepool` en macOS. Un pánico no puede
/// atravesar marcos de C/Objective-C: si ocurre, el hook ya lo ha registrado en
/// disco y se devuelve el valor de reserva sin tumbar la emisión.
pub(crate) fn from_system_or<R>(default: R, f: impl FnOnce() -> R) -> R {
    #[cfg(target_os = "macos")]
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| objc2::rc::autoreleasepool(|_| f())));
    #[cfg(not(target_os = "macos"))]
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
    match res {
        Ok(value) => value,
        Err(_) => default,
    }
}

pub(crate) fn from_system(f: impl FnOnce()) {
    from_system_or((), f);
}
