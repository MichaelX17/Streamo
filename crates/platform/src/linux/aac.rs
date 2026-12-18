//! Codificador AAC-LC para Linux vía `libfdk-aac.so.2` (cargado dinámicamente con `dlopen`).
//!
//! Genera unidades de acceso AAC-LC crudas (`TT_MP4_RAW`, sin cabecera ADTS),
//! compatibles con `src/engine/flv.rs` y `src/engine/recorder.rs`, con soporte
//! integrado de remuestreo (p. ej. 48 kHz -> 44,1 kHz).

use crate::audio_resample::{PcmBlockQueue, aac_lc_audio_specific_config};
use std::ffi::{c_int, c_uint, c_void};
use std::ptr::NonNull;
use std::sync::OnceLock;

const IN_AUDIO_DATA: c_int = 0;
const OUT_BITSTREAM_DATA: c_int = 3;

const AACENC_AOT: c_uint = 0x0100;
const AACENC_BITRATE: c_uint = 0x0101;
const AACENC_BITRATEMODE: c_uint = 0x0102;
const AACENC_SAMPLERATE: c_uint = 0x0103;
const AACENC_CHANNELMODE: c_uint = 0x0106;
const AACENC_CHANNELORDER: c_uint = 0x0107;
const AACENC_AFTERBURNER: c_uint = 0x0200;
const AACENC_TRANSMUX: c_uint = 0x0300;

const AOT_AAC_LC: c_uint = 2;
const TT_MP4_RAW: c_uint = 0;

#[repr(C)]
struct AacEncInfoStruct {
    max_out_buf_bytes: c_uint,
    max_anc_bytes: c_uint,
    in_buf_fill_level: c_uint,
    input_channels: c_uint,
    frame_length: c_uint,
    n_delay: c_uint,
    n_delay_core: c_uint,
    conf_buf: [u8; 64],
    conf_size: c_uint,
}

impl Default for AacEncInfoStruct {
    fn default() -> Self {
        Self {
            max_out_buf_bytes: 0,
            max_anc_bytes: 0,
            in_buf_fill_level: 0,
            input_channels: 0,
            frame_length: 0,
            n_delay: 0,
            n_delay_core: 0,
            conf_buf: [0; 64],
            conf_size: 0,
        }
    }
}

#[repr(C)]
struct AacEncBufDesc {
    num_bufs: c_int,
    bufs: *mut *mut c_void,
    buffer_identifiers: *mut c_int,
    buf_sizes: *mut c_int,
    buf_el_sizes: *mut c_int,
}

#[repr(C)]
struct AacEncInArgs {
    num_in_samples: c_int,
    num_anc_bytes: c_int,
}

#[repr(C)]
struct AacEncOutArgs {
    num_out_bytes: c_int,
    num_in_samples: c_int,
    num_anc_bytes: c_int,
    bit_res_state: c_int,
}

struct FdkAacApi {
    _lib: *mut c_void,
    open: unsafe extern "C" fn(*mut *mut c_void, c_uint, c_uint) -> c_int,
    close: unsafe extern "C" fn(*mut *mut c_void) -> c_int,
    set_param: unsafe extern "C" fn(*mut c_void, c_uint, c_uint) -> c_int,
    encode: unsafe extern "C" fn(
        *mut c_void,
        *const AacEncBufDesc,
        *const AacEncBufDesc,
        *const AacEncInArgs,
        *mut AacEncOutArgs,
    ) -> c_int,
    info: unsafe extern "C" fn(*mut c_void, *mut AacEncInfoStruct) -> c_int,
}

// SAFETY: `FdkAacApi` sólo guarda un handle de `dlopen` (nunca cerrado) y punteros a funciones C inmutables.
unsafe impl Send for FdkAacApi {}
// SAFETY: ver arriba.
unsafe impl Sync for FdkAacApi {}

unsafe fn load_sym<T>(handle: *mut c_void, name: &'static [u8]) -> Option<T> {
    // SAFETY: `handle` es válido y `name` termina en NUL.
    let sym = unsafe { libc::dlsym(handle, name.as_ptr().cast()) };
    if sym.is_null() {
        return None;
    }
    // SAFETY: el llamador garantiza que `T` coincide con la firma C del símbolo.
    Some(unsafe { std::mem::transmute_copy(&sym) })
}

fn fdk_api() -> Option<&'static FdkAacApi> {
    static API: OnceLock<Option<FdkAacApi>> = OnceLock::new();
    API.get_or_init(|| {
        let mut lib = std::ptr::null_mut();
        for name in [b"libfdk-aac.so.2\0".as_slice(), b"libfdk-aac.so\0".as_slice()] {
            // SAFETY: `name` termina en NUL y los flags de `dlopen` son válidos.
            lib = unsafe { libc::dlopen(name.as_ptr().cast(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            if !lib.is_null() {
                break;
            }
        }
        if lib.is_null() {
            log::error!("AAC: no se encontró `libfdk-aac.so.2` en el sistema");
            return None;
        }
        // SAFETY: los nombres coinciden con la ABI pública de `libfdk-aac.so.2`.
        unsafe {
            Some(FdkAacApi {
                _lib: lib,
                open: load_sym(lib, b"aacEncOpen\0")?,
                close: load_sym(lib, b"aacEncClose\0")?,
                set_param: load_sym(lib, b"aacEncoder_SetParam\0")?,
                encode: load_sym(lib, b"aacEncEncode\0")?,
                info: load_sym(lib, b"aacEncInfo\0")?,
            })
        }
    })
    .as_ref()
}

fn open_fdk_handle(
    api: &FdkAacApi,
    output_rate: u32,
    channels: u32,
    bitrate_bps: u32,
) -> Result<(NonNull<c_void>, AacEncInfoStruct), i32> {
    let mut handle: *mut c_void = std::ptr::null_mut();
    // SAFETY: `handle` es un puntero local válido.
    let rc = unsafe { (api.open)(&mut handle, 0, channels) };
    let handle = match NonNull::new(handle) {
        Some(h) if rc == 0 => h,
        _ => return Err(if rc != 0 { rc } else { -1 }),
    };

    let params: [(c_uint, c_uint); 8] = [
        (AACENC_AOT, AOT_AAC_LC),
        (AACENC_SAMPLERATE, output_rate),
        (AACENC_CHANNELMODE, channels),
        (AACENC_CHANNELORDER, 1), // WAVE order
        (AACENC_BITRATEMODE, 0),  // CBR
        (AACENC_BITRATE, bitrate_bps),
        (AACENC_TRANSMUX, TT_MP4_RAW),
        (AACENC_AFTERBURNER, 1),
    ];

    for (param, value) in params {
        // SAFETY: `handle` fue abierto por `aacEncOpen`.
        let rc = unsafe { (api.set_param)(handle.as_ptr(), param, value) };
        if rc != 0 {
            let mut raw = handle.as_ptr();
            // SAFETY: liberamos `handle` tras error de configuración.
            unsafe { (api.close)(&mut raw) };
            return Err(rc);
        }
    }

    // SAFETY: `aacEncEncode(handle, NULL, NULL, NULL, NULL)` inicializa la instancia.
    let rc = unsafe {
        (api.encode)(
            handle.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null_mut(),
        )
    };
    if rc != 0 {
        let mut raw = handle.as_ptr();
        // SAFETY: liberamos `handle` tras error de inicialización.
        unsafe { (api.close)(&mut raw) };
        return Err(rc);
    }

    let mut info = AacEncInfoStruct::default();
    // SAFETY: `handle` está inicializado y `info` es una estructura local válida.
    let rc = unsafe { (api.info)(handle.as_ptr(), &mut info) };
    if rc != 0 {
        let mut raw = handle.as_ptr();
        // SAFETY: liberamos `handle` tras error al consultar `info`.
        unsafe { (api.close)(&mut raw) };
        return Err(rc);
    }

    Ok((handle, info))
}

/// Codifica bloques de PCM float32 intercalado en paquetes AAC-LC crudos.
pub struct AacEncoder {
    api: &'static FdkAacApi,
    handle: NonNull<c_void>,
    output_rate: u32,
    channels: u32,
    frames_per_packet: u32,
    bitrate_bps: u32,
    leading_frames: u32,
    asc: Vec<u8>,
    queue: PcmBlockQueue,
    pcm_block: Vec<i16>,
    out: Vec<u8>,
}

// SAFETY: cada instancia de `HANDLE_AACENCODER` es independiente y todo acceso pasa por `&mut self`.
unsafe impl Send for AacEncoder {}

impl AacEncoder {
    /// `frames_per_packet` es el tamaño de bloque de `encode` (1024 en AAC-LC).
    /// Si `output_rate` difiere de `sample_rate`, se remuestrea internamente.
    pub fn new(
        sample_rate: u32,
        output_rate: u32,
        channels: u32,
        frames_per_packet: u32,
        bitrate_bps: u32,
    ) -> Result<Self, i32> {
        if !(8_000..=384_000).contains(&sample_rate)
            || !(8_000..=96_000).contains(&output_rate)
            || !(1..=7).contains(&channels)
            || !(1..=4096).contains(&frames_per_packet)
        {
            return Err(-50);
        }
        let api = fdk_api().ok_or(-2)?;
        let (handle, info) = open_fdk_handle(api, output_rate, channels, bitrate_bps)?;
        let out_cap = (info.max_out_buf_bytes as usize).max(8192);
        let conf_len = (info.conf_size as usize).min(info.conf_buf.len());
        let asc = if conf_len > 0 {
            info.conf_buf[..conf_len].to_vec()
        } else {
            aac_lc_audio_specific_config(output_rate, channels)
                .map(|b| b.to_vec())
                .unwrap_or_default()
        };
        let queue = PcmBlockQueue::new(sample_rate, output_rate, channels as usize, frames_per_packet as usize);
        Ok(Self {
            api,
            handle,
            output_rate,
            channels,
            frames_per_packet,
            bitrate_bps,
            leading_frames: info.n_delay,
            asc,
            queue,
            pcm_block: Vec::with_capacity((frames_per_packet * channels) as usize),
            out: vec![0u8; out_cap],
        })
    }

    /// Frames de retardo del codificador.
    pub fn leading_frames(&self) -> u32 {
        self.leading_frames
    }

    /// `AudioSpecificConfig` (ISO 14496-3) generada por el codificador.
    pub fn audio_specific_config(&self) -> &[u8] {
        &self.asc
    }

    /// Codifica exactamente un bloque (`frames_per_packet` frames intercalados).
    /// Devuelve el paquete AAC crudo, o `None` si el codificador/remuestreador aún acumula muestras.
    pub fn encode(&mut self, pcm: &[f32]) -> Result<Option<&[u8]>, i32> {
        let samples = (self.frames_per_packet as usize).saturating_mul(self.channels as usize);
        if pcm.len() != samples {
            return Err(-50);
        }
        self.queue.push_f32(pcm);
        if !self.queue.pop_block(&mut self.pcm_block) {
            return Ok(None);
        }

        let mut in_ptr = self.pcm_block.as_mut_ptr().cast::<c_void>();
        let mut in_id = IN_AUDIO_DATA;
        let mut in_size = (self.pcm_block.len() * size_of::<i16>()) as c_int;
        let mut in_el_size = size_of::<i16>() as c_int;
        let in_desc = AacEncBufDesc {
            num_bufs: 1,
            bufs: &mut in_ptr,
            buffer_identifiers: &mut in_id,
            buf_sizes: &mut in_size,
            buf_el_sizes: &mut in_el_size,
        };

        let mut out_ptr = self.out.as_mut_ptr().cast::<c_void>();
        let mut out_id = OUT_BITSTREAM_DATA;
        let mut out_size = self.out.len() as c_int;
        let mut out_el_size = 1;
        let out_desc = AacEncBufDesc {
            num_bufs: 1,
            bufs: &mut out_ptr,
            buffer_identifiers: &mut out_id,
            buf_sizes: &mut out_size,
            buf_el_sizes: &mut out_el_size,
        };

        let in_args = AacEncInArgs {
            num_in_samples: self.pcm_block.len() as c_int,
            num_anc_bytes: 0,
        };
        let mut out_args = AacEncOutArgs {
            num_out_bytes: 0,
            num_in_samples: 0,
            num_anc_bytes: 0,
            bit_res_state: 0,
        };

        // SAFETY: `self.handle` es válido y todos los descriptores apuntan a buffers vivos
        // (`self.pcm_block` y `self.out`) con los tamaños exactos declarados.
        let rc = unsafe {
            (self.api.encode)(self.handle.as_ptr(), &in_desc, &out_desc, &in_args, &mut out_args)
        };
        if rc != 0 {
            return Err(rc);
        }
        let n = (out_args.num_out_bytes.max(0) as usize).min(self.out.len());
        Ok((n > 0).then(|| &self.out[..n]))
    }

    /// Descarta lo que retiene el codificador (tras una discontinuidad).
    pub fn reset(&mut self) {
        self.queue.reset();
        if let Ok((fresh, info)) = open_fdk_handle(self.api, self.output_rate, self.channels, self.bitrate_bps) {
            let mut old = self.handle.as_ptr();
            self.handle = fresh;
            self.leading_frames = info.n_delay;
            // SAFETY: `old` era el handle anterior propiedad de `self` y ya ha sido reemplazado.
            unsafe { (self.api.close)(&mut old) };
        }
    }
}

impl Drop for AacEncoder {
    fn drop(&mut self) {
        let mut raw = self.handle.as_ptr();
        // SAFETY: `self.handle` es propio y se libera exactamente una vez.
        unsafe { (self.api.close)(&mut raw) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_sine_wave_to_valid_raw_aac_and_asc() {
        let mut enc = AacEncoder::new(48_000, 48_000, 2, 1024, 160_000).expect("FDK-AAC encoder");
        assert_eq!(enc.audio_specific_config(), &[0x11, 0x90]);
        let mut produced = 0usize;
        let mut total_bytes = 0usize;
        for block in 0..32usize {
            let mut pcm = vec![0.0f32; 1024 * 2];
            for i in 0..1024 {
                let t = (block * 1024 + i) as f32 / 48_000.0;
                let s = (std::f32::consts::TAU * 440.0 * t).sin() * 0.5;
                pcm[i * 2] = s;
                pcm[i * 2 + 1] = s;
            }
            if let Some(pkt) = enc.encode(&pcm).expect("encode") {
                assert!(!pkt.is_empty());
                // Unidades raw: no deben empezar con cabecera ADTS syncword 0xFFFx.
                assert!(!(pkt.len() >= 2 && pkt[0] == 0xFF && (pkt[1] & 0xF0) == 0xF0));
                produced += 1;
                total_bytes += pkt.len();
            }
        }
        assert!(produced >= 30, "esperaba >=30 paquetes AAC, obtuvo {produced}");
        assert!(total_bytes > 0);
    }

    #[test]
    fn resamples_48k_to_44k1_with_matching_asc() {
        let mut enc = AacEncoder::new(48_000, 44_100, 2, 1024, 160_000).expect("FDK-AAC 44.1k");
        assert_eq!(enc.audio_specific_config(), &[0x12, 0x10]);
        let mut produced = 0usize;
        let pcm = vec![0.1f32; 1024 * 2];
        for _ in 0..48 {
            if enc.encode(&pcm).expect("encode").is_some() {
                produced += 1;
            }
        }
        assert!((42..=45).contains(&produced), "48 bloques @48k -> {produced} paquetes @44.1k");
    }
}
