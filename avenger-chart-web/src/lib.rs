#![doc = include_str!("../README.md")]

#[cfg(target_arch = "wasm32")]
mod access;
pub mod events;
pub mod fonts;
pub mod input;
pub mod styles;
#[cfg(target_arch = "wasm32")]
mod view;

#[cfg(target_arch = "wasm32")]
pub use view::{add_fonts, ChartView};

#[cfg(test)]
mod tests;
