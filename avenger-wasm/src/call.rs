use super::{
    abi,
    frame::{Output, Request, Rows},
    Budget, Executor, Kind, Lease, Module, Owner, Parameter, ValueType,
};
use avenger_sql_external_functions::{
    argument_bytes, check_allowed, codec, constant, option_bytes,
};
use datafusion::{
    arrow::array::{new_empty_array, ArrayRef},
    common::{tree_node::Transformed, ScalarValue},
    prelude::SessionConfig,
};
use datafusion::{
    arrow::datatypes::{DataType, Field, FieldRef},
    common::{exec_err, tree_node::TreeNode, Result},
    logical_expr::{
        expr::{AggregateFunction, WindowFunction, WindowFunctionDefinition},
        function::{AccumulatorArgs, PartitionEvaluatorArgs, WindowUDFFieldArgs},
        Accumulator, AggregateUDF, AggregateUDFImpl, ColumnarValue, Expr, LogicalPlan,
        PartitionEvaluator, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature, SortExpr,
        Volatility, WindowUDF, WindowUDFImpl,
    },
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::HashSet, sync::Arc};
mod aggregate;
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Definition {
    pub name: String,
    pub module: Option<String>,
    pub kind: Kind,
    pub params: Vec<Parameter>,
    pub output: ValueType,
    pub order_required: Option<bool>,
    pub path: String,
    pub entry_point: String,
    pub digest: [u8; 32],
    #[serde(skip)]
    pub artifact: Option<Arc<Module>>,
}
impl std::fmt::Debug for Module {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Wasm").field(&self.digest()).finish()
    }
}
impl PartialEq for Definition {
    fn eq(&self, other: &Self) -> bool {
        self.id() == other.id()
    }
}
impl Eq for Definition {}
impl std::hash::Hash for Definition {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.id().hash(h)
    }
}
impl Definition {
    pub fn id(&self) -> String {
        let mut h = Sha256::new();
        h.update(b"avenger-wasm\0");
        h.update(abi::ABI.to_le_bytes());
        h.update(self.digest);
        let mut field = |s: &[u8]| {
            h.update((s.len() as u64).to_le_bytes());
            h.update(s);
        };
        field(
            self.module
                .as_deref()
                .unwrap_or("")
                .to_ascii_lowercase()
                .as_bytes(),
        );
        field(self.name.to_ascii_lowercase().as_bytes());
        field(self.path.as_bytes());
        field(self.entry_point.as_bytes());
        field(&[
            match self.kind {
                Kind::Scalar => 1,
                Kind::Window => 2,
                Kind::Aggregate => 3,
            },
            match self.order_required {
                None => 0,
                Some(false) => 1,
                Some(true) => 2,
            },
        ]);
        field(&(self.params.len() as u32).to_le_bytes());
        for p in &self.params {
            field(p.name.to_ascii_lowercase().as_bytes());
            field(&[p.constant as u8]);
            field(&serde_json::to_vec(&p.ty).unwrap());
            field(&(p.allowed.as_ref().map_or(0, Vec::len) as u32).to_le_bytes());
            for v in p.allowed.iter().flatten() {
                field(v)
            }
        }
        field(&serde_json::to_vec(&self.output).unwrap());
        format!("{:x}", h.finalize())
    }
    pub fn checked(&self) -> Result<&Module> {
        self.validate()?;
        let Some(m) = self.artifact.as_deref() else {
            return exec_err!("Missing Wasm artifact {}", self.path);
        };
        if self.digest != m.digest() {
            return exec_err!("Wasm digest mismatch for {}", self.path);
        }
        m.check(&self.entry_point, self.kind, &self.params, &self.output)?;
        Ok(m)
    }
}

#[derive(Debug, Clone)]
pub struct Policy(pub Arc<dyn Executor>);
pub fn register(state: &mut datafusion::execution::context::SessionState) -> Option<Owner> {
    let policy = state.config().get_extension::<Policy>()?;
    let owner = Owner::new(policy.0.clone());
    state.config_mut().set_extension(Arc::new(owner.lease()));
    Some(owner)
}
#[derive(Clone, Debug)]
struct Bound {
    lease: Lease,
    budget: Arc<Budget>,
    id: String,
}
#[derive(Clone, Debug, Default)]
struct Binding(Option<Arc<Bound>>);
impl PartialEq for Binding {
    fn eq(&self, other: &Self) -> bool {
        self.0.as_ref().map(Arc::as_ptr) == other.0.as_ref().map(Arc::as_ptr)
    }
}
impl Eq for Binding {}
impl std::hash::Hash for Binding {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.0.as_ref().map(Arc::as_ptr).hash(h)
    }
}

pub fn contains_wasm(plan: &LogicalPlan) -> Result<bool> {
    avenger_sql_external_functions::visit::visit(plan, &mut HashSet::new(), &mut |e| {
        Call::of(e).is_some()
    })
}
pub fn bind(plan: LogicalPlan, config: &SessionConfig) -> Result<LogicalPlan> {
    if !contains_wasm(&plan)? {
        return Ok(plan);
    }
    let Some(lease) = config.get_extension::<Lease>() else {
        return exec_err!("Wasm execution is disabled. Supply an approved Wasm engine");
    };
    let Some(budget) = config.get_extension::<Budget>() else {
        return exec_err!("Missing Wasm operation");
    };
    Ok(plan
        .transform_up_with_subqueries(|node| {
            node.map_expressions(|expr| {
                expr.transform_up(|mut expr| {
                    let Some(call) = Call::of(&expr) else {
                        return Ok(Transformed::no(expr));
                    };
                    let mut call = call.clone();
                    call.definition.checked()?;
                    call.specialize(&expr)?;
                    call.lease = Binding(Some(Arc::new(Bound {
                        lease: (*lease).clone(),
                        budget: budget.clone(),
                        id: call.definition.id(),
                    })));
                    call.install(&mut expr);
                    Ok(Transformed::yes(expr))
                })
            })
        })?
        .data)
}
impl Call {
    fn binding(&self) -> Result<&Bound> {
        match self.lease.0.as_deref() {
            Some(b) => Ok(b),
            None => self.denied(),
        }
    }
    fn execute(&self, req: Request<'_>, rows: Rows<'_>) -> Result<Output> {
        let b = self.binding()?;
        let m = self
            .definition
            .artifact
            .as_deref()
            .ok_or_else(super::invalid)?;
        b.lease.execute(&b.id, m, &b.budget, || {
            let mut frame =
                super::frame::Frame::gather(m.entry(&self.definition.entry_point)?, req, rows)?;
            frame.output = self.definition.output.clone();
            Ok(frame)
        })
    }
    fn evaluate(&self, cols: &[ColumnarValue], n: usize) -> Result<ArrayRef> {
        self.binding()?;
        let d = &self.definition;
        if d.kind == Kind::Aggregate {
            return exec_err!("Invalid Wasm aggregate invocation");
        }
        let window = d.kind == Kind::Window;
        if cols.len() != d.params.len() {
            return exec_err!("Wrong number of Wasm arguments");
        }
        if n == 0 {
            return Ok(new_empty_array(&d.output.arrow()));
        }
        let mut chunks = vec![];
        let mut start = 0;
        while start < n {
            let mut count = if window { n } else { (n - start).min(8192) };
            let b = self.binding()?;
            let module = d.artifact.as_deref().ok_or_else(super::invalid)?;
            let Output::Column(array) = b.lease.execute(&b.id, module, &b.budget, || {
                let mut columns = vec![];
                let mut broadcast = vec![];
                let mut opts = self.options.iter();
                for (c, p) in cols.iter().zip(&d.params) {
                    let size = if p.constant { 1 } else { count };
                    let a = match c {
                        ColumnarValue::Array(a) if a.len() == n => a.slice(start, size),
                        ColumnarValue::Scalar(s) => s.to_array()?,
                        _ => return exec_err!("Wrong Wasm column length"),
                    };
                    if p.constant {
                        if opts.next()
                            != Some(&argument_bytes(&ScalarValue::try_from_array(&a, 0)?)?)
                        {
                            return exec_err!("Wasm constant mismatch");
                        }
                    } else if p.allowed.is_some() {
                        for i in 0..a.len() {
                            check_allowed(p, &ScalarValue::try_from_array(&a, i)?)?
                        }
                    }
                    broadcast.push(matches!(c, ColumnarValue::Scalar(_)));
                    columns.push(a);
                }
                let mut frame = loop {
                    let req = Request {
                        op: if window {
                            abi::Op::Partition
                        } else {
                            abi::Op::Scalar
                        },
                        rows: count,
                        groups: 0,
                        columns: &columns,
                        ranges: &[],
                        states: &[],
                    };
                    match super::frame::Frame::gather(
                        module.entry(&d.entry_point)?,
                        req,
                        Rows::Broadcast(&broadcast),
                    ) {
                        Ok(f) => break f,
                        Err(_) if !window && count > 1 => {
                            count /= 2;
                            for (col, scalar) in columns.iter_mut().zip(&broadcast) {
                                if !*scalar {
                                    *col = col.slice(0, count)
                                }
                            }
                        }
                        Err(e) => return Err(e),
                    }
                };
                frame.output = d.output.clone();
                Ok(frame)
            })?
            else {
                return Err(super::invalid());
            };
            if count == n {
                return Ok(array);
            }
            chunks.push(array);
            start += count;
        }
        Ok(datafusion::arrow::compute::concat(
            &chunks.iter().map(|v| v.as_ref()).collect::<Vec<_>>(),
        )?)
    }
}

impl Definition {
    pub fn validate(&self) -> Result<()> {
        let mut left = 1024;
        self.output.validate(1, &mut left)?;
        for p in &self.params {
            p.ty.validate(1, &mut left)?;
        }
        let mut names = std::collections::HashSet::new();
        if self.entry_point.is_empty()
            || self.params.len() >= 1024
            || (self.kind != Kind::Scalar && self.params.iter().all(|p| p.constant))
            || (self.kind != Kind::Window && self.order_required.is_some())
        {
            return exec_err!("Invalid Wasm function signature");
        }
        for (i, p) in self.params.iter().enumerate() {
            if p.name.is_empty()
                || !names.insert(p.name.to_ascii_lowercase())
                || (p.constant
                    && (self.kind == Kind::Scalar
                        || (self.kind == Kind::Aggregate && i + 1 != self.params.len())))
            {
                return exec_err!("Invalid Wasm parameter");
            }
            if let Some(allowed) = &p.allowed {
                let mut seen = std::collections::HashSet::new();
                if allowed.is_empty() {
                    return exec_err!("Empty Wasm option list");
                }
                for bytes in allowed {
                    let mut rest = bytes.as_slice();
                    let value = codec::decode(&mut rest, &p.ty)?;
                    if value.is_null()
                        || !rest.is_empty()
                        || !seen.insert(bytes)
                        || option_bytes(&value)? != *bytes
                    {
                        return exec_err!("Invalid Wasm option");
                    }
                }
            }
        }
        Ok(())
    }

    pub fn call(self: &Arc<Self>, respect_nulls: bool) -> Call {
        Call {
            lease: Default::default(),
            options: Vec::new(),
            definition: self.clone(),
            respect_nulls,
            signature: if self.params.is_empty() {
                Signature::nullary(Volatility::Volatile)
            } else {
                Signature::any(self.params.len(), Volatility::Volatile)
            },
        }
    }
    pub fn expression(
        self: &Arc<Self>,
        args: Vec<Expr>,
        partition: Vec<Expr>,
        order: Vec<SortExpr>,
        respect_nulls: bool,
    ) -> Expr {
        let call = self.call(respect_nulls);
        match self.kind {
            Kind::Scalar => ScalarUDF::from(call).call(args),
            Kind::Window => {
                let mut window = WindowFunction::new(
                    WindowFunctionDefinition::WindowUDF(Arc::new(WindowUDF::from(call))),
                    args,
                );
                window.params.window_frame = datafusion::logical_expr::WindowFrame::new(None);
                window.params.partition_by = partition;
                window.params.order_by = order;
                Expr::WindowFunction(Box::new(window))
            }
            Kind::Aggregate => Expr::AggregateFunction(AggregateFunction::new_udf(
                Arc::new(AggregateUDF::from(call)),
                args,
                false,
                None,
                vec![],
                respect_nulls
                    .then_some(datafusion::logical_expr::expr::NullTreatment::RespectNulls),
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Call {
    lease: Binding,
    options: Vec<Vec<u8>>,
    pub definition: Arc<Definition>,
    pub respect_nulls: bool,
    signature: Signature,
}

impl Call {
    pub fn of(expr: &Expr) -> Option<&Self> {
        match expr {
            Expr::ScalarFunction(f) => f.func.inner().downcast_ref(),
            Expr::AggregateFunction(f) => f.func.inner().downcast_ref(),
            Expr::WindowFunction(w) => match &w.fun {
                WindowFunctionDefinition::WindowUDF(f) => f.inner().downcast_ref(),
                WindowFunctionDefinition::AggregateUDF(f) => f.inner().downcast_ref(),
            },
            _ => None,
        }
    }
    fn denied<T>(&self) -> Result<T> {
        exec_err!("Wasm execution is disabled for {}", self.definition.name)
    }
}

impl Call {
    fn install(self, expr: &mut Expr) {
        match expr {
            Expr::ScalarFunction(f) => f.func = Arc::new(ScalarUDF::from(self)),
            Expr::AggregateFunction(f) => f.func = Arc::new(AggregateUDF::from(self)),
            Expr::WindowFunction(w) => {
                w.fun = WindowFunctionDefinition::WindowUDF(Arc::new(WindowUDF::from(self)))
            }
            _ => unreachable!(),
        }
    }
}
macro_rules! identity {
    () => {
        fn name(&self) -> &str {
            &self.definition.name
        }
        fn signature(&self) -> &Signature {
            &self.signature
        }
    };
}
impl ScalarUDFImpl for Call {
    identity!();
    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        Ok(self.definition.output.arrow())
    }
    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        self.evaluate(&args.args, args.number_rows)
            .map(ColumnarValue::Array)
    }
}
impl AggregateUDFImpl for Call {
    identity!();
    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        Ok(self.definition.output.arrow())
    }
    fn accumulator(&self, args: AccumulatorArgs) -> Result<Box<dyn Accumulator>> {
        if args.is_distinct || !args.order_bys.is_empty() {
            return exec_err!("Unsupported Wasm aggregate modifier");
        }
        Ok(Box::new(aggregate::Groups::new(self.clone())?))
    }
    fn state_fields(
        &self,
        args: datafusion::logical_expr::function::StateFieldsArgs,
    ) -> Result<Vec<FieldRef>> {
        Ok(vec![Arc::new(Field::new(
            format!("{}[wasm]", args.name),
            DataType::Binary,
            false,
        ))])
    }
    fn groups_accumulator_supported(&self, args: AccumulatorArgs) -> bool {
        !args.is_distinct && args.order_bys.is_empty()
    }
    fn create_groups_accumulator(
        &self,
        args: AccumulatorArgs,
    ) -> Result<Box<dyn datafusion::logical_expr::GroupsAccumulator>> {
        if !self.groups_accumulator_supported(args) {
            return exec_err!("Unsupported Wasm aggregate modifier");
        }
        Ok(Box::new(aggregate::Groups::new(self.clone())?))
    }
}
impl WindowUDFImpl for Call {
    identity!();
    fn field(&self, args: WindowUDFFieldArgs) -> Result<FieldRef> {
        Ok(Arc::new(Field::new(
            args.name(),
            self.definition.output.arrow(),
            true,
        )))
    }
    fn partition_evaluator(
        &self,
        _: PartitionEvaluatorArgs,
    ) -> Result<Box<dyn PartitionEvaluator>> {
        if self.lease.0.is_none() {
            return self.denied();
        }
        Ok(Box::new(self.clone()))
    }
}

impl PartitionEvaluator for Call {
    fn evaluate_all(
        &mut self,
        values: &[datafusion::arrow::array::ArrayRef],
        n: usize,
    ) -> Result<datafusion::arrow::array::ArrayRef> {
        if n > 1_000_000 {
            return exec_err!("Wasm partition exceeds one million rows");
        }
        let columns = values
            .iter()
            .cloned()
            .map(ColumnarValue::Array)
            .collect::<Vec<_>>();
        Call::evaluate(self, &columns, n)
    }
}

impl Call {
    fn specialize(&mut self, expr: &Expr) -> Result<()> {
        let args = match expr {
            Expr::WindowFunction(w) => {
                if self.definition.kind != Kind::Window
                    || !matches!(w.fun, WindowFunctionDefinition::WindowUDF(_))
                {
                    return exec_err!("A Wasm aggregate cannot run as a window");
                }
                if self
                    .definition
                    .order_required
                    .is_some_and(|required| required == w.params.order_by.is_empty())
                {
                    return exec_err!("Invalid ORDER BY for Wasm window {}", self.definition.name);
                }
                &w.params.args
            }
            Expr::AggregateFunction(a) => &a.params.args,
            Expr::ScalarFunction(s) => &s.args,
            _ => unreachable!(),
        };
        if args.len() != self.definition.params.len() {
            return exec_err!("Wrong number of Wasm arguments");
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

/// The parent owns cancellation. Detached execution tasks hold only a
/// budget and a lease, so dropping the parent immediately interrupts them.
#[derive(Debug)]
pub struct Scope {
    _owner: Option<Owner>,
    lease: Arc<Lease>,
    budget: Arc<Budget>,
}
impl Scope {
    pub fn start(config: &SessionConfig) -> Result<Self> {
        let Some(policy) = config.get_extension::<Policy>() else {
            return exec_err!("Wasm execution is disabled. Use --allow-wasm for trusted functions");
        };
        let (lease, owner) = if let Some(lease) = config.get_extension::<Lease>() {
            (lease, None)
        } else {
            let owner = Owner::new(policy.0.clone());
            (Arc::new(owner.lease()), Some(owner))
        };
        Ok(Self {
            _owner: owner,
            lease,
            budget: Default::default(),
        })
    }
    pub fn install(&self, config: &mut SessionConfig) {
        config.set_extension(self.budget.clone());
        config.set_extension(self.lease.clone());
    }
    pub fn cancel(&self) {
        self.budget
            .cancelled
            .store(true, std::sync::atomic::Ordering::Release)
    }
}
impl Drop for Scope {
    fn drop(&mut self) {
        self.cancel()
    }
}

/// Always reserve a JS slot first in mixed jobs. These permits bound
/// blocking coordinators. Wasmtime separately bounds live instances.
#[cfg(not(target_arch = "wasm32"))]
pub async fn admit(js: bool, wasm: bool) -> impl Send {
    use tokio::sync::Semaphore;
    static JS: Semaphore = Semaphore::const_new(2);
    static WASM: Semaphore = Semaphore::const_new(4);
    let a = if js {
        Some(JS.acquire().await.expect("permanent pool"))
    } else {
        None
    };
    let b = if wasm {
        Some(WASM.acquire().await.expect("permanent pool"))
    } else {
        None
    };
    (a, b)
}
