//! Immutable, resolved descriptions shared by SQL and the execution graph.
use datafusion::{
    arrow::datatypes::SchemaRef,
    common::DFSchema,
    logical_expr::{EmptyRelation, LogicalPlan},
};
use std::sync::Arc;

/// How a stream receives its rows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StreamSource {
    /// Derived from `avenger.events` (when `inputs` is empty) or upstream streams (`inputs`).
    #[default]
    Derived,
    /// Writable stream populated directly via `INSERT INTO` or component `OUT` stream bindings.
    Writable,
    /// Read-only `(value T)` stream populated by a `STREAM_CHANGES(expr)` emitter.
    Changes,
}

#[derive(Clone, Debug)]
pub struct Stream {
    pub name: String,
    pub source: StreamSource,
    /// Empty for raw input, writable, or change streams. Other edges point to earlier declarations.
    pub inputs: Vec<Arc<Stream>>,
    /// One projection for each argument of `STREAM_MERGE`, in source order.
    pub align: Vec<LogicalPlan>,
    /// Row-local operations over a single typed input. The final projection
    /// produces only the payload. The runtime supplies the sequence.
    pub plan: LogicalPlan,
    pub recognition: Option<Recognition>,
    pub debounce: Option<Debounce>,
    pub schema: SchemaRef,
}

impl Stream {
    /// Construct a writable stream declaration whose `schema` begins with non-null `seq INT64`.
    pub fn writable(name: impl Into<String>, schema: SchemaRef) -> Self {
        let empty = LogicalPlan::EmptyRelation(EmptyRelation {
            produce_one_row: false,
            schema: Arc::new(DFSchema::empty()),
        });
        Self {
            name: name.into(),
            source: StreamSource::Writable,
            inputs: vec![],
            align: vec![],
            plan: empty,
            recognition: None,
            debounce: None,
            schema,
        }
    }

    /// Construct a `STREAM_CHANGES` declaration whose `schema` begins with non-null `seq INT64`.
    pub fn changes(name: impl Into<String>, schema: SchemaRef) -> Self {
        let empty = LogicalPlan::EmptyRelation(EmptyRelation {
            produce_one_row: false,
            schema: Arc::new(DFSchema::empty()),
        });
        Self {
            name: name.into(),
            source: StreamSource::Changes,
            inputs: vec![],
            align: vec![],
            plan: empty,
            recognition: None,
            debounce: None,
            schema,
        }
    }
}

/// Lodash-style debounce configuration for a derived stream.
#[derive(Clone, Debug)]
pub struct Debounce {
    pub wait_ms: u64,
    pub max_wait_ms: Option<u64>,
    pub leading: bool,
    pub trailing: bool,
    /// Optional 1-column projection yielding the partition key (`NULL` rows bypass debounce).
    pub partition: Option<LogicalPlan>,
    /// Optional 1-column `BOOL` projection (`TRUE` rows flush the partition immediately).
    pub flush: Option<LogicalPlan>,
    pub max_partitions: usize,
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
