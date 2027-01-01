//! The selections of a chart as avenger-selection models: the state of each selection from its
//! initial clauses, the predicates of conditional values, and the values that a selection gives a
//! selection domain.

use std::{collections::BTreeMap, sync::Arc};

use arrow::{
    array::{new_null_array, Array, ArrayRef, AsArray, StructArray},
    compute::{concat, kernels::cmp::lt, sort_to_indices, take, SortOptions},
    datatypes::{Field, Fields},
};
use avenger_chart::{
    builder::Value,
    proto::{self, condition, predicate, Channel, SelectionResolution},
    ChangeMessage, Chart,
};
use avenger_scales::{
    categories::{distinct, CategoryIndex},
    scalar::Scalar,
};
use avenger_selection::{
    Clause, Condition, Predicate, Resolution, SelectedOptions, SelectionError, SelectionState,
};

use crate::EvalError;

type Result<T> = std::result::Result<T, EvalError>;

/// The reason of the `expect` of a reference that a valid message holds.
const REFERS: &str = "a valid partition value refers to its value";

/// The values that the references of a clause of the format read: a chart's, or a change's.
pub(crate) trait Values {
    /// The value that `value` refers to, an array of one element.
    fn value(&self, value: &proto::ValueRef) -> &ArrayRef;
    /// The elements of the list that `value` refers to.
    fn list_elements(&self, value: &proto::ValueRef) -> ArrayRef;
}

impl Values for Chart {
    fn value(&self, value: &proto::ValueRef) -> &ArrayRef {
        Chart::value(self, value)
    }

    fn list_elements(&self, value: &proto::ValueRef) -> ArrayRef {
        Chart::list_elements(self, value)
    }
}

impl Values for ChangeMessage {
    fn value(&self, value: &proto::ValueRef) -> &ArrayRef {
        ChangeMessage::value(self, value)
    }

    fn list_elements(&self, value: &proto::ValueRef) -> ArrayRef {
        ChangeMessage::list_elements(self, value)
    }
}

/// The state of each selection of `chart` by name, with its initial clauses.
pub(crate) fn states(chart: &Chart) -> Result<BTreeMap<String, SelectionState>> {
    chart
        .selections()
        .iter()
        .map(|selection| {
            let resolution = match SelectionResolution::try_from(selection.resolution) {
                Ok(SelectionResolution::Union) => Resolution::Union,
                Ok(SelectionResolution::Intersect) => Resolution::Intersect,
                _ => Resolution::Global,
            };
            let clauses = (selection.initial.iter())
                .map(|initial| clause(chart, initial))
                .collect::<Result<Vec<_>>>()?;
            Ok((
                selection.name.clone(),
                SelectionState::new(resolution, clauses),
            ))
        })
        .collect()
}

/// A clause of the format as avenger-selection holds it, with its owner: the id of a plot or of
/// a layer, or the id of a widget.
pub(crate) fn clause(values: &impl Values, clause: &proto::Clause) -> Result<Clause> {
    let mut converted = Clause::new(clause.owner.as_str());
    for value in &clause.partition {
        converted = converted.partition(
            value.column.clone(),
            Scalar::new(values.value(value.value.as_ref().expect(REFERS)).clone()),
        );
    }
    let conditions = (clause.conditions.iter())
        .map(|condition| self::condition(values, condition))
        .collect::<Result<Vec<_>>>()?;
    Ok(converted.conditions(conditions))
}

/// The label of the channel that a condition projected through, or `None` for a column that the
/// selection names directly.
fn label(channel: i32) -> Option<String> {
    match Channel::try_from(channel).unwrap_or_default() {
        Channel::Unspecified => None,
        channel => Some(channel.field_name().to_string()),
    }
}

fn condition(values: &impl Values, condition: &proto::Condition) -> Result<Condition> {
    let kind = condition
        .kind
        .as_ref()
        .expect("a valid condition has a kind");
    Ok(match kind {
        condition::Kind::Set(set) => {
            let converted = Condition::set(
                set.columns
                    .iter()
                    .map(|column| column.column.clone())
                    .collect(),
                set.columns
                    .iter()
                    .map(|column| label(column.channel))
                    .collect(),
                (set.columns.iter())
                    .map(|column| {
                        values.list_elements(column.values.as_ref().expect("a set has its values"))
                    })
                    .collect(),
            )?;
            match set.complement {
                true => converted.complement()?,
                false => converted,
            }
        }
        condition::Kind::Range(range) => {
            let low = range.low.as_ref().map(|low| values.value(low).clone());
            let high = range.high.as_ref().map(|high| values.value(high).clone());
            // An absent end is null, which avenger-selection does not bound.
            let data_type = (low.as_ref().or(high.as_ref()))
                .expect("a valid range has an end")
                .data_type()
                .clone();
            let end =
                |value: Option<ArrayRef>| value.unwrap_or_else(|| new_null_array(&data_type, 1));
            let (low, high) = (end(low), end(high));
            Condition::Range {
                column: range.column.clone(),
                channel: label(range.channel),
                ends: concat(&[low.as_ref(), high.as_ref()])?,
                exclude_start: range.exclude_start,
                exclude_end: range.exclude_end,
                cells: None,
            }
        }
        condition::Kind::Polygon(polygon) => Condition::Polygon {
            x_column: polygon.x_column.clone(),
            y_column: polygon.y_column.clone(),
            polygons: (polygon.vertices.iter())
                .map(|vertices| {
                    let points = values.list_elements(vertices);
                    let points = points.as_struct();
                    (points.column(0).clone(), points.column(1).clone())
                })
                .collect(),
            cells: None,
        },
        condition::Kind::CyclicRange(range) => Condition::CyclicRange {
            column: range.column.clone(),
            channel: label(range.channel),
            start: range.start,
            end: range.end,
            period: range.period,
            cells: None,
        },
    })
}

/// The clause of the format of `clause`, with its values: its owner, its partition, and its
/// conditions. A range or a polygon records its ends or its paths
/// without its cells, since a box snaps its ends to the cells that it covers, and a lasso writes
/// none.
pub(crate) fn format_clause(clause: &Clause) -> Result<proto::ClauseBuilder> {
    let conditions = (clause.conditions.iter())
        .map(format_condition)
        .collect::<Result<Vec<_>>>()?;
    let partition = clause
        .partition
        .arrays()
        .map(|(column, value)| proto::PartitionValue::new(column, Value::scalar(value)));
    Ok(proto::Clause::new(conditions)
        .owner(clause.owner.clone())
        .partition(partition))
}

fn format_condition(condition: &Condition) -> Result<proto::ConditionBuilder> {
    Ok(match condition {
        Condition::Set {
            columns,
            channels,
            values,
            complement,
        } => {
            let columns = (columns.iter().zip(channels).zip(values))
                .map(|((column, channel), values)| {
                    Ok(
                        proto::SetColumn::new(column.clone(), Value::list(values.clone()))
                            .channel(channel_of(channel.as_deref())?),
                    )
                })
                .collect::<Result<Vec<_>>>()?;
            proto::ValueSet::new(columns).complement(*complement).into()
        }
        Condition::Range {
            column,
            channel,
            ends,
            exclude_start,
            exclude_end,
            ..
        } => {
            let mut range = proto::ValueRange::new(column.clone())
                .channel(channel_of(channel.as_deref())?)
                .exclude_start(*exclude_start)
                .exclude_end(*exclude_end);
            // A null end does not bound the range, as an unset end of the format does not.
            let end = |index: usize| {
                (index < ends.len() && ends.is_valid(index))
                    .then(|| Value::scalar(ends.slice(index, 1)))
            };
            if let Some(low) = end(0) {
                range = range.low(low);
            }
            if let Some(high) = end(1) {
                range = range.high(high);
            }
            range.into()
        }
        Condition::Polygon {
            x_column,
            y_column,
            polygons,
            ..
        } => {
            let vertices = (polygons.iter())
                .map(|(x, y)| {
                    let fields = Fields::from(vec![
                        Field::new("x", x.data_type().clone(), true),
                        Field::new("y", y.data_type().clone(), true),
                    ]);
                    let points = StructArray::try_new(fields, vec![x.clone(), y.clone()], None)?;
                    Ok(Value::list(Arc::new(points)))
                })
                .collect::<Result<Vec<_>>>()?;
            proto::Polygon::new(x_column.clone(), y_column.clone(), vertices).into()
        }
        Condition::CyclicRange {
            column,
            channel,
            start,
            end,
            period,
            ..
        } => proto::CyclicRange::new(column.clone())
            .channel(channel_of(channel.as_deref())?)
            .start(*start)
            .end(*end)
            .period(*period)
            .into(),
    })
}

/// The channel of a channel label of avenger-selection, or `CHANNEL_UNSPECIFIED` for none.
fn channel_of(label: Option<&str>) -> Result<Channel> {
    let Some(label) = label else {
        return Ok(Channel::Unspecified);
    };
    Channel::from_str_name(&format!("CHANNEL_{}", label.to_ascii_uppercase())).ok_or_else(|| {
        SelectionError::Condition(format!("a condition names no channel `{label}`")).into()
    })
}

/// A predicate of the format for the rows of a layer whose owners, the layer and the plot that
/// draw them, are `owners`, faceted when one of them has a partition.
pub(crate) fn predicate(
    predicate: &proto::Predicate,
    owners: &[String],
    faceted: bool,
) -> Predicate {
    use predicate::Predicate as Kind;
    match predicate
        .predicate
        .as_ref()
        .expect("a valid predicate has a kind")
    {
        Kind::Selected(selected) => Predicate::selected(
            selected.selection.clone(),
            SelectedOptions {
                exclude_own: match selected.exclude_own {
                    true => owners.to_vec(),
                    false => Vec::new(),
                },
                faceted,
                empty_selects_none: selected.empty == proto::EmptySelection::None as i32,
                without: Vec::new(),
            },
        ),
        Kind::All(list) => Predicate::And(
            (list.predicates.iter())
                .map(|inner| self::predicate(inner, owners, faceted))
                .collect(),
        ),
        Kind::Any(list) => Predicate::Or(
            (list.predicates.iter())
                .map(|inner| self::predicate(inner, owners, faceted))
                .collect(),
        ),
        Kind::Negate(inner) => Predicate::Not(Box::new(self::predicate(inner, owners, faceted))),
    }
}

/// The values that a selection gives the selection domain of one channel.
#[derive(Clone, Debug)]
pub(crate) enum SelectionValues {
    /// The envelope of the ranges of a global or a union selection, or their intersection for an
    /// intersect selection: its low end and its high end, or `None` for an end that no range
    /// bounds, which the domain takes from its fallback.
    Range {
        low: Option<ArrayRef>,
        high: Option<ArrayRef>,
    },
    /// The union of the sets in the order of their clauses, or their intersection.
    Set(ArrayRef),
}

/// Whether a clause of `state` holds a range or a set through `channel`, which a selection domain
/// of `channel` takes its values from. A complement, which holds no list of values, is not one.
pub(crate) fn has_channel(state: &SelectionState, channel: Channel) -> bool {
    let label = Some(channel.field_name().to_string());
    (state.clauses.iter())
        .flat_map(|clause| &clause.conditions)
        .any(|condition| match condition {
            Condition::Range { channel, .. } => *channel == label,
            Condition::Set {
                channels,
                complement: false,
                ..
            } => channels.contains(&label),
            _ => false,
        })
}

/// The values of the clauses of `state` for `channel`, or `None` when its clauses give none, or
/// an intersect selection's ranges or sets do not meet.
pub(crate) fn domain_values(
    state: &SelectionState,
    channel: Channel,
) -> Result<Option<SelectionValues>> {
    let label = Some(channel.field_name().to_string());
    let intersect = state.resolution == Resolution::Intersect;
    let mut ranges: Vec<ArrayRef> = Vec::new();
    let mut sets: Vec<ArrayRef> = Vec::new();
    for clause in &state.clauses {
        let mut clause_sets = Vec::new();
        for condition in &clause.conditions {
            match condition {
                Condition::Range { channel, ends, .. } if *channel == label => {
                    ranges.push(ends.clone())
                }
                Condition::Set {
                    channels,
                    values,
                    complement: false,
                    ..
                } => {
                    if let Some(index) = channels.iter().position(|through| *through == label) {
                        clause_sets.push(values[index].clone());
                    }
                }
                _ => {}
            }
        }
        if !clause_sets.is_empty() {
            let arrays: Vec<&dyn Array> = clause_sets.iter().map(|set| set.as_ref()).collect();
            sets.push(concat(&arrays)?);
        }
    }
    if !ranges.is_empty() {
        let lows: Vec<ArrayRef> = ranges.iter().map(|ends| ends.slice(0, 1)).collect();
        let highs: Vec<ArrayRef> = ranges.iter().map(|ends| ends.slice(1, 1)).collect();
        // A union's end is open when one range leaves it open, and an intersection's when every
        // range does.
        let end = |ends: &[ArrayRef], greatest: bool| -> Result<Option<ArrayRef>> {
            let open = ends.iter().filter(|end| end.is_null(0)).count();
            let unbounded = match intersect {
                true => open == ends.len(),
                false => open > 0,
            };
            if unbounded {
                return Ok(None);
            }
            let bounded: Vec<ArrayRef> =
                ends.iter().filter(|end| end.is_valid(0)).cloned().collect();
            Ok(Some(extreme(&bounded, greatest)?))
        };
        let (low, high) = match intersect {
            true => (end(&lows, true)?, end(&highs, false)?),
            false => (end(&lows, false)?, end(&highs, true)?),
        };
        if let (true, Some(low), Some(high)) = (intersect, &low, &high) {
            if lt(high, low)?.value(0) {
                return Ok(None);
            }
        }
        return Ok(Some(SelectionValues::Range { low, high }));
    }
    let Some((first, rest)) = sets.split_first() else {
        return Ok(None);
    };
    let values = match intersect {
        true => {
            let mut kept = distinct(first)?;
            for set in rest {
                let positions = CategoryIndex::new(set)?.positions(&kept)?;
                let indices: Vec<u32> = (positions.into_iter().enumerate())
                    .filter(|(_, position)| position.is_some())
                    .map(|(index, _)| index as u32)
                    .collect();
                kept = take(&kept, &arrow::array::UInt32Array::from(indices), None)?;
            }
            kept
        }
        false => {
            let arrays: Vec<&dyn Array> = sets.iter().map(|set| set.as_ref()).collect();
            distinct(&concat(&arrays)?)?
        }
    };
    Ok((!values.is_empty()).then_some(SelectionValues::Set(values)))
}

/// The least or the greatest of one-element `values`.
fn extreme(values: &[ArrayRef], greatest: bool) -> Result<ArrayRef> {
    let arrays: Vec<&dyn Array> = values.iter().map(|value| value.as_ref()).collect();
    let all = concat(&arrays)?;
    let order = sort_to_indices(
        &all,
        Some(SortOptions {
            descending: greatest,
            nulls_first: false,
        }),
        None,
    )?;
    Ok(all.slice(order.value(0) as usize, 1))
}

/// The columns of lumps that the point selections of a chart select through, each with the
/// column that the selection's sets name in its place: the `selection_field` of the channel's
/// encoding, or the column itself, in each layer that the selection's tool acts on.
pub(crate) fn lump_sources(resolved: &avenger_chart::resolve::Resolved) -> Vec<(String, String)> {
    use proto::{encoding::Kind, layer_tool, select, tool};
    let tree = &resolved.tree;
    // Each select tool with the layers that it acts on: those of its plot, or its own.
    let plot_selects = tree.plots.iter().flat_map(|plot| {
        let layers = &tree.layers[plot.layers.clone()];
        (plot.plot.tools.iter()).filter_map(move |tool| match &tool.kind {
            Some(tool::Kind::Select(select)) => Some((select, layers)),
            _ => None,
        })
    });
    let layer_selects = tree.layers.iter().flat_map(|layer| {
        (layer.layer.tools().iter()).filter_map(move |tool| match &tool.kind {
            Some(layer_tool::Kind::Select(select)) => Some((select, std::slice::from_ref(layer))),
            _ => None,
        })
    });
    let mut sources = Vec::new();
    for (select, layers) in plot_selects.chain(layer_selects) {
        let Some(select::Type::Point(points)) = &select.r#type else {
            continue;
        };
        for channel in &points.channels {
            let channel = proto::Channel::try_from(*channel).unwrap_or_default();
            for layer in layers {
                let Some(encoding) = layer.mark.encoding(channel) else {
                    continue;
                };
                let Some(Kind::DirectField(column) | Kind::ScaledField(column)) = &encoding.kind
                else {
                    continue;
                };
                let lumps = (layer.table.column_by_name(column))
                    .is_some_and(|values| avenger_chart::lump::is_lump(values.data_type()));
                if !lumps {
                    continue;
                }
                let source = match encoding.selection_field.as_str() {
                    "" => column.clone(),
                    field => field.to_string(),
                };
                let pair = (column.clone(), source);
                if !sources.contains(&pair) {
                    sources.push(pair);
                }
            }
        }
    }
    sources
}

/// The suffix of the name of the keys of a column of lumps, which [`through_lumps`] tests and
/// [`lump_keys`] gives, a name that no column of a table has.
const KEYS: &str = "\u{0}keys";

/// The keys of the column of lumps of `table` that `name`, which [`through_lumps`] gives, names,
/// or `None` for another name.
pub(crate) fn lump_keys(name: &str, table: &arrow::array::RecordBatch) -> Option<ArrayRef> {
    avenger_chart::lump::keys(table.column_by_name(name.strip_suffix(KEYS)?)?)
}

/// `condition` for the rows of `table`, which hold lumps of `sources` in place of their source
/// columns: each column of a set that is the source of a lump that `table` lacks, while it holds
/// the lump's key column, tests the keys of the lumps, which [`lump_keys`] gives. A value is the key
/// of its kept category, and a null the key of the NULL category, so a kept category matches as
/// its value would, and the Other group, whose key is none of them, matches a complement and no
/// set. Other conditions are as they are.
pub(crate) fn through_lumps(
    condition: &Condition,
    sources: &[(String, String)],
    table: &arrow::array::RecordBatch,
) -> Result<Condition> {
    let Condition::Set {
        columns,
        channels,
        values,
        complement,
    } = condition
    else {
        return Ok(condition.clone());
    };
    // A table that holds the source column beside its lumps tests the source. A column of lumps
    // under the name of its source, as a query that lumps a column in place writes it, is no
    // source column.
    let key_of = |column: &str| -> Option<(String, ArrayRef)> {
        let found = sources.iter().find_map(|(key, source)| {
            let lumps = table.column_by_name(key).filter(|_| source == column)?;
            avenger_chart::lump::is_lump(lumps.data_type()).then(|| (key.clone(), lumps.clone()))
        });
        found.filter(|(key, _)| key == column || table.column_by_name(column).is_none())
    };
    let keys: Vec<Option<(String, ArrayRef)>> =
        columns.iter().map(|column| key_of(column)).collect();
    if keys.iter().all(Option::is_none) {
        return Ok(condition.clone());
    }
    let mut new_columns = Vec::with_capacity(columns.len());
    let mut new_values = Vec::with_capacity(columns.len());
    for (index, (column, key)) in columns.iter().zip(&keys).enumerate() {
        match key {
            Some((name, lumps)) => {
                let key_type = avenger_chart::lump::key_type(lumps.data_type())
                    .expect("a column of lumps has keys");
                new_columns.push(format!("{name}{KEYS}"));
                new_values.push(kept_keys(&key_type, &values[index])?);
            }
            None => {
                new_columns.push(column.clone());
                new_values.push(values[index].clone());
            }
        }
    }
    let set = Condition::set(new_columns, channels.clone(), new_values)?;
    Ok(match complement {
        true => set.complement()?,
        false => set,
    })
}

/// The keys of lumps of the type `key_type` of the kept categories `values`, as
/// `avenger_chart::lump::kept_keys` gives them, so a null value is the key of the NULL category.
fn kept_keys(key_type: &arrow::datatypes::DataType, values: &ArrayRef) -> Result<ArrayRef> {
    avenger_chart::lump::kept_keys(key_type, values).ok_or_else(|| {
        EvalError::Unsupported(format!(
            "the values {:?} of a selection of a column of lumps of {key_type}",
            values.data_type()
        ))
    })
}

/// The suffixes of the names of the starts and the ends of a column of spans, which
/// [`through_spans`] tests and [`span_edges`] gives, names that no column of a table has.
const STARTS: &str = "\u{0}starts";
const ENDS: &str = "\u{0}ends";

/// The starts or the ends of the column of spans of `table` that `name`, which
/// [`through_spans`] gives, names, or `None` for another name.
pub(crate) fn span_edges(name: &str, table: &arrow::array::RecordBatch) -> Option<ArrayRef> {
    let (column, field) = match (name.strip_suffix(STARTS), name.strip_suffix(ENDS)) {
        (Some(column), _) => (column, 0),
        (_, Some(column)) => (column, 1),
        _ => return None,
    };
    let spans = table.column_by_name(column)?;
    (avenger_chart::span::is_span(spans.data_type()))
        .then(|| spans.as_struct().column(field).clone())
}

/// The columns that the layers of a chart draw in place of other columns, each with the column
/// that a selection records in its place: the lumps that point selections select through, and
/// the spans, such as bins, whose channel names a selection field.
#[derive(Clone, Debug, Default)]
pub(crate) struct Sources {
    pub(crate) lumps: Vec<(String, String)>,
    pub(crate) spans: Vec<(String, String)>,
}

/// The [`Sources`] of a chart.
pub(crate) fn sources(resolved: &avenger_chart::resolve::Resolved) -> Sources {
    use proto::encoding::Kind;
    let mut spans = Vec::new();
    for layer in &resolved.tree.layers {
        for (_, encoding) in layer.mark.encodings() {
            let Some(Kind::DirectField(column) | Kind::ScaledField(column)) = &encoding.kind else {
                continue;
            };
            let drawn = (layer.table.column_by_name(column))
                .is_some_and(|values| avenger_chart::span::is_span(values.data_type()));
            let pair = (column.clone(), encoding.selection_field.clone());
            if drawn && !pair.1.is_empty() && pair.0 != pair.1 && !spans.contains(&pair) {
                spans.push(pair);
            }
        }
    }
    Sources {
        lumps: lump_sources(resolved),
        spans,
    }
}

/// `condition` for the rows of `table`, which hold spans, such as the bins of a histogram, in
/// place of the values of a column: under the name of the column, or under another name with the
/// column as the selection field of `sources`. A range of such a column holds for the spans that
/// it covers: those that start at or after its first end and end at or before its second. A set
/// of single values, the points inside a polygon, and a cyclic range cover no span, so each holds
/// for none. Other conditions are as they are.
pub(crate) fn through_spans(
    condition: &Condition,
    sources: &[(String, String)],
    table: &arrow::array::RecordBatch,
) -> Result<Vec<Condition>> {
    let is_spans = |name: &str| {
        (table.column_by_name(name))
            .is_some_and(|values| avenger_chart::span::is_span(values.data_type()))
    };
    // The spans of the table that hold the values of `column`: the column itself, or the spans
    // that record it, when the table holds no column of its name.
    let spans_of = |column: &str| -> Option<String> {
        if is_spans(column) {
            return Some(column.to_string());
        }
        let source = |(key, source): &&(String, String)| source == column && is_spans(key);
        let key = sources.iter().find(source).map(|(key, _)| key.clone());
        key.filter(|_| table.column_by_name(column).is_none())
    };
    // A condition over the starts of the spans of `column` that holds for none of them.
    let none = |column: &str| -> Option<Condition> {
        let starts = span_edges(&format!("{column}{STARTS}"), table)?;
        Some(Condition::values(
            format!("{column}{STARTS}"),
            None,
            starts.slice(0, 0),
        ))
    };
    Ok(match condition {
        Condition::Polygon {
            x_column, y_column, ..
        } if spans_of(x_column).or_else(|| spans_of(y_column)).is_some() => {
            let column = spans_of(x_column).or_else(|| spans_of(y_column));
            column
                .and_then(|column| none(&column))
                .into_iter()
                .collect()
        }
        Condition::CyclicRange { column, .. } if spans_of(column).is_some() => {
            let column = spans_of(column);
            column
                .and_then(|column| none(&column))
                .into_iter()
                .collect()
        }
        Condition::Range {
            column,
            channel,
            ends,
            exclude_start,
            ..
        } if spans_of(column).is_some() => {
            let column = spans_of(column).expect("a column of spans");
            let unbounded = arrow::array::new_null_array(ends.data_type(), 1);
            let edge = |name: &str, ends: [&dyn arrow::array::Array; 2]| -> Result<Condition> {
                Ok(Condition::Range {
                    column: format!("{column}{name}"),
                    channel: channel.clone(),
                    ends: arrow::compute::concat(&ends)?,
                    // The bin omits its end, so equality there is always safe.
                    exclude_start: name == STARTS && *exclude_start,
                    exclude_end: false,
                    cells: None,
                })
            };
            vec![
                edge(STARTS, [&ends.slice(0, 1), &unbounded])?,
                edge(ENDS, [&unbounded, &ends.slice(1, 1)])?,
            ]
        }
        Condition::Set {
            columns,
            channels,
            values,
            complement,
        } if columns.iter().any(|column| spans_of(column).is_some()) => {
            let names = (columns.iter())
                .map(|column| match spans_of(column) {
                    Some(spans) => format!("{spans}{STARTS}"),
                    None => column.clone(),
                })
                .collect();
            let none = values.iter().map(|list| list.slice(0, 0)).collect();
            let set = Condition::set(names, channels.clone(), none)?;
            vec![match complement {
                true => set.complement()?,
                false => set,
            }]
        }
        other => vec![other.clone()],
    })
}

/// `condition` for the rows of `table`, which hold lumps and spans of `sources` in place of
/// columns: through its lumps, and then through its spans.
pub(crate) fn through(
    condition: &Condition,
    sources: &Sources,
    table: &arrow::array::RecordBatch,
) -> Result<Vec<Condition>> {
    let condition = through_lumps(condition, &sources.lumps, table)?;
    through_spans(&condition, &sources.spans, table)
}

/// `states` for the rows of `table`, with each condition [`through`] the lumps and the spans of
/// `sources`.
pub(crate) fn states_through(
    states: &BTreeMap<String, SelectionState>,
    sources: &Sources,
    table: &arrow::array::RecordBatch,
) -> Result<BTreeMap<String, SelectionState>> {
    states
        .iter()
        .map(|(name, state)| {
            let clauses = (state.clauses.iter())
                .map(|clause| {
                    let mut conditions = Vec::new();
                    for condition in &clause.conditions {
                        conditions.extend(through(condition, sources, table)?);
                    }
                    Ok(Clause {
                        conditions,
                        ..clause.clone()
                    })
                })
                .collect::<Result<Vec<_>>>()?;
            Ok((name.clone(), SelectionState::new(state.resolution, clauses)))
        })
        .collect()
}
