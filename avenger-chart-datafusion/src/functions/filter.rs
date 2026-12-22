//! Row-predicate checks shared by mark binding and query-graph preparation.

use arrow::datatypes::DataType;
use datafusion_common::{tree_node::TreeNode, DFSchema};
use datafusion_expr::{Expr, ExprSchemable, Operator};

/// Whether a row predicate can run without first folding guards on fallible expressions.
pub fn simple_filter(expr: &Expr, schema: &DFSchema) -> bool {
    // The analyzer inserts casts even for ordinary comparisons of integer
    // columns with FLOAT64 variables and UTF-8 columns with STRING variables.
    // Only admit conversions that succeed for every input of the source type.
    let unsafe_part = expr.exists(|part| {
        let allowed = match part {
            Expr::Column(_)
            | Expr::Literal(_, _)
            | Expr::Placeholder(_)
            | Expr::Not(_)
            | Expr::IsNull(_)
            | Expr::IsNotNull(_) => true,
            Expr::BinaryExpr(binary) => matches!(
                binary.op,
                Operator::And
                    | Operator::Or
                    | Operator::Eq
                    | Operator::NotEq
                    | Operator::Lt
                    | Operator::LtEq
                    | Operator::Gt
                    | Operator::GtEq
                    | Operator::IsDistinctFrom
                    | Operator::IsNotDistinctFrom
            ),
            Expr::Cast(cast) => matches!(
                (cast.expr.get_type(schema)?, cast.field.data_type()),
                (DataType::Utf8, DataType::Utf8View)
                    | (
                        DataType::Int8 | DataType::Int16 | DataType::Int32,
                        DataType::Int64
                    )
                    | (
                        DataType::Int8
                            | DataType::Int16
                            | DataType::Int32
                            | DataType::Int64
                            | DataType::Float32,
                        DataType::Float64
                    )
            ),
            Expr::ScalarFunction(f) if f.func == datafusion::functions::core::get_field() => {
                matches!(f.args.as_slice(), [base, Expr::Literal(key, _)]
                    if matches!(base.get_type(schema)?, DataType::Struct(fields)
                        if key.try_as_str().flatten().is_some_and(|name| fields.find(name).is_some())))
            }
            _ => false,
        };
        Ok(!allowed)
    });
    matches!(unsafe_part, Ok(false))
}
