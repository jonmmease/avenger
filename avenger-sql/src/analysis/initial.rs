//! Attach an initial selection snapshot only at the final, static result boundary.
//! A live graph uses the original plan and delivers subsequent clauses separately.
use super::PlannedQuery;
use avenger_chart::{
    builder::Value, charts_from_arrow, charts_to_arrow, proto, results::is_chart_field, Decode,
};
use avenger_selection::{Clause, Condition, Resolution};
use datafusion::{
    arrow::{
        array::{Array, ArrayRef},
        datatypes::DataType,
    },
    common::{metadata::FieldMetadata, DataFusionError, Result},
    logical_expr::{create_udf, ColumnarValue, Expr, LogicalPlan, LogicalPlanBuilder, Volatility},
};
use std::{collections::BTreeMap, sync::Arc};

fn initial(clause: &Clause) -> Result<proto::ClauseBuilder> {
    let conditions = clause
        .conditions
        .iter()
        .map(|c| {
            Ok(match c {
                Condition::Set {
                    columns, values, ..
                } => {
                    let column = proto::SetColumn::new(&columns[0], Value::list(values[0].clone()));
                    proto::Condition::set(proto::ValueSet::new([column]))
                }
                Condition::Range {
                    column,
                    ends,
                    exclude_start,
                    exclude_end,
                    ..
                } => {
                    let mut range = proto::ValueRange::new(column)
                        .exclude_start(*exclude_start)
                        .exclude_end(*exclude_end);
                    if ends.is_valid(0) {
                        range = range.low(Value::scalar(ends.slice(0, 1)));
                    }
                    if ends.is_valid(1) {
                        range = range.high(Value::scalar(ends.slice(1, 1)));
                    }
                    proto::Condition::range(range)
                }
                _ => {
                    return datafusion::common::internal_err!(
                        "unsupported condition from selection SET"
                    )
                }
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let partition = clause
        .partition
        .iter()
        .map(|(name, value)| proto::PartitionValue::new(name, Value::scalar(value.array().clone())))
        .collect::<Vec<_>>();
    Ok(proto::Clause::new(conditions)
        .owner(&clause.owner)
        .partition(partition))
}

impl PlannedQuery {
    pub(super) fn initial_plan(&self, plan: LogicalPlan) -> Result<LogicalPlan> {
        if self.writers.is_empty() || !plan.schema().fields().iter().any(|f| is_chart_field(f)) {
            return Ok(plan);
        }
        let mut owners = BTreeMap::<&str, Vec<&str>>::new();
        for writer in &self.writers {
            owners
                .entry(&writer.plan.selection)
                .or_default()
                .push(&writer.plan.id);
        }
        let mut declarations = Vec::new();
        for (name, mut ids) in owners {
            ids.sort_unstable();
            ids.dedup();
            let state = &self.selections[name];
            let resolution = match state.resolution {
                Resolution::Intersect => proto::SelectionResolution::Intersect,
                Resolution::Union => proto::SelectionResolution::Union,
                Resolution::Global => proto::SelectionResolution::Global,
            };
            let clauses = state
                .clauses
                .iter()
                .filter(|c| ids.contains(&c.owner.as_str()))
                .map(initial)
                .collect::<Result<Vec<_>>>()?;
            declarations.push(
                proto::Selection::new(name, resolution)
                    .external_owners(ids)
                    .initial(clauses),
            );
        }
        // A host-supplied snapshot must never be folded into a reusable constant.
        let stamp = create_udf(
            "__avenger_initial_selections",
            vec![DataType::BinaryView],
            DataType::BinaryView,
            Volatility::Volatile,
            Arc::new(move |args| {
                let input = args[0].clone().into_array(match &args[0] {
                    ColumnarValue::Array(array) => array.len(),
                    _ => 1,
                })?;
                let charts = charts_from_arrow(input.as_ref(), Decode::Auto)
                    .and_then(|charts| {
                        let charts = charts
                            .into_iter()
                            .map(|chart| {
                                chart
                                    .map(|c| c.with_external_writers(declarations.clone()))
                                    .transpose()
                            })
                            .collect::<std::result::Result<Vec<_>, _>>()?;
                        charts_to_arrow(charts.iter().map(Option::as_ref))
                    })
                    .map_err(|e| DataFusionError::Execution(e.to_string()))?;
                Ok(ColumnarValue::Array(Arc::new(charts) as ArrayRef))
            }),
        );
        let exprs = plan
            .schema()
            .iter()
            .map(|(qualifier, field)| {
                let col = Expr::Column(datafusion::common::Column::new(
                    qualifier.cloned(),
                    field.name(),
                ));
                if is_chart_field(field) {
                    stamp.call(vec![col]).alias_with_metadata(
                        field.name(),
                        Some(FieldMetadata::from(field.metadata().clone())),
                    )
                } else {
                    col
                }
            })
            .collect::<Vec<_>>();
        LogicalPlanBuilder::from(plan).project(exprs)?.build()
    }
}
