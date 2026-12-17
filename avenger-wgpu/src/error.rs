use lyon::tessellation::TessellationError;
use thiserror::Error;

#[cfg(feature = "pyo3")]
use pyo3::{exceptions::PyValueError, PyErr};

#[cfg(target_arch = "wasm32")]
use web_sys::{js_sys::Object, wasm_bindgen::JsValue};

#[derive(Error, Debug)]
pub enum AvengerWgpuError {
    #[error("Avenger Scene Graph error")]
    AvengerSceneGraphError(#[from] avenger_scenegraph::error::AvengerSceneGraphError),

    #[error("Text rasterization error")]
    TextRasterError(#[from] avenger_typst_label::RasterError),

    #[cfg(not(target_arch = "wasm32"))]
    #[error("Failed to wait for the offscreen frame: {0}")]
    FrameWait(#[from] wgpu::PollError),

    #[error("Device request failed")]
    RequestDeviceError(#[from] wgpu::RequestDeviceError),

    #[error("Failed to create surface")]
    CreateSurfaceError(#[from] wgpu::CreateSurfaceError),

    #[error("Failed to create surface")]
    SurfaceError(#[from] wgpu::SurfaceError),

    #[error("WGPU adapter creation failed")]
    MakeWgpuAdapterError,

    #[error("lyon tessellation error")]
    TessellationError(#[from] TessellationError),

    #[error("Image allocation error: {0}")]
    ImageAllocationError(String),

    #[error("Conversion error: {0}")]
    ConversionError(String),

    #[error("Invalid render target: {0}")]
    InvalidTarget(String),

    #[error("Invalid pattern: {0}")]
    InvalidPattern(#[from] avenger_common::pattern::PatternValidationError),

    #[error("A frame has more distinct patterns than the pattern texture holds")]
    TooManyPatterns,

    #[error("Text error: {0}")]
    TextError(#[from] avenger_typst_label::LabelError),

    #[cfg(target_arch = "wasm32")]
    #[error("This browser does not support WebGPU")]
    WebGpuUnavailable,

    #[cfg(target_arch = "wasm32")]
    #[error("JavaScript error")]
    JsError(JsValue),

    #[cfg(target_arch = "wasm32")]
    #[error("JavaScript error")]
    JsObjectError(Object),
}

// Conversion to PyO3 error
#[cfg(feature = "pyo3")]
impl From<AvengerWgpuError> for PyErr {
    fn from(err: AvengerWgpuError) -> PyErr {
        PyValueError::new_err(err.to_string())
    }
}

#[cfg(target_arch = "wasm32")]
impl From<JsValue> for AvengerWgpuError {
    fn from(value: JsValue) -> Self {
        AvengerWgpuError::JsError(value)
    }
}

#[cfg(target_arch = "wasm32")]
impl From<Object> for AvengerWgpuError {
    fn from(value: Object) -> Self {
        AvengerWgpuError::JsObjectError(value)
    }
}
