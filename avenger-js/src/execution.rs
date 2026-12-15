//! Bind an executor to a physical operation only after SQL planning.
use super::*;
use datafusion::{
    arrow::array::{new_empty_array, ArrayRef},
    common::{tree_node::Transformed, DataFusionError},
};
use std::{
    hash::{Hash, Hasher},
    sync::atomic::{AtomicBool, Ordering},
};

pub const MAX_BYTES: usize = 64 * 1024 * 1024;
#[cfg(not(target_arch = "wasm32"))]
pub const BRIDGE: &str = include_str!("../bridge/bridge.js");

#[derive(Debug, Clone)]
pub struct Failure {
    pub phase: &'static str,
    pub function: String,
    pub row: Option<usize>,
    pub path: Option<String>,
    pub reason: &'static str,
}
impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "JavaScript {} for {}", self.phase, self.function)?;
        if let Some(i) = self.row {
            write!(f, " at row {}", i + 1)?
        }
        if let Some(path) = &self.path {
            write!(f, " in {path}")?;
        }
        write!(f, ": {}", self.reason)
    }
}
impl std::error::Error for Failure {}
impl Definition {
    pub fn failure(&self, phase: &'static str, reason: &'static str) -> Failure {
        Failure {
            phase,
            reason,
            function: match &self.module {
                Some(m) => format!("{m}.{}", self.name),
                None => self.name.clone(),
            },
            row: None,
            path: None,
        }
    }

    pub fn reply_error(&self, status: i32, row: Option<usize>, path: &str) -> Failure {
        let mut error = self.failure(
            "execution",
            match status {
                1 => "function threw an exception",
                3 => "invalid aggregate state",
                _ => "invalid return value or output limit exceeded",
            },
        );
        error.row = row.filter(|i| *i < 1_000_000);
        if status == 2 && path.len() <= 256 {
            error.path = Some("result".into());
        }
        error
    }
}
pub trait Executor: fmt::Debug + Send + Sync {
    fn execute(
        &self,
        definition: Arc<Definition>,
        input: Vec<u8>,
        operation: &Operation,
    ) -> std::result::Result<Vec<u8>, Failure>;
}
#[derive(Clone, Debug)]
pub struct Policy(pub Arc<dyn Executor>);

#[derive(Debug)]
pub struct Operation {
    pub cancelled: Arc<AtomicBool>,
    #[cfg(not(target_arch = "wasm32"))]
    pub start: std::time::Instant,
    executor: Arc<dyn Executor>,
}
impl Drop for Operation {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release)
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Lease(pub(crate) Option<Arc<Operation>>);
impl PartialEq for Lease {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        }
    }
}
impl Eq for Lease {}
impl Hash for Lease {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.0.as_ref().map(Arc::as_ptr).hash(h)
    }
}

use datafusion::prelude::SessionConfig;
impl Operation {
    pub fn start(config: &SessionConfig) -> Option<Arc<Self>> {
        let policy = config.get_extension::<Policy>()?;
        Some(Arc::new(Self {
            executor: policy.0.clone(),
            cancelled: Arc::new(AtomicBool::new(false)),
            #[cfg(not(target_arch = "wasm32"))]
            start: std::time::Instant::now(),
        }))
    }
}
pub struct CancelOnDrop(pub Option<Arc<Operation>>);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(op) = &self.0 {
            op.cancelled.store(true, Ordering::Release)
        }
    }
}
pub fn bind(plan: LogicalPlan, config: &SessionConfig) -> Result<LogicalPlan> {
    if !contains_js(&plan)? {
        return Ok(plan);
    }
    let op = config
        .get_extension::<Operation>()
        .or_else(|| Operation::start(config));
    Ok(plan
        .transform_up_with_subqueries(|node| {
            node.map_expressions(|expr| {
                expr.transform_up(|mut expr| {
                    let Some(call) = Call::of(&expr) else {
                        return Ok(Transformed::no(expr));
                    };
                    let mut call = call.clone();
                    if op.is_none() {
                        return call.denied();
                    }
                    call.definition.validate()?;
                    call.lease = Lease(op.clone());
                    match &mut expr {
                        Expr::ScalarFunction(f) => f.func = Arc::new(ScalarUDF::from(call)),
                        Expr::AggregateFunction(f) => f.func = Arc::new(AggregateUDF::from(call)),
                        Expr::WindowFunction(w) => {
                            w.fun =
                                WindowFunctionDefinition::WindowUDF(Arc::new(WindowUDF::from(call)))
                        }
                        _ => unreachable!(),
                    }
                    Ok(Transformed::yes(expr))
                })
            })
        })?
        .data)
}

impl Call {
    pub(crate) fn execute(
        &self,
        input: Vec<u8>,
        start: usize,
        count: usize,
        rows: Option<&[usize]>,
    ) -> Result<Vec<u8>> {
        let Some(op) = &self.lease.0 else {
            return self.denied();
        };
        if input.len() > MAX_BYTES {
            return exec_err!("JavaScript input exceeds 64 MiB");
        }
        let out = op
            .executor
            .execute(self.definition.clone(), input, op)
            .map_err(|mut e| {
                e.row = e.row.filter(|i| *i < count).and_then(|i| match rows {
                    Some(rows) => rows.get(i).copied(),
                    None => start.checked_add(i),
                });
                DataFusionError::External(Box::new(e))
            })?;
        if out.len() > MAX_BYTES {
            return exec_err!("JavaScript output exceeds 64 MiB");
        }
        Ok(out)
    }
    pub(crate) fn evaluate(&self, columns: &[ColumnarValue], n: usize) -> Result<ArrayRef> {
        use crate::{
            columnar::Selection,
            packet::{self, Input},
        };
        let def = &self.definition;
        let ty = &def.output;
        if columns.len() != def.params.len() {
            return exec_err!("Wrong number of JavaScript arguments");
        }
        let mut inputs = Vec::with_capacity(columns.len());
        for (col, p) in columns.iter().zip(&def.params) {
            let (array, broadcast) = match col {
                ColumnarValue::Array(a) if a.len() == n => (a.clone(), false),
                ColumnarValue::Scalar(s) => (s.to_array()?, true),
                _ => return exec_err!("Invalid JavaScript argument length"),
            };
            if !p.ty.accepts(array.data_type()) {
                return exec_err!("Invalid JavaScript argument type");
            }
            inputs.push(Input {
                ty: &p.ty,
                array,
                broadcast,
            });
        }
        if n == 0 {
            return Ok(new_empty_array(&ty.arrow()));
        }
        let mut chunks = Vec::new();
        let mut start = 0;
        while start < n {
            let mut count = (n - start).min(8192);
            let input = loop {
                let sel = Selection {
                    start,
                    len: count,
                    rows: None,
                };
                match packet::request(
                    &inputs,
                    &sel,
                    if count == 1 {
                        MAX_BYTES
                    } else {
                        packet::TARGET
                    },
                ) {
                    Ok(bytes) => break bytes,
                    Err(_) if count > 1 => count /= 2,
                    Err(e) => return Err(e),
                }
            };
            let bytes = self.execute(input, start, count, None)?;
            let array = packet::result(&bytes, ty, count)?;
            if count == n {
                return Ok(array);
            }
            chunks.push(array);
            start += count;
        }
        Ok(datafusion::arrow::compute::concat(
            &chunks.iter().map(|a| a.as_ref()).collect::<Vec<_>>(),
        )?)
    }
}
