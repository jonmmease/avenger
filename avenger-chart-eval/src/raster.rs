//! Shading and caching of `RasterMark` pixel buffers into inline RGBA `SceneImageMark`s.

use std::{
    collections::{hash_map::DefaultHasher, BTreeMap, HashMap},
    hash::{Hash, Hasher},
    sync::Arc,
};

use arrow::{
    array::{
        Array, ArrayData, ArrayRef, Float32Array, Float64Array, Int32Array, Int64Array,
        RecordBatch, UInt32Array, UInt64Array,
    },
    compute::{cast, take_record_batch},
    datatypes::DataType,
};
use avenger_chart::{
    layer::MarkMessage,
    proto::{self, conditional_value, encoding, Channel},
    raster, Chart, ChartError,
};
use avenger_color::{mix::OklabMixer, ColorOrGradient};
use avenger_common::{
    types::{ImageAlign, ImageBaseline},
    value::{ScalarOrArray, ScalarOrArrayValue},
};
use avenger_image::RgbaImage;
use avenger_scales::{
    color_interpolator::ColorInterpolatorConfig,
    scales::{coerce::Coercer, ConfiguredScale, ScaleConfig},
};
use avenger_scenegraph::marks::image::{SceneImageMark, SceneImageSource};
use avenger_selection::{Condition, Predicate, Resolution, SelectionState};
use avenger_style::Property;

use crate::{
    convert::selection::{predicate as build_predicate, Sources},
    encode::{at, drawn, scalar, LayerRows, Result},
    marks::{Drawn, PaintRows},
    style::color as style_color,
    EvalWarning,
};

const LUT_LAST: usize = 1024;

/// Selection context passed to [`rasters_cached`] so `RasterMark.opacity` conditional restyles
/// evaluate in memory without invalidating the cached base raster image.
pub(crate) struct RasterSelections<'a> {
    pub(crate) states: &'a BTreeMap<String, SelectionState>,
    pub(crate) owners: &'a [String],
    pub(crate) sources: &'a Sources,
    pub(crate) path: &'a str,
    pub(crate) warnings: &'a mut Vec<EvalWarning>,
}

/// Pre-decoded categorical group data kept beside the blended base image so row-level category
/// selections can re-composite without re-decoding Arrow or re-running the `weight` scale.
pub(crate) struct CachedCatGroup {
    row_indices: Vec<usize>,
    palette: Vec<[f32; 4]>,
    planes: Vec<Vec<f32>>,
    active_indices: Vec<usize>,
    alphas: Vec<f32>,
    width: usize,
    height: usize,
    transpose: bool,
}

/// A shaded inline RGBA raster image paired with its source row index in the layer table.
pub(crate) struct CachedRaster {
    pub(crate) row: u32,
    pub(crate) image: Arc<RgbaImage>,
    pub(crate) cat_group: Option<CachedCatGroup>,
    pub(crate) cat_reweight_cache: Option<(Vec<u32>, Arc<RgbaImage>)>,
}

/// Content-keyed cached rasters for one layer so sibling chart updates across `install()` keep
/// the shaded `Arc<RgbaImage>` (and GPU texture) intact without re-shading.
pub(crate) struct CachedRasterLayer {
    pub(crate) fast_key: (u64, Vec<(usize, usize)>),
    pub(crate) content_key: u64,
    pub(crate) rasters: Vec<CachedRaster>,
}

/// Fast zero-dependency word-wise non-cryptographic hasher for raster buffer fingerprinting.
struct FastHasher(u64);

impl FastHasher {
    const MUL: u64 = 0x517cc1b727220a95;

    fn new(seed: u64) -> Self {
        Self(seed)
    }

    #[inline]
    fn write_u64(&mut self, word: u64) {
        self.0 = (self.0 ^ word).wrapping_mul(Self::MUL);
    }

    #[inline]
    fn write_bytes(&mut self, bytes: &[u8]) {
        self.write_u64(bytes.len() as u64);
        let chunks = bytes.chunks_exact(8);
        let rem = chunks.remainder();
        for c in chunks {
            self.write_u64(u64::from_ne_bytes(c.try_into().unwrap()));
        }
        if !rem.is_empty() {
            let mut tail = [0u8; 8];
            tail[..rem.len()].copy_from_slice(rem);
            self.write_u64(u64::from_ne_bytes(tail));
        }
    }

    fn finish(self) -> u64 {
        let mut x = self.0;
        x ^= x >> 33;
        x = x.wrapping_mul(0xff51afd7ed558ccd);
        x ^= x >> 33;
        x = x.wrapping_mul(0xc4ceb9fe1a85ec53);
        x ^= x >> 33;
        x
    }
}

fn collect_array_ptrs(data: &ArrayData, ptrs: &mut Vec<(usize, usize)>) {
    ptrs.push((data.offset(), data.len()));
    if let Some(nulls) = data.nulls() {
        let slice = nulls.buffer().as_slice();
        ptrs.push((slice.as_ptr() as usize, slice.len()));
    } else {
        ptrs.push((0, 0));
    }
    for buf in data.buffers() {
        let slice = buf.as_slice();
        ptrs.push((slice.as_ptr() as usize, slice.len()));
    }
    for child in data.child_data() {
        collect_array_ptrs(child, ptrs);
    }
}

fn hash_array_data_fast(data: &ArrayData, hasher: &mut FastHasher) {
    hasher.write_u64(data.len() as u64);
    hasher.write_u64(data.offset() as u64);
    if let Some(nulls) = data.nulls() {
        hasher.write_u64(1);
        hasher.write_u64(nulls.offset() as u64);
        hasher.write_u64(nulls.len() as u64);
        hasher.write_bytes(nulls.buffer().as_slice());
    } else {
        hasher.write_u64(0);
    }
    hasher.write_u64(data.buffers().len() as u64);
    for buf in data.buffers() {
        hasher.write_bytes(buf.as_slice());
    }
    hasher.write_u64(data.child_data().len() as u64);
    for child in data.child_data() {
        hash_array_data_fast(child, hasher);
    }
}

fn hash_array_data(data: &ArrayData, hasher: &mut impl Hasher) {
    format!("{:?}", data.data_type()).hash(hasher);
    data.len().hash(hasher);
    data.offset().hash(hasher);
    if let Some(nulls) = data.nulls() {
        1u8.hash(hasher);
        nulls.offset().hash(hasher);
        nulls.len().hash(hasher);
        nulls.buffer().as_slice().hash(hasher);
    } else {
        0u8.hash(hasher);
    }
    data.buffers().len().hash(hasher);
    for buf in data.buffers() {
        buf.as_slice().hash(hasher);
    }
    data.child_data().len().hash(hasher);
    for child in data.child_data() {
        hash_array_data(child, hasher);
    }
}

const SHADING_CHANNELS: [Channel; 14] = [
    Channel::Raster,
    Channel::Fill,
    Channel::Color,
    Channel::Weight,
    Channel::X,
    Channel::X2,
    Channel::Y,
    Channel::Y2,
    Channel::Longitude,
    Channel::Longitude2,
    Channel::Latitude,
    Channel::Latitude2,
    Channel::Width,
    Channel::Height,
];

/// Shared raster mark configuration for both `RasterMark` (Cartesian) and `GeoRasterMark` (Geo).
#[derive(Clone, Copy, Debug)]
pub(crate) struct RasterSpec {
    pub(crate) transpose: bool,
    pub(crate) zero_transparent: bool,
    pub(crate) geo: bool,
}

impl RasterSpec {
    pub(crate) fn from_cartesian(spec: &proto::RasterMark) -> Self {
        Self {
            transpose: raster::is_transposed(spec),
            zero_transparent: spec.zero_transparent == Some(true),
            geo: false,
        }
    }

    pub(crate) fn from_geo(spec: &proto::GeoRasterMark) -> Self {
        Self {
            transpose: false,
            zero_transparent: spec.zero_transparent == Some(true),
            geo: true,
        }
    }
}

/// Lightweight metadata hash + buffer pointer/length list (zero data-byte reads on cache hit).
fn shading_fast_key(rows: &LayerRows, spec: RasterSpec) -> (u64, Vec<(usize, usize)>) {
    let mut hasher = DefaultHasher::new();
    let mut ptrs = Vec::with_capacity(32);
    spec.transpose.hash(&mut hasher);
    spec.zero_transparent.hash(&mut hasher);
    spec.geo.hash(&mut hasher);
    rows.len().hash(&mut hasher);
    if let Some(col) = rows.style.color(Property::Fill) {
        1u8.hash(&mut hasher);
        for c in col {
            c.to_bits().hash(&mut hasher);
        }
    } else {
        0u8.hash(&mut hasher);
    }
    for ch in SHADING_CHANNELS {
        (ch as i32).hash(&mut hasher);
        if let Some(enc) = rows.encoding(ch) {
            1u8.hash(&mut hasher);
            match enc.kind.as_ref() {
                Some(encoding::Kind::DirectField(name)) => {
                    1u8.hash(&mut hasher);
                    name.hash(&mut hasher);
                }
                Some(encoding::Kind::ScaledField(name)) => {
                    2u8.hash(&mut hasher);
                    name.hash(&mut hasher);
                }
                Some(encoding::Kind::DirectValue(v)) => {
                    3u8.hash(&mut hasher);
                    hash_array_data(&rows.chart.value(v).to_data(), &mut hasher);
                }
                Some(encoding::Kind::ScaledValue(v)) => {
                    4u8.hash(&mut hasher);
                    hash_array_data(&rows.chart.value(v).to_data(), &mut hasher);
                }
                None => 0u8.hash(&mut hasher),
            }
            if let Some(name) = raster::field_name(enc) {
                if let Some(col) = rows.column(name) {
                    1u8.hash(&mut hasher);
                    format!("{:?}", col.data_type()).hash(&mut hasher);
                    collect_array_ptrs(&col.to_data(), &mut ptrs);
                } else {
                    0u8.hash(&mut hasher);
                }
            }
        } else {
            0u8.hash(&mut hasher);
        }
        if matches!(ch, Channel::Fill | Channel::Color | Channel::Weight) {
            if let Some(scale) = rows.scale_for(ch) {
                1u8.hash(&mut hasher);
                scale.scale_impl.scale_type().hash(&mut hasher);
                hash_array_data(&scale.config.domain.to_data(), &mut hasher);
                hash_array_data(&scale.config.range.to_data(), &mut hasher);
                let mut opts: Vec<_> = scale.config.options.iter().collect();
                opts.sort_by_key(|(k, _)| *k);
                opts.len().hash(&mut hasher);
                for (k, v) in opts {
                    k.hash(&mut hasher);
                    format!("{v:?}").hash(&mut hasher);
                }
            } else {
                0u8.hash(&mut hasher);
            }
        }
    }
    (hasher.finish(), ptrs)
}

/// Word-wise content hash over the shading column buffers, invoked only on a `fast_key` miss.
fn shading_content_key(meta_key: u64, rows: &LayerRows) -> u64 {
    let mut hasher = FastHasher::new(meta_key);
    for ch in SHADING_CHANNELS {
        hasher.write_u64(ch as i32 as u64);
        if let Some(name) = rows.encoding(ch).and_then(raster::field_name) {
            if let Some(col) = rows.column(name) {
                hasher.write_u64(1);
                hash_array_data_fast(&col.to_data(), &mut hasher);
                continue;
            }
        }
        hasher.write_u64(0);
    }
    hasher.finish()
}

fn predicate_is_purely_spatial(
    pred: &Predicate,
    states: &BTreeMap<String, SelectionState>,
    x_field: Option<&str>,
    y_field: Option<&str>,
) -> bool {
    match pred {
        Predicate::And(items) | Predicate::Or(items) => items
            .iter()
            .all(|item| predicate_is_purely_spatial(item, states, x_field, y_field)),
        Predicate::Not(inner) => predicate_is_purely_spatial(inner, states, x_field, y_field),
        Predicate::Selected(sel) => {
            let Some(state) = states.get(&sel.selection) else {
                return true;
            };
            let skip = |owner: &str| {
                sel.options.exclude_own.iter().any(|o| o == owner)
                    || sel.options.without.iter().any(|w| w == owner)
            };
            state
                .clauses
                .iter()
                .filter(|c| !skip(&c.owner))
                .flat_map(|c| c.conditions.iter())
                .all(|cond| match cond {
                    Condition::Range { column, .. } => {
                        x_field.is_some_and(|f| f == column) || y_field.is_some_and(|f| f == column)
                    }
                    Condition::CyclicRange { column, .. } => x_field.is_some_and(|f| f == column),
                    Condition::Polygon {
                        x_column, y_column, ..
                    } => {
                        let (Some(xf), Some(yf)) = (x_field, y_field) else {
                            return false;
                        };
                        (x_column == xf && y_column == yf) || (x_column == yf && y_column == xf)
                    }
                    _ => false,
                })
        }
    }
}

/// Calls `f(index, value)` for each non-null numeric cell in `arr`, avoiding `cast` allocations
/// for standard Arrow numeric primitive arrays.
pub(crate) fn for_each_numeric_cell(arr: &ArrayRef, mut f: impl FnMut(usize, f64)) -> Result<()> {
    let any = arr.as_any();
    if let Some(a) = any.downcast_ref::<Float64Array>() {
        for (i, v) in a.iter().enumerate() {
            if let Some(v) = v {
                f(i, v);
            }
        }
    } else if let Some(a) = any.downcast_ref::<Float32Array>() {
        for (i, v) in a.iter().enumerate() {
            if let Some(v) = v {
                f(i, v as f64);
            }
        }
    } else if let Some(a) = any.downcast_ref::<Int64Array>() {
        for (i, v) in a.iter().enumerate() {
            if let Some(v) = v {
                f(i, v as f64);
            }
        }
    } else if let Some(a) = any.downcast_ref::<UInt64Array>() {
        for (i, v) in a.iter().enumerate() {
            if let Some(v) = v {
                f(i, v as f64);
            }
        }
    } else if let Some(a) = any.downcast_ref::<Int32Array>() {
        for (i, v) in a.iter().enumerate() {
            if let Some(v) = v {
                f(i, v as f64);
            }
        }
    } else if let Some(a) = any.downcast_ref::<UInt32Array>() {
        for (i, v) in a.iter().enumerate() {
            if let Some(v) = v {
                f(i, v as f64);
            }
        }
    } else {
        let casted = cast(arr, &DataType::Float64)?;
        let a = casted
            .as_any()
            .downcast_ref::<Float64Array>()
            .expect("cast to Float64");
        for (i, v) in a.iter().enumerate() {
            if let Some(v) = v {
                f(i, v);
            }
        }
    }
    Ok(())
}

/// Resolves per-row `(widths, heights)` from explicit `width`/`height` encodings (field or
/// constant value), falling back to the layer's `Raster2D` source column.
pub(crate) fn raster_dimensions(
    chart: &Chart,
    mark: &dyn MarkMessage,
    table: &RecordBatch,
) -> Result<Option<avenger_chart::raster::RasterDimensions>> {
    let len = table.num_rows();
    let explicit_dim = |channel: Channel| -> Result<Option<Vec<Option<i64>>>> {
        let Some(enc) = mark.encoding(channel) else {
            return Ok(None);
        };
        let vals = match enc.kind.as_ref() {
            Some(
                proto::encoding::Kind::DirectField(name) | proto::encoding::Kind::ScaledField(name),
            ) => {
                let Some(col) = table.column_by_name(name) else {
                    return Ok(None);
                };
                cast(col, &DataType::Int64)?
            }
            Some(proto::encoding::Kind::DirectValue(v) | proto::encoding::Kind::ScaledValue(v)) => {
                let val = cast(chart.value(v), &DataType::Int64)?;
                let scalar_val = val
                    .as_any()
                    .downcast_ref::<Int64Array>()
                    .expect("cast to Int64");
                let repeated = if scalar_val.is_null(0) {
                    vec![None; len]
                } else {
                    vec![Some(scalar_val.value(0)); len]
                };
                return Ok(Some(repeated));
            }
            None => return Ok(None),
        };
        let arr = vals
            .as_any()
            .downcast_ref::<Int64Array>()
            .expect("cast to Int64");
        Ok(Some(arr.iter().collect()))
    };
    match (
        explicit_dim(Channel::Width)?,
        explicit_dim(Channel::Height)?,
    ) {
        (Some(w), Some(h)) => Ok(Some((w, h))),
        _ => {
            let Some(src) = raster::grid_source_field(mark, table) else {
                return Ok(None);
            };
            let Some(col) = table.column_by_name(&src) else {
                return Ok(None);
            };
            Ok(raster::dimensions(col))
        }
    }
}

/// Extracts per-row `Float64` bit keys for a raster geometry channel (`X`, `X2`, `Y`, `Y2`).
///
/// Returns `Ok(None)` when `ch` is absent on `mark`. Field encodings unwrap `Raster2D` domain
/// endpoints respecting `transpose`; constant encodings broadcast across `table.num_rows()`.
pub(crate) fn raster_bound_bits(
    chart: &Chart,
    mark: &dyn MarkMessage,
    table: &RecordBatch,
    transpose: bool,
    ch: Channel,
) -> Result<Option<Vec<Option<u64>>>> {
    let len = table.num_rows();
    let Some(enc) = mark.encoding(ch) else {
        return Ok(None);
    };
    match enc.kind.as_ref() {
        Some(
            proto::encoding::Kind::ScaledField(name) | proto::encoding::Kind::DirectField(name),
        ) => {
            let Some(col) = table.column_by_name(name) else {
                return Ok(Some(vec![None; len]));
            };
            let effective = raster::effective_axis_channel(ch, transpose);
            let vals = raster::domain_values(col, effective).unwrap_or_else(|| col.clone());
            let casted = cast(&vals, &DataType::Float64)?;
            let arr = casted
                .as_any()
                .downcast_ref::<Float64Array>()
                .expect("cast to Float64");
            Ok(Some(arr.iter().map(|v| v.map(f64::to_bits)).collect()))
        }
        Some(proto::encoding::Kind::ScaledValue(v) | proto::encoding::Kind::DirectValue(v)) => {
            let casted = cast(chart.value(v), &DataType::Float64)?;
            let arr = casted
                .as_any()
                .downcast_ref::<Float64Array>()
                .expect("cast to Float64");
            let bits = (!arr.is_empty() && !arr.is_null(0)).then(|| arr.value(0).to_bits());
            Ok(Some(vec![bits; len]))
        }
        None => Ok(None),
    }
}

/// Renders a `RasterMark`, caching the unmasked shaded `Arc<RgbaImage>` buffers in `cache` so
/// pan/zoom frames reuse the texture and selection changes only apply a fast in-memory `opacity`
/// mask.
/// Shared helper: refreshes `cache` (or pulls from `carry`) and returns the cached unmasked
/// shaded rasters alongside resolved base opacity and conditional opacity arm values.
#[allow(clippy::type_complexity)]
pub(crate) fn prepare_shaded_rasters<'a>(
    rows: &LayerRows,
    spec: RasterSpec,
    cache: &'a mut Option<CachedRasterLayer>,
    carry: &mut HashMap<u64, Vec<CachedRaster>>,
) -> Result<(
    &'a mut [CachedRaster],
    Option<ScalarOrArray<f32>>,
    Vec<ScalarOrArray<f32>>,
)> {
    let fast_key = shading_fast_key(rows, spec);
    if cache.as_ref().is_none_or(|c| c.fast_key != fast_key) {
        let content_key = shading_content_key(fast_key.0, rows);
        let rasters = match carry.remove(&content_key) {
            Some(rasters) => rasters,
            None => shade_rasters(rows, spec)?,
        };
        *cache = Some(CachedRasterLayer {
            fast_key,
            content_key,
            rasters,
        });
    }
    let cached = cache
        .as_mut()
        .map(|c| c.rasters.as_mut_slice())
        .unwrap_or(&mut []);

    let opacity_enc = rows.encoding(Channel::Opacity);
    let opacity_scale = rows.scale_for(Channel::Opacity);
    let base_opacity: Option<ScalarOrArray<f32>> = match opacity_enc {
        Some(_) => rows.resolve(Channel::Opacity, &to_opacity_numeric)?,
        None => None,
    };
    let arm_values: Vec<ScalarOrArray<f32>> = match opacity_enc {
        Some(enc) if !enc.conditional.is_empty() => enc
            .conditional
            .iter()
            .map(|cond| resolve_opacity_arm(rows, cond, opacity_scale))
            .collect::<Result<_>>()?,
        _ => Vec::new(),
    };
    Ok((cached, base_opacity, arm_values))
}

/// Layer-level selection state hoisted out of per-row raster opacity loops.
pub(crate) struct RasterOpacityContext<'a> {
    x_field: Option<String>,
    y_field: Option<String>,
    borrowed_states: &'a BTreeMap<String, SelectionState>,
    owned_states: Option<BTreeMap<String, SelectionState>>,
    owners: &'a [String],
    faceted: bool,
    path: &'a str,
}

impl<'a> RasterOpacityContext<'a> {
    pub(crate) fn new(
        rows: &LayerRows,
        states: &'a BTreeMap<String, SelectionState>,
        owners: &'a [String],
        sources: &Sources,
        path: &'a str,
        x_ch: Channel,
        y_ch: Channel,
    ) -> Result<Self> {
        let holds_spans = rows
            .table
            .columns()
            .iter()
            .any(|col| avenger_chart::span::is_span(col.data_type()));
        let owned_states = if sources.lumps.is_empty() && !holds_spans {
            None
        } else {
            Some(crate::convert::selection::states_through(
                states,
                sources,
                &rows.table,
            )?)
        };
        Ok(Self {
            x_field: selection_field_for(rows.mark, x_ch),
            y_field: selection_field_for(rows.mark, y_ch),
            borrowed_states: states,
            owned_states,
            owners,
            faceted: !rows.partition.is_empty(),
            path,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn apply_opacity(
        &self,
        entry: &mut CachedRaster,
        opacity_enc: Option<&proto::Encoding>,
        fallback: f32,
        arm_values: &[ScalarOrArray<f32>],
        row: usize,
        rect: ScreenRect,
        x_scale: Option<&ConfiguredScale>,
        y_scale: Option<&ConfiguredScale>,
        rows: &LayerRows,
        warnings: &mut Vec<EvalWarning>,
    ) -> Result<Option<Arc<RgbaImage>>> {
        let states = self.owned_states.as_ref().unwrap_or(self.borrowed_states);
        apply_raster_opacity(
            entry,
            opacity_enc,
            fallback,
            arm_values,
            row,
            rect,
            self.x_field.as_deref(),
            self.y_field.as_deref(),
            x_scale,
            y_scale,
            rows,
            states,
            self.owners,
            self.faceted,
            self.path,
            warnings,
        )
    }
}

pub(crate) fn row_fallback_opacity(base_opacity: Option<&ScalarOrArray<f32>>, row: usize) -> f32 {
    let raw = base_opacity.map_or(1.0_f32, |op| at(op, row));
    if raw.is_finite() {
        raw.clamp(0.0, 1.0)
    } else {
        1.0
    }
}

pub(crate) fn finish_raster_images(
    rows: &LayerRows,
    out_images: Vec<SceneImageSource>,
    out_left: Vec<f32>,
    out_top: Vec<f32>,
    out_w: Vec<f32>,
    out_h: Vec<f32>,
    out_rows: Vec<u32>,
) -> Result<Vec<Drawn>> {
    if out_images.is_empty() {
        return Ok(Vec::new());
    }
    let count = out_images.len() as u32;
    let mark = SceneImageMark {
        name: rows.name.clone(),
        len: count,
        image: ScalarOrArray::new_array(out_images),
        x: ScalarOrArray::new_array(out_left),
        y: ScalarOrArray::new_array(out_top),
        width: ScalarOrArray::new_array(out_w),
        height: ScalarOrArray::new_array(out_h),
        align: scalar(ImageAlign::Left),
        baseline: scalar(ImageBaseline::Top),
        aspect: false,
        smooth: rows.style.keyword(Property::ImageRendering) == Some("smooth"),
        ..Default::default()
    };
    let table = if out_rows.len() == rows.len()
        && out_rows.iter().enumerate().all(|(i, &r)| r == i as u32)
    {
        rows.table.clone()
    } else {
        let idx = UInt32Array::from(out_rows);
        take_record_batch(&rows.table, &idx)?
    };
    Ok(vec![Drawn {
        paint_rows: PaintRows::All,
        mark: mark.into(),
        rows: table,
    }])
}

#[inline(never)]
pub(crate) fn rasters_cached(
    rows: &LayerRows,
    spec: &proto::RasterMark,
    cache: &mut Option<CachedRasterLayer>,
    carry: &mut HashMap<u64, Vec<CachedRaster>>,
    selections: RasterSelections<'_>,
) -> Result<Vec<Drawn>> {
    let len = rows.len();
    if len == 0 {
        return Ok(Vec::new());
    }

    let x = rows.position(Channel::X)?;
    let x2 = rows.position(Channel::X2)?;
    let y = rows.position(Channel::Y)?;
    let y2 = rows.position(Channel::Y2)?;

    let (cached, base_opacity, arm_values) =
        prepare_shaded_rasters(rows, RasterSpec::from_cartesian(spec), cache, carry)?;
    let opacity_enc = rows.encoding(Channel::Opacity);
    let x_scale = rows.scale_for(Channel::X);
    let y_scale = rows.scale_for(Channel::Y);
    let opacity_ctx = RasterOpacityContext::new(
        rows,
        selections.states,
        selections.owners,
        selections.sources,
        selections.path,
        Channel::X,
        Channel::Y,
    )?;

    let mut out_images: Vec<SceneImageSource> = Vec::with_capacity(cached.len());
    let mut out_left: Vec<f32> = Vec::with_capacity(cached.len());
    let mut out_top: Vec<f32> = Vec::with_capacity(cached.len());
    let mut out_w: Vec<f32> = Vec::with_capacity(cached.len());
    let mut out_h: Vec<f32> = Vec::with_capacity(cached.len());
    let mut out_rows: Vec<u32> = Vec::with_capacity(cached.len());

    for entry in cached {
        let row = entry.row as usize;
        let (x0, x1, y0, y1) = (at(&x, row), at(&x2, row), at(&y, row), at(&y2, row));
        if !x0.is_finite() || !x1.is_finite() || !y0.is_finite() || !y1.is_finite() {
            continue;
        }
        let left = x0.min(x1);
        let top = y0.min(y1);
        let w = (x1 - x0).abs();
        let h = (y1 - y0).abs();

        let fallback = row_fallback_opacity(base_opacity.as_ref(), row);
        let Some(image) = opacity_ctx.apply_opacity(
            entry,
            opacity_enc,
            fallback,
            &arm_values,
            row,
            ScreenRect { left, top, w, h },
            x_scale,
            y_scale,
            rows,
            selections.warnings,
        )?
        else {
            continue;
        };

        out_images.push(SceneImageSource::Inline(image));
        out_left.push(left);
        out_top.push(top);
        out_w.push(w);
        out_h.push(h);
        out_rows.push(entry.row);
    }

    finish_raster_images(rows, out_images, out_left, out_top, out_w, out_h, out_rows)
}

fn float_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn write_pixel(
    data: &mut [u8],
    idx: usize,
    width: usize,
    height: usize,
    transpose: bool,
    px: [u8; 4],
) {
    let dst = if transpose {
        let r = idx / width;
        let c = idx % width;
        c * height + r
    } else {
        idx
    };
    let off = dst * 4;
    data[off..off + 4].copy_from_slice(&px);
}

fn apply_weight_alpha(
    alpha: f32,
    row_weight: Option<&ScalarOrArray<f32>>,
    k: usize,
) -> Option<f32> {
    let Some(w_vals) = row_weight else {
        return Some(alpha);
    };
    let op = at(w_vals, k);
    (op.is_finite() && op > 0.0).then(|| alpha * op.clamp(0.0, 1.0))
}

#[derive(Clone, Copy)]
pub(crate) struct ScreenRect {
    pub(crate) left: f32,
    pub(crate) top: f32,
    pub(crate) w: f32,
    pub(crate) h: f32,
}

fn selection_field_for(mark: &dyn MarkMessage, channel: Channel) -> Option<String> {
    let enc = mark.encoding(channel)?;
    if !enc.selection_field.is_empty() {
        return Some(enc.selection_field.clone());
    }
    raster::field_name(enc).map(str::to_string)
}

fn to_opacity_numeric(
    values: &ArrayRef,
    scale: Option<&ConfiguredScale>,
) -> Result<ScalarOrArray<f32>> {
    match scale {
        Some(scale) => Ok(scale.scale_to_numeric(values)?),
        None => Ok(Coercer::default().to_numeric(values, None)?),
    }
}

fn resolve_opacity_arm(
    rows: &LayerRows,
    cond: &proto::ConditionalValue,
    scale: Option<&ConfiguredScale>,
) -> Result<ScalarOrArray<f32>> {
    let kind = cond
        .kind
        .as_ref()
        .expect("a valid conditional value has a kind");
    let (array, scaled, is_value) = match kind {
        conditional_value::Kind::DirectField(name) => {
            (rows.column(name).expect("valid column"), false, false)
        }
        conditional_value::Kind::ScaledField(name) => {
            (rows.column(name).expect("valid column"), true, false)
        }
        conditional_value::Kind::DirectValue(v) => (rows.chart.value(v).clone(), false, true),
        conditional_value::Kind::ScaledValue(v) => (rows.chart.value(v).clone(), true, true),
    };
    let res = to_opacity_numeric(&array, scaled.then_some(scale).flatten())?;
    Ok(if is_value && res.len() == 1 {
        scalar(at(&res, 0))
    } else {
        res
    })
}

#[derive(Clone, PartialEq)]
enum SpatialMask {
    All,
    None,
    Rect {
        c0: usize,
        c1: usize,
        r0: usize,
        r1: usize,
    },
    Bitmap(Vec<bool>),
}

impl SpatialMask {
    fn from_bool(b: bool) -> Self {
        if b {
            Self::All
        } else {
            Self::None
        }
    }

    fn contains(&self, c: usize, r: usize, img_w: usize) -> bool {
        match self {
            Self::All => true,
            Self::None => false,
            Self::Rect { c0, c1, r0, r1 } => c >= *c0 && c < *c1 && r >= *r0 && r < *r1,
            Self::Bitmap(bits) => bits[r * img_w + c],
        }
    }

    fn to_bitmap(&self, img_w: usize, img_h: usize) -> Vec<bool> {
        let len = img_w * img_h;
        match self {
            Self::All => vec![true; len],
            Self::None => vec![false; len],
            Self::Rect { c0, c1, r0, r1 } => {
                let mut bits = vec![false; len];
                for r in *r0..(*r1).min(img_h) {
                    let off = r * img_w;
                    for c in *c0..(*c1).min(img_w) {
                        bits[off + c] = true;
                    }
                }
                bits
            }
            Self::Bitmap(bits) => bits.clone(),
        }
    }

    fn not(self, img_w: usize, img_h: usize) -> Self {
        match self {
            Self::All => Self::None,
            Self::None => Self::All,
            other => {
                let mut bits = other.to_bitmap(img_w, img_h);
                for b in &mut bits {
                    *b = !*b;
                }
                Self::Bitmap(bits)
            }
        }
    }

    fn and(self, other: Self, img_w: usize, img_h: usize) -> Self {
        match (self, other) {
            (Self::None, _) | (_, Self::None) => Self::None,
            (Self::All, x) | (x, Self::All) => x,
            (
                Self::Rect {
                    c0: a0,
                    c1: a1,
                    r0: ar0,
                    r1: ar1,
                },
                Self::Rect {
                    c0: b0,
                    c1: b1,
                    r0: br0,
                    r1: br1,
                },
            ) => {
                let (c0, c1) = (a0.max(b0), a1.min(b1));
                let (r0, r1) = (ar0.max(br0), ar1.min(br1));
                if c0 >= c1 || r0 >= r1 {
                    Self::None
                } else {
                    Self::Rect { c0, c1, r0, r1 }
                }
            }
            (a, b) => {
                let mut ba = a.to_bitmap(img_w, img_h);
                let bb = b.to_bitmap(img_w, img_h);
                let mut any = false;
                let mut all = true;
                for (x, y) in ba.iter_mut().zip(bb) {
                    *x &= y;
                    any |= *x;
                    all &= *x;
                }
                if !any {
                    Self::None
                } else if all {
                    Self::All
                } else {
                    Self::Bitmap(ba)
                }
            }
        }
    }

    fn or(self, other: Self, img_w: usize, img_h: usize) -> Self {
        match (self, other) {
            (Self::All, _) | (_, Self::All) => Self::All,
            (Self::None, x) | (x, Self::None) => x,
            (a, b) => {
                let mut ba = a.to_bitmap(img_w, img_h);
                let bb = b.to_bitmap(img_w, img_h);
                let mut any = false;
                let mut all = true;
                for (x, y) in ba.iter_mut().zip(bb) {
                    *x |= y;
                    any |= *x;
                    all &= *x;
                }
                if !any {
                    Self::None
                } else if all {
                    Self::All
                } else {
                    Self::Bitmap(ba)
                }
            }
        }
    }
}

fn range_to_pixel_span(
    ends: &ArrayRef,
    scale: &ConfiguredScale,
    start: f32,
    extent: f32,
    pixels: usize,
) -> Option<(usize, usize)> {
    if extent <= 0.0 || pixels == 0 || ends.len() < 2 {
        return None;
    }
    let scaled = scale.scale_to_numeric(ends).ok()?;
    let lo_null = ends.is_null(0);
    let hi_null = ends.is_null(1);
    let s0 = if lo_null {
        f32::NEG_INFINITY
    } else {
        at(&scaled, 0)
    };
    let s1 = if hi_null {
        f32::INFINITY
    } else {
        at(&scaled, 1)
    };
    let (p_lo, p_hi) = if s0 <= s1 { (s0, s1) } else { (s1, s0) };
    let map_px = |s: f32| -> f64 {
        if s == f32::NEG_INFINITY {
            0.0
        } else if s == f32::INFINITY {
            pixels as f64
        } else {
            ((s - start) as f64 / extent as f64) * pixels as f64
        }
    };
    let f0 = map_px(p_lo);
    let f1 = map_px(p_hi);
    if !f0.is_finite() || !f1.is_finite() {
        return None;
    }
    let c0 = (f0 - 0.5).ceil().max(0.0) as usize;
    let c1 = (f1 + 0.5).floor().min(pixels as f64).max(0.0) as usize;
    if c0 >= c1 {
        None
    } else {
        Some((c0.min(pixels), c1.min(pixels)))
    }
}

#[allow(clippy::too_many_arguments)]
fn polygon_to_bitmap(
    x_arr: &ArrayRef,
    y_arr: &ArrayRef,
    x_scale: &ConfiguredScale,
    y_scale: &ConfiguredScale,
    rect: ScreenRect,
    img_w: usize,
    img_h: usize,
    out: &mut [bool],
) {
    if rect.w <= 0.0 || rect.h <= 0.0 || x_arr.len() < 3 || y_arr.len() < 3 {
        return;
    }
    let (Ok(sx), Ok(sy)) = (
        x_scale.scale_to_numeric(x_arr),
        y_scale.scale_to_numeric(y_arr),
    ) else {
        return;
    };
    let n = x_arr.len().min(y_arr.len());
    let mut pts: Vec<(f64, f64)> = Vec::with_capacity(n);
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for i in 0..n {
        if x_arr.is_null(i) || y_arr.is_null(i) {
            continue;
        }
        let px = ((at(&sx, i) - rect.left) as f64 / rect.w as f64) * img_w as f64;
        let py = ((at(&sy, i) - rect.top) as f64 / rect.h as f64) * img_h as f64;
        if px.is_finite() && py.is_finite() {
            min_y = min_y.min(py);
            max_y = max_y.max(py);
            pts.push((px, py));
        }
    }
    if pts.len() < 3 {
        return;
    }
    let r0 = min_y.floor().max(0.0) as usize;
    let r1 = max_y.ceil().min(img_h as f64).max(0.0) as usize;
    let mut xs = Vec::new();
    for r in r0..r1 {
        let cy = r as f64 + 0.5;
        xs.clear();
        let mut prev = pts[pts.len() - 1];
        for &cur in &pts {
            if (prev.1 <= cy && cur.1 > cy) || (cur.1 <= cy && prev.1 > cy) {
                let t = (cy - prev.1) / (cur.1 - prev.1);
                xs.push(prev.0 + t * (cur.0 - prev.0));
            }
            prev = cur;
        }
        xs.sort_by(|a, b| a.total_cmp(b));
        for pair in xs.chunks_exact(2) {
            let c0 = (pair[0] - 0.5).ceil().max(0.0) as usize;
            let c1 = (pair[1] + 0.5).floor().min(img_w as f64).max(0.0) as usize;
            let off = r * img_w;
            for c in c0..c1.min(img_w) {
                out[off + c] = true;
            }
        }
    }
}

fn eval_row_condition(condition: &Condition, rows: &LayerRows, row_index: usize) -> Option<bool> {
    let mut needed = Vec::new();
    for col in condition.columns() {
        let arr = drawn(rows, col).or_else(|| {
            rows.mark.encodings().into_iter().find_map(|(_, enc)| {
                (!col.is_empty() && enc.selection_field == col)
                    .then(|| raster::field_name(enc))
                    .flatten()
                    .and_then(|field| drawn(rows, field))
            })
        })?;
        needed.push(arr);
    }
    let mask = condition.matches(&needed).ok()?;
    Some(mask.value(row_index))
}

struct SpatialEvalCtx<'a, 'b> {
    rect: ScreenRect,
    img_w: usize,
    img_h: usize,
    x_field: Option<&'a str>,
    y_field: Option<&'a str>,
    x_scale: Option<&'a ConfiguredScale>,
    y_scale: Option<&'a ConfiguredScale>,
    rows: &'a LayerRows<'b>,
    states: &'a BTreeMap<String, SelectionState>,
    path: &'a str,
}

impl SpatialEvalCtx<'_, '_> {
    fn eval_predicate(
        &self,
        pred: &Predicate,
        row_index: usize,
        warnings: &mut Vec<EvalWarning>,
    ) -> SpatialMask {
        match pred {
            Predicate::And(items) => {
                let mut acc = SpatialMask::All;
                for item in items {
                    let m = self.eval_predicate(item, row_index, warnings);
                    acc = acc.and(m, self.img_w, self.img_h);
                    if matches!(acc, SpatialMask::None) {
                        break;
                    }
                }
                acc
            }
            Predicate::Or(items) => {
                let mut acc = SpatialMask::None;
                for item in items {
                    let m = self.eval_predicate(item, row_index, warnings);
                    acc = acc.or(m, self.img_w, self.img_h);
                    if matches!(acc, SpatialMask::All) {
                        break;
                    }
                }
                acc
            }
            Predicate::Not(inner) => self
                .eval_predicate(inner, row_index, warnings)
                .not(self.img_w, self.img_h),
            Predicate::Selected(sel) => {
                let state = self.states.get(&sel.selection);
                let skip = |owner: &str| {
                    sel.options.exclude_own.iter().any(|o| o == owner)
                        || sel.options.without.iter().any(|w| w == owner)
                };
                let clauses: Vec<_> = state
                    .map(|s| s.clauses.iter().filter(|c| !skip(&c.owner)).collect())
                    .unwrap_or_default();
                if clauses.is_empty() {
                    return SpatialMask::from_bool(!sel.options.empty_selects_none);
                }
                let resolution = state.map_or(Resolution::Intersect, |s| s.resolution);
                let mut acc = match resolution {
                    Resolution::Intersect => SpatialMask::All,
                    Resolution::Global | Resolution::Union => SpatialMask::None,
                };
                for clause in clauses {
                    let mut cm = SpatialMask::All;
                    for cond in &clause.conditions {
                        let m = self.eval_condition(cond, row_index, &sel.selection, warnings);
                        cm = cm.and(m, self.img_w, self.img_h);
                        if matches!(cm, SpatialMask::None) {
                            break;
                        }
                    }
                    acc = match resolution {
                        Resolution::Intersect => acc.and(cm, self.img_w, self.img_h),
                        Resolution::Global | Resolution::Union => {
                            acc.or(cm, self.img_w, self.img_h)
                        }
                    };
                }
                acc
            }
        }
    }

    fn eval_condition(
        &self,
        cond: &Condition,
        row_index: usize,
        sel_name: &str,
        warnings: &mut Vec<EvalWarning>,
    ) -> SpatialMask {
        match cond {
            Condition::Range {
                column,
                channel,
                ends,
                ..
            } => {
                let same_field = self.x_field.is_some() && self.x_field == self.y_field;
                let match_x = !same_field
                    || channel
                        .as_deref()
                        .is_none_or(|c| matches!(c, "x" | "longitude"));
                let match_y = !same_field
                    || channel
                        .as_deref()
                        .is_none_or(|c| matches!(c, "y" | "latitude"));
                if match_x && self.x_field.is_some_and(|f| f == column) {
                    if let Some(xs) = self.x_scale {
                        return match range_to_pixel_span(
                            ends,
                            xs,
                            self.rect.left,
                            self.rect.w,
                            self.img_w,
                        ) {
                            Some((0, c1)) if c1 == self.img_w => SpatialMask::All,
                            Some((c0, c1)) => SpatialMask::Rect {
                                c0,
                                c1,
                                r0: 0,
                                r1: self.img_h,
                            },
                            None => SpatialMask::None,
                        };
                    }
                }
                if match_y && self.y_field.is_some_and(|f| f == column) {
                    if let Some(ys) = self.y_scale {
                        return match range_to_pixel_span(
                            ends,
                            ys,
                            self.rect.top,
                            self.rect.h,
                            self.img_h,
                        ) {
                            Some((0, r1)) if r1 == self.img_h => SpatialMask::All,
                            Some((r0, r1)) => SpatialMask::Rect {
                                c0: 0,
                                c1: self.img_w,
                                r0,
                                r1,
                            },
                            None => SpatialMask::None,
                        };
                    }
                }
            }
            Condition::CyclicRange {
                column,
                start,
                end,
                period,
                ..
            } => {
                if self.x_field.is_some_and(|f| f == column) {
                    if let Some(xs) = self.x_scale {
                        if self.img_w == 0
                            || self.rect.w <= 0.0
                            || !period.is_finite()
                            || *period <= 0.0
                            || !start.is_finite()
                            || !end.is_finite()
                        {
                            return SpatialMask::None;
                        }
                        let width = if *end >= *start {
                            end - start
                        } else {
                            end - start + period
                        };
                        if width >= *period {
                            return SpatialMask::All;
                        }
                        let centers: ArrayRef =
                            Arc::new(Float64Array::from_iter_values((0..self.img_w).map(|c| {
                                f64::from(self.rect.left)
                                    + (c as f64 + 0.5) / self.img_w as f64 * f64::from(self.rect.w)
                            })));
                        if let Ok(lons) = xs.invert(&centers) {
                            if let Ok(lons) = cast(&lons, &DataType::Float64) {
                                let lons = lons
                                    .as_any()
                                    .downcast_ref::<Float64Array>()
                                    .expect("cast to Float64");
                                let col_hits: Vec<bool> = (0..self.img_w)
                                    .map(|c| {
                                        if lons.is_null(c) {
                                            return false;
                                        }
                                        let v = lons.value(c);
                                        v.is_finite() && (v - start).rem_euclid(*period) <= width
                                    })
                                    .collect();
                                let any = col_hits.iter().any(|&b| b);
                                let all = any && col_hits.iter().all(|&b| b);
                                if !any {
                                    return SpatialMask::None;
                                }
                                if all {
                                    return SpatialMask::All;
                                }
                                let mut bits = Vec::with_capacity(self.img_w * self.img_h);
                                for _ in 0..self.img_h {
                                    bits.extend_from_slice(&col_hits);
                                }
                                return SpatialMask::Bitmap(bits);
                            }
                        }
                    }
                }
            }
            Condition::Polygon {
                x_column,
                y_column,
                polygons,
                ..
            } => {
                if let (Some(xf), Some(yf), Some(xs), Some(ys)) =
                    (self.x_field, self.y_field, self.x_scale, self.y_scale)
                {
                    if (x_column == xf && y_column == yf) || (x_column == yf && y_column == xf) {
                        let swapped = x_column == yf;
                        let mut bits = vec![false; self.img_w * self.img_h];
                        for (px, py) in polygons {
                            if swapped {
                                polygon_to_bitmap(
                                    py, px, xs, ys, self.rect, self.img_w, self.img_h, &mut bits,
                                );
                            } else {
                                polygon_to_bitmap(
                                    px, py, xs, ys, self.rect, self.img_w, self.img_h, &mut bits,
                                );
                            }
                        }
                        let any = bits.iter().any(|&b| b);
                        let all = any && bits.iter().all(|&b| b);
                        return if !any {
                            SpatialMask::None
                        } else if all {
                            SpatialMask::All
                        } else {
                            SpatialMask::Bitmap(bits)
                        };
                    }
                }
            }
            _ => {}
        }
        match eval_row_condition(cond, self.rows, row_index) {
            Some(matched) => SpatialMask::from_bool(matched),
            None => {
                for col in cond.columns() {
                    let warning = EvalWarning::NotDrawn {
                        path: self.path.to_string(),
                        reason: format!(
                            "the selection `{sel_name}` checks the column `{col}`, which the raster's \
                             axes, table, and partition do not have, so its condition holds for no pixel"
                        ),
                    };
                    if !warnings.contains(&warning) {
                        warnings.push(warning);
                    }
                }
                SpatialMask::None
            }
        }
    }
}

fn apply_uniform_opacity(image: &Arc<RgbaImage>, factor: f32) -> Option<Arc<RgbaImage>> {
    if factor <= 0.0 {
        None
    } else if (factor - 1.0).abs() < 1e-6 {
        Some(Arc::clone(image))
    } else {
        Some(scale_image_alpha(image, factor))
    }
}

fn scale_image_alpha(base: &RgbaImage, factor: f32) -> Arc<RgbaImage> {
    let mut data = base.data.clone();
    for px in data.chunks_exact_mut(4) {
        if px[3] > 0 {
            px[3] = ((px[3] as f32) * factor).round() as u8;
        }
    }
    Arc::new(RgbaImage {
        width: base.width,
        height: base.height,
        data,
    })
}

fn composite_categorical_with_row_opacities(
    group: &CachedCatGroup,
    row_ops: &[f32],
    fallback: f32,
    arm_masks_per_row: &[Vec<(SpatialMask, f32)>],
    img_w: usize,
    img_h: usize,
) -> Option<Arc<RgbaImage>> {
    let cells = group.width * group.height;
    let mut data = vec![0_u8; cells * 4];
    let mixer = OklabMixer::new(&group.palette);
    let mut weights = vec![0.0_f32; group.row_indices.len()];
    let mut any_visible = false;
    let use_spatial = !arm_masks_per_row.is_empty();

    for (k, &idx) in group.active_indices.iter().enumerate() {
        let base_alpha = group.alphas[k];
        if !base_alpha.is_finite() || base_alpha <= 0.0 {
            continue;
        }
        let (r, c) = if group.transpose {
            (idx % group.width, idx / group.width)
        } else {
            (idx / group.width, idx % group.width)
        };
        let mut max_op = 0.0_f32;
        let mut any_row_active = false;
        // Re-weight each category plane by its own row opacity (selected categories stand out
        // over dimmed unselected categories without needing SQL).
        for (p, plane) in group.planes.iter().enumerate() {
            let op_p = if use_spatial {
                let mut v = fallback;
                for (mask, val) in &arm_masks_per_row[p] {
                    if mask.contains(c, r, img_w) {
                        v = *val;
                        break;
                    }
                }
                v
            } else {
                row_ops[p]
            };
            let w = plane[idx] * op_p;
            weights[p] = w;
            if w > 0.0 {
                max_op = max_op.max(op_p);
                any_row_active = true;
            }
        }
        if !any_row_active {
            continue;
        }
        let op = max_op;
        let Some(rgb) = mixer.mix(&weights) else {
            continue;
        };
        let alpha = base_alpha * op.clamp(0.0, 1.0);
        if alpha <= 0.0 {
            continue;
        }
        any_visible = true;
        write_pixel(
            &mut data,
            idx,
            group.width,
            group.height,
            group.transpose,
            [
                float_u8(rgb[0]),
                float_u8(rgb[1]),
                float_u8(rgb[2]),
                float_u8(alpha),
            ],
        );
    }
    any_visible.then(|| {
        Arc::new(RgbaImage {
            width: img_w as u32,
            height: img_h as u32,
            data,
        })
    })
}

#[allow(clippy::too_many_arguments)]
fn apply_raster_opacity(
    entry: &mut CachedRaster,
    opacity_enc: Option<&proto::Encoding>,
    fallback: f32,
    arm_values: &[ScalarOrArray<f32>],
    rep_row: usize,
    rect: ScreenRect,
    x_field: Option<&str>,
    y_field: Option<&str>,
    x_scale: Option<&ConfiguredScale>,
    y_scale: Option<&ConfiguredScale>,
    rows: &LayerRows,
    states: &BTreeMap<String, SelectionState>,
    owners: &[String],
    faceted: bool,
    path: &str,
    warnings: &mut Vec<EvalWarning>,
) -> Result<Option<Arc<RgbaImage>>> {
    let img_w = entry.image.width as usize;
    let img_h = entry.image.height as usize;
    let Some(enc) = opacity_enc.filter(|e| !e.conditional.is_empty()) else {
        return Ok(apply_uniform_opacity(&entry.image, fallback));
    };

    let eval_ctx = SpatialEvalCtx {
        rect,
        img_w,
        img_h,
        x_field,
        y_field,
        x_scale,
        y_scale,
        rows,
        states,
        path,
    };

    let preds: Vec<Predicate> = enc
        .conditional
        .iter()
        .map(|cond| {
            let msg = cond
                .predicate
                .as_ref()
                .expect("a valid conditional value has a predicate");
            build_predicate(msg, owners, faceted)
        })
        .collect();

    // Only enter per-category evaluation when a predicate or arm value can vary by row. Purely
    // spatial box/lasso selections evaluate identically for every category and skip this loop.
    let all_scalar_arms = arm_values
        .iter()
        .all(|v| matches!(v.value(), ScalarOrArrayValue::Scalar(_)));
    let purely_spatial = all_scalar_arms
        && preds
            .iter()
            .all(|p| predicate_is_purely_spatial(p, states, x_field, y_field));
    if !purely_spatial {
        if let Some(group) = entry.cat_group.as_ref().filter(|g| g.row_indices.len() > 1) {
            let mut row_ops: Vec<f32> = Vec::with_capacity(group.row_indices.len());
            let mut arm_masks_per_row: Vec<Vec<(SpatialMask, f32)>> =
                Vec::with_capacity(group.row_indices.len());
            let mut row_varies = false;
            let mut has_spatial = false;
            for &r_idx in &group.row_indices {
                let mut op = fallback;
                let mut masks = Vec::with_capacity(preds.len());
                for (i, pred) in preds.iter().enumerate() {
                    let m = eval_ctx.eval_predicate(pred, r_idx, warnings);
                    let val = at(&arm_values[i], r_idx).clamp(0.0, 1.0);
                    if matches!(m, SpatialMask::Rect { .. } | SpatialMask::Bitmap(_)) {
                        has_spatial = true;
                    }
                    if matches!(m, SpatialMask::All) {
                        op = val;
                        masks.push((m, val));
                        break;
                    }
                    masks.push((m, val));
                }
                if r_idx != group.row_indices[0]
                    && ((op - row_ops[0]).abs() > 1e-6 || masks != arm_masks_per_row[0])
                {
                    row_varies = true;
                }
                row_ops.push(op);
                arm_masks_per_row.push(masks);
            }
            if row_varies {
                if !has_spatial {
                    let row_bits: Vec<u32> = row_ops.iter().map(|v| v.to_bits()).collect();
                    if let Some((_, cached_img)) = entry
                        .cat_reweight_cache
                        .as_ref()
                        .filter(|(k, _)| *k == row_bits)
                    {
                        return Ok(Some(Arc::clone(cached_img)));
                    }
                    let composited = composite_categorical_with_row_opacities(
                        group,
                        &row_ops,
                        fallback,
                        &[],
                        img_w,
                        img_h,
                    );
                    if let Some(img) = &composited {
                        entry.cat_reweight_cache = Some((row_bits, Arc::clone(img)));
                    }
                    return Ok(composited);
                }
                return Ok(composite_categorical_with_row_opacities(
                    group,
                    &row_ops,
                    fallback,
                    arm_masks_per_row.as_slice(),
                    img_w,
                    img_h,
                ));
            }
        }
    }

    // Standard per-pixel mask application over the cached base `RgbaImage`.
    let mut arms: Vec<(SpatialMask, f32)> = Vec::with_capacity(preds.len());
    for (i, pred) in preds.iter().enumerate() {
        let m = eval_ctx.eval_predicate(pred, rep_row, warnings);
        let val = at(&arm_values[i], rep_row).clamp(0.0, 1.0);
        if matches!(m, SpatialMask::None) {
            continue;
        }
        let done = matches!(m, SpatialMask::All);
        arms.push((m, val));
        if done {
            break;
        }
    }

    if arms.is_empty() {
        return Ok(apply_uniform_opacity(&entry.image, fallback));
    }
    if arms.len() == 1 && matches!(arms[0].0, SpatialMask::All) {
        return Ok(apply_uniform_opacity(&entry.image, arms[0].1));
    }

    let mut data = entry.image.data.clone();
    let mut any_visible = false;
    // Fast path for a single axis-aligned box arm (`interval()`).
    if arms.len() == 1 {
        if let SpatialMask::Rect { c0, c1, r0, r1 } = arms[0].0 {
            let inside = arms[0].1;
            let outside = fallback;
            for r in 0..img_h {
                let in_r = r >= r0 && r < r1;
                let row_off = r * img_w * 4;
                for c in 0..img_w {
                    let a_off = row_off + c * 4 + 3;
                    let a = data[a_off];
                    if a == 0 {
                        continue;
                    }
                    let op = if in_r && c >= c0 && c < c1 {
                        inside
                    } else {
                        outside
                    };
                    let na = ((a as f32) * op).round() as u8;
                    data[a_off] = na;
                    any_visible |= na > 0;
                }
            }
            return Ok(any_visible.then(|| {
                Arc::new(RgbaImage {
                    width: entry.image.width,
                    height: entry.image.height,
                    data,
                })
            }));
        }
    }

    for r in 0..img_h {
        let row_off = r * img_w * 4;
        for c in 0..img_w {
            let a_off = row_off + c * 4 + 3;
            let a = data[a_off];
            if a == 0 {
                continue;
            }
            let mut op = fallback;
            for (mask, val) in &arms {
                if mask.contains(c, r, img_w) {
                    op = *val;
                    break;
                }
            }
            let na = ((a as f32) * op).round() as u8;
            data[a_off] = na;
            any_visible |= na > 0;
        }
    }
    Ok(any_visible.then(|| {
        Arc::new(RgbaImage {
            width: entry.image.width,
            height: entry.image.height,
            data,
        })
    }))
}

/// Shades a `RasterMark` or `GeoRasterMark`'s cell arrays into inline RGBA pixel buffers.
#[inline(never)]
fn shade_rasters(rows: &LayerRows, spec: RasterSpec) -> Result<Vec<CachedRaster>> {
    let transpose = spec.transpose;
    let Some((widths, heights)) = raster_dimensions(rows.chart, rows.mark, &rows.table)? else {
        return Ok(Vec::new());
    };
    let get_grid_col = |channel: Channel| -> Option<ArrayRef> {
        let enc = rows.encoding(channel)?;
        let name = raster::field_name(enc)?;
        let col = rows.column(name)?;
        raster::values_list(&col)
    };
    let color_ch = raster::color_channel(rows.mark);
    let color_grid = color_ch.and_then(get_grid_col);
    let weight_grid = get_grid_col(Channel::Weight);

    match (color_ch, color_grid) {
        (Some(ch), Some(color_col)) => shade_continuous(
            rows,
            spec,
            transpose,
            &widths,
            &heights,
            ch,
            &color_col,
            weight_grid.as_ref(),
        ),
        _ => match weight_grid {
            Some(weight_col) => shade_categorical(
                rows,
                spec.geo,
                transpose,
                &widths,
                &heights,
                color_ch,
                &weight_col,
            ),
            None => Ok(Vec::new()),
        },
    }
}

/// Categorical / single-color density mode: groups rows sharing the same data-domain box and
/// dimensions, blends category colors in Oklab weighted by positive cell values, and maps total
/// density through the `weight` scale.
fn shade_categorical(
    rows: &LayerRows,
    geo: bool,
    transpose: bool,
    widths: &[Option<i64>],
    heights: &[Option<i64>],
    color_ch: Option<Channel>,
    weight_col: &ArrayRef,
) -> Result<Vec<CachedRaster>> {
    let len = rows.len();
    let weight_scale = rows.scale_for(Channel::Weight);
    let key_colors: ScalarOrArray<ColorOrGradient> = match color_ch {
        Some(ch) => {
            let convert = |values: &ArrayRef, scale: Option<&ConfiguredScale>| -> Result<_> {
                match scale {
                    Some(scale) => Ok(scale.scale_to_color(values)?),
                    None => Ok(Coercer::default().to_color(values, None)?),
                }
            };
            rows.resolve(ch, &convert)?.unwrap_or_else(|| {
                scalar(ColorOrGradient::Color(style_color(
                    rows.style,
                    Property::Fill,
                )))
            })
        }
        None => scalar(ColorOrGradient::Color(style_color(
            rows.style,
            Property::Fill,
        ))),
    };

    let bound = |ch: Channel| -> Result<Vec<u64>> {
        Ok(
            raster_bound_bits(rows.chart, rows.mark, &rows.table, transpose, ch)?.map_or_else(
                || vec![0_u64; len],
                |vals| vals.into_iter().map(|b| b.unwrap_or(u64::MAX)).collect(),
            ),
        )
    };
    let [cx, cx2, cy, cy2] = if geo {
        [
            Channel::Longitude,
            Channel::Longitude2,
            Channel::Latitude,
            Channel::Latitude2,
        ]
    } else {
        [Channel::X, Channel::X2, Channel::Y, Channel::Y2]
    };
    let x0_bits = bound(cx)?;
    let x1_bits = bound(cx2)?;
    let y0_bits = bound(cy)?;
    let y1_bits = bound(cy2)?;

    type GroupKey = (u64, u64, u64, u64, usize, usize);
    let mut group_order: Vec<GroupKey> = Vec::new();
    let mut groups: HashMap<GroupKey, Vec<usize>> = HashMap::new();
    for row in 0..len {
        let (Some(w), Some(h)) = (
            widths.get(row).copied().flatten(),
            heights.get(row).copied().flatten(),
        ) else {
            continue;
        };
        if w <= 0 || h <= 0 {
            continue;
        }
        let (w_us, h_us) = (w as usize, h as usize);
        let Some(slice) = raster::list_row(weight_col, row) else {
            continue;
        };
        if slice.len() != w_us * h_us {
            return Err(ChartError::Invalid {
                path: rows.name.clone(),
                reason: format!(
                    "raster weight array has {} elements, expected {w_us} x {h_us} = {}",
                    slice.len(),
                    w_us * h_us
                ),
            }
            .into());
        }
        let key = (
            x0_bits[row],
            x1_bits[row],
            y0_bits[row],
            y1_bits[row],
            w_us,
            h_us,
        );
        if !groups.contains_key(&key) {
            group_order.push(key);
        }
        groups.entry(key).or_default().push(row);
    }

    let mut cached = Vec::with_capacity(group_order.len());
    for key in group_order {
        let row_indices = &groups[&key];
        let (_, _, _, _, width, height) = key;
        let cells = width * height;
        let mut palette: Vec<[f32; 4]> = Vec::with_capacity(row_indices.len());
        let mut planes: Vec<Vec<f32>> = Vec::with_capacity(row_indices.len());
        let mut totals = vec![0.0_f64; cells];

        for &row in row_indices {
            palette.push(at(&key_colors, row).color_or_transparent());
            let slice = raster::list_row(weight_col, row).expect("checked above");
            let mut plane = vec![0.0_f32; cells];
            for_each_numeric_cell(&slice, |idx, val| {
                if val.is_finite() && val > 0.0 {
                    plane[idx] = val as f32;
                    totals[idx] += val;
                }
            })?;
            planes.push(plane);
        }

        let mut active_indices = Vec::new();
        let mut active_totals = Vec::new();
        for (idx, &total) in totals.iter().enumerate() {
            if total > 0.0 {
                active_indices.push(idx);
                active_totals.push(total);
            }
        }

        let mut data = vec![0_u8; cells * 4];
        let mut alphas_vec = Vec::with_capacity(active_indices.len());
        if !active_indices.is_empty() {
            let totals_arr: ArrayRef = Arc::new(Float64Array::from(active_totals));
            let alphas: ScalarOrArray<f32> = match weight_scale {
                Some(scale) => scale.scale_to_numeric(&totals_arr)?,
                None => Coercer::default().to_numeric(&totals_arr, None)?,
            };
            let mixer = OklabMixer::new(&palette);
            let mut weights = vec![0.0_f32; row_indices.len()];
            for (k, &idx) in active_indices.iter().enumerate() {
                for (p, plane) in planes.iter().enumerate() {
                    weights[p] = plane[idx];
                }
                let alpha = at(&alphas, k);
                alphas_vec.push(alpha);
                let Some(rgb) = mixer.mix(&weights) else {
                    continue;
                };
                if !alpha.is_finite() || alpha <= 0.0 {
                    continue;
                }
                write_pixel(
                    &mut data,
                    idx,
                    width,
                    height,
                    transpose,
                    [
                        float_u8(rgb[0]),
                        float_u8(rgb[1]),
                        float_u8(rgb[2]),
                        float_u8(alpha),
                    ],
                );
            }
        }

        let (img_w, img_h) = if transpose {
            (height as u32, width as u32)
        } else {
            (width as u32, height as u32)
        };
        let cat_group = (row_indices.len() > 1).then(|| CachedCatGroup {
            row_indices: row_indices.clone(),
            palette,
            planes,
            active_indices,
            alphas: alphas_vec,
            width,
            height,
            transpose,
        });
        cached.push(CachedRaster {
            row: row_indices[0] as u32,
            image: Arc::new(RgbaImage {
                width: img_w,
                height: img_h,
                data,
            }),
            cat_group,
            cat_reweight_cache: None,
        });
    }
    Ok(cached)
}

/// Precomputes a 1025-entry LUT for continuous numeric color scales so per-pixel shading skips
/// allocating a `4 * W * H` Arrow `ListArray` and interpolating every cell.
type ColorLut = (ScaleConfig, Vec<([u8; 3], f32)>);

fn build_color_lut(scale: &ConfiguredScale) -> Option<ColorLut> {
    if !matches!(
        scale.scale_impl.scale_type(),
        "linear" | "log" | "symlog" | "pow"
    ) || scale.config.domain.len() != 2
        || scale.config.range.len() < 2
        || scale.scale_impl.validate_options(&scale.config).is_err()
    {
        return None;
    }
    let colors = scale.config.color_range().ok()?;
    if colors.is_empty() {
        return None;
    }
    let fractions: Vec<f32> = (0..=LUT_LAST).map(|i| i as f32 / LUT_LAST as f32).collect();
    let lut_arr = scale
        .config
        .context
        .color_interpolator
        .interpolate(&ColorInterpolatorConfig { colors }, &fractions)
        .ok()?;
    let coerced = scale
        .config
        .context
        .color_coercer
        .coerce(&lut_arr, None)
        .ok()?;
    let mut entries = Vec::with_capacity(LUT_LAST + 1);
    for i in 0..=LUT_LAST {
        let rgba = at(&coerced, i).color_or_transparent();
        entries.push((
            [float_u8(rgba[0]), float_u8(rgba[1]), float_u8(rgba[2])],
            rgba[3],
        ));
    }
    let mut numeric_options = scale.config.options.clone();
    numeric_options.insert("clamp".to_string(), true.into());
    let numeric_config = ScaleConfig {
        range: Arc::new(Float64Array::from(vec![0.0, 1.0])),
        domain: scale.config.domain.clone(),
        options: numeric_options,
        context: scale.config.context.clone(),
    };
    Some((numeric_config, entries))
}

/// Continuous / per-pixel `fill`/`color` mode, with optional per-pixel `weight`.
#[allow(clippy::too_many_arguments)]
fn shade_continuous(
    rows: &LayerRows,
    spec: RasterSpec,
    transpose: bool,
    widths: &[Option<i64>],
    heights: &[Option<i64>],
    color_ch: Channel,
    color_col: &ArrayRef,
    weight_grid: Option<&ArrayRef>,
) -> Result<Vec<CachedRaster>> {
    let len = rows.len();
    let zero_transparent = spec.zero_transparent;
    let color_scale = rows.scale_for(color_ch);
    let is_log_color = color_scale.is_some_and(|s| s.scale_impl.scale_type() == "log");
    let weight_scale = rows.scale_for(Channel::Weight);
    let is_log_weight = weight_scale.is_some_and(|s| s.scale_impl.scale_type() == "log");

    let color_lut = color_scale.and_then(build_color_lut);

    // If both `fill`/`color` and `weight` reference `Raster2D` columns, verify matching
    // `(width, height)` dimensions per row (e.g., reject `2x4` combined with `4x2`).
    let channel_dims = |ch: Channel| {
        rows.encoding(ch)
            .and_then(raster::field_name)
            .and_then(|name| rows.column(name))
            .and_then(|col| raster::dimensions(&col))
    };
    if let (Some((cw, ch)), Some((ow, oh))) =
        (channel_dims(color_ch), channel_dims(Channel::Weight))
    {
        for row in 0..len {
            if let (Some(w1), Some(h1), Some(w2), Some(h2)) = (cw[row], ch[row], ow[row], oh[row]) {
                if w1 != w2 || h1 != h2 {
                    return Err(ChartError::Invalid {
                        path: rows.name.clone(),
                        reason: format!(
                            "raster color ({w1}x{h1}) and weight ({w2}x{h2}) dimensions do not \
                             match"
                        ),
                    }
                    .into());
                }
            }
        }
    }

    let mut cached = Vec::new();
    for row in 0..len {
        let (Some(w), Some(h)) = (
            widths.get(row).copied().flatten(),
            heights.get(row).copied().flatten(),
        ) else {
            continue;
        };
        if w <= 0 || h <= 0 {
            continue;
        }
        let (w_us, h_us) = (w as usize, h as usize);
        let cells = w_us * h_us;
        let Some(cell_arr) = raster::list_row(color_col, row) else {
            continue;
        };
        if cell_arr.len() != cells {
            return Err(ChartError::Invalid {
                path: rows.name.clone(),
                reason: format!(
                    "raster color array has {} elements, expected {w_us} x {h_us} = {cells}",
                    cell_arr.len()
                ),
            }
            .into());
        }
        let weight_arr = if let Some(w_col) = weight_grid {
            let Some(arr) = raster::list_row(w_col, row) else {
                continue;
            };
            if arr.len() != cells {
                return Err(ChartError::Invalid {
                    path: rows.name.clone(),
                    reason: format!(
                        "raster weight array has {} elements, expected {w_us} x {h_us} = {cells}",
                        arr.len()
                    ),
                }
                .into());
            }
            Some(arr)
        } else {
            None
        };

        let mut data = vec![0_u8; cells * 4];
        if cell_arr.data_type().is_numeric() {
            let mut active_indices = Vec::new();
            let mut active_values = Vec::new();
            let mut active_weights = Vec::new();

            if let Some(w_arr) = &weight_arr {
                let mut w_vals = vec![f64::NAN; cells];
                for_each_numeric_cell(w_arr, |idx, val| {
                    w_vals[idx] = val;
                })?;
                for_each_numeric_cell(&cell_arr, |idx, val| {
                    if val.is_finite()
                        && !(zero_transparent && val == 0.0)
                        && !(is_log_color && val <= 0.0)
                    {
                        let ov = w_vals[idx];
                        if ov.is_finite() && !(is_log_weight && ov <= 0.0) {
                            active_indices.push(idx);
                            active_values.push(val);
                            active_weights.push(ov);
                        }
                    }
                })?;
            } else {
                for_each_numeric_cell(&cell_arr, |idx, val| {
                    if val.is_finite()
                        && !(zero_transparent && val == 0.0)
                        && !(is_log_color && val <= 0.0)
                    {
                        active_indices.push(idx);
                        active_values.push(val);
                    }
                })?;
            }

            if !active_indices.is_empty() {
                let row_weight: Option<ScalarOrArray<f32>> = if weight_arr.is_some() {
                    let w_input: ArrayRef = Arc::new(Float64Array::from(active_weights));
                    Some(match weight_scale {
                        Some(scale) => scale.scale_to_numeric(&w_input)?,
                        None => Coercer::default().to_numeric(&w_input, None)?,
                    })
                } else {
                    None
                };
                let active_arr: ArrayRef = Arc::new(Float64Array::from(active_values));

                if let (Some(scale), Some((numeric_config, lut))) = (color_scale, &color_lut) {
                    let normalized = scale.scale_impl.scale(numeric_config, &active_arr)?;
                    let t_arr = normalized
                        .as_any()
                        .downcast_ref::<Float32Array>()
                        .expect("continuous scale output is Float32");
                    for (k, &idx) in active_indices.iter().enumerate() {
                        let t = t_arr.value(k);
                        let lut_idx = if t.is_nan() {
                            0
                        } else {
                            (t.clamp(0.0, 1.0) * LUT_LAST as f32).round() as usize
                        };
                        let ([r, g, b], a) = lut[lut_idx];
                        let Some(a) = apply_weight_alpha(a, row_weight.as_ref(), k) else {
                            continue;
                        };
                        write_pixel(
                            &mut data,
                            idx,
                            w_us,
                            h_us,
                            transpose,
                            [r, g, b, float_u8(a)],
                        );
                    }
                } else {
                    let colors: ScalarOrArray<ColorOrGradient> = match color_scale {
                        Some(scale) => scale.scale_to_color(&active_arr)?,
                        None => Coercer::default().to_color(&active_arr, None)?,
                    };
                    for (k, &idx) in active_indices.iter().enumerate() {
                        let rgba = at(&colors, k).color_or_transparent();
                        let Some(a) = apply_weight_alpha(rgba[3], row_weight.as_ref(), k) else {
                            continue;
                        };
                        write_pixel(
                            &mut data,
                            idx,
                            w_us,
                            h_us,
                            transpose,
                            [
                                float_u8(rgba[0]),
                                float_u8(rgba[1]),
                                float_u8(rgba[2]),
                                float_u8(a),
                            ],
                        );
                    }
                }
            }
        } else {
            let valid_mask: Vec<bool> = (0..cells).map(|i| !cell_arr.is_null(i)).collect();
            let colors: ScalarOrArray<ColorOrGradient> = match color_scale {
                Some(scale) => scale.scale_to_color(&cell_arr)?,
                None => Coercer::default().to_color(&cell_arr, None)?,
            };
            let row_weight: Option<(Vec<bool>, ScalarOrArray<f32>)> =
                if let Some(w_arr) = &weight_arr {
                    let mut w_valid = vec![false; cells];
                    let mut w_masked = vec![None; cells];
                    for_each_numeric_cell(w_arr, |idx, val| {
                        if val.is_finite() && !(is_log_weight && val <= 0.0) {
                            w_valid[idx] = true;
                            w_masked[idx] = Some(val);
                        }
                    })?;
                    let w_input: ArrayRef = Arc::new(Float64Array::from(w_masked));
                    let scaled = match weight_scale {
                        Some(scale) => scale.scale_to_numeric(&w_input)?,
                        None => Coercer::default().to_numeric(&w_input, None)?,
                    };
                    Some((w_valid, scaled))
                } else {
                    None
                };
            for idx in 0..cells {
                if !valid_mask[idx] {
                    continue;
                }
                if let Some((w_valid, _)) = &row_weight {
                    if !w_valid[idx] {
                        continue;
                    }
                }
                let rgba = at(&colors, idx).color_or_transparent();
                let Some(a) =
                    apply_weight_alpha(rgba[3], row_weight.as_ref().map(|(_, vals)| vals), idx)
                else {
                    continue;
                };
                write_pixel(
                    &mut data,
                    idx,
                    w_us,
                    h_us,
                    transpose,
                    [
                        float_u8(rgba[0]),
                        float_u8(rgba[1]),
                        float_u8(rgba[2]),
                        float_u8(a),
                    ],
                );
            }
        }

        let (img_w, img_h) = if transpose {
            (h as u32, w as u32)
        } else {
            (w as u32, h as u32)
        };
        cached.push(CachedRaster {
            row: row as u32,
            image: Arc::new(RgbaImage {
                width: img_w,
                height: img_h,
                data,
            }),
            cat_group: None,
            cat_reweight_cache: None,
        });
    }
    Ok(cached)
}
