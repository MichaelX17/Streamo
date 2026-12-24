//! Captura de micrófono y audio del sistema (loopback) en Windows 10/11 vía WASAPI.

use crate::windows::capture::Device;
use crate::windows::process::{ThreadQos, set_thread_qos};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
    DEVICE_STATE_ACTIVE, IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceEnumerator,
    MMDeviceEnumerator, WAVE_FORMAT_PCM, WAVEFORMATEX, WAVEFORMATEXTENSIBLE, eCapture, eConsole,
    eMultimedia, eRender,
};

const WAVE_FORMAT_IEEE_FLOAT: u32 = 3;
const WAVE_FORMAT_EXTENSIBLE: u32 = 0xFFFE;
use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize, STGM_READ,
};
use windows::core::{GUID, HSTRING, PWSTR};

/// Callback de entrega de muestras PCM float32 intercaladas.
/// Parámetros: `(samples, channels, sample_rate, capture_time)`.
pub type AudioCallback = Arc<dyn Fn(&[f32], usize, u32, Option<Instant>) + Send + Sync>;

/// `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT`: `{00000003-0000-0010-8000-00aa00389b71}`.
const SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
/// `KSDATAFORMAT_SUBTYPE_PCM`: `{00000001-0000-0010-8000-00aa00389b71}`.
const SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);

struct ComGuard {
    uninit: bool,
}

impl ComGuard {
    fn init() -> Self {
        // SAFETY: `CoInitializeEx` es seguro en cualquier hilo; `RPC_E_CHANGED_MODE`
        // indica que COM ya estaba inicializado con otro modelo de apartamento.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self { uninit: hr.is_ok() && hr != RPC_E_CHANGED_MODE }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.uninit {
            // SAFETY: emparejado 1:1 con `CoInitializeEx` exitoso en este hilo.
            unsafe { CoUninitialize() };
        }
    }
}

fn create_enumerator() -> Option<IMMDeviceEnumerator> {
    // SAFETY: COM está inicializado en este hilo y `MMDeviceEnumerator` es un CLSID del sistema.
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.ok()
}

fn device_id_string(dev: &IMMDevice) -> Option<String> {
    // SAFETY: `dev` es un `IMMDevice` válido; `GetId` devuelve un buffer de `CoTaskMemAlloc`.
    let raw: PWSTR = unsafe { dev.GetId() }.ok()?;
    // SAFETY: `raw` es una cadena UTF-16 terminada en NUL propiedad del llamador.
    let s = unsafe { raw.to_string() }.ok();
    // SAFETY: `raw` fue asignado por COM mediante `CoTaskMemAlloc`.
    unsafe { CoTaskMemFree(Some(raw.0.cast())) };
    s.filter(|id| !id.is_empty())
}

fn device_friendly_name(dev: &IMMDevice, fallback: &str) -> String {
    // SAFETY: `dev` es un `IMMDevice` válido.
    let Ok(store) = (unsafe { dev.OpenPropertyStore(STGM_READ) }) else {
        return fallback.to_string();
    };
    // SAFETY: `store` es un `IPropertyStore` válido y `PKEY_Device_FriendlyName` es una clave estándar.
    let Ok(mut prop) = (unsafe { store.GetValue(&PKEY_Device_FriendlyName) }) else {
        return fallback.to_string();
    };
    let name = prop.to_string();
    // SAFETY: `prop` es un `PROPVARIANT` inicializado por `GetValue`.
    let _ = unsafe { PropVariantClear(&mut prop) };
    if name.is_empty() { fallback.to_string() } else { name }
}

fn device_info(dev: &IMMDevice) -> Option<Device> {
    let id = device_id_string(dev)?;
    let name = device_friendly_name(dev, &id);
    Some(Device { id, name })
}

/// Lista los micrófonos activos en Windows vía WASAPI.
pub fn list_microphones() -> Vec<Device> {
    let _com = ComGuard::init();
    let Some(enumerator) = create_enumerator() else {
        return Vec::new();
    };
    // SAFETY: `enumerator` es válido.
    let Ok(collection) = (unsafe { enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) }) else {
        return Vec::new();
    };
    // SAFETY: `collection` es válido.
    let count = unsafe { collection.GetCount() }.unwrap_or(0);
    let mut out = Vec::with_capacity(count as usize);
    for idx in 0..count {
        // SAFETY: `idx < count`.
        if let Ok(dev) = unsafe { collection.Item(idx) }
            && let Some(info) = device_info(&dev)
        {
            out.push(info);
        }
    }
    out
}

/// Micrófono predeterminado del sistema.
pub fn default_microphone() -> Option<Device> {
    let _com = ComGuard::init();
    let enumerator = create_enumerator()?;
    // SAFETY: `enumerator` es válido.
    let dev = unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eConsole) }
        // SAFETY: ídem (respaldo con rol multimedia).
        .or_else(|_| unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eMultimedia) })
        .ok()?;
    device_info(&dev)
}

/// Identificador del micrófono `wanted` (o del predeterminado) si está conectado.
pub fn connected_microphone_id(wanted: Option<&str>) -> Option<String> {
    if let Some(id) = wanted {
        return list_microphones().into_iter().find(|d| d.id == id).map(|d| d.id);
    }
    default_microphone().map(|d| d.id)
}

#[derive(Clone, Copy)]
enum SampleKind {
    F32,
    I16,
    I24,
    I32,
}

fn parse_wave_format(fmt: *const WAVEFORMATEX) -> Option<(usize, u32, SampleKind)> {
    if fmt.is_null() {
        return None;
    }
    // SAFETY: `fmt` fue devuelto por `IAudioClient::GetMixFormat`.
    let base = unsafe { *fmt };
    let channels = usize::from(base.nChannels);
    let sample_rate = base.nSamplesPerSec;
    if channels == 0 || sample_rate == 0 {
        return None;
    }
    let tag = u32::from(base.wFormatTag);
    let kind = if tag == WAVE_FORMAT_IEEE_FLOAT && base.wBitsPerSample == 32 {
        SampleKind::F32
    } else if tag == WAVE_FORMAT_PCM {
        match base.wBitsPerSample {
            16 => SampleKind::I16,
            24 => SampleKind::I24,
            32 => SampleKind::I32,
            _ => return None,
        }
    } else if tag == WAVE_FORMAT_EXTENSIBLE && base.cbSize >= 22 {
        // SAFETY: `wFormatTag == WAVE_FORMAT_EXTENSIBLE` y `cbSize >= 22` garantizan un `WAVEFORMATEXTENSIBLE` completo.
        let ext = unsafe { &*(fmt.cast::<WAVEFORMATEXTENSIBLE>()) };
        let sub = ext.SubFormat;
        if sub == SUBTYPE_IEEE_FLOAT && base.wBitsPerSample == 32 {
            SampleKind::F32
        } else if sub == SUBTYPE_PCM {
            match base.wBitsPerSample {
                16 => SampleKind::I16,
                24 => SampleKind::I24,
                32 => SampleKind::I32,
                _ => return None,
            }
        } else {
            return None;
        }
    } else {
        return None;
    };
    Some((channels, sample_rate, kind))
}

fn convert_samples(raw: &[u8], kind: SampleKind, out: &mut Vec<f32>) {
    out.clear();
    match kind {
        SampleKind::F32 => {
            out.reserve(raw.len() / 4);
            for chunk in raw.chunks_exact(4) {
                out.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
            }
        }
        SampleKind::I16 => {
            out.reserve(raw.len() / 2);
            for chunk in raw.chunks_exact(2) {
                let v = i16::from_le_bytes([chunk[0], chunk[1]]);
                out.push(f32::from(v) / 32768.0);
            }
        }
        SampleKind::I24 => {
            out.reserve(raw.len() / 3);
            for chunk in raw.chunks_exact(3) {
                let sign = if (chunk[2] & 0x80) != 0 { 0xFF } else { 0x00 };
                let v = i32::from_le_bytes([chunk[0], chunk[1], chunk[2], sign]);
                out.push(v as f32 / 8_388_608.0);
            }
        }
        SampleKind::I32 => {
            out.reserve(raw.len() / 4);
            for chunk in raw.chunks_exact(4) {
                let v = i32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                out.push((v as f64 / 2_147_483_648.0) as f32);
            }
        }
    }
}

/// Flujo activo de captura de audio WASAPI (micrófono o loopback del sistema).
pub struct AudioCaptureStream {
    device_id: String,
    loopback: bool,
    stop_flag: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    thread: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl AudioCaptureStream {
    /// Inicia la captura de un micrófono WASAPI (o el predeterminado si `device_id` es `None`).
    pub fn start_microphone(device_id: Option<&str>, on_audio: AudioCallback) -> Option<Self> {
        Self::start_inner(device_id.map(str::to_string), false, on_audio)
    }

    /// Inicia la captura de audio del sistema vía WASAPI loopback del dispositivo de salida predeterminado.
    pub fn start_system_audio(on_audio: AudioCallback) -> Option<Self> {
        Self::start_inner(None, true, on_audio)
    }

    /// Ejecuta la captura de audio del sistema de forma bloqueante en el hilo llamador hasta
    /// que `stop_flag` sea `true` o el flujo se desconecte. Evita el hilo supervisor redundante.
    pub fn run_system_audio_blocking(stop_flag: Arc<AtomicBool>, on_audio: AudioCallback) -> bool {
        let running = AtomicBool::new(false);
        Self::run_inner_blocking(None, true, &stop_flag, &running, None, on_audio)
    }

    fn run_inner_blocking(
        wanted_id: Option<String>,
        loopback: bool,
        stop_flag: &AtomicBool,
        running: &AtomicBool,
        ready_tx: Option<mpsc::SyncSender<Option<String>>>,
        on_audio: AudioCallback,
    ) -> bool {
        let _com = ComGuard::init();
        let Some(enumerator) = create_enumerator() else {
            if let Some(tx) = ready_tx {
                let _ = tx.send(None);
            }
            return false;
        };
        let device: Option<IMMDevice> = if loopback {
            // SAFETY: `enumerator` es válido.
            unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
                // SAFETY: ídem.
                .or_else(|_| unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia) })
                .ok()
        } else if let Some(id) = &wanted_id {
            let wide = HSTRING::from(id.as_str());
            // SAFETY: `enumerator` y `wide` son válidos.
            unsafe { enumerator.GetDevice(&wide) }.ok()
        } else {
            // SAFETY: `enumerator` es válido.
            unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eConsole) }
                // SAFETY: ídem.
                .or_else(|_| unsafe { enumerator.GetDefaultAudioEndpoint(eCapture, eMultimedia) })
                .ok()
        };
        let Some(device) = device else {
            if let Some(tx) = ready_tx {
                let _ = tx.send(None);
            }
            return false;
        };
        let resolved_id = device_id_string(&device).unwrap_or_default();
        // SAFETY: `device` es válido.
        let Ok(client) = (unsafe { device.Activate::<IAudioClient>(CLSCTX_ALL, None) }) else {
            if let Some(tx) = ready_tx {
                let _ = tx.send(None);
            }
            return false;
        };
        // SAFETY: `client` es válido; devuelve memoria asignada por `CoTaskMemAlloc`.
        let Ok(mix_fmt) = (unsafe { client.GetMixFormat() }) else {
            if let Some(tx) = ready_tx {
                let _ = tx.send(None);
            }
            return false;
        };
        let parsed = parse_wave_format(mix_fmt);
        let stream_flags = if loopback { AUDCLNT_STREAMFLAGS_LOOPBACK } else { 0 };
        // Búfer compartido de 20 ms (en unidades de 100 ns).
        let init_res = parsed.and_then(|info| {
            // SAFETY: `client` y `mix_fmt` son válidos.
            unsafe { client.Initialize(AUDCLNT_SHAREMODE_SHARED, stream_flags, 200_000, 0, mix_fmt, None) }
                .ok()
                .map(|()| info)
        });
        // SAFETY: `mix_fmt` fue devuelto por `GetMixFormat` (`CoTaskMemAlloc`).
        unsafe { CoTaskMemFree(Some(mix_fmt.cast())) };

        let Some((channels, sample_rate, kind)) = init_res else {
            if let Some(tx) = ready_tx {
                let _ = tx.send(None);
            }
            return false;
        };
        // SAFETY: `client` está inicializado.
        let Ok(capture) = (unsafe { client.GetService::<IAudioCaptureClient>() }) else {
            if let Some(tx) = ready_tx {
                let _ = tx.send(None);
            }
            return false;
        };
        // SAFETY: `client` está inicializado.
        if unsafe { client.Start() }.is_err() {
            if let Some(tx) = ready_tx {
                let _ = tx.send(None);
            }
            return false;
        }

        running.store(true, Ordering::Relaxed);
        if let Some(tx) = ready_tx {
            let _ = tx.send(Some(resolved_id));
        }

        let bytes_per_sample = match kind {
            SampleKind::F32 | SampleKind::I32 => 4,
            SampleKind::I16 => 2,
            SampleKind::I24 => 3,
        };
        let mut f32_buf = Vec::<f32>::with_capacity(channels * 1024);
        let mut broken = false;

        while !broken && !stop_flag.load(Ordering::Relaxed) {
            let mut got_packet = false;
            loop {
                // SAFETY: `capture` es un `IAudioCaptureClient` válido.
                let packet_frames = match unsafe { capture.GetNextPacketSize() } {
                    Ok(n) => n,
                    Err(_) => {
                        broken = true;
                        break;
                    }
                };
                if packet_frames == 0 {
                    break;
                }
                got_packet = true;
                let mut data_ptr = std::ptr::null_mut();
                let mut num_frames = 0u32;
                let mut flags = 0u32;
                // SAFETY: `capture` es válido; `GetBuffer` devuelve un puntero válido hasta `ReleaseBuffer`.
                if unsafe { capture.GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None) }.is_err() {
                    broken = true;
                    break;
                }
                let total_samples = (num_frames as usize).saturating_mul(channels);
                if (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0 || data_ptr.is_null() {
                    f32_buf.clear();
                    f32_buf.resize(total_samples, 0.0);
                } else {
                    let byte_len = total_samples.saturating_mul(bytes_per_sample);
                    // SAFETY: WASAPI garantiza `num_frames * channels * bytes_per_sample` bytes legibles en `data_ptr`.
                    let raw = unsafe { std::slice::from_raw_parts(data_ptr, byte_len) };
                    convert_samples(raw, kind, &mut f32_buf);
                }
                // SAFETY: emparejado 1:1 con `GetBuffer`.
                let _ = unsafe { capture.ReleaseBuffer(num_frames) };
                if !f32_buf.is_empty() && !stop_flag.load(Ordering::Relaxed) {
                    on_audio(&f32_buf, channels, sample_rate, Some(Instant::now()));
                }
            }
            if !got_packet && !broken {
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        running.store(false, Ordering::Relaxed);
        // SAFETY: `client` es válido.
        let _ = unsafe { client.Stop() };
        true
    }

    fn start_inner(wanted_id: Option<String>, loopback: bool, on_audio: AudioCallback) -> Option<Self> {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let running = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Option<String>>(1);

        let stop_t = stop_flag.clone();
        let running_t = running.clone();

        let thread = std::thread::Builder::new()
            .name(if loopback { "streamo-sysaud".into() } else { "streamo-mic".into() })
            .spawn(move || {
                set_thread_qos(ThreadQos::UserInteractive);
                Self::run_inner_blocking(wanted_id, loopback, &stop_t, &running_t, Some(ready_tx), on_audio);
            })
            .ok()?;

        match ready_rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Some(device_id)) => Some(Self {
                device_id,
                loopback,
                stop_flag,
                running,
                thread: std::sync::Mutex::new(Some(thread)),
            }),
            _ => {
                stop_flag.store(true, Ordering::Relaxed);
                let _ = thread.join();
                None
            }
        }
    }

    pub fn device_id(&self) -> &str {
        &self.device_id
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }

    pub fn device_connected(&self) -> bool {
        if self.loopback {
            return self.is_running();
        }
        connected_microphone_id(Some(&self.device_id)).is_some()
    }

    pub fn stop(&self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Ok(mut guard) = self.thread.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for AudioCaptureStream {
    fn drop(&mut self) {
        self.stop();
    }
}
