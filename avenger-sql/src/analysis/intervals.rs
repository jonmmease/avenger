//! SQL interval equality for grouping and set operations. Project the
//! unmodified payload back under exactly the original column names.
use crate::library::interval_key::{has_interval, key};
use datafusion::{
    common::{Column, DFSchema, JoinType, NullEquality, Result},
    functions::core::expr_fn::{get_field, named_struct},
    functions_aggregate::first_last::first_value,
    logical_expr::{
        lit, utils::grouping_set_to_exprlist, when, Expr, ExprSchemable, GroupingSet, LogicalPlan,
        LogicalPlanBuilder,
    },
};

fn needs_key(value: &Expr, schema: &DFSchema) -> bool {
    value.get_type(schema).is_ok_and(|ty| has_interval(&ty))
}

pub(super) fn distinct(plan: LogicalPlan) -> Result<LogicalPlan> {
    if !plan
        .schema()
        .fields()
        .iter()
        .any(|f| has_interval(f.data_type()))
    {
        return LogicalPlanBuilder::from(plan).distinct()?.build();
    }
    let groups = plan
        .schema()
        .columns()
        .into_iter()
        .map(Expr::Column)
        .collect();
    aggregate(plan, groups, vec![])
}

/// Keep a single representative of the interval payloads. A first_value
/// per field could combine values from different rows of the group.
pub(super) fn aggregate(
    plan: LogicalPlan,
    groups: Vec<Expr>,
    mut aggregates: Vec<Expr>,
) -> Result<LogicalPlan> {
    let keys = grouping_set_to_exprlist(&groups)?;
    let indices = keys
        .iter()
        .enumerate()
        .filter_map(|(i, k)| needs_key(k, plan.schema()).then_some(i))
        .collect::<Vec<_>>();
    if indices.is_empty() {
        return LogicalPlanBuilder::from(plan)
            .aggregate(groups, aggregates)?
            .build();
    }
    let original = LogicalPlanBuilder::from(plan.clone())
        .aggregate(groups.clone(), aggregates.clone())?
        .build()?;
    let names = original.schema().columns();
    let mut columns = plan
        .schema()
        .columns()
        .into_iter()
        .map(Expr::Column)
        .collect::<Vec<_>>();
    let mut payload = Vec::new();
    let mut replacements = Vec::new();
    for &i in &indices {
        let value = keys[i].clone();
        let value = if matches!(value, Expr::Column(_)) {
            value
        } else {
            let col = Column::new_unqualified(super::expr::private_name(
                &plan,
                &format!("$iv_input_{i}"),
            ));
            columns.push(value.alias(&col.name));
            Expr::Column(col)
        };
        payload.extend([lit(format!("v{i}")), value.clone()]);
        replacements.push((keys[i].clone(), key(value)));
    }
    let plan = if columns.len() != plan.schema().fields().len() {
        LogicalPlanBuilder::from(plan).project(columns)?.build()?
    } else {
        plan
    };
    let replace = |expr: Expr| {
        replacements
            .iter()
            .find(|(old, _)| old == &expr)
            .map(|(_, e)| e.clone())
            .unwrap_or(expr)
    };
    for aggregate in &mut aggregates {
        if let Expr::AggregateFunction(call) = aggregate {
            if call.func.name() == "grouping" {
                call.params.args = std::mem::take(&mut call.params.args)
                    .into_iter()
                    .map(&replace)
                    .collect();
            }
        }
    }
    let groups = groups
        .into_iter()
        .map(|g| match g {
            Expr::GroupingSet(GroupingSet::GroupingSets(sets)) => {
                Expr::GroupingSet(GroupingSet::GroupingSets(
                    sets.into_iter()
                        .map(|set| set.into_iter().map(&replace).collect())
                        .collect(),
                ))
            }
            other => replace(other),
        })
        .collect::<Vec<_>>();
    let row = super::expr::private_name(&original, "$iv_row");
    aggregates.push(first_value(named_struct(payload), vec![]).alias(&row));
    let plan = LogicalPlanBuilder::from(plan)
        .aggregate(groups, aggregates)?
        .build()?;
    let mut projected = Vec::new();
    for (i, (name, column)) in names.into_iter().zip(plan.schema().columns()).enumerate() {
        // DataFusion removes the grouping id as it rewrites GROUPING().
        // Only the public group columns and aggregate outputs can escape.
        if name.name == datafusion::logical_expr::Aggregate::INTERNAL_GROUPING_ID {
            continue;
        }
        let renamed = column != name;
        let mut expr = Expr::Column(column);
        if indices.contains(&i) {
            let payload = get_field(Expr::Column(Column::new_unqualified(&row)), format!("v{i}"));
            // A grouping set that omits this key emits null.
            expr = when(
                expr.is_null(),
                lit(datafusion::common::ScalarValue::try_from(
                    original.schema().field(i).data_type(),
                )?),
            )
            .otherwise(payload)?;
        }
        if renamed || indices.contains(&i) {
            expr = expr.alias_qualified(name.relation, name.name);
        }
        projected.push(expr)
    }
    LogicalPlanBuilder::from(plan).project(projected)?.build()
}

pub(super) fn set_join(left: LogicalPlan, right: LogicalPlan, except: bool) -> Result<LogicalPlan> {
    let left = distinct(left)?;
    let output = left
        .schema()
        .columns()
        .into_iter()
        .map(Expr::Column)
        .collect::<Vec<_>>();
    let project = |plan: LogicalPlan, retain: bool| -> Result<_> {
        let mut fields = if retain { output.clone() } else { vec![] };
        let mut cols = vec![];
        for (i, c) in plan.schema().columns().into_iter().enumerate() {
            let expr = Expr::Column(c);
            let expr = if needs_key(&expr, plan.schema()) {
                key(expr)
            } else {
                expr
            };
            let name = format!("$iv_{}_{i}", if retain { "l" } else { "r" });
            let name = super::expr::private_name(&plan, &name);
            fields.push(expr.alias(&name));
            cols.push(Column::new_unqualified(name));
        }
        Ok((
            LogicalPlanBuilder::from(plan).project(fields)?.build()?,
            cols,
        ))
    };
    let (left, l) = project(left, true)?;
    let (right, r) = project(right, false)?;
    let kind = if except {
        JoinType::LeftAnti
    } else {
        JoinType::LeftSemi
    };
    LogicalPlanBuilder::from(left)
        .join_detailed(right, kind, (l, r), None, NullEquality::NullEqualsNull)?
        .project(output)?
        .build()
}

/// A physical node such as GROUP ROWS or MATCH_RECOGNIZE partitions by
/// its actual columns and exposes those columns to the query. Give all
/// equivalent rows one input representation before that boundary, keeping
/// each row's original fields available to expressions on the input.
pub(super) fn representatives(
    plan: LogicalPlan,
    keys: &[Expr],
) -> Result<(LogicalPlan, Vec<Expr>)> {
    use datafusion::{
        functions_window::nth_value::first_value_udwf, logical_expr::WindowFunctionDefinition,
    };
    let mut projected = keys.to_vec();
    let mut windows = Vec::new();
    let partition = keys
        .iter()
        .map(|k| {
            if needs_key(k, plan.schema()) {
                key(k.clone())
            } else {
                k.clone()
            }
        })
        .collect::<Vec<_>>();
    for (i, expr) in keys.iter().enumerate() {
        if !needs_key(expr, plan.schema()) {
            continue;
        }
        let first = super::build::window(
            WindowFunctionDefinition::WindowUDF(first_value_udwf()),
            vec![expr.clone()],
            partition.clone(),
            vec![],
        );
        projected[i] = Expr::Column(Column::new_unqualified(first.schema_name().to_string()));
        windows.push(first);
    }
    if windows.is_empty() {
        return Ok((plan, projected));
    }
    Ok((LogicalPlanBuilder::window_plan(plan, windows)?, projected))
}
