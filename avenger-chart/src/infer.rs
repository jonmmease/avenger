use arrow::{
    array::{ArrayRef, RecordBatch},
    datatypes::DataType,
};

use crate::{
    layer::{MarkMessage, MarkType},
    lump,
    proto::{self, conditional_value, encoding, node::Node, plot::Coord, scale, Channel},
    raster, span,
    validate::{dictionary_values, scaled, takes_scale},
};

/// Infers the scales of the encodings of `message` from their marks and the types of their values,
/// with the tables and the values that `message` refers to: the absent scale types. It never
/// changes a field that is present, so a producer sets a field to override an inference.
///
/// It infers the scale of each encoding whose value or one of whose conditional values is a
/// `scaled_field` or a `scaled_value`: the scale when the encoding has none, and its type when it
/// is absent. An encoding of plain values has no scale, and the
/// mark draws its values as they are.
///
/// A column of spans on a first position channel, such as `x`, also gives the channel's partner,
/// `x2`, when the mark takes it and the partner is absent, and its scale takes the type of the
/// fields of the spans.
///
/// The scale type follows the Arrow type of the values, the channel, and for categories on a
/// position, the mark:
///
/// | Values | Positions | `color`, `fill`, `stroke` | Other numeric channels | `shape`, `pattern`, `stroke_dasharray` |
/// |---|---|---|---|---|
/// | numbers | linear | linear | linear | ordinal |
/// | dates and timestamps | time | time | time | ordinal |
/// | strings and booleans | band for bars and rects, point otherwise | ordinal | point on `size`, the opacities, and `stroke_width`, ordinal otherwise | ordinal |
/// | structs of paths | nested band | none | none | none |
///
/// A scale whose domain is absent takes the layer's data domain, which needs no inference. Values
/// of another type, such as times of day and durations, and a column that the layer's table lacks,
/// get no scale type, and the reader reports the encoding. Fits, axes, legends, titles, styles, and
/// the kinds of discrete scales stay absent: they are the choice of the producer and the renderer's
/// stylesheets.
pub(crate) fn infer_scales(
    message: &mut proto::Chart,
    tables: &[RecordBatch],
    values: &[ArrayRef],
) {
    if let Some(root) = &mut message.root {
        node(root, tables, values);
    }
}

fn node(node: &mut proto::Node, tables: &[RecordBatch], values: &[ArrayRef]) {
    match node.node.as_mut() {
        Some(Node::Plot(plot)) => infer_plot(plot, tables, values),
        Some(Node::Concat(proto::Concat { children, .. }))
        | Some(Node::Wrap(proto::Wrap { children, .. }))
        | Some(Node::Component(proto::Component { children, .. }))
        | Some(Node::Layout(proto::Layout { children, .. })) => {
            for child in children {
                self::node(child, tables, values);
            }
        }
        Some(Node::Empty(_) | Node::Text(_)) | None => {}
    }
}

fn mark(mark: &mut dyn MarkMessage, table: Option<&RecordBatch>, values: &[ArrayRef]) {
    let mark_type = mark.mark_type();
    let kind = mark.kind();
    if kind != crate::CoordKind::Canvas {
        spans(mark, table);
    }
    infer_channel_scales(mark, table, values, mark_type, kind, false);
}

fn infer_geo_raster_mark(
    mark: &mut dyn MarkMessage,
    transpose: bool,
    table: Option<&RecordBatch>,
    values: &[ArrayRef],
) {
    if let Some(table) = table {
        if let Some(source_name) = raster::grid_source_field(mark, table) {
            for (first, partner) in [
                (Channel::Longitude, Channel::Longitude2),
                (Channel::Latitude, Channel::Latitude2),
            ] {
                if mark.encoding(first).is_none() {
                    if let Some(slot @ None) = mark.encoding_slot(first) {
                        *slot = Some(proto::Encoding {
                            kind: Some(encoding::Kind::DirectField(source_name.clone())),
                            ..Default::default()
                        });
                    }
                    if let Some(slot @ None) = mark.encoding_slot(partner) {
                        *slot = Some(proto::Encoding {
                            kind: Some(encoding::Kind::DirectField(source_name.clone())),
                            ..Default::default()
                        });
                    }
                }
            }
            if mark.encoding(Channel::Fill).is_none() && mark.encoding(Channel::Color).is_none() {
                if let Some(slot @ None) = mark.encoding_slot(Channel::Fill) {
                    *slot = Some(proto::Encoding {
                        kind: Some(encoding::Kind::ScaledField(source_name.clone())),
                        ..Default::default()
                    });
                }
            } else if mark.encoding(Channel::Weight).is_none() {
                let color_is_grid = raster::color_channel(mark)
                    .and_then(|ch| mark.encoding(ch))
                    .is_some_and(|enc| raster::encoding_is_grid(enc, table));
                if !color_is_grid {
                    if let Some(slot @ None) = mark.encoding_slot(Channel::Weight) {
                        *slot = Some(proto::Encoding {
                            kind: Some(encoding::Kind::ScaledField(source_name.clone())),
                            ..Default::default()
                        });
                    }
                }
            }
        }
        for (first, partner) in [
            (Channel::Longitude, Channel::Longitude2),
            (Channel::Latitude, Channel::Latitude2),
        ] {
            if mark.encoding(partner).is_some() {
                continue;
            }
            let kind = mark.encoding(first).and_then(|enc| {
                let name = raster::field_name(enc)?;
                let col = table.column_by_name(name)?;
                (raster::is_geo_raster(col.data_type()) || raster::is_domain_pair(col.data_type()))
                    .then(|| enc.kind.clone())
            });
            if let Some(kind) = kind {
                if let Some(slot @ None) = mark.encoding_slot(partner) {
                    *slot = Some(proto::Encoding {
                        kind,
                        ..Default::default()
                    });
                }
            }
        }
    }
    let kind = mark.kind();
    infer_channel_scales(mark, table, values, MarkType::Raster, kind, transpose);
}

fn infer_raster_mark(
    mark: &mut dyn MarkMessage,
    transpose: bool,
    table: Option<&RecordBatch>,
    values: &[ArrayRef],
) {
    raster_defaults(mark, table, transpose);
    let kind = mark.kind();
    infer_channel_scales(mark, table, values, MarkType::Raster, kind, transpose);
}

fn infer_channel_scales(
    mark: &mut dyn MarkMessage,
    table: Option<&RecordBatch>,
    values: &[ArrayRef],
    mark_type: MarkType,
    kind: crate::CoordKind,
    raster_transpose: bool,
) {
    for channel in mark.channels() {
        let Some(encoding) = mark.encoding_mut(*channel) else {
            continue;
        };
        if kind.direct_position(*channel) || !takes_scale(*channel) || !scaled(encoding) {
            continue;
        }
        let effective = if mark_type == MarkType::Raster {
            raster::effective_axis_channel(*channel, raster_transpose)
        } else {
            *channel
        };
        let column_type = |name: &str| {
            table
                .and_then(|table| table.schema().field_with_name(name).ok().cloned())
                .map(|field| {
                    let ty = span::values_type(field.data_type());
                    if mark_type == MarkType::Raster {
                        raster::channel_values_type(&ty, effective)
                    } else {
                        ty
                    }
                })
        };
        let value_type = |value: &proto::ValueRef| {
            (values.get(value.index as usize)).map(|value| value.data_type().clone())
        };
        // The scale takes the type of the encoding's value when it is scaled, and otherwise of the
        // first scaled conditional value.
        let data_type = match &encoding.kind {
            Some(encoding::Kind::ScaledField(name)) => column_type(name),
            Some(encoding::Kind::ScaledValue(value)) => value_type(value),
            _ => {
                let first =
                    (encoding.conditional.iter()).find_map(|conditional| match &conditional.kind {
                        Some(conditional_value::Kind::ScaledField(name)) => Some(column_type(name)),
                        Some(conditional_value::Kind::ScaledValue(value)) => {
                            Some(value_type(value))
                        }
                        _ => None,
                    });
                let Some(data_type) = first else {
                    continue;
                };
                data_type
            }
        };
        let spec = encoding.scale.get_or_insert_with(proto::Scale::default);
        if spec.r#type.is_none() {
            spec.r#type =
                data_type.and_then(|data_type| scale_type(&data_type, *channel, mark_type));
        }
    }
}

fn raster_defaults(mark: &mut dyn MarkMessage, table: Option<&RecordBatch>, transpose: bool) {
    let Some(table) = table else { return };
    let source = raster::grid_source_field(mark, table);
    if let Some(source_name) = &source {
        let source_col = table.column_by_name(source_name).cloned();
        let make_field = |scale_type: Option<scale::Type>| proto::Encoding {
            kind: Some(encoding::Kind::ScaledField(source_name.clone())),
            scale: scale_type.map(|t| proto::Scale {
                r#type: Some(t),
                ..Default::default()
            }),
            ..Default::default()
        };
        let x_scale = source_col
            .as_ref()
            .and_then(|col| raster::axis_scale_from_column(col, transpose));
        let y_scale = source_col
            .as_ref()
            .and_then(|col| raster::axis_scale_from_column(col, !transpose));

        for (first, partner, inferred_scale) in [
            (Channel::X, Channel::X2, x_scale),
            (Channel::Y, Channel::Y2, y_scale),
        ] {
            if mark.encoding(first).is_none() {
                if let Some(slot @ None) = mark.encoding_slot(first) {
                    *slot = Some(make_field(inferred_scale));
                }
                if let Some(slot @ None) = mark.encoding_slot(partner) {
                    *slot = Some(proto::Encoding {
                        kind: Some(encoding::Kind::ScaledField(source_name.clone())),
                        ..Default::default()
                    });
                }
            } else if let Some(inferred) = inferred_scale {
                if let Some(enc) = mark.encoding_mut(first) {
                    if scaled(enc) {
                        let spec = enc.scale.get_or_insert_with(proto::Scale::default);
                        if spec.r#type.is_none() {
                            spec.r#type = Some(inferred);
                        }
                    }
                }
            }
        }

        // Default `fill` to the raster column if neither `fill` nor `color` is set.
        if mark.encoding(Channel::Fill).is_none() && mark.encoding(Channel::Color).is_none() {
            if let Some(slot @ None) = mark.encoding_slot(Channel::Fill) {
                *slot = Some(proto::Encoding {
                    kind: Some(encoding::Kind::ScaledField(source_name.clone())),
                    ..Default::default()
                });
            }
        } else if mark.encoding(Channel::Weight).is_none() {
            // If `fill`/`color` is scalar (or constant value), default `weight` to the raster
            // column for categorical / single-color density shading.
            let color_is_grid = raster::color_channel(mark)
                .and_then(|ch| mark.encoding(ch))
                .is_some_and(|enc| raster::encoding_is_grid(enc, table));
            if !color_is_grid {
                if let Some(slot @ None) = mark.encoding_slot(Channel::Weight) {
                    *slot = Some(proto::Encoding {
                        kind: Some(encoding::Kind::ScaledField(source_name.clone())),
                        ..Default::default()
                    });
                }
            }
        }
    }

    // Synthesize missing `x2`/`y2` when `x`/`y` points to a `Raster2D` or domain-pair list column
    // (e.g., `x => x(n.x_domain, axis => ...)` or low-level `x => x_dom`).
    for (first, partner) in [(Channel::X, Channel::X2), (Channel::Y, Channel::Y2)] {
        if mark.encoding(partner).is_some() {
            continue;
        }
        let kind = mark.encoding(first).and_then(|enc| {
            let name = raster::field_name(enc)?;
            let col = table.column_by_name(name)?;
            (raster::is_raster_2d(col.data_type()) || raster::is_domain_pair(col.data_type()))
                .then(|| enc.kind.clone())
        });
        if let Some(kind) = kind {
            if let Some(slot @ None) = mark.encoding_slot(partner) {
                *slot = Some(proto::Encoding {
                    kind,
                    ..Default::default()
                });
            }
        }
    }
}

/// Gives the partner of each first position channel whose field is a column of spans, such as `x2`
/// of `x`, the same field when the partner is absent, so the partner takes the spans' ends. A
/// partner that is present stays, and validation checks that it names the same column.
fn spans(mark: &mut dyn MarkMessage, table: Option<&RecordBatch>) {
    let Some(table) = table else { return };
    for channel in mark.channels() {
        let Some(partner) = span::partner(*channel) else {
            continue;
        };
        let Some(encoding) = mark.encoding(*channel) else {
            continue;
        };
        let Some(encoding::Kind::ScaledField(name) | encoding::Kind::DirectField(name)) =
            &encoding.kind
        else {
            continue;
        };
        let spanned = (table.schema().field_with_name(name).ok())
            .is_some_and(|field| span::is_span(field.data_type()));
        if !spanned {
            continue;
        }
        let kind = encoding.kind.clone();
        if let Some(slot @ None) = mark.encoding_slot(partner) {
            *slot = Some(proto::Encoding {
                kind,
                ..Default::default()
            });
        }
    }
}

/// The scale type of values of `data_type` on `channel` of a mark of `mark_type`.
fn scale_type(data_type: &DataType, channel: Channel, mark_type: MarkType) -> Option<scale::Type> {
    use scale::Type;
    enum Values {
        Numbers,
        Times,
        Categories,
        Paths,
    }
    let data_type = dictionary_values(data_type);
    let values = match data_type {
        // A column of lumps is categories, whatever the type of its kept categories.
        _ if lump::is_lump(data_type) => Values::Categories,
        _ if data_type.is_numeric() => Values::Numbers,
        // A time scale takes dates and timestamps, not times of day, durations, or intervals.
        DataType::Date32 | DataType::Date64 | DataType::Timestamp(..) => Values::Times,
        DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View | DataType::Boolean => {
            Values::Categories
        }
        DataType::Struct(_) => Values::Paths,
        _ => return None,
    };
    let position = matches!(
        channel,
        Channel::X | Channel::Y | Channel::Theta | Channel::Radius
    );
    let spread = matches!(
        channel,
        Channel::Size
            | Channel::Opacity
            | Channel::Weight
            | Channel::FillOpacity
            | Channel::StrokeOpacity
            | Channel::StrokeWidth
    );
    let categorical = matches!(
        channel,
        Channel::Shape | Channel::Pattern | Channel::StrokeDasharray
    );
    Some(match values {
        Values::Paths if position => Type::NestedBand(proto::NestedBandScale::default()),
        Values::Paths => return None,
        _ if categorical => Type::Ordinal(proto::OrdinalScale::default()),
        Values::Numbers => Type::Linear(proto::LinearScale::default()),
        Values::Times => Type::Time(proto::TimeScale::default()),
        Values::Categories if position => match mark_type {
            MarkType::Bar | MarkType::Rect => Type::Band(proto::BandScale::default()),
            _ => Type::Point(proto::PointScale::default()),
        },
        // Categories spread over a range of numbers, in place of alternating between its ends.
        Values::Categories if spread => Type::Point(proto::PointScale::default()),
        Values::Categories => Type::Ordinal(proto::OrdinalScale::default()),
    })
}

fn infer_plot(plot: &mut proto::Plot, tables: &[RecordBatch], values: &[ArrayRef]) {
    for view in &mut plot.controls {
        node(view, tables, values);
    }
    match plot.coord.as_mut() {
        Some(Coord::Cartesian(cartesian)) => {
            for layer in &mut cartesian.layers {
                let table = layer
                    .table
                    .and_then(|table| tables.get(table.index as usize));
                if let Some(mark) = layer.mark.as_mut() {
                    if let proto::cartesian_layer::Mark::Raster(spec) = mark {
                        let transpose = raster::is_transposed(spec);
                        infer_raster_mark(mark, transpose, table, values);
                    } else {
                        self::mark(mark, table, values);
                    }
                }
            }
        }
        Some(Coord::Canvas(canvas)) => {
            for layer in &mut canvas.layers {
                let table = layer
                    .table
                    .and_then(|table| tables.get(table.index as usize));
                if let Some(mark) = layer.mark.as_mut() {
                    self::mark(mark, table, values);
                }
            }
        }
        Some(Coord::Polar(polar)) => {
            for layer in &mut polar.layers {
                let table = layer
                    .table
                    .and_then(|table| tables.get(table.index as usize));
                if let Some(mark) = layer.mark.as_mut() {
                    self::mark(mark, table, values);
                }
            }
        }
        Some(Coord::Geo(geo)) => {
            for layer in &mut geo.layers {
                let table = layer
                    .table
                    .and_then(|table| tables.get(table.index as usize));
                if let Some(mark) = layer.mark.as_mut() {
                    if let proto::geo_layer::Mark::Raster(spec) = mark {
                        let transpose = raster::is_geo_transposed(spec);
                        infer_geo_raster_mark(mark, transpose, table, values);
                    } else {
                        self::mark(mark, table, values);
                    }
                }
            }
        }
        None => {}
    }
}
