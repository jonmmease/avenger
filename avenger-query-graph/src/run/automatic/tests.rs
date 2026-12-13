use super::*;
use crate::{chart_graph::*, StoreConfig};
use avenger_chart::proto::WidgetHint;
use avenger_selection::{Clause, ClauseRecipe, ClauseTerm, ClauseTest, Condition};
use datafusion::{
    arrow::array::{AsArray, Int64Array},
    arrow::datatypes::Int64Type,
    common::ScalarValue,
    prelude::SessionContext,
};

async fn fixture(rows: i64, cardinality: i64, writer: bool, decoded: bool) -> ChartGraph {
    let mut ctx = SessionContext::new();
    avenger_selection_datafusion::register(&mut ctx).unwrap();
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
    ctx.register_batch(
        "points",
        RecordBatch::try_from_iter([("x", x), ("g", g)]).unwrap(),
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
    if writer {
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
                        plan("SELECT CAST($lo AS BIGINT)").await,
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
    } else {
        let clause = Clause::new("component.range").condition(Condition::Range {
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
        let g = fixture(100_000, 100_000, true, decoded).await;
        let direct = fixture(100_000, 100_000, false, false).await;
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
        for lo in [0, 1000, 2000, 2001, 0, 3000, 4000] {
            let actual = run(&g, lo, true, Some(&hint)).await;
            assert_eq!(actual, run(&direct, lo, false, None).await);
            if lo == 2000 {
                let graph = g.graph().unwrap();
                let trials = lock(&graph.inner.trials);
                let t = trials
                    .iter()
                    .find(|t| matches!(t.stage, Stage::Built))
                    .expect("bucket summary");
                assert_eq!(
                    t.cuts,
                    Cuts::new([0., 100_000.], 1000., Comparison::AtLeast)
                );
            }
        }
        assert_eq!(
            run(&g, 4321, true, None).await,
            run(&direct, 4321, false, None).await
        );
    }
}
