//! Run cargo test --release -p avenger-query-graph --lib brush_trace -- --ignored --nocapture.
//! The graph tasks share the test's single Tokio thread.
use crate::{chart_graph::*, ResultStore, StoreConfig};
use avenger_selection::{Clause, ClauseRecipe, ClauseTerm, ClauseTest, Condition, Resolution};
use datafusion::{
    arrow::{
        array::{ArrayRef, AsArray, Int64Array, RecordBatch},
        datatypes::{DataType, Int64Type},
    },
    common::{ParamValues, ScalarValue},
    prelude::{SessionConfig, SessionContext},
};
use std::{
    cell::Cell,
    collections::{BTreeMap, HashMap},
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Debug, Copy, Clone, Default)]
pub(crate) struct Counts {
    pub prepare: usize,
    pub physical: usize,
    pub execute: usize,
    pub replay: usize,
    pub expressions: usize,
    pub evaluations: usize,
    pub graph_inputs: usize,
}
thread_local! {
    static COUNTS: Cell<Counts> = Cell::default();
}

pub(crate) fn count(f: impl FnOnce(&mut Counts)) {
    COUNTS.with(|c| {
        let mut n = c.get();
        f(&mut n);
        c.set(n);
    });
}

async fn graph(lower: Option<&str>, linked: bool) -> ChartGraph {
    let mut ctx = SessionContext::new_with_config(SessionConfig::new().with_target_partitions(1));
    avenger_selection_datafusion::register(&mut ctx).unwrap();
    let x = Arc::new(Int64Array::from_iter_values(0..100_000)) as ArrayRef;
    ctx.register_batch("points", RecordBatch::try_from_iter([("x", x)]).unwrap())
        .unwrap();
    let plan = async |sql: &str| ctx.sql(sql).await.unwrap().into_unoptimized_plan();
    let readers = if linked {
        vec![plan("SELECT x FROM points WHERE selected($brush)").await]
    } else {
        vec![]
    };
    let store = ResultStore::new(StoreConfig {
        budget: 64 << 20,
        max_result: 16 << 20,
    });
    let g = ChartGraph::new(
        &store,
        &ctx.state(),
        readers,
        ParamValues::Map(HashMap::new()),
        vec![ChartSelection {
            name: "brush".into(),
            placeholder: "brush".into(),
            resolution: Resolution::Intersect,
            fields: Some(vec!["x".into()]),
        }],
        None,
    )
    .unwrap();
    let Some(lower) = lower else { return g };
    let terms = [
        ClauseTest::Lower { strict: false },
        ClauseTest::Upper { strict: false },
    ]
    .into_iter()
    .enumerate()
    .map(|(i, test)| ClauseTerm {
        field: "x".into(),
        data_type: DataType::Int64,
        test,
        slots: i..i + 1,
    })
    .collect();
    g.with_variables(
        vec![ChartVariable {
            name: "lo".into(),
            placeholder: "lo".into(),
            value: ScalarValue::from(0i64),
        }],
        vec![],
    )
    .unwrap()
    .with_writers(
        vec![ChartWriter {
            recipe: ClauseRecipe {
                selection: "brush".into(),
                owner: "range".into(),
                terms,
            },
            inputs: vec![
                plan(lower).await,
                plan("SELECT CAST($lo AS BIGINT) + 999").await,
            ],
            guarded: false,
            values_before: 0,
            tables_before: 0,
        }],
        FirstDraw::default(),
    )
    .unwrap()
}

fn exact(lo: i64) -> Clause {
    Clause::new("range").conditions([Condition::Range {
        column: "x".into(),
        channel: None,
        ends: Arc::new(Int64Array::from(vec![lo, lo + 999])),
        exclude_start: false,
        exclude_end: false,
        cells: None,
    }])
}

#[tokio::test]
async fn a_conditional_bound_reuses_its_expression() {
    let g = graph(
        Some("SELECT CASE WHEN CAST($lo AS BIGINT) > 0 THEN CAST($lo AS BIGINT) ELSE 1 END"),
        true,
    )
    .await;
    COUNTS.with(Cell::take);
    for lo in [0i64, 2] {
        let vars = BTreeMap::from([("lo".into(), ScalarValue::from(lo))]);
        let rows = g.run(&BTreeMap::new(), &vars, None).await.unwrap();
        assert_eq!(
            rows[0].iter().map(RecordBatch::num_rows).sum::<usize>(),
            if lo == 0 { 999 } else { 1000 }
        );
    }
    let counts = COUNTS.with(Cell::get);
    assert_eq!(counts.expressions, 2);
    assert_eq!(counts.graph_inputs, 0);
}

async fn trace(script: bool, linked: bool) -> Counts {
    COUNTS.with(Cell::take);
    let start = Instant::now();
    let g = graph(script.then_some("SELECT CAST($lo AS BIGINT)"), linked).await;
    let mut times = Vec::new();
    let mut cold = Duration::ZERO;
    for i in 0..=300 {
        let lo = i * 313;
        let now = Instant::now();
        let (clauses, vars) = if script {
            (
                BTreeMap::new(),
                BTreeMap::from([("lo".into(), ScalarValue::from(lo))]),
            )
        } else {
            (
                BTreeMap::from([("brush".into(), vec![exact(lo)])]),
                BTreeMap::new(),
            )
        };
        let run = g.run_candidate(&clauses, &vars, None).await.unwrap();
        assert!(g.accept(&run));
        if i == 0 {
            cold = start.elapsed();
        } else {
            times.push(now.elapsed());
        }
        if linked {
            let rows = run.batches[0].iter().flat_map(|b| {
                b.column(0)
                    .as_primitive::<Int64Type>()
                    .values()
                    .iter()
                    .copied()
            });
            assert!(rows.eq(lo..lo + 1000), "frame {i}");
        }
    }
    // An idle redraw must reuse both expressions.
    if script {
        let vars = BTreeMap::from([("lo".into(), ScalarValue::from(300i64 * 313))]);
        g.run(&BTreeMap::new(), &vars, None).await.unwrap();
    }
    times.sort();
    let counts = COUNTS.with(Cell::get);
    let fallbacks = g.fallbacks();
    eprintln!(
        "script={script} linked={linked} cold={cold:?} median={:?} p95={:?} {counts:?} fallbacks={fallbacks:?}",
        times[149], times[284]
    );
    assert!(fallbacks.is_empty());
    assert_eq!(counts.replay, 0);
    assert_eq!(counts.graph_inputs, 0);
    if script {
        assert_eq!(counts.expressions, 2);
        assert_eq!(counts.evaluations, 602);
    }
    if !linked {
        assert_eq!((counts.prepare, counts.physical, counts.execute), (0, 0, 0));
    }
    counts
}

#[tokio::test]
#[ignore = "fixed exact brush trace"]
async fn brush_trace() {
    for linked in [false, true] {
        let native = trace(false, linked).await;
        let script = trace(true, linked).await;
        assert_eq!(native.prepare, script.prepare);
        assert_eq!(native.physical, script.physical);
        assert_eq!(native.execute, script.execute);
    }
}
