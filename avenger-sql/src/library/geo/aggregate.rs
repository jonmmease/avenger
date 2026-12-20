//! The aggregates of geometries: the area of the polygons of a group together, the geometries of
//! a group as one geometry, the line through them, and their bounding box. A `NULL` geometry is
//! left out, and a group without a geometry gives `NULL`.

use std::{collections::VecDeque, sync::Arc};

use datafusion::{
    arrow::{
        array::{Array, ArrayRef, AsArray, BinaryViewBuilder, Float64Array},
        datatypes::{DataType, Field, FieldRef, Float64Type},
    },
    common::{Result, ScalarValue},
    functions_aggregate::array_agg::array_agg_udaf,
    logical_expr::{
        function::{AccumulatorArgs, StateFieldsArgs},
        utils::{format_state_name, AggregateOrderSensitivity},
        Accumulator, AggregateUDF, AggregateUDFImpl, Signature, Volatility,
    },
};
use geo::{
    algorithm::bool_ops::unary_union,
    orient::{Direction, Orient},
};
use geo_types::Polygon;

use super::{
    derive::{areas, polygons_of},
    kernel::{non_finite, unknown},
    shape::{Body, Shape},
    wkb::{self, Bounds, COLLECTION, LINE, MULTIPOINT, POINT, POLYGON},
};
use crate::library::{error::value_err, form::geometry_field};

/// An aggregate of geometries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Kind {
    Union,
    Collect,
    MakeLine,
    Extent,
}

impl Kind {
    const ALL: [Kind; 4] = [Kind::Union, Kind::Collect, Kind::MakeLine, Kind::Extent];

    /// The name of the function in a plan.
    fn name(self) -> &'static str {
        match self {
            Kind::Union => "$st_union_agg",
            Kind::Collect => "$st_collect_agg",
            Kind::MakeLine => "$st_makeline_agg",
            Kind::Extent => "$st_extent",
        }
    }

    /// The kind of the function named `name` in a plan.
    pub(crate) fn of(name: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|kind| kind.name() == name)
    }
}

/// The aggregate of a kind over the geometries of a group.
#[derive(Debug, PartialEq, Eq, Hash)]
pub(crate) struct Geometries {
    kind: Kind,
    signature: Signature,
}

/// The aggregate of the kind `kind`.
pub(crate) fn udaf(kind: Kind) -> Arc<AggregateUDF> {
    Arc::new(AggregateUDF::new_from_impl(Geometries {
        kind,
        signature: Signature::exact(vec![DataType::BinaryView], Volatility::Immutable),
    }))
}

impl AggregateUDFImpl for Geometries {
    fn name(&self) -> &str {
        self.kind.name()
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        Ok(DataType::BinaryView)
    }

    fn return_field(&self, _: &[FieldRef]) -> Result<FieldRef> {
        Ok(Arc::new(geometry_field(self.name())))
    }

    /// The box of the group for a bounding box, and the geometries of the group, with the
    /// values of their order, for another aggregate.
    fn state_fields(&self, args: StateFieldsArgs) -> Result<Vec<FieldRef>> {
        if self.kind != Kind::Extent {
            return array_agg_udaf().state_fields(args);
        }
        let side = |side| {
            let name = format_state_name(args.name, side);
            Arc::new(Field::new(name, DataType::Float64, true))
        };
        Ok(["min_x", "min_y", "max_x", "max_y"].map(side).to_vec())
    }

    fn accumulator(&self, args: AccumulatorArgs) -> Result<Box<dyn Accumulator>> {
        Ok(match self.kind {
            Kind::Extent => Box::new(Extent::Total(None)),
            kind => Box::new(Collected {
                kind,
                geometries: array_agg_udaf().accumulator(args)?,
            }),
        })
    }

    /// The accumulator of a window frame, from which rows leave.
    fn create_sliding_accumulator(&self, args: AccumulatorArgs) -> Result<Box<dyn Accumulator>> {
        match self.kind {
            Kind::Extent => Ok(Box::new(Extent::Rows(VecDeque::new()))),
            _ => self.accumulator(args),
        }
    }

    /// The accumulator of the geometries puts them in order, also where the input has the
    /// order, so the aggregate is the same for each input.
    fn with_beneficial_ordering(
        self: Arc<Self>,
        _: bool,
    ) -> Result<Option<Arc<dyn AggregateUDFImpl>>> {
        Ok(Some(self))
    }

    /// The order of the geometries of a group is the order of the parts of their collection and
    /// of the points of their line, and it does not change their area or their box.
    fn order_sensitivity(&self) -> AggregateOrderSensitivity {
        match self.kind {
            Kind::Collect | Kind::MakeLine => AggregateOrderSensitivity::SoftRequirement,
            Kind::Union | Kind::Extent => AggregateOrderSensitivity::Insensitive,
        }
    }
}

/// The accumulator of an aggregate that reads the geometries of its group together: the
/// accumulator of an array of them, which keeps their order, and the aggregate of the array.
#[derive(Debug)]
struct Collected {
    kind: Kind,
    geometries: Box<dyn Accumulator>,
}

impl Accumulator for Collected {
    fn update_batch(&mut self, values: &[ArrayRef]) -> Result<()> {
        self.geometries.update_batch(values)
    }

    fn merge_batch(&mut self, states: &[ArrayRef]) -> Result<()> {
        self.geometries.merge_batch(states)
    }

    fn state(&mut self) -> Result<Vec<ScalarValue>> {
        self.geometries.state()
    }

    fn retract_batch(&mut self, values: &[ArrayRef]) -> Result<()> {
        self.geometries.retract_batch(values)
    }

    fn supports_retract_batch(&self) -> bool {
        self.geometries.supports_retract_batch()
    }

    fn evaluate(&mut self) -> Result<ScalarValue> {
        let ScalarValue::List(list) = self.geometries.evaluate()? else {
            return value_err!("the geometries of a group are not an array");
        };
        let rows = match list.is_empty() || list.is_null(0) {
            true => None,
            false => Some(list.value(0)),
        };
        let rows = rows.as_ref().map(|rows| rows.as_binary_view());
        let geometries: Vec<&[u8]> = rows.iter().flat_map(|rows| rows.iter().flatten()).collect();
        let result = match self.kind {
            Kind::Union => union(&geometries, "ST_Union_Agg")?,
            Kind::Collect => collect(&geometries)?,
            Kind::MakeLine => line(&geometries)?,
            Kind::Extent => unreachable!("a bounding box keeps no geometries"),
        };
        Ok(ScalarValue::BinaryView(result))
    }

    fn size(&self) -> usize {
        size_of_val(self) + self.geometries.size()
    }
}

/// The area of the polygons of the geometries together: a polygon or a multipolygon with an x
/// and a y only. One geometry that is a polygon with points is the result, and geometries
/// without points give a geometry without points.
fn union(geometries: &[&[u8]], name: &str) -> Result<Option<Vec<u8>>> {
    let mut polygons: Vec<Polygon> = Vec::new();
    for bytes in geometries {
        // The union reads the direction of a ring: a hole goes against its polygon.
        let oriented = polygons_of(bytes, name)?.orient(Direction::Default);
        polygons.extend(oriented.0);
    }
    Ok(match geometries {
        [] => None,
        [one] if !polygons.is_empty() && kind_of(one) == Some(POLYGON) => Some(one.to_vec()),
        _ => {
            let mut result = Vec::new();
            match polygons.is_empty() {
                // Geometries without points give the last of their kinds, with an x and a y.
                true => {
                    let kind = geometries.iter().filter_map(|bytes| kind_of(bytes)).max();
                    Shape::empty(kind.unwrap_or(POLYGON), false, false).write(&mut result);
                }
                false => wkb::put_value(&mut result, &areas(unary_union(&polygons))),
            }
            Some(result)
        }
    })
}

/// The area of the polygons of a geometry together, as the union of a group of one geometry.
pub(super) fn st_unaryunion(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    let mut out = BinaryViewBuilder::with_capacity(rows);
    for i in 0..rows {
        match super::kernel::bytes(&arrays[0], i) {
            Some(bytes) => out.append_option(union(&[bytes], "ST_UnaryUnion")?),
            None => out.append_null(),
        }
    }
    Ok(Arc::new(out.finish()))
}

/// The kind of a geometry, from its header.
fn kind_of(bytes: &[u8]) -> Option<u32> {
    wkb::header(bytes, 0).map(|header| header.kind)
}

/// The geometries as one: a multi geometry of points, of lines or of polygons, and a
/// collection of others.
fn collect(geometries: &[&[u8]]) -> Result<Option<Vec<u8>>> {
    let read = |bytes: &&[u8]| -> Result<Shape> {
        let shape = Shape::of(bytes)?;
        if !shape.is_finite() {
            return non_finite();
        }
        Ok(shape)
    };
    let parts = geometries.iter().map(read).collect::<Result<Vec<_>>>()?;
    let Some(first) = parts.first() else {
        return Ok(None);
    };
    let kind = first.kind;
    let (z, m) = first.effective_form();
    if parts.iter().any(|part| part.effective_form() != (z, m)) {
        return value_err!("ST_Collect_Agg takes geometries of the same dimensions");
    }
    let kind = match kind <= POLYGON && parts.iter().all(|part| part.kind == kind) {
        true => kind + 3,
        false => COLLECTION,
    };
    let body = Body::Parts(parts);
    let mut result = Vec::new();
    Shape { kind, z, m, body }.write(&mut result);
    Ok(Some(result))
}

/// The line through the points, the multipoints and the lines of the geometries, with the Z
/// and the M of any of them. A point takes 0 for a Z or an M that it lacks, and a line must
/// have both. A line leaves out its first point where the line so far ends at that point.
/// Other geometries add no point, and geometries of them alone give no line.
fn line(geometries: &[&[u8]]) -> Result<Option<Vec<u8>>> {
    let mut parts = Vec::new();
    for bytes in geometries {
        let shape = Shape::of(bytes)?;
        if !shape.is_finite() {
            return non_finite();
        }
        match shape.kind {
            POINT | LINE => parts.push(shape),
            MULTIPOINT => {
                if let Body::Parts(points) = shape.body {
                    parts.extend(points);
                }
                // A multipoint without points still gives a line.
                parts.push(Shape::empty(POINT, shape.z, shape.m));
            }
            _ => {}
        }
    }
    if parts.is_empty() {
        return Ok(None);
    }
    let z = parts.iter().any(|part| part.z);
    let m = parts.iter().any(|part| part.m);
    let dims = 2 + usize::from(z) + usize::from(m);
    let mut numbers: Vec<f64> = Vec::new();
    for part in parts {
        if part.kind == LINE && !part.is_empty() && (part.z, part.m) != (z, m) {
            return value_err!("ST_MakeLine_Agg takes lines of the same dimensions");
        }
        let kind = part.kind;
        let Body::Coords(coordinates) = part.with_form(z, m).body else {
            continue;
        };
        // A line leaves out its first point where the line so far ends there.
        let last = numbers
            .len()
            .checked_sub(dims)
            .map(|at| &numbers[at..at + 2]);
        let repeats = kind == LINE && last.is_some() && last == coordinates.get(..2);
        numbers.extend(&coordinates[if repeats { dims } else { 0 }..]);
    }
    let body = Body::Coords(numbers);
    let mut result = Vec::new();
    let kind = LINE;
    Shape { kind, z, m, body }.write(&mut result);
    Ok(Some(result))
}

/// The bounding box of a geometry, or `None` for a geometry without points.
fn bounds(bytes: &[u8]) -> Result<Option<[f64; 4]>> {
    match wkb::bounds(bytes) {
        Bounds::Box(b) => Ok((b[0] <= b[2] && b[1] <= b[3]).then_some(b)),
        Bounds::NonFinite => non_finite(),
        Bounds::Invalid => unknown(),
    }
}

/// The box of two boxes.
fn around(a: Option<[f64; 4]>, b: Option<[f64; 4]>) -> Option<[f64; 4]> {
    match (a, b) {
        (Some(a), Some(b)) => Some([
            a[0].min(b[0]),
            a[1].min(b[1]),
            a[2].max(b[2]),
            a[3].max(b[3]),
        ]),
        (one, None) | (None, one) => one,
    }
}

/// The accumulator of a bounding box.
#[derive(Debug)]
enum Extent {
    /// The box of the rows so far.
    Total(Option<[f64; 4]>),
    /// The box of each row of a window frame, in the order of the rows.
    Rows(VecDeque<Option<[f64; 4]>>),
}

impl Extent {
    fn total(&self) -> Option<[f64; 4]> {
        match self {
            Extent::Total(total) => *total,
            Extent::Rows(rows) => rows.iter().copied().fold(None, around),
        }
    }
}

impl Accumulator for Extent {
    fn update_batch(&mut self, values: &[ArrayRef]) -> Result<()> {
        for geometry in values[0].as_binary_view() {
            let found = geometry.map(bounds).transpose()?.flatten();
            match self {
                Extent::Total(total) => *total = around(*total, found),
                Extent::Rows(rows) => rows.push_back(found),
            }
        }
        Ok(())
    }

    fn retract_batch(&mut self, values: &[ArrayRef]) -> Result<()> {
        if let Extent::Rows(rows) = self {
            rows.drain(..values[0].len().min(rows.len()));
        }
        Ok(())
    }

    fn supports_retract_batch(&self) -> bool {
        matches!(self, Extent::Rows(_))
    }

    fn merge_batch(&mut self, states: &[ArrayRef]) -> Result<()> {
        let sides: Vec<&Float64Array> = (states.iter())
            .map(|side| side.as_primitive::<Float64Type>())
            .collect();
        for i in 0..sides[0].len() {
            let found = sides[0]
                .is_valid(i)
                .then(|| [0, 1, 2, 3].map(|side| sides[side].value(i)));
            match self {
                Extent::Total(total) => *total = around(*total, found),
                Extent::Rows(rows) => rows.push_back(found),
            }
        }
        Ok(())
    }

    fn state(&mut self) -> Result<Vec<ScalarValue>> {
        let total = self.total();
        let side = |side: usize| ScalarValue::Float64(total.map(|total| total[side]));
        Ok([0, 1, 2, 3].map(side).to_vec())
    }

    /// The box as a polygon, or as a line or a point for a box without a width or a height.
    fn evaluate(&mut self) -> Result<ScalarValue> {
        let Some([x0, y0, x1, y1]) = self.total() else {
            return Ok(ScalarValue::BinaryView(None));
        };
        let mut out = Vec::new();
        match (x0 == x1, y0 == y1) {
            (true, true) => wkb::put_point(&mut out, x0, y0),
            (true, _) | (_, true) => wkb::put_line(&mut out, [(x0, y0), (x1, y1)].into_iter()),
            _ => {
                wkb::put_header(&mut out, POLYGON, false, false);
                wkb::put_count(&mut out, 1);
                let corners = [(x0, y0), (x0, y1), (x1, y1), (x1, y0), (x0, y0)];
                wkb::put_ring(&mut out, corners.into_iter());
            }
        }
        Ok(ScalarValue::BinaryView(Some(out)))
    }

    fn size(&self) -> usize {
        let rows = match self {
            Extent::Total(_) => 0,
            Extent::Rows(rows) => rows.capacity() * size_of::<Option<[f64; 4]>>(),
        };
        size_of_val(self) + rows
    }
}
