//! Codificador de vídeo para Windows 10/11 vía Media Foundation (`IMFTransform`).
//!
//! Prioriza MFTs de hardware (NVENC, AMD AMF, Intel QSV) mediante `MFTEnumEx`
//! con `MFT_ENUM_FLAG_HARDWARE` y cae automáticamente a los MFTs de software
//! (p. ej. `CMSH264EncoderMFT`) cuando no hay aceleración disponible o cuando
//! se solicita software explícitamente.

pub use crate::video_encode::{
    EncodedFrame, EncodedFrameCallback, VideoCodec, VideoEncoderParams, VideoProfile, VideoRateControl,
};

use crate::frame::FrameBuffer;
use crate::video_encode::{NaluPacker, extract_nv12_tight};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncCommonLowLatency, CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonQuality,
    CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncMPVDefaultBPictureCount,
    CODECAPI_AVEncMPVGOPSize, CODECAPI_AVEncVideoForceKeyFrame, ICodecAPI, IMFActivate,
    IMFTransform, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
    MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE,
    MF_MT_MAJOR_TYPE, MF_MT_MPEG2_PROFILE, MF_MT_SUBTYPE, MF_MT_VIDEO_NOMINAL_RANGE,
    MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK,
    MF_VERSION, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video,
    MFNominalRange_16_235, MFSTARTUP_NOSOCKET, MFShutdown, MFStartup, MFTEnumEx,
    MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG, MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_COMMAND_DRAIN,
    MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive, MFVideoPrimaries_BT709, MFVideoTransferMatrix_BT709,
    eAVEncCommonRateControlMode_CBR, eAVEncCommonRateControlMode_Quality,
    eAVEncCommonRateControlMode_UnconstrainedVBR, eAVEncH264VProfile_Base,
    eAVEncH264VProfile_High, eAVEncH264VProfile_Main,
};
use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::Variant::VARIANT;
use windows::core::Interface;

fn pack_u32_pair(hi: u32, lo: u32) -> u64 {
    (u64::from(hi) << 32) | u64::from(lo)
}

struct MfEncoderState {
    mft: IMFTransform,
    codec_api: Option<ICodecAPI>,
    provides_samples: bool,
    output_buf_size: u32,
    packer: NaluPacker,
    nv12_scratch: Vec<u8>,
}

// SAFETY: `MfEncoderState` sólo se accede bajo el `Mutex` interno de `PlatformVideoEncoder`.
unsafe impl Send for MfEncoderState {}

/// Codificador de vídeo nativo para Windows (Media Foundation).
pub struct PlatformVideoEncoder {
    width: u32,
    height: u32,
    hardware: bool,
    com_uninit: bool,
    bitrate_kbps: AtomicU32,
    invalidated: AtomicBool,
    callback: EncodedFrameCallback,
    state: Mutex<MfEncoderState>,
}

// SAFETY: todos los objetos COM/MF viven protegidos por `Mutex<MfEncoderState>` y el callback es `Send + Sync`.
unsafe impl Send for PlatformVideoEncoder {}
// SAFETY: ver arriba.
unsafe impl Sync for PlatformVideoEncoder {}

impl PlatformVideoEncoder {
    pub fn new(params: &VideoEncoderParams, callback: EncodedFrameCallback) -> Result<Self, i32> {
        let width = (params.width & !1).max(2);
        let height = (params.height & !1).max(2);
        let fps = params.fps.clamp(1, 1000);
        let bitrate_kbps = params.bitrate_kbps.clamp(100, 500_000);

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

        let created = create_and_configure_mft(params, width, height, fps, bitrate_kbps);
        let (state, hardware) = match created {
            Ok(pair) => pair,
            Err(code) => {
                // SAFETY: emparejado con `MFStartup` exitoso arriba.
                unsafe {
                    let _ = MFShutdown();
                }
                if com_uninit {
                    // SAFETY: emparejado con `CoInitializeEx`.
                    unsafe { CoUninitialize() };
                }
                return Err(code);
            }
        };

        log::info!(
            "Windows Media Foundation video encoder: {:?} ({}×{} @ {} fps, hardware={})",
            params.codec,
            width,
            height,
            fps,
            hardware,
        );

        Ok(Self {
            width,
            height,
            hardware,
            com_uninit,
            bitrate_kbps: AtomicU32::new(bitrate_kbps),
            invalidated: AtomicBool::new(false),
            callback,
            state: Mutex::new(state),
        })
    }

    pub fn hardware(&self) -> Option<bool> {
        Some(self.hardware)
    }

    pub fn set_bitrate(&self, kbps: u32) -> bool {
        let clamped = kbps.clamp(100, 500_000);
        let bps = clamped.saturating_mul(1000);
        let Ok(guard) = self.state.lock() else {
            return false;
        };
        let Some(ref api) = guard.codec_api else {
            return false;
        };
        let val = VARIANT::from(bps);
        // SAFETY: `api` es un `ICodecAPI` válido perteneciente al MFT activo.
        let ok = unsafe { api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &val) }.is_ok();
        if ok {
            self.bitrate_kbps.store(clamped, Ordering::Relaxed);
        }
        ok
    }

    pub fn encode_frame(
        &self,
        frame: &FrameBuffer,
        pts_ms: u64,
        duration_ms: u64,
        force_keyframe: bool,
    ) -> Result<(), i32> {
        if self.invalidated.load(Ordering::Acquire) {
            return Err(-12903);
        }

        let mut guard = self.state.lock().map_err(|_| -1)?;
        if !extract_nv12_tight(frame, self.width, self.height, &mut guard.nv12_scratch) {
            return Err(-50);
        }

        if force_keyframe && let Some(ref api) = guard.codec_api {
            let one = VARIANT::from(1u32);
            // SAFETY: `api` es un `ICodecAPI` válido.
            let _ = unsafe { api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &one) };
        }

        let in_bytes = guard.nv12_scratch.len();
        let pts_hns = (pts_ms.saturating_mul(10_000)) as i64;
        let dur_hns = (duration_ms.max(1).saturating_mul(10_000)) as i64;

        let submit = (|| -> windows::core::Result<()> {
            // SAFETY: crea un buffer de memoria MF de `in_bytes` bytes.
            let buf = unsafe { MFCreateMemoryBuffer(in_bytes as u32) }?;
            let mut ptr = std::ptr::null_mut();
            // SAFETY: `buf` es válido; `Lock` devuelve un puntero escribible de al menos `in_bytes`.
            unsafe {
                buf.Lock(&mut ptr, None, None)?;
                std::ptr::copy_nonoverlapping(guard.nv12_scratch.as_ptr(), ptr, in_bytes);
                buf.Unlock()?;
                buf.SetCurrentLength(in_bytes as u32)?;
            }
            // SAFETY: crea una muestra MF y adjunta el buffer NV12.
            let sample = unsafe { MFCreateSample() }?;
            // SAFETY: `sample` y `buf` son válidos.
            unsafe {
                sample.AddBuffer(&buf)?;
                sample.SetSampleTime(pts_hns)?;
                sample.SetSampleDuration(dur_hns)?;
                guard.mft.ProcessInput(0, &sample, 0)?;
            }
            Ok(())
        })();

        if let Err(e) = submit {
            return Err(e.code().0);
        }

        drain_outputs(&mut guard, &self.callback)
    }

    pub fn flush(&self) {
        if let Ok(mut guard) = self.state.lock() {
            // SAFETY: drena los frames pendientes del MFT activo.
            unsafe {
                let _ = guard.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0);
            }
            let _ = drain_outputs(&mut guard, &self.callback);
        }
    }

    pub fn invalidate(&self) {
        self.invalidated.store(true, Ordering::Release);
        if let Ok(guard) = self.state.lock() {
            // SAFETY: limpia las colas internas del MFT.
            unsafe {
                let _ = guard.mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            }
        }
    }
}

impl Drop for PlatformVideoEncoder {
    fn drop(&mut self) {
        self.flush();
        // SAFETY: emparejado con `MFStartup` en `new`.
        unsafe {
            let _ = MFShutdown();
        }
        if self.com_uninit {
            // SAFETY: emparejado con `CoInitializeEx` en `new`.
            unsafe { CoUninitialize() };
        }
    }
}

fn create_and_configure_mft(
    params: &VideoEncoderParams,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_kbps: u32,
) -> Result<(MfEncoderState, bool), i32> {
    let subtype = match params.codec {
        VideoCodec::H264 => MFVideoFormat_H264,
        VideoCodec::Hevc => MFVideoFormat_HEVC,
    };
    let mut attempts: Vec<(MFT_ENUM_FLAG, bool)> = Vec::new();
    if params.prefer_hardware {
        attempts.push((MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER, true));
        if params.allow_software_fallback {
            attempts.push((MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER, false));
        }
    } else {
        attempts.push((MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_ASYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER, false));
    }

    let mut last_err = -1i32;
    for (flags, is_hw) in attempts {
        let out_info = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype };
        let mut raw_activates: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count: u32 = 0;

        // SAFETY: `MFTEnumEx` devuelve un array asignado con `CoTaskMemAlloc` de longitud `count`.
        let enum_res = unsafe {
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                flags,
                None,
                Some(&out_info),
                &mut raw_activates,
                &mut count,
            )
        };
        if let Err(e) = enum_res {
            last_err = e.code().0;
            continue;
        }
        if raw_activates.is_null() || count == 0 {
            continue;
        }

        // SAFETY: `raw_activates` es válido para `count` elementos `Option<IMFActivate>`.
        let activates = unsafe { std::slice::from_raw_parts_mut(raw_activates, count as usize) };
        let mut chosen: Option<MfEncoderState> = None;

        for slot in activates.iter_mut() {
            if let Some(activate) = slot.take() {
                match activate_and_init_mft(&activate, params, width, height, fps, bitrate_kbps, subtype) {
                    Ok(state) => {
                        chosen = Some(state);
                        break;
                    }
                    Err(e) => {
                        last_err = e.code().0;
                    }
                }
            }
        }
        // Limpia los `IMFActivate` restantes antes de liberar el array COM.
        for slot in activates.iter_mut() {
            let _ = slot.take();
        }
        // SAFETY: `raw_activates` fue asignado por `MFTEnumEx` con `CoTaskMemAlloc`.
        unsafe { CoTaskMemFree(Some(raw_activates.cast())) };

        if let Some(state) = chosen {
            return Ok((state, is_hw));
        }
    }
    Err(last_err)
}

fn activate_and_init_mft(
    activate: &IMFActivate,
    params: &VideoEncoderParams,
    width: u32,
    height: u32,
    fps: u32,
    bitrate_kbps: u32,
    subtype: windows::core::GUID,
) -> windows::core::Result<MfEncoderState> {
    // SAFETY: `activate` es un `IMFActivate` válido devuelto por `MFTEnumEx`.
    let mft: IMFTransform = unsafe { activate.ActivateObject() }?;

    // Desbloquea MFTs asíncronos (típico en NVENC/AMF/QSV de Media Foundation).
    // SAFETY: `GetAttributes` sobre un MFT recién activado es seguro.
    if let Ok(attrs) = unsafe { mft.GetAttributes() } {
        // SAFETY: consulta y escritura de atributos estándar de MFT asíncrono.
        unsafe {
            if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                let _ = attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1);
            }
        }
    }

    let codec_api = mft.cast::<ICodecAPI>().ok();
    if let Some(ref api) = codec_api {
        let bps = bitrate_kbps.saturating_mul(1000);
        let gop = fps.saturating_mul(params.keyframe_sec.clamp(1, 10)).max(1);
        let rc_mode = if params.quality.is_some() {
            eAVEncCommonRateControlMode_Quality.0 as u32
        } else if params.rate_control == VideoRateControl::Cbr {
            eAVEncCommonRateControlMode_CBR.0 as u32
        } else {
            eAVEncCommonRateControlMode_UnconstrainedVBR.0 as u32
        };
        // SAFETY: `api` es un `ICodecAPI` válido; fallos opcionales de propiedades se ignoran.
        unsafe {
            let _ = api.SetValue(&CODECAPI_AVEncCommonRateControlMode, &VARIANT::from(rc_mode));
            if let Some(q) = params.quality {
                let q_u32 = (q.clamp(0.1, 1.0) * 100.0).round() as u32;
                let _ = api.SetValue(&CODECAPI_AVEncCommonQuality, &VARIANT::from(q_u32));
            } else {
                let _ = api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(bps));
            }
            let _ = api.SetValue(&CODECAPI_AVEncMPVGOPSize, &VARIANT::from(gop));
            let _ = api.SetValue(&CODECAPI_AVEncCommonLowLatency, &VARIANT::from(params.real_time));
            let _ = api.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &VARIANT::from(0u32));
        }
    }

    // SAFETY: crea el tipo de salida H.264/HEVC.
    let out_type = unsafe { MFCreateMediaType() }?;
    // SAFETY: `out_type` es válido.
    unsafe {
        out_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        out_type.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
        out_type.SetUINT32(&MF_MT_AVG_BITRATE, bitrate_kbps.saturating_mul(1000))?;
        out_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        out_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))?;
        out_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1))?;
        if params.codec == VideoCodec::H264 {
            let profile = match params.profile {
                VideoProfile::Baseline => eAVEncH264VProfile_Base.0 as u32,
                VideoProfile::Main => eAVEncH264VProfile_Main.0 as u32,
                VideoProfile::High => eAVEncH264VProfile_High.0 as u32,
            };
            let _ = out_type.SetUINT32(&MF_MT_MPEG2_PROFILE, profile);
        }
        mft.SetOutputType(0, &out_type, 0)?;
    }

    // SAFETY: crea el tipo de entrada NV12 BT.709 rango vídeo.
    let in_type = unsafe { MFCreateMediaType() }?;
    // SAFETY: `in_type` es válido.
    unsafe {
        in_type.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        in_type.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        in_type.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        in_type.SetUINT64(&MF_MT_FRAME_SIZE, pack_u32_pair(width, height))?;
        in_type.SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps, 1))?;
        let _ = in_type.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
        let _ = in_type.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
        let _ = in_type.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
        mft.SetInputType(0, &in_type, 0)?;
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
    }

    // SAFETY: consulta los requisitos del stream de salida 0.
    let stream_info = unsafe { mft.GetOutputStreamInfo(0) }?;
    let provides_samples = (stream_info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
    let output_buf_size = stream_info.cbSize.max(width.saturating_mul(height));

    Ok(MfEncoderState {
        mft,
        codec_api,
        provides_samples,
        output_buf_size,
        packer: NaluPacker::new(params.codec == VideoCodec::Hevc),
        nv12_scratch: Vec::with_capacity((width as usize) * (height as usize) * 3 / 2),
    })
}

fn drain_outputs(state: &mut MfEncoderState, callback: &EncodedFrameCallback) -> Result<(), i32> {
    loop {
        let mut out_buf = MFT_OUTPUT_DATA_BUFFER::default();
        if !state.provides_samples {
            // SAFETY: reserva una muestra de salida cuando el MFT no la provee.
            let sample = unsafe { MFCreateSample() }.map_err(|e| e.code().0)?;
            // SAFETY: reserva un buffer de salida de tamaño suficiente.
            let mem = unsafe { MFCreateMemoryBuffer(state.output_buf_size) }.map_err(|e| e.code().0)?;
            // SAFETY: adjunta el buffer a la muestra.
            unsafe { sample.AddBuffer(&mem) }.map_err(|e| e.code().0)?;
            out_buf.pSample = std::mem::ManuallyDrop::new(Some(sample));
        }

        let mut status: u32 = 0;
        let mut buffers = [out_buf];
        // SAFETY: `buffers` contiene un descriptor `MFT_OUTPUT_DATA_BUFFER` válido.
        let res = unsafe { state.mft.ProcessOutput(0, &mut buffers, &mut status) };

        let sample_opt = std::mem::ManuallyDrop::into_inner(buffers[0].pSample.clone());
        let _events = std::mem::ManuallyDrop::into_inner(buffers[0].pEvents.clone());

        match res {
            Ok(()) => {
                if let Some(sample) = sample_opt {
                    emit_mf_sample(&sample, &mut state.packer, callback);
                }
            }
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                // SAFETY: renegocia el tipo de salida tras cambio de formato reportado por el MFT.
                unsafe {
                    if let Ok(mt) = state.mft.GetOutputAvailableType(0, 0) {
                        let _ = state.mft.SetOutputType(0, &mt, 0);
                    }
                    if let Ok(info) = state.mft.GetOutputStreamInfo(0) {
                        state.provides_samples =
                            (info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
                        state.output_buf_size = info.cbSize.max(state.output_buf_size);
                    }
                }
            }
            Err(e) => {
                callback(Err(e.code().0));
                return Err(e.code().0);
            }
        }
    }
}

fn emit_mf_sample(
    sample: &windows::Win32::Media::MediaFoundation::IMFSample,
    packer: &mut NaluPacker,
    callback: &EncodedFrameCallback,
) {
    // SAFETY: consulta timestamp y buffer contiguo de la muestra devuelta por Media Foundation.
    let pts_ms = unsafe { sample.GetSampleTime() }.unwrap_or(0) / 10_000;
    // SAFETY: `ConvertToContiguousBuffer` es seguro sobre un `IMFSample` válido.
    let Ok(buf) = (unsafe { sample.ConvertToContiguousBuffer() }) else {
        return;
    };
    let mut ptr = std::ptr::null_mut();
    let mut cur_len: u32 = 0;
    // SAFETY: `Lock` devuelve un puntero legible de `cur_len` bytes hasta `Unlock`.
    if unsafe { buf.Lock(&mut ptr, None, Some(&mut cur_len)) }.is_err() {
        return;
    }
    let slice = if ptr.is_null() || cur_len == 0 {
        &[][..]
    } else {
        // SAFETY: `ptr` es válido para `cur_len` bytes mientras el buffer está bloqueado.
        unsafe { std::slice::from_raw_parts(ptr, cur_len as usize) }
    };
    let (data, keyframe, config) = packer.pack_access_unit(slice);
    // SAFETY: emparejado con `Lock` exitoso arriba.
    unsafe {
        let _ = buf.Unlock();
    }
    if !data.is_empty() {
        callback(Ok(EncodedFrame { pts_ms, dts_ms: pts_ms, keyframe, config, data }));
    }
}
