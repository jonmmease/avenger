//! Bind an executor to a physical operation only after SQL planning.
use super::*;
use datafusion::{
    arrow::array::{new_empty_array, ArrayRef},
    common::{tree_node::Transformed, DataFusionError, ScalarValue},
};
use std::{
    hash::{Hash, Hasher},
    sync::atomic::Ordering,
};

pub use avenger_sql_external_functions::MAX_BYTES;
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
            let mut label = String::from("result");
            let mut t = &self.output;
            for i in path
                .split('/')
                .map_while(|s| s.parse::<usize>().ok())
                .take(32)
            {
                match t {
                    ValueType::Struct(fields) if i < fields.len() => {
                        label.push('.');
                        label.extend(fields[i].0.chars().take(48));
                        t = &fields[i].1;
                    }
                    ValueType::Array(child) => {
                        label.push_str(&format!("[{i}]"));
                        t = child;
                    }
                    _ => break,
                }
                if label.len() > 256 {
                    break;
                }
            }
            error.path = Some(label);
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
    owns_budget: bool,
    budget: Arc<avenger_sql_external_functions::Budget>,
    executor: Arc<dyn Executor>,
}
impl std::ops::Deref for Operation {
    type Target = avenger_sql_external_functions::Budget;
    fn deref(&self) -> &Self::Target {
        &self.budget
    }
}
impl Drop for Operation {
    fn drop(&mut self) {
        if self.owns_budget {
            self.cancelled.store(true, Ordering::Release)
        }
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
        // A mixed query's Scope cancels its shared budget. Only a standalone
        // JavaScript operation should cancel on its own last reference.
        let shared = config.get_extension::<avenger_sql_external_functions::Budget>();
        Some(Arc::new(Self {
            executor: policy.0.clone(),
            owns_budget: shared.is_none(),
            budget: shared.unwrap_or_default(),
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
                    if matches!(call.definition.origin, Source::Pending(_)) {
                        return exec_err!(
                            "JavaScript function {} needs npm preparation",
                            call.definition.name
                        );
                    }
                    call.definition.validate()?;
                    call.specialize(&expr)?;
                    call.lease = Lease(op.clone());
                    call.install(&mut expr);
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
        crate::packet::preflight(&input, &self.definition, count)?;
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
            packet::{self, Input, Shape},
        };
        let def = &self.definition;
        let ty = &def.output;
        if columns.len() != def.params.len() {
            return exec_err!("Wrong number of JavaScript arguments");
        }
        let mut opts = self.options.iter();
        let mut inputs = Vec::with_capacity(columns.len());
        for (col, p) in columns.iter().zip(&def.params) {
            let (array, shape) = match col {
                ColumnarValue::Array(a) if a.len() == n => (a.clone(), Shape::Column),
                ColumnarValue::Scalar(s) => (s.to_array()?, Shape::Broadcast),
                _ => return exec_err!("Invalid JavaScript argument length"),
            };
            codec::check(&p.ty, array.data_type())?;
            // Constant expressions were checked once at specialization.
            if !p.constant && p.allowed.is_some() {
                for i in 0..array.len() {
                    check_allowed(p, &ScalarValue::try_from_array(&array, i)?)?;
                }
            }
            if p.constant {
                let bytes = opts.next().ok_or_else(columnar::invalid)?;
                if n > 0 && argument_bytes(&ScalarValue::try_from_array(&array, 0)?)? != *bytes {
                    return exec_err!("JavaScript option mismatch");
                }
                let mut rest = bytes.as_slice();
                let value = codec::decode(&mut rest, &p.ty)?;
                if !rest.is_empty() {
                    return Err(columnar::invalid());
                }
                inputs.push(Input {
                    ty: &p.ty,
                    array: value.to_array()?,
                    shape: Shape::Constant,
                });
                continue;
            }
            inputs.push(Input {
                ty: &p.ty,
                array,
                shape,
            });
        }
        if opts.next().is_some() {
            return Err(columnar::invalid());
        }
        if n == 0 {
            return Ok(new_empty_array(&ty.arrow()));
        }
        let mut chunks = Vec::new();
        let mut start = 0;
        while start < n {
            let whole = def.kind == Kind::Window;
            let mut count = if whole { n } else { (n - start).min(8192) };
            let input = loop {
                let sel = Selection {
                    start,
                    len: count,
                    rows: None,
                };
                match packet::request(
                    &inputs,
                    &sel,
                    if count == 1 || whole {
                        MAX_BYTES
                    } else {
                        packet::TARGET
                    },
                ) {
                    Ok(bytes) => break bytes,
                    Err(_) if !whole && count > 1 => count /= 2,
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

pub(crate) use avenger_sql_external_functions::{argument_bytes, check_allowed};
pub use avenger_sql_external_functions::{constant, option_bytes};

impl Call {
    fn specialize(&mut self, expr: &Expr) -> Result<()> {
        let args = match expr {
            Expr::WindowFunction(w) => {
                if self
                    .definition
                    .order_required
                    .is_some_and(|required| required == w.params.order_by.is_empty())
                {
                    return exec_err!(
                        "Invalid ORDER BY for JavaScript window {}",
                        self.definition.name
                    );
                }
                &w.params.args
            }
            Expr::AggregateFunction(a) => &a.params.args,
            Expr::ScalarFunction(s) => &s.args,
            _ => unreachable!(),
        };
        if args.len() != self.definition.params.len() {
            return exec_err!("Wrong number of JavaScript arguments");
        }
        self.options.clear();
        for (p, arg) in self.definition.params.iter().zip(args) {
            if !p.constant {
                continue;
            }
            let value = constant(arg)?;
            codec::check(&p.ty, &value.data_type())?;
            check_allowed(p, &value)?;
            self.options.push(argument_bytes(&value)?)
        }
        Ok(())
    }
}
