use super::*;
use crate::{chart_graph::*, StoreConfig};
use avenger_chart::proto::WidgetHint;
use avenger_selection::{Clause, ClauseRecipe, ClauseTerm, ClauseTest, Condition};
use avenger_selection_datafusion::buckets::Comparison;
use datafusion::{
    arrow::array::{AsArray, Int64Array},
    arrow::datatypes::Int64Type,
    common::ScalarValue,
    prelude::SessionContext,
};

async fn fixture(rows: i64, cardinality: i64, writer: bool, decoded: bool) -> ChartGraph {
    let col = |n| Arc::new(Int64Array::from_iter_values((0..rows).map(move |i| i % n))) as ArrayRef;
    let (x, g) = if cardinality == 0 {
        let csv = std::fs::read_to_string(std::env::var_os("FLIGHTS_CSV").unwrap()).unwrap();
        let (x, g): (Vec<i64>, Vec<i64>) = csv
            .lines()
            .map(|line| {
                let (x, g) = line.split_once(',').unwrap();
                (x.parse::<i64>().unwrap(), g.parse::<i64>().unwrap())
            })
            .unzip();
        (
            Arc::new(Int64Array::from(x)) as ArrayRef,
            Arc::new(Int64Array::from(g)) as ArrayRef,
        )
    } else {
        (col(cardinality), col(17))
    };
    points(
        x,
        g,
        writer.then_some("SELECT CAST($lo AS BIGINT)"),
        decoded,
    )
    .await
}

async fn points(x: ArrayRef, g: ArrayRef, bound: Option<&str>, decoded: bool) -> ChartGraph {
    let mut ctx = SessionContext::new();
    avenger_selection_datafusion::register(&mut ctx).unwrap();
    let unused = Arc::new(Int64Array::from_iter_values(
        (0..x.len() as i64).map(|i| i % 3),
    )) as ArrayRef;
    ctx.register_batch(
        "points",
        RecordBatch::try_from_iter_with_nullable([
            ("x", x, true),
            ("g", g, false),
            ("unused", unused, false),
        ])
        .unwrap(),
    )
    .unwrap();
    let plan = async |sql: &str| ctx.sql(sql).await.unwrap().into_unoptimized_plan();
    let store = ResultStore::new(StoreConfig {
        budget: 256 << 20,
        max_result: 64 << 20,
    });
    let mut g = ChartGraph::new(
        &store,
        &ctx.state(),
        vec![
            plan("SELECT g, count(*) AS n FROM points WHERE selected($s) GROUP BY g ORDER BY g")
                .await,
        ],
        ParamValues::Map(HashMap::new()),
        vec![ChartSelection {
            name: "s".into(),
            placeholder: "s".into(),
            resolution: Resolution::Intersect,
            fields: Some(vec!["x".into()]),
        }],
        None,
    )
    .unwrap();
    if let Some(bound) = bound {
        g = g
            .with_variables(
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
                        selection: "s".into(),
                        owner: "component.range".into(),
                        partition: Default::default(),
                        terms: vec![ClauseTerm {
                            field: "x".into(),
                            data_type: DataType::Int64,
                            test: ClauseTest::Lower { strict: false },
                            slots: 0..1,
                        }],
                    },
                    inputs: vec![
                        plan("SELECT CAST($lo AS BIGINT)>0").await,
                        plan(bound).await,
                    ],
                    guarded: true,
                    values_before: 0,
                    tables_before: 0,
                }],
                FirstDraw::default(),
            )
            .unwrap();
    }
    if decoded {
        let encoded = g.bake(&ctx.state()).await.unwrap().encode().await.unwrap();
        assert!(encoded.warnings.is_empty(), "{:?}", encoded.warnings);
        g = ChartGraph::decode(&encoded.bytes, &ctx.state()).unwrap();
    }
    g
}

fn widget() -> WidgetHint {
    WidgetHint {
        owner: "component.range".into(),
        selection: "s".into(),
        column: "x".into(),
        ..Default::default()
    }
}

async fn run(g: &ChartGraph, lo: i64, writer: bool, hint: Option<&WidgetHint>) -> Vec<i64> {
    let mut clauses = BTreeMap::new();
    let mut vars = BTreeMap::new();
    if writer {
        vars.insert("lo".into(), ScalarValue::from(lo));
    } else if lo != 0 || hint.is_some() {
        let owner = hint.map_or("component.range", |w| w.owner.as_str());
        let clause = Clause::new(owner).condition(Condition::Range {
            column: "x".into(),
            channel: None,
            ends: Arc::new(Int64Array::from(vec![Some(lo), None])),
            exclude_start: false,
            exclude_end: false,
            cells: None,
        });
        clauses.insert("s".into(), vec![clause]);
    }
    let result = g
        .run_with_widget(&clauses, &vars, None, hint)
        .await
        .unwrap();
    result[0]
        .iter()
        .flat_map(|b| {
            b.column(1)
                .as_primitive::<Int64Type>()
                .values()
                .iter()
                .copied()
        })
        .collect()
}

fn built(g: &ChartGraph) -> bool {
    lock(&g.graph().unwrap().inner.trials)
        .iter()
        .any(|t| matches!(t.stage, Stage::Built))
}

#[tokio::test]
async fn a_single_moving_writer_or_widget_reuses_exact_counts() {
    for writer in [false, true] {
        for decoded in [false, true] {
            let g = fixture(100_000, 100, writer, decoded).await;
            let direct = fixture(100_000, 100, false, false).await;
            for lo in [0, 1, 5, 17, 23] {
                let hint = (!writer && lo > 0).then(widget);
                assert_eq!(
                    run(&g, lo, writer, hint.as_ref()).await,
                    run(&direct, lo, false, None).await
                );
                assert_eq!(
                    built(&g),
                    lo >= 5,
                    "writer {writer} decoded {decoded} lo {lo}"
                );
            }
        }
    }
}

#[tokio::test]
async fn tiny_or_unique_inputs_stay_direct() {
    for (rows, cardinality) in [(1000, 50), (100_000, 100_000)] {
        let g = fixture(rows, cardinality, false, false).await;
        for lo in 1..5 {
            run(&g, lo, false, Some(&widget())).await;
            assert!(!built(&g));
        }
    }
}

// Optional FLIGHTS_CSV contains two headerless integer columns, ARR_DELAY
// and the fixed 100-mile distance bin (-1 for distances over 3000).
#[tokio::test]
#[ignore = "release-mode trace, prints reader timing and retained cells"]
async fn measure_exact_readers() {
    for (rows, cardinality) in [
        (4096, 100),
        (100_000, 100),
        (1_000_000, 1_000_000),
        (1_000_000, 0),
    ] {
        if cardinality == 0 && std::env::var_os("FLIGHTS_CSV").is_none() {
            continue;
        }
        let mut baseline = Vec::new();
        for mode in ["direct", "auto", "stepped"] {
            if mode == "stepped" && cardinality != rows {
                continue;
            }
            let g = fixture(rows, cardinality, false, false).await;
            let hint = match mode {
                "auto" => Some(widget()),
                "stepped" => Some(stepped(rows)),
                _ => None,
            };
            let start = Instant::now();
            run(&g, 0, false, None).await;
            let cold = start.elapsed().as_secs_f64() * 1000.;
            let mut times = vec![];
            let mut answers = Vec::new();
            let (_, counts) = crate::instrumentation::measure_work(async {
                for i in 1..=42 {
                    let start = Instant::now();
                    answers.push(
                        run(
                            &g,
                            if cardinality == rows { i * 10_000 } else { i },
                            false,
                            hint.as_ref(),
                        )
                        .await,
                    );
                    times.push(start.elapsed().as_secs_f64() * 1000.);
                }
            })
            .await;
            if mode == "direct" {
                baseline = answers;
            } else {
                assert_eq!(baseline, answers);
            }
            let graph = g.graph().unwrap();
            let trials = lock(&graph.inner.trials);
            let entries = graph.inner.store.state();
            let kept: Vec<_> = trials
                .iter()
                .flat_map(|trial| &trial.keys)
                .filter_map(|key| entries.entries.get(key))
                .map(|entry| (entry.kept.rows, entry.kept.bytes))
                .collect();
            let total = times.iter().sum::<f64>();
            let (initial, warm) = times.split_at_mut(2);
            warm.sort_by(f64::total_cmp);
            println!("rows={rows} distinct={cardinality} mode={mode} cold={cold:.2} first={:.2} build={:.2} p50={:.2} p95={:.2} total={total:.2} kept={kept:?} {counts:?}",initial[0],initial[1],warm[19],warm[37]);
        }
    }
}

fn stepped(rows: i64) -> WidgetHint {
    WidgetHint {
        step: rows as f64 / 100.,
        high: rows as f64,
        comparison: avenger_chart::proto::SliderComparison::AtLeast as i32,
        ..widget()
    }
}

#[tokio::test]
async fn a_stepped_widget_reuses_counts_only_for_matching_endpoints() {
    for decoded in [false, true] {
        let g = fixture(100_000, 100_000, false, decoded).await;
        let direct = fixture(100_000, 100_000, false, false).await;
        let hint = stepped(100_000);
        for lo in [1000, 2000, 2001, 3000, 4000] {
            assert_eq!(
                run(&g, lo, false, Some(&hint)).await,
                run(&direct, lo, false, None).await
            );
            if lo == 2000 {
                assert!(built(&g));
            }
        }
        let graph = g.graph().unwrap();
        let entries = graph.inner.store.state();
        let summaries: Vec<_> = lock(&graph.inner.trials)
            .iter()
            .filter(|t| matches!(t.stage, Stage::Built))
            .flat_map(|t| &t.keys)
            .map(|key| entries.entries[key].kept.rows)
            .collect();
        assert_eq!(summaries, [1700]);
    }
}

#[tokio::test]
async fn a_variable_slider_uses_the_writer_comparison_and_clears() {
    for decoded in [false, true] {
        // A clear must include the negative and null values too.
        let x = Arc::new(Int64Array::from_iter(
            (0..100_000i64).map(|i| (i != 0).then_some(i - 2)),
        ));
        let group = Arc::new(Int64Array::from_iter_values(
            (0..100_000i64).map(|i| i % 17),
        ));
        let g = points(
            x.clone(),
            group.clone(),
            Some("SELECT CAST($lo AS BIGINT) AS bound"),
            decoded,
        )
        .await;
        let direct = points(x, group, None, false).await;
        let hint = WidgetHint {
            variable: "lo".into(),
            owner: "minimum".into(),
            low: 0.,
            high: 100_000.,
            step: 1000.,
            // A selection slider with this mode would produce a bin.
            comparison: avenger_chart::proto::SliderComparison::Equal as i32,
            ..Default::default()
        };
        let graph = g.graph().unwrap();
        let mut summary = None;
        for lo in [0, 1000, 2000, 2001, 0, 3000, 4000] {
            let actual = run(&g, lo, true, Some(&hint)).await;
            assert_eq!(actual, run(&direct, lo, false, None).await);
            if lo == 0 {
                assert_eq!(actual.iter().sum::<i64>(), 100_000);
            }
            if lo == 2000 || summary.is_some() {
                let trials = lock(&graph.inner.trials);
                let t = trials
                    .iter()
                    .find(|t| matches!(t.stage, Stage::Built))
                    .expect("bucket summary");
                assert_eq!(
                    t.cuts,
                    Cuts::new([0., 100_000.], 1000., Comparison::AtLeast)
                );
                let kept = graph.inner.store.state().entries[&t.keys[0]].kept.clone();
                assert!(Arc::ptr_eq(
                    summary.get_or_insert_with(|| kept.clone()),
                    &kept
                ));
            }
        }
        assert_eq!(
            run(&g, 4321, true, None).await,
            run(&direct, 4321, false, None).await
        );
    }
}

#[tokio::test]
async fn computed_or_incompatible_slider_bounds_skip_bucket_planning() {
    let hint = WidgetHint {
        variable: "lo".into(),
        high: 10.,
        step: 1.,
        ..Default::default()
    };
    for (bound, step) in [
        ("SELECT CAST($lo AS BIGINT) + 1", 1.),
        ("SELECT CAST(CAST($lo AS REAL) AS BIGINT)", 1.),
        ("SELECT CAST($lo AS BIGINT)", 0.5),
    ] {
        let col = Arc::new(Int64Array::from_iter_values(0..10i64));
        let g = points(col.clone(), col, Some(bound), false).await;
        let hint = WidgetHint {
            step,
            ..hint.clone()
        };
        for lo in [0, 1, 2] {
            run(&g, lo, true, Some(&hint)).await;
        }
        let variants = lock(&g.graph().unwrap().inner.variants);
        assert!(!variants.is_empty());
        assert!(variants.iter().all(|(_, cuts, _)| cuts.is_none()));
    }
}

#[tokio::test]
async fn a_source_change_restarts_admission_and_eviction_stops_retries() {
    let g = fixture(100_000, 100, false, false).await;
    let graph = g.graph().unwrap();
    let store = &graph.inner.store;
    for lo in [1, 2] {
        run(&g, lo, false, Some(&widget())).await;
    }
    assert!(built(&g));
    store.table_changed("points");
    run(&g, 3, false, Some(&widget())).await;
    assert!(!built(&g));
    run(&g, 4, false, Some(&widget())).await;
    assert!(built(&g));
    let key = lock(&graph.inner.trials)[0].keys[0].clone();
    {
        let mut state = store.state();
        let removed = state.entries.remove(&key).unwrap();
        state.bytes -= removed.kept.bytes;
    }
    for lo in [5, 6, 7] {
        run(&g, lo, false, Some(&widget())).await;
        assert!(!built(&g));
        assert!(!store.state().entries.contains_key(&key));
    }
}

#[tokio::test]
async fn alternating_five_rejected_controls_does_not_rotate_the_variant_cache() {
    let g = fixture(100_000, 100_000, false, false).await;
    let graph = g.graph().unwrap();
    let controls: Vec<_> = (0..5)
        .map(|i| WidgetHint {
            owner: format!("filter.{i}"),
            ..widget()
        })
        .collect();
    let mut previous = Vec::new();
    for pass in 0..3 {
        for (i, hint) in controls.iter().enumerate() {
            run(&g, pass * 5 + i as i64, false, Some(hint)).await;
        }
        if pass == 1 {
            previous = lock(&graph.inner.variants).clone();
        }
    }
    let variants = lock(&graph.inner.variants);
    assert_eq!(variants.len(), 4);
    assert!(variants
        .iter()
        .zip(previous)
        .all(|(current, before)| Arc::ptr_eq(&current.2, &before.2)));
    assert!(!built(&g));
}

#[tokio::test]
async fn a_checkbox_can_reuse_plain_string_keys() {
    let mut ctx = SessionContext::new();
    avenger_selection_datafusion::register(&mut ctx).unwrap();
    let labels = datafusion::arrow::array::StringArray::from_iter_values((0..100_000).map(|i| {
        if i % 4 == 0 {
            "first"
        } else {
            "other"
        }
    }));
    ctx.register_batch(
        "labels",
        RecordBatch::try_from_iter([("label", Arc::new(labels) as ArrayRef)]).unwrap(),
    )
    .unwrap();
    let plan = ctx
        .sql("SELECT count(*) FROM labels WHERE selected($s)")
        .await
        .unwrap()
        .into_unoptimized_plan();
    let graph = ResultStore::new(StoreConfig {
        budget: 64 << 20,
        max_result: 16 << 20,
    })
    .compile(&ctx.state(), vec![plan])
    .unwrap();
    let focus = avenger_selection_datafusion::preaggregate::Focus {
        parameter: "$s".into(),
        owner: "checkbox".into(),
        dimensions: vec![avenger_selection::FocusDimension {
            column: "label".into(),
            grid: None,
        }],
    };
    for (label, n) in [("first", 25000), ("other", 75000), ("missing", 0)] {
        let clause = Clause::new("checkbox").condition(Condition::values(
            "label",
            None,
            Arc::new(datafusion::arrow::array::StringArray::from(vec![label])),
        ));
        let mut inputs = Inputs::default();
        inputs.selections.insert(
            "s".into(),
            SelectionState::new(Resolution::Intersect, vec![clause]),
        );
        let run = graph
            .run_automatic(&inputs, focus.clone(), None)
            .await
            .unwrap();
        assert_eq!(
            run.batches[0][0]
                .column(0)
                .as_primitive::<Int64Type>()
                .value(0),
            n
        );
        if n == 0 {
            assert!(run
                .nodes
                .iter()
                .zip(run.outcomes.iter())
                .any(|(node, result)| node.cells && matches!(result, Outcome::Hit(_))));
        }
    }
}
