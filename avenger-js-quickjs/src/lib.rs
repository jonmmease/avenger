//! Execute Avenger JavaScript functions in QuickJS.
#![cfg(not(target_arch = "wasm32"))]

mod apis;
mod engine;
pub use engine::{policy, policy_with_timeout};

#[cfg(feature = "wasm")]
mod wasm;
#[cfg(feature = "wasm")]
pub use engine::policy_with_wasm;
