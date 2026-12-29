//! A reader's changes of a chart in the format: the clauses of avenger-selection and the identities
//! of scales as a [`ChartChange`](avenger_chart::proto::ChartChange) holds them, for a host that
//! sends the changes to the host that builds the chart, such as a page to its server. And the
//! grids of avenger-selection as a [`SelectionFocus`](avenger_chart::proto::SelectionFocus) holds
//! them, for a host that sends the focus of a selection to the host that runs the chart's queries.

use std::sync::Arc;

use arrow::array::Float64Array;
use avenger_chart::{
    builder::Value,
    proto::{self, plot_key, scale_key},
    resolve::{Id, Identity},
    ChangeMessage, FocusMessage,
};
use avenger_scales::scales::{ConfiguredScale, ScaleConfig};
use avenger_selection::{Clause, PixelGrid};

use crate::{convert::scale, convert::selection, EvalError, ScaleIdentity};

/// The grid of the format of `grid`: the type of its scale with each of its options, the domain
/// of the scale, its range in pixels, and its cells. `None` for a grid whose scale the format's
/// grid does not hold: a custom scale, a scale that is not continuous, or a scale whose range is
/// not two positions.
pub fn grid_to_format(grid: &PixelGrid) -> Option<proto::PixelGridBuilder> {
    let (start, end) = grid.scale.numeric_interval_range().ok()?;
    let scale =
        scale::continuous_type(&grid.scale)?.explicit(Value::list(grid.scale.domain().clone()));
    Some(
        proto::PixelGrid::new(scale)
            .range_start(start)
            .range_end(end)
            .origin(grid.origin)
            .cell(grid.cell),
    )
}

/// The grid of avenger-selection of `grid`, a grid of `focus`, whose values the domain of its
/// scale reads. Its scale gives each value the position that the scale of the grid's sender
/// gives it, so the two give a value one cell.
pub fn grid_from_format(focus: &FocusMessage, grid: &proto::PixelGrid) -> PixelGrid {
    let spec = grid.scale.as_ref().expect("a valid grid has a scale");
    let scale_type = spec.r#type.as_ref().expect("a valid scale has a type");
    let (scale_impl, options) =
        scale::continuous(scale_type).expect("the scale of a valid grid is continuous");
    let Some(proto::scale::Domain::Explicit(domain)) = &spec.domain else {
        panic!("the scale of a valid grid has an explicit domain");
    };
    PixelGrid {
        scale: ConfiguredScale {
            scale_impl,
            config: ScaleConfig {
                domain: focus.list_elements(domain),
                range: Arc::new(Float64Array::from(vec![grid.range_start, grid.range_end])),
                options,
                context: Default::default(),
            },
        },
        origin: grid.origin,
        cell: grid.cell,
    }
}

/// The clause of the format of `clause`, with the values of its conditions and its partition. A
/// range or a polygon goes without its cells, since a box snaps its ends to the cells that it
/// covers, and a lasso writes none.
pub fn clause_to_format(clause: &Clause) -> Result<proto::ClauseBuilder, EvalError> {
    selection::format_clause(clause)
}

/// The clause of avenger-selection of `clause`, a clause of `change`, whose values its references
/// read.
pub fn clause_from_format(
    change: &ChangeMessage,
    clause: &proto::Clause,
) -> Result<Clause, EvalError> {
    selection::clause(change, clause)
}

/// The key of the format of the scale `identity`.
pub fn scale_key(identity: &ScaleIdentity) -> proto::ScaleKeyBuilder {
    match identity {
        ScaleIdentity::Family { family, channel } => {
            proto::ScaleKey::family(*channel, family.clone())
        }
        ScaleIdentity::Plot {
            plot,
            channel,
            index,
        } => proto::ScaleKey::plot(*channel, plot_key(plot)).position(*index as u32),
    }
}

fn plot_key(identity: &Identity) -> proto::PlotKeyBuilder {
    let key = match &identity.id {
        Id::Given(id) => proto::PlotKey::given(id.clone()),
        Id::Path(path) => proto::PlotKey::path(path.clone()),
    };
    key.partition((identity.partition.iter()).map(|(column, value)| {
        proto::PartitionValue::new(column.clone(), Value::scalar(value.clone()))
    }))
}

/// The scale identity of `key`, a key of `change`, whose values the partition of its plot reads.
pub fn scale_identity(change: &ChangeMessage, key: &proto::ScaleKey) -> ScaleIdentity {
    let channel = key.channel();
    match key.owner.as_ref().expect("a valid scale key has an owner") {
        scale_key::Owner::Family(family) => ScaleIdentity::Family {
            family: family.clone(),
            channel,
        },
        scale_key::Owner::Plot(plot) => ScaleIdentity::Plot {
            plot: Identity {
                id: match plot.id.as_ref().expect("a valid plot key has an id") {
                    plot_key::Id::Given(id) => Id::Given(id.clone()),
                    plot_key::Id::Path(path) => Id::Path(path.clone()),
                },
                partition: (plot.partition.iter())
                    .map(|value| {
                        let reference = value.value.as_ref().expect("a valid partition value");
                        (value.column.clone(), change.value(reference).clone())
                    })
                    .collect(),
            },
            channel,
            index: key.position as usize,
        },
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use arrow::array::{ArrayRef, Float64Array, StringArray};
    use avenger_chart::proto::Channel;
    use avenger_scales::scalar::Scalar;
    use avenger_selection::Condition;

    use super::*;

    fn strings(values: &[&str]) -> ArrayRef {
        Arc::new(StringArray::from(values.to_vec()))
    }

    fn numbers(values: &[Option<f64>]) -> ArrayRef {
        Arc::new(Float64Array::from(values.to_vec()))
    }

    /// `change` after a trip through its bytes.
    fn through_bytes(change: proto::ChartChangeBuilder) -> ChangeMessage {
        let bytes = ChangeMessage::new(change).unwrap().to_bytes().unwrap();
        ChangeMessage::from_bytes(bytes).unwrap()
    }

    #[test]
    fn a_clause_with_each_kind_of_condition_round_trips_through_the_format() {
        let set = Condition::set(
            vec!["origin".to_string()],
            vec![Some("color".to_string())],
            vec![strings(&["USA", "Japan"])],
        )
        .unwrap()
        .complement()
        .unwrap();
        let clause = Clause::new("plot")
            .partition("cylinders", Scalar::new(strings(&["4"])))
            .conditions([
                set,
                Condition::Range {
                    column: "weight".to_string(),
                    channel: Some("x".to_string()),
                    ends: numbers(&[Some(2000.0), None]),
                    exclude_start: true,
                    exclude_end: true,
                    cells: None,
                },
                Condition::Polygon {
                    x_column: "weight".to_string(),
                    y_column: "mpg".to_string(),
                    polygons: vec![(
                        numbers(&[Some(0.0), Some(1.0), Some(1.0)]),
                        numbers(&[Some(0.0), Some(0.0), Some(1.0)]),
                    )],
                    cells: None,
                },
                Condition::CyclicRange {
                    column: "longitude".to_string(),
                    channel: None,
                    start: 170.0,
                    end: -170.0,
                    period: 360.0,
                    cells: None,
                },
            ]);
        let format = clause_to_format(&clause).unwrap();
        let message = through_bytes(
            proto::ChartChange::builder()
                .selections([proto::SelectionClauses::new("brush").clauses([format])]),
        );
        let read = &message.message().selections[0].clauses[0];
        assert_eq!(read.owner, "plot");
        let back = clause_from_format(&message, read).unwrap();
        assert_eq!(format!("{back:?}"), format!("{clause:?}"));
    }

    #[test]
    fn scale_identities_round_trip_through_the_format() {
        let identities = [
            ScaleIdentity::Family {
                family: "weight".to_string(),
                channel: Channel::X,
            },
            ScaleIdentity::Plot {
                plot: Identity {
                    id: Id::Path("root.concat.children[*].plot".to_string()),
                    partition: [("origin".to_string(), strings(&["USA"]))].into(),
                },
                channel: Channel::Y,
                index: 1,
            },
        ];
        let domains = (identities.iter()).map(|identity| {
            proto::ScaleDomain::new(scale_key(identity), Value::list(numbers(&[Some(0.0)])))
        });
        let message = through_bytes(proto::ChartChange::builder().domains(domains));
        let read: Vec<ScaleIdentity> = (message.message().domains.iter())
            .map(|domain| scale_identity(&message, domain.scale.as_ref().unwrap()))
            .collect();
        assert_eq!(read, identities);
    }
}
