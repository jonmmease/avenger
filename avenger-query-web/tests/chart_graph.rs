//! The files of the baked graphs of real charts load and run in a baked graph's session, natively
//! and, under `wasm-pack test`, in a browser, and build the charts that the project's runs built:
//! for a brush, and for a value of the variable of a widget. The files and the charts are
//! avenger-query-graph's baselines: `tests/baselines/chart_graph/bars.graph` with
//! `tests/baselines/chart_graph/bars-brushed.chart`, and `tests/baselines/chart_graph/bins.graph`
//! with `tests/baselines/chart_graph/bins-8.chart`, the chart of the graph's second output for
//! the variable `bins` at 8. The file `tests/baselines/chart_graph/events.graph` is of a document
//! whose three cells read the events: through a value, through a temporary table, and in a chart
//! of the events. It follows the frames of events that a view gives. The file
//! `tests/baselines/chart_graph/counter.graph` is of a document whose `SET` with a schedule
//! counts the runs of its period, and `tests/baselines/chart_graph/counter-2.chart` is its chart
//! after two runs. The file `tests/baselines/chart_graph/steps.graph` is of a document whose
//! temporary table with a schedule adds a row at each run of its period, up to three.
//! Only a browser runs it, since the tests of avenger-sql-project run the graph of the same
//! file natively.

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use arrow::array::{AsArray, Int64Array, RecordBatch};
use avenger_query_graph::chart_graph::ChartGraph;
use avenger_selection::{Clause, Condition};
use datafusion_common::ScalarValue;

#[cfg(target_arch = "wasm32")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

const FILE: &[u8] =
    include_bytes!("../../avenger-query-graph/tests/baselines/chart_graph/bars.graph");
const BRUSHED: &[u8] =
    include_bytes!("../../avenger-query-graph/tests/baselines/chart_graph/bars-brushed.chart");
const BINS: &[u8] =
    include_bytes!("../../avenger-query-graph/tests/baselines/chart_graph/bins.graph");
const BINS_8: &[u8] =
    include_bytes!("../../avenger-query-graph/tests/baselines/chart_graph/bins-8.chart");

const EVENTS: &[u8] =
    include_bytes!("../../avenger-query-graph/tests/baselines/chart_graph/events.graph");

const COUNTER: &[u8] =
    include_bytes!("../../avenger-query-graph/tests/baselines/chart_graph/counter.graph");
const COUNTER_2: &[u8] =
    include_bytes!("../../avenger-query-graph/tests/baselines/chart_graph/counter-2.chart");

#[cfg(target_arch = "wasm32")]
const STEPS: &[u8] =
    include_bytes!("../../avenger-query-graph/tests/baselines/chart_graph/steps.graph");

/// The graph of a document with a temporary table with a schedule holds the rows of the table:
/// none until its first period ends, which starts at the first tick, and those of the table's
/// query at each tick where its period ends, which reads the rows of the tick before.
#[cfg(target_arch = "wasm32")]
async fn steps() {
    use avenger_query_graph::chart_graph::NextTick;
    let session = avenger_sql::bake::baked_session().unwrap();
    let graph = ChartGraph::decode(STEPS, &session.state()).unwrap();
    let second = Duration::from_secs;
    // The period has no start before the first tick, so the graph wants a tick at once.
    assert_eq!(graph.next_tick(), Some(NextTick::At(second(0))));
    let (clauses, values) = (BTreeMap::new(), BTreeMap::new());
    let rows = |graph: &ChartGraph| {
        let graph = graph.clone();
        async move {
            let ran = graph.run(&BTreeMap::new(), &BTreeMap::new(), None).await;
            let batches = ran.unwrap().remove(0);
            let cells = batches.iter().flat_map(|batch| {
                let column = batch
                    .column(0)
                    .as_primitive::<arrow::datatypes::Int64Type>();
                column.values().to_vec()
            });
            cells.collect::<Vec<i64>>()
        }
    };
    // The start runs no statement of a period.
    for _ in 0..2 {
        assert_eq!(rows(&graph).await, [0_i64; 0]);
    }
    // The period starts at the first tick, which runs nothing.
    assert!(!graph.tick(second(0), &clauses, &values).await.unwrap());
    assert_eq!(rows(&graph).await, [0_i64; 0]);
    assert_eq!(graph.next_tick(), Some(NextTick::At(second(1))));
    assert!(graph.tick(second(1), &clauses, &values).await.unwrap());
    assert_eq!(rows(&graph).await, [0]);
    assert!(graph.tick(second(2), &clauses, &values).await.unwrap());
    assert_eq!(rows(&graph).await, [0, 1]);
    assert!(graph.tick(second(3), &clauses, &values).await.unwrap());
    assert_eq!(rows(&graph).await, [0, 1, 2]);
    assert!(!graph.tick(second(4), &clauses, &values).await.unwrap());
    assert!(graph.fallbacks().is_empty());
}

/// The graph of a document with a counter of a period first runs the counter when its first
/// period ends, and then at each tick where its period ends and at no run between.
async fn counts() {
    let session = avenger_sql::bake::baked_session().unwrap();
    let graph = ChartGraph::decode(COUNTER, &session.state()).unwrap();
    let value = |graph: &ChartGraph| graph.scheduled_values()["n"].clone();
    assert_eq!(value(&graph), ScalarValue::from(0_i64));
    let first = charts(&graph).await;
    assert_eq!(value(&graph), ScalarValue::from(0_i64));
    assert_eq!(charts(&graph).await, first);
    assert_ne!(first[0], COUNTER_2);
    let (clauses, values) = (BTreeMap::new(), BTreeMap::new());
    // The period starts at the first tick, and a tick before its end runs nothing.
    for early in [0, 999] {
        let early = Duration::from_millis(early);
        assert!(!graph.tick(early, &clauses, &values).await.unwrap());
        assert_eq!(value(&graph), ScalarValue::from(0_i64));
    }
    for period in 1..=2 {
        let at = Duration::from_secs(period);
        assert!(graph.tick(at, &clauses, &values).await.unwrap());
    }
    for _ in 0..2 {
        assert_eq!(charts(&graph).await[0], COUNTER_2);
        assert_eq!(value(&graph), ScalarValue::from(2_i64));
    }
}

/// The rows of the events of clicks on the bars of the keys `keys`, each after a move, as a view
/// captures them: a frame of the move, then a frame of the press, the release, and the click.
fn clicks(keys: &[&str]) -> Vec<Vec<avenger_chart::events::Event>> {
    use avenger_chart::events::{types, Event};
    let event = |at: usize, ty: &str, key: Option<&str>| Event {
        ts: at as i64 * 16_667,
        ty: ty.to_string(),
        px: Some(10.0 * at as f64),
        py: Some(20.0),
        mark_id: key.map(|_| "bars".to_string()),
        instance: key.map(|_| 0),
        key_texts: key.iter().map(|key| Some(key.to_string())).collect(),
        plot_marks: vec![Some("bars".to_string())],
        inverted_texts: vec![None, None],
        ..Event::default()
    };
    let mut frames = Vec::new();
    for (at, key) in keys.iter().enumerate() {
        frames.push(vec![event(at, types::CURSOR_MOVED, None)]);
        frames.push(vec![
            event(at, types::MOUSE_DOWN, Some(key)),
            event(at, types::MOUSE_UP, Some(key)),
            event(at, types::CLICK, Some(key)),
        ]);
    }
    frames
}

/// The charts of the outputs of `graph`, for no clause and the first values of its variables.
async fn charts(graph: &ChartGraph) -> Vec<Vec<u8>> {
    let ran = graph
        .run(&BTreeMap::new(), &BTreeMap::new(), None)
        .await
        .unwrap();
    ran.iter().map(|batches| chart(batches)).collect()
}

/// The graph of a document whose cells read the events follows the frames: a move changes no
/// chart, and each click on another bar changes the three charts.
async fn follows_events() {
    let session = avenger_sql::bake::baked_session().unwrap();
    let graph = ChartGraph::decode(EVENTS, &session.state()).unwrap();
    assert!(graph.reads_events());
    let mut last = charts(&graph).await;
    for (at, rows) in clicks(&["a", "b", "c"]).iter().enumerate() {
        let changed = (graph
            .update(
                vec![avenger_chart::events::frame(rows)],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await)
            .unwrap();
        let now = charts(&graph).await;
        // A frame of a move, then a frame of a click.
        assert_eq!(changed, at % 2 == 1);
        for (now, last) in now.iter().zip(&last) {
            assert_eq!(now != last, changed);
        }
        last = now;
    }
}

fn brushed() -> BTreeMap<String, Vec<Clause>> {
    let clause = Clause::new("scatter").condition(Condition::Range {
        column: "v".into(),
        channel: None,
        ends: Arc::new(Int64Array::from(vec![2, 3])),
        exclude_start: false,
        exclude_end: false,
        cells: None,
    });
    BTreeMap::from([("brush".to_string(), vec![clause])])
}

fn chart(batches: &[RecordBatch]) -> Vec<u8> {
    batches[0].column(0).as_binary_view().value(0).to_vec()
}

async fn runs() {
    let session = avenger_sql::bake::baked_session().unwrap();
    let graph = ChartGraph::decode(FILE, &session.state()).unwrap();
    let empty = graph
        .run(&BTreeMap::new(), &BTreeMap::new(), None)
        .await
        .unwrap();
    let brushed = graph.run(&brushed(), &BTreeMap::new(), None).await.unwrap();
    assert_eq!(chart(&brushed[0]), BRUSHED);
    assert_ne!(chart(&empty[0]), BRUSHED);
}

fn text_event(ty: &str, id: &str, text: &str) -> avenger_chart::events::Event {
    let mark = format!("{id}.editor");
    avenger_chart::events::Event {
        ty: ty.into(),
        mark_id: Some(mark.clone()),
        plot_marks: vec![Some(mark)],
        key_texts: vec![Some(text.into())],
        ..Default::default()
    }
}

fn encode_frame(events: &[avenger_chart::events::Event]) -> Vec<u8> {
    let batch = avenger_chart::events::frame(events);
    let mut bytes = Vec::new();
    let mut writer =
        arrow::ipc::writer::StreamWriter::try_new(&mut bytes, &batch.schema()).unwrap();
    writer.write(&batch).unwrap();
    writer.finish().unwrap();
    bytes
}

/// The graph of a document whose widget sets `bins` follows the variable: its second chart
/// reads `bins` in a filter and in the option of a transform, and its mark travels as its
/// declaration, which the session binds once the run bound the variable.
async fn follows() {
    let session = avenger_sql::bake::baked_session().unwrap();
    let graph = ChartGraph::decode(BINS, &session.state()).unwrap();
    let first = graph
        .run(&BTreeMap::new(), &BTreeMap::new(), None)
        .await
        .unwrap();
    graph
        .update(
            vec![avenger_chart::events::frame(&[text_event(
                avenger_chart::events::types::INPUT,
                "bins",
                "8",
            )])],
            None,
            false,
            &BTreeMap::new(),
            &BTreeMap::new(),
        )
        .await
        .unwrap();
    let moved = graph
        .run(&BTreeMap::new(), &BTreeMap::new(), None)
        .await
        .unwrap();
    assert_eq!(chart(&moved[1]), BINS_8);
    assert_ne!(chart(&first[1]), BINS_8);
}

#[cfg(not(target_arch = "wasm32"))]
#[tokio::test]
async fn a_graph_s_file_runs_natively() {
    runs().await;
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen_test::wasm_bindgen_test]
async fn a_graph_s_file_runs_in_a_browser() {
    runs().await;
}

#[cfg(not(target_arch = "wasm32"))]
#[tokio::test]
async fn a_graph_s_file_follows_its_variable_natively() {
    follows().await;
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen_test::wasm_bindgen_test]
async fn a_graph_s_file_follows_its_variable_in_a_browser() {
    follows().await;
}

#[cfg(not(target_arch = "wasm32"))]
#[tokio::test]
async fn a_graph_s_file_follows_the_events_natively() {
    follows_events().await;
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen_test::wasm_bindgen_test]
async fn a_graph_s_file_follows_the_events_in_a_browser() {
    follows_events().await;
}

#[cfg(not(target_arch = "wasm32"))]
#[tokio::test]
async fn a_graph_s_file_counts_its_ticks_natively() {
    counts().await;
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen_test::wasm_bindgen_test]
async fn a_graph_s_file_counts_its_ticks_in_a_browser() {
    counts().await;
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen_test::wasm_bindgen_test]
async fn a_graph_s_file_steps_its_table_in_a_browser() {
    steps().await;
}

/// The first output edits a string and counts submissions via its `on_submit` stream.
/// The other two read `guess` and `attempts`. Repeated and batched submissions advance
/// the counter while preserving the submitted string.
#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), tokio::test)]
async fn text_input_reports_survive_batching_in_a_saved_page() {
    use avenger_query_web::GraphSession;
    let session = GraphSession::new(include_bytes!(
        "../../avenger-query-graph/tests/baselines/chart_graph/text-input.graph"
    ))
    .unwrap();
    let submit = |text: &str| {
        encode_frame(&[text_event(
            avenger_chart::events::types::SUBMIT,
            "field",
            text,
        )])
    };
    let initial = session.inputs().run().await.unwrap().charts;
    assert!(initial[0].is_some());
    let f1 = submit("apple");
    assert!(session
        .update([f1.as_slice()], None, false)
        .unwrap()
        .run()
        .await
        .unwrap());
    let first = session.inputs().run().await.unwrap().charts;
    assert_ne!(initial[1], first[1]);
    assert_ne!(initial[2], first[2]);
    let f2 = submit("apple");
    assert!(session
        .update([f2.as_slice()], None, false)
        .unwrap()
        .run()
        .await
        .unwrap());
    let repeat = session.inputs().run().await.unwrap().charts;
    assert_eq!(first[1], repeat[1]);
    assert_ne!(first[2], repeat[2]);
    let f3 = submit("pear");
    let f4 = submit("pear");
    assert!(session
        .update([f3.as_slice(), f4.as_slice()], None, false)
        .unwrap()
        .run()
        .await
        .unwrap());
    let batched = session.inputs().run().await.unwrap().charts;
    assert_ne!(repeat[1], batched[1]);
    assert_ne!(repeat[2], batched[2]);
}

/// The session of a page takes the focus of a view and its changes as the bytes that the view
/// reports, and answers the moves of the brush from the cells of the focus, with the charts of
/// the runs without one.
#[cfg(not(target_arch = "wasm32"))]
mod session {
    use std::sync::Arc;

    use arrow::array::{Float64Array, Int64Array};
    use avenger_chart::{
        proto::Channel,
        resolve::{Id, Identity},
    };
    use avenger_chart_app::{ChartChange, FocusDimension, SelectionFocus};
    use avenger_query_web::GraphSession;
    use avenger_scales::scales::{linear::LinearScale, ConfiguredScale, ScaleConfig};
    use avenger_selection::{Clause, Condition, PixelGrid};

    use super::FILE;

    /// The focus of the box of the mark `scatter` along `v`, in a plot 100 pixels wide over 0 to
    /// 10, with cells of one pixel, as the bytes of its message.
    fn focus() -> (SelectionFocus, Vec<u8>) {
        // A scale as a chart's evaluation builds it, with the options of its type alone.
        let scale = ConfiguredScale {
            scale_impl: Arc::new(LinearScale),
            config: ScaleConfig {
                domain: Arc::new(Float64Array::from(vec![0.0, 10.0])),
                range: Arc::new(Float64Array::from(vec![0.0, 100.0])),
                options: Default::default(),
                context: Default::default(),
            },
        };
        let focus = SelectionFocus {
            selection: "brush".into(),
            owner: Identity {
                id: Id::Given("scatter".into()),
                partition: Default::default(),
            },
            dimensions: vec![FocusDimension {
                column: "v".into(),
                channel: Channel::X,
                grid: Some(PixelGrid::new(scale, 1.0).unwrap()),
            }],
        };
        let bytes = (SelectionFocus::to_message(Some(&focus)).unwrap())
            .to_bytes()
            .unwrap();
        (focus, bytes.to_vec())
    }

    /// A change of the box from `low` to `high`, as the bytes of its message, which holds the
    /// ends of the box and not its cells, and the clauses of the box with its cells.
    fn change(low: i64, high: i64) -> (Vec<u8>, Vec<Clause>) {
        let clause = Clause::new("scatter").condition(Condition::Range {
            column: "v".into(),
            channel: None,
            ends: Arc::new(Int64Array::from(vec![low, high])),
            exclude_start: false,
            exclude_end: false,
            cells: None,
        });
        let change = ChartChange {
            selections: vec![("brush".to_string(), vec![clause.clone()])],
            settled: true,
            ..Default::default()
        };
        let bytes = change.to_message().unwrap().to_bytes().unwrap().to_vec();
        let with_cells = focus().0.focus().unwrap().with_cells(&[clause]);
        (bytes, with_cells)
    }

    /// The rows of the table of the chart of `bytes`, each the text of its values, in order.
    fn rows(bytes: &Option<Vec<u8>>) -> Vec<String> {
        let chart = avenger_chart::Chart::from_bytes(bytes.clone().unwrap()).unwrap();
        let table = &chart.tables()[0];
        let mut rows: Vec<String> = (0..table.num_rows())
            .map(|row| {
                (table.columns().iter())
                    .map(|column| arrow::util::display::array_value_to_string(column, row).unwrap())
                    .collect::<Vec<_>>()
                    .join("|")
            })
            .collect();
        rows.sort();
        rows
    }

    #[tokio::test]
    async fn a_session_answers_the_changes_of_a_view_from_the_cells_of_its_focus() {
        let mut session = GraphSession::new(FILE).unwrap();
        let first = session.inputs().run().await.unwrap().charts;
        // The focus of the view 1 is new, and the graph reads its selection, so the page runs
        // the graph, which changes no chart.
        let (_, focused) = focus();
        assert!(session.focused(1, Some(focused.clone())).unwrap());
        assert!(!session.focused(1, Some(focused.clone())).unwrap());
        assert_eq!(
            rows(&session.inputs().run().await.unwrap().charts[0]),
            rows(&first[0])
        );
        // The direct run of the clauses of a box with its cells, on a graph of its own.
        let direct = |clauses: Vec<Clause>| async move {
            let state = avenger_sql::bake::baked_session().unwrap().state();
            let graph = avenger_query_graph::chart_graph::ChartGraph::decode(FILE, &state).unwrap();
            let clauses = std::collections::BTreeMap::from([("brush".to_string(), clauses)]);
            let ran = (graph.run(&clauses, &Default::default(), None).await).unwrap();
            super::chart(&ran[0])
        };
        for (low, high) in [(2, 3), (1, 4), (0, 10)] {
            let (bytes, with_cells) = change(low, high);
            assert!(session.change(bytes).unwrap());
            let rolled = session.inputs().run().await.unwrap().charts;
            let expected = Some(direct(with_cells).await);
            assert_eq!(rows(&rolled[0]), rows(&expected), "{low} to {high}");
        }
        // The pointer leaves the view: the session holds no focus, and its clause keeps the
        // cells that the focus gave it, so the chart stays the same.
        let before = rows(&session.inputs().run().await.unwrap().charts[0]);
        let none = SelectionFocus::to_message(None)
            .unwrap()
            .to_bytes()
            .unwrap();
        assert!(!session.focused(1, Some(none.to_vec())).unwrap());
        assert!(session.focus().is_none());
        assert_eq!(
            rows(&session.inputs().run().await.unwrap().charts[0]),
            before
        );
        // The same change again, without a focus, keeps the cells of the clause that the
        // session holds.
        let (bytes, _) = change(0, 10);
        session.change(bytes).unwrap();
        assert_eq!(
            rows(&session.inputs().run().await.unwrap().charts[0]),
            before
        );
        // A session without a focus selects by the ends of the box, which hold the row on its
        // far edge.
        let mut plain = GraphSession::new(FILE).unwrap();
        let (bytes, _) = change(2, 3);
        plain.change(bytes).unwrap();
        let exact = plain.inputs().run().await.unwrap().charts;
        assert_eq!(exact[0].as_deref().unwrap(), super::BRUSHED);
        // The focus of another view is the latest, and the report that the first view has none
        // leaves it.
        session.focused(1, Some(focused.clone())).unwrap();
        session.focused(2, Some(focused)).unwrap();
        session.focused(1, None).unwrap();
        assert!(session.focus().is_some());
        session.focused(2, None).unwrap();
        assert!(session.focus().is_none());
    }

    /// The session of a page takes the frames of the events of a view as the bytes that the
    /// view's `onEvents` gives, and its runs then build the charts of a graph that took the
    /// frames themselves. A session of a graph that reads no event takes no frame.
    #[tokio::test]
    async fn a_session_follows_the_frames_of_the_events_of_a_view() {
        use avenger_chart_web::events::frame_bytes;
        let session = GraphSession::new(super::EVENTS).unwrap();
        assert!(session.reads_events());
        let state = avenger_sql::bake::baked_session().unwrap().state();
        let direct = super::ChartGraph::decode(super::EVENTS, &state).unwrap();
        let charts = |session: &GraphSession| {
            let inputs = session.inputs();
            async move {
                let ran = inputs.run().await.unwrap().charts;
                ran.into_iter().map(Option::unwrap).collect::<Vec<_>>()
            }
        };
        let first = charts(&session).await;
        assert_eq!(first, super::charts(&direct).await);
        let mut changes = 0;
        for rows in super::clicks(&["a", "b", "b", "c"]) {
            let bytes = frame_bytes(&rows).unwrap();
            let changed = session
                .update([&bytes[..]], None, false)
                .unwrap()
                .run()
                .await
                .unwrap();
            let frame = avenger_chart::events::frame(&rows);
            assert_eq!(
                direct
                    .update(
                        vec![frame],
                        None,
                        false,
                        &Default::default(),
                        &Default::default()
                    )
                    .await
                    .unwrap(),
                changed
            );
            assert_eq!(charts(&session).await, super::charts(&direct).await);
            changes += usize::from(changed);
        }
        assert_eq!(changes, 4);
        assert_ne!(charts(&session).await, first);
        // The frames of one push apply as the frames of a push each do.
        let frames: Vec<Vec<u8>> = (super::clicks(&["c", "a"]).iter())
            .map(|rows| frame_bytes(rows).unwrap())
            .collect();
        // Transport errors reject the whole envelope before append.
        assert!(session
            .update([frames[0].as_slice(), b"no stream"], None, false)
            .is_err());
        assert_eq!(charts(&session).await, super::charts(&direct).await);
        let push = session
            .update(frames.iter().map(Vec::as_slice), Some(0.), false)
            .unwrap();
        assert!(push.run().await.unwrap());
        for rows in super::clicks(&["c", "a"]) {
            direct
                .update(
                    vec![avenger_chart::events::frame(&rows)],
                    None,
                    false,
                    &Default::default(),
                    &Default::default(),
                )
                .await
                .unwrap();
        }
        assert_eq!(charts(&session).await, super::charts(&direct).await);

        assert!(session.update([&b"no stream"[..]], None, false).is_err());
        let plain = GraphSession::new(FILE).unwrap();
        assert!(!plain.reads_events());
        let bytes = frame_bytes(&super::clicks(&["a"])[0]).unwrap();
        assert!(plain
            .update([&bytes[..]], None, false)
            .unwrap()
            .run()
            .await
            .is_err());
    }

    /// The session of a page tells when its graph next wants a tick, and its ticks, each at a
    /// time of the page, run the statements on a schedule that are due: a counter adds one
    /// at each tick where its period ends, the first of which starts at the first tick, and at
    /// no tick before.
    #[tokio::test]
    async fn a_session_runs_the_ticks_of_its_schedules() {
        let session = GraphSession::new(super::COUNTER).unwrap();
        // The period has no start before the first tick, so the graph wants a tick at once.
        assert!(!session.ticks_each_frame());
        assert_eq!(session.next_tick(), Some(0.0));
        let plain = GraphSession::new(FILE).unwrap();
        assert!(!plain.ticks_each_frame());
        assert_eq!(plain.next_tick(), None);
        let chart = |session: &GraphSession| {
            let inputs = session.inputs();
            async move { inputs.run().await.unwrap().charts.remove(0).unwrap() }
        };
        let first = chart(&session).await;
        assert_ne!(first, super::COUNTER_2);
        // The first tick, at a time of the page as `performance.now()` gives it, starts the
        // period, and runs nothing.
        assert!(!session.tick(5000.0).run().await.unwrap());
        assert_eq!(session.next_tick(), Some(6000.0));
        // A tick before the end of the period, and a time that is no number, which counts
        // as 0.
        for early in [5999.5, f64::NAN, -1.0] {
            assert!(!session.tick(early).run().await.unwrap());
            assert_eq!(chart(&session).await, first);
        }
        assert!(session.tick(6000.0).run().await.unwrap());
        assert_ne!(chart(&session).await, first);
        assert_eq!(session.next_tick(), Some(7000.0));
        assert!(session.tick(7000.0).run().await.unwrap());
        assert_eq!(chart(&session).await, super::COUNTER_2);
        assert_eq!(session.next_tick(), Some(8000.0));
    }
}

/// The fixed input travels as rows. Two dependent tables follow the same
/// widget through a change and back without a timer.
#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), tokio::test)]
async fn a_page_recomputes_held_tables_in_order() {
    let bytes = include_bytes!("../../avenger-query-graph/tests/baselines/chart_graph/held.graph");
    let session = avenger_sql::bake::baked_session().unwrap();
    let graph = ChartGraph::decode(bytes, &session.state()).unwrap();
    assert_eq!(graph.next_tick(), None);
    for bins in [4_i64, 8, 4] {
        graph
            .update(
                vec![avenger_chart::events::frame(&[text_event(
                    avenger_chart::events::types::INPUT,
                    "bins",
                    &bins.to_string(),
                )])],
                None,
                false,
                &BTreeMap::new(),
                &BTreeMap::new(),
            )
            .await
            .unwrap();
        let rows = graph
            .run(&BTreeMap::new(), &BTreeMap::new(), None)
            .await
            .unwrap();
        assert_eq!(
            ScalarValue::try_from_array(rows[0][0].column(0), 0).unwrap(),
            ScalarValue::from((10 + bins) * 2)
        );
    }
    assert!(graph.fallbacks().is_empty());
}

/// The control is read only by a writer. A session opens on its host's value
/// and applies exactly the same clauses and rows after a new input.
#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), tokio::test)]
async fn writer_only_widget_inputs_follow_the_host() {
    let bytes =
        include_bytes!("../../avenger-query-graph/tests/baselines/chart_graph/writers.graph");
    let session = avenger_sql::bake::baked_session().unwrap();
    let graph = ChartGraph::decode(bytes, &session.state()).unwrap();
    for n in [2_i64, 3, 1, 4] {
        graph
            .update(
                vec![avenger_chart::events::frame(&[text_event(
                    avenger_chart::events::types::INPUT,
                    "least",
                    &n.to_string(),
                )])],
                None,
                false,
                &BTreeMap::new(),
                &BTreeMap::new(),
            )
            .await
            .unwrap();
        let pass = graph
            .run_candidate(&BTreeMap::new(), &BTreeMap::new(), None)
            .await
            .unwrap();
        let ids: Vec<_> = pass.batches[1]
            .iter()
            .flat_map(|b| {
                b.column(0)
                    .as_primitive::<arrow::datatypes::Int64Type>()
                    .values()
                    .to_vec()
            })
            .collect();
        assert_eq!(ids, (n..=3).collect::<Vec<_>>());
        assert_eq!(pass.selections()["b"][0].owner, "cutoff");
        assert!(graph.accept(&pass));
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), tokio::test)]
async fn a_page_publishes_only_current_results_even_when_no_chart_bytes_change() {
    use avenger_chart_app::ChartChange;
    use avenger_query_web::{GraphSession, PageRun};
    let bytes =
        include_bytes!("../../avenger-query-graph/tests/baselines/chart_graph/restyle.graph");
    let mut page = GraphSession::new(bytes).unwrap();
    let message = |change: ChartChange| change.to_message().unwrap().to_bytes().unwrap().to_vec();
    let set_n = |n: i64| {
        encode_frame(&[text_event(
            avenger_chart::events::types::INPUT,
            "n",
            &n.to_string(),
        )])
    };
    let read = |run: &PageRun| {
        let message = avenger_chart::ChangeMessage::from_bytes(run.state.clone().unwrap()).unwrap();
        ChartChange::from_message(&message)
            .unwrap()
            .selections
            .remove(0)
            .1
    };
    assert!(page.reads().contains("b"));
    let first = page.inputs().run().await.unwrap();
    assert!(page.accept(&first));
    assert_eq!(first.charts.len(), 3);
    assert!(first.charts.iter().all(Option::is_some));
    let original = read(&first);
    assert_eq!(original[0].owner, "pick");
    let f2 = set_n(2);
    assert!(page
        .update([f2.as_slice()], None, false)
        .unwrap()
        .run()
        .await
        .unwrap());
    let stale_run = page.inputs().run().await.unwrap();
    let f3 = set_n(3);
    assert!(page
        .update([f3.as_slice()], None, false)
        .unwrap()
        .run()
        .await
        .unwrap());
    assert!(!page.accept(&stale_run));
    let current = page.inputs().run().await.unwrap();
    assert!(page.accept(&current));
    assert_eq!(current.charts[1..], first.charts[1..]);
    assert_ne!(read(&current)[0].fingerprint(), original[0].fingerprint());

    let change = |clauses: Vec<Clause>| {
        message(ChartChange {
            selections: vec![("b".into(), clauses)],
            ..Default::default()
        })
    };
    let brush = |owner: &str| {
        let mut clause = original[0].clone();
        clause.owner = owner.into();
        clause
    };
    // Two views write before either sees the other. A stale SQL snapshot
    // and a clear of the first brush must not displace the second.
    assert!(page.change_from(1, change(vec![brush("left")])).unwrap());
    let stale = page.inputs().run().await.unwrap();
    assert!(page
        .change_from(2, change(vec![original[0].clone(), brush("right")]))
        .unwrap());
    assert!(!page.accept(&stale));
    assert!(page.change_from(1, change(vec![])).unwrap());
    let merged = page.inputs().run().await.unwrap();
    assert!(page.accept(&merged));
    let active = read(&merged);
    assert_eq!(active.len(), 2);
    assert!(active.iter().any(|c| c.owner == "right"));
    assert!(active
        .iter()
        .any(|c| c.fingerprint() == read(&current)[0].fingerprint()));
    assert!(!page.change_from(2, change(active)).unwrap());
}

/// The reader has no marks of its own. Its graph still needs the bounds
/// from the tool in the other cell. Regenerate with `bake_range_trace`.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen_test::wasm_bindgen_test]
async fn a_linked_reader_follows_a_range_tool_in_a_browser() {
    use avenger_chart::events::{frame, Event};
    let session = avenger_sql::bake::baked_session().unwrap();
    let graph = ChartGraph::decode(
        include_bytes!("../../avenger-query-graph/tests/baselines/chart_graph/range-reader.graph"),
        &session.state(),
    )
    .unwrap();
    let run = || async {
        graph
            .run(&BTreeMap::new(), &BTreeMap::new(), None)
            .await
            .unwrap()
    };
    assert_eq!(run().await[0][0].num_rows(), 4);
    for (ty, x) in [("mouse_down", 4200), ("mouse_up", 3300)] {
        graph
            .update(
                vec![frame(&[Event {
                    ty: ty.into(),
                    button: Some("left".into()),
                    px: Some(f64::from(x - 3000) / 5.),
                    py: Some(20.),
                    plot_marks: vec![Some("mass.probe".into())],
                    inverted_texts: vec![Some(x.to_string()), Some("1".into())],
                    ..Default::default()
                }])],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
    }
    let rows = run().await;
    let ids = rows[0][0]
        .column(0)
        .as_any()
        .downcast_ref::<Int64Array>()
        .unwrap();
    assert_eq!(ids.values().as_ref(), [1, 2]);
}

/// Both readers are in separate cells from the grouped tool. See `bake_range_trace`.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen_test::wasm_bindgen_test]
async fn a_linked_reader_keeps_sibling_filters_in_a_browser() {
    use avenger_chart::events::{frame, Event};
    let session = avenger_sql::bake::baked_session().unwrap();
    let graph = ChartGraph::decode(
        include_bytes!("../../avenger-query-graph/tests/baselines/chart_graph/panel-reader.graph"),
        &session.state(),
    )
    .unwrap();
    let run = || async {
        graph
            .run(&BTreeMap::new(), &BTreeMap::new(), None)
            .await
            .unwrap()
    };
    assert_eq!(run().await[0][0].num_rows(), 4);
    for (i, (name, ty, x)) in [
        ("Biscoe", "mouse_down", 3300),
        ("Biscoe", "mouse_up", 4200),
        ("Dream", "mouse_down", 3800),
        ("Dream", "mouse_up", 5100),
        ("Biscoe", "double_click", 4000),
    ]
    .into_iter()
    .enumerate()
    {
        let panel = avenger_chart::resolve::Identity::given(
            "",
            BTreeMap::from([(
                "island".to_owned(),
                Arc::new(arrow::array::StringViewArray::from(vec![name])) as arrow::array::ArrayRef,
            )]),
        );
        graph
            .update(
                vec![frame(&[Event {
                    ty: ty.into(),
                    button: Some("left".into()),
                    panel: Some(panel.panel_key()),
                    ts: i as i64 * 16667,
                    px: Some(f64::from(x - 3000) / 5.),
                    py: Some(20.),
                    plot_marks: vec![Some("mass.probe".into())],
                    inverted_texts: vec![Some(x.to_string()), Some("1".into())],
                    ..Default::default()
                }])],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
        let rows = run().await;
        let ids = |i: usize| {
            rows[i]
                .iter()
                .flat_map(|b| {
                    b.column(0)
                        .as_primitive::<arrow::datatypes::Int64Type>()
                        .values()
                        .to_vec()
                })
                .collect::<Vec<_>>()
        };
        match i {
            1 => {
                assert_eq!(ids(0), [1, 2]);
                assert_eq!(ids(1), [1, 2, 3]);
            }
            3 => {
                assert_eq!(ids(0), [2]);
                assert_eq!(ids(1), [2, 3]);
            }
            4 => {
                assert_eq!(ids(0), [2, 3, 4]);
                assert_eq!(ids(1), [2, 3, 4]);
            }
            _ => {}
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), tokio::test)]
async fn interval_families_survive_ticks() {
    let session = avenger_sql::bake::baked_session().unwrap();
    let bytes =
        include_bytes!("../../avenger-query-graph/tests/baselines/chart_graph/intervals.graph");
    let graph = ChartGraph::decode(bytes, &session.state()).unwrap();
    let (clauses, values) = (BTreeMap::new(), BTreeMap::new());
    for n in 0..=2 {
        graph
            .tick(Duration::from_secs(n), &clauses, &values)
            .await
            .unwrap();
        graph.run(&clauses, &values, None).await.unwrap();
    }
    assert_eq!(
        graph.scheduled_values()["d"],
        ScalarValue::DurationMicrosecond(Some(259_200_000_000))
    );
    assert_eq!(
        graph.scheduled_values()["m"],
        ScalarValue::IntervalYearMonth(Some(2))
    );
}
