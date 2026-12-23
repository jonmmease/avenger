//! Event stream producers and reusable batch execution utilities.
pub mod chain;
pub mod declaration;
mod log;
pub mod producer;
pub mod provenance;
mod unread;
pub use unread::Retention;
pub mod reuse;
pub mod small;
pub use log::{EventQueue, EventRecording, SEQ};
pub use provenance::{
    ORIGIN, ORIGIN_BYTES, Provenance, constant_origin_array, host_origin_array, origin_array,
    origin_array_from_bytes, origin_field,
};
