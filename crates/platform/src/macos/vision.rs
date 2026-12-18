//! Vision: máscara de la persona (segmentación) en el Neural Engine.

use crate::cv::PixelBuffer;
use crate::frame::FrameBuffer;
pub use crate::vision_common::VisionError;
use objc2::AnyThread;
use objc2_core_foundation::Type;
use objc2::rc::Retained;
use objc2_core_video::kCVPixelFormatType_OneComponent8;
use objc2_foundation::NSArray;
use objc2_vision::{
    VNGeneratePersonSegmentationRequest, VNGeneratePersonSegmentationRequestQualityLevel, VNRequest,
    VNSequenceRequestHandler,
};

/// Segmentador de personas para una secuencia de frames (un solo hilo: no es `Send`).
pub struct PersonSegmenter {
    handler: Retained<VNSequenceRequestHandler>,
    request: Retained<VNGeneratePersonSegmentationRequest>,
    requests: Retained<NSArray<VNRequest>>,
}

impl PersonSegmenter {
    /// `fast`: calidad «rápida» (la mitad de gasto) en vez de «equilibrada».
    pub fn new(fast: bool) -> Self {
        objc2::rc::autoreleasepool(|_| {
            // SAFETY: objetos de Vision recién creados y usados sólo en este hilo.
            unsafe {
                let handler = VNSequenceRequestHandler::init(VNSequenceRequestHandler::alloc());
                let request = VNGeneratePersonSegmentationRequest::new();
                request.setQualityLevel(if fast {
                    VNGeneratePersonSegmentationRequestQualityLevel::Fast
                } else {
                    VNGeneratePersonSegmentationRequestQualityLevel::Balanced
                });
                request.setOutputPixelFormat(kCVPixelFormatType_OneComponent8);
                let as_request: &VNRequest = &request;
                let requests = NSArray::from_slice(&[as_request]);
                Self { handler, request, requests }
            }
        })
    }

    /// Máscara (`PixelFormat::R8` / `OneComponent8`) de la persona en `frame`.
    pub fn segment(&mut self, frame: &FrameBuffer) -> Result<Option<FrameBuffer>, VisionError> {
        objc2::rc::autoreleasepool(|_| {
            // SAFETY: el buffer es válido mientras dura la llamada; petición y
            // manejador sólo se usan en este hilo.
            unsafe {
                self.handler
                    .performRequests_onCVPixelBuffer_error(&self.requests, frame.as_cv_pixel_buffer())
                    .map_err(|error| VisionError::new(error.localizedDescription().to_string()))?;
                Ok(self
                    .request
                    .results()
                    .and_then(|results| results.firstObject())
                    .map(|observation| FrameBuffer::from_pixel_buffer(PixelBuffer(observation.pixelBuffer().retain()))))
            }
        })
    }
}
