//! The DataFusion side of avenger's charts, which runs natively and in WebAssembly pages: the
//! functions that build charts in plans, and the codec of the logical plans that call them.

pub mod codec;
pub mod functions;
pub mod random;

/// A replay binds initial values and immediate tables before opening the graph.
/// These expressions see the same frame-zero time as the graph itself.
#[derive(Debug)]
pub struct ReplayStart(pub chrono::DateTime<chrono::Utc>);
