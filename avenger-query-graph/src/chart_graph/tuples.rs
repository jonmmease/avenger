//! Execute the shared RHS of a scheduled tuple SET once. The per-value plans
//! remain the source of truth for baking, dependencies and partial handoffs.
use super::*;
use datafusion::physical_expr::PhysicalExpr;

#[derive(Clone)]
pub(super) struct Tuple {
    pub graph: QueryGraph,
    fields: Vec<Arc<dyn PhysicalExpr>>,
}

pub(super) fn compile(
    values: &[Value],
    store: &ResultStore,
    state: &SessionState,
) -> Result<BTreeMap<usize, Tuple>> {
    let mut tuples = BTreeMap::new();
    let mut start = 0;
    for group in values.chunk_by(|a, b| a.schedule.is_some() && a.schedule == b.schedule) {
        if group.len() > 1 {
            if let Some((plan, fields)) = projection(group, state) {
                let graph = store.compile(state, vec![plan])?;
                tuples.insert(start, Tuple { graph, fields });
            }
        }
        start += group.len();
    }
    Ok(tuples)
}

// Keep the field projections outside the optimizer. Merging adjacent
// projections would inline the reducer back into every field expression.
fn projection(
    group: &[Value],
    state: &SessionState,
) -> Option<(LogicalPlan, Vec<Arc<dyn PhysicalExpr>>)> {
    let mut common = None;
    let mut fields = Vec::with_capacity(group.len());
    for value in group {
        let graph = value.graph.as_ref()?;
        if graph.inner.direct.nodes.iter().any(|n| n.reads.volatile) {
            return None;
        }
        let plan = &graph.inner.plans[0];
        let LogicalPlan::Projection(p) = plan else {
            return None;
        };
        let [expr] = p.expr.as_slice() else {
            return None;
        };
        let mut field = expr.clone().unalias();
        let mut inner = &mut field;
        while let Expr::Cast(cast) = inner {
            inner = &mut cast.expr;
        }
        let Expr::ScalarFunction(f) = inner else {
            return None;
        };
        if f.func != datafusion::functions::core::get_field()
            || f.args.len() != 2
            || !matches!(f.args[1], Expr::Literal(..))
        {
            return None;
        }
        let rhs = std::mem::replace(&mut f.args[0], Expr::Column(Column::from_name("__tuple")));
        // TableScan equality ignores provider identity, including event intervals.
        let candidate = (p.input.clone(), rhs, crate::graph::providers(plan).ok()?);
        match &common {
            Some(first) if first != &candidate => return None,
            Some(_) => (),
            None => common = Some(candidate),
        }
        fields.push(field);
    }
    let (input, rhs, _) = common?;
    let tuple = Projection::try_new(vec![rhs.alias("__tuple")], input).ok()?;
    if !matches!(tuple.schema.field(0).data_type(), DataType::Struct(_)) {
        return None;
    }
    let fields = fields
        .into_iter()
        .map(|field| state.create_physical_expr(field, &tuple.schema))
        .collect::<Result<_>>()
        .ok()?;
    Some((LogicalPlan::Projection(tuple), fields))
}

impl Tuple {
    pub(super) fn values(&self, batches: &[RecordBatch]) -> Result<Vec<ScalarValue>> {
        let row = batches.iter().find(|b| b.num_rows() > 0);
        self.fields
            .iter()
            .map(|field| match row {
                Some(row) => match field.evaluate(row)? {
                    ColumnarValue::Scalar(v) => Ok(v),
                    ColumnarValue::Array(a) => ScalarValue::try_from_array(&a, 0),
                },
                None => ScalarValue::try_from(
                    &field.data_type(self.graph.inner.plans[0].schema().as_arrow())?,
                ),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::instrumentation::measure_work;
    use datafusion::prelude::SessionContext;

    #[tokio::test]
    async fn shared_tuple_runs_once_and_preserves_casts_and_snapshot() -> Result<()> {
        let ctx = SessionContext::new();
        let mut values = vec![];
        for (name, cast, first) in [
            ("x", "BIGINT", ScalarValue::from(3i64)),
            ("y", "DOUBLE", ScalarValue::from(7.0)),
        ] {
            let sql = format!("SELECT CAST(get_field(named_struct('x', CAST($x AS BIGINT) + 1, 'y', CAST($x AS BIGINT)), '{name}') AS {cast})");
            values.push(ChartValue {
                name: name.into(),
                placeholder: name.into(),
                plan: ctx.sql(&sql).await?.into_unoptimized_plan(),
                schedule: Some(ChartSchedule {
                    statement: 0,
                    period: Period::Frame,
                    enabled: None,
                    immediate: false,
                    first,
                    events: false,
                    previous: None,
                    new_events: None,
                }),
            });
        }
        let store = ResultStore::new(STORE);
        let graph = ChartGraph::new(
            &store,
            &ctx.state(),
            vec![],
            ParamValues::Map(HashMap::new()),
            vec![],
            None,
        )?
        .with_variables(vec![], values)?;
        for t in 0..3 {
            let (result, counts) = measure_work(graph.tick(
                Duration::from_secs(t),
                &BTreeMap::new(),
                &BTreeMap::new(),
            ))
            .await;
            result?;
            assert_eq!(counts.execute, 1);
            let assigned = graph.scheduled_values();
            assert_eq!(assigned["x"], ScalarValue::from(t as i64 + 4));
            assert_eq!(assigned["y"], ScalarValue::from(t as f64 + 3.));
        }
        Ok(())
    }
}
