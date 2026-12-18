//! The files of baked graphs that are checked in, as avenger-sql-project's tests of chart graphs
//! wrote them, load and run, and build the charts that the project's runs built, so a change of
//! the file's format or of the codec of its plans shows here. The file of a brushed chart and its
//! chart for a brush are `tests/baselines/chart_graph/bars.graph` and
//! `tests/baselines/chart_graph/bars-brushed.chart`. The file of a document whose widget sets
//! the variable `bins` and the chart of its second cell for `bins` at 8 are
//! `tests/baselines/chart_graph/bins.graph` and `tests/baselines/chart_graph/bins-8.chart`. Those
//! tests write them to `tests/output/`.

use std::{collections::BTreeMap, sync::Arc};

use avenger_query_graph::{chart_graph::ChartGraph, proto::ChartGraphFile};
use avenger_selection::{Clause, Condition};
use datafusion::{
    arrow::array::{AsArray, Int64Array, RecordBatch},
    scalar::ScalarValue,
};
use prost::Message;

const FILE: &[u8] = include_bytes!("baselines/chart_graph/bars.graph");
const BRUSHED: &[u8] = include_bytes!("baselines/chart_graph/bars-brushed.chart");
const BINS: &[u8] = include_bytes!("baselines/chart_graph/bins.graph");
const BINS_8: &[u8] = include_bytes!("baselines/chart_graph/bins-8.chart");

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
    let controls = avenger_chart::Chart::from_bytes(chart(&first[0])).unwrap();
    assert_eq!(
        controls.resolve().widgets[0].widget.variable(),
        Some("bins")
    );
    assert_eq!(chart(&moved[0]), chart(&first[0]));
}

#[test]
fn only_the_current_graph_format_is_accepted() {
    let mut file = ChartGraphFile::from_bytes(FILE).unwrap();
    assert_eq!(file.version, 0);
    file.version = 1;
    assert!(ChartGraphFile::from_bytes(&file.encode_to_vec()).is_err());
}

#[test]
fn a_held_table_requires_initial_rows_and_a_unique_name_without_a_timer() {
    let session = avenger_sql::bake::baked_session().unwrap();
    let bytes = include_bytes!("baselines/chart_graph/held.graph");
    let file = ChartGraphFile::from_bytes(bytes).unwrap();
    assert_eq!(file.scheduled.len(), 2);
    assert!(file.scheduled.iter().all(|t| t.on_change));
    ChartGraph::decode(bytes, &session.state()).unwrap();
    for change in 0..3 {
        let mut bad = file.clone();
        match change {
            0 => bad.scheduled[0].first_ipc = None,
            1 => bad.scheduled[0].millis = Some(1000),
            _ => bad.scheduled[1].name = bad.scheduled[0].name.clone(),
        }
        assert!(ChartGraph::decode(&bad.encode_to_vec(), &session.state()).is_err());
    }
}

#[test]
fn invalid_writer_references_and_recipes_are_rejected_at_decode() {
    let session = avenger_sql::bake::baked_session().unwrap();
    let bytes = include_bytes!("baselines/chart_graph/writers.graph");
    let file = ChartGraphFile::from_bytes(bytes).unwrap();
    ChartGraph::decode(bytes, &session.state()).unwrap();
    for change in 0..10 {
        let mut bad = file.clone();
        let writer = &mut bad.writers[0];
        match change {
            0 => writer.terms[0].test = 100,
            1 => writer.terms[0].end = 0,
            2 => writer.terms[0].start = 2,
            3 => writer.first_input = u32::MAX,
            4 => writer.tables_before = 1,
            5 => writer.values_before = u32::MAX,
            6 => writer.selection = "unknown".into(),
            7 => writer.terms[0].schema = bad.charts[0].schema.clone(),
            8 => bad.values[writer.first_input as usize].plan = None,
            _ => writer.guarded = true,
        }
        assert!(
            ChartGraph::decode(&bad.encode_to_vec(), &session.state()).is_err(),
            "change {change}"
        );
    }
}

#[test]
fn an_input_table_excludes_timer_and_cache_fields() {
    let session = avenger_sql::bake::baked_session().unwrap();
    let mut file =
        ChartGraphFile::from_bytes(include_bytes!("baselines/chart_graph/held.graph")).unwrap();
    file.scheduled[0].on_change = false;
    file.scheduled[0].input = true;
    file.scheduled[0].first_ipc = None;
    ChartGraph::decode(&file.encode_to_vec(), &session.state()).unwrap();
    let mut collision = file.clone();
    collision.scheduled[1].on_change = false;
    collision.scheduled[1].first_ipc = None;
    collision.scheduled[1].statement = collision.scheduled[0].statement;
    assert!(ChartGraph::decode(&collision.encode_to_vec(), &session.state()).is_err());
    for i in 0..4 {
        let mut bad = file.clone();
        let table = &mut bad.scheduled[0];
        match i {
            0 => table.on_change = true,
            1 => table.immediate = true,
            2 => table.first_ipc = file.scheduled[1].first_ipc.clone(),
            _ => table.millis = Some(100),
        }
        assert!(ChartGraph::decode(&bad.encode_to_vec(), &session.state()).is_err());
    }
}
