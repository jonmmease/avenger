//! Evaluate a scalar expression once and reuse its value.
use datafusion::{
    arrow::datatypes::{DataType, Field},
    functions_nested::expr_fn::make_array,
    logical_expr::Expr,
};

pub(super) fn variable(id: &str, ty: DataType) -> Expr {
    use datafusion::logical_expr::expr::LambdaVariable;
    Expr::LambdaVariable(LambdaVariable::new(
        id.to_owned(),
        Some(Field::new(id, ty, true).into()),
    ))
}

pub(super) fn bind(id: String, value: Expr, body: Expr) -> Expr {
    use datafusion::{
        functions_nested::expr_fn::{array_element, array_transform},
        logical_expr::{expr::Lambda, lit},
    };
    array_element(
        array_transform(
            make_array(vec![value]),
            Expr::Lambda(Lambda::new(vec![id], body)),
        ),
        lit(1i64),
    )
}
