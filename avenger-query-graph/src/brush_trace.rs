//! Generate the example graphs before running the traces.
//! `cargo test --release -p avenger-sql-project --lib bake_range_trace -- --ignored`
//! `cargo test --release -p avenger-query-graph --lib brush_trace -- --ignored --nocapture`
use crate::{
    chart_graph::*,
    instrumentation::{measure_work, Counts},
    ResultStore, StoreConfig,
};
use avenger_selection::{Clause, ClauseRecipe, ClauseTerm, ClauseTest, Condition, Resolution};
use avenger_streaming::EventQueue;
use datafusion::{
    arrow::{
        array::{ArrayRef, AsArray, Int64Array, RecordBatch},
        datatypes::{DataType, Field, Int64Type, Schema},
    },
    common::{ParamValues, ScalarValue},
    prelude::{SessionConfig, SessionContext},
};
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
    time::{Duration, Instant},
};

fn scalar_batch(name: &str, value: &ScalarValue) -> RecordBatch {
    let schema = Arc::new(Schema::new(vec![Field::new(name, value.data_type(), true)]));
    RecordBatch::try_new(schema, vec![value.to_array().unwrap()]).unwrap()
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
    let log = EventQueue::new(Arc::new(Schema::new(vec![Field::new(
        "lo",
        DataType::Int64,
        true,
    )])))
    .unwrap();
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
        Some(&log),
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
    let ev = NewEvents::new(&log).unwrap();
    ctx.register_table("__in_lo", ev.table()).unwrap();
    let lo_plan = plan("SELECT lo FROM __in_lo ORDER BY seq DESC LIMIT 1").await;
    g.with_values(vec![ChartValue {
        name: "lo".into(),
        placeholder: "lo".into(),
        plan: lo_plan,
        schedule: Some(ChartSchedule {
            statement: 0,
            period: Period::Input,
            enabled: None,
            immediate: false,
            first: ScalarValue::from(0i64),
            events: false,
            previous: Some("__prev_lo".into()),
            new_events: Some(ev),
            skip_initial_if_empty: true,
        }),
    }])
    .unwrap()
    .with_writers(
        vec![ChartWriter {
            recipe: ClauseRecipe {
                partition: Default::default(),
                selection: "brush".into(),
                owner: "range".into(),
                terms,
            },
            inputs: vec![
                plan(lower).await,
                plan("SELECT CAST($lo AS BIGINT) + 999").await,
            ],
            guarded: false,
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
    let (_, counts) = measure_work(async {
        for lo in [0i64, 2] {
            g.update(
                vec![scalar_batch("lo", &ScalarValue::from(lo))],
                None,
                true,
                &BTreeMap::new(),
            )
            .await
            .unwrap();
            let rows = g.run(&BTreeMap::new(), None).await.unwrap();
            assert_eq!(
                rows[0].iter().map(RecordBatch::num_rows).sum::<usize>(),
                if lo == 0 { 999 } else { 1000 }
            );
        }
    })
    .await;
    assert_eq!(counts.expressions, 2);
    assert_eq!(counts.graph_inputs, 0);
}

#[tokio::test]
async fn a_literal_is_a_scalar_but_a_table_aggregate_needs_a_graph() {
    for (lower, expected) in [("SELECT 0", 0), ("SELECT MIN(x) FROM points", 1)] {
        let g = graph(Some(lower), true).await;
        let (rows, counts) = measure_work(g.run(&BTreeMap::new(), None)).await;
        let rows = rows.unwrap();
        assert_eq!(
            rows[0].iter().map(RecordBatch::num_rows).sum::<usize>(),
            1000
        );
        assert_eq!(counts.graph_inputs, expected);
    }
}

async fn run_brush(script: bool, linked: bool) -> (Duration, Vec<Duration>) {
    let start = Instant::now();
    let g = graph(script.then_some("SELECT CAST($lo AS BIGINT)"), linked).await;
    let mut times = Vec::new();
    let mut cold = Duration::ZERO;
    for i in 0..=300 {
        let lo = i * 313;
        let now = Instant::now();
        let clauses = if script {
            g.update(
                vec![scalar_batch("lo", &ScalarValue::from(lo))],
                None,
                true,
                &BTreeMap::new(),
            )
            .await
            .unwrap();
            BTreeMap::new()
        } else {
            BTreeMap::from([("brush".into(), vec![exact(lo)])])
        };
        let run = g.run_candidate(&clauses, None).await.unwrap();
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
        g.run(&BTreeMap::new(), None).await.unwrap();
    }
    let fallbacks = g.fallbacks();
    assert!(fallbacks.is_empty(), "{fallbacks:?}");
    (cold, times)
}

async fn trace(script: bool, linked: bool) -> Counts {
    let ((cold, mut times), counts) = measure_work(run_brush(script, linked)).await;
    times.sort();
    eprintln!(
        "script={script} linked={linked} cold={cold:?} median={:?} p95={:?} {counts:?}",
        times[149], times[284]
    );
    assert_eq!(counts.replay, 0);
    assert_eq!(counts.graph_inputs, 0);
    if script {
        assert_eq!(counts.expressions, 2);
        assert_eq!(counts.evaluations, 602);
    }
    if linked {
        assert!(counts.prepare > 0 && counts.physical > 0 && counts.execute > 0);
    } else {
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

/// Generate the graphs with the ignored SQL project test `bake_range_trace`.
/// The host draws the band. The other graph keeps the same producer and
/// returns only the linked row ids, so it also checks both interval ends.
#[tokio::test]
#[ignore = "requires bake_range_trace from avenger-sql-project"]
async fn range_tool_trace() {
    use avenger_chart::events::{frame, Event};
    use datafusion::arrow::datatypes::Float64Type;
    let state = avenger_sql::bake::baked_session().unwrap().state();
    for name in ["producer", "host", "reader"] {
        let path = format!("tests/output/range-{name}.graph");
        let bytes = std::fs::read(path).expect("run the bake_range_trace test first");
        let start = Instant::now();
        let g = ChartGraph::decode(&bytes, &state).unwrap();
        let empty = BTreeMap::new();
        assert!(g.reads_events());
        g.run(&empty, None).await.unwrap();
        let sample = async |i: i64| {
            let x = 3250.0 + 7.0 * i as f64;
            let event = Event {
                ts: i * 16667,
                ty: if i == 0 {
                    "mouse_down"
                } else if i == 300 {
                    "mouse_up"
                } else {
                    "cursor_moved"
                }
                .into(),
                button: Some("left".into()),
                px: Some(100. + 5. * i as f64),
                py: Some(50.),
                plot_marks: vec![Some("mass.probe".into())],
                inverted_texts: vec![Some(x.to_string()), Some("1".into())],
                ..Event::default()
            };
            let now = Instant::now();
            g.update(vec![frame(&[event])], None, false, &Default::default())
                .await
                .unwrap();
            let run = g.run_candidate(&empty, None).await.unwrap();
            assert!(g.accept(&run));
            let elapsed = now.elapsed();
            if i == 0 {
                // Pressing alone keeps the previous selection until the drag starts.
                assert!(run.selections().get("picked").is_none_or(Vec::is_empty));
                return elapsed;
            }
            let Condition::Range { ends, .. } = &run.selections()["picked"][0].conditions[0] else {
                panic!()
            };
            assert_eq!(
                ends.as_primitive::<Float64Type>().values().as_ref(),
                [3250., x]
            );
            if name == "reader" {
                let ids = run.batches[0].iter().flat_map(|b| {
                    b.column(0)
                        .as_primitive::<Int64Type>()
                        .values()
                        .iter()
                        .copied()
                });
                assert!(ids.eq((1..=4).filter(|n| 3000. + 500. * (*n as f64) <= x)));
            }
            elapsed
        };
        sample(0).await;
        let cold = start.elapsed();
        let (mut times, counts) = measure_work(async {
            let mut times = Vec::with_capacity(300);
            for i in 1..=300 {
                times.push(sample(i).await);
            }
            times
        })
        .await;
        times.sort();
        let (result, idle) = measure_work(g.run(&empty, None)).await;
        result.unwrap();
        eprintln!(
            "range {name} cold={cold:?} median={:?} p95={:?} warm={counts:?} idle={idle:?} fallbacks={:?}",
            times[149], times[284], g.fallbacks()
        );
        assert!(g.fallbacks().is_empty());
        assert_eq!(counts.replay, 0);
        assert_eq!(idle.physical, 0);
        assert_eq!(counts.graph_inputs, 0);
        // The band reads its bounds as columns, so moving it needs no new
        // preparation. The baked host still scans a KeptTable, which rules
        // out physical reuse in tables_in_memory.
        if matches!(name, "producer" | "host") {
            assert_eq!(counts.prepare, 0, "warm {name} preparations");
        }
        if name == "producer" {
            assert_eq!(counts.physical, 0);
        }
    }
}

/// Compile a chart with one interactive variable as the project loader does.
async fn mark_graph(text: &str) -> (SessionContext, ChartGraph) {
    use avenger_sql::{
        analysis::{analyze, Options, Overrides},
        catalog::MemoryCatalog,
        library::Library,
    };
    let ctx = avenger_sql::bake::baked_session().unwrap();
    let script = avenger_sql_syntax::parse(text);
    let analysis = analyze(
        &script.syntax(),
        &MemoryCatalog::new(),
        &Library::new(),
        &Options::default(),
    );
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let query = analysis
        .planned_query(&Default::default(), &ctx, &Overrides::new())
        .await
        .unwrap();
    let cutoff = &query.variables[0];
    // Use the same pre-graph simplification and named input as the project loader.
    let placeholder = avenger_sql::analysis::variable_placeholder(&cutoff.name);
    let plan = avenger_sql::bake::bake_plan(
        query.plan,
        &HashMap::from([(
            cutoff.id.clone(),
            avenger_sql::bake::Bound::Placeholder(placeholder.clone()),
        )]),
        &ctx.state(),
    )
    .unwrap();
    let store = ResultStore::new(StoreConfig {
        budget: 1 << 20,
        max_result: 1 << 20,
    });
    let log = EventQueue::new(Arc::new(Schema::new(vec![Field::new(
        &cutoff.name,
        cutoff.value.data_type(),
        true,
    )])))
    .unwrap();
    let ev = NewEvents::new(&log).unwrap();
    ctx.register_table("__in_cutoff", ev.table()).unwrap();
    let cutoff_plan = ctx
        .sql(&format!(
            "SELECT {} FROM __in_cutoff ORDER BY seq DESC LIMIT 1",
            cutoff.name
        ))
        .await
        .unwrap()
        .into_unoptimized_plan();
    let live = ChartGraph::new(
        &store,
        &ctx.state(),
        vec![plan],
        ParamValues::Map(HashMap::new()),
        vec![],
        Some(&log),
    )
    .unwrap()
    .with_values(vec![ChartValue {
        name: cutoff.name.clone(),
        placeholder,
        plan: cutoff_plan,
        schedule: Some(ChartSchedule {
            statement: 0,
            period: Period::Input,
            enabled: None,
            immediate: false,
            first: cutoff.value.clone(),
            events: false,
            previous: Some(format!("__prev_{}", cutoff.name)),
            new_events: Some(ev),
            skip_initial_if_empty: true,
        }),
    }])
    .unwrap();
    (ctx, live)
}

#[tokio::test]
async fn a_mark_filter_does_not_disable_an_upstream_guard() {
    for predicate in [
        "cutoff > 0 AND CAST(s AS INT64) > 0",
        "cutoff > 0 AND i >= 0 AND CAST(s AS INT64) > 0",
        "cutoff <= 0 OR i < 0 OR CAST(s AS INT64) > 0",
    ] {
        let sql = format!(
            "DECLARE cutoff INT64 DEFAULT 0;
            FROM UNNEST(['1', 'bad']) AS s WITH OFFSET AS i
            |> WHERE {predicate}
            |> AGGREGATE mark_symbol(x => i, y => i WHERE i <= cutoff) AS chart;"
        );
        let (_, graph) = mark_graph(&sql).await;
        let run = async |n: i64| {
            graph
                .update(
                    vec![scalar_batch("cutoff", &ScalarValue::from(n))],
                    None,
                    true,
                    &BTreeMap::new(),
                )
                .await?;
            graph.run(&BTreeMap::new(), None).await
        };
        run(0).await.unwrap();
        let err = run(1).await.unwrap_err().to_string();
        assert!(err.contains("bad"), "{predicate}: {err}");
        run(-1).await.unwrap();
    }
}

/// A mark can reuse its template as its row filter changes.
#[tokio::test]
async fn a_mark_reuses_its_plan_across_filter_values() {
    let sql = "DECLARE cutoff STRUCT<max_id INT64> DEFAULT STRUCT(0 AS max_id);
         FROM UNNEST(GENERATE_ARRAY(1, 300)) AS i
         |> WHERE cutoff.max_id IS NOT NULL
         |> AGGREGATE mark_symbol(x => i, y => i WHERE i <= cutoff.max_id ORDER BY i) AS chart;";
    // Component state often changes as a whole struct, including a typed NULL.
    let cutoff = |id: i64| ScalarValue::from(vec![("max_id", ScalarValue::from(id))]);
    let cutoff_type =
        DataType::Struct(vec![Arc::new(Field::new("max_id", DataType::Int64, true))].into());
    let batch_for = |n: Option<i64>| {
        let value = match n {
            Some(id) => cutoff(id).cast_to(&cutoff_type).unwrap(),
            None => ScalarValue::try_from(&cutoff_type).unwrap(),
        };
        scalar_batch("cutoff", &value)
    };
    let (ctx, live) = mark_graph(sql).await;
    let baked = live.bake(&ctx.state()).await.unwrap();
    let decoded = ChartGraph::decode(&baked.encode().await.unwrap().bytes, &ctx.state()).unwrap();
    for (name, graph) in [("live", &live), ("baked", &baked), ("decoded", &decoded)] {
        let empty = BTreeMap::new();
        // Use a fresh input so the warmup cannot hit cached initial results.
        graph
            .update(vec![batch_for(Some(-1))], None, true, &empty)
            .await
            .unwrap();
        graph.run(&empty, None).await.unwrap();
        let mut total = Counts::default();
        for n in [Some(1), Some(10), Some(300), None] {
            graph
                .update(vec![batch_for(n)], None, true, &empty)
                .await
                .unwrap();
            let (rows, work) = measure_work(graph.run(&empty, None)).await;
            let rows = rows.unwrap();
            total.execute += work.execute;
            total.prepare += work.prepare;
            total.physical += work.physical;
            let column = rows[0][0].column(0);
            let charts =
                avenger_chart::charts_from_arrow(column, avenger_chart::Decode::Auto).unwrap();
            let chart = charts[0].as_ref().unwrap();
            let ids = chart.tables()[0].column(0).as_primitive::<Int64Type>();
            assert!(
                ids.iter().eq((1..=n.unwrap_or_default()).map(Some)),
                "{name}, cutoff {n:?}"
            );
        }
        assert!(graph.fallbacks().is_empty(), "{:?}", graph.fallbacks());
        assert_eq!(total.execute, 4, "{name}: {total:?}");
        assert_eq!(total.prepare, 0, "{name}: {total:?}");
        // Retained tables can require a physical rebuild in baked graphs.
        if name == "live" {
            assert_eq!(total.physical, 0, "{total:?}");
        }
    }
}

/// Canvas text channels bind late while bare color channels (`fill => if(game.phase = ...)`) only
/// early-bind the accessed struct field (`game.phase`), so changing unrelated struct fields such
/// as `game.scroll_offset` and `game.score` never replans the mark.
#[tokio::test]
async fn mark_late_binding_and_struct_field_early_substitution() {
    let sql = "DECLARE game STRUCT<phase STRING, score INT64, scroll_offset FLOAT64> DEFAULT STRUCT('playing' AS phase, 0 AS score, 0.0 AS scroll_offset);
         FROM one_row
         |> AGGREGATE mark_canvas_text(
                x => 10.0,
                y => 20.0,
                text => concat('Score ', CAST(game.score AS STRING)),
                fill => if(game.phase = 'over', '#f87171', '#facc15'),
                coord => canvas(view_box => [100.0, 100.0]),
            ) AS chart;";
    let game_type = DataType::Struct(
        vec![
            Arc::new(Field::new("phase", DataType::Utf8View, true)),
            Arc::new(Field::new("score", DataType::Int64, true)),
            Arc::new(Field::new("scroll_offset", DataType::Float64, true)),
        ]
        .into(),
    );
    let game_val = |phase: &str, score: i64, scroll: f64| {
        ScalarValue::from(vec![
            ("phase", ScalarValue::from(phase)),
            ("score", ScalarValue::from(score)),
            ("scroll_offset", ScalarValue::from(scroll)),
        ])
        .cast_to(&game_type)
        .unwrap()
    };
    let (_, graph) = mark_graph(sql).await;
    let empty = BTreeMap::new();
    // Warm up on `playing`.
    graph
        .update(
            vec![scalar_batch("game", &game_val("playing", 1, 1.0))],
            None,
            true,
            &empty,
        )
        .await
        .unwrap();
    graph.run(&empty, None).await.unwrap();

    // Changing `score` (late channel) and `scroll_offset` (unused) must not replan.
    let mut total = Counts::default();
    for (score, scroll) in [(2, 2.5), (3, 5.0), (10, 99.5)] {
        graph
            .update(
                vec![scalar_batch("game", &game_val("playing", score, scroll))],
                None,
                true,
                &empty,
            )
            .await
            .unwrap();
        let (rows, work) = measure_work(graph.run(&empty, None)).await;
        rows.unwrap();
        total.prepare += work.prepare;
        total.physical += work.physical;
    }
    assert!(graph.fallbacks().is_empty(), "{:?}", graph.fallbacks());
    assert_eq!(total.prepare, 0, "unexpected replan: {total:?}");
    assert_eq!(total.physical, 0, "unexpected physical rebuild: {total:?}");

    // Switching `phase` to `'over'` prepares once for the new fill color, then reuses cleanly.
    graph
        .update(
            vec![scalar_batch("game", &game_val("over", 10, 100.0))],
            None,
            true,
            &empty,
        )
        .await
        .unwrap();
    graph.run(&empty, None).await.unwrap();
    graph
        .update(
            vec![scalar_batch("game", &game_val("over", 11, 101.0))],
            None,
            true,
            &empty,
        )
        .await
        .unwrap();
    let (rows, work) = measure_work(graph.run(&empty, None)).await;
    rows.unwrap();
    assert_eq!(work.prepare, 0);
    assert_eq!(work.physical, 0);
}
