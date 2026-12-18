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
        reader: Option<String>,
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

/// The operation of the run that executes a plan's calls. A plan that is planned and executed
/// once has a cell that its planning filled. A host that keeps a plan for later runs puts an
/// empty cell in the config that plans it, fills the cell from the config of each run before
/// the plan executes, and clears it after, so a call never reads the operation of a run that
/// ended.
#[derive(Clone, Debug, Default)]
pub struct OperationCell(Arc<std::sync::Mutex<Option<Arc<Operation>>>>);
impl OperationCell {
    /// Take the operation of `config`, the config of the run that executes next, or start one
    /// as a plan of that config does. A config that allows no JavaScript is an error and
    /// leaves the cell empty, so its calls are denied.
    pub fn fill(&self, config: &SessionConfig) -> Result<()> {
        let operation = (config.get_extension::<Operation>()).or_else(|| Operation::start(config));
        let allowed = operation.is_some();
        *self.lock() = operation;
        if !allowed {
            return exec_err!("JavaScript execution is disabled");
        }
        Ok(())
    }
    pub fn clear(&self) {
        self.lock().take();
    }
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Arc<Operation>>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Lease(pub(crate) Option<OperationCell>);
impl Lease {
    /// The operation of the run that executes the call, if the call is bound and a run filled
    /// its cell.
    pub(crate) fn operation(&self) -> Option<Arc<Operation>> {
        self.0.as_ref()?.lock().clone()
    }
}
impl PartialEq for Lease {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(a), Some(b)) => Arc::ptr_eq(&a.0, &b.0),
            (None, None) => true,
            _ => false,
        }
    }
}
impl Eq for Lease {}
impl Hash for Lease {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.0.as_ref().map(|cell| Arc::as_ptr(&cell.0)).hash(h)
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
    let op = match config.get_extension::<OperationCell>() {
        Some(cell) => Some(OperationCell::clone(&cell)),
        None => config
            .get_extension::<Operation>()
            .or_else(|| Operation::start(config))
            .map(|operation| OperationCell(Arc::new(std::sync::Mutex::new(Some(operation))))),
    };
    Ok(plan
        .transform_up_with_subqueries(|mut node| {
            let mut changed = false;
            if let Some(table) = relation::Node::of(&node) {
                if let Some(call) = table.function.as_any().downcast_ref::<Call>() {
                    let mut call = call.clone();
                    if op.is_none() {
                        return call.denied();
                    }
                    if matches!(call.definition.origin, Source::Pending(_)) {
                        return exec_err!("JavaScript table function requires npm preparation");
                    }
                    call.definition.validate()?;
                    call.lease = Lease(op.clone());
                    node = table.replace(Arc::new(call))?;
                    changed = true;
                }
            }
            let mut result = node.map_expressions(|expr| {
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
            })?;
            result.transformed |= changed;
            Ok(result)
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
        let Some(op) = self.lease.operation() else {
            return self.denied();
        };
        if input.len() > MAX_BYTES {
            return exec_err!("JavaScript input exceeds 64 MiB");
        }
        crate::packet::preflight(&input, &self.definition, count)?;
        let out = op
            .executor
            .execute(self.definition.clone(), None, input, &op)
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

/// The arguments of `expr` that its JavaScript function takes as constants, when `expr` is a
/// call of one. The planner reads their values, so each must be a literal by then.
pub fn constant_arguments(expr: &Expr) -> Vec<&Expr> {
    let Some(call) = Call::of(expr) else {
        return vec![];
    };
    let args = match expr {
        Expr::WindowFunction(w) => &w.params.args,
        Expr::AggregateFunction(a) => &a.params.args,
        Expr::ScalarFunction(s) => &s.args,
        _ => return vec![],
    };
    (call.definition.params.iter().zip(args))
        .filter_map(|(p, arg)| p.constant.then_some(arg))
        .collect()
}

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

impl relation::Function for Call {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn id(&self) -> String {
        self.definition.id()
    }
    fn validate(&self, layout: &relation::Layout) -> Result<()> {
        let d = &self.definition;
        let Some(sig) = &d.table else {
            return exec_err!("Expected a JavaScript table function");
        };
        if (!d.layouts.is_empty() || matches!(d.source, Body::Published { .. }))
            && !d.layouts.contains(layout)
        {
            return exec_err!("Unapproved JavaScript table layout");
        }
        sig.check(layout)
    }
    fn invoke(
        &self,
        _: &datafusion::execution::TaskContext,
        layout: &relation::Layout,
        n: usize,
        args: &[ColumnarValue],
    ) -> Result<relation::Reply> {
        use crate::packet::{Input, Shape};
        let Some(op) = self.lease.operation() else {
            return self.denied();
        };
        let inputs = layout
            .values()
            .zip(args)
            .map(|((ty, scalar), v)| {
                let array = match v {
                    ColumnarValue::Array(a) => a.clone(),
                    ColumnarValue::Scalar(s) => s.to_array()?,
                };
                Ok(Input {
                    ty,
                    array,
                    shape: if scalar {
                        Shape::Constant
                    } else {
                        Shape::Column
                    },
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let bytes = crate::packet::encode(
            &inputs,
            &crate::columnar::Selection {
                start: 0,
                len: n,
                rows: None,
            },
            MAX_BYTES,
            5,
            &[],
        )?;
        crate::packet::preflight(&bytes, &self.definition, n)?;
        let result = op
            .executor
            .execute(
                self.definition.clone(),
                Some(table_descriptor(layout)),
                bytes,
                &op,
            )
            .map_err(|e| DataFusionError::External(Box::new(e)))?;
        crate::packet::table(&result, layout, n)
    }
}

#[cfg(test)]
mod operation_cell_tests {
    use super::*;
    use crate::{Kind, Source, ValueType};

    #[derive(Debug)]
    struct Unused;
    impl Executor for Unused {
        fn execute(
            &self,
            _: Arc<Definition>,
            _: Option<String>,
            _: Vec<u8>,
            _: &Operation,
        ) -> std::result::Result<Vec<u8>, Failure> {
            unreachable!("the test invokes no function")
        }
    }

    /// The config of a run, with its operation.
    fn run() -> (SessionConfig, Arc<Operation>) {
        let mut config = SessionConfig::new();
        config.set_extension(Arc::new(Policy(Arc::new(Unused))));
        let operation = Operation::start(&config).unwrap();
        config.set_extension(operation.clone());
        (config, operation)
    }

    #[test]
    fn a_call_reads_the_run_that_fills_its_cell() {
        let definition = Arc::new(Definition {
            name: "f".into(),
            module: None,
            kind: Kind::Scalar,
            params: vec![],
            output: ValueType::Int64,
            origin: Source::Inline,
            source: "return 1".into(),
            table: None,
            layouts: vec![],
            order_required: None,
        });
        let cell = OperationCell::default();
        let mut call = definition.call(false);
        call.lease = Lease(Some(cell.clone()));
        let denied = |call: &Call| {
            let error = call.execute(vec![], 0, 1, None).unwrap_err().to_string();
            error.contains("JavaScript execution is disabled for f")
        };
        let reads = |operation: &Arc<Operation>| {
            (call.lease.operation()).is_some_and(|read| Arc::ptr_eq(&read, operation))
        };

        assert!(denied(&call));

        let (first, operation) = run();
        cell.fill(&first).unwrap();
        assert!(reads(&operation));

        // A later run replaces the operation of the run before.
        let (second, later) = run();
        cell.fill(&second).unwrap();
        assert!(reads(&later) && !reads(&operation));

        cell.clear();
        assert!(denied(&call));

        // A config that allows no JavaScript is an error and leaves the cell empty.
        assert!(cell.fill(&SessionConfig::new()).is_err());
        assert!(denied(&call));
    }
}
