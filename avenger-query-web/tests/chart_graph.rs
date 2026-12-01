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
