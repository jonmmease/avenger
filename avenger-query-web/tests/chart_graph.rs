//! The files of the baked graphs of real charts load and run in a baked graph's session, natively
//! and, under `wasm-pack test`, in a browser, and build the charts that the project's runs built:
//! for a brush, and for a value of the variable of a widget. The files and the charts are
//! avenger-query-graph's baselines: `tests/baselines/chart_graph/bars.graph` with
//! `tests/baselines/chart_graph/bars-brushed.chart`, and `tests/baselines/chart_graph/bins.graph`
//! with `tests/baselines/chart_graph/bins-8.chart`, the chart of the graph's second output for
//! the variable `bins` at 8.

use std::{collections::BTreeMap, sync::Arc};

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

fn brushed() -> BTreeMap<String, Vec<Clause>> {
    let clause = Clause::new("scatter").condition(Condition::Range {
        column: "v".into(),
        channel: None,
        ends: Arc::new(Int64Array::from(vec![2, 3])),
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
    let moved = BTreeMap::from([("bins".to_string(), ScalarValue::from(8_i64))]);
    let moved = graph.run(&BTreeMap::new(), &moved, None).await.unwrap();
    assert_eq!(chart(&moved[1]), BINS_8);
    assert_ne!(chart(&first[1]), BINS_8);
    // The chart of the widget alone keeps its rows.
    assert_eq!(chart(&moved[0]), chart(&first[0]));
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
        let first = session.inputs().run().await.unwrap();
        // The focus of the view 1 is new, and the graph reads its selection, so the page runs
        // the graph, which changes no chart.
        let (_, focused) = focus();
        assert!(session.focused(1, Some(focused.clone())).unwrap());
        assert!(!session.focused(1, Some(focused.clone())).unwrap());
        assert_eq!(
            rows(&session.inputs().run().await.unwrap()[0]),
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
            let rolled = session.inputs().run().await.unwrap();
            let expected = Some(direct(with_cells).await);
            assert_eq!(rows(&rolled[0]), rows(&expected), "{low} to {high}");
        }
        // The pointer leaves the view: the session holds no focus, and its clause keeps the
        // cells that the focus gave it, so the chart stays the same.
        let before = rows(&session.inputs().run().await.unwrap()[0]);
        let none = SelectionFocus::to_message(None)
            .unwrap()
            .to_bytes()
            .unwrap();
        assert!(!session.focused(1, Some(none.to_vec())).unwrap());
        assert!(session.focus().is_none());
        assert_eq!(rows(&session.inputs().run().await.unwrap()[0]), before);
        // The same change again, without a focus, keeps the cells of the clause that the
        // session holds.
        let (bytes, _) = change(0, 10);
        session.change(bytes).unwrap();
        assert_eq!(rows(&session.inputs().run().await.unwrap()[0]), before);
        // A session without a focus selects by the ends of the box, which hold the row on its
        // far edge.
        let mut plain = GraphSession::new(FILE).unwrap();
        let (bytes, _) = change(2, 3);
        plain.change(bytes).unwrap();
        let exact = plain.inputs().run().await.unwrap();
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
}
