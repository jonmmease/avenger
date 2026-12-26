//! Shading and caching of `RasterMark` pixel buffers into inline RGBA `SceneImageMark`s.

use std::{collections::HashMap, sync::Arc};

use arrow::{
    array::{
        Array, ArrayRef, Float32Array, Float64Array, Int32Array, Int64Array, RecordBatch,
        UInt32Array, UInt64Array,
    },
    compute::{cast, take_record_batch},
    datatypes::DataType,
};
use avenger_chart::{
    layer::MarkMessage,
    proto::{self, Channel},
    raster, Chart, ChartError,
};
use avenger_color::{mix::OklabMixer, ColorOrGradient};
use avenger_common::{
    types::{ImageAlign, ImageBaseline},
    value::ScalarOrArray,
};
use avenger_image::RgbaImage;
use avenger_scales::{
    color_interpolator::ColorInterpolatorConfig,
    scales::{coerce::Coercer, ConfiguredScale, ScaleConfig},
};
use avenger_scenegraph::marks::image::{SceneImageMark, SceneImageSource};
use avenger_style::Property;

use crate::{
    encode::{at, scalar, LayerRows, Result},
    marks::{Drawn, PaintRows},
    style::color as style_color,
};

const LUT_LAST: usize = 1024;

/// A shaded inline RGBA raster image paired with its source row index in the layer table.
pub(crate) struct CachedRaster {
    pub(crate) row: u32,
    pub(crate) image: Arc<RgbaImage>,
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
) -> Result<Option<(Vec<Option<i64>>, Vec<Option<i64>>)>> {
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

/// Renders a `RasterMark`, caching the shaded `Arc<RgbaImage>` buffers in `cache` so pan/zoom
/// frames only recompute the screen rectangle and reuse the existing GPU-resident texture.
#[inline(never)]
pub(crate) fn rasters_cached(
    rows: &LayerRows,
    spec: &proto::RasterMark,
    cache: &mut Option<Vec<CachedRaster>>,
) -> Result<Vec<Drawn>> {
    let len = rows.len();
    if len == 0 {
        return Ok(Vec::new());
    }

    let x = rows.position(Channel::X)?;
    let x2 = rows.position(Channel::X2)?;
    let y = rows.position(Channel::Y)?;
    let y2 = rows.position(Channel::Y2)?;

    if cache.is_none() {
        *cache = Some(shade_rasters(rows, spec)?);
    }
    let cached = cache.as_deref().unwrap_or(&[]);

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
        out_images.push(SceneImageSource::Inline(Arc::clone(&entry.image)));
        out_left.push(x0.min(x1));
        out_top.push(y0.min(y1));
        out_w.push((x1 - x0).abs());
        out_h.push((y1 - y0).abs());
        out_rows.push(entry.row);
    }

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
    let table = if out_rows.len() == len && out_rows.iter().enumerate().all(|(i, &r)| r == i as u32)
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

fn apply_opacity(
    alpha: f32,
    row_opacity: Option<&ScalarOrArray<f32>>,
    scalar_opacity: Option<&ScalarOrArray<f32>>,
    k: usize,
    row: usize,
) -> Option<f32> {
    let op = match (row_opacity, scalar_opacity) {
        (Some(op_vals), _) => at(op_vals, k),
        (None, Some(s_op)) => at(s_op, row),
        (None, None) => return Some(alpha),
    };
    (op.is_finite() && op > 0.0).then(|| alpha * op.clamp(0.0, 1.0))
}

/// Shades a `RasterMark`'s cell arrays into inline RGBA pixel buffers.
#[inline(never)]
fn shade_rasters(rows: &LayerRows, spec: &proto::RasterMark) -> Result<Vec<CachedRaster>> {
    let transpose = raster::is_transposed(spec);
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
    let opacity_grid = get_grid_col(Channel::Opacity);

    match (color_ch, color_grid) {
        (Some(ch), Some(color_col)) => shade_continuous(
            rows,
            spec,
            transpose,
            &widths,
            &heights,
            ch,
            &color_col,
            opacity_grid.as_ref(),
        ),
        _ => match opacity_grid {
            Some(opacity_col) => {
                shade_categorical(rows, transpose, &widths, &heights, color_ch, &opacity_col)
            }
            None => Ok(Vec::new()),
        },
    }
}

/// Categorical / single-color density mode: groups rows sharing the same data-domain box and
/// dimensions, blends category colors in Oklab weighted by positive cell values, and maps total
/// density through the `opacity` scale.
fn shade_categorical(
    rows: &LayerRows,
    transpose: bool,
    widths: &[Option<i64>],
    heights: &[Option<i64>],
    color_ch: Option<Channel>,
    opacity_col: &ArrayRef,
) -> Result<Vec<CachedRaster>> {
    let len = rows.len();
    let opacity_scale = rows.scale_for(Channel::Opacity);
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
    let x0_bits = bound(Channel::X)?;
    let x1_bits = bound(Channel::X2)?;
    let y0_bits = bound(Channel::Y)?;
    let y1_bits = bound(Channel::Y2)?;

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
        let Some(slice) = raster::list_row(opacity_col, row) else {
            continue;
        };
        if slice.len() != w_us * h_us {
            return Err(ChartError::Invalid {
                path: rows.name.clone(),
                reason: format!(
                    "raster opacity array has {} elements, expected {w_us} x {h_us} = {}",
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
            let slice = raster::list_row(opacity_col, row).expect("checked above");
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
        if !active_indices.is_empty() {
            let totals_arr: ArrayRef = Arc::new(Float64Array::from(active_totals));
            let alphas: ScalarOrArray<f32> = match opacity_scale {
                Some(scale) => scale.scale_to_numeric(&totals_arr)?,
                None => Coercer::default().to_numeric(&totals_arr, None)?,
            };
            let mixer = OklabMixer::new(&palette);
            let mut weights = vec![0.0_f32; row_indices.len()];
            for (k, &idx) in active_indices.iter().enumerate() {
                for (p, plane) in planes.iter().enumerate() {
                    weights[p] = plane[idx];
                }
                let Some(rgb) = mixer.mix(&weights) else {
                    continue;
                };
                let alpha = at(&alphas, k);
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
        cached.push(CachedRaster {
            row: row_indices[0] as u32,
            image: Arc::new(RgbaImage {
                width: img_w,
                height: img_h,
                data,
            }),
        });
    }
    Ok(cached)
}

/// Precomputes a 1025-entry LUT for continuous numeric color scales so per-pixel shading skips
/// allocating a `4 * W * H` Arrow `ListArray` and interpolating every cell.
fn build_color_lut(scale: &ConfiguredScale) -> Option<(ScaleConfig, Vec<([u8; 3], f32)>)> {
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

/// Continuous / per-pixel `fill`/`color` mode, with optional scalar or per-pixel `opacity`.
#[allow(clippy::too_many_arguments)]
fn shade_continuous(
    rows: &LayerRows,
    spec: &proto::RasterMark,
    transpose: bool,
    widths: &[Option<i64>],
    heights: &[Option<i64>],
    color_ch: Channel,
    color_col: &ArrayRef,
    opacity_grid: Option<&ArrayRef>,
) -> Result<Vec<CachedRaster>> {
    let len = rows.len();
    let zero_transparent = spec.zero_transparent == Some(true);
    let color_scale = rows.scale_for(color_ch);
    let is_log_color = color_scale.is_some_and(|s| s.scale_impl.scale_type() == "log");
    let opacity_scale = rows.scale_for(Channel::Opacity);
    let is_log_opacity = opacity_scale.is_some_and(|s| s.scale_impl.scale_type() == "log");
    let scalar_opacity: Option<ScalarOrArray<f32>> = if opacity_grid.is_none() {
        let convert = |values: &ArrayRef, scale: Option<&ConfiguredScale>| -> Result<_> {
            match scale {
                Some(scale) => Ok(scale.scale_to_numeric(values)?),
                None => Ok(Coercer::default().to_numeric(values, None)?),
            }
        };
        rows.resolve(Channel::Opacity, &convert)?
    } else {
        None
    };

    let color_lut = color_scale.and_then(build_color_lut);

    // If both `fill`/`color` and `opacity` reference `Raster2D` columns, verify matching
    // `(width, height)` dimensions per row (e.g., reject `2x4` combined with `4x2`).
    let channel_dims = |ch: Channel| {
        rows.encoding(ch)
            .and_then(raster::field_name)
            .and_then(|name| rows.column(name))
            .and_then(|col| raster::dimensions(&col))
    };
    if let (Some((cw, ch)), Some((ow, oh))) =
        (channel_dims(color_ch), channel_dims(Channel::Opacity))
    {
        for row in 0..len {
            if let (Some(w1), Some(h1), Some(w2), Some(h2)) = (cw[row], ch[row], ow[row], oh[row]) {
                if w1 != w2 || h1 != h2 {
                    return Err(ChartError::Invalid {
                        path: rows.name.clone(),
                        reason: format!(
                            "raster color ({w1}x{h1}) and opacity ({w2}x{h2}) dimensions do not \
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
        let op_arr = if let Some(op_col) = opacity_grid {
            let Some(arr) = raster::list_row(op_col, row) else {
                continue;
            };
            if arr.len() != cells {
                return Err(ChartError::Invalid {
                    path: rows.name.clone(),
                    reason: format!(
                        "raster opacity array has {} elements, expected {w_us} x {h_us} = {cells}",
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
            let mut active_opacities = Vec::new();

            if let Some(op_arr) = &op_arr {
                let mut op_vals = vec![f64::NAN; cells];
                for_each_numeric_cell(op_arr, |idx, val| {
                    op_vals[idx] = val;
                })?;
                for_each_numeric_cell(&cell_arr, |idx, val| {
                    if val.is_finite()
                        && !(zero_transparent && val == 0.0)
                        && !(is_log_color && val <= 0.0)
                    {
                        let ov = op_vals[idx];
                        if ov.is_finite() && !(is_log_opacity && ov <= 0.0) {
                            active_indices.push(idx);
                            active_values.push(val);
                            active_opacities.push(ov);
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
                let row_opacity: Option<ScalarOrArray<f32>> = if op_arr.is_some() {
                    let op_input: ArrayRef = Arc::new(Float64Array::from(active_opacities));
                    Some(match opacity_scale {
                        Some(scale) => scale.scale_to_numeric(&op_input)?,
                        None => Coercer::default().to_numeric(&op_input, None)?,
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
                        let Some(a) =
                            apply_opacity(a, row_opacity.as_ref(), scalar_opacity.as_ref(), k, row)
                        else {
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
                        let Some(a) = apply_opacity(
                            rgba[3],
                            row_opacity.as_ref(),
                            scalar_opacity.as_ref(),
                            k,
                            row,
                        ) else {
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
            let row_opacity: Option<(Vec<bool>, ScalarOrArray<f32>)> = if let Some(op_arr) = &op_arr
            {
                let mut op_valid = vec![false; cells];
                let mut op_masked = vec![None; cells];
                for_each_numeric_cell(op_arr, |idx, val| {
                    if val.is_finite() && !(is_log_opacity && val <= 0.0) {
                        op_valid[idx] = true;
                        op_masked[idx] = Some(val);
                    }
                })?;
                let op_input: ArrayRef = Arc::new(Float64Array::from(op_masked));
                let scaled = match opacity_scale {
                    Some(scale) => scale.scale_to_numeric(&op_input)?,
                    None => Coercer::default().to_numeric(&op_input, None)?,
                };
                Some((op_valid, scaled))
            } else {
                None
            };
            for idx in 0..cells {
                if !valid_mask[idx] {
                    continue;
                }
                if let Some((op_valid, _)) = &row_opacity {
                    if !op_valid[idx] {
                        continue;
                    }
                }
                let rgba = at(&colors, idx).color_or_transparent();
                let Some(a) = apply_opacity(
                    rgba[3],
                    row_opacity.as_ref().map(|(_, vals)| vals),
                    scalar_opacity.as_ref(),
                    idx,
                    row,
                ) else {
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
        });
    }
    Ok(cached)
}
