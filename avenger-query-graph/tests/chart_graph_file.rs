//! The files of baked graphs that are checked in, as avenger-sql-project's tests of chart graphs
//! wrote them, load and run, and build the charts that the project's runs built, so a change of
//! the file's format or of the codec of its plans shows here. The file of a brushed chart and its
//! chart for a brush are `tests/baselines/chart_graph/bars.graph` and
//! `tests/baselines/chart_graph/bars-brushed.chart`. The file of a document whose widget sets
//! the variable `bins` and the chart of its second cell for `bins` at 8 are
//! `tests/baselines/chart_graph/bins.graph` and `tests/baselines/chart_graph/bins-8.chart`. Those
//! tests write them to `tests/output/`.

use std::{collections::BTreeMap, sync::Arc};

use avenger_query_graph::chart_graph::ChartGraph;
use avenger_selection::{Clause, Condition};
use datafusion::{
    arrow::array::{AsArray, Int64Array, RecordBatch},
    scalar::ScalarValue,
};

const FILE: &[u8] = include_bytes!("baselines/chart_graph/bars.graph");
const BRUSHED: &[u8] = include_bytes!("baselines/chart_graph/bars-brushed.chart");
const BINS: &[u8] = include_bytes!("baselines/chart_graph/bins.graph");
const BINS_8: &[u8] = include_bytes!("baselines/chart_graph/bins-8.chart");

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

#[tokio::test]
async fn a_checked_in_file_runs() {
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

/// The checked-in file of a document with a widget of the variable `bins` builds, for `bins` at
/// 8, the chart that the project's test built: of a chart that reads the variable in a filter and
/// in the option of a transform, whose call of a mark travels as its declaration. The chart of
/// the widget itself stays as it is.
#[tokio::test]
async fn a_checked_in_file_follows_its_variable() {
    let session = avenger_sql::bake::baked_session().unwrap();
    let graph = ChartGraph::decode(BINS, &session.state()).unwrap();
    let read: Vec<String> = graph.variable_reads().into_iter().collect();
    assert_eq!(read, ["bins"]);
    let first = graph
        .run(&BTreeMap::new(), &BTreeMap::new(), None)
        .await
        .unwrap();
    let moved = BTreeMap::from([("bins".to_string(), ScalarValue::from(8_i64))]);
    let moved = graph.run(&BTreeMap::new(), &moved, None).await.unwrap();
    assert_eq!(chart(&moved[1]), BINS_8);
    assert_ne!(chart(&first[1]), BINS_8);
    assert_eq!(chart(&moved[0]), chart(&first[0]));
}
