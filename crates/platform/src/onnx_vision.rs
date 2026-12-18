//! Segmentación de personas multiplataforma (Linux y Windows) sobre ONNX Runtime (`ort`).
//!
//! - Carga dinámica (`load-dynamic`) de `libonnxruntime.so` / `onnxruntime.dll`:
//!   no enlaza ni empaqueta binarios de ONNX Runtime ni pesos del modelo en el
//!   ejecutable, manteniendo el binario pequeño y compatible con GPL-3.0.
//! - Proveedores de ejecución: DirectML en Windows y CUDA en Linux, con reserva
//!   automática a CPU si el acelerador no está disponible.
//! - Soporta modelos estándar de segmentación de retrato (`NCHW` o `NHWC`, salida
//!   de 1 canal de probabilidad/logits o 2 canales fondo/persona) devolviendo un
//!   `FrameBuffer` en formato `PixelFormat::R8` reciclado en pool.

use crate::frame::{ColorMatrix, FrameBuffer, FrameBufferPool, PixelFormat};
pub use crate::vision_common::VisionError;
use ort::environment::Environment;
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;
use ort::value::{TensorRef, ValueType};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// Nombre de la variable de entorno para indicar un archivo `.onnx` concreto.
pub const ENV_MODEL_PATH: &str = "STREAMO_SEGMENT_MODEL";
/// URL opcional para descarga perezosa bajo demanda del modelo `.onnx`.
pub const ENV_MODEL_URL: &str = "STREAMO_SEGMENT_MODEL_URL";
/// Variable estándar de `ort` para indicar la ruta de la biblioteca compartida.
pub const ENV_ORT_DYLIB: &str = "ORT_DYLIB_PATH";

/// Disposición de canales en un tensor 4D de imagen o máscara.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TensorLayout {
    Nchw,
    Nhwc,
}

/// Especificación del tensor de entrada esperada por el modelo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct InputSpec {
    pub layout: TensorLayout,
    pub width: usize,
    pub height: usize,
}

impl InputSpec {
    fn default_for(fast: bool) -> Self {
        if fast {
            Self { layout: TensorLayout::Nhwc, width: 256, height: 144 }
        } else {
            Self { layout: TensorLayout::Nhwc, width: 256, height: 256 }
        }
    }

    fn tensor_shape(self) -> [usize; 4] {
        match self.layout {
            TensorLayout::Nchw => [1, 3, self.height, self.width],
            TensorLayout::Nhwc => [1, self.height, self.width, 3],
        }
    }

    fn element_count(self) -> usize {
        3 * self.width * self.height
    }
}

/// Directorio local del usuario donde se buscan o descargan los modelos `.onnx`.
pub fn default_model_dir() -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(xdg).join("streamo").join("models"));
        }
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|h| PathBuf::from(h).join(".local").join("share").join("streamo").join("models"))
    }
    #[cfg(target_os = "windows")]
    {
        std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(|d| PathBuf::from(d).join("streamo").join("models"))
    }
}

/// Nombres de archivo preferidos según el modo (`fast` prioriza el modelo apaisado).
fn preferred_model_names(fast: bool) -> &'static [&'static str] {
    if fast {
        &["selfie_segmentation_landscape.onnx", "selfie_segmentation.onnx", "person_segmentation.onnx"]
    } else {
        &["selfie_segmentation.onnx", "selfie_segmentation_landscape.onnx", "person_segmentation.onnx"]
    }
}

/// Lista ordenada de rutas candidatas para el modelo de segmentación.
pub fn model_candidates(fast: bool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(explicit) = std::env::var_os(ENV_MODEL_PATH).filter(|v| !v.is_empty()) {
        out.push(PathBuf::from(explicit));
    }
    let names = preferred_model_names(fast);
    if let Some(dir) = default_model_dir() {
        for name in names {
            out.push(dir.join(name));
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        let dir = parent.join("models");
        for name in names {
            out.push(dir.join(name));
        }
    }
    out
}

/// Devuelve la primera ruta existente de modelo `.onnx`, si hay alguno instalado.
pub fn resolve_model_path(fast: bool) -> Option<PathBuf> {
    model_candidates(fast).into_iter().find(|p| p.is_file())
}

/// Rutas candidatas para cargar dinámicamente la biblioteca compartida de ONNX Runtime.
fn ort_library_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(explicit) = std::env::var_os(ENV_ORT_DYLIB).filter(|v| !v.is_empty()) {
        out.push(PathBuf::from(explicit));
    }

    #[cfg(target_os = "linux")]
    let names: &[&str] = &["libonnxruntime.so.1", "libonnxruntime.so"];
    #[cfg(target_os = "windows")]
    let names: &[&str] = &["onnxruntime.dll"];

    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        for name in names {
            out.push(parent.join(name));
            out.push(parent.join("lib").join(name));
        }
    }
    if let Some(data_models) = default_model_dir()
        && let Some(data_root) = data_models.parent()
    {
        let lib_dir = data_root.join("lib");
        for name in names {
            out.push(lib_dir.join(name));
        }
    }

    for name in names {
        out.push(PathBuf::from(name));
    }

    #[cfg(target_os = "linux")]
    {
        for path in [
            "/usr/lib/x86_64-linux-gnu/libonnxruntime.so.1",
            "/usr/lib/aarch64-linux-gnu/libonnxruntime.so.1",
            "/usr/lib/libonnxruntime.so.1",
            "/usr/lib/libonnxruntime.so",
            "/usr/local/lib/libonnxruntime.so.1",
            "/usr/local/lib/libonnxruntime.so",
        ] {
            out.push(PathBuf::from(path));
        }
    }

    out
}

static ORT_ENV: OnceLock<Result<Environment, String>> = OnceLock::new();

fn ort_environment() -> Result<Environment, VisionError> {
    let cached = ORT_ENV.get_or_init(|| {
        let mut last_err = String::new();
        for candidate in ort_library_candidates() {
            match ort::init_from(&candidate) {
                Ok(builder) => match builder.with_name("streamo-vision").build() {
                    Ok(env) => {
                        log::info!("ONNX Runtime cargado desde {}", candidate.display());
                        return Ok(env);
                    }
                    Err(e) => {
                        last_err = format!("{}: {e}", candidate.display());
                    }
                },
                Err(e) => {
                    last_err = format!("{}: {e}", candidate.display());
                }
            }
        }
        Err(format!(
            "No se encontró ONNX Runtime (define {ENV_ORT_DYLIB} o instala libonnxruntime/onnxruntime.dll). Último error: {last_err}"
        ))
    });
    cached.clone().map_err(VisionError::new)
}

/// Descarga perezosamente el modelo si `STREAMO_SEGMENT_MODEL_URL` está definida.
fn maybe_download_model(fast: bool) -> Result<PathBuf, VisionError> {
    let url = std::env::var(ENV_MODEL_URL).ok().filter(|u| !u.trim().is_empty());
    let Some(url) = url else {
        let dir = default_model_dir()
            .map(|d| d.display().to_string())
            .unwrap_or_else(|| "<app-data>/streamo/models".to_string());
        let file = preferred_model_names(fast)[0];
        return Err(VisionError::new(format!(
            "Falta el modelo ONNX de segmentación: coloca `{file}` en `{dir}` o define `{ENV_MODEL_PATH}`"
        )));
    };
    let dir = default_model_dir()
        .ok_or_else(|| VisionError::new("No se pudo determinar el directorio local de modelos"))?;
    std::fs::create_dir_all(&dir)
        .map_err(|e| VisionError::new(format!("No se pudo crear {}: {e}", dir.display())))?;
    let dest = dir.join(preferred_model_names(fast)[0]);
    let tmp = dest.with_extension("onnx.part");

    #[cfg(target_os = "linux")]
    let tool = "curl";
    #[cfg(target_os = "windows")]
    let tool = "curl.exe";

    let status = std::process::Command::new(tool)
        .args(["-fsSL", "--max-time", "60", "-o"])
        .arg(&tmp)
        .arg(&url)
        .status()
        .map_err(|e| VisionError::new(format!("No se pudo ejecutar `{tool}` para descargar el modelo: {e}")))?;

    if !status.success() {
        let _ = std::fs::remove_file(&tmp);
        return Err(VisionError::new(format!(
            "Falló la descarga del modelo desde {url} (código {status})"
        )));
    }
    std::fs::rename(&tmp, &dest)
        .map_err(|e| VisionError::new(format!("No se pudo guardar {}: {e}", dest.display())))?;
    log::info!("Modelo de segmentación descargado en {}", dest.display());
    Ok(dest)
}

fn inspect_input_spec(session: &Session, fast: bool) -> InputSpec {
    let fallback = InputSpec::default_for(fast);
    let Some(outlet) = session.inputs().first() else {
        return fallback;
    };
    let ValueType::Tensor { shape, .. } = outlet.dtype() else {
        return fallback;
    };
    let dims: &[i64] = shape;
    if dims.len() != 4 {
        return fallback;
    }
    let positive = |d: i64, default: usize| -> usize {
        if d > 0 { d as usize } else { default }
    };
    if dims[1] == 3 {
        InputSpec {
            layout: TensorLayout::Nchw,
            height: positive(dims[2], fallback.height),
            width: positive(dims[3], fallback.width),
        }
    } else if dims[3] == 3 {
        InputSpec {
            layout: TensorLayout::Nhwc,
            height: positive(dims[1], fallback.height),
            width: positive(dims[2], fallback.width),
        }
    } else {
        fallback
    }
}

fn build_ort_session(model_path: &Path, fast: bool) -> Result<(Session, InputSpec), VisionError> {
    let env = ort_environment()?;
    let threads = if fast {
        2
    } else {
        std::thread::available_parallelism()
            .map(|n| (n.get() / 2).clamp(2, 4))
            .unwrap_or(2)
    };

    let mut builder = Session::builder(&env)
        .map_err(|e| VisionError::new(format!("No se pudo crear SessionBuilder de ONNX Runtime: {e}")))?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .unwrap_or_else(|e| e.recover())
        .with_intra_threads(threads)
        .unwrap_or_else(|e| e.recover());

    #[cfg(target_os = "windows")]
    {
        builder = builder
            .with_execution_providers([ort::ep::DirectML::default().build()])
            .unwrap_or_else(|e| e.recover());
    }
    #[cfg(target_os = "linux")]
    {
        builder = builder
            .with_execution_providers([ort::ep::CUDA::default().build()])
            .unwrap_or_else(|e| e.recover());
    }

    let session = builder.commit_from_file(model_path).map_err(|e| {
        VisionError::new(format!("No se pudo cargar el modelo ONNX `{}`: {e}", model_path.display()))
    })?;
    let spec = inspect_input_spec(&session, fast);
    Ok((session, spec))
}

#[cfg(test)]
type TestInferenceFn = Box<dyn FnMut(&[f32], InputSpec) -> Result<(Vec<i64>, Vec<f32>), VisionError>>;

enum Backend {
    Uninitialized,
    Ort {
        session: Session,
        input: InputSpec,
    },
    Failed(String),
    #[cfg(test)]
    Mock {
        input: InputSpec,
        runner: TestInferenceFn,
    },
}

/// Segmentador de personas para una secuencia de frames (un solo hilo: no es `Send`).
pub struct PersonSegmenter {
    fast: bool,
    explicit_model: Option<PathBuf>,
    backend: Backend,
    input_buf: Vec<f32>,
    pool: Option<FrameBufferPool>,
}

impl PersonSegmenter {
    /// `fast`: calidad «rápida» (menor resolución/hilos) en vez de «equilibrada».
    pub fn new(fast: bool) -> Self {
        Self {
            fast,
            explicit_model: None,
            backend: Backend::Uninitialized,
            input_buf: Vec::new(),
            pool: None,
        }
    }

    /// Crea un segmentador apuntando a un archivo `.onnx` concreto.
    pub fn with_model_path(fast: bool, model_path: impl Into<PathBuf>) -> Self {
        Self {
            fast,
            explicit_model: Some(model_path.into()),
            backend: Backend::Uninitialized,
            input_buf: Vec::new(),
            pool: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_mock_backend(input: InputSpec, runner: TestInferenceFn) -> Self {
        Self {
            fast: true,
            explicit_model: None,
            backend: Backend::Mock { input, runner },
            input_buf: Vec::new(),
            pool: None,
        }
    }

    fn ensure_initialized(&mut self) -> Result<(), VisionError> {
        match &self.backend {
            Backend::Ort { .. } => return Ok(()),
            #[cfg(test)]
            Backend::Mock { .. } => return Ok(()),
            Backend::Failed(msg) => return Err(VisionError::new(msg.clone())),
            Backend::Uninitialized => {}
        }

        let model_path = match self.explicit_model.clone() {
            Some(path) => {
                if path.is_file() {
                    Ok(path)
                } else {
                    Err(VisionError::new(format!(
                        "No existe el modelo ONNX especificado: {}",
                        path.display()
                    )))
                }
            }
            None => match resolve_model_path(self.fast) {
                Some(path) => Ok(path),
                None => maybe_download_model(self.fast),
            },
        };

        let result = model_path.and_then(|path| build_ort_session(&path, self.fast));
        match result {
            Ok((session, input)) => {
                self.backend = Backend::Ort { session, input };
                Ok(())
            }
            Err(err) => {
                self.backend = Backend::Failed(err.message().to_string());
                Err(err)
            }
        }
    }

    /// Máscara (`PixelFormat::R8`) de la persona en `frame`.
    pub fn segment(&mut self, frame: &FrameBuffer) -> Result<Option<FrameBuffer>, VisionError> {
        self.ensure_initialized()?;

        let input_spec = match &self.backend {
            Backend::Ort { input, .. } => *input,
            #[cfg(test)]
            Backend::Mock { input, .. } => *input,
            Backend::Uninitialized | Backend::Failed(_) => unreachable!(),
        };

        if !preprocess_frame(frame, input_spec, &mut self.input_buf) {
            return Ok(None);
        }

        match &mut self.backend {
            Backend::Ort { session, .. } => {
                let shape = input_spec.tensor_shape();
                let tensor = TensorRef::from_array_view((shape, self.input_buf.as_slice()))
                    .map_err(|e| VisionError::new(format!("Tensor de entrada inválido: {e}")))?;
                let outputs = session
                    .run(ort::inputs![tensor])
                    .map_err(|e| VisionError::new(format!("Error en inferencia ONNX Runtime: {e}")))?;
                if outputs.len() == 0 {
                    return Ok(None);
                }
                let (out_shape, out_data) = outputs[0]
                    .try_extract_tensor::<f32>()
                    .map_err(|e| VisionError::new(format!("Salida ONNX no es tensor f32: {e}")))?;
                Ok(postprocess_mask(out_shape, out_data, &mut self.pool))
            }
            #[cfg(test)]
            Backend::Mock { runner, .. } => {
                let (out_shape, out_data) = runner(&self.input_buf, input_spec)?;
                Ok(postprocess_mask(&out_shape, &out_data, &mut self.pool))
            }
            Backend::Uninitialized | Backend::Failed(_) => unreachable!(),
        }
    }
}

#[inline]
fn nv12_to_rgb01(y: u8, u: u8, v: u8, matrix: ColorMatrix) -> (f32, f32, f32) {
    let cb = u as f32 - 128.0;
    let cr = v as f32 - 128.0;
    let (r, g, b) = match matrix {
        ColorMatrix::Bt601Full => {
            let yf = y as f32;
            (yf + 1.402 * cr, yf - 0.344_136 * cb - 0.714_136 * cr, yf + 1.772 * cb)
        }
        ColorMatrix::Bt709Video => {
            let yf = (y as f32 - 16.0).max(0.0) * 1.164_383;
            (yf + 1.792_741 * cr, yf - 0.213_249 * cb - 0.532_909 * cr, yf + 2.112_402 * cb)
        }
    };
    (
        (r / 255.0).clamp(0.0, 1.0),
        (g / 255.0).clamp(0.0, 1.0),
        (b / 255.0).clamp(0.0, 1.0),
    )
}

/// Convierte y escala `frame` (`BGRA8` o `NV12`) al tensor RGB `[0, 1]` especificado.
pub(crate) fn preprocess_frame(frame: &FrameBuffer, spec: InputSpec, out: &mut Vec<f32>) -> bool {
    let (fw, fh) = (frame.width(), frame.height());
    if fw == 0 || fh == 0 || spec.width == 0 || spec.height == 0 {
        return false;
    }
    let Some(format) = frame.pixel_format() else {
        return false;
    };
    let Some(lock) = frame.lock_read() else {
        return false;
    };
    let (dw, dh) = (spec.width, spec.height);
    let plane_size = dw * dh;
    out.resize(spec.element_count(), 0.0);

    let write_rgb = |out: &mut [f32], x: usize, y: usize, r: f32, g: f32, b: f32| match spec.layout {
        TensorLayout::Nchw => {
            let idx = y * dw + x;
            out[idx] = r;
            out[plane_size + idx] = g;
            out[2 * plane_size + idx] = b;
        }
        TensorLayout::Nhwc => {
            let idx = (y * dw + x) * 3;
            out[idx] = r;
            out[idx + 1] = g;
            out[idx + 2] = b;
        }
    };

    match format {
        PixelFormat::Bgra8 => {
            let Some(plane) = lock.plane(0) else { return false };
            if plane.stride < fw * 4 || plane.data.len() < (fh - 1) * plane.stride + fw * 4 {
                return false;
            }
            let max_x = (fw - 1) as f32;
            let max_y = (fh - 1) as f32;
            for dy in 0..dh {
                let sy = ((dy as f32 + 0.5) * fh as f32 / dh as f32 - 0.5).clamp(0.0, max_y);
                let y0 = sy.floor() as usize;
                let y1 = (y0 + 1).min(fh - 1);
                let wy = sy - y0 as f32;
                let row0 = plane.row(y0, fw * 4);
                let row1 = plane.row(y1, fw * 4);
                for dx in 0..dw {
                    let sx = ((dx as f32 + 0.5) * fw as f32 / dw as f32 - 0.5).clamp(0.0, max_x);
                    let x0 = sx.floor() as usize;
                    let x1 = (x0 + 1).min(fw - 1);
                    let wx = sx - x0 as f32;
                    let w00 = (1.0 - wx) * (1.0 - wy);
                    let w10 = wx * (1.0 - wy);
                    let w01 = (1.0 - wx) * wy;
                    let w11 = wx * wy;
                    let p00 = &row0[x0 * 4..x0 * 4 + 3];
                    let p10 = &row0[x1 * 4..x1 * 4 + 3];
                    let p01 = &row1[x0 * 4..x0 * 4 + 3];
                    let p11 = &row1[x1 * 4..x1 * 4 + 3];
                    let b = (p00[0] as f32 * w00 + p10[0] as f32 * w10 + p01[0] as f32 * w01 + p11[0] as f32 * w11) / 255.0;
                    let g = (p00[1] as f32 * w00 + p10[1] as f32 * w10 + p01[1] as f32 * w01 + p11[1] as f32 * w11) / 255.0;
                    let r = (p00[2] as f32 * w00 + p10[2] as f32 * w10 + p01[2] as f32 * w01 + p11[2] as f32 * w11) / 255.0;
                    write_rgb(out, dx, dy, r, g, b);
                }
            }
            true
        }
        PixelFormat::Nv12 => {
            let (Some(py), Some(puv)) = (lock.plane(0), lock.plane(1)) else {
                return false;
            };
            let (cw, ch) = (fw.div_ceil(2), fh.div_ceil(2));
            if py.stride < fw
                || py.data.len() < (fh - 1) * py.stride + fw
                || puv.stride < cw * 2
                || puv.data.len() < (ch - 1) * puv.stride + cw * 2
            {
                return false;
            }
            let matrix = frame.color_matrix();
            for dy in 0..dh {
                let sy = ((2 * dy + 1) * fh / (2 * dh)).min(fh - 1);
                let row_y = py.row(sy, fw);
                let row_uv = puv.row((sy / 2).min(ch - 1), cw * 2);
                for dx in 0..dw {
                    let sx = ((2 * dx + 1) * fw / (2 * dw)).min(fw - 1);
                    let uv_x = (sx / 2).min(cw - 1) * 2;
                    let (r, g, b) = nv12_to_rgb01(row_y[sx], row_uv[uv_x], row_uv[uv_x + 1], matrix);
                    write_rgb(out, dx, dy, r, g, b);
                }
            }
            true
        }
        PixelFormat::R8 => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OutputLayout {
    SingleChannel { width: usize, height: usize },
    TwoChannelNchw { width: usize, height: usize },
    TwoChannelNhwc { width: usize, height: usize },
}

fn parse_output_layout(shape: &[i64], len: usize) -> Option<OutputLayout> {
    let dims: Vec<usize> = shape.iter().map(|&d| usize::try_from(d).ok()).collect::<Option<_>>()?;
    let layout = match dims.as_slice() {
        [1, 1, h, w] | [1, h, w, 1] | [1, h, w] | [h, w] if *h > 0 && *w > 0 => {
            OutputLayout::SingleChannel { width: *w, height: *h }
        }
        [1, 2, h, w] if *h > 0 && *w > 0 => OutputLayout::TwoChannelNchw { width: *w, height: *h },
        [1, h, w, 2] if *h > 0 && *w > 0 => OutputLayout::TwoChannelNhwc { width: *w, height: *h },
        _ => return None,
    };
    let expected = match layout {
        OutputLayout::SingleChannel { width, height } => width.checked_mul(height)?,
        OutputLayout::TwoChannelNchw { width, height } | OutputLayout::TwoChannelNhwc { width, height } => {
            width.checked_mul(height)?.checked_mul(2)?
        }
    };
    (len >= expected).then_some(layout)
}

#[inline]
fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + (-x).exp())
}

#[inline]
fn softmax_fg(bg: f32, fg: f32) -> f32 {
    let m = bg.max(fg);
    let eb = (bg - m).exp();
    let ef = (fg - m).exp();
    ef / (eb + ef)
}

/// Convierte el tensor de salida del modelo en un `FrameBuffer` `PixelFormat::R8` reciclado.
pub(crate) fn postprocess_mask(
    shape: &[i64],
    data: &[f32],
    pool: &mut Option<FrameBufferPool>,
) -> Option<FrameBuffer> {
    let layout = parse_output_layout(shape, data.len())?;
    let (w, h) = match layout {
        OutputLayout::SingleChannel { width, height }
        | OutputLayout::TwoChannelNchw { width, height }
        | OutputLayout::TwoChannelNhwc { width, height } => (width, height),
    };

    let needs_pool = pool
        .as_ref()
        .is_none_or(|p| p.width() != w as u32 || p.height() != h as u32 || p.pixel_format() != PixelFormat::R8);
    if needs_pool {
        *pool = FrameBufferPool::new(w as u32, h as u32, PixelFormat::R8, ColorMatrix::Bt709Video);
    }
    let mut target = pool.as_ref()?.next_mut()?;
    {
        let mut lock = target.lock()?;
        let mut plane = lock.plane_mut(0)?;

        match layout {
            OutputLayout::SingleChannel { .. } => {
                // Si algún valor cae fuera de [0, 1] con margen, tratamos la salida como logits.
                let is_logits = data[..w * h].iter().any(|&v| !(-0.05..=1.05).contains(&v));
                for y in 0..h {
                    let src = &data[y * w..(y + 1) * w];
                    let dst = plane.row_mut(y, w);
                    for (o, &v) in dst.iter_mut().zip(src) {
                        let p = if is_logits { sigmoid(v) } else { v }.clamp(0.0, 1.0);
                        *o = (p * 255.0 + 0.5) as u8;
                    }
                }
            }
            OutputLayout::TwoChannelNchw { .. } => {
                let plane_len = w * h;
                let bg_plane = &data[..plane_len];
                let fg_plane = &data[plane_len..2 * plane_len];
                let already_probs = fg_plane
                    .iter()
                    .zip(bg_plane)
                    .all(|(&f, &b)| (-0.01..=1.01).contains(&f) && (-0.01..=1.01).contains(&b) && ((f + b) - 1.0).abs() < 0.05);
                for y in 0..h {
                    let dst = plane.row_mut(y, w);
                    for (x, out_px) in dst.iter_mut().enumerate().take(w) {
                        let idx = y * w + x;
                        let p = if already_probs {
                            fg_plane[idx]
                        } else {
                            softmax_fg(bg_plane[idx], fg_plane[idx])
                        }
                        .clamp(0.0, 1.0);
                        *out_px = (p * 255.0 + 0.5) as u8;
                    }
                }
            }
            OutputLayout::TwoChannelNhwc { .. } => {
                let total = w * h * 2;
                let already_probs = data[..total].as_chunks::<2>().0.iter().all(|px| {
                    (-0.01..=1.01).contains(&px[0])
                        && (-0.01..=1.01).contains(&px[1])
                        && ((px[0] + px[1]) - 1.0).abs() < 0.05
                });
                for y in 0..h {
                    let dst = plane.row_mut(y, w);
                    let row_src = &data[y * w * 2..(y + 1) * w * 2];
                    for (out_px, px) in dst.iter_mut().zip(row_src.as_chunks::<2>().0.iter()) {
                        let p = if already_probs { px[1] } else { softmax_fg(px[0], px[1]) }.clamp(0.0, 1.0);
                        *out_px = (p * 255.0 + 0.5) as u8;
                    }
                }
            }
        }
    }
    Some(target.into_shared())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::FrameBufferMut;

    /// Genera un retrato sintético (silueta de cabeza y hombros cálidos sobre fondo azul).
    fn synthetic_portrait_bgra(width: u32, height: u32) -> FrameBuffer {
        let mut frame = FrameBufferMut::new(width, height, PixelFormat::Bgra8, ColorMatrix::Bt709Video).unwrap();
        {
            let mut lock = frame.lock().unwrap();
            let mut plane = lock.plane_mut(0).unwrap();
            let (wf, hf) = (width as f32, height as f32);
            for y in 0..height as usize {
                let row = plane.row_mut(y, width as usize * 4);
                let ny = y as f32 / hf;
                for x in 0..width as usize {
                    let nx = x as f32 / wf;
                    let head = ((nx - 0.5) / 0.14).powi(2) + ((ny - 0.35) / 0.18).powi(2) <= 1.0;
                    let shoulders = ((nx - 0.5) / 0.30).powi(2) + ((ny - 0.85) / 0.35).powi(2) <= 1.0;
                    let (b, g, r) = if head || shoulders {
                        (120u8, 165u8, 225u8) // tono cálido de retrato
                    } else {
                        (190u8, 60u8, 30u8) // fondo frío
                    };
                    let off = x * 4;
                    row[off] = b;
                    row[off + 1] = g;
                    row[off + 2] = r;
                    row[off + 3] = 255;
                }
            }
        }
        frame.into_shared()
    }

    fn synthetic_portrait_nv12(width: u32, height: u32) -> FrameBuffer {
        let mut frame = FrameBufferMut::new(width, height, PixelFormat::Nv12, ColorMatrix::Bt601Full).unwrap();
        {
            let mut lock = frame.lock().unwrap();
            let (wf, hf) = (width as f32, height as f32);
            {
                let mut py = lock.plane_mut(0).unwrap();
                for y in 0..height as usize {
                    let row = py.row_mut(y, width as usize);
                    let ny = y as f32 / hf;
                    for (x, px) in row.iter_mut().enumerate() {
                        let nx = x as f32 / wf;
                        let head = ((nx - 0.5) / 0.14).powi(2) + ((ny - 0.35) / 0.18).powi(2) <= 1.0;
                        *px = if head { 190 } else { 70 };
                    }
                }
            }
            {
                let mut puv = lock.plane_mut(1).unwrap();
                let (cw, ch) = ((width as usize).div_ceil(2), (height as usize).div_ceil(2));
                for y in 0..ch {
                    let row = puv.row_mut(y, cw * 2);
                    let ny = (y * 2) as f32 / hf;
                    for x in 0..cw {
                        let nx = (x * 2) as f32 / wf;
                        let head = ((nx - 0.5) / 0.14).powi(2) + ((ny - 0.35) / 0.18).powi(2) <= 1.0;
                        // Persona: V alto (rojo cálido), U bajo; fondo: U alto (azul), V bajo.
                        row[x * 2] = if head { 100 } else { 185 };
                        row[x * 2 + 1] = if head { 165 } else { 90 };
                    }
                }
            }
        }
        frame.into_shared()
    }

    #[test]
    fn portrait_segmentation_pipeline_produces_valid_r8_mask() {
        let spec = InputSpec { layout: TensorLayout::Nhwc, width: 128, height: 72 };
        let mut segmenter = PersonSegmenter::with_mock_backend(
            spec,
            Box::new(|input, spec| {
                // Clasificador simple sobre el tensor RGB preprocesado: R > B indica primer plano.
                let mut logits = Vec::with_capacity(spec.width * spec.height * 2);
                for px in input.as_chunks::<3>().0 {
                    let (r, b) = (px[0], px[2]);
                    let fg = (r - b) * 8.0;
                    logits.push(-fg);
                    logits.push(fg);
                }
                Ok((vec![1, spec.height as i64, spec.width as i64, 2], logits))
            }),
        );

        let portrait = synthetic_portrait_bgra(640, 360);
        let mask = segmenter.segment(&portrait).unwrap().expect("máscara R8 esperada");
        assert_eq!(mask.pixel_format(), Some(PixelFormat::R8));
        assert_eq!((mask.width(), mask.height()), (128, 72));

        let lock = mask.lock_read().unwrap();
        let plane = lock.plane(0).unwrap();
        let center = plane.row(25, 128)[64]; // zona de cabeza
        let corner = plane.row(2, 128)[2]; // esquina de fondo
        assert!(center > 200, "la cabeza debe quedar en primer plano (alpha={center})");
        assert!(corner < 55, "la esquina debe quedar como fondo (alpha={corner})");
    }

    #[test]
    fn nv12_preprocess_and_nchw_single_channel_logits_produce_valid_r8_mask() {
        let spec = InputSpec { layout: TensorLayout::Nchw, width: 64, height: 36 };
        let mut segmenter = PersonSegmenter::with_mock_backend(
            spec,
            Box::new(|input, spec| {
                let n = spec.width * spec.height;
                let r_plane = &input[..n];
                let b_plane = &input[2 * n..3 * n];
                let logits: Vec<f32> = r_plane.iter().zip(b_plane).map(|(&r, &b)| (r - b) * 10.0).collect();
                Ok((vec![1, 1, spec.height as i64, spec.width as i64], logits))
            }),
        );

        let portrait = synthetic_portrait_nv12(320, 180);
        let mask = segmenter.segment(&portrait).unwrap().expect("máscara R8 esperada");
        assert_eq!(mask.pixel_format(), Some(PixelFormat::R8));
        assert_eq!((mask.width(), mask.height()), (64, 36));

        let lock = mask.lock_read().unwrap();
        let plane = lock.plane(0).unwrap();
        let head = plane.row(12, 64)[32];
        let bg = plane.row(1, 64)[1];
        assert!(head > 200, "cabeza NV12 debe quedar en primer plano (alpha={head})");
        assert!(bg < 55, "fondo NV12 debe quedar transparente (alpha={bg})");
    }

    #[test]
    fn postprocess_handles_single_and_two_channel_layouts() {
        let mut pool = None;
        // 1 canal en [0, 1]
        let probs = vec![0.0, 0.5, 1.0, 0.25];
        let m1 = postprocess_mask(&[1, 1, 2, 2], &probs, &mut pool).unwrap();
        {
            let lock = m1.lock_read().unwrap();
            let p = lock.plane(0).unwrap();
            assert_eq!(p.row(0, 2), &[0, 128]);
            assert_eq!(p.row(1, 2), &[255, 64]);
        }

        // 2 canales NCHW con logits (fondo vs persona)
        let logits_nchw = vec![
            5.0, -5.0, 0.0, 5.0, // bg
            -5.0, 5.0, 0.0, -5.0, // fg
        ];
        let m2 = postprocess_mask(&[1, 2, 2, 2], &logits_nchw, &mut pool).unwrap();
        {
            let lock = m2.lock_read().unwrap();
            let p = lock.plane(0).unwrap();
            assert!(p.row(0, 2)[0] < 5);
            assert!(p.row(0, 2)[1] > 250);
            assert!((p.row(1, 2)[0] as i32 - 128).abs() <= 1);
            assert!(p.row(1, 2)[1] < 5);
        }
    }

    #[test]
    fn missing_model_returns_graceful_vision_error() {
        let mut segmenter = PersonSegmenter::with_model_path(true, "/nonexistent/streamo-missing-model.onnx");
        let portrait = synthetic_portrait_bgra(64, 36);
        let err = segmenter.segment(&portrait).unwrap_err();
        assert!(
            err.message().contains("No existe el modelo ONNX"),
            "error inesperado: {err}"
        );
    }

    #[test]
    #[ignore = "requiere libonnxruntime y un modelo .onnx real en STREAMO_SEGMENT_MODEL"]
    fn real_onnx_model_segments_synthetic_portrait() {
        let portrait = synthetic_portrait_bgra(640, 360);
        let mut segmenter = PersonSegmenter::new(true);
        let mask = segmenter.segment(&portrait).unwrap().expect("máscara R8 real");
        assert_eq!(mask.pixel_format(), Some(PixelFormat::R8));
        assert!(mask.width() > 0 && mask.height() > 0);
    }
}
