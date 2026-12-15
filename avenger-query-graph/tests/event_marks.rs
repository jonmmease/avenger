//! Reads of `avenger.events` that hold the fields of marks, in a live chart graph: the casts of
//! the text of the log are stages before a front, so such a read splits, and it has the batch
//! plan's rows after every frame of a log whose rows the test writes, also where the mark is of
//! a statement below the read, and where the read holds the key of a facet.

mod common;

use std::sync::Arc;

use avenger_chart::events::{self, Event};
use avenger_sql::{
    analysis::{analyze, Analysis, Options, StatementPlan},
    catalog::MemoryCatalog,
    library::Library,
};
use avenger_streaming::EventLog;
use common::{
    events::{batch_rows, chart_rows, charts, context, Random},
    store,
};
use datafusion::{
    arrow::{
        array::{Float64Array, Int64Array, RecordBatch, StringArray},
        datatypes::{DataType, Field, Schema},
    },
    datasource::MemTable,
    logical_expr::LogicalPlan,
};

/// The table `items`, of `(id, label, x, y)`, whose marks the scripts draw.
fn items() -> Arc<MemTable> {
    let schema = Arc::new(Schema::new(vec![
        Field::new("id", DataType::Int64, false),
        Field::new("label", DataType::Utf8, false),
        Field::new("x", DataType::Float64, false),
        Field::new("y", DataType::Float64, false),
    ]));
    let batch = RecordBatch::try_new(
        schema.clone(),
        vec![
            Arc::new(Int64Array::from(vec![1, 2, 3, 4])),
            Arc::new(StringArray::from(vec!["one", "two", "three", "four"])),
            Arc::new(Float64Array::from(vec![10.0, 20.0, 30.0, 40.0])),
            Arc::new(Float64Array::from(vec![4.0, 3.0, 2.0, 1.0])),
        ],
    )
    .unwrap();
    Arc::new(MemTable::try_new(schema, vec![vec![batch]]).unwrap())
}

/// Dots and crumbs of the items, each with the key `id`.
const MARKS: &str = "\
FROM items |> AGGREGATE mark_symbol(x => x, y => y, id => 'dots', keys => ['id']) AS chart;
FROM items |> AGGREGATE mark_text(x => x, text => label, id => 'crumbs', keys => ['id']) AS chart;
";

/// The analysis of `script` over `log` as `avenger.events`, which has no error and no warning.
fn analysis(script: &str, log: &EventLog) -> Analysis {
    let catalog = MemoryCatalog::new()
        .with_table(&["items"], items())
        .with_table(&["avenger", "events"], log.table());
    let parse = avenger_sql_syntax::parse(script);
    assert!(parse.ok(), "{script}: {:?}", parse.diagnostics());
    let analysis = analyze(
        &parse.syntax(),
        &catalog,
        &Library::new(),
        &Options::default(),
    );
    assert!(
        analysis.diagnostics.is_empty(),
        "{script}: {:?}",
        analysis.diagnostics
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
    analysis
}

/// The plan of the last query of `script` over `log` as `avenger.events`.
fn plan(script: &str, log: &EventLog) -> LogicalPlan {
    analysis(script, log).plan.expect("a plan")
}

/// A session of presses, moves, releases, and clicks over a plot of the dots and of a layer
/// without an `id`, and over the crumbs outside it, in frames of 1 to 5 events.
fn frames(count: usize, seed: u64) -> Vec<RecordBatch> {
    let mut random = Random(seed);
    let mut frames = Vec::new();
    let mut frame = Vec::new();
    let mut size = 1 + random.below(5) as usize;
    for at in 0..count {
        let ty = match random.below(8) {
            0 => events::types::MOUSE_DOWN,
            1 => events::types::MOUSE_UP,
            2 | 3 => events::types::CLICK,
            _ => events::types::CURSOR_MOVED,
        };
        // An event on a dot, on a crumb, in the plot of the dots on no instance, or outside.
        let place = random.below(4);
        let id = Some((1 + random.below(5)).to_string());
        let x = Some(format!("{}", random.unit() * 50.0));
        let y = Some(format!("{}", random.unit() * 5.0));
        let plot = vec![None, Some("dots".to_string())];
        let positions = vec![x.clone(), y.clone(), x, y];
        // The plot of the dots is a panel of the facet `groups`, of the key `label`.
        let label = ["one", "two", "three"][random.below(3) as usize];
        let facets = (
            vec![Some("groups".to_string())],
            vec![Some(label.to_string())],
        );
        let mut event = Event {
            ts: at as i64 * 16_667,
            ty: ty.to_string(),
            px: Some(random.unit() * 800.0),
            py: Some(random.unit() * 600.0),
            ..Event::default()
        };
        match place {
            0 => {
                event.mark_id = Some("dots".to_string());
                event.instance = Some(0);
                event.key_texts = vec![id];
                (event.plot_marks, event.inverted_texts) = (plot, positions);
                (event.plot_facets, event.facet_texts) = facets;
            }
            1 => {
                event.mark_id = Some("crumbs".to_string());
                event.instance = Some(0);
                event.key_texts = vec![id];
                event.plot_marks = vec![Some("crumbs".to_string())];
                event.inverted_texts = vec![None, None];
            }
            2 => {
                (event.plot_marks, event.inverted_texts) = (plot, positions);
                (event.plot_facets, event.facet_texts) = facets;
            }
            _ => {}
        }
        frame.push(event);
        if frame.len() == size {
            frames.push(events::frame(&frame));
            frame.clear();
            size = 1 + random.below(5) as usize;
        }
    }
    if !frame.is_empty() {
        frames.push(events::frame(&frame));
    }
    frames
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_of_the_fields_of_marks_has_the_batch_result_after_every_frame() {
    let queries = [
        // The latest click on a dot, joined to its item by its key.
        "FROM avenger.events
         |> WHERE type = 'click' AND mark_id = 'dots'
         |> ORDER BY seq DESC
         |> LIMIT 1
         |> JOIN items AS i ON i.id = keys.dots.id
         |> SELECT i.label, inverted.dots.x, inverted.dots.y",
        // The latest click on either of two marks of the same keys.
        "FROM avenger.events
         |> WHERE type = 'click' AND mark_id IN ('dots', 'crumbs')
         |> ORDER BY seq DESC
         |> LIMIT 1
         |> SELECT mark_id, COALESCE(keys.dots, keys.crumbs).id AS id",
        // The extent of the latest drag in the plot of the dots, through its scales.
        "FROM avenger.events
         |> WHERE type IN ('mouse_down', 'cursor_moved', 'mouse_up')
         |> MATCH_RECOGNIZE(
              ORDER BY seq
              MEASURES
                FIRST(press.inverted.dots.x) AS x0,
                LAST(drag.inverted.dots.x) AS x1,
                MAX(seq) AS last_seq
              PATTERN (press drag+ release?)
              DEFINE
                press AS type = 'mouse_down' AND inverted.dots IS NOT NULL,
                drag AS type = 'cursor_moved' AND inverted.dots IS NOT NULL,
                release AS type = 'mouse_up'
            )
         |> ORDER BY last_seq DESC
         |> LIMIT 1
         |> SELECT LEAST(x0, x1) AS lo, GREATEST(x0, x1) AS hi",
        // The count of the events on each dot, as the value of a variable reads it.
        "FROM avenger.events
         |> WHERE keys.dots IS NOT NULL
         |> AGGREGATE COUNT(*) AS n, MAX(inverted.dots.x) AS reach GROUP BY keys.dots.id",
    ];
    let ctx = context();
    let mut changes = 0;
    for query in queries {
        for seed in [5u64, 17] {
            let log = EventLog::new(events::schema()).unwrap();
            let plan = plan(&format!("{MARKS}{query}"), &log);
            let graph = charts(&ctx, &store(), &log, vec![plan.clone()]);
            assert_eq!(graph.batch_plans(), [], "{query}");
            let mut previous = batch_rows(&plan, None).await;
            for frame in frames(240, seed) {
                graph.push(frame).await.unwrap();
                let want = batch_rows(&plan, None).await;
                assert_eq!(
                    chart_rows(&graph).await[0],
                    want,
                    "{query}, seed {seed}, at {} events",
                    log.len()
                );
                changes += usize::from(want != previous);
                previous = want;
            }
            assert_eq!(graph.fallbacks(), Vec::<String>::new(), "{query}");
        }
    }
    // The results follow the events: they are not the rows of an empty log.
    assert!(changes > 100, "{changes} changes");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_of_a_mark_below_it_has_the_batch_result_after_every_frame() {
    // The latest click on a dot, which the chart of the dots reads.
    let picked = "FROM avenger.events
         |> WHERE type = 'click' AND mark_id = 'dots'
         |> ORDER BY seq DESC
         |> LIMIT 1
         |> SELECT keys.dots.id";
    let scripts = [
        // The chart reads a typed variable whose `SET` names the mark of the chart.
        format!(
            "DECLARE picked INT64;
             SET picked = ({picked});
             FROM items
             |> WHERE picked IS NULL OR id = picked
             |> AGGREGATE mark_symbol(x => x, y => y, id => 'dots', keys => ['id']) AS chart"
        ),
        // The chart reads a table with columns, behind two tables without columns.
        format!(
            "CREATE TABLE clicks AS ({picked} AS id);
             CREATE TABLE latest AS (FROM clicks |> WHERE id IS NOT NULL);
             CREATE TABLE picked (id INT64) AS (FROM latest);
             CREATE TABLE chart AS (
               FROM items
               |> WHERE id IN (FROM picked |> SELECT id)
               |> AGGREGATE mark_symbol(x => x, y => y, id => 'dots', keys => ['id']) AS chart
             );
             FROM items |> WHERE id IN (FROM picked |> SELECT id) |> SELECT label"
        ),
    ];
    let ctx = context();
    let mut changes = 0;
    for script in &scripts {
        let log = EventLog::new(events::schema()).unwrap();
        let analysis = analysis(script, &log);
        // The plan that reads the events: the value of the `SET`, or the last query.
        let plan = (analysis.statements.iter().rev())
            .find_map(|statement| match &statement.plan {
                StatementPlan::Variable { name, plan, .. } if name == "picked" => Some(plan),
                _ => None,
            })
            .or(analysis.plan.as_ref())
            .expect("a plan")
            .clone();
        // The batch reference expands each producer as a view. The live graph
        // instead evaluates each materialized table in statement order.
        use avenger_query_graph::chart_graph::{ChartTable, Period, TableRows};
        use avenger_sql::analysis::{replace_held, Held};
        use datafusion::{catalog::TableProvider, datasource::ViewTable};
        use std::collections::BTreeMap;
        type Providers = BTreeMap<String, Arc<dyn TableProvider>>;
        fn bind(plan: &LogicalPlan, tables: &Providers) -> LogicalPlan {
            replace_held(plan, |held| match held {
                Held::Rows(read) => tables.get(read.name()).cloned(),
                Held::NewEvents(_) => None,
            })
            .unwrap()
        }
        let (mut batch, mut live) = (Providers::new(), Providers::new());
        let mut tables = Vec::new();
        for (statement, stmt) in analysis.statements.iter().enumerate() {
            let StatementPlan::Table {
                name, plan, schema, ..
            } = &stmt.plan
            else {
                continue;
            };
            // The chart supplies mark metadata. Only its inputs feed the last query.
            if name == "chart" {
                continue;
            }
            let rows = TableRows::new(schema.clone()).unwrap();
            let reference = bind(plan, &batch);
            batch.insert(name.clone(), Arc::new(ViewTable::new(reference, None)));
            let producer = bind(plan, &live);
            live.insert(name.clone(), rows.now());
            tables.push(ChartTable {
                name: name.clone(),
                plan: producer,
                rows,
                statement,
                period: Period::OnChange,
                values: 0,
                enabled: None,
                immediate: false,
                new_events: None,
            });
        }
        let graph = charts(&ctx, &store(), &log, vec![bind(&plan, &live)])
            .with_tables(tables)
            .unwrap();
        let plan = bind(&plan, &batch);
        assert_eq!(graph.batch_plans(), [], "{script}");
        let mut previous = batch_rows(&plan, None).await;
        for frame in frames(240, 23) {
            graph.push(frame).await.unwrap();
            let want = batch_rows(&plan, None).await;
            assert_eq!(chart_rows(&graph).await[0], want, "{script}");
            changes += usize::from(want != previous);
            previous = want;
        }
        assert_eq!(graph.fallbacks(), Vec::<String>::new(), "{script}");
    }
    assert!(changes > 20, "{changes} changes");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_of_the_key_of_a_facet_has_the_batch_result_after_every_frame() {
    // The dots in the panels of a wrap by their labels.
    let panels = "\
FROM items
|> AGGREGATE mark_symbol(x => x, y => y, id => 'dots', keys => ['id']) AS chart GROUP BY label
|> AGGREGATE facet_wrap(chart, label, id => 'groups') AS chart;
";
    let queries = [
        // The latest drag of each panel, through the scales of the dots.
        "FROM avenger.events
         |> WHERE type IN ('mouse_down', 'cursor_moved', 'mouse_up')
         |> EXTEND facet.groups.label AS panel
         |> WHERE panel IS NOT NULL
         |> MATCH_RECOGNIZE(
              PARTITION BY panel
              ORDER BY seq
              MEASURES
                FIRST(press.inverted.dots.x) AS x0,
                LAST(drag.inverted.dots.x) AS x1,
                MAX(seq) AS last_seq
              PATTERN (press drag+ release?)
              DEFINE
                press AS type = 'mouse_down',
                drag AS type = 'cursor_moved',
                release AS type = 'mouse_up'
            )
         |> AGGREGATE MAX(last_seq) AS last_seq, COUNT(*) AS drags GROUP BY panel",
        // A click on a dot sets a field of `keys` and a field of `facet`.
        "FROM avenger.events
         |> WHERE type = 'click' AND mark_id = 'dots'
         |> ORDER BY seq DESC
         |> LIMIT 1
         |> SELECT keys.dots.id, facet.groups.label",
    ];
    let ctx = context();
    let mut changes = 0;
    for query in queries {
        let log = EventLog::new(events::schema()).unwrap();
        let plan = plan(&format!("{panels}{query}"), &log);
        let graph = charts(&ctx, &store(), &log, vec![plan.clone()]);
        assert_eq!(graph.batch_plans(), [], "{query}");
        let mut previous = batch_rows(&plan, None).await;
        for frame in frames(240, 31) {
            graph.push(frame).await.unwrap();
            let want = batch_rows(&plan, None).await;
            assert_eq!(chart_rows(&graph).await[0], want, "{query}");
            changes += usize::from(want != previous);
            previous = want;
        }
        assert_eq!(graph.fallbacks(), Vec::<String>::new(), "{query}");
    }
    assert!(changes > 20, "{changes} changes");
}

#[tokio::test]
async fn canvas_event_positions_survive_baking_with_integer_and_constant_inputs() {
    use avenger_query_graph::chart_graph::ChartGraph;
    let log = EventLog::new(events::schema()).unwrap();
    let sql = "FROM items |> AGGREGATE mark_canvas_symbol(x => id, y => 10, id => 'ball', keys => ['id']) AS chart;
        FROM avenger.events |> WHERE mark_id = 'ball'
        |> ORDER BY seq DESC |> LIMIT 1
        |> SELECT keys.ball.id, inverted.ball.x, inverted.ball.y";
    let plan = plan(sql, &log);
    assert_eq!(plan.schema().field(1).data_type(), &DataType::Float64);
    let live = charts(&context(), &store(), &log, vec![plan]);
    let session = avenger_sql::bake::baked_session().unwrap().state();
    let encoded = live.bake(&session).await.unwrap().encode().await.unwrap();
    let decoded = ChartGraph::decode(&encoded.bytes, &session).unwrap();
    for graph in [&live, &decoded] {
        graph
            .push(events::frame(&[Event {
                ty: events::types::CLICK.into(),
                mark_id: Some("ball".into()),
                instance: Some(0),
                key_texts: vec![Some("2".into())],
                plot_marks: vec![Some("ball".into())],
                inverted_texts: vec![Some("2.25".into()), Some("10.75".into())],
                ..Default::default()
            }]))
            .await
            .unwrap();
        let rows = graph
            .run(&Default::default(), &Default::default(), None)
            .await
            .unwrap();
        let row = &rows[0][0];
        assert_eq!(
            row.column(0)
                .as_any()
                .downcast_ref::<Int64Array>()
                .unwrap()
                .value(0),
            2
        );
        for (index, want) in [(1, 2.25), (2, 10.75)] {
            assert_eq!(
                row.column(index)
                    .as_any()
                    .downcast_ref::<Float64Array>()
                    .unwrap()
                    .value(0),
                want
            );
        }
    }
}

#[tokio::test]
async fn canvas_playfield_tracks_clicks_live_and_after_a_graph_round_trip() {
    use avenger_chart::{charts_from_arrow, Decode};
    use avenger_query_graph::chart_graph::ChartGraph;
    let log = EventLog::new(events::schema()).unwrap();
    let sql = include_str!("../../examples/canvas/playfield.av.sql");
    use avenger_query_graph::chart_graph::{ChartTable, Period, TableRows};
    use avenger_sql::analysis::replace_held;
    let script = analysis(sql, &log);
    let StatementPlan::Table {
        name, schema, plan, ..
    } = &script.statements[0].plan
    else {
        panic!("expected ball_position")
    };
    let rows = TableRows::new(schema.clone()).unwrap();
    let draw = replace_held(script.plan.as_ref().unwrap(), |_| Some(rows.now())).unwrap();
    let live = charts(&context(), &store(), &log, vec![draw])
        .with_tables(vec![ChartTable {
            name: name.clone(),
            plan: plan.clone(),
            rows,
            statement: 0,
            period: Period::OnChange,
            values: 0,
            enabled: None,
            immediate: false,
            new_events: None,
        }])
        .unwrap();
    let session = avenger_sql::bake::baked_session().unwrap().state();
    let encoded = live.bake(&session).await.unwrap().encode().await.unwrap();
    let decoded = ChartGraph::decode(&encoded.bytes, &session).unwrap();
    for graph in [&live, &decoded] {
        for (x, y) in [(120., 60.), (10.5, 99.25), (52., 13.)] {
            if x != 120. {
                graph
                    .push(events::frame(&[Event {
                        ty: events::types::CLICK.into(),
                        plot_marks: vec![None, None, None, Some("ball".into())],
                        inverted_texts: vec![
                            None,
                            None,
                            None,
                            None,
                            None,
                            None,
                            Some(x.to_string()),
                            Some(y.to_string()),
                        ],
                        ..Event::default()
                    }]))
                    .await
                    .unwrap();
            }
            let run = graph
                .run(&Default::default(), &Default::default(), None)
                .await
                .unwrap();
            let charts = charts_from_arrow(run[0][0].column(0).as_ref(), Decode::Auto).unwrap();
            let chart = charts[0].as_ref().unwrap();
            let ball = chart
                .tables()
                .iter()
                .find(|table| table.column_by_name("cx").is_some())
                .unwrap();
            for (name, want) in [("cx", x), ("cy", y)] {
                assert_eq!(
                    ball.column_by_name(name)
                        .unwrap()
                        .as_any()
                        .downcast_ref::<Float64Array>()
                        .unwrap()
                        .value(0),
                    want
                );
            }
        }
    }
}

#[tokio::test]
async fn stack_keys_and_grouped_text_survive_baking() {
    use avenger_chart::{charts_from_arrow, proto::node::Node, Decode};
    use avenger_query_graph::chart_graph::ChartGraph;
    let log = EventLog::new(events::schema()).unwrap();
    let sql="FROM items |> AGGREGATE flex_row(
      layer(mark_canvas_rect(x=>1,y=>1,width=>12,height=>12,interactive=>FALSE),width=>14,height=>14),
      flex(text_box(label), grow => id),padding=>4,id=>'choice',keys=>['id'],interactive=>TRUE
    ) AS item GROUP BY id,label
    |> AGGREGATE flex_wrap_agg(item, wrap_mode => 'column', align_items => 'end' ORDER BY id DESC) AS chart";
    let live = charts(&context(), &store(), &log, vec![plan(sql, &log)]);
    let session = avenger_sql::bake::baked_session().unwrap().state();
    let encoded = live.bake(&session).await.unwrap().encode().await.unwrap();
    let decoded = ChartGraph::decode(&encoded.bytes, &session).unwrap();
    for graph in [&live, &decoded] {
        let run = graph
            .run(&Default::default(), &Default::default(), None)
            .await
            .unwrap();
        let c = charts_from_arrow(run[0][0].column(0).as_ref(), Decode::Auto)
            .unwrap()
            .remove(0)
            .unwrap();
        let Some(Node::Flow(flow)) = &c.root().node else {
            panic!("flow")
        };
        assert_eq!(flow.wrap_mode(), avenger_chart::proto::FlowWrap::Column);
        assert_eq!(flow.align_items(), avenger_chart::proto::StackAlign::End);
        assert_eq!(flow.children.len(), 4);
        for (child, key) in flow.children.iter().zip((1..=4).rev()) {
            let Some(Node::Panel(p)) = &child.node else {
                panic!("stack")
            };
            assert_eq!(
                c.partition_value(&p.key_values[0])
                    .as_any()
                    .downcast_ref::<Int64Array>()
                    .unwrap()
                    .value(0),
                key
            );
            assert_eq!(
                p.tracks[1].size,
                Some(avenger_chart::proto::track::Size::Share(key as f32))
            );
            assert!(matches!(p.children[1].node, Some(Node::Text(_))));
        }
    }
}

#[test]
fn stack_choices_example_binds_the_checkbox_key() {
    let log = EventLog::new(events::schema()).unwrap();
    analysis(include_str!("../../examples/canvas/choices.av.sql"), &log);
}
