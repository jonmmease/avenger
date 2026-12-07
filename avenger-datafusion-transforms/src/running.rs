//! Running aggregates as scans. DataFusion computes an aggregate window function one frame at a
//! time, and a frame that grows from the start of the partition costs several times a window
//! function that computes its partition in one pass, such as `lag`. [`RunningAggregates`]
//! replaces each running `SUM`, `COUNT`, `MIN`, and `MAX` with a window function that computes
//! its partition in one scan, with the same results.
//!
//! A running aggregate is a call whose frame starts at `UNBOUNDED PRECEDING` and ends at
//! `CURRENT ROW`, under `ROWS`, `RANGE`, or `GROUPS`, as the default frame of a window with an
//! `ORDER BY`, or ends at `n PRECEDING` under `ROWS`, where each row takes the value of the row
//! `n` rows before it, and the first `n` rows of a partition the value of an empty frame. Under
//! `RANGE` and `GROUPS` the frame of a row holds its peers, the rows of equal keys of the
//! `ORDER BY`, so each row of a group of peers takes the value at its last peer. The window
//! function then takes the keys as arguments after the value, and finds the groups of peers
//! from them.
//!
//! The scans keep DataFusion's results: `NULL` values add nothing, a start of only `NULL` values
//! gives `NULL` for `SUM`, `MIN`, and `MAX` and 0 for `COUNT`, integer sums wrap, floating-point
//! sums add in the order of the rows, with the sum of each group of peers added at once, and
//! `MIN` and `MAX` order floats as DataFusion does, with NaN above every number. A call with
//! `DISTINCT`, a `FILTER`, `IGNORE NULLS`, more than one argument, or an argument of another
//! type, such as a decimal, stays DataFusion's.

use std::cmp::Ordering;
use std::ops::Range;
use std::sync::Arc;

use datafusion::arrow::array::{
    Array, ArrayRef, ArrowNativeTypeOp, ArrowNumericType, AsArray, Int64Array, PrimitiveArray,
    PrimitiveBuilder, new_null_array,
};
use datafusion::arrow::compute;
use datafusion::arrow::datatypes::{
    ArrowNativeType, DataType, Field, FieldRef, Float32Type, Float64Type, Int8Type, Int16Type,
    Int32Type, Int64Type, UInt8Type, UInt16Type, UInt32Type, UInt64Type,
};
use datafusion::common::tree_node::Transformed;
use datafusion::common::{Result, ScalarValue, exec_err, plan_err};
use datafusion::functions_aggregate::count::Count;
use datafusion::functions_aggregate::min_max::{Max, Min};
use datafusion::functions_aggregate::sum::Sum;
use datafusion::logical_expr::expr::{
    NullTreatment, WindowFunction, WindowFunctionDefinition, WindowFunctionParams,
};
use datafusion::logical_expr::function::{PartitionEvaluatorArgs, WindowUDFFieldArgs};
use datafusion::logical_expr::{
    AggregateUDF, Expr, ExprSchemable, LogicalPlan, PartitionEvaluator, Signature, Volatility,
    Window, WindowFrameBound, WindowFrameUnits, WindowUDF, WindowUDFImpl,
};
use datafusion::optimizer::{ApplyOrder, OptimizerConfig, OptimizerRule};

/// The aggregate of a running window function.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Running {
    Sum,
    Count,
    Min,
    Max,
}

impl Running {
    /// The name of its window function.
    fn name(self) -> &'static str {
        match self {
            Running::Sum => "running_sum",
            Running::Count => "running_count",
            Running::Min => "running_min",
            Running::Max => "running_max",
        }
    }

    /// The aggregate of DataFusion's aggregate function `udaf`, when it has one.
    fn of(udaf: &AggregateUDF) -> Option<Self> {
        let inner = udaf.inner().as_ref() as &dyn std::any::Any;
        if inner.is::<Sum>() {
            Some(Running::Sum)
        } else if inner.is::<Count>() {
            Some(Running::Count)
        } else if inner.is::<Min>() {
            Some(Running::Min)
        } else if inner.is::<Max>() {
            Some(Running::Max)
        } else {
            None
        }
    }

    /// Whether the scan takes a value of the type `ty`. The types of `SUM` are those that
    /// DataFusion's coercion gives its argument, other than decimals.
    fn accepts(self, ty: &DataType) -> bool {
        use DataType::*;
        match self {
            Running::Sum => matches!(ty, Int64 | UInt64 | Float64),
            Running::Count => true,
            Running::Min | Running::Max => matches!(
                ty,
                Int8 | Int16 | Int32 | Int64 | UInt8 | UInt16 | UInt32 | UInt64 | Float32 | Float64
            ),
        }
    }

    /// The field of the result of a value of the field `value`, named `name`, as DataFusion's
    /// aggregate gives it: a `COUNT` is never `NULL`.
    fn field(self, name: &str, value: &Field) -> Field {
        match self {
            Running::Count => Field::new(name, DataType::Int64, false),
            _ => Field::new(name, value.data_type().clone(), true),
        }
    }
}

/// The window function of the running aggregate `aggregate`. Its first argument is the value,
/// and the arguments after it, if any, are the keys whose equal values make a group of peers.
/// Each row takes the value of the row `before` rows before it.
fn window(aggregate: Running, before: u64) -> Arc<WindowUDF> {
    Arc::new(WindowUDF::new_from_impl(RunningWindow {
        aggregate,
        before,
        signature: Signature::variadic_any(Volatility::Immutable),
    }))
}

/// A running aggregate as a window function, which [`window`] makes.
#[derive(Debug, PartialEq, Eq, Hash)]
struct RunningWindow {
    aggregate: Running,
    /// The number of rows between a row and the last row of its frame.
    before: u64,
    signature: Signature,
}

impl WindowUDFImpl for RunningWindow {
    fn name(&self) -> &str {
        self.aggregate.name()
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn partition_evaluator(
        &self,
        _args: PartitionEvaluatorArgs,
    ) -> Result<Box<dyn PartitionEvaluator>> {
        Ok(Box::new(RunningEvaluator {
            aggregate: self.aggregate,
            before: self.before,
        }))
    }

    fn field(&self, args: WindowUDFFieldArgs) -> Result<FieldRef> {
        let name = self.aggregate.name();
        let Some(value) = args.input_fields().first() else {
            return plan_err!("{name} needs a value");
        };
        Ok(Arc::new(self.aggregate.field(args.name(), value)))
    }
}

/// The evaluator of a partition of a running aggregate.
#[derive(Debug)]
struct RunningEvaluator {
    aggregate: Running,
    before: u64,
}

impl PartitionEvaluator for RunningEvaluator {
    fn evaluate_all(&mut self, values: &[ArrayRef], _num_rows: usize) -> Result<ArrayRef> {
        let Some(value) = values.first() else {
            return exec_err!("{} needs a value", self.aggregate.name());
        };
        let peers = match values.len() {
            1 => None,
            _ => Some(compute::partition(&values[1..])?.ranges()),
        };
        let peers = peers.as_deref();
        let aggregate = self.aggregate;
        let running = match value.data_type() {
            _ if aggregate == Running::Count => count(value, peers),
            DataType::Int8 => scan::<Int8Type>(value.as_primitive(), peers, aggregate),
            DataType::Int16 => scan::<Int16Type>(value.as_primitive(), peers, aggregate),
            DataType::Int32 => scan::<Int32Type>(value.as_primitive(), peers, aggregate),
            DataType::Int64 => scan::<Int64Type>(value.as_primitive(), peers, aggregate),
            DataType::UInt8 => scan::<UInt8Type>(value.as_primitive(), peers, aggregate),
            DataType::UInt16 => scan::<UInt16Type>(value.as_primitive(), peers, aggregate),
            DataType::UInt32 => scan::<UInt32Type>(value.as_primitive(), peers, aggregate),
            DataType::UInt64 => scan::<UInt64Type>(value.as_primitive(), peers, aggregate),
            DataType::Float32 => scan::<Float32Type>(value.as_primitive(), peers, aggregate),
            DataType::Float64 => scan::<Float64Type>(value.as_primitive(), peers, aggregate),
            ty => {
                return exec_err!(
                    "{} does not take a value of the type {ty}",
                    aggregate.name()
                );
            }
        };
        before(running, self.before, aggregate)
    }
}

/// The running values `running` moved `before` rows later, so that each row takes the value of the
/// row `before` rows before it, and the first `before` rows the value of an empty frame: 0 for
/// `COUNT`, and `NULL` otherwise.
fn before(running: ArrayRef, before: u64, aggregate: Running) -> Result<ArrayRef> {
    let rows = running.len();
    let before = usize::try_from(before).unwrap_or(usize::MAX).min(rows);
    if before == 0 {
        return Ok(running);
    }
    let empty: ArrayRef = match aggregate {
        Running::Count => Arc::new(Int64Array::from(vec![0; before])),
        _ => new_null_array(running.data_type(), before),
    };
    Ok(compute::concat(&[
        &empty,
        &running.slice(0, rows - before),
    ])?)
}

/// The running `SUM`, `MIN`, or `MAX` of `values`, over its rows or over the groups of peers
/// `peers`. A group of peers adds the aggregate of its rows to the running value at once, as
/// DataFusion's accumulator does with the rows that a frame adds.
fn scan<T: ArrowNumericType>(
    values: &PrimitiveArray<T>,
    peers: Option<&[Range<usize>]>,
    aggregate: Running,
) -> ArrayRef {
    let step = |running: Option<T::Native>, value: Option<T::Native>| {
        let Some(value) = value else {
            return running;
        };
        Some(match (aggregate, running) {
            // A sum starts from 0, as DataFusion's does, so a first value of -0.0 gives 0.0.
            (Running::Sum, running) => running
                .unwrap_or(T::Native::usize_as(0))
                .add_wrapping(value),
            (_, None) => value,
            (Running::Min, Some(running)) if value.compare(running) == Ordering::Greater => running,
            (Running::Max, Some(running)) if value.compare(running) == Ordering::Less => running,
            _ => value,
        })
    };
    let mut builder = PrimitiveBuilder::<T>::with_capacity(values.len());
    let mut running = None;
    match peers {
        None => {
            for value in values.iter() {
                running = step(running, value);
                builder.append_option(running);
            }
        }
        Some(groups) => {
            for group in groups {
                let rows = values.slice(group.start, group.len());
                let value = match aggregate {
                    Running::Sum => compute::sum(&rows),
                    Running::Min => compute::min(&rows),
                    _ => compute::max(&rows),
                };
                running = step(running, value);
                match running {
                    Some(running) => builder.append_value_n(running, group.len()),
                    None => builder.append_nulls(group.len()),
                }
            }
        }
    }
    Arc::new(builder.finish())
}

/// The running `COUNT` of the values of `values` that are not `NULL`, over its rows or over the
/// groups of peers `peers`.
fn count(values: &ArrayRef, peers: Option<&[Range<usize>]>) -> ArrayRef {
    let nulls = values.logical_nulls();
    let valid = |row: usize| nulls.as_ref().is_none_or(|nulls| nulls.is_valid(row)) as i64;
    let mut running = 0;
    let counts: Int64Array = match peers {
        None => (0..values.len())
            .map(|row| {
                running += valid(row);
                running
            })
            .collect(),
        Some(groups) => (groups.iter())
            .flat_map(|group| {
                running += group.clone().map(valid).sum::<i64>();
                std::iter::repeat_n(running, group.len())
            })
            .collect(),
    };
    Arc::new(counts)
}

/// The optimizer rule that replaces each running aggregate of a window node with the window
/// function of its aggregate, under the name of the column that it replaces.
#[derive(Debug, Default)]
pub struct RunningAggregates;

impl OptimizerRule for RunningAggregates {
    fn name(&self) -> &str {
        "running_aggregates"
    }

    fn apply_order(&self) -> Option<ApplyOrder> {
        Some(ApplyOrder::BottomUp)
    }

    fn rewrite(
        &self,
        plan: LogicalPlan,
        _config: &dyn OptimizerConfig,
    ) -> Result<Transformed<LogicalPlan>> {
        let LogicalPlan::Window(window) = plan else {
            return Ok(Transformed::no(plan));
        };
        let input = window.input.schema();
        let first = input.fields().len();
        let mut exprs = Vec::with_capacity(window.window_expr.len());
        let mut changed = false;
        for (i, expr) in window.window_expr.iter().enumerate() {
            let (qualifier, field) = window.schema.qualified_field(first + i);
            match running(expr, input)? {
                // Under the name of the column it replaces, whose readers name it.
                Some(scan) if same_type(&scan.to_field(input)?.1, field) => {
                    changed = true;
                    exprs.push(scan.alias_qualified(qualifier.cloned(), field.name()));
                }
                _ => exprs.push(expr.clone()),
            }
        }
        if !changed {
            return Ok(Transformed::no(LogicalPlan::Window(window)));
        }
        Ok(Transformed::yes(LogicalPlan::Window(Window::try_new(
            exprs,
            window.input,
        )?)))
    }
}

/// Whether the fields `a` and `b` have the same type and nullability.
fn same_type(a: &Field, b: &Field) -> bool {
    a.data_type() == b.data_type() && a.is_nullable() == b.is_nullable()
}

/// The call of a running window function that computes `expr`, when `expr` is a running
/// aggregate that a scan computes.
fn running(expr: &Expr, input: &datafusion::common::DFSchema) -> Result<Option<Expr>> {
    // A rule that rewrites the call, such as the simplifier, keeps its name with an alias.
    let expr = match expr {
        Expr::Alias(alias) => &alias.expr,
        expr => expr,
    };
    let Expr::WindowFunction(function) = expr else {
        return Ok(None);
    };
    let WindowFunctionDefinition::AggregateUDF(udaf) = &function.fun else {
        return Ok(None);
    };
    let Some(aggregate) = Running::of(udaf) else {
        return Ok(None);
    };
    let params = &function.params;
    let [value] = params.args.as_slice() else {
        return Ok(None);
    };
    let frame = &params.window_frame;
    let before = match &frame.end_bound {
        WindowFrameBound::CurrentRow => 0,
        WindowFrameBound::Preceding(ScalarValue::UInt64(Some(before)))
            if frame.units == WindowFrameUnits::Rows =>
        {
            *before
        }
        _ => return Ok(None),
    };
    if params.distinct
        || params.filter.is_some()
        || params.null_treatment == Some(NullTreatment::IgnoreNulls)
        || !frame.start_bound.is_unbounded()
        || !aggregate.accepts(&value.get_type(input)?)
    {
        return Ok(None);
    }
    let mut args = vec![value.clone()];
    if frame.units != WindowFrameUnits::Rows {
        // Without an `ORDER BY`, every row is a peer of every other, and the frame is the whole
        // partition, which DataFusion computes once.
        if params.order_by.is_empty() {
            return Ok(None);
        }
        args.extend(params.order_by.iter().map(|sort| sort.expr.clone()));
    }
    Ok(Some(Expr::from(WindowFunction {
        fun: WindowFunctionDefinition::WindowUDF(window(aggregate, before)),
        params: WindowFunctionParams {
            args,
            partition_by: params.partition_by.clone(),
            order_by: params.order_by.clone(),
            window_frame: frame.clone(),
            filter: None,
            null_treatment: None,
            distinct: false,
        },
    })))
}
