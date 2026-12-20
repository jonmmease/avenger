//! A count or array over an empty filtered interval still has a result.
//! Reuse that result only when all scans are of this reader, every scan is
//! guarded and nothing else can change. The statement still wakes and commits.
use super::*;
use datafusion::logical_expr::Operator;
use std::sync::OnceLock;

pub(super) struct Empty {
    types: BTreeSet<String>,
    result: OnceLock<ScalarValue>,
}

pub(super) fn compile(values: &[Value]) -> BTreeMap<usize, Empty> {
    let mut found = BTreeMap::new();
    for (i, value) in values.iter().enumerate() {
        let Some(schedule) = value.schedule else {
            continue;
        };
        if schedule.every != Every::Input
            || i > 0 && values[i - 1].schedule == Some(schedule)
            || values
                .get(i + 1)
                .is_some_and(|v| v.schedule == Some(schedule))
        {
            continue;
        }
        if let Some(empty) = Empty::of(value) {
            found.insert(i, empty);
        }
    }
    found
}

impl Empty {
    fn of(value: &Value) -> Option<Self> {
        let reader = value.new_events.as_ref()?;
        if reader.source.is_some() {
            return None;
        }
        let plan = &value.graph.as_ref()?.inner.plans[0];
        let reads = crate::reads::Reads::of_plan(plan).ok()?;
        if reads.volatile
            || reads.count() != 0
            || avenger_sql_js_functions::contains_js(plan).ok()?
            || avenger_sql_wasm_functions::contains_wasm(plan).ok()?
        {
            return None;
        }
        let mut types = BTreeSet::new();
        let mut eligible = true;
        plan.apply_with_subqueries(|node| {
            match node {
                LogicalPlan::Filter(f) if direct(&f.input, reader) => {
                    if let Some(kinds) = allowed(&f.predicate).filter(|_| safe(&f.predicate)) {
                        types.extend(kinds);
                        return Ok(TreeNodeRecursion::Jump);
                    }
                }
                LogicalPlan::TableScan(_) | LogicalPlan::Extension(_) => {
                    eligible = false;
                    return Ok(TreeNodeRecursion::Stop);
                }
                _ => (),
            }
            Ok(TreeNodeRecursion::Continue)
        })
        .ok()?;
        (eligible && !types.is_empty()).then(|| Self {
            types,
            result: OnceLock::new(),
        })
    }

    pub(super) fn result(
        &self,
        binding: &crate::scheduled::Binding<'_>,
    ) -> Option<&OnceLock<ScalarValue>> {
        binding.excludes(&self.types).then_some(&self.result)
    }
}

// SQL adds a column projection and an ownership filter above the raw scan.
// Never infer through a renamed column, fallible computation or row limit.
fn direct(node: &LogicalPlan, reader: &NewEvents) -> bool {
    match node {
        LogicalPlan::Projection(p) => {
            p.expr.iter().zip(p.schema.fields()).all(|(expr, field)| {
                if field.name() == avenger_chart::events::TYPE {
                    matches!(expr.clone().unalias(), Expr::Column(c) if c.name == avenger_chart::events::TYPE)
                } else {
                    safe(expr)
                }
            }) && direct(&p.input, reader)
        }
        LogicalPlan::Filter(f) if safe(&f.predicate) => direct(&f.input, reader),
        LogicalPlan::TableScan(scan) => {
            scan.filters.is_empty()
                && scan.fetch.is_none()
                && source_as_provider(&scan.source).is_ok_and(|p| Arc::ptr_eq(&p, &reader.table()))
        }
        _ => false,
    }
}

// The event router projects local IDs with CASE and removes the instance prefix.
// An arbitrary alias could instead hide a failing cast or a subquery.
fn safe(e: &Expr) -> bool {
    use datafusion::functions::{string::starts_with, unicode::substr};
    let unsafe_part = e.exists(|part| {
        Ok(!match part {
            Expr::Column(_)
            | Expr::Literal(..)
            | Expr::Alias(_)
            | Expr::Case(_)
            | Expr::IsNull(_)
            | Expr::IsNotNull(_)
            | Expr::IsFalse(_)
            | Expr::IsNotTrue(_) => true,
            Expr::BinaryExpr(b) => matches!(b.op, Operator::Eq | Operator::And | Operator::Or),
            Expr::InList(list) => list.list.iter().all(|v| matches!(v, Expr::Literal(..))),
            // DataFusion can simplify starts_with(id, 'panel.') to LIKE 'panel.%'.
            Expr::Like(like) => {
                like.escape_char.is_none()
                    && matches!(
                like.pattern.as_ref(), Expr::Literal(pattern, _) if pattern.try_as_str().flatten()
                    .and_then(|s| s.strip_suffix(".%"))
                    .is_some_and(|id| !id.contains(['%', '_', '\\'])))
            }
            Expr::ScalarFunction(f) => {
                f.func == starts_with()
                    || (f.func == substr()
                        && matches!(
                            f.args.as_slice(),
                            [_, Expr::Literal(ScalarValue::Int64(Some(1..)), _)]
                        ))
            }
            _ => false,
        })
    });
    matches!(unsafe_part, Ok(false))
}

fn allowed(expr: &Expr) -> Option<Vec<String>> {
    let kind = |expr: &Expr| matches!(expr,Expr::Column(c) if c.name==avenger_chart::events::TYPE);
    let literal = |expr: &Expr| match expr {
        Expr::Literal(
            ScalarValue::Utf8(Some(s))
            | ScalarValue::Utf8View(Some(s))
            | ScalarValue::LargeUtf8(Some(s)),
            _,
        ) => Some(s.clone()),
        _ => None,
    };
    match expr {
        Expr::BinaryExpr(b) if b.op == Operator::And => {
            allowed(&b.left).or_else(|| allowed(&b.right))
        }
        Expr::BinaryExpr(b) if b.op == Operator::Or => {
            let mut kinds = allowed(&b.left)?;
            kinds.extend(allowed(&b.right)?);
            Some(kinds)
        }
        Expr::BinaryExpr(b) if b.op == Operator::Eq && kind(&b.left) => {
            Some(vec![literal(&b.right)?])
        }
        Expr::InList(list) if !list.negated && kind(&list.expr) => {
            list.list.iter().map(literal).collect()
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::instrumentation::measure_work;
    use datafusion::prelude::SessionContext;

    async fn counter(sql: &str) -> Result<ChartGraph> {
        let ctx = SessionContext::new();
        let log = EventQueue::new(avenger_chart::events::schema())?;
        let events = NewEvents::new(&log)?;
        ctx.register_table("delta", events.table())?;
        let value = ChartValue {
            name: "n".into(),
            placeholder: "n".into(),
            plan: ctx.sql(sql).await?.into_unoptimized_plan(),
            schedule: Some(ChartSchedule {
                statement: 0,
                period: Period::Input,
                enabled: None,
                immediate: false,
                first: ScalarValue::from(-1i64),
                events: false,
                previous: Some("prev".into()),
                new_events: Some(events),
            }),
        };
        ChartGraph::new(
            &ResultStore::new(STORE),
            &ctx.state(),
            vec![],
            ParamValues::Map(HashMap::new()),
            vec![],
            Some(&log),
        )?
        .with_variables(vec![], vec![value])
    }

    #[tokio::test]
    async fn empty_result_is_committed_after_matches_and_reused_across_misses() -> Result<()> {
        let graph = counter(
            "SELECT count(*) FROM delta
                WHERE (type = 'click' AND (mark_id IS NULL OR mark_id LIKE 'panel.%'))
                   OR type IN ('key_press')",
        )
        .await?;
        let mut delivered = 0;
        for (kinds, expected, jobs) in [
            (vec!["cursor_moved"], 0, 1),
            (vec!["cursor_moved", "click"], 1, 1),
            (vec!["cursor_moved"], 0, 0),
            (vec!["mouse_up"], 0, 0),
            (vec!["key_press", "click"], 2, 1),
        ] {
            delivered += kinds.len() as i64;
            let rows = kinds
                .into_iter()
                .map(|ty| {
                    frame(&[Event {
                        ty: ty.into(),
                        ..Default::default()
                    }])
                })
                .collect();
            let (result, work) = measure_work(graph.update(
                rows,
                None,
                true,
                &Default::default(),
                &Default::default(),
            ))
            .await;
            result?;
            assert_eq!(
                graph.scheduled_values()["n"],
                ScalarValue::from(expected as i64)
            );
            assert_eq!(graph.unread_retention().unwrap().through, delivered);
            assert_eq!(work.execute, jobs);
        }
        Ok(())
    }

    #[tokio::test]
    async fn every_scan_needs_a_direct_guard_and_no_other_inputs() -> Result<()> {
        for sql in [
            "SELECT count(*) FROM delta WHERE type='click' OR consumed",
            "SELECT count(*) FROM (SELECT type, CAST(key AS BIGINT) AS id FROM delta) WHERE type='click'",
            "SELECT count(*) FROM (SELECT key AS type FROM delta) WHERE type='click'",
            "SELECT count(*) FROM delta WHERE type='click' AND CAST(key AS BIGINT)>0",
            "SELECT (SELECT count(*) FROM delta WHERE type='click') + (SELECT count(*) FROM delta)",
            "SELECT count(*) + CAST($prev AS BIGINT) FROM delta WHERE type='click'",
        ] {
            assert!(counter(sql).await?.empty.is_empty(), "{sql}");
        }
        Ok(())
    }
}
