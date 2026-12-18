//! Segmentación de personas en Windows mediante ONNX Runtime (`ort`: DirectML / CPU).

pub use crate::onnx_vision::{
    ENV_MODEL_PATH, ENV_MODEL_URL, ENV_ORT_DYLIB, PersonSegmenter, VisionError, default_model_dir,
    model_candidates, resolve_model_path,
};
