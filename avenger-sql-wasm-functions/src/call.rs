use super::{
    transfer::{Output, Prepared, Request, Rows},
    BindingPlan, Budget, Definition, Kind, Lease, Op, Owner, Policy,
};
use avenger_sql_external_functions::{argument_bytes, check_allowed, codec, constant};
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

/// The lease and the budget of one run.
type Run = (Lease, Arc<Budget>);

use std::{collections::HashSet, sync::Arc};
mod aggregate;
pub fn register(state: &mut datafusion::execution::context::SessionState) -> Option<Owner> {
    let policy = state.config().get_extension::<Policy>()?;
    let owner = Owner::new(policy.0.clone());
    state.config_mut().set_extension(Arc::new(owner.lease()));
    Some(owner)
}
/// The lease and the budget of the run that executes a plan's calls. A plan that is planned and
/// executed once has a cell that its planning filled. A host that keeps a plan for later runs
/// puts an empty cell in the config that plans it, fills the cell from the config of each run
/// before the plan executes, and clears it after, so a call never reads the budget of a run
/// that ended.
#[derive(Clone, Debug, Default)]
pub struct RunCell(Arc<std::sync::Mutex<Option<Run>>>);
impl RunCell {
    /// Take the lease and the budget of `config`, the config of the run that executes next.
    pub fn fill(&self, config: &SessionConfig) -> Result<()> {
        *self.lock() = Some(run_of(config)?);
        Ok(())
    }
    pub fn clear(&self) {
        self.lock().take();
    }
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Run>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}
fn run_of(config: &SessionConfig) -> Result<Run> {
    let Some(lease) = config.get_extension::<Lease>() else {
        return exec_err!("Wasm execution is disabled. Supply an approved Wasm engine");
    };
    let Some(budget) = config.get_extension::<Budget>() else {
        return exec_err!("Missing Wasm operation");
    };
    Ok(((*lease).clone(), budget))
}
#[derive(Clone, Debug)]
struct Bound {
    run: RunCell,
    plan: BindingPlan,
}
/// A call's plan with the lease and the budget of the run that executes it.
struct Running<'a> {
    lease: Lease,
    budget: Arc<Budget>,
    plan: &'a BindingPlan,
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
    avenger_sql_external_functions::visit::visit(plan, &mut HashSet::new(), Call::of, &mut |_| true)
}
pub fn bind(plan: LogicalPlan, config: &SessionConfig) -> Result<LogicalPlan> {
    if !contains_wasm(&plan)? {
        return Ok(plan);
    }
    let run = match config.get_extension::<RunCell>() {
        Some(cell) => RunCell::clone(&cell),
        None => RunCell(Arc::new(std::sync::Mutex::new(Some(run_of(config)?)))),
    };
    Ok(plan
        .transform_up_with_subqueries(|node| {
            let mut changed = false;
            let node = if let Some((node, call)) =
                avenger_sql_external_functions::table::Node::of(&node)
                    .and_then(|n| Some((n, n.function.as_any().downcast_ref::<Call>()?)))
            {
                let mut bound = call.clone();
                bound.lease = Binding(Some(Arc::new(Bound {
                    run: run.clone(),
                    plan: call.definition.bind()?,
                })));
                changed = true;
                node.replace(Arc::new(bound))?
            } else {
                node
            };
            let mut result = node.map_expressions(|expr| {
                expr.transform_up(|mut expr| {
                    let Some(call) = Call::of(&expr) else {
                        return Ok(Transformed::no(expr));
                    };
                    let mut call = call.clone();

                    call.specialize(&expr)?;
                    call.lease = Binding(Some(Arc::new(Bound {
                        run: run.clone(),
                        plan: call.definition.bind()?,
                    })));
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
    fn binding(&self) -> Result<Running<'_>> {
        let Some(bound) = self.lease.0.as_deref() else {
            return self.denied();
        };
        let Some((lease, budget)) = bound.run.lock().clone() else {
            return self.denied();
        };
        Ok(Running {
            lease,
            budget,
            plan: &bound.plan,
        })
    }
    fn evaluate(&self, cols: &[ColumnarValue], n: usize) -> Result<ArrayRef> {
        // One run for every chunk: a kept plan can get the next run while this call goes on.
        let b = self.binding()?;
        let d = &self.definition;
        if d.kind == Kind::Aggregate {
            return exec_err!("Invalid Wasm aggregate invocation");
        }
        let window = d.kind == Kind::Window;
        if cols.len() != d.params.len() {
            return exec_err!("Wrong number of Wasm arguments");
        }
        if n == 0 {
            b.lease.check(&b.budget)?;
            for (c, p) in cols.iter().zip(&d.params) {
                codec::check(&p.ty, &c.data_type())?;
                if matches!(c,ColumnarValue::Array(a) if !a.is_empty()) {
                    return Err(super::invalid());
                }
            }
            return Ok(new_empty_array(&d.output.arrow()));
        }
        let mut chunks = vec![];
        let mut start = 0;
        while start < n {
            let mut count = if window { n } else { (n - start).min(8192) };
            b.lease.check(&b.budget)?;
            let broadcast = cols
                .iter()
                .map(|c| matches!(c, ColumnarValue::Scalar(_)))
                .collect::<Vec<_>>();
            let mut columns;
            let prepared = loop {
                columns = vec![];

                let mut opts = self.options.iter();
                for (c, p) in cols.iter().zip(&d.params) {
                    let size = if p.constant { 1 } else { count };
                    let a = match c {
                        ColumnarValue::Array(a) if a.len() == n => a.slice(start, size),
                        ColumnarValue::Scalar(s) => s.to_array()?,
                        _ => return exec_err!("Wrong Wasm column length"),
                    };
                    if p.constant
                        && opts.next()
                            != Some(&argument_bytes(&ScalarValue::try_from_array(&a, 0)?)?)
                    {
                        return exec_err!("Wasm constant mismatch");
                    }
                    columns.push(a);
                }

                let req = Request {
                    op: if window { Op::Partition } else { Op::Scalar },
                    rows: count,
                    groups: 0,
                    columns: &columns,
                    ranges: &[],
                    states: &[],
                };
                match Prepared::new(b.plan, req, Rows::Broadcast(&broadcast)) {
                    Ok(call) if window || count == 1 || call.cost() <= 16 << 20 => break call,
                    Err(datafusion::common::DataFusionError::ResourcesExhausted(_))
                        if !window && count > 1 =>
                    {
                        count /= 2
                    }
                    Err(e) => return Err(e),
                    _ => count /= 2,
                }
            };
            let Output::Column(array) = b.lease.execute(&b.budget, &prepared)? else {
                return Err(super::invalid());
            };
            if array.len() != count || array.data_type() != &d.output.arrow() {
                return exec_err!("Invalid Wasm result type or row count");
            }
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
            Kind::Table => unreachable!("a table call is a relation"),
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
        if self.definition.kind != Kind::Scalar {
            return Err(super::invalid());
        }
        let a = self.evaluate(&args.args, args.number_rows)?;
        if a.len() == 1
            && args
                .args
                .iter()
                .all(|x| matches!(x, ColumnarValue::Scalar(_)))
        {
            Ok(ColumnarValue::Scalar(ScalarValue::try_from_array(&a, 0)?))
        } else {
            Ok(ColumnarValue::Array(a))
        }
    }
}
impl AggregateUDFImpl for Call {
    fn supports_null_handling_clause(&self) -> bool {
        true
    }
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
        if self.definition.kind != Kind::Window {
            return Err(super::invalid());
        }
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
        let columns = values
            .iter()
            .cloned()
            .map(ColumnarValue::Array)
            .collect::<Vec<_>>();
        Call::evaluate(self, &columns, n)
    }
}

/// The arguments of `expr` that its Wasm function takes as constants, when `expr` is a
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
                if self.definition.kind != Kind::Window
                    || !matches!(w.fun, WindowFunctionDefinition::WindowUDF(_))
                {
                    return exec_err!("A Wasm aggregate cannot run as a window");
                }
                if w.params.null_treatment.is_some()
                    || w.params.filter.is_some()
                    || w.params.distinct
                    || w.params.window_frame != datafusion::logical_expr::WindowFrame::new(None)
                {
                    return exec_err!("Wasm windows require the entire partition");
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
            Expr::AggregateFunction(a) if self.definition.kind == Kind::Aggregate => {
                if a.params.distinct || !a.params.order_by.is_empty() {
                    return exec_err!("Unsupported Wasm aggregate modifier");
                }
                if let Some(treatment) = &a.params.null_treatment {
                    self.respect_nulls = matches!(
                        treatment,
                        datafusion::logical_expr::expr::NullTreatment::RespectNulls
                    );
                }
                &a.params.args
            }
            Expr::ScalarFunction(s) if self.definition.kind == Kind::Scalar => &s.args,
            _ => return exec_err!("Component function used in the wrong SQL role"),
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
        // Only a standalone session can create a temporary registration.
        // An expired graph lease must not grant a new one on the next run.
        let (lease, owner) = if let Some(lease) = config.get_extension::<Lease>() {
            if !lease.matches(&policy) {
                return exec_err!("Wasm registration expired");
            }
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
            .store(true, std::sync::atomic::Ordering::Release);
        self.lease.wake()
    }
}
impl Drop for Scope {
    fn drop(&mut self) {
        self.cancel()
    }
}

use avenger_sql_external_functions::table;
impl table::Function for Call {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn id(&self) -> String {
        self.definition.id()
    }
    fn validate(&self, layout: &table::Layout) -> Result<()> {
        self.definition
            .table
            .as_ref()
            .ok_or_else(super::invalid)?
            .check(layout)
    }
    fn invoke(
        &self,
        _: &datafusion::execution::TaskContext,
        layout: &table::Layout,
        rows: usize,
        values: &[ColumnarValue],
    ) -> Result<table::Reply> {
        let b = self.binding()?;
        b.lease.check(&b.budget)?;
        let columns = values
            .iter()
            .map(|v| match v {
                ColumnarValue::Array(a) => Ok(a.clone()),
                ColumnarValue::Scalar(s) => s.to_array(),
            })
            .collect::<Result<Vec<_>>>()?;
        let request = Request {
            op: Op::Table,
            rows,
            groups: 0,
            columns: &columns,
            ranges: &[],
            states: &[],
        };
        let prepared = Prepared::new(b.plan, request, Rows::Table(layout))?;
        let Output::Table(reply) = b.lease.execute(&b.budget, &prepared)? else {
            return Err(super::invalid());
        };
        Ok(reply)
    }
}

#[cfg(test)]
mod run_cell_tests {
    use super::*;
    use crate::Executor;
    use datafusion::arrow::array::Float64Array;

    #[derive(Debug)]
    struct Echo;
    impl Executor for Echo {
        fn execute(&self, _: &Lease, _: &Budget, call: &Prepared<'_>) -> Result<Output> {
            Ok(Output::Column(call.request.columns[0].clone()))
        }
        fn revoke(&self, _: u64) {}
    }

    /// The config of a run, with its lease and a new budget.
    fn run(owner: &Owner) -> (SessionConfig, Arc<Budget>) {
        let budget = Arc::new(Budget::default());
        let mut config = SessionConfig::new();
        config.set_extension(Arc::new(owner.lease()));
        config.set_extension(budget.clone());
        (config, budget)
    }

    #[test]
    fn a_call_reads_the_run_that_fills_its_cell() {
        let definition = Arc::new(crate::tests::def(Kind::Scalar));
        let cell = RunCell::default();
        let mut call = definition.call(false);
        call.lease = Binding(Some(Arc::new(Bound {
            run: cell.clone(),
            plan: definition.bind().unwrap(),
        })));
        let rows = [ColumnarValue::Array(Arc::new(Float64Array::from(vec![
            1., 2.,
        ])))];
        let message = |call: &Call| call.evaluate(&rows, 2).unwrap_err().to_string();

        assert!(message(&call).contains("Wasm execution is disabled for square"));

        let owner = Owner::new(Arc::new(Echo));
        let (first, budget) = run(&owner);
        cell.fill(&first).unwrap();
        assert_eq!(call.evaluate(&rows, 2).unwrap().len(), 2);

        // The first run ends. A plan that kept its budget would fail from here on.
        budget
            .cancelled
            .store(true, std::sync::atomic::Ordering::Release);
        assert!(message(&call).contains("Wasm operation cancelled"));

        let (second, _budget) = run(&owner);
        cell.fill(&second).unwrap();
        assert_eq!(call.evaluate(&rows, 2).unwrap().len(), 2);

        cell.clear();
        assert!(message(&call).contains("Wasm execution is disabled for square"));

        // A config without a lease fills no cell.
        assert!(cell.fill(&SessionConfig::new()).is_err());
    }
}
