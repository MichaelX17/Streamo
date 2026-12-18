//! Codificador AAC-LC para Windows 10/11 vía Media Foundation (`CLSID_AACMFTEncoder`).
//!
//! Genera unidades de acceso AAC-LC crudas (`MF_MT_AAC_PAYLOAD_TYPE = 0`, sin
//! cabecera ADTS), compatibles con `src/engine/flv.rs` y `src/engine/recorder.rs`.

use crate::audio_resample::{PcmBlockQueue, aac_lc_audio_specific_config};
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Media::MediaFoundation::{
    CLSID_AACMFTEncoder, IMFTransform, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, MF_MT_AAC_PAYLOAD_TYPE,
    MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT,
    MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_VERSION, MFAudioFormat_AAC, MFAudioFormat_PCM, MFCreateMediaType, MFCreateMemoryBuffer,
    MFCreateSample, MFMediaType_Audio, MFSTARTUP_NOSOCKET, MFShutdown, MFStartup,
    MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};

/// Selecciona el bitrate admitido por el codificador AAC MFT de Media Foundation más cercano.
fn snap_mf_bitrate(bitrate_bps: u32) -> u32 {
    const SUPPORTED: [u32; 4] = [96_000, 128_000, 160_000, 192_000];
    *SUPPORTED
        .iter()
        .min_by_key(|&&b| b.abs_diff(bitrate_bps))
        .unwrap_or(&160_000)
}

/// Codifica bloques de PCM float32 intercalado en paquetes AAC-LC crudos.
pub struct AacEncoder {
    mft: IMFTransform,
    com_uninit: bool,
    channels: u32,
    frames_per_packet: u32,
    output_rate: u32,
    sample_index: u64,
    asc: Vec<u8>,
    queue: PcmBlockQueue,
    pcm_block: Vec<i16>,
    out: Vec<u8>,
}

// SAFETY: el codificador MFT se usa exclusivamente a través de `&mut self` (nunca desde dos hilos a la vez).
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
            || !matches!(output_rate, 44_100 | 48_000)
            || !(1..=2).contains(&channels)
            || !(1..=4096).contains(&frames_per_packet)
        {
            return Err(-50);
        }

        // SAFETY: `CoInitializeEx` es seguro en cualquier hilo.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let com_uninit = hr.is_ok() && hr != RPC_E_CHANGED_MODE;

        // SAFETY: `MFStartup` es seguro con `MF_VERSION` y se empareja con `MFShutdown` en `Drop`.
        if let Err(e) = unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) } {
            if com_uninit {
                // SAFETY: emparejado con `CoInitializeEx`.
                unsafe { CoUninitialize() };
            }
            return Err(e.code().0);
        }

        let init = (|| -> windows::core::Result<IMFTransform> {
            // SAFETY: COM y Media Foundation están inicializados en este proceso.
            let mft: IMFTransform = unsafe { CoCreateInstance(&CLSID_AACMFTEncoder, None, CLSCTX_INPROC_SERVER) }?;

            // SAFETY: `MFCreateMediaType` crea un descriptor de formato nuevo.
            let out_type = unsafe { MFCreateMediaType() }?;
            let mf_bps = snap_mf_bitrate(bitrate_bps);
            // SAFETY: `out_type` es un `IMFMediaType` válido.
            unsafe {
                out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                out_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
                out_type.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                out_type.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, output_rate)?;
                out_type.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels)?;
                out_type.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, mf_bps / 8)?;
                out_type.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?; // Raw AAC (sin ADTS)
                out_type.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)?;
                mft.SetOutputType(0, &out_type, 0)?;
            }

            // SAFETY: `MFCreateMediaType` crea el formato PCM de entrada.
            let in_type = unsafe { MFCreateMediaType() }?;
            let block_align = channels * 2;
            // SAFETY: `in_type` es un `IMFMediaType` válido.
            unsafe {
                in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                in_type.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
                in_type.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                in_type.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, output_rate)?;
                in_type.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels)?;
                in_type.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, block_align)?;
                in_type.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, output_rate * block_align)?;
                mft.SetInputType(0, &in_type, 0)?;
                mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
                mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            }
            Ok(mft)
        })();

        let mft = match init {
            Ok(m) => m,
            Err(e) => {
                // SAFETY: emparejado con `MFStartup` exitoso arriba.
                unsafe {
                    let _ = MFShutdown();
                }
                if com_uninit {
                    // SAFETY: emparejado con `CoInitializeEx`.
                    unsafe { CoUninitialize() };
                }
                return Err(e.code().0);
            }
        };

        let asc = aac_lc_audio_specific_config(output_rate, channels)
            .map(|b| b.to_vec())
            .unwrap_or_default();
        let queue = PcmBlockQueue::new(sample_rate, output_rate, channels as usize, frames_per_packet as usize);

        Ok(Self {
            mft,
            com_uninit,
            channels,
            frames_per_packet,
            output_rate,
            sample_index: 0,
            asc,
            queue,
            pcm_block: Vec::with_capacity((frames_per_packet * channels) as usize),
            out: vec![0u8; 8192],
        })
    }

    /// Frames de retardo del codificador AAC MFT (~1024 muestras).
    pub fn leading_frames(&self) -> u32 {
        self.frames_per_packet
    }

    /// `AudioSpecificConfig` (ISO 14496-3) para este formato.
    pub fn audio_specific_config(&self) -> &[u8] {
        &self.asc
    }

    /// Codifica exactamente un bloque (`frames_per_packet` frames intercalados).
    pub fn encode(&mut self, pcm: &[f32]) -> Result<Option<&[u8]>, i32> {
        let samples = (self.frames_per_packet as usize).saturating_mul(self.channels as usize);
        if pcm.len() != samples {
            return Err(-50);
        }
        self.queue.push_f32(pcm);
        if !self.queue.pop_block(&mut self.pcm_block) {
            return Ok(None);
        }

        let in_bytes = self.pcm_block.len() * size_of::<i16>();
        let pts_hns = (self.sample_index * 10_000_000 / u64::from(self.output_rate)) as i64;
        let dur_hns = (u64::from(self.frames_per_packet) * 10_000_000 / u64::from(self.output_rate)) as i64;
        self.sample_index = self.sample_index.saturating_add(u64::from(self.frames_per_packet));

        let encoded_len = (|| -> windows::core::Result<Option<usize>> {
            // SAFETY: crea un `IMFMediaBuffer` de `in_bytes` bytes.
            let in_buf = unsafe { MFCreateMemoryBuffer(in_bytes as u32) }?;
            let mut ptr = std::ptr::null_mut();
            // SAFETY: `in_buf` es válido y tiene capacidad `in_bytes`.
            unsafe {
                in_buf.Lock(&mut ptr, None, None)?;
                std::ptr::copy_nonoverlapping(self.pcm_block.as_ptr().cast::<u8>(), ptr, in_bytes);
                in_buf.Unlock()?;
                in_buf.SetCurrentLength(in_bytes as u32)?;
            }

            // SAFETY: crea un `IMFSample` con `in_buf`.
            let in_sample = unsafe { MFCreateSample() }?;
            // SAFETY: `in_sample` y `in_buf` son válidos.
            unsafe {
                in_sample.AddBuffer(&in_buf)?;
                in_sample.SetSampleTime(pts_hns)?;
                in_sample.SetSampleDuration(dur_hns)?;
                self.mft.ProcessInput(0, &in_sample, 0)?;
            }

            // SAFETY: crea un `IMFSample` de salida con capacidad suficiente para un paquete AAC.
            let out_sample = unsafe { MFCreateSample() }?;
            // SAFETY: reserva un buffer de salida de 8192 bytes.
            let out_buf = unsafe { MFCreateMemoryBuffer(self.out.len() as u32) }?;
            // SAFETY: adjunta `out_buf` a `out_sample`.
            unsafe { out_sample.AddBuffer(&out_buf)? };

            let mut out_data = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: std::mem::ManuallyDrop::new(Some(out_sample.clone())),
                dwStatus: 0,
                pEvents: std::mem::ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            // SAFETY: `self.mft` y `out_data` son válidos.
            let res = unsafe { self.mft.ProcessOutput(0, &mut out_data, &mut status) };
            // SAFETY: libera la referencia `ManuallyDrop` que entregamos en `out_data`.
            unsafe {
                std::mem::ManuallyDrop::drop(&mut out_data[0].pSample);
                std::mem::ManuallyDrop::drop(&mut out_data[0].pEvents);
            }
            if let Err(e) = res {
                if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT {
                    return Ok(None);
                }
                return Err(e);
            }

            // SAFETY: `out_sample` contiene el paquete codificado.
            let contig = unsafe { out_sample.ConvertToContiguousBuffer() }?;
            let mut out_ptr = std::ptr::null_mut();
            let mut out_len = 0u32;
            // SAFETY: `contig` es un `IMFMediaBuffer` válido.
            unsafe {
                contig.Lock(&mut out_ptr, None, Some(&mut out_len))?;
                let n = (out_len as usize).min(self.out.len());
                if !out_ptr.is_null() && n > 0 {
                    std::ptr::copy_nonoverlapping(out_ptr, self.out.as_mut_ptr(), n);
                }
                contig.Unlock()?;
                Ok((n > 0).then_some(n))
            }
        })();

        match encoded_len {
            Ok(Some(n)) => Ok(Some(&self.out[..n])),
            Ok(None) => Ok(None),
            Err(e) => Err(e.code().0),
        }
    }

    /// Descarta lo que retiene el codificador (tras una discontinuidad).
    pub fn reset(&mut self) {
        self.queue.reset();
        self.sample_index = 0;
        // SAFETY: `self.mft` es válido.
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
        }
    }
}

impl Drop for AacEncoder {
    fn drop(&mut self) {
        // SAFETY: emparejado 1:1 con `MFStartup` en `new`.
        unsafe {
            let _ = MFShutdown();
        }
        if self.com_uninit {
            // SAFETY: emparejado 1:1 con `CoInitializeEx` en `new`.
            unsafe { CoUninitialize() };
        }
    }
}
