/// Output settings for a native PNG export.
#[derive(Clone, Copy, Debug)]
pub struct PngRenderOptions {
    /// Pixels per logical unit. Positive products truncate to whole pixels.
    pub scale: f32,
    /// Straight sRGB and alpha, or transparent black when absent.
    pub background: Option<[f32; 4]>,
    /// Use placeholders or skip absent resources instead of failing the export.
    pub allow_unready_images: bool,
}

impl Default for PngRenderOptions {
    fn default() -> Self {
        Self {
            scale: 1.,
            background: Some([1.; 4]),
            allow_unready_images: false,
        }
    }
}
