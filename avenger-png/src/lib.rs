#![doc = include_str!("../README.md")]
#![cfg(not(target_arch = "wasm32"))]

mod clip;
mod error;
mod image;
mod options;
mod paint;
mod path;
mod pattern;
mod renderer;
mod text;

pub use error::AvengerPngError;
pub use options::PngRenderOptions;
pub use renderer::PngRenderer;

use AvengerPngError as Error;
type Result<T> = std::result::Result<T, Error>;
