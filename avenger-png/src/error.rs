/// A scene could not be exported.
#[derive(Debug, thiserror::Error)]
pub enum AvengerPngError {
    #[error("PNG scale must be finite and positive, got {0}")]
    InvalidScale(f32),
    #[error("invalid PNG size {width}x{height} at scale {scale} ({pixels:?} pixels, both sides must be positive and at most 67108864 pixels total)")]
    InvalidSize {
        width: f32,
        height: f32,
        scale: f32,
        pixels: [f32; 2],
    },
    #[error("cannot allocate PNG surface {0}x{1}")]
    Allocation(u32, u32),
    #[error("invalid geometry: {0}")]
    Geometry(String),
    #[error("invalid paint: {0}")]
    Paint(&'static str),
    #[error(transparent)]
    Gradient(#[from] avenger_scenegraph::render::paint::GradientIndexError),
    #[error(transparent)]
    Pattern(#[from] avenger_common::pattern::PatternValidationError),
    #[error("image resources aren't ready: {0:?}")]
    ImagesNotReady(Vec<String>),
    #[error("invalid RGBA image data")]
    Image,
    #[error(transparent)]
    Mesh(#[from] avenger_scenegraph::marks::mesh_image::MeshRasterError),
    #[error(transparent)]
    Label(#[from] avenger_typst_label::LabelError),
    #[error(transparent)]
    Raster(#[from] avenger_typst_label::RasterError),
    #[error("PNG encoding failed: {0}")]
    Encoding(#[from] png::EncodingError),
}

pub(crate) fn geometry(error: impl std::fmt::Display) -> AvengerPngError {
    AvengerPngError::Geometry(error.to_string())
}
