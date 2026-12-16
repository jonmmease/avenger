//! APPLY evaluates its input eagerly and binds it once, including nulls.
use super::{
    array::{
        contains_chart,
        fold::{checked, Results},
    },
    error::is_value_error,
    Accept, Arity, Form, FormArg, Function, Mapping, Signature, Ty,
};
use datafusion::{
    arrow::{
        array::new_empty_array,
        datatypes::{DataType, FieldRef},
    },
    common::{internal_err, plan_err, Result},
    logical_expr::{
        expr::HigherOrderFunction, ColumnarValue, Expr, HigherOrderFunctionArgs,
        HigherOrderReturnFieldArgs, HigherOrderSignature, HigherOrderUDF, HigherOrderUDFImpl,
        LambdaParametersProgress, ValueOrLambda, Volatility,
    },
};
use std::sync::Arc;
use ValueOrLambda::{Lambda, Value};

pub(super) fn function() -> Function {
    let mut f = Function::scalar("APPLY", "Applies a lambda to one value.")
        .description("The input is evaluated once, even when the lambda ignores it. A typed NULL is passed to the lambda. The result can have a different type. Both arguments are positional.")
        .param("value", "The input expression.")
        .param("transform", "A scalar expression written as `x -> result`. The body can read surrounding values but cannot contain a subquery, aggregate or window function.")
        .note("`SAFE.APPLY` returns NULL for a value error in the body. Input errors still propagate.")
        .safe()
        .example("APPLY(3, x -> x * x + x)", "12")
        .example("[1, 2, 3].ARRAY_SUM().APPLY(total -> total * total)", "36");
    let input = Ty::Var("T1".into());
    let result = Ty::Var("T2".into());
    let required = |name: &str, accept| FormArg {
        param: name.into(),
        accept,
        arity: Arity::Required,
        named_only: false,
        writes: false,
    };
    f.forms.push(Form {
        signature: Signature {
            args: vec![
                required("value", Accept::Value(input.clone())),
                required(
                    "transform",
                    Accept::Lambda {
                        params: vec![input],
                        result: result.clone(),
                    },
                ),
            ],
            vars: vec![("T1".into(), vec![]), ("T2".into(), vec![])],
            result,
        },
        mapping: Mapping::Apply,
    });
    f
}

#[derive(Debug, PartialEq, Eq, Hash)]
pub(super) struct Apply {
    safe: bool,
    signature: HigherOrderSignature,
}

pub(super) fn udf(safe: bool) -> Arc<HigherOrderUDF> {
    Arc::new(HigherOrderUDF::new_from_impl(Apply {
        safe,
        signature: HigherOrderSignature::exact(vec![Value(()), Lambda(())], Volatility::Immutable),
    }))
}

// Folding a constant input can make its field non-nullable after analysis.
// Both the stored lambda variable and physical planner need the same field.
pub(crate) fn parameter(input: &FieldRef) -> FieldRef {
    Arc::new(input.as_ref().clone().with_nullable(true))
}

pub(crate) fn call(input: Expr, lambda: Expr, safe: bool) -> Expr {
    Expr::HigherOrderFunction(HigherOrderFunction {
        func: udf(safe),
        args: vec![input, lambda],
    })
}

impl HigherOrderUDFImpl for Apply {
    fn name(&self) -> &str {
        if self.safe {
            "$safe_apply"
        } else {
            "$apply"
        }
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
        // Keep body expressions inside the error boundary during optimization.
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
        let [Value(input), Lambda(_)] = fields else {
            return plan_err!("APPLY expects a value and a lambda");
        };
        if contains_chart(input) || Ty::of_arrow(input.data_type()).is_none() {
            return plan_err!("Unsupported APPLY input type");
        }
        Ok(LambdaParametersProgress::Complete(vec![vec![parameter(
            input,
        )]]))
    }
    fn return_field_from_args(&self, args: HigherOrderReturnFieldArgs) -> Result<FieldRef> {
        let [Value(_), Lambda(out)] = args.arg_fields else {
            return plan_err!("APPLY expects a value and a lambda");
        };
        if contains_chart(out) || Ty::of_arrow(out.data_type()).is_none() {
            return plan_err!("Unsupported APPLY result type");
        }
        Ok(Arc::new(
            out.as_ref()
                .clone()
                .with_name("")
                .with_nullable(self.safe || out.is_nullable()),
        ))
    }
    fn invoke_with_args(&self, args: HigherOrderFunctionArgs) -> Result<ColumnarValue> {
        let [Value(input), Lambda(body)] = args.args.as_slice() else {
            return internal_err!("APPLY expects a value and a lambda");
        };
        let n = args.number_rows;
        let out = args.return_type();
        if n == 0 {
            return Ok(ColumnarValue::Array(new_empty_array(out)));
        }
        let values = checked(input.clone(), n, &input.data_type())?;
        if !self.safe {
            let result =
                body.evaluate(&[&|| Ok(values.clone())], |captures| Ok(captures.to_vec()))?;
            return Ok(ColumnarValue::Array(checked(result, n, out)?));
        }
        // Never retry a batch. A volatile expression in a successful row
        // must not run twice because another row failed.
        let mut results = Results::new(n, out);
        for row in 0..n {
            let value = body.evaluate(&[&|| Ok(values.slice(row, 1))], |captures| {
                Ok(captures.iter().map(|c| c.slice(row, 1)).collect())
            });
            match value {
                Ok(v) => results.add(checked(v, 1, out)?, std::iter::once(row))?,
                Err(e) if is_value_error(&e) => (),
                Err(e) => return Err(e),
            }
        }
        Ok(ColumnarValue::Array(results.finish()?))
    }
}
