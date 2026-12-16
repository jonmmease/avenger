//! Array functions with an expression evaluated in the scope of each element.
//! DataFusion supplies only the captured columns and asks for the parameters it uses.
use super::kernel::{range, Lists};
use crate::library::error::is_value_error;
use datafusion::{
    arrow::{
        array::{
            new_empty_array, new_null_array, Array, ArrayRef, AsArray, BooleanArray, Int64Array,
            ListArray, UInt32Array, UInt64Array,
        },
        buffer::{NullBuffer, OffsetBuffer},
        compute::{concat, filter, take, take_arrays},
        datatypes::{DataType, Field, FieldRef},
    },
    common::{
        internal_err, plan_datafusion_err, plan_err,
        tree_node::{Transformed, TreeNode, TreeNodeRecursion},
        utils::{
            adjust_offsets_for_slice, list_values, list_values_row_number, remove_list_null_values,
        },
        DataFusionError, Result, ScalarValue,
    },
    logical_expr::{
        expr::{HigherOrderFunction, Lambda, ScalarFunction},
        registry::FunctionRegistry,
        ColumnarValue, Expr, HigherOrderFunctionArgs, HigherOrderReturnFieldArgs,
        HigherOrderSignature, HigherOrderUDF, HigherOrderUDFImpl, LambdaArgument,
        LambdaParametersProgress, ReturnFieldArgs, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl,
        Signature, ValueOrLambda, Volatility,
    },
};
use std::sync::{Arc, LazyLock};
use ValueOrLambda::{Lambda as Body, Value};

#[derive(Debug, Clone, Copy, Hash, PartialEq, Eq)]
pub(crate) enum Operation {
    Transform,
    Filter,
    Includes,
    Find,
    Offset,
    Offsets,
}
use Operation::*;

#[derive(Debug, Hash, PartialEq, Eq)]
struct ArrayLambda {
    op: Operation,
    safe: bool,
    signature: HigherOrderSignature,
}

impl Operation {
    pub(crate) fn has_mode(self) -> bool {
        matches!(self, Find | Offset)
    }
    fn udf(self, safe: bool) -> Arc<HigherOrderUDF> {
        let mut args = vec![Value(()), Body(())];
        if self.has_mode() {
            args.push(Value(()));
        }
        Arc::new(HigherOrderUDF::new_from_impl(ArrayLambda {
            op: self,
            safe,
            signature: HigherOrderSignature::exact(args, Volatility::Immutable),
        }))
    }
    pub(crate) fn call(
        self,
        safe: bool,
        input: Expr,
        params: Vec<String>,
        body: Expr,
        last: Option<bool>,
    ) -> Expr {
        let mut args = vec![input, Expr::Lambda(Lambda::new(params, body))];
        if self.has_mode() {
            args.push(Expr::Literal(ScalarValue::Boolean(last), None));
        }
        Expr::HigherOrderFunction(HigherOrderFunction {
            func: self.udf(safe),
            args,
        })
    }
}

// Logical plans encode higher-order functions by name. Install them in the
// planning session and every fresh SQL session that reads a baked graph.
pub(crate) fn register(state: &mut impl FunctionRegistry) -> Result<()> {
    let arrays = [Transform, Filter, Includes, Find, Offset, Offsets]
        .into_iter()
        .flat_map(|op| [op.udf(false), op.udf(true)]);
    for udf in arrays
        .chain(super::fold::functions())
        .chain([false, true].map(crate::library::apply::udf))
    {
        if let Ok(found) = state.higher_order_function(udf.name()) {
            if found != udf {
                return plan_err!("Conflicting registration of {}", udf.name());
            }
        } else {
            state.register_higher_order_function(udf)?;
        }
    }
    Ok(())
}

impl ArrayLambda {
    fn fields<'a, T>(
        &self,
        fields: &'a [ValueOrLambda<FieldRef, T>],
    ) -> Result<(&'a FieldRef, &'a T)> {
        match fields {
            [Value(input), Body(body)] if !self.op.has_mode() => Ok((input, body)),
            [Value(input), Body(body), Value(mode)]
                if self.op.has_mode() && mode.data_type() == &DataType::Boolean =>
            {
                Ok((input, body))
            }
            _ => plan_err!("Invalid arguments for {}", self.name()),
        }
    }
}

impl HigherOrderUDFImpl for ArrayLambda {
    fn name(&self) -> &str {
        match (self.op, self.safe) {
            (Transform, false) => "$array_transform",
            (Transform, true) => "$safe_array_transform",
            (Filter, false) => "$array_filter",
            (Filter, true) => "$safe_array_filter",
            (Includes, false) => "$array_includes_if",
            (Includes, true) => "$safe_array_includes_if",
            (Find, false) => "$array_find_if",
            (Find, true) => "$safe_array_find_if",
            (Offset, false) => "$array_offset_if",
            (Offset, true) => "$safe_array_offset_if",
            (Offsets, false) => "$array_offsets_if",
            (Offsets, true) => "$safe_array_offsets_if",
        }
    }
    fn signature(&self) -> &HigherOrderSignature {
        &self.signature
    }
    // The default expands scalar lists to every parent before we can check
    // their size or stop a search. Only flat evaluation needs hidden children
    // of null parents removed. The other paths skip those parents directly.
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
        let [array, body, mode @ ..] = args else {
            return None;
        };
        let mut inputs = vec![array];
        inputs.extend(mode);
        Some((inputs, vec![body]))
    }
    fn coerce_value_types(&self, types: &[DataType]) -> Result<Vec<DataType>> {
        Ok(types.to_vec())
    }
    fn lambda_parameters(
        &self,
        _: usize,
        fields: &[ValueOrLambda<FieldRef, Option<FieldRef>>],
    ) -> Result<LambdaParametersProgress> {
        let (input, _) = self.fields(fields)?;
        let DataType::List(child) = input.data_type() else {
            return plan_err!("Expected a list");
        };
        let mut params = vec![child.clone()];
        if matches!(self.op, Transform | Filter) {
            params.push(Arc::new(Field::new("index", DataType::Int64, false)));
        }
        Ok(LambdaParametersProgress::Complete(vec![params]))
    }
    fn return_field_from_args(&self, args: HigherOrderReturnFieldArgs) -> Result<FieldRef> {
        let (input, body) = self.fields(args.arg_fields)?;
        if self.op.has_mode()
            && !matches!(
                args.scalar_arguments.get(2),
                Some(Some(ScalarValue::Boolean(_)))
            )
        {
            return plan_err!("Expected a literal find mode for {}", self.name());
        }
        let DataType::List(child) = input.data_type() else {
            return plan_err!("Expected a list");
        };
        if self.op != Transform && body.data_type() != &DataType::Boolean {
            return plan_err!("Expected a BOOL predicate");
        }
        let ty = match self.op {
            Transform => {
                if crate::library::Ty::of_arrow(body.data_type()).is_none() {
                    return plan_err!("Unsupported array lambda result type");
                }
                if super::element_field(body.data_type()).is_some() {
                    return plan_err!("An array cannot contain arrays");
                }
                DataType::List(Arc::new(
                    body.as_ref().clone().with_name("item").with_nullable(true),
                ))
            }
            Filter => input.data_type().clone(),
            Includes => DataType::Boolean,
            Find => {
                return Ok(Arc::new(
                    child.as_ref().clone().with_name("").with_nullable(true),
                ))
            }
            Offset => DataType::Int64,
            Offsets => crate::library::Ty::Array(Box::new(crate::library::Ty::Int64)).arrow(),
        };
        Ok(Arc::new(Field::new(
            "",
            ty,
            self.op.has_mode() || self.safe || input.is_nullable(),
        )))
    }
    fn invoke_with_args(&self, args: HigherOrderFunctionArgs) -> Result<ColumnarValue> {
        let (input, body, last) = match args.args.as_slice() {
            [Value(input), Body(body)] if !self.op.has_mode() => (input, body, Some(false)),
            [Value(input), Body(body), Value(ColumnarValue::Scalar(ScalarValue::Boolean(last)))]
                if self.op.has_mode() =>
            {
                (input, body, *last)
            }
            _ => return internal_err!("Invalid arguments for {}", self.name()),
        };
        let n = args.number_rows;
        if n == 0 {
            return Ok(ColumnarValue::Array(new_empty_array(args.return_type())));
        }
        let (a, scalar) = match input {
            ColumnarValue::Scalar(ScalarValue::List(list)) => (list.as_ref(), true),
            ColumnarValue::Array(array) => {
                let Some(list) = array.as_list_opt::<i32>() else {
                    return internal_err!("Expected a List array");
                };
                (list, false)
            }
            _ => return internal_err!("Expected a List scalar"),
        };
        if a.len() != if scalar { 1 } else { n } {
            return internal_err!("Wrong number of array rows");
        }
        if last.is_none() || (scalar && a.is_null(0)) {
            return Ok(ColumnarValue::Array(new_null_array(args.return_type(), n)));
        }
        let batch = Batch { a, body, n, scalar };
        let out: ArrayRef = match (self.op, args.return_type()) {
            (Includes, DataType::Boolean) => Arc::new(batch.includes(self.safe)?),
            (Transform | Filter, DataType::List(field)) => {
                Arc::new(batch.map(field, self.op == Filter, self.safe)?)
            }
            (Find | Offset | Offsets, ty) => {
                // A search observes errors even after a hit. Evaluate the full
                // predicate as a transform before selecting any positions.
                let field = Arc::new(Field::new("item", DataType::Boolean, true));
                let masks = batch.map(&field, false, self.safe)?;
                batch.search(&masks, self.op, last == Some(true), ty)?
            }
            _ => return internal_err!("Invalid array lambda return type"),
        };
        Ok(ColumnarValue::Array(out))
    }
}

fn predicate(values: &ArrayRef) -> Result<&BooleanArray> {
    values
        .as_boolean_opt()
        .ok_or_else(|| plan_datafusion_err!("Expected a BOOL predicate"))
}

// Ordinary filter and transform evaluate every live child in one batch.
fn flat(a: &ListArray, body: &LambdaArgument, field: &FieldRef, keep: bool) -> Result<ListArray> {
    let cleaned;
    let a = if a.null_count() > 0 {
        cleaned = remove_list_null_values(&(Arc::new(a.clone()) as ArrayRef))?;
        cleaned.as_list::<i32>()
    } else {
        a
    };
    let xs = list_values(a)?;
    let mut offsets = adjust_offsets_for_slice(a);
    let values = if xs.is_empty() {
        new_empty_array(field.data_type())
    } else {
        let result = body
            .evaluate(
                &[&|| Ok(xs.clone()), &|| {
                    Ok(Arc::new(Int64Array::from_iter_values(
                        a.value_offsets()
                            .windows(2)
                            .flat_map(|w| 0..i64::from(w[1] - w[0])),
                    )))
                }],
                |cs| Ok(take_arrays(cs, &list_values_row_number(a)?, None)?),
            )?
            .into_array(xs.len())?;
        if result.len() != xs.len() {
            return internal_err!("Incorrect lambda result length");
        }
        if keep {
            let mask = predicate(&result)?;
            offsets = OffsetBuffer::from_lengths(offsets.windows(2).map(|w| {
                let slice = mask.slice(w[0] as usize, (w[1] - w[0]) as usize);
                slice.true_count()
            }));
            filter(&xs, mask)?
        } else {
            result
        }
    };
    Ok(ListArray::try_new(
        field.clone(),
        offsets,
        values,
        a.nulls().cloned(),
    )?)
}

struct Batch<'a> {
    a: &'a ListArray,
    body: &'a LambdaArgument,
    n: usize,
    scalar: bool,
}
impl Batch<'_> {
    fn slot(&self, row: usize) -> usize {
        if self.scalar {
            0
        } else {
            row
        }
    }
    fn check_size(&self) -> Result<()> {
        if self.scalar && self.a.value_length(0) as usize > i32::MAX as usize / self.n {
            return Err(DataFusionError::ResourcesExhausted(
                "Too many array elements".into(),
            ));
        }
        Ok(())
    }
    fn map(&self, field: &FieldRef, keep: bool, safe: bool) -> Result<ListArray> {
        self.check_size()?;
        if safe {
            self.isolated(field, keep)
        } else if self.scalar && self.n > 1 {
            let expanded = take(self.a, &UInt32Array::from(vec![0; self.n]), None)?;
            flat(expanded.as_list::<i32>(), self.body, field, keep)
        } else {
            flat(self.a, self.body, field, keep)
        }
    }

    fn search(
        &self,
        masks: &ListArray,
        op: Operation,
        last: bool,
        ty: &DataType,
    ) -> Result<ArrayRef> {
        let mask = predicate(masks.values())?;
        let hits = |row: usize| {
            range(masks, row)
                .enumerate()
                .filter_map(|(i, j)| (mask.is_valid(j) && mask.value(j)).then_some(i as u32))
        };
        if op == Offsets {
            let mut lists = Lists::new(self.n);
            for row in 0..self.n {
                if masks.is_null(row) {
                    lists.null();
                } else {
                    lists.extend(hits(row))?;
                }
            }
            return lists.finish(ty, None);
        }

        let positions = (0..self.n).map(|row| {
            if masks.is_null(row) {
                return None;
            }
            let mut matches = hits(row);
            if last {
                matches.next_back()
            } else {
                matches.next()
            }
        });
        if op == Offset {
            return Ok(Arc::new(Int64Array::from_iter(
                positions.map(|p| p.map(i64::from)),
            )));
        }
        let indices = UInt32Array::from_iter(
            positions
                .enumerate()
                .map(|(row, pos)| pos.map(|p| self.a.value_offsets()[self.slot(row)] as u32 + p)),
        );
        Ok(take(self.a.values(), &indices, None)?)
    }

    // A safe call evaluates each parent only once. Catch errors at the body
    // boundary, never while building its arguments or assembling its output.
    fn one(&self, row: usize, start: usize, len: usize, safe: bool) -> Result<Option<ArrayRef>> {
        let value = match self.body.evaluate(
            &[&|| Ok(self.a.values().slice(start, len)), &|| {
                Ok(Arc::new(Int64Array::from_iter_values(0..len as i64)))
            }],
            |cs| {
                Ok(take_arrays(
                    cs,
                    &UInt64Array::from(vec![row as u64; len]),
                    None,
                )?)
            },
        ) {
            Ok(value) => value,
            Err(error) if safe && is_value_error(&error) => return Ok(None),
            Err(error) => return Err(error),
        };
        let result = value.into_array(len)?;
        if result.len() != len {
            return internal_err!("Incorrect lambda result length");
        }
        Ok(Some(result))
    }
    fn isolated(&self, field: &FieldRef, keep: bool) -> Result<ListArray> {
        let mut valid = Vec::with_capacity(self.n);
        let mut lengths = Vec::with_capacity(self.n);
        let mut parts = Vec::new();
        let mut indices = Vec::new();
        for row in 0..self.n {
            let slot = self.slot(row);
            let r = range(self.a, slot);
            let mut ok = self.a.is_valid(slot);
            let mut length = 0;
            if ok && !r.is_empty() {
                match self.one(row, r.start, r.len(), true)? {
                    None => ok = false,
                    Some(values) if keep => {
                        let before = indices.len();
                        indices.extend(
                            r.zip(predicate(&values)?)
                                .filter_map(|(i, b)| (b == Some(true)).then_some(i as u32)),
                        );
                        length = indices.len() - before;
                    }
                    Some(values) => {
                        length = values.len();
                        parts.push(values);
                    }
                }
            }
            valid.push(ok);
            lengths.push(length);
        }
        let values = if keep {
            take(self.a.values(), &UInt32Array::from(indices), None)?
        } else if parts.is_empty() {
            new_empty_array(field.data_type())
        } else {
            concat(&parts.iter().map(|p| p.as_ref()).collect::<Vec<_>>())?
        };
        Ok(ListArray::try_new(
            field.clone(),
            OffsetBuffer::from_lengths(lengths),
            values,
            Some(NullBuffer::from(valid)),
        )?)
    }
    fn includes(&self, safe: bool) -> Result<BooleanArray> {
        let mut flags: Vec<_> = (0..self.n)
            .map(|row| self.a.is_valid(self.slot(row)).then_some(false))
            .collect();
        if safe || self.n == 1 {
            for (row, flag) in flags.iter_mut().enumerate() {
                if flag.is_none() {
                    continue;
                }
                for i in range(self.a, self.slot(row)) {
                    let Some(value) = self.one(row, i, 1, safe)? else {
                        *flag = None;
                        break;
                    };
                    if predicate(&value)?.iter().next() == Some(Some(true)) {
                        *flag = Some(true);
                        break;
                    }
                }
            }
        } else {
            // Visit one position across all still-searching rows. Evaluating any
            // element past a match could spuriously raise an error.
            let mut active: Vec<_> = (0..self.n)
                .filter(|&j| flags[j].is_some() && self.a.value_length(self.slot(j)) > 0)
                .collect();
            let mut k = 0;
            while !active.is_empty() {
                let values = self
                    .body
                    .evaluate(
                        &[&|| {
                            Ok(take(
                                self.a.values(),
                                &UInt32Array::from_iter_values(
                                    active.iter().map(|&j| {
                                        (self.a.value_offsets()[self.slot(j)] + k) as u32
                                    }),
                                ),
                                None,
                            )?)
                        }],
                        |cs| {
                            Ok(take_arrays(
                                cs,
                                &UInt64Array::from_iter_values(active.iter().map(|&j| j as u64)),
                                None,
                            )?)
                        },
                    )?
                    .into_array(active.len())?;
                if values.len() != active.len() {
                    return internal_err!("Incorrect predicate length");
                }
                for (&row, hit) in active.iter().zip(predicate(&values)?) {
                    if hit == Some(true) {
                        flags[row] = Some(true);
                    }
                }
                k += 1;
                active
                    .retain(|&j| flags[j] == Some(false) && self.a.value_length(self.slot(j)) > k);
            }
        }
        Ok(BooleanArray::from(flags))
    }
}

// Conditional arguments alone do not stop the optimizer from evaluating a
// constant cast before the lambda. Tie its input to this invocation. The
// element is never interpreted, including when it is null.
#[derive(Debug, Hash, PartialEq, Eq)]
struct Dependent(Signature);
pub(crate) static DEPENDENT: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
    Arc::new(ScalarUDF::new_from_impl(Dependent(Signature::any(
        2,
        Volatility::Immutable,
    ))))
});
impl ScalarUDFImpl for Dependent {
    fn name(&self) -> &str {
        "$lambda_dependent"
    }
    fn signature(&self) -> &Signature {
        &self.0
    }
    fn return_type(&self, types: &[DataType]) -> Result<DataType> {
        let [value, _] = types else {
            return plan_err!("Expected a cast input and an element");
        };
        Ok(value.clone())
    }
    fn return_field_from_args(&self, args: ReturnFieldArgs) -> Result<FieldRef> {
        let [value, _] = args.arg_fields else {
            return plan_err!("Expected a cast input and an element");
        };
        Ok(value.clone())
    }
    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let [value, _] = args.args.as_slice() else {
            return internal_err!("Expected a cast input and an element");
        };
        if args.number_rows == 0 {
            Ok(ColumnarValue::Array(new_empty_array(
                args.return_field.data_type(),
            )))
        } else {
            Ok(value.clone())
        }
    }
}

pub(crate) fn defer_casts(body: Expr, params: &[String], element: Expr) -> Result<Expr> {
    Ok(body
        .transform_down_up(
            |expr| {
                // Nested SQL lambdas already protect their own bodies. A WITH
                // expression also uses a lambda, but belongs to this invocation.
                if let Expr::HigherOrderFunction(mut f) = expr {
                    let inner = f.func.inner().as_ref() as &dyn std::any::Any;
                    if inner.is::<ArrayLambda>() || inner.is::<super::fold::Fold>() || inner.is::<crate::library::apply::Apply>() {
                        for input in &mut f.args {
                            if !matches!(input, Expr::Lambda(_)) {
                                *input = defer_casts(
                                    std::mem::take(input), params, element.clone(),
                                )?;
                            }
                        }
                        return Ok(Transformed::new(
                            Expr::HigherOrderFunction(f),
                            true,
                            TreeNodeRecursion::Jump,
                        ));
                    }
                    return Ok(Transformed::no(Expr::HigherOrderFunction(f)));
                }
                Ok(Transformed::no(expr))
            },
            |expr| {
                if let Expr::Cast(mut cast) = expr {
                    // A composite operand may simplify to a constant even when
                    // one of its branches mentions a parameter.
                    if !matches!(cast.expr.as_ref(), Expr::LambdaVariable(v) if params.contains(&v.name)) {
                        cast.expr = Box::new(Expr::ScalarFunction(ScalarFunction::new_udf(
                            DEPENDENT.clone(),
                            vec![*cast.expr, element.clone()],
                        )));
                        return Ok(Transformed::yes(Expr::Cast(cast)));
                    }
                    return Ok(Transformed::no(Expr::Cast(cast)));
                }
                Ok(Transformed::no(expr))
            },
        )?
        .data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use datafusion::{
        arrow::{array::RecordBatch, datatypes::Int64Type},
        common::DFSchema,
        logical_expr::{expr::LambdaVariable, ScalarUDF},
        prelude::{col, lit, SessionContext},
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNT: AtomicUsize = AtomicUsize::new(0);
    #[derive(Debug, Hash, PartialEq, Eq)]
    struct Counter(Signature);
    impl ScalarUDFImpl for Counter {
        fn name(&self) -> &str {
            "count_visits"
        }
        fn signature(&self) -> &Signature {
            &self.0
        }
        fn return_type(&self, _: &[DataType]) -> Result<DataType> {
            Ok(DataType::Int64)
        }
        fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
            let n = args.number_rows;
            COUNT.fetch_add(n, Ordering::SeqCst);
            Ok(ColumnarValue::Array(Arc::new(Int64Array::from(vec![0; n]))))
        }
    }

    fn variable(name: &str) -> Expr {
        Expr::LambdaVariable(LambdaVariable::new(
            name.into(),
            Some(Arc::new(Field::new(name, DataType::Int64, true))),
        ))
    }

    #[test]
    fn visits_only_live_elements() -> Result<()> {
        let ctx = SessionContext::new();
        let a = ListArray::from_iter_primitive::<Int64Type, _, _>([
            Some(vec![Some(1), Some(2), Some(3)]),
            None,
            Some(vec![]),
            Some(vec![None, Some(1)]),
        ]);
        let batch = RecordBatch::try_from_iter([("a", Arc::new(a) as ArrayRef)])?;
        let schema = DFSchema::try_from(batch.schema())?;
        let counter = ScalarUDF::new_from_impl(Counter(Signature::nullary(Volatility::Volatile)));
        for safe in [false, true] {
            for (op, last, count) in [
                (Transform, Some(false), 5),
                (Filter, Some(false), 5),
                (Includes, Some(false), 3),
                (Find, Some(false), 5),
                (Find, Some(true), 5),
                (Offset, Some(false), 5),
                (Offset, Some(true), 5),
                (Offsets, Some(false), 5),
                (Find, None, 0),
                (Offset, None, 0),
            ] {
                let tick = counter.call(vec![]);
                let body = if op == Transform {
                    tick
                } else {
                    (variable("x") + tick).eq(lit(1i64))
                };
                let expr = op.call(safe, col("a"), vec!["x".into()], body, last);
                let physical = ctx.create_physical_expr(expr, &schema)?;
                COUNT.store(0, Ordering::SeqCst);
                let result = physical.evaluate(&batch)?.into_array(4)?;
                assert_eq!(COUNT.load(Ordering::SeqCst), count);
                assert!(result.is_null(1));
                if last.is_none() {
                    assert_eq!(result.null_count(), batch.num_rows());
                }
                if matches!(op, Filter | Transform | Offsets) {
                    let expected = if op == Transform {
                        [0, 3, 3, 3, 5]
                    } else {
                        [0, 1, 1, 1, 2]
                    };
                    assert_eq!(result.as_list::<i32>().value_offsets(), expected);
                }
                assert!(physical
                    .evaluate(&batch.slice(0, 0))?
                    .into_array(0)?
                    .is_empty());
                assert_eq!(COUNT.load(Ordering::SeqCst), count);
            }
        }
        Ok(())
    }

    #[test]
    fn check_scalar_size_before_broadcast() -> Result<()> {
        assert!(!Transform.udf(false).clear_null_values());
        let a = ListArray::from_iter_primitive::<Int64Type, _, _>([Some(vec![Some(1); 32768])]);
        let batch = RecordBatch::try_from_iter([(
            "n",
            Arc::new(Int64Array::from(vec![0; 65536])) as ArrayRef,
        )])?;
        let schema = DFSchema::try_from(batch.schema())?;
        let ctx = SessionContext::new();
        let input = lit(ScalarValue::List(Arc::new(a)));
        let expr = Transform.call(
            false,
            input.clone(),
            vec!["x".into()],
            variable("x") + col("n"),
            Some(false),
        );
        let physical = ctx.create_physical_expr(expr, &schema)?;
        assert!(matches!(
            physical.evaluate(&batch),
            Err(DataFusionError::ResourcesExhausted(_))
        ));
        // Includes only needs the first element even though the repeated list
        // would exceed Arrow's offset limit.
        assert!(!Includes.udf(false).clear_null_values());
        let expr = Includes.call(
            false,
            input,
            vec!["x".into()],
            variable("x").gt(col("n")),
            Some(false),
        );
        let result = ctx
            .create_physical_expr(expr, &schema)?
            .evaluate(&batch)?
            .into_array(batch.num_rows())?;
        assert_eq!(result.as_boolean().true_count(), batch.num_rows());
        Ok(())
    }

    #[test]
    fn signature_rejects_malformed_arguments() {
        let f = Filter.udf(true);
        assert!(f.lambda_parameters(0, &[]).is_err());
        let int = Arc::new(Field::new("x", DataType::Int64, true));
        let list = Arc::new(Field::new("items", DataType::List(int.clone()), true));
        let find = Find.udf(false);
        assert!(find
            .lambda_parameters(0, &[Value(list.clone()), Body(None)])
            .is_err());
        assert!(find
            .lambda_parameters(0, &[Value(list.clone()), Body(None), Value(int.clone())])
            .is_err());
        let flag = Arc::new(Field::new("flag", DataType::Boolean, true));
        assert!(find
            .return_field_from_args(HigherOrderReturnFieldArgs {
                arg_fields: &[Value(list.clone()), Body(flag.clone()), Value(flag)],
                scalar_arguments: &[None, None, None]
            })
            .is_err());
        assert!(f
            .return_field_from_args(HigherOrderReturnFieldArgs {
                arg_fields: &[Value(list), Body(int)],
                scalar_arguments: &[None, None]
            })
            .is_err());
    }
}
