//! ARRAY_REDUCE visits elements in list order. Only different parents can
//! advance in parallel. A null state is a value, distinct from no state.
use super::kernel::{range, slot};
use crate::library::{
    error::is_value_error, Accept, Arity, Form, FormArg, Function, Mapping, Signature, Ty,
};
use datafusion::{
    arrow::{
        array::{
            new_empty_array, new_null_array, Array, ArrayRef, AsArray, Int64Array,
            MutableArrayData, UInt64Array,
        },
        compute::{take, take_arrays},
        datatypes::{DataType, Field, FieldRef},
    },
    common::{internal_err, plan_err, Result},
    logical_expr::{
        expr::HigherOrderFunction, ColumnarValue, Expr, HigherOrderFunctionArgs,
        HigherOrderReturnFieldArgs, HigherOrderSignature, HigherOrderUDF, HigherOrderUDFImpl,
        LambdaArgument, LambdaParametersProgress, Operator, ScalarUDF, ValueOrLambda, Volatility,
    },
};
use std::sync::{Arc, LazyLock};
use ValueOrLambda::{Lambda as Body, Value};

pub(super) fn function() -> Function {
    let mut f = Function::scalar(
        "ARRAY_REDUCE",
        "Combines array elements from left to right into one value.",
    )
        .description("Each step receives the previous result. Without an initial value, the first eligible element becomes the state. An empty array or an array with no eligible elements returns the initial value if supplied. Otherwise it returns NULL and skips the finisher. A null array or null ignore_nulls always returns NULL.")
        .param("array", "The ordered array of elements.")
        .param("initial_value", "Optional starting state. Its type fixes the state type. Omit it to use the array element type.")
        .param("reducer", "Write `(state, element) -> next_state` or add a third parameter for the original zero-based index. The result must coerce to the state type.")
        .param("finisher", "An optional `state -> result` expression, evaluated once on the final state, even a null state. It may change the result type.")
        .param("ignore_nulls", "Use `ignore_nulls => TRUE` to skip null elements without renumbering them. Defaults to FALSE. A null state still participates.")
        .note("This function is experimental in GoogleSQL. The state and result may be arrays or structs. Wrap nested arrays in a STRUCT. Lambda bodies are scalar expressions without subqueries, aggregates or windows. `SAFE.` returns NULL for a row if either body raises a value error. Errors evaluating the array, initial value or flag still propagate.")
        .safe()
        .example("ARRAY_REDUCE([1, 2, 3], 0, (s, x) -> s * 10 + x)", "123")
        .example("ARRAY_REDUCE([5, -2], STRUCT(4 AS x), (s, dx) -> REPLACE_FIELDS(s, LEAST(6, s.x + dx) AS x), s -> s.x)", "4")
        .example("ARRAY_REDUCE([10, 3, 2], (s, x) -> s - x)", "5")
        .example("ARRAY_REDUCE([NULL, 4, NULL, 8], 0, (s, x, i) -> s + i, s -> s * 2, ignore_nulls => TRUE)", "8");
    for seeded in [true, false] {
        for finish in [false, true] {
            for indexed in [false, true] {
                let elem = Ty::Var("T1".into());
                let state = if seeded {
                    Ty::Var("T2".into())
                } else {
                    elem.clone()
                };
                let mut params = vec![state.clone(), elem.clone()];
                if indexed {
                    params.push(Ty::Int64);
                }
                let required = |name: &str, accept| FormArg {
                    param: name.into(),
                    accept,
                    arity: Arity::Required,
                    named_only: false,
                    writes: false,
                };
                let mut args = vec![required("array", Accept::Value(Ty::Array(Box::new(elem))))];
                if seeded {
                    args.push(required("initial_value", Accept::Value(state.clone())));
                }
                args.push(required(
                    "reducer",
                    Accept::Lambda {
                        params,
                        result: state.clone(),
                    },
                ));
                let count = 1 + usize::from(seeded) + usize::from(finish);
                let result = if finish {
                    let result = Ty::Var(format!("T{count}"));
                    args.push(required(
                        "finisher",
                        Accept::Lambda {
                            params: vec![state],
                            result: result.clone(),
                        },
                    ));
                    result
                } else {
                    state
                };
                args.push(FormArg {
                    named_only: true,
                    arity: Arity::Optional,
                    ..required("ignore_nulls", Accept::Value(Ty::Bool))
                });
                let vars = (1..=count).map(|i| (format!("T{i}"), vec![])).collect();
                f.forms.push(Form {
                    signature: Signature { args, vars, result },
                    mapping: Mapping::Fold,
                });
            }
        }
    }
    f
}

#[derive(Debug, PartialEq, Eq, Hash)]
pub(super) struct Fold {
    name: &'static str,
    safe: bool,
    signature: HigherOrderSignature,
}

// The plan codec looks up a function by name. Arity of the reducer is
// recorded in the lambda itself, so the indexed form shares a registration.
pub(super) fn functions() -> impl Iterator<Item = Arc<HigherOrderUDF>> {
    [false, true].into_iter().flat_map(|seed| {
        [false, true]
            .into_iter()
            .flat_map(move |finish| [false, true].map(|safe| udf(seed, finish, safe)))
    })
}

fn udf(seed: bool, finish: bool, safe: bool) -> Arc<HigherOrderUDF> {
    let name = match (seed, finish, safe) {
        (false, false, false) => "$array_reduce",
        (false, false, true) => "$safe_array_reduce",
        (false, true, false) => "$array_reduce_finish",
        (false, true, true) => "$safe_array_reduce_finish",
        (true, false, false) => "$array_reduce_seed",
        (true, false, true) => "$safe_array_reduce_seed",
        (true, true, false) => "$array_reduce_seed_finish",
        (true, true, true) => "$safe_array_reduce_seed_finish",
    };
    let mut args = vec![Value(())];
    if seed {
        args.push(Value(()));
    }
    // Keep eager inputs before both lambdas. DataFusion visits eager
    // children first during common expression detection, then rewrites
    // children in argument order using the same traversal indices.
    args.push(Value(()));
    args.push(Body(()));
    if finish {
        args.push(Body(()));
    }
    Arc::new(HigherOrderUDF::new_from_impl(Fold {
        name,
        safe,
        signature: HigherOrderSignature::exact(args, Volatility::Immutable),
    }))
}

pub(crate) fn call(
    array: Expr,
    seed: Option<Expr>,
    reducer: Expr,
    finish: Option<Expr>,
    flag: Expr,
    safe: bool,
) -> Expr {
    let func = udf(seed.is_some(), finish.is_some(), safe);
    let mut args = vec![array];
    args.extend(seed);
    args.push(flag);
    args.push(reducer);
    args.extend(finish);
    Expr::HigherOrderFunction(HigherOrderFunction { func, args })
}

struct Args<'a, V, L> {
    array: &'a V,
    seed: Option<&'a V>,
    reducer: &'a L,
    finish: Option<&'a L>,
    flag: &'a V,
}

impl<'a, V, L> Args<'a, V, L> {
    fn parse(args: &'a [ValueOrLambda<V, L>]) -> Result<Self> {
        let (array, seed, flag, rest) = match args {
            [Value(a), Value(s), Value(flag), rest @ ..] => (a, Some(s), flag, rest),
            [Value(a), Value(flag), rest @ ..] => (a, None, flag, rest),
            _ => return plan_err!("ARRAY_REDUCE expects an array and a BOOL flag"),
        };
        let (reducer, finish) = match rest {
            [Body(r)] => (r, None),
            [Body(r), Body(f)] => (r, Some(f)),
            _ => return plan_err!("ARRAY_REDUCE expects a reducer and optional finisher"),
        };
        Ok(Self {
            array,
            seed,
            reducer,
            finish,
            flag,
        })
    }
}

impl<L> Args<'_, FieldRef, L> {
    fn fields(&self) -> Result<(FieldRef, FieldRef)> {
        let DataType::List(child) = self.array.data_type() else {
            return plan_err!("ARRAY_REDUCE expects an array");
        };
        if self.flag.data_type() != &DataType::Boolean {
            return plan_err!("ARRAY_REDUCE ignore_nulls must be BOOL");
        }
        let state = self.seed.unwrap_or(child);
        for field in [child, state] {
            if super::contains_chart(field) || Ty::of_arrow(field.data_type()).is_none() {
                return plan_err!("Unsupported ARRAY_REDUCE input type");
            }
        }
        Ok((
            Arc::new(state.as_ref().clone().with_nullable(true)),
            child.clone(),
        ))
    }
}

impl HigherOrderUDFImpl for Fold {
    fn name(&self) -> &str {
        self.name
    }
    fn signature(&self) -> &HigherOrderSignature {
        &self.signature
    }
    fn clear_null_values(&self) -> bool {
        false
    }
    fn short_circuits(&self) -> bool {
        true
    }
    fn conditional_arguments<'a>(
        &self,
        args: &'a [Expr],
    ) -> Option<(Vec<&'a Expr>, Vec<&'a Expr>)> {
        Some(args.iter().partition(|arg| !matches!(arg, Expr::Lambda(_))))
    }
    fn coerce_value_types(&self, types: &[DataType]) -> Result<Vec<DataType>> {
        Ok(types.to_vec())
    }
    fn lambda_parameters(
        &self,
        _: usize,
        fields: &[ValueOrLambda<FieldRef, Option<FieldRef>>],
    ) -> Result<LambdaParametersProgress> {
        let args = Args::parse(fields)?;
        let (state, child) = args.fields()?;
        let mut params = vec![vec![
            state.clone(),
            child,
            Arc::new(Field::new("index", DataType::Int64, false)),
        ]];
        if args.finish.is_some() {
            params.push(vec![state]);
        }
        Ok(LambdaParametersProgress::Complete(params))
    }
    fn return_field_from_args(&self, args: HigherOrderReturnFieldArgs) -> Result<FieldRef> {
        let args = Args::parse(args.arg_fields)?;
        let (state, _) = args.fields()?;
        if args.reducer.data_type() != state.data_type() || super::contains_chart(args.reducer) {
            return plan_err!("ARRAY_REDUCE reducer must return the state type");
        }
        let out = args.finish.unwrap_or(&state);
        if super::contains_chart(out) || Ty::of_arrow(out.data_type()).is_none() {
            return plan_err!("Unsupported ARRAY_REDUCE result type");
        }
        Ok(Arc::new(
            out.as_ref().clone().with_name("").with_nullable(true),
        ))
    }
    fn invoke_with_args(&self, args: HigherOrderFunctionArgs) -> Result<ColumnarValue> {
        let n = args.number_rows;
        let out = args.return_type();
        if n == 0 {
            return Ok(ColumnarValue::Array(new_empty_array(out)));
        }
        let inputs = Args::parse(&args.args)?;
        let batch = Batch::new(inputs, n)?;
        if [&batch.array, &batch.flag]
            .iter()
            .any(|a| a.len() == 1 && a.is_null(0))
        {
            return Ok(ColumnarValue::Array(new_null_array(out, n)));
        }
        let mut results = Results::new(n, out);
        if self.safe || n == 1 {
            for row in 0..n {
                if let Some(cursor) = batch.cursor(row) {
                    if let Some(value) = batch.one(cursor, self.safe)? {
                        results.add(value, std::iter::once(row))?;
                    }
                }
            }
        } else {
            batch.many(n, &mut results)?;
        }
        Ok(ColumnarValue::Array(results.finish()?))
    }
}

// Keep a scalar argument in one slot even when the batch has many parents.
fn slots(arg: &ColumnarValue, n: usize) -> Result<ArrayRef> {
    match arg {
        ColumnarValue::Array(a) if a.len() == n => Ok(a.clone()),
        ColumnarValue::Scalar(s) => s.to_array_of_size(1),
        _ => internal_err!("Wrong number of ARRAY_REDUCE input rows"),
    }
}
// Arrow take sizes the child allocation before checking 32-bit offsets.
// Count each variable-width column separately, including lists and bytes
// inside a list of structs. A range of parents spans one range of children.
#[derive(Default)]
struct Offsets(Vec<u64>);

impl Offsets {
    fn add(&mut self, a: &ArrayRef, rows: std::ops::Range<usize>, column: usize) -> Result<usize> {
        let offsets = match a.data_type() {
            DataType::List(_) => a.as_list::<i32>().value_offsets(),
            DataType::Binary => a.as_binary::<i32>().value_offsets(),
            DataType::Utf8 => a.as_string::<i32>().value_offsets(),
            DataType::Struct(_) => {
                return a
                    .as_struct()
                    .columns()
                    .iter()
                    .try_fold(column, |next, child| self.add(child, rows.clone(), next));
            }
            _ => return Ok(column),
        };
        let children = offsets[rows.start] as usize..offsets[rows.end] as usize;
        if column == self.0.len() {
            self.0.push(0);
        }
        self.0[column] += children.len() as u64;
        if self.0[column] > i32::MAX as u64 {
            return Err(datafusion::common::DataFusionError::ResourcesExhausted(
                "ARRAY_REDUCE result exceeds Arrow's offset limit".into(),
            ));
        }
        if let DataType::List(_) = a.data_type() {
            self.add(a.as_list::<i32>().values(), children, column + 1)
        } else {
            Ok(column + 1)
        }
    }
}

fn gather(array: &ArrayRef, indices: &UInt64Array) -> Result<ArrayRef> {
    if matches!(
        array.data_type(),
        DataType::Binary | DataType::Utf8 | DataType::List(_) | DataType::Struct(_)
    ) {
        let mut offsets = Offsets::default();
        for &index in indices.values() {
            let i = index as usize;
            offsets.add(array, i..i + 1, 0)?;
        }
    }
    Ok(take(array, indices, None)?)
}

struct Batch<'a> {
    array: ArrayRef,
    seed: Option<ArrayRef>,
    flag: ArrayRef,
    reducer: &'a LambdaArgument,
    finish: Option<&'a LambdaArgument>,
}

// Positions are physical child offsets. Subtract start only for the SQL index.
struct Cursor {
    row: usize,
    start: usize,
    pos: usize,
    end: usize,
    skip: bool,
}
impl Cursor {
    fn skip_nulls(&mut self, items: &ArrayRef) {
        if self.skip {
            while self.pos < self.end && items.is_null(self.pos) {
                self.pos += 1;
            }
        }
    }
}

impl<'a> Batch<'a> {
    fn new(args: Args<'a, ColumnarValue, LambdaArgument>, n: usize) -> Result<Self> {
        let array = slots(args.array, n)?;
        let flag = slots(args.flag, n)?;
        if !matches!(array.data_type(), DataType::List(_)) || flag.data_type() != &DataType::Boolean
        {
            return internal_err!("Unexpected ARRAY_REDUCE input types");
        }
        Ok(Self {
            array,
            flag,
            seed: args.seed.map(|s| slots(s, n)).transpose()?,
            reducer: args.reducer,
            finish: args.finish,
        })
    }
    fn items(&self) -> &ArrayRef {
        self.array.as_list::<i32>().values()
    }
    fn cursor(&self, row: usize) -> Option<Cursor> {
        let i = slot(&self.array, row);
        let j = slot(&self.flag, row);
        if self.array.is_null(i) || self.flag.is_null(j) {
            return None;
        }
        let r = range(self.array.as_list::<i32>(), i);
        let mut c = Cursor {
            row,
            start: r.start,
            pos: r.start,
            end: r.end,
            skip: self.flag.as_boolean().value(j),
        };
        c.skip_nulls(self.items());
        (self.seed.is_some() || c.pos < c.end).then_some(c)
    }
    fn initial(&self, c: &mut Cursor) -> usize {
        if let Some(seed) = &self.seed {
            return slot(seed, c.row);
        }
        let pos = c.pos;
        c.pos += 1;
        c.skip_nulls(self.items());
        pos
    }
    fn source(&self) -> &ArrayRef {
        self.seed.as_ref().unwrap_or_else(|| self.items())
    }

    // A failed SAFE step abandons the parent, even when the finisher
    // would have turned a null state into a non-null value.
    fn one(&self, mut c: Cursor, safe: bool) -> Result<Option<ArrayRef>> {
        let row = c.row;
        let capture = |cs: &[ArrayRef]| Ok(cs.iter().map(|a| a.slice(row, 1)).collect::<Vec<_>>());
        let mut state = self.source().slice(self.initial(&mut c), 1);
        while c.pos < c.end {
            let value = self.reducer.evaluate(
                &[
                    &|| Ok(state.clone()),
                    &|| Ok(self.items().slice(c.pos, 1)),
                    &|| Ok(Arc::new(Int64Array::from(vec![(c.pos - c.start) as i64]))),
                ],
                capture,
            );
            state = match value {
                Ok(v) => checked(v, 1, self.source().data_type())?,
                Err(e) if safe && is_value_error(&e) => return Ok(None),
                Err(e) => return Err(e),
            };
            c.pos += 1;
            c.skip_nulls(self.items());
        }
        if let Some(finish) = self.finish {
            state = match finish.evaluate(&[&|| Ok(state.clone())], capture) {
                Ok(v) => v.into_array(1)?,
                Err(e) if safe && is_value_error(&e) => return Ok(None),
                Err(e) => return Err(e),
            };
        }
        Ok(Some(state))
    }

    // Each round advances every unfinished parent by one eligible element.
    // Captures are addressed by original row, states by current lane.
    fn many(&self, n: usize, results: &mut Results) -> Result<()> {
        let mut active: Vec<_> = (0..n).filter_map(|row| self.cursor(row)).collect();
        if active.is_empty() {
            return Ok(());
        }
        // Split finished and continuing rows before expanding a scalar
        // seed. Later rounds index the state by the current lane.
        let mut state = self.source().clone();
        let mut first = true;
        let mut done = Vec::new();
        let mut keep = Vec::new();
        loop {
            done.clear();
            keep.clear();
            for (lane, c) in active.iter_mut().enumerate() {
                let index = if first { self.initial(c) } else { lane };
                if c.pos == c.end {
                    done.push((c.row, index));
                } else {
                    keep.push(index);
                }
            }
            if !done.is_empty() {
                let rows = done.iter().map(|&(row, _)| row);
                let final_state = select(&state, done.iter().map(|&(_, index)| index), first)?;
                let output = if let Some(finish) = self.finish {
                    let value = finish.evaluate(&[&|| Ok(final_state.clone())], |cs| {
                        spread(cs, rows.clone())
                    })?;
                    checked(value, done.len(), results.ty)?
                } else {
                    final_state
                };
                results.add(output, rows)?;
                if keep.is_empty() {
                    return Ok(());
                }
                active.retain(|c| c.pos < c.end);
            }
            state = select(&state, keep.iter().copied(), first)?;
            first = false;
            let next = self.reducer.evaluate(
                &[
                    &|| Ok(state.clone()),
                    &|| {
                        gather(
                            self.items(),
                            &UInt64Array::from_iter_values(active.iter().map(|c| c.pos as u64)),
                        )
                    },
                    &|| {
                        Ok(Arc::new(Int64Array::from_iter_values(
                            active.iter().map(|c| (c.pos - c.start) as i64),
                        )))
                    },
                ],
                |cs| spread(cs, active.iter().map(|c| c.row)),
            )?;
            state = checked(next, active.len(), self.source().data_type())?;
            for c in &mut active {
                c.pos += 1;
                c.skip_nulls(self.items());
            }
        }
    }
}

fn select(
    array: &ArrayRef,
    indices: impl ExactSizeIterator<Item = usize>,
    first: bool,
) -> Result<ArrayRef> {
    if !first && indices.len() == array.len() {
        return Ok(array.clone());
    }
    gather(
        array,
        &UInt64Array::from_iter_values(indices.map(|i| i as u64)),
    )
}

fn spread(cs: &[ArrayRef], rows: impl Iterator<Item = usize>) -> Result<Vec<ArrayRef>> {
    Ok(take_arrays(
        cs,
        &UInt64Array::from_iter_values(rows.map(|i| i as u64)),
        None,
    )?)
}

pub(in crate::library) fn checked(
    value: ColumnarValue,
    n: usize,
    ty: &DataType,
) -> Result<ArrayRef> {
    // A constant list returned by either body needs the same offset check
    // as a scalar seed. ScalarValue::to_array_of_size also calls Arrow take.
    let array = match &value {
        ColumnarValue::Scalar(s)
            if n > 1
                && matches!(
                    ty,
                    DataType::List(_) | DataType::Struct(_) | DataType::Binary | DataType::Utf8
                ) =>
        {
            gather(&s.to_array_of_size(1)?, &UInt64Array::from(vec![0; n]))?
        }
        _ => value.into_array(n)?,
    };
    if array.len() != n || array.data_type() != ty {
        return internal_err!("Incorrect lambda result");
    }
    Ok(array)
}

// Finished batches may be out of order. Use checked Arrow extensions for
// variable-width results, including lists nested inside structs.
pub(in crate::library) struct Results<'a> {
    ty: &'a DataType,
    parts: Vec<ArrayRef>,
    positions: Vec<Option<(usize, usize)>>,
}

impl<'a> Results<'a> {
    pub(in crate::library) fn new(n: usize, ty: &'a DataType) -> Self {
        Self {
            ty,
            parts: vec![],
            positions: vec![None; n],
        }
    }
    pub(in crate::library) fn add(
        &mut self,
        array: ArrayRef,
        rows: impl ExactSizeIterator<Item = usize>,
    ) -> Result<()> {
        if array.data_type() != self.ty || array.len() != rows.len() {
            return internal_err!("Incorrect lambda output");
        }
        for (i, row) in rows.enumerate() {
            self.positions[row] = Some((self.parts.len(), i));
        }
        self.parts.push(array);
        Ok(())
    }
    pub(in crate::library) fn finish(mut self) -> Result<ArrayRef> {
        let n = self.positions.len();
        if self.parts.is_empty() {
            return Ok(new_null_array(self.ty, n));
        }
        if self.parts.len() == 1 && self.parts[0].len() == n {
            return Ok(self.parts.remove(0));
        }
        // Collect string views once. MutableArrayData keeps every backing
        // buffer from every one-row slice, even slices of the same input.
        if self.ty == &DataType::Utf8View {
            let strings = self.positions.into_iter().map(|pos| {
                let (part, i) = pos?;
                let a = self.parts[part].as_string_view();
                a.is_valid(i).then(|| a.value(i))
            });
            return Ok(Arc::new(
                datafusion::arrow::array::StringViewArray::from_iter(strings),
            ));
        }
        let mut offsets = Offsets::default();
        for part in &self.parts {
            offsets.add(part, 0..part.len(), 0)?;
        }
        let data = self.parts.iter().map(|a| a.to_data()).collect::<Vec<_>>();
        let mut result = MutableArrayData::new(data.iter().collect(), true, n);
        for pos in self.positions {
            if let Some((part, i)) = pos {
                result.try_extend(part, i, i + 1)?;
            } else {
                result.try_extend_nulls(1)?;
            }
        }
        Ok(datafusion::arrow::array::make_array(result.freeze()))
    }
}

// DataFusion's default binary expressions wrap INT64 arithmetic. A fold
// must report overflow at that step, even if later steps would cancel it.
static CHECKED: LazyLock<[(Operator, Arc<ScalarUDF>); 3]> = LazyLock::new(|| {
    use datafusion::{arrow::compute::kernels::numeric, logical_expr::create_udf};
    [
        (Operator::Plus, "$checked_add"),
        (Operator::Minus, "$checked_subtract"),
        (Operator::Multiply, "$checked_multiply"),
    ]
    .map(|(op, name)| {
        let udf = create_udf(
            name,
            vec![DataType::Int64; 2],
            DataType::Int64,
            Volatility::Immutable,
            Arc::new(move |args| {
                let arrays = ColumnarValue::values_to_arrays(args)?;
                let [x, y] = arrays.as_slice() else {
                    return internal_err!("Expected two integer operands");
                };
                let result = match op {
                    Operator::Plus => numeric::add(x, y),
                    Operator::Minus => numeric::sub(x, y),
                    _ => numeric::mul(x, y),
                }?;
                crate::library::columnar(result, args)
            }),
        );
        (op, Arc::new(udf))
    })
});
pub(crate) fn checked_functions() -> impl Iterator<Item = Arc<ScalarUDF>> {
    CHECKED.iter().map(|(_, f)| f.clone())
}
pub(crate) fn check_arithmetic(body: Expr, schema: &datafusion::common::DFSchema) -> Result<Expr> {
    use datafusion::{
        common::tree_node::{Transformed, TreeNode},
        logical_expr::ExprSchemable,
    };
    Ok(body
        .transform_up(|e| {
            let b = match e {
                Expr::BinaryExpr(b) => b,
                Expr::Negative(x) if x.get_type(schema)? == DataType::Int64 => {
                    datafusion::logical_expr::BinaryExpr::new(
                        Box::new(datafusion::logical_expr::lit(0i64)),
                        Operator::Minus,
                        x,
                    )
                }
                _ => return Ok(Transformed::no(e)),
            };
            if let Some((_, f)) = CHECKED.iter().find(|(op, _)| *op == b.op) {
                if b.left.get_type(schema)? == DataType::Int64
                    && b.right.get_type(schema)? == DataType::Int64
                {
                    return Ok(Transformed::yes(f.call(vec![*b.left, *b.right])));
                }
            }
            Ok(Transformed::no(Expr::BinaryExpr(b)))
        })?
        .data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use datafusion::{
        arrow::{
            array::{BooleanArray, ListArray, RecordBatch},
            datatypes::Int64Type,
        },
        common::DFSchema,
        logical_expr::{
            expr::Lambda, ScalarFunctionArgs, ScalarUDFImpl, Signature as UdfSignature,
        },
        prelude::{col, lit, SessionContext},
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    fn lambda(names: &[&str], body: Expr) -> Expr {
        Expr::Lambda(Lambda::new(
            names.iter().map(|s| s.to_string()).collect(),
            body,
        ))
    }
    fn var(name: &str) -> Expr {
        Expr::LambdaVariable(datafusion::logical_expr::expr::LambdaVariable::new(
            name.into(),
            Some(Field::new(name, DataType::Int64, name != "i").into()),
        ))
    }
    #[test]
    fn sliced_ragged_batches_match_one_parent_at_a_time() -> Result<()> {
        let ctx = SessionContext::new();
        let lists = ListArray::from_iter_primitive::<Int64Type, _, _>((0..202).map(|i| {
            let len = if i == 17 { 257 } else { i % 12 };
            Some(
                (0..len)
                    .map(|j| ((i + j) % 5 != 0).then_some(j as i64))
                    .collect::<Vec<_>>(),
            )
        }));
        // A null parent can still span non-null physical children.
        let (field, offsets, values, _) = lists.into_parts();
        let valid = (0..202).map(|i| i % 11 != 0).collect();
        let lists = ListArray::new(field, offsets, values, Some(valid));
        let b = RecordBatch::try_from_iter([
            ("xs", Arc::new(lists) as ArrayRef),
            (
                "x",
                Arc::new(Int64Array::from_iter_values(0..202)) as ArrayRef,
            ),
            (
                "skip",
                Arc::new(BooleanArray::from_iter(
                    (0..202).map(|i| (i % 13 != 0).then_some(i % 2 == 0)),
                )) as ArrayRef,
            ),
        ])?
        .slice(7, 190);
        let schema = DFSchema::try_from(b.schema())?;
        for seeded in [false, true] {
            let step = lambda(&["s", "v", "i"], var("s") + var("v") * col("x") + var("i"));
            let finish = lambda(&["total"], var("total") - col("x"));
            let evaluate = |safe| {
                let e = call(
                    col("xs"),
                    seeded.then(|| col("x")),
                    step.clone(),
                    Some(finish.clone()),
                    col("skip"),
                    safe,
                );
                let phy = ctx.create_physical_expr(e, &schema)?;
                assert!(phy.evaluate(&b.slice(0, 0))?.into_array(0)?.is_empty());
                phy.evaluate(&b)?.into_array(b.num_rows())
            };
            let actual = evaluate(false)?;
            assert_eq!(actual.as_ref(), evaluate(true)?.as_ref());
            let lists = b.column(0).as_list::<i32>();
            for row in 0..b.num_rows() {
                let x = row as i64 + 7;
                let mut state = seeded.then_some(Some(x));
                if lists.is_null(row) || x % 13 == 0 {
                    state = None;
                } else {
                    for (i, v) in lists
                        .value(row)
                        .as_primitive::<Int64Type>()
                        .iter()
                        .enumerate()
                    {
                        if v.is_none() && x % 2 == 0 {
                            continue;
                        }
                        state = Some(match state {
                            None => v,
                            Some(a) => a.zip(v).map(|(a, v)| a + v * x + i as i64),
                        });
                    }
                }
                assert_eq!(
                    actual.as_primitive::<Int64Type>().iter().nth(row).unwrap(),
                    state.flatten().map(|a| a - x),
                    "row {row}, seeded {seeded}"
                );
            }
        }
        Ok(())
    }

    #[derive(Debug, Hash, PartialEq, Eq)]
    struct Count(&'static str, UdfSignature);
    static STEPS: AtomicUsize = AtomicUsize::new(0);
    static FINISHES: AtomicUsize = AtomicUsize::new(0);
    impl ScalarUDFImpl for Count {
        fn name(&self) -> &str {
            self.0
        }
        fn signature(&self) -> &UdfSignature {
            &self.1
        }
        fn return_type(&self, _: &[DataType]) -> Result<DataType> {
            Ok(DataType::Int64)
        }
        fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
            let count = match self.0 {
                "step" => &STEPS,
                "finish" => &FINISHES,
                "resource" => {
                    return Err(datafusion::common::DataFusionError::ResourcesExhausted(
                        "capacity".into(),
                    ))
                }
                "execution" => return datafusion::common::exec_err!("unmarked failure"),
                "invalid" => {
                    STEPS.fetch_add(args.number_rows, Ordering::SeqCst);
                    return crate::library::error::value_err!("invalid step");
                }
                _ => unreachable!(),
            };
            count.fetch_add(args.number_rows, Ordering::SeqCst);
            Ok(ColumnarValue::Scalar(
                datafusion::common::ScalarValue::Int64(Some(0)),
            ))
        }
    }

    #[test]
    fn volatile_bodies_run_once_per_required_call_and_propagate_failures() -> Result<()> {
        let ctx = SessionContext::new();
        let list = ListArray::from_iter_primitive::<Int64Type, _, _>([
            Some(vec![Some(1), None, Some(3)]),
            None,
            Some(vec![]),
            Some(vec![None, Some(5)]),
        ]);
        let b = RecordBatch::try_from_iter([("xs", Arc::new(list) as ArrayRef)])?;
        let schema = DFSchema::try_from(b.schema())?;
        let count = |name| {
            ScalarUDF::new_from_impl(Count(name, UdfSignature::nullary(Volatility::Volatile)))
                .call(vec![])
        };
        // A sort computes its keys once per live element (including nulls).
        for safe in [false, true] {
            use crate::library::array::{lambda::Operation, sort};
            let body = datafusion::functions::core::expr_fn::named_struct(vec![
                lit("value"),
                var("v"),
                lit("key"),
                count("step"),
            ]);
            let decorated =
                Operation::Transform.call(safe, col("xs"), vec!["v".to_owned()], body, None);
            let order = sort::Options {
                keys: vec![sort::Key::default()],
                payload: Some(sort::Payload {
                    name: "item".into(),
                    nullable: true,
                    ..Default::default()
                }),
                null_flag: false,
            };
            let expr = order.udf()?.call(vec![decorated]);
            let physical = ctx.create_physical_expr(expr, &schema)?;
            assert!(physical.evaluate(&b.slice(0, 0))?.into_array(0)?.is_empty());
            physical.evaluate(&b)?;
            assert_eq!(STEPS.swap(0, Ordering::SeqCst), 5);
        }
        // APPLY shares the lambda runtime. An unused input still runs once
        // per row, and reusing the parameter doesn't evaluate it again.
        for safe in [false, true] {
            for body in [count("finish"), var("v") + var("v") + count("finish")] {
                let applied =
                    crate::library::apply::call(count("step"), lambda(&["v"], body), safe);
                let physical = ctx.create_physical_expr(applied, &schema)?;
                assert!(physical.evaluate(&b.slice(0, 0))?.into_array(0)?.is_empty());
                physical.evaluate(&b)?;
                assert_eq!(STEPS.swap(0, Ordering::SeqCst), b.num_rows());
                assert_eq!(FINISHES.swap(0, Ordering::SeqCst), b.num_rows());
            }
        }
        for name in ["resource", "execution"] {
            let applied = crate::library::apply::call(lit(1i64), lambda(&["v"], count(name)), true);
            assert!(ctx
                .create_physical_expr(applied, &schema)?
                .evaluate(&b)
                .is_err());
        }
        for safe in [true, false] {
            for (seeded, steps, finishes) in [(true, 3, 3), (false, 1, 2)] {
                let expr = call(
                    col("xs"),
                    seeded.then(|| lit(0i64)),
                    lambda(&["s", "x"], count("step")),
                    Some(lambda(&["s"], count("finish"))),
                    lit(true),
                    safe,
                );
                ctx.create_physical_expr(expr, &schema)?.evaluate(&b)?;
                assert_eq!(STEPS.swap(0, Ordering::SeqCst), steps);
                assert_eq!(FINISHES.swap(0, Ordering::SeqCst), finishes);
            }
        }
        // A SAFE value failure ends the parent immediately, even when the
        // finisher would have ignored a null state and returned a constant.
        let expr = call(
            col("xs"),
            Some(lit(0i64)),
            lambda(&["s", "x"], count("invalid")),
            Some(lambda(&["s"], count("finish"))),
            lit(true),
            true,
        );
        let result = ctx
            .create_physical_expr(expr, &schema)?
            .evaluate(&b)?
            .into_array(4)?;
        assert_eq!(result.null_count(), 3);
        assert_eq!(STEPS.swap(0, Ordering::SeqCst), 2);
        assert_eq!(FINISHES.swap(0, Ordering::SeqCst), 1); // seeded empty array
        for (name, message) in [("execution", "unmarked failure"), ("resource", "capacity")] {
            for finish in [true, false] {
                let expr = call(
                    col("xs"),
                    Some(lit(0i64)),
                    lambda(&["s", "x"], if finish { lit(1i64) } else { count(name) }),
                    finish.then(|| lambda(&["s"], count(name))),
                    lit(true),
                    true,
                );
                let error = ctx
                    .create_physical_expr(expr, &schema)?
                    .evaluate(&b)
                    .unwrap_err();
                assert!(error.to_string().contains(message), "{error}");
            }
        }
        Ok(())
    }

    #[test]
    fn repeated_list_state_checks_offsets_before_gathering() {
        let seed = ListArray::from_iter_primitive::<Int64Type, _, _>([Some(vec![Some(1); 32768])]);
        let rows = UInt64Array::from(vec![0; 65536]);
        assert!(matches!(
            gather(&(Arc::new(seed) as ArrayRef), &rows),
            Err(datafusion::common::DataFusionError::ResourcesExhausted(_))
        ));
    }

    #[test]
    fn offset_checks_include_binary_and_nested_lists_across_parts() -> Result<()> {
        use datafusion::arrow::array::{BinaryArray, StructArray};
        let bytes = BinaryArray::from_vec(vec![&[1u8; 32768]]);
        let children = StructArray::from(vec![(
            Arc::new(Field::new("data", DataType::Binary, true)),
            Arc::new(bytes) as ArrayRef,
        )]);
        let nested = Arc::new(ListArray::new(
            Arc::new(Field::new("item", children.data_type().clone(), true)),
            datafusion::arrow::buffer::OffsetBuffer::from_lengths([1]),
            Arc::new(children),
            None,
        )) as ArrayRef;
        let mut sizes = Offsets::default();
        for _ in 0..65535 {
            sizes.add(&nested, 0..1, 0)?;
        }
        assert!(matches!(
            sizes.add(&nested, 0..1, 0),
            Err(datafusion::common::DataFusionError::ResourcesExhausted(_))
        ));
        Ok(())
    }

    #[test]
    fn reject_a_conflicting_fold_registration() -> Result<()> {
        use datafusion::logical_expr::registry::FunctionRegistry;
        let mut state = SessionContext::new().state();
        let conflict = Fold {
            name: "$array_reduce",
            safe: true,
            signature: HigherOrderSignature::variadic_any(Volatility::Immutable),
        };
        state.register_higher_order_function(Arc::new(HigherOrderUDF::new_from_impl(conflict)))?;
        let error = super::super::lambda::register(&mut state).unwrap_err();
        assert!(error
            .to_string()
            .contains("Conflicting registration of $array_reduce"));
        Ok(())
    }

    #[test]
    fn reject_invalid_physical_signatures() {
        let f = udf(false, false, false);
        assert!(f.lambda_parameters(0, &[]).is_err());
        let field = FieldRef::new(Field::new("x", DataType::Int64, true));
        let array = FieldRef::new(Field::new("xs", DataType::List(field.clone()), true));
        let flag = FieldRef::new(Field::new("skip", DataType::Boolean, true));
        assert!(f
            .lambda_parameters(0, &[Value(array.clone()), Value(field), Body(None)])
            .is_err());
        assert!(f
            .return_field_from_args(HigherOrderReturnFieldArgs {
                arg_fields: &[Value(array), Value(flag.clone()), Body(flag)],
                scalar_arguments: &[None, None, None]
            })
            .is_err());
    }
}
