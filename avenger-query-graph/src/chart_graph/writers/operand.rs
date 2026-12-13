//! Evaluate a one-row projection without scheduling a query for each bound.
//! Keep the logical plan for baking, subqueries and expressions that need a session.
use super::*;
use datafusion::{common::DFSchema, physical_expr::PhysicalExpr};

type Params = HashMap<String, ScalarAndMetadata>;
type Sample = (Vec<ScalarValue>, ScalarValue);

pub(super) enum Operand {
    Literal(ScalarValue),
    Parameter(String, DataType),
    Expression {
        expr: Arc<dyn PhysicalExpr>,
        schema: SchemaRef,
        last: Mutex<Option<Sample>>,
    },
}

impl Operand {
    pub(super) fn prepare(graph: &QueryGraph, params: &Params) -> Option<Self> {
        let LogicalPlan::Projection(p) = &graph.inner.plans[0] else {
            return None;
        };
        if !matches!(p.input.as_ref(), LogicalPlan::EmptyRelation(e) if e.produce_one_row) {
            return None;
        }
        let [only] = p.expr.as_slice() else {
            return None;
        };
        let mut expr = only;
        while let Expr::Alias(a) = expr {
            expr = &a.expr;
        }
        match expr {
            Expr::Literal(v, _) => return Some(Self::Literal(v.clone())),
            Expr::Placeholder(param) => {
                return Some(Self::Parameter(
                    param.id.strip_prefix('$')?.into(),
                    p.schema.field(0).data_type().clone(),
                ))
            }
            _ => {}
        }

        let mut fields = BTreeMap::new();
        let expr = expr
            .clone()
            .transform(|e| {
                match &e {
                    Expr::Placeholder(p) => {
                        let Some(name) = p.id.strip_prefix('$') else {
                            return plan_err!("invalid parameter");
                        };
                        let Some(param) = params.get(name) else {
                            return plan_err!("unbound parameter");
                        };
                        fields
                            .entry(name.to_owned())
                            .or_insert_with(|| Field::new(name, param.value.data_type(), true));
                        return Ok(Transformed::yes(Expr::Column(Column::new_unqualified(
                            name,
                        ))));
                    }
                    Expr::Literal(..)
                    | Expr::BinaryExpr(_)
                    | Expr::Cast(_)
                    | Expr::TryCast(_)
                    | Expr::Negative(_)
                    | Expr::Not(_)
                    | Expr::InList(_)
                    | Expr::Between(_)
                    | Expr::Case(_)
                    | Expr::IsTrue(_)
                    | Expr::IsFalse(_)
                    | Expr::IsUnknown(_)
                    | Expr::IsNotTrue(_)
                    | Expr::IsNotFalse(_)
                    | Expr::IsNotUnknown(_)
                    | Expr::IsNull(_)
                    | Expr::IsNotNull(_) => {}
                    Expr::ScalarFunction(f)
                        if f.func.signature().volatility == Volatility::Immutable => {}
                    _ => return plan_err!("requires graph execution"),
                }
                Ok(Transformed::no(e))
            })
            .data()
            .ok()?;
        let schema = Arc::new(Schema::new(fields.into_values().collect::<Vec<_>>()));
        let df = DFSchema::try_from(schema.clone()).ok()?;
        let expr = graph.inner.state.create_physical_expr(expr, &df).ok()?;
        if expr.data_type(&schema).ok()? != *p.schema.field(0).data_type() {
            return None;
        }
        #[cfg(test)]
        crate::brush_trace::count(|c| c.expressions += 1);
        Some(Self::Expression {
            expr,
            schema,
            last: Mutex::default(),
        })
    }

    pub(super) fn evaluate(&self, params: &Params) -> Result<Option<ScalarValue>> {
        match self {
            Self::Literal(v) => Ok(Some(v.clone())),
            Self::Parameter(id, ty) => Ok(params
                .get(id)
                .filter(|p| p.value.data_type() == *ty)
                .map(|p| p.value.clone())),
            Self::Expression { expr, schema, last } => {
                let mut inputs = Vec::with_capacity(schema.fields().len());
                for field in schema.fields() {
                    let Some(param) = params.get(field.name()) else {
                        return Ok(None);
                    };
                    let value = &param.value;
                    if value.data_type() != *field.data_type() {
                        return Ok(None);
                    }
                    inputs.push(value.clone());
                }
                let mut last = last.lock().unwrap();
                if let Some((old, value)) = &*last {
                    if old == &inputs {
                        return Ok(Some(value.clone()));
                    }
                }
                let row = RecordBatch::try_new_with_options(
                    schema.clone(),
                    inputs
                        .iter()
                        .map(ScalarValue::to_array)
                        .collect::<Result<_>>()?,
                    &datafusion::arrow::record_batch::RecordBatchOptions::new()
                        .with_row_count(Some(1)),
                )?;
                #[cfg(test)]
                crate::brush_trace::count(|c| c.evaluations += 1);
                let value = match expr.evaluate(&row)? {
                    ColumnarValue::Scalar(s) => s,
                    ColumnarValue::Array(a) => ScalarValue::try_from_array(&a, 0)?,
                };
                *last = Some((inputs, value.clone()));
                Ok(Some(value))
            }
        }
    }
}
