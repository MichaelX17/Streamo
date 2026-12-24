//! Implementación de `streamo-platform` para Linux.

pub mod aac;
pub(crate) mod alsa_audio;
pub mod audio;
pub mod capture;
pub mod display;
pub mod dmabuf;
pub mod encoder;
pub mod frame;
pub mod fs;
pub mod i18n;
pub mod input;
pub(crate) mod jack_audio;
pub mod media;
pub mod metrics;
mod pipewire;
mod portal;
pub mod process;
pub(crate) mod pw_audio;
pub mod secrets;
pub mod text;
pub(crate) mod v4l2;
pub mod vision;
pub mod web;
mod x11_capture;
