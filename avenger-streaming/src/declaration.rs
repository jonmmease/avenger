//! Immutable, resolved descriptions shared by SQL and the execution graph.
use datafusion::{arrow::datatypes::SchemaRef, logical_expr::LogicalPlan};
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct Stream {
    pub name: String,
    /// Empty for raw input. Other edges point to earlier declarations.
    pub inputs: Vec<Arc<Stream>>,
    /// One projection for each argument of MERGE_EVENTS, in source order.
    pub align: Vec<LogicalPlan>,
    /// Row-local operations over a single typed input. The final projection
    /// produces only the payload. The runtime supplies the sequence.
    pub plan: LogicalPlan,
    pub recognition: Option<Recognition>,
    pub schema: SchemaRef,
}

pub const MAX_PREV_OFFSET: usize = 16;

#[derive(Clone, Debug)]
pub struct Recognition {
    pub input: LogicalPlan,
    pub partition: Option<LogicalPlan>,
    pub defined: LogicalPlan,
    pub previous: Vec<(usize, usize)>,
    pub names: Vec<String>,
    pub pattern: avenger_datafusion_transforms::match_recognize::Pattern,
    pub output: MatchOutput,
}

#[derive(Clone, Debug)]
pub enum MatchOutput {
    Completed(LogicalPlan),
    Live(Option<LogicalPlan>),
}
