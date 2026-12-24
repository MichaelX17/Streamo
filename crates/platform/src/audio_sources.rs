//! Fachada multiplataforma para fuentes de audio avanzadas (PipeWire, PulseAudio, ALSA, JACK).
//!
//! En Linux delega a los backends nativos cargados vía `dlopen` (`pw_audio`, `audio`,
//! `alsa_audio`, `jack_audio`). En macOS y Windows compila sin dependencias Linux y
//! expone enumeración/arranque seguros (vacío o micrófono por defecto).

#[cfg(target_os = "linux")]
use crate::linux::{
    alsa_audio::{AlsaAudioStream, list_alsa_devices},
    audio::{AudioCallback, AudioCaptureStream, list_pulse_inputs, list_pulse_outputs},
    jack_audio::{JackAudioStream, list_jack_devices},
    pw_audio::{PipeWireAudioStream, PwAudioKind, list_pw_audio_nodes},
};
use std::sync::Arc;
use std::time::Instant;

/// Callback de audio multiplataforma para fuentes adicionales.
pub type ExtraAudioCallback = Arc<dyn Fn(&[f32], usize, u32, Option<Instant>) + Send + Sync>;

/// Backend de captura de una fuente de audio de escena.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AudioSourceBackend {
    PipeWireApp,
    PipeWireInput,
    PipeWireOutput,
    PulseInput,
    PulseOutput,
    Alsa,
    Jack,
}

/// Dispositivo o aplicación enumerada para un [`AudioSourceBackend`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioSourceDevice {
    pub id: String,
    pub name: String,
    pub detail: String,
}

/// Enumera los dispositivos o aplicaciones disponibles para `backend`.
pub fn list_audio_source_devices(backend: AudioSourceBackend) -> Vec<AudioSourceDevice> {
    #[cfg(target_os = "linux")]
    {
        match backend {
            AudioSourceBackend::PipeWireApp => list_pw_audio_nodes(PwAudioKind::App),
            AudioSourceBackend::PipeWireInput => list_pw_audio_nodes(PwAudioKind::Input),
            AudioSourceBackend::PipeWireOutput => list_pw_audio_nodes(PwAudioKind::Output),
            AudioSourceBackend::PulseInput => list_pulse_inputs()
                .into_iter()
                .map(|d| AudioSourceDevice { detail: d.id.clone(), id: d.id, name: d.name })
                .collect(),
            AudioSourceBackend::PulseOutput => list_pulse_outputs()
                .into_iter()
                .map(|d| AudioSourceDevice { detail: d.id.clone(), id: d.id, name: d.name })
                .collect(),
            AudioSourceBackend::Alsa => list_alsa_devices(),
            AudioSourceBackend::Jack => list_jack_devices(),
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = backend;
        Vec::new()
    }
}

/// Stream de captura de audio activo para cualquier [`AudioSourceBackend`].
pub struct ExtraAudioStream {
    #[cfg(target_os = "linux")]
    inner: LinuxExtraStream,
}

#[cfg(target_os = "linux")]
enum LinuxExtraStream {
    PipeWire(PipeWireAudioStream),
    Pulse(AudioCaptureStream),
    Alsa(AlsaAudioStream),
    Jack(JackAudioStream),
}

impl ExtraAudioStream {
    pub fn start(backend: AudioSourceBackend, device_id: &str, callback: ExtraAudioCallback) -> Option<Self> {
        #[cfg(target_os = "linux")]
        {
            let cb: AudioCallback = callback;
            let inner = match backend {
                AudioSourceBackend::PipeWireApp => {
                    LinuxExtraStream::PipeWire(PipeWireAudioStream::start(PwAudioKind::App, device_id, cb)?)
                }
                AudioSourceBackend::PipeWireInput => {
                    LinuxExtraStream::PipeWire(PipeWireAudioStream::start(PwAudioKind::Input, device_id, cb)?)
                }
                AudioSourceBackend::PipeWireOutput => {
                    LinuxExtraStream::PipeWire(PipeWireAudioStream::start(PwAudioKind::Output, device_id, cb)?)
                }
                AudioSourceBackend::PulseInput => {
                    LinuxExtraStream::Pulse(AudioCaptureStream::start_pulse_input(device_id, cb)?)
                }
                AudioSourceBackend::PulseOutput => {
                    LinuxExtraStream::Pulse(AudioCaptureStream::start_pulse_output(device_id, cb)?)
                }
                AudioSourceBackend::Alsa => LinuxExtraStream::Alsa(AlsaAudioStream::start(device_id, cb)?),
                AudioSourceBackend::Jack => LinuxExtraStream::Jack(JackAudioStream::start(device_id, cb)?),
            };
            Some(Self { inner })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (backend, device_id, callback);
            None
        }
    }

    pub fn is_running(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            match &self.inner {
                LinuxExtraStream::PipeWire(s) => s.is_running(),
                LinuxExtraStream::Pulse(s) => s.is_running(),
                LinuxExtraStream::Alsa(s) => s.is_running(),
                LinuxExtraStream::Jack(s) => s.is_running(),
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    pub fn stop(self) {
        #[cfg(target_os = "linux")]
        match self.inner {
            LinuxExtraStream::PipeWire(s) => s.stop(),
            LinuxExtraStream::Pulse(s) => s.stop(),
            LinuxExtraStream::Alsa(s) => s.stop(),
            LinuxExtraStream::Jack(s) => s.stop(),
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    #[test]
    fn live_probe_all_linux_audio_source_backends() {
        let backends = [
            AudioSourceBackend::PipeWireApp,
            AudioSourceBackend::PipeWireInput,
            AudioSourceBackend::PipeWireOutput,
            AudioSourceBackend::PulseInput,
            AudioSourceBackend::PulseOutput,
            AudioSourceBackend::Alsa,
            AudioSourceBackend::Jack,
        ];
        for b in backends {
            let devs = list_audio_source_devices(b);
            let target = devs.first().map(|d| d.id.as_str()).unwrap_or("default");
            let samples_rx = Arc::new(AtomicUsize::new(0));
            let s_cb = samples_rx.clone();
            let cb: ExtraAudioCallback = Arc::new(move |samples, _ch, _rate, _at| {
                s_cb.fetch_add(samples.len(), Ordering::Relaxed);
            });
            if let Some(stream) = ExtraAudioStream::start(b, target, cb) {
                std::thread::sleep(Duration::from_millis(120));
                let _ = samples_rx.load(Ordering::Relaxed);
                stream.stop();
            }
        }
    }
}
