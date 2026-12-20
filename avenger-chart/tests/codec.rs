//! Decoding and encoding charts: round trips, alignment, the IPC requirements of the format, and
//! columns of charts.

mod support;

use std::sync::Arc;

use arrow::{
    array::{Array, ArrayRef, DictionaryArray, Float64Array, StringArray},
    datatypes::{DataType, Int32Type},
    ipc::{writer::IpcWriteOptions, CompressionType, MetadataVersion},
    record_batch::RecordBatch,
};
use avenger_chart::{
    charts_from_arrow, charts_to_arrow, list_value, proto, values_from_ipc, values_to_ipc, Chart,
    ChartError, Decode, FORMAT_VERSION,
};
use support::*;

fn scatter() -> Chart {
    Chart::from_parts(chart(plot(vec![symbols(0)])), vec![points()], vec![]).unwrap()
}

#[test]
fn a_chart_round_trips_through_bytes() {
    let mut chart = scatter();
    let bytes = chart.to_bytes().unwrap();
    let streams = chart.retain_table_streams().unwrap();
    assert!(streams > 0);
    assert_eq!(chart.retain_table_streams().unwrap(), streams);
    assert_eq!(chart.to_bytes().unwrap(), bytes);
    let decoded = Chart::from_bytes(bytes.clone()).unwrap();
    assert_eq!(decoded, chart);
    assert_eq!(decoded.to_bytes().unwrap(), bytes);
}

#[test]
fn the_fields_after_the_values_round_trip() {
    let mut message = chart(plot(vec![symbols(0)]));
    message.number_format_syntax = "d3".to_string();
    message.datetime_format_syntax = "chrono".to_string();
    message.width = Some(400.0);
    message.height = Some(300.0);
    message.padding_top = Some(4.0);
    message.padding_left = Some(8.0);
    // An explicit domain gives the chart a values table, so the tail follows the values.
    let mut layer = symbols(0);
    if let Some(proto::cartesian_layer::Mark::Symbol(mark)) = &mut layer.mark {
        mark.x = Some(column(
            "a",
            linear(proto::scale::Domain::Explicit(proto::ValueRef { index: 0 })),
        ));
    }
    message.root = Some(plot(vec![layer]));
    let domain = list_value(Arc::new(Float64Array::from(vec![0.0, 10.0])) as ArrayRef);
    let chart = Chart::from_parts(message, vec![points()], vec![domain]).unwrap();
    let decoded = Chart::from_bytes(chart.to_bytes().unwrap()).unwrap();
    assert_eq!(decoded, chart);
    assert_eq!(decoded.message().width, Some(400.0));
    assert_eq!(decoded.message().datetime_format_syntax, "chrono");
}

#[test]
fn bytes_that_start_off_alignment_decode_from_an_aligned_copy() {
    let bytes = scatter().to_bytes().unwrap();
    let mut shifted = vec![0u8];
    shifted.extend_from_slice(&bytes);
    let decoded = Chart::from_bytes(prost::bytes::Bytes::from(shifted).slice(1..)).unwrap();
    assert_eq!(decoded, scatter());
}

#[test]
fn a_table_without_rows_round_trips() {
    let empty = table(&[("a", vec![]), ("b", vec![])]);
    let chart = Chart::from_parts(chart(plot(vec![symbols(0)])), vec![empty], vec![]).unwrap();
    let decoded = Chart::from_bytes(chart.to_bytes().unwrap()).unwrap();
    assert_eq!(decoded.tables()[0].num_rows(), 0);
}

/// A message whose table is the IPC stream of `batch` written with `options`.
fn message_with_table(batch: &RecordBatch, options: IpcWriteOptions) -> proto::Chart {
    let mut message = chart(plot(vec![symbols(0)]));
    message.tables = vec![proto::Table {
        padding: Default::default(),
        ipc: ipc(batch, options).into(),
    }];
    message
}

#[test]
fn a_dictionary_column_decodes_to_its_values() {
    let keys = DictionaryArray::<Int32Type>::new(
        vec![0, 1, 0].into(),
        Arc::new(StringArray::from(vec!["x", "y"])),
    );
    let batch = RecordBatch::try_from_iter([
        (
            "a",
            Arc::new(Float64Array::from(vec![1.0, 2.0, 3.0])) as ArrayRef,
        ),
        (
            "b",
            Arc::new(Float64Array::from(vec![4.0, 6.0, 5.0])) as ArrayRef,
        ),
        ("category", Arc::new(keys) as ArrayRef),
    ])
    .unwrap();
    let chart = Chart::from_message(message_with_table(&batch, Default::default())).unwrap();
    let category = chart.tables()[0].column_by_name("category").unwrap();
    assert_eq!(category.data_type(), &DataType::Utf8);
    assert_eq!(category.len(), 3);
    // The stream holds the dictionary, which the chart's table does not, so it is written anew.
    let stream = ipc(&batch, Default::default());
    assert!(!contains(&chart.to_bytes().unwrap(), &stream));
}

/// Whether `bytes` holds `part`.
fn contains(bytes: &[u8], part: &[u8]) -> bool {
    bytes.windows(part.len()).any(|window| window == part)
}

/// Writer options that differ from the defaults of the chart's writer.
fn other_writer() -> IpcWriteOptions {
    IpcWriteOptions::try_new(8, false, MetadataVersion::V5).unwrap()
}

#[test]
fn a_table_from_another_writer_is_written_unchanged() {
    let stream = ipc(&points(), other_writer());
    assert_ne!(stream, ipc(&points(), Default::default()));
    let chart = Chart::from_message(message_with_table(&points(), other_writer())).unwrap();
    let bytes = chart.to_bytes().unwrap();
    assert!(contains(&bytes, &stream));
    // A chart read back from those bytes writes them again.
    assert_eq!(
        Chart::from_bytes(bytes.clone())
            .unwrap()
            .to_bytes()
            .unwrap(),
        bytes
    );
}

#[test]
fn copies_of_one_stream_read_as_one_table() {
    let mut message = message_with_table(&points(), other_writer());
    message.tables.push(message.tables[0].clone());
    message.root = Some(plot(vec![symbols(0), symbols(1)]));
    let chart = Chart::from_message(message).unwrap();
    assert_eq!(chart.tables().len(), 1);
}

#[test]
fn a_compressed_stream_fails() {
    let options = IpcWriteOptions::default()
        .try_with_compression(Some(CompressionType::LZ4_FRAME))
        .unwrap();
    let error = Chart::from_message(message_with_table(&points(), options)).unwrap_err();
    assert!(
        matches!(&error, ChartError::Invalid { path, reason }
            if path == "tables[0]" && reason.contains("does not compress")),
        "{error}"
    );
}

#[test]
fn a_chart_of_another_version_does_not_decode() {
    let mut message = chart(plot(vec![symbols(0)]));
    message.version = FORMAT_VERSION + 1;
    let error = Chart::from_parts(message, vec![points()], vec![]).unwrap_err();
    assert!(
        matches!(error, ChartError::UnsupportedVersion(version) if version == FORMAT_VERSION + 1),
        "{error}"
    );
}

#[test]
fn bytes_that_are_not_a_chart_fail() {
    // An empty protobuf has the default version but no chart root.
    assert!(Chart::from_bytes(Vec::<u8>::new()).is_err());
    let error = Chart::from_bytes(vec![0xff, 0xff, 0xff]).unwrap_err();
    assert!(matches!(error, ChartError::NotAChart(_)), "{error}");
}

#[test]
fn a_reference_past_the_end_of_its_list_fails() {
    let error =
        Chart::from_parts(chart(plot(vec![symbols(1)])), vec![points()], vec![]).unwrap_err();
    assert!(
        matches!(&error, ChartError::Invalid { path, .. } if path == "tables"),
        "{error}"
    );
}

#[test]
fn a_column_of_charts_round_trips_with_nulls() {
    let chart = scatter();
    let column = charts_to_arrow([Some(&chart), None, Some(&chart)]).unwrap();
    for decode in [Decode::Auto, Decode::InPlace, Decode::Copy] {
        let charts = charts_from_arrow(&column, decode).unwrap();
        assert_eq!(charts, vec![Some(chart.clone()), None, Some(chart.clone())]);
    }
}

#[test]
fn the_codec_keeps_only_referenced_bytes_when_composing_scalar_views() {
    use arrow::array::{BinaryViewArray, StringViewArray};

    let labels = StringViewArray::from(vec![
        Some("a long label that needs a buffer"),
        None,
        Some("OK"),
    ]);
    let bytes = BinaryViewArray::from_iter(labels.iter().map(|s| s.map(str::as_bytes)));
    let values: Vec<ArrayRef> = [&labels as &dyn Array, &bytes as &dyn Array]
        .into_iter()
        .flat_map(|a| (0..a.len()).map(move |i| a.slice(i, 1)))
        .collect();
    let mut ipc = values_to_ipc(&values).unwrap();
    let size = ipc.len();
    for _ in 0..5 {
        let decoded = values_from_ipc(&ipc).unwrap();
        assert_eq!(decoded, values);
        ipc = values_to_ipc(&decoded).unwrap();
        assert_eq!(ipc.len(), size);
    }
}

#[test]
fn values_round_trip_through_their_stream() {
    let values: Vec<ArrayRef> = vec![
        Arc::new(Float64Array::from(vec![1.0])),
        Arc::new(StringArray::from(vec!["a"])),
        Arc::new(Float64Array::from(vec![2.0])),
    ];
    let decoded = values_from_ipc(&values_to_ipc(&values).unwrap()).unwrap();
    assert_eq!(decoded.len(), 3);
    for (decoded, value) in decoded.iter().zip(&values) {
        assert_eq!(decoded.as_ref(), value.as_ref());
    }
    assert!(values_from_ipc(&values_to_ipc(&[]).unwrap())
        .unwrap()
        .is_empty());
}

/// A chart with a widget leaf, a widget of a plot, and a variable, as a producer writes them.
fn controls() -> Chart {
    let slider = |name: &str| proto::Widget {
        width: Some(240.0),
        kind: Some(proto::widget::Kind::Slider(proto::SliderWidget {
            variable: name.into(),
            domain: Some(proto::WidgetDomain {
                domain: Some(proto::widget_domain::Domain::Explicit(proto::ValueRef {
                    index: 0,
                })),
            }),
            step: Some(proto::ValueRef { index: 1 }),
            ..Default::default()
        })),
        ..Default::default()
    };
    let mut scatter = plot(vec![symbols(0)]);
    plot_mut(&mut scatter).controls = vec![leaf(slider("filters"))];
    let mut message = chart(concat(
        proto::Direction::Row,
        vec![leaf(slider("level")), scatter],
    ));
    message.variables = vec![variable("level", 2), variable("filters", 2)];
    let values: Vec<ArrayRef> = vec![
        list_value(Arc::new(Float64Array::from(vec![0.0, 10.0]))),
        Arc::new(Float64Array::from(vec![0.5])),
        Arc::new(Float64Array::from(vec![4.0])),
    ];
    Chart::from_parts(message, vec![points()], values).unwrap()
}

#[test]
fn widget_leaves_plot_widgets_and_variables_round_trip() {
    let chart = controls();
    let bytes = chart.to_bytes().unwrap();
    let decoded = Chart::from_bytes(bytes.clone()).unwrap();
    assert_eq!(decoded, chart);
    assert_eq!(decoded.to_bytes().unwrap(), bytes);
    let [filters, level] = decoded.variables() else {
        panic!("two variables: {:?}", decoded.variables());
    };
    assert_eq!(filters.name, "filters");
    assert_eq!(level.name, "level");
    let initial = decoded.value(level.initial.as_ref().unwrap());
    assert_eq!(initial.as_ref(), &Float64Array::from(vec![4.0]));
    let resolved = decoded.resolve();
    assert_eq!(resolved.tree.widgets[0].widget.width, Some(240.0));
    assert_eq!(decoded.message().version, FORMAT_VERSION);
}
