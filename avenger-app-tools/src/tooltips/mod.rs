//! Tooltips that display data rows for marks under the pointer in lower scenes.

mod content;
mod draw;
mod error;
mod target;
mod tool;

pub use content::{FieldValues, TooltipContent, TooltipField, TooltipText};
pub use draw::{TooltipCard, TooltipStyle, TooltipSurface};
pub use error::AvengerTooltipError;
pub use target::{InstanceTarget, TooltipAnchor};
pub use tool::{
    DefaultTablePresenter, HitKey, TooltipHit, TooltipPresenter, TooltipState, Tooltips,
};
