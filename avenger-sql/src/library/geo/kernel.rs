//! The geometry functions as functions of DataFusion: each has one function for all of its
//! forms, which travels in a plan as its name alone.

use std::{
    hash::{Hash, Hasher},
    sync::{Arc, LazyLock},
};

use datafusion::{
    arrow::{
        array::{
            Array, ArrayRef, AsArray, BinaryViewBuilder, BooleanBuilder, Float64Builder,
            StringViewBuilder,
        },
        datatypes::{DataType, FieldRef, Float64Type},
    },
    common::Result,
    logical_expr::{
        cast, lit, ColumnarValue, Expr, ReturnFieldArgs, ScalarFunctionArgs, ScalarUDF,
        ScalarUDFImpl, Signature, TypeSignature, Volatility,
    },
};
use geo::{Centroid, Distance, Euclidean, Intersects};

use super::{
    access, build, check, derive, dump, edit, intersection, lines, nearest, relate, split, text,
    wkb::{self, apart, Boxes, Header, LINE, POINT},
};
use crate::library::{error::value_err, form::geometry_field, Call, CallError};

#[derive(Debug, Clone, Copy)]
enum Out {
    Geometry,
    Float,
    Bool,
    Text,
    Int,
    /// The parts of a geometry, as `ST_Dump` gives them.
    Parts,
}

/// The values of the rows of a call from its arguments, each of which has a row for each row
/// of the call, or one row that every row of the call reads.
type Run = fn(&[ArrayRef], usize) -> Result<ArrayRef>;

#[derive(Debug)]
struct Kernel {
    name: &'static str,
    out: Out,
    run: Run,
    signature: Signature,
}

impl PartialEq for Kernel {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
    }
}

impl Eq for Kernel {}

impl Hash for Kernel {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.name.hash(state)
    }
}

impl ScalarUDFImpl for Kernel {
    fn name(&self) -> &str {
        self.name
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        Ok(match self.out {
            Out::Geometry => DataType::BinaryView,
            Out::Float => DataType::Float64,
            Out::Bool => DataType::Boolean,
            Out::Text => DataType::Utf8View,
            Out::Int => DataType::Int64,
            Out::Parts => dump::parts_type(),
        })
    }

    fn return_field_from_args(&self, args: ReturnFieldArgs) -> Result<FieldRef> {
        Ok(Arc::new(match self.out {
            Out::Geometry => geometry_field(self.name),
            _ => {
                let types: Vec<DataType> = (args.arg_fields.iter())
                    .map(|field| field.data_type().clone())
                    .collect();
                datafusion::arrow::datatypes::Field::new(self.name, self.return_type(&types)?, true)
            }
        }))
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        // A constant argument stays one row, which every row of the call reads.
        let arrays = (args.args.iter())
            .map(|arg| match arg {
                ColumnarValue::Array(array) => Ok(array.clone()),
                ColumnarValue::Scalar(scalar) => scalar.to_array_of_size(1),
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(ColumnarValue::Array((self.run)(&arrays, args.number_rows)?))
    }
}

const G: DataType = DataType::BinaryView;
const F: DataType = DataType::Float64;
const I: DataType = DataType::Int64;

static KERNELS: LazyLock<Vec<Arc<ScalarUDF>>> = LazyLock::new(|| {
    let kernel = |name, forms: &[&[DataType]], out, run| {
        let forms = forms.iter().map(|form| TypeSignature::Exact(form.to_vec()));
        Arc::new(ScalarUDF::new_from_impl(Kernel {
            name,
            out,
            run,
            signature: Signature::one_of(forms.collect(), Volatility::Immutable),
        }))
    };
    vec![
        kernel(
            "$st_geomfromtext",
            &[&[DataType::Utf8View]],
            Out::Geometry,
            st_geomfromtext,
        ),
        kernel("$st_astext", &[&[G]], Out::Text, st_astext),
        kernel("$st_point", &[&[F, F]], Out::Geometry, st_point),
        kernel("$st_makeline", &[&[G, G]], Out::Geometry, st_makeline),
        kernel("$st_translate", &[&[G, F, F]], Out::Geometry, st_translate),
        kernel(
            "$st_rotate",
            &[&[G, F], &[G, F, F, F], &[G, F, G]],
            Out::Geometry,
            st_rotate,
        ),
        kernel(
            "$st_scale",
            &[&[G, F, F], &[G, G], &[G, G, G]],
            Out::Geometry,
            st_scale,
        ),
        kernel("$st_centroid", &[&[G]], Out::Geometry, st_centroid),
        kernel("$st_x", &[&[G]], Out::Float, st_x),
        kernel("$st_y", &[&[G]], Out::Float, st_y),
        kernel("$st_area", &[&[G]], Out::Float, st_area),
        kernel("$st_intersects", &[&[G, G]], Out::Bool, st_intersects),
        kernel("$st_dwithin", &[&[G, G, F]], Out::Bool, st_dwithin),
        kernel(
            "$st_intersection",
            &[&[G, G]],
            Out::Geometry,
            st_intersection,
        ),
        kernel("$st_boundary", &[&[G]], Out::Geometry, access::st_boundary),
        kernel(
            "$st_exteriorring",
            &[&[G]],
            Out::Geometry,
            access::st_exteriorring,
        ),
        kernel(
            "$st_numgeometries",
            &[&[G]],
            Out::Int,
            access::st_numgeometries,
        ),
        kernel(
            "$st_geometryn",
            &[&[G, I]],
            Out::Geometry,
            access::st_geometryn,
        ),
        kernel("$st_npoints", &[&[G]], Out::Int, access::st_npoints),
        kernel("$st_pointn", &[&[G, I]], Out::Geometry, access::st_pointn),
        kernel(
            "$st_geometrytype",
            &[&[G]],
            Out::Text,
            access::st_geometrytype,
        ),
        kernel("$st_dimension", &[&[G]], Out::Int, access::st_dimension),
        kernel("$st_coorddim", &[&[G]], Out::Int, access::st_coorddim),
        kernel("$st_numpoints", &[&[G]], Out::Int, access::st_numpoints),
        kernel(
            "$st_numinteriorrings",
            &[&[G]],
            Out::Int,
            access::st_numinteriorrings,
        ),
        kernel("$st_nrings", &[&[G]], Out::Int, access::st_nrings),
        kernel("$st_isempty", &[&[G]], Out::Bool, access::st_isempty),
        kernel("$st_isclosed", &[&[G]], Out::Bool, access::st_isclosed),
        kernel(
            "$st_iscollection",
            &[&[G]],
            Out::Bool,
            access::st_iscollection,
        ),
        kernel("$st_hasz", &[&[G]], Out::Bool, access::st_hasz),
        kernel("$st_hasm", &[&[G]], Out::Bool, access::st_hasm),
        kernel(
            "$st_startpoint",
            &[&[G]],
            Out::Geometry,
            access::st_startpoint,
        ),
        kernel("$st_endpoint", &[&[G]], Out::Geometry, access::st_endpoint),
        kernel("$st_envelope", &[&[G]], Out::Geometry, access::st_envelope),
        kernel("$st_points", &[&[G]], Out::Geometry, access::st_points),
        kernel(
            "$st_interiorringn",
            &[&[G, I]],
            Out::Geometry,
            access::st_interiorringn,
        ),
        kernel("$st_xmin", &[&[G]], Out::Float, access::st_xmin),
        kernel("$st_ymin", &[&[G]], Out::Float, access::st_ymin),
        kernel("$st_xmax", &[&[G]], Out::Float, access::st_xmax),
        kernel("$st_ymax", &[&[G]], Out::Float, access::st_ymax),
        kernel("$st_length", &[&[G]], Out::Float, access::st_length),
        kernel("$st_perimeter", &[&[G]], Out::Float, access::st_perimeter),
        kernel("$st_z", &[&[G]], Out::Float, st_z),
        kernel("$st_m", &[&[G]], Out::Float, st_m),
        kernel("$st_azimuth", &[&[G, G]], Out::Float, access::st_azimuth),
        kernel(
            "$st_angle",
            &[&[G, G], &[G, G, G], &[G, G, G, G]],
            Out::Float,
            access::st_angle,
        ),
        kernel(
            "$st_makepoint",
            &[&[F, F], &[F, F, F], &[F, F, F, F]],
            Out::Geometry,
            build::st_makepoint,
        ),
        kernel("$st_pointm", &[&[F, F, F]], Out::Geometry, build::st_pointm),
        kernel(
            "$st_makeenvelope",
            &[&[F, F, F, F]],
            Out::Geometry,
            build::st_makeenvelope,
        ),
        kernel(
            "$st_makepolygon",
            &[&[G]],
            Out::Geometry,
            build::st_makepolygon,
        ),
        kernel("$st_collect", &[&[G, G]], Out::Geometry, build::st_collect),
        kernel("$st_multi", &[&[G]], Out::Geometry, build::st_multi),
        kernel(
            "$st_geomfromtext_of",
            &[&[DataType::Utf8View, I]],
            Out::Geometry,
            build::st_geomfromtext_of,
        ),
        kernel(
            "$st_geomfromwkb_of",
            &[&[G, I]],
            Out::Geometry,
            build::st_geomfromwkb_of,
        ),
        kernel(
            "$st_affine",
            &[&[G, F, F, F, F, F, F]],
            Out::Geometry,
            st_affine,
        ),
        kernel(
            "$st_transscale",
            &[&[G, F, F, F, F]],
            Out::Geometry,
            st_transscale,
        ),
        kernel("$st_reverse", &[&[G]], Out::Geometry, edit::st_reverse),
        kernel(
            "$st_flipcoordinates",
            &[&[G]],
            Out::Geometry,
            edit::st_flipcoordinates,
        ),
        kernel("$st_force2d", &[&[G]], Out::Geometry, edit::st_force2d),
        kernel("$st_force3d", &[&[G]], Out::Geometry, edit::st_force3d),
        kernel(
            "$st_forcepolygoncw",
            &[&[G]],
            Out::Geometry,
            edit::st_forcepolygoncw,
        ),
        kernel(
            "$st_forcepolygonccw",
            &[&[G]],
            Out::Geometry,
            edit::st_forcepolygonccw,
        ),
        kernel(
            "$st_removerepeatedpoints",
            &[&[G]],
            Out::Geometry,
            edit::st_removerepeatedpoints,
        ),
        kernel(
            "$st_addpoint",
            &[&[G, G], &[G, G, I]],
            Out::Geometry,
            edit::st_addpoint,
        ),
        kernel(
            "$st_removepoint",
            &[&[G, I]],
            Out::Geometry,
            edit::st_removepoint,
        ),
        kernel(
            "$st_setpoint",
            &[&[G, I, G]],
            Out::Geometry,
            edit::st_setpoint,
        ),
        kernel(
            "$st_snaptogrid",
            &[&[G, F], &[G, F, F]],
            Out::Geometry,
            edit::st_snaptogrid,
        ),
        kernel(
            "$st_collectionextract",
            &[&[G, I]],
            Out::Geometry,
            edit::st_collectionextract,
        ),
        kernel(
            "$st_segmentize",
            &[&[G, F]],
            Out::Geometry,
            edit::st_segmentize,
        ),
        kernel("$st_relate", &[&[G, G]], Out::Text, relate::st_relate),
        kernel(
            "$st_relate_match",
            &[&[G, G, DataType::Utf8View]],
            Out::Bool,
            relate::st_relate,
        ),
        kernel("$st_contains", &[&[G, G]], Out::Bool, relate::st_contains),
        kernel("$st_within", &[&[G, G]], Out::Bool, relate::st_within),
        kernel("$st_covers", &[&[G, G]], Out::Bool, relate::st_covers),
        kernel("$st_coveredby", &[&[G, G]], Out::Bool, relate::st_coveredby),
        kernel("$st_touches", &[&[G, G]], Out::Bool, relate::st_touches),
        kernel("$st_crosses", &[&[G, G]], Out::Bool, relate::st_crosses),
        kernel("$st_overlaps", &[&[G, G]], Out::Bool, relate::st_overlaps),
        kernel("$st_disjoint", &[&[G, G]], Out::Bool, relate::st_disjoint),
        kernel("$st_equals", &[&[G, G]], Out::Bool, relate::st_equals),
        kernel(
            "$st_containsproperly",
            &[&[G, G]],
            Out::Bool,
            relate::st_containsproperly,
        ),
        kernel("$st_distance", &[&[G, G]], Out::Float, relate::st_distance),
        kernel(
            "$st_hausdorffdistance",
            &[&[G, G]],
            Out::Float,
            relate::st_hausdorffdistance,
        ),
        kernel(
            "$st_frechetdistance",
            &[&[G, G]],
            Out::Float,
            relate::st_frechetdistance,
        ),
        kernel(
            "$st_convexhull",
            &[&[G]],
            Out::Geometry,
            derive::st_convexhull,
        ),
        kernel(
            "$st_orientedenvelope",
            &[&[G]],
            Out::Geometry,
            derive::st_orientedenvelope,
        ),
        kernel(
            "$st_pointonsurface",
            &[&[G]],
            Out::Geometry,
            derive::st_pointonsurface,
        ),
        kernel(
            "$st_delaunaytriangles",
            &[&[G]],
            Out::Geometry,
            derive::st_delaunaytriangles,
        ),
        kernel(
            "$st_simplify",
            &[&[G, F]],
            Out::Geometry,
            lines::st_simplify,
        ),
        kernel(
            "$st_simplifyvw",
            &[&[G, F]],
            Out::Geometry,
            lines::st_simplifyvw,
        ),
        kernel(
            "$st_chaikinsmoothing",
            &[&[G], &[G, I]],
            Out::Geometry,
            lines::st_chaikinsmoothing,
        ),
        kernel(
            "$st_buffer",
            &[&[G, F], &[G, F, I], &[G, F, DataType::Utf8View]],
            Out::Geometry,
            derive::st_buffer,
        ),
        kernel("$st_union", &[&[G, G]], Out::Geometry, derive::st_union),
        kernel(
            "$st_difference",
            &[&[G, G]],
            Out::Geometry,
            derive::st_difference,
        ),
        kernel(
            "$st_symdifference",
            &[&[G, G]],
            Out::Geometry,
            derive::st_symdifference,
        ),
        kernel("$st_isvalid", &[&[G]], Out::Bool, check::st_isvalid),
        kernel("$st_issimple", &[&[G]], Out::Bool, check::st_issimple),
        kernel("$st_isring", &[&[G]], Out::Bool, check::st_isring),
        kernel(
            "$st_lineinterpolatepoint",
            &[&[G, F]],
            Out::Geometry,
            check::st_lineinterpolatepoint,
        ),
        kernel("$st_dump", &[&[G]], Out::Parts, dump::st_dump),
        kernel("$st_split", &[&[G, G]], Out::Geometry, split::st_split),
        kernel(
            "$st_project",
            &[&[G, F, F], &[G, G, F]],
            Out::Geometry,
            build::st_project,
        ),
        kernel(
            "$st_shortestline",
            &[&[G, G]],
            Out::Geometry,
            nearest::st_shortestline,
        ),
        kernel(
            "$st_closestpoint",
            &[&[G, G]],
            Out::Geometry,
            nearest::st_closestpoint,
        ),
        kernel(
            "$st_linelocatepoint",
            &[&[G, G]],
            Out::Float,
            check::st_linelocatepoint,
        ),
    ]
});

/// The functions of the geometry functions, which have no state.
pub(in crate::library) fn kernels() -> impl Iterator<Item = Arc<ScalarUDF>> {
    KERNELS.iter().cloned()
}

/// A mapping of a form to the function `name`, with each argument cast to the type of `types`.
pub(super) fn call(
    name: &'static str,
    types: &'static [DataType],
) -> impl Fn(&Call) -> Result<Expr, CallError> + Send + Sync + 'static {
    let udf = (KERNELS.iter().find(|udf| udf.name() == name))
        .unwrap_or_else(|| panic!("no geometry function {name}"))
        .clone();
    move |call| {
        let args = (0..types.len()).map(|i| cast(call.arg(i), types[i].clone()));
        Ok(udf.call(args.collect()))
    }
}

/// A mapping of a form to the function `name` as `call` gives it, with the kind of a geometry
/// as one more argument.
pub(super) fn call_of(
    name: &'static str,
    types: &'static [DataType],
    kind: u32,
) -> impl Fn(&Call) -> Result<Expr, CallError> + Send + Sync + 'static {
    let udf = (KERNELS.iter().find(|udf| udf.name() == name))
        .unwrap_or_else(|| panic!("no geometry function {name}"))
        .clone();
    move |call| {
        let args = (0..types.len()).map(|i| cast(call.arg(i), types[i].clone()));
        Ok(udf.call(args.chain([lit(i64::from(kind))]).collect()))
    }
}

/// The well-known binary of row `i` of an argument.
pub(super) fn bytes(array: &ArrayRef, i: usize) -> Option<&[u8]> {
    let array = array.as_binary_view();
    let i = if array.len() == 1 { 0 } else { i };
    array.is_valid(i).then(|| array.value(i))
}

pub(super) fn number(array: &ArrayRef, i: usize) -> Option<f64> {
    let array = array.as_primitive::<Float64Type>();
    let i = if array.len() == 1 { 0 } else { i };
    array.is_valid(i).then(|| array.value(i))
}

pub(super) fn unknown<T>() -> Result<T> {
    value_err!("a geometry is not well-known binary")
}

/// The geometry of `bytes` as a value of the `geo` crate.
/// The numbers of the points are finite, because the algorithms of the crate compare them.
pub(super) fn value(bytes: &[u8]) -> Result<geo_types::Geometry> {
    let geometry = wkb::value(bytes).map_or_else(unknown, Ok)?;
    if !finite(&geometry) {
        return value_err!("the geometry has a coordinate that is NaN or infinite");
    }
    Ok(geometry)
}

/// Whether each x and each y of a geometry is a number that is not infinite.
pub(super) fn finite(geometry: &geo_types::Geometry) -> bool {
    use geo::CoordsIter;
    (geometry.coords_iter()).all(|c| c.x.is_finite() && c.y.is_finite())
}

/// The header of the point of `bytes`, with the error of `function` for another geometry, or
/// `None` for an empty point.
fn point(bytes: &[u8], function: &str) -> Result<Option<Header>> {
    let Some(header) = wkb::header(bytes, 0) else {
        return unknown();
    };
    if header.kind != POINT || bytes.len() < header.body + 8 * header.dimensions() {
        return value_err!("{function} takes a point");
    }
    let empty = (0..2).all(|n| header.number(bytes, header.body + 8 * n).is_nan());
    Ok((!empty).then_some(header))
}

/// The x and y of the point of `bytes`, which are not numbers of an empty point.
pub(super) fn point_xy(bytes: &[u8], function: &str) -> Result<(f64, f64)> {
    Ok(match point(bytes, function)? {
        Some(h) => (h.number(bytes, h.body), h.number(bytes, h.body + 8)),
        None => (f64::NAN, f64::NAN),
    })
}

fn st_geomfromtext(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    let texts = arrays[0].as_string_view();
    let mut out = BinaryViewBuilder::with_capacity(rows);
    for i in 0..rows {
        let i = if texts.len() == 1 { 0 } else { i };
        if texts.is_null(i) {
            out.append_null();
            continue;
        }
        match text::read(texts.value(i)) {
            Ok(bytes) => out.append_value(bytes),
            Err(reason) => return value_err!("ST_GeomFromText takes well-known text: {reason}"),
        }
    }
    Ok(Arc::new(out.finish()))
}

fn st_astext(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    let mut out = StringViewBuilder::with_capacity(rows);
    for i in 0..rows {
        match bytes(&arrays[0], i) {
            Some(bytes) => out.append_value(text::text(bytes).map_or_else(unknown, Ok)?),
            None => out.append_null(),
        }
    }
    Ok(Arc::new(out.finish()))
}

fn st_point(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    let mut out = BinaryViewBuilder::with_capacity(rows);
    let mut point = Vec::new();
    for i in 0..rows {
        let (Some(x), Some(y)) = (number(&arrays[0], i), number(&arrays[1], i)) else {
            out.append_null();
            continue;
        };
        point.clear();
        wkb::put_point(&mut point, x, y);
        out.append_value(&point);
    }
    Ok(Arc::new(out.finish()))
}

/// The line of the points of two geometries, each a point or a line, with the Z and M of
/// either. A point takes 0 for a Z or an M that it lacks, and a line must have both.
fn st_makeline(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    let mut out = BinaryViewBuilder::with_capacity(rows);
    let mut line = Vec::new();
    for i in 0..rows {
        let (Some(a), Some(b)) = (bytes(&arrays[0], i), bytes(&arrays[1], i)) else {
            out.append_null();
            continue;
        };
        let mut parts = Vec::with_capacity(2);
        for bytes in [a, b] {
            let Some(header) = wkb::header(bytes, 0) else {
                return unknown();
            };
            if header.kind != POINT && header.kind != LINE {
                return value_err!("ST_MakeLine takes points and lines");
            }
            let mut sequence = None;
            wkb::sequences(bytes, 0, &mut |s| sequence = Some((s.start, s.count)));
            let Some((start, count)) = sequence else {
                return unknown();
            };
            // An empty point has no coordinate.
            let count = match header.kind == POINT && point(bytes, "ST_MakeLine")?.is_none() {
                true => 0,
                false => count,
            };
            parts.push((bytes, header, start, count));
        }
        let z = parts.iter().any(|part| part.1.z);
        let m = parts.iter().any(|part| part.1.m);
        line.clear();
        wkb::put_header(&mut line, LINE, z, m);
        wkb::put_count(&mut line, 0);
        let mut count = 0u32;
        let mut last = None;
        for (bytes, header, start, coordinates) in parts {
            if header.kind == LINE && coordinates > 0 && (header.z, header.m) != (z, m) {
                return value_err!("ST_MakeLine takes lines of the same dimensions");
            }
            for c in 0..coordinates {
                let at = start + c * 8 * header.dimensions();
                let xy = (header.number(bytes, at), header.number(bytes, at + 8));
                // A line leaves out its first point where the line so far ends there.
                if header.kind == LINE && c == 0 && last == Some(xy) {
                    continue;
                }
                last = Some(xy);
                wkb::put_xy(&mut line, xy.0, xy.1);
                let mut rest = at + 16;
                for (wanted, has) in [(z, header.z), (m, header.m)] {
                    if wanted {
                        let value = if has { header.number(bytes, rest) } else { 0.0 };
                        line.extend(value.to_le_bytes());
                    }
                    rest += 8 * usize::from(has);
                }
                count += 1;
            }
        }
        line[5..9].copy_from_slice(&count.to_le_bytes());
        out.append_value(&line);
    }
    Ok(Arc::new(out.finish()))
}

/// A change of the coordinates of a geometry.
enum Move {
    /// `[a, b, c, d, e, f]`: x' = a x + b y + e and y' = c x + d y + f.
    Affine([f64; 6]),
    /// The factors of x, y, Z and M, about an origin.
    Scale([f64; 4], Option<(f64, f64)>),
}

/// The geometries of the first argument with the coordinates that the move of each row gives.
fn moved(
    arrays: &[ArrayRef],
    rows: usize,
    f: impl Fn(usize) -> Result<Option<Move>>,
) -> Result<ArrayRef> {
    let mut out = BinaryViewBuilder::with_capacity(rows);
    // A moved geometry has the layout of its input: a copy of the bytes with new numbers.
    let mut copy = Vec::new();
    for i in 0..rows {
        let Some(bytes) = bytes(&arrays[0], i) else {
            out.append_null();
            continue;
        };
        let Some(change) = f(i)? else {
            out.append_null();
            continue;
        };
        copy.clear();
        copy.extend_from_slice(bytes);
        let known = wkb::sequences(bytes, 0, &mut |s| {
            for i in 0..s.count {
                let (x, y) = s.xy(bytes, i);
                match &change {
                    Move::Affine([a, b, c, d, e, f]) => {
                        s.set(&mut copy, i, 0, a * x + b * y + e);
                        s.set(&mut copy, i, 1, c * x + d * y + f);
                    }
                    Move::Scale(factors, origin) => {
                        let (ox, oy) = origin.unwrap_or((0.0, 0.0));
                        let scaled = |v: f64, o: f64, factor: f64| match origin {
                            Some(_) => (v - o) * factor + o,
                            None => v * factor,
                        };
                        s.set(&mut copy, i, 0, scaled(x, ox, factors[0]));
                        s.set(&mut copy, i, 1, scaled(y, oy, factors[1]));
                        let mut n = 2;
                        for (has, factor) in [(s.header.z, factors[2]), (s.header.m, factors[3])] {
                            if has {
                                let value = s.header.number(bytes, s.at(i, n));
                                s.set(&mut copy, i, n, value * factor);
                                n += 1;
                            }
                        }
                    }
                }
            }
        });
        if known.is_none() {
            return unknown();
        }
        out.append_value(&copy);
    }
    Ok(Arc::new(out.finish()))
}

fn st_translate(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    moved(arrays, rows, |i| {
        let (Some(dx), Some(dy)) = (number(&arrays[1], i), number(&arrays[2], i)) else {
            return Ok(None);
        };
        Ok(Some(Move::Affine([1.0, 0.0, 0.0, 1.0, dx, dy])))
    })
}

fn st_affine(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    moved(arrays, rows, |i| {
        let numbers: Option<Vec<f64>> = (1..7).map(|n| number(&arrays[n], i)).collect();
        Ok(numbers.map(|n| Move::Affine([n[0], n[1], n[2], n[3], n[4], n[5]])))
    })
}

/// The geometry moved by an offset and then scaled.
fn st_transscale(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    moved(arrays, rows, |i| {
        let numbers: Option<Vec<f64>> = (1..5).map(|n| number(&arrays[n], i)).collect();
        Ok(numbers.map(|n| Move::Affine([n[2], 0.0, 0.0, n[3], n[0] * n[2], n[1] * n[3]])))
    })
}

fn st_rotate(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    moved(arrays, rows, |i| {
        let Some(angle) = number(&arrays[1], i) else {
            return Ok(None);
        };
        let origin = match arrays.len() {
            2 => (0.0, 0.0),
            3 => match bytes(&arrays[2], i) {
                Some(origin) => point_xy(origin, "The origin of ST_Rotate")?,
                None => return Ok(None),
            },
            _ => match (number(&arrays[2], i), number(&arrays[3], i)) {
                (Some(x), Some(y)) => (x, y),
                _ => return Ok(None),
            },
        };
        let (sin, cos) = angle.sin_cos();
        let (x0, y0) = origin;
        let offset = match arrays.len() {
            2 => (0.0, 0.0),
            _ => (x0 - cos * x0 + sin * y0, y0 - sin * x0 - cos * y0),
        };
        Ok(Some(Move::Affine([
            cos, -sin, sin, cos, offset.0, offset.1,
        ])))
    })
}

fn st_scale(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    let by_point = *arrays[1].data_type() == G;
    moved(arrays, rows, |i| {
        if !by_point {
            return Ok(match (number(&arrays[1], i), number(&arrays[2], i)) {
                (Some(x), Some(y)) => Some(Move::Scale([x, y, 1.0, 1.0], None)),
                _ => None,
            });
        }
        let Some(factor) = bytes(&arrays[1], i) else {
            return Ok(None);
        };
        // The factor of a Z or an M that the point lacks is 1.
        let mut factors = [f64::NAN, f64::NAN, 1.0, 1.0];
        if let Some(h) = point(factor, "The factor of ST_Scale")? {
            factors[0] = h.number(factor, h.body);
            factors[1] = h.number(factor, h.body + 8);
            let mut at = h.body + 16;
            for (n, has) in [(2, h.z), (3, h.m)] {
                if has {
                    factors[n] = h.number(factor, at);
                    at += 8;
                }
            }
        }
        let origin = match arrays.get(2) {
            Some(origin) => match bytes(origin, i) {
                Some(origin) => Some(point_xy(origin, "The origin of ST_Scale")?),
                None => return Ok(None),
            },
            None => None,
        };
        Ok(Some(Move::Scale(factors, origin)))
    })
}

fn st_centroid(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    let mut out = BinaryViewBuilder::with_capacity(rows);
    let mut point = Vec::new();
    for i in 0..rows {
        let Some(bytes) = bytes(&arrays[0], i) else {
            out.append_null();
            continue;
        };
        // A geometry without coordinates has the empty point for its centroid.
        let (x, y) = match value(bytes)?.centroid() {
            Some(centroid) => centroid.x_y(),
            None => (f64::NAN, f64::NAN),
        };
        point.clear();
        wkb::put_point(&mut point, x, y);
        out.append_value(&point);
    }
    Ok(Arc::new(out.finish()))
}

fn ordinate(arrays: &[ArrayRef], rows: usize, n: usize, function: &str) -> Result<ArrayRef> {
    let mut out = Float64Builder::with_capacity(rows);
    for i in 0..rows {
        let header = match bytes(&arrays[0], i) {
            Some(bytes) => point(bytes, function)?.map(|header| (bytes, header)),
            None => None,
        };
        out.append_option(header.map(|(bytes, h)| h.number(bytes, h.body + 8 * n)));
    }
    Ok(Arc::new(out.finish()))
}

fn st_x(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    ordinate(arrays, rows, 0, "ST_X")
}

fn st_y(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    ordinate(arrays, rows, 1, "ST_Y")
}

/// The Z of a point, or its M for `m`, or `NULL` for a point without it.
fn extra(arrays: &[ArrayRef], rows: usize, m: bool, function: &str) -> Result<ArrayRef> {
    let mut out = Float64Builder::with_capacity(rows);
    for i in 0..rows {
        let header = match bytes(&arrays[0], i) {
            Some(bytes) => point(bytes, function)?.map(|header| (bytes, header)),
            None => None,
        };
        out.append_option(header.and_then(|(bytes, h)| {
            let (has, n) = if m {
                (h.m, 2 + usize::from(h.z))
            } else {
                (h.z, 2)
            };
            has.then(|| h.number(bytes, h.body + 8 * n))
        }));
    }
    Ok(Arc::new(out.finish()))
}

fn st_z(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    extra(arrays, rows, false, "ST_Z")
}

fn st_m(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    extra(arrays, rows, true, "ST_M")
}

fn st_area(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    let mut out = Float64Builder::with_capacity(rows);
    for i in 0..rows {
        match bytes(&arrays[0], i) {
            Some(bytes) => out.append_value(wkb::area(bytes).map_or_else(unknown, Ok)?),
            None => out.append_null(),
        }
    }
    Ok(Arc::new(out.finish()))
}

/// A test for each row of two geometries: `f` of the geometries, unless `far` of the distance
/// between their bounding boxes holds, which makes the test false.
fn test(
    arrays: &[ArrayRef],
    rows: usize,
    far: impl Fn(usize, f64) -> Option<bool>,
    f: impl Fn(usize, geo_types::Geometry, geo_types::Geometry) -> Option<bool>,
) -> Result<ArrayRef> {
    let mut out = BooleanBuilder::with_capacity(rows);
    let mut boxes = Boxes::default();
    for i in 0..rows {
        let (Some(a), Some(b)) = (bytes(&arrays[0], i), bytes(&arrays[1], i)) else {
            out.append_null();
            continue;
        };
        let (Some(box_a), Some(box_b)) = (boxes.of(a), boxes.of(b)) else {
            return unknown();
        };
        match far(i, apart(&box_a, &box_b)) {
            Some(true) => out.append_value(false),
            Some(false) => out.append_option(f(i, value(a)?, value(b)?)),
            None => out.append_null(),
        }
    }
    Ok(Arc::new(out.finish()))
}

fn st_intersects(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    let far = |_, gap| Some(gap > 0.0);
    test(arrays, rows, far, |_, a, b| Some(a.intersects(&b)))
}

fn st_dwithin(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    let bound = |i| number(&arrays[2], i);
    test(
        arrays,
        rows,
        |i, gap| Some(gap > bound(i)?),
        |i, a, b| Some(Euclidean.distance(&a, &b) <= bound(i)?),
    )
}

fn st_intersection(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    let mut out = BinaryViewBuilder::with_capacity(rows);
    let mut boxes = Boxes::default();
    let mut result = Vec::new();
    for i in 0..rows {
        let (Some(a), Some(b)) = (bytes(&arrays[0], i), bytes(&arrays[1], i)) else {
            out.append_null();
            continue;
        };
        let (Some(box_a), Some(box_b)) = (boxes.of(a), boxes.of(b)) else {
            return unknown();
        };
        let (Some((dim_a, _)), Some((dim_b, _))) = (wkb::dimension(a, 0), wkb::dimension(b, 0))
        else {
            return unknown();
        };
        // An empty geometry shares itself, the second before the first.
        if let Some(empty) = [(b, box_b), (a, box_a)]
            .iter()
            .find(|side| side.1[0] > side.1[2])
        {
            out.append_value(empty.0);
            continue;
        }
        result.clear();
        // Geometries whose boxes are apart share nothing.
        let parts = match apart(&box_a, &box_b) > 0.0 {
            true => intersection::Parts::default(),
            false => intersection::intersection(&value(a)?, &value(b)?),
        };
        // A result without pieces has the lesser of the dimensions of the two geometries.
        let empty = match dim_a.zip(dim_b) {
            Some((a, b)) => [POINT, LINE, wkb::POLYGON][usize::from(a.min(b))],
            None => wkb::COLLECTION,
        };
        parts.write(&mut result, empty);
        out.append_value(&result);
    }
    Ok(Arc::new(out.finish()))
}
