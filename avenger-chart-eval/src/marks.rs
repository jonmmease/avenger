//! The scene marks of the 10 Cartesian marks: one function for each mark, from the encoded rows of
//! its layer, at the plot's size.

use std::{num::NonZeroUsize, sync::Arc};

use arrow::{
    array::{ArrayRef, AsArray},
    compute::cast,
    datatypes::DataType,
};
use avenger_chart::{
    layer::{LayerRef, MarkType},
    proto::{self, cartesian_layer, geo_layer, polar_layer, Channel},
    ChartError,
};
use avenger_color::ColorOrGradient;
use avenger_common::{
    pattern::{PatternFill, PatternFills},
    types::{
        AreaOrientation, FontStyle, FontWeight, ImageAlign, ImageBaseline, PathTransform,
        StrokeCap, StrokeJoin, SymbolShape, TextAlign, TextBaseline, TextSyntaxMode,
    },
    value::{ScalarOrArray, ScalarOrArrayValue},
};
use avenger_format::PrecisionSharing;
use avenger_scales::scales::{coerce::Coercer, ConfiguredScale};
use avenger_scenegraph::marks::{
    area::SceneAreaMark,
    image::{SceneImageMark, SceneImageResource, SceneImageSource},
    line::SceneLineMark,
    mark::SceneMark,
    path::ScenePathMark,
    rect::SceneRectMark,
    rule::SceneRuleMark,
    symbol::SceneSymbolMark,
    text::SceneTextMark,
    trail::SceneTrailMark,
};
use avenger_style::{Computed, ComputedStyle, Property};
use avenger_typst_label::{escape_text, LabelLineHeight, LabelValue, LabelWidth};
use lyon_path::geom::{euclid::Vector2D, Angle};

use crate::{
    encode::{at, scalar, subset, LayerRows, Result},
    style::{color as style_color, number as style_number},
    EvalError,
};

/// The input rows that supply paint to each independently drawn shape.
#[derive(Clone)]
pub(crate) enum PaintRows {
    All,
    One(usize),
    #[cfg(feature = "geo")]
    Points(Vec<usize>),
}

/// A scene mark, with the rows of its layer's table that draw its instances, in their order.
pub(crate) struct Drawn {
    pub(crate) paint_rows: PaintRows,
    pub(crate) mark: SceneMark,
    pub(crate) rows: arrow::array::RecordBatch,
}

/// The scene marks of a layer of a Cartesian plot, whose mark is `mark`.
pub(crate) fn marks(rows: &LayerRows, mark: &cartesian_layer::Mark) -> Result<Vec<Drawn>> {
    use cartesian_layer::Mark;
    match mark {
        Mark::Symbol(_) => symbols(rows),
        Mark::Line(line) => lines(rows, line.orient),
        Mark::Trail(_) => trails(rows),
        Mark::Area(area) => areas(rows, area.orient),
        Mark::Bar(bar) => bars(rows, bar.orient),
        Mark::Rect(_) => rects(rows),
        Mark::Rule(_) => rules(rows),
        Mark::Text(text) => texts(rows, TextFormat::of(text)),
        Mark::Image(_) => images(rows),
        Mark::Raster(raster) => rasters(rows, raster),
        Mark::Path(_) => paths(rows),
    }
}

/// The content fields of a text mark that the texts of its rows read: the pattern of numeric and
/// temporal values and the syntax of the texts.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TextFormat<'a> {
    pub(crate) format: &'a str,
    pub(crate) syntax: i32,
}

impl<'a> TextFormat<'a> {
    fn of(text: &'a proto::TextMark) -> Self {
        Self {
            format: &text.format,
            syntax: text.syntax,
        }
    }

    /// The format of the text mark of `layer`, or `None` for a layer of another mark.
    pub(crate) fn of_layer(layer: LayerRef<'a>) -> Option<Self> {
        match layer {
            LayerRef::Canvas(layer) => match layer.mark.as_ref()? {
                proto::canvas_layer::Mark::Text(text) => Some(Self::of(text)),
                _ => None,
            },
            LayerRef::Cartesian(layer) => match layer.mark.as_ref()? {
                cartesian_layer::Mark::Text(text) => Some(Self::of(text)),
                _ => None,
            },
            LayerRef::Polar(layer) => match layer.mark.as_ref()? {
                polar_layer::Mark::Text(text) => Some(Self {
                    format: &text.format,
                    syntax: text.syntax,
                }),
                _ => None,
            },
            LayerRef::Geo(layer) => match layer.mark.as_ref()? {
                geo_layer::Mark::Text(text) => Some(Self {
                    format: &text.format,
                    syntax: text.syntax,
                }),
                _ => None,
            },
        }
    }
}

/// The patterns of each row as a scene mark takes them.
pub(crate) fn pattern_fills(patterns: Option<ScalarOrArray<Option<PatternFill>>>) -> PatternFills {
    match patterns {
        Some(patterns) => PatternFills(patterns),
        None => PatternFills::default(),
    }
}

/// The patterns of each row: the `pattern` channel, or the computed `pattern` of the mark node,
/// and on the rows of the Other group of a lump or of a NULL category, the `pattern` of the
/// variant node.
pub(crate) fn row_patterns(rows: &LayerRows) -> Result<Option<ScalarOrArray<Option<PatternFill>>>> {
    let mut patterns = match rows.patterns(Channel::Pattern)? {
        Some(patterns) => Some(patterns),
        None => style_pattern(rows.style)?.map(|pattern| scalar(Some(pattern))),
    };
    for (variant, node) in rows.variants.nodes() {
        if rows.styled_rows(variant, Channel::Pattern).is_none() {
            continue;
        }
        let pattern = style_pattern(&rows.styles[node])?;
        let known = patterns.unwrap_or_else(|| scalar(None));
        patterns = Some(rows.with_variant(variant, known, Channel::Pattern, pattern));
    }
    Ok(patterns)
}

/// The computed `pattern` of a node.
fn style_pattern(style: &ComputedStyle) -> Result<Option<PatternFill>> {
    style
        .string(Property::Pattern)
        .map(|text| {
            text.parse::<PatternFill>()
                .map_err(|error| EvalError::Unsupported(format!("the pattern `{text}`: {error}")))
        })
        .transpose()
}

/// The distinct shapes of `names`, and the index of each row's shape among them.
pub(crate) fn shapes(
    names: &ScalarOrArray<String>,
) -> Result<(Vec<SymbolShape>, ScalarOrArray<usize>)> {
    let parse = |name: &str| {
        SymbolShape::from_vega_str(name)
            .map_err(|error| EvalError::Unsupported(format!("the shape `{name}`: {error:?}")))
    };
    match names.value() {
        ScalarOrArrayValue::Scalar(name) => Ok((vec![parse(name)?], scalar(0))),
        ScalarOrArrayValue::Array(names) => {
            let mut distinct: Vec<&str> = Vec::new();
            let mut indices = Vec::with_capacity(names.len());
            for name in names.iter() {
                let index = match distinct.iter().position(|known| *known == name) {
                    Some(index) => index,
                    None => {
                        distinct.push(name);
                        distinct.len() - 1
                    }
                };
                indices.push(index);
            }
            let shapes = distinct
                .into_iter()
                .map(parse)
                .collect::<Result<Vec<_>>>()?;
            Ok((shapes, ScalarOrArray::new_array(indices)))
        }
    }
}

/// The names of the shapes of each row: the `shape` channel, or the computed `shape`, and on the
/// rows of the Other group of a lump or of a NULL category, the variant node's `shape`.
pub(crate) fn shape_names(rows: &LayerRows) -> Result<ScalarOrArray<String>> {
    let shape = |style: &ComputedStyle| {
        (style.string(Property::Shape))
            .expect("`shape` computes to a string")
            .to_string()
    };
    let names = match rows.strings(Channel::Shape)? {
        Some(names) => names,
        None => scalar(shape(rows.style)),
    };
    Ok(rows.with_variants(names, Channel::Shape, shape))
}

/// The computed `stroke-linecap` of a mark: the ends of its lines and of its outlines.
pub(crate) fn stroke_cap(style: &ComputedStyle) -> StrokeCap {
    match style.keyword(Property::StrokeLinecap) {
        Some("round") => StrokeCap::Round,
        Some("square") => StrokeCap::Square,
        _ => StrokeCap::Butt,
    }
}

/// The computed `stroke-linejoin` of a mark: the corners of its lines and of its outlines.
pub(crate) fn stroke_join(style: &ComputedStyle) -> StrokeJoin {
    match style.keyword(Property::StrokeLinejoin) {
        Some("round") => StrokeJoin::Round,
        Some("bevel") => StrokeJoin::Bevel,
        _ => StrokeJoin::Miter,
    }
}

/// The stroke width of a mark whose stroke shows, or none.
pub(crate) fn stroke_width(rows: &LayerRows) -> Result<Option<f32>> {
    Ok(match rows.strokes()? {
        true => Some(style_number(rows.style, Property::StrokeWidth)),
        false => None,
    })
}

fn symbols(rows: &LayerRows) -> Result<Vec<Drawn>> {
    let mark = symbol_mark(rows, rows.position(Channel::X)?, rows.position(Channel::Y)?)?;
    Ok(vec![Drawn {
        paint_rows: PaintRows::All,
        mark: mark.into(),
        rows: rows.table.clone(),
    }])
}

/// The symbol mark of a layer's rows at `x` and `y`.
pub(crate) fn symbol_mark(
    rows: &LayerRows,
    x: ScalarOrArray<f32>,
    y: ScalarOrArray<f32>,
) -> Result<SceneSymbolMark> {
    let (fill, stroke) = rows.paint()?;
    let (shapes, shape_index) = shapes(&shape_names(rows)?)?;
    Ok(SceneSymbolMark {
        name: rows.name.clone(),
        len: rows.len() as u32,
        x,
        y,
        fill,
        stroke,
        stroke_width: match rows.numbers(Channel::StrokeWidth)? {
            Some(width) => width,
            None => scalar(stroke_width(rows)?.unwrap_or(0.0)),
        },
        // A percentage `size` is the diameter of a symbol as a fraction of its band.
        size: match (rows.band_size(), rows.size_bands()?) {
            (Some(fraction), Some(bands)) => bands.map(|(_, width)| (fraction * width).powi(2)),
            _ => rows.numbers_or(Channel::Size, Property::Size)?,
        },
        shapes,
        shape_index,
        angle: rows.numbers_or(Channel::Angle, Property::Angle)?,
        fill_pattern: pattern_fills(row_patterns(rows)?),
        ..Default::default()
    })
}

fn lines(rows: &LayerRows, orient: i32) -> Result<Vec<Drawn>> {
    let x = rows.position(Channel::X)?;
    let y = rows.position(Channel::Y)?;
    let (_, stroke) = rows.paint()?;
    let width = rows.numbers_or(Channel::StrokeWidth, Property::StrokeWidth)?;
    let dash = rows.dashes_or_style()?;
    let along = match rows.horizontal(orient) {
        true => &y,
        false => &x,
    };
    (rows
        .path_series(|row| at(along, row))?
        .into_iter()
        .enumerate())
    .map(|(index, series)| {
        let first = series[0] as usize;
        let mark = SceneLineMark {
            name: format!("{}/{index}", rows.name),
            len: series.len() as u32,
            x: subset(&x, &series),
            y: subset(&y, &series),
            defined: defined(&[&x, &y], &series),
            stroke: at(&stroke, first),
            stroke_width: at(&width, first),
            stroke_dash: (dash.as_ref())
                .map(|dash| at(dash, first))
                .filter(|dash| !dash.is_empty()),
            stroke_cap: stroke_cap(rows.style),
            stroke_join: stroke_join(rows.style),
            ..Default::default()
        };
        Ok(Drawn {
            paint_rows: PaintRows::One(first),
            mark: mark.into(),
            rows: rows.rows(&series)?,
        })
    })
    .collect()
}

/// Whether each row of `series` has a finite value of every one of `positions`, so a line or an
/// area breaks at a row whose position is `NULL`, such as a row that `impute(method => 'gap')`
/// adds. A series without such a row is defined everywhere.
fn defined(positions: &[&ScalarOrArray<f32>], series: &[u32]) -> ScalarOrArray<bool> {
    let defined: Vec<bool> = (series.iter())
        .map(|row| (positions.iter()).all(|position| at(position, *row as usize).is_finite()))
        .collect();
    match defined.iter().all(|defined| *defined) {
        true => scalar(true),
        false => ScalarOrArray::new_array(defined),
    }
}

fn trails(rows: &LayerRows) -> Result<Vec<Drawn>> {
    let x = rows.position(Channel::X)?;
    let y = rows.position(Channel::Y)?;
    let (_, stroke) = rows.paint()?;
    let size = rows.numbers_or(Channel::Size, Property::Size)?;
    (rows.series()?.into_iter().enumerate())
        .map(|(index, series)| {
            let first = series[0] as usize;
            let mark = SceneTrailMark {
                name: format!("{}/{index}", rows.name),
                len: series.len() as u32,
                x: subset(&x, &series),
                y: subset(&y, &series),
                size: subset(&size, &series),
                stroke: at(&stroke, first),
                ..Default::default()
            };
            Ok(Drawn {
                paint_rows: PaintRows::One(first),
                mark: mark.into(),
                rows: rows.rows(&series)?,
            })
        })
        .collect()
}

fn areas(rows: &LayerRows, orient: i32) -> Result<Vec<Drawn>> {
    let horizontal = rows.horizontal(orient);
    let (along, across, across2) = match horizontal {
        true => (Channel::Y, Channel::X, Channel::X2),
        false => (Channel::X, Channel::Y, Channel::Y2),
    };
    let along_values = rows.position(along)?;
    let across_values = rows.position(across)?;
    let base = match rows.has(across2) {
        true => rows.position(across2)?,
        false => scalar(rows.baseline(across)?),
    };
    let (fill, stroke) = rows.paint()?;
    let width = match rows.numbers(Channel::StrokeWidth)? {
        Some(width) => width,
        None => scalar(stroke_width(rows)?.unwrap_or(0.0)),
    };
    let dash = rows.dashes_or_style()?;
    let pattern = row_patterns(rows)?;
    (rows
        .path_series(|row| at(&along_values, row))?
        .into_iter()
        .enumerate())
    .map(|(index, series)| {
        let first = series[0] as usize;
        let defined = defined(&[&along_values, &across_values, &base], &series);
        let (x, y, x2, y2) = match horizontal {
            true => (
                subset(&across_values, &series),
                subset(&along_values, &series),
                subset(&base, &series),
                scalar(0.0),
            ),
            false => (
                subset(&along_values, &series),
                subset(&across_values, &series),
                scalar(0.0),
                subset(&base, &series),
            ),
        };
        let mark = SceneAreaMark {
            name: format!("{}/{index}", rows.name),
            len: series.len() as u32,
            orientation: match horizontal {
                true => AreaOrientation::Horizontal,
                false => AreaOrientation::Vertical,
            },
            x,
            y,
            x2,
            y2,
            defined,
            fill: at(&fill, first),
            fill_pattern: pattern.as_ref().and_then(|pattern| at(pattern, first)),
            stroke: at(&stroke, first),
            stroke_width: at(&width, first),
            stroke_dash: (dash.as_ref())
                .map(|dash| at(dash, first))
                .filter(|dash| !dash.is_empty()),
            stroke_cap: stroke_cap(rows.style),
            stroke_join: stroke_join(rows.style),
            ..Default::default()
        };
        Ok(Drawn {
            paint_rows: PaintRows::One(first),
            mark: mark.into(),
            rows: rows.rows(&series)?,
        })
    })
    .collect()
}

/// The pixel span of each row along `channel`: from its position to the position of `second`,
/// across its band on a band or a nested band scale without `second`, the computed
/// `continuous-size` about its position on a continuous key without `second`, and the whole
/// `length` without the channel.
fn span(
    rows: &LayerRows,
    channel: Channel,
    second: Channel,
    length: f32,
) -> Result<(ScalarOrArray<f32>, ScalarOrArray<f32>)> {
    if !rows.has(channel) {
        return Ok((scalar(0.0), scalar(length)));
    }
    if rows.has(second) {
        return Ok((rows.position(channel)?, rows.position(second)?));
    }
    if let Some(bands) = rows.bands(channel)? {
        // A percentage `size` is the thickness across the band, at the mark's band position.
        if let Some(fraction) = rows.band_size() {
            let position = rows.band_position(channel);
            let side = |sign: f32| {
                bands.map(move |(start, width)| {
                    start + width * position + sign * fraction * width / 2.0
                })
            };
            return Ok((side(-1.0), side(1.0)));
        }
        return Ok((
            bands.map(|(start, _)| *start),
            bands.map(|(start, width)| start + width),
        ));
    }
    let start = rows.numbers(channel)?.unwrap_or_else(|| scalar(0.0));
    let half = style_number(rows.style, Property::ContinuousSize) / 2.0;
    Ok((
        start.clone().map(|value| value - half),
        start.map(|value| value + half),
    ))
}

/// A rect mark of the spans of each row, with `inset` given up at each side.
fn rect_mark(
    rows: &LayerRows,
    (x, x2): (ScalarOrArray<f32>, ScalarOrArray<f32>),
    (y, y2): (ScalarOrArray<f32>, ScalarOrArray<f32>),
    inset: f32,
) -> Result<Vec<Drawn>> {
    let (fill, stroke) = rows.paint()?;
    let (x, x2) = inset_spans(x, x2, inset, rows.len());
    let (y, y2) = inset_spans(y, y2, inset, rows.len());
    let width = match rows.numbers(Channel::StrokeWidth)? {
        Some(width) => width,
        None => scalar(stroke_width(rows)?.unwrap_or(0.0)),
    };
    let mark = SceneRectMark {
        name: rows.name.clone(),
        len: rows.len() as u32,
        x,
        y,
        x2: Some(x2),
        y2: Some(y2),
        fill,
        stroke,
        stroke_width: width,
        corner_radius: scalar(style_number(rows.style, Property::CornerRadius)),
        fill_pattern: pattern_fills(row_patterns(rows)?),
        ..Default::default()
    };
    Ok(vec![Drawn {
        paint_rows: PaintRows::All,
        mark: mark.into(),
        rows: rows.table.clone(),
    }])
}

/// The spans from `start` to `end`, ordered and with `inset` given up at each end, but never past
/// their middle.
fn inset_spans(
    start: ScalarOrArray<f32>,
    end: ScalarOrArray<f32>,
    inset: f32,
    len: usize,
) -> (ScalarOrArray<f32>, ScalarOrArray<f32>) {
    let pair = |a: f32, b: f32| {
        let (low, high) = (a.min(b), a.max(b));
        let inset = inset.min((high - low) / 2.0).max(0.0);
        (low + inset, high - inset)
    };
    match (start.value(), end.value()) {
        (ScalarOrArrayValue::Scalar(a), ScalarOrArrayValue::Scalar(b)) => {
            let (low, high) = pair(*a, *b);
            (scalar(low), scalar(high))
        }
        _ => {
            let (low, high): (Vec<f32>, Vec<f32>) = (0..len)
                .map(|row| pair(at(&start, row), at(&end, row)))
                .unzip();
            (
                ScalarOrArray::new_array(low),
                ScalarOrArray::new_array(high),
            )
        }
    }
}

fn bars(rows: &LayerRows, orient: i32) -> Result<Vec<Drawn>> {
    let horizontal = rows.horizontal(orient);
    let (key, key2, measure, measure2) = match horizontal {
        true => (Channel::Y, Channel::Y2, Channel::X, Channel::X2),
        false => (Channel::X, Channel::X2, Channel::Y, Channel::Y2),
    };
    let key_length = match horizontal {
        true => rows.size[1],
        false => rows.size[0],
    };
    let keys = span(rows, key, key2, key_length)?;
    // A bar that spans its bin, from a continuous key to the key's partner, gives up half of
    // `bin-spacing` at each edge along its key, in pixels after the scale, so neighboring bins
    // stand apart and each bar stays centered on its bin.
    let binned = rows.has(key2) && rows.kind(key) == Some(avenger_chart::FitKind::Interval);
    let keys = match binned {
        true => {
            let spacing = style_number(rows.style, Property::BinSpacing);
            inset_spans(keys.0, keys.1, spacing / 2.0, rows.len())
        }
        false => keys,
    };
    let start = rows.numbers(measure)?.unwrap_or_else(|| scalar(0.0));
    let end = match rows.has(measure2) {
        true => rows.numbers(measure2)?.unwrap_or_else(|| scalar(0.0)),
        false => scalar(rows.baseline(measure)?),
    };
    let measures = (start, end);
    let (xs, ys) = match horizontal {
        true => (measures, keys),
        false => (keys, measures),
    };
    rect_mark(rows, xs, ys, 0.0)
}

fn rects(rows: &LayerRows) -> Result<Vec<Drawn>> {
    let xs = span(rows, Channel::X, Channel::X2, rows.size[0])?;
    let ys = span(rows, Channel::Y, Channel::Y2, rows.size[1])?;
    let inset = style_number(rows.style, Property::Inset);
    rect_mark(rows, xs, ys, inset)
}

fn rules(rows: &LayerRows) -> Result<Vec<Drawn>> {
    let line = |channel: Channel, second: Channel, length: f32| -> Result<_> {
        Ok(match (rows.has(channel), rows.has(second)) {
            (false, _) => (scalar(0.0), scalar(length)),
            (true, false) => {
                let position = rows.position(channel)?;
                (position.clone(), position)
            }
            (true, true) => (rows.position(channel)?, rows.position(second)?),
        })
    };
    // A rule at a value of one channel, on a band of the other channel without its partner, runs
    // across the band, as a bar on a band key spans it.
    let across = |channel: Channel, second: Channel, other: Channel, other2: Channel| {
        let alone = rows.has(channel) && !rows.has(second);
        let at_value = rows.has(other) && !rows.has(other2);
        Ok::<_, EvalError>(alone && at_value && rows.bands(channel)?.is_some())
    };
    let x_across = across(Channel::X, Channel::X2, Channel::Y, Channel::Y2)?;
    let y_across = across(Channel::Y, Channel::Y2, Channel::X, Channel::X2)?;
    if x_across && y_across {
        return Err(ChartError::Invalid {
            path: rows.name.clone(),
            reason: "a rule with `x` and `y` both on band scales needs `x2` or `y2`".to_string(),
        }
        .into());
    }
    let (x, x2) = match x_across {
        true => span(rows, Channel::X, Channel::X2, rows.size[0])?,
        false => line(Channel::X, Channel::X2, rows.size[0])?,
    };
    let (y, y2) = match y_across {
        true => span(rows, Channel::Y, Channel::Y2, rows.size[1])?,
        false => line(Channel::Y, Channel::Y2, rows.size[1])?,
    };
    let (_, stroke) = rows.paint()?;
    let mark = SceneRuleMark {
        name: rows.name.clone(),
        len: rows.len() as u32,
        x,
        y,
        x2,
        y2,
        stroke,
        stroke_width: rows.numbers_or(Channel::StrokeWidth, Property::StrokeWidth)?,
        stroke_dash: rows.dashes_or_style()?,
        stroke_cap: scalar(stroke_cap(rows.style)),
        ..Default::default()
    };
    Ok(vec![Drawn {
        paint_rows: PaintRows::All,
        mark: mark.into(),
        rows: rows.table.clone(),
    }])
}

/// The text of each row as markup or plain text: strings as they are, and other values formatted
/// with the text mark's pattern through the engine's formatters, in the mark's syntax.
/// Where the text of a row comes from: the text that the chart gives, a formatted value as plain
/// text, or a formatted value as math markup, such as a number in scientific notation.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Text {
    Given,
    Formatted,
    Markup,
}

pub(crate) fn text_values(
    rows: &LayerRows,
    text: TextFormat,
) -> Result<(ScalarOrArray<String>, TextSyntaxMode)> {
    let engine = rows.engine;
    let format = text.format;
    let formatted = rows
        .resolve(
            Channel::Text,
            &|values, _scale: Option<&ConfiguredScale>| format_values(engine, values, format),
        )?
        .unwrap_or_else(|| scalar((String::new(), Text::Given)));
    syntax_values(formatted, text.syntax)
}

fn format_values(
    engine: &avenger_typst_label::LabelEngine,
    values: &ArrayRef,
    format: &str,
) -> Result<ScalarOrArray<(String, Text)>> {
    if values.data_type() == &DataType::Null {
        return Ok(scalar((String::new(), Text::Given)));
    }
    let strings = matches!(
        values.data_type(),
        DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View
    );
    if strings {
        let text = cast(values, &DataType::Utf8)?;
        return Ok(ScalarOrArray::new_array(
            text.as_string::<i32>()
                .iter()
                .map(|value| (value.unwrap_or_default().to_string(), Text::Given))
                .collect(),
        ));
    }
    let values = engine.format_array(values, format, PrecisionSharing::PerValue)?;
    Ok(ScalarOrArray::new_array(
        values
            .into_iter()
            .map(|value| match value {
                LabelValue::Markup(markup) => (markup, Text::Markup),
                LabelValue::Str(text) => (text, Text::Formatted),
                _ => (String::new(), Text::Formatted),
            })
            .collect(),
    ))
}

pub(crate) fn label_values(
    engine: &avenger_typst_label::LabelEngine,
    values: &ArrayRef,
    text: &proto::TextBox,
) -> Result<(ScalarOrArray<String>, TextSyntaxMode)> {
    syntax_values(format_values(engine, values, &text.format)?, text.syntax)
}

fn syntax_values(
    formatted: ScalarOrArray<(String, Text)>,
    syntax: i32,
) -> Result<(ScalarOrArray<String>, TextSyntaxMode)> {
    let syntax = proto::TextSyntax::try_from(syntax).unwrap_or_default();
    // Under Typst syntax, the given text is markup, and a formatted value is plain text.
    if syntax == proto::TextSyntax::Typst {
        return Ok((
            formatted.map(|(text, kind)| match kind {
                Text::Formatted => escape_text(text),
                Text::Given | Text::Markup => text.clone(),
            }),
            TextSyntaxMode::TypstMarkup,
        ));
    }
    let markup = match formatted.value() {
        ScalarOrArrayValue::Scalar((_, kind)) => *kind == Text::Markup,
        ScalarOrArrayValue::Array(values) => values.iter().any(|(_, kind)| *kind == Text::Markup),
    };
    if markup {
        return Ok((
            formatted.map(|(text, kind)| match kind {
                Text::Markup => text.clone(),
                Text::Given | Text::Formatted => escape_text(text),
            }),
            TextSyntaxMode::TypstMarkup,
        ));
    }
    let syntax = match syntax {
        proto::TextSyntax::PlainLines => TextSyntaxMode::PlainLines,
        _ => TextSyntaxMode::Plain,
    };
    Ok((formatted.map(|(text, _)| text.clone()), syntax))
}

/// The computed `align` and `baseline` of a text mark, with `auto` at the center.
pub(crate) fn text_anchor(style: &ComputedStyle) -> (TextAlign, TextBaseline) {
    let align = match style.keyword(Property::Align) {
        Some("left") => TextAlign::Left,
        Some("right") => TextAlign::Right,
        _ => TextAlign::Center,
    };
    let baseline = match style.keyword(Property::Baseline) {
        Some("top" | "line-top") => TextBaseline::Top,
        Some("alphabetic") => TextBaseline::Alphabetic,
        Some("bottom" | "line-bottom") => TextBaseline::Bottom,
        _ => TextBaseline::Middle,
    };
    (align, baseline)
}

/// The first family of the computed `font-family` of a node.
pub(crate) fn font_family(style: &ComputedStyle) -> String {
    let family = match style.get(Property::FontFamily) {
        Computed::List(families) => families.first(),
        family => Some(family),
    };
    match family {
        Some(Computed::String(family)) => family.to_string(),
        Some(Computed::Keyword(family)) => family.to_string(),
        _ => unreachable!("`font-family` computes to a list of families"),
    }
}

/// The computed `font-weight` of a node.
pub(crate) fn font_weight(style: &ComputedStyle) -> FontWeight {
    match style.get(Property::FontWeight) {
        Computed::Keyword("bold") => FontWeight::BOLD,
        Computed::Number(weight) => FontWeight::from(*weight),
        _ => FontWeight::NORMAL,
    }
}

/// The computed `font-style` of a node.
pub(crate) fn font_style(style: &ComputedStyle) -> FontStyle {
    match style.keyword(Property::FontStyle) {
        Some("italic") => FontStyle::Italic,
        _ => FontStyle::Normal,
    }
}

/// The scene text mark of a layer's rows at `x` and `y`.
pub(crate) fn text_mark(
    rows: &LayerRows,
    text: TextFormat,
    x: ScalarOrArray<f32>,
    y: ScalarOrArray<f32>,
) -> Result<SceneTextMark> {
    let style = rows.style;
    let (values, syntax) = text_values(rows, text)?;
    let (align, baseline) = text_anchor(style);
    let (fill, _) = rows.paint()?;
    let fallback = style_color(style, Property::Color);
    let color = fill.map(|color| match color {
        ColorOrGradient::Color(color) => *color,
        ColorOrGradient::GradientIndex(_) => fallback,
    });
    // The width passes through as it is, as the font size does: one point of the text engine is
    // one pixel of the scene. Without a `width` channel, the computed `max-width` is the most
    // that a label takes.
    let fixed = style.keyword(Property::WidthMode) == Some("fixed");
    let max_width = style.number(Property::MaxWidth);
    let width = match rows.numbers(Channel::Width)? {
        Some(widths) => widths.map(|width| match fixed {
            true => LabelWidth::Fixed(*width),
            false => LabelWidth::Max(*width),
        }),
        None => scalar(max_width.map_or(LabelWidth::Auto, LabelWidth::Max)),
    };
    let wraps = style.keyword(Property::WhiteSpace) != Some("nowrap");
    let has_width = rows.has(Channel::Width) || max_width.is_some();
    let font_size = match rows.numbers(Channel::Size)? {
        Some(sizes) => sizes,
        None => scalar(style.font_size()),
    };
    Ok(SceneTextMark {
        name: rows.name.clone(),
        len: rows.len() as u32,
        text: values,
        text_syntax: syntax,
        x,
        y,
        align: scalar(align),
        baseline: scalar(baseline),
        angle: rows.numbers_or(Channel::Angle, Property::Angle)?,
        color,
        font: scalar(font_family(style)),
        line_height: line_height(style, &font_size),
        font_size,
        font_weight: rows
            .resolve(Channel::FontWeight, &font_weights)?
            .unwrap_or_else(|| scalar(font_weight(style))),
        font_style: rows
            .resolve(Channel::FontStyle, &font_styles)?
            .unwrap_or_else(|| scalar(font_style(style))),
        wrap: wraps && has_width,
        max_lines: style
            .integer(Property::MaxLines)
            .and_then(|lines| NonZeroUsize::new(lines as usize)),
        ellipsis: style.keyword(Property::TextOverflow) == Some("ellipsis"),
        width,
        ..Default::default()
    })
}

/// The distance between the baselines of each label from the computed `line-height`: `normal`
/// spaces the lines by their content, a length is the distance, and a number multiplies the
/// label's font size, `font_size`.
fn line_height(
    style: &ComputedStyle,
    font_size: &ScalarOrArray<f32>,
) -> ScalarOrArray<LabelLineHeight> {
    match style.get(Property::LineHeight) {
        Computed::Number(distance) => scalar(LabelLineHeight::Fixed(*distance)),
        Computed::Ratio(factor) => font_size.map(|size| LabelLineHeight::Fixed(factor * size)),
        _ => scalar(LabelLineHeight::Auto),
    }
}

/// The font weight of each value: a number from 100 to 900, or `normal` or `bold`.
fn font_weights(
    values: &arrow::array::ArrayRef,
    _scale: Option<&ConfiguredScale>,
) -> Result<ScalarOrArray<FontWeight>> {
    if values.data_type().is_numeric() {
        let weights = Coercer::default().to_numeric(values, None)?;
        return Ok(weights.map(|weight| FontWeight::from(*weight)));
    }
    let names = cast(values, &DataType::Utf8)?;
    let weights = (names.as_string::<i32>().iter())
        .map(|name| match name {
            Some("bold") => FontWeight::BOLD,
            _ => FontWeight::NORMAL,
        })
        .collect();
    Ok(ScalarOrArray::new_array(weights))
}

/// The font style of each value: `italic`, or else `normal`.
fn font_styles(
    values: &arrow::array::ArrayRef,
    _scale: Option<&ConfiguredScale>,
) -> Result<ScalarOrArray<FontStyle>> {
    let names = cast(values, &DataType::Utf8)?;
    let styles = (names.as_string::<i32>().iter())
        .map(|name| match name {
            Some("italic") => FontStyle::Italic,
            Some("oblique") => FontStyle::Oblique,
            _ => FontStyle::Normal,
        })
        .collect();
    Ok(ScalarOrArray::new_array(styles))
}

fn texts(rows: &LayerRows, text: TextFormat) -> Result<Vec<Drawn>> {
    let mark = text_mark(
        rows,
        text,
        rows.position(Channel::X)?,
        rows.position(Channel::Y)?,
    )?;
    Ok(vec![Drawn {
        paint_rows: PaintRows::All,
        mark: mark.into(),
        rows: rows.table.clone(),
    }])
}

/// The computed `align` and `baseline` of an image mark, with `auto` at the center.
pub(crate) fn image_anchor(style: &ComputedStyle) -> (ImageAlign, ImageBaseline) {
    let align = match style.keyword(Property::Align) {
        Some("left") => ImageAlign::Left,
        Some("right") => ImageAlign::Right,
        _ => ImageAlign::Center,
    };
    let baseline = match style.keyword(Property::Baseline) {
        Some("top" | "line-top") => ImageBaseline::Top,
        Some("bottom" | "line-bottom") => ImageBaseline::Bottom,
        _ => ImageBaseline::Middle,
    };
    (align, baseline)
}

/// The width and the height of each image: the channels, or the computed `width` and `height` of
/// the mark node. `auto` is the image's own size in pixels, and one `auto` dimension follows the
/// image's aspect from the other. A URL image, whose size is unknown before it loads, has no size
/// for `auto`, so it is NaN and the image does not draw.
pub(crate) fn image_sizes(rows: &LayerRows) -> Result<[ScalarOrArray<f32>; 2]> {
    let given = |channel: Channel, property: Property| -> Result<Option<ScalarOrArray<f32>>> {
        Ok(match rows.numbers(channel)? {
            Some(values) => Some(values),
            None => rows.style.number(property).map(scalar),
        })
    };
    let (width, height) = (
        given(Channel::Width, Property::Width)?,
        given(Channel::Height, Property::Height)?,
    );
    if let (Some(width), Some(height)) = (&width, &height) {
        return Ok([width.clone(), height.clone()]);
    }
    let len = rows.len();
    let own = own_sizes(rows)?;
    let (width, height) = (
        width.map(|width| width.as_vec(len, None)),
        height.map(|height| height.as_vec(len, None)),
    );
    let (widths, heights): (Vec<f32>, Vec<f32>) = (0..len)
        .map(|row| match own[row] {
            None => (f32::NAN, f32::NAN),
            Some((own_width, own_height)) => match (&width, &height) {
                (Some(width), _) => (width[row], width[row] * own_height / own_width),
                (None, Some(height)) => (height[row] * own_width / own_height, height[row]),
                (None, None) => (own_width, own_height),
            },
        })
        .unzip();
    Ok([
        ScalarOrArray::new_array(widths),
        ScalarOrArray::new_array(heights),
    ])
}

/// The size in pixels of the image of each row: of an inline image, or `None` for a URL image,
/// whose size is unknown before it loads.
fn own_sizes(rows: &LayerRows) -> Result<Vec<Option<(f32, f32)>>> {
    let convert = |values: &ArrayRef, _: Option<&ConfiguredScale>| {
        Ok(match values.data_type() {
            DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View => {
                ScalarOrArray::new_array(vec![None; values.len()])
            }
            _ => Coercer::default()
                .to_image(values)?
                .map(|image| Some((image.width as f32, image.height as f32))),
        })
    };
    Ok(match rows.resolve(Channel::Image, &convert)? {
        Some(sizes) => sizes.as_vec(rows.len(), None),
        None => vec![None; rows.len()],
    })
}

/// Why an image does not draw: an `auto` size of a URL image, whose size is unknown before it
/// loads.
pub(crate) fn image_warning(rows: &LayerRows) -> Result<Option<String>> {
    if rows.mark.mark_type() != MarkType::Image || spans(rows) {
        return Ok(None);
    }
    let auto = |channel: Channel, property: Property| {
        !rows.has(channel) && rows.style.number(property).is_none()
    };
    if !auto(Channel::Width, Property::Width) && !auto(Channel::Height, Property::Height) {
        return Ok(None);
    }
    Ok(own_sizes(rows)?.iter().any(Option::is_none).then(|| {
        "an `auto` size of a URL image is unknown before the image loads, so the image does \
         not draw: give its width and height"
            .to_string()
    }))
}

/// The images of `values`: a URL of a resource of the size of its row, or the size of the largest
/// image of a constant, or an image inline.
fn image_sources(
    values: &ArrayRef,
    [width, height]: &[ScalarOrArray<f32>; 2],
    len: usize,
) -> Result<ScalarOrArray<SceneImageSource>> {
    let largest =
        |sizes: &ScalarOrArray<f32>| (0..len).map(|row| at(sizes, row)).fold(0.0f32, f32::max);
    let size = |sizes: &ScalarOrArray<f32>, index: usize| match values.len() == len {
        true => at(sizes, index),
        false => largest(sizes),
    };
    let images: Vec<SceneImageSource> = match values.data_type() {
        DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View => {
            let urls = cast(values, &DataType::Utf8)?;
            (urls.as_string::<i32>().iter().enumerate())
                .map(|(index, url)| {
                    SceneImageSource::Resource(SceneImageResource {
                        url: url.unwrap_or_default().to_string(),
                        width: size(width, index).round() as u32,
                        height: size(height, index).round() as u32,
                        placeholder: None,
                    })
                })
                .collect()
        }
        _ => Coercer::default()
            .to_image(values)?
            .as_vec(values.len(), None)
            .into_iter()
            .map(|image| SceneImageSource::Inline(Arc::new(image)))
            .collect(),
    };
    Ok(ScalarOrArray::new_array(images))
}

/// Whether an image spans the rectangle of its `x`, `y`, `x2`, and `y2`, so that no width, height,
/// or anchor applies to it.
fn spans(rows: &LayerRows) -> bool {
    rows.has(Channel::X2) && rows.has(Channel::Y2)
}

fn images(rows: &LayerRows) -> Result<Vec<Drawn>> {
    let x = rows.position(Channel::X)?;
    let y = rows.position(Channel::Y)?;
    let mark = match spans(rows) {
        true => {
            let x2 = rows.position(Channel::X2)?;
            let y2 = rows.position(Channel::Y2)?;
            let len = rows.len();
            let (left, right): (Vec<f32>, Vec<f32>) = (0..len)
                .map(|row| (at(&x, row).min(at(&x2, row)), at(&x, row).max(at(&x2, row))))
                .unzip();
            let (top, bottom): (Vec<f32>, Vec<f32>) = (0..len)
                .map(|row| (at(&y, row).min(at(&y2, row)), at(&y, row).max(at(&y2, row))))
                .unzip();
            let widths = left.iter().zip(&right).map(|(l, r)| r - l).collect();
            let heights = top.iter().zip(&bottom).map(|(t, b)| b - t).collect();
            image_mark(
                rows,
                ScalarOrArray::new_array(left),
                ScalarOrArray::new_array(top),
                Some((
                    [
                        ScalarOrArray::new_array(widths),
                        ScalarOrArray::new_array(heights),
                    ],
                    (ImageAlign::Left, ImageBaseline::Top),
                )),
            )?
        }
        false => image_mark(rows, x, y, None)?,
    };
    Ok(mark
        .map(|mark| Drawn {
            paint_rows: PaintRows::All,
            mark: mark.into(),
            rows: rows.table.clone(),
        })
        .into_iter()
        .collect())
}

/// The image mark of a layer's rows at `x` and `y`, aligned as the mark node's computed `align`
/// and `baseline` say and of the sizes that its channels or its styles give, or in the boxes of
/// `boxes` with their anchor. `None` for a layer without images.
#[allow(clippy::type_complexity)]
pub(crate) fn image_mark(
    rows: &LayerRows,
    x: ScalarOrArray<f32>,
    y: ScalarOrArray<f32>,
    boxes: Option<([ScalarOrArray<f32>; 2], (ImageAlign, ImageBaseline))>,
) -> Result<Option<SceneImageMark>> {
    // The geometry comes first, so that a URL image asks for the size that it draws at.
    let intrinsic = boxes.is_none();
    let ([width, height], (align, baseline)) = match boxes {
        Some(boxes) => boxes,
        None => (image_sizes(rows)?, image_anchor(rows.style)),
    };
    let len = rows.len();
    let [width, height] = match rows.canvas {
        Some(fit) if fit.scale() != 1. && intrinsic => {
            [width, height].map(|values| values.map(|v| v * fit.scale()))
        }
        _ => [width, height],
    };
    let sizes = [width.clone(), height.clone()];
    let convert =
        |values: &ArrayRef, _: Option<&ConfiguredScale>| image_sources(values, &sizes, len);
    let Some(images) = rows.resolve(Channel::Image, &convert)? else {
        return Ok(None);
    };
    Ok(Some(SceneImageMark {
        name: rows.name.clone(),
        len: rows.len() as u32,
        image: images,
        x,
        y,
        width,
        height,
        align: scalar(align),
        baseline: scalar(baseline),
        aspect: rows.style.keyword(Property::ObjectFit) != Some("fill"),
        smooth: rows.style.keyword(Property::ImageRendering) != Some("pixelated"),
        ..Default::default()
    }))
}

/// A shaded inline RGBA raster image paired with its source row index in the layer table.
pub(crate) struct CachedRaster {
    pub(crate) row: u32,
    pub(crate) image: Arc<avenger_image::RgbaImage>,
}

/// Calls `f(index, value)` for each non-null numeric cell in `arr`, avoiding `cast` allocations
/// for standard Arrow numeric primitive arrays.
pub(crate) fn for_each_numeric_cell(arr: &ArrayRef, mut f: impl FnMut(usize, f64)) -> Result<()> {
    use arrow::array::{
        Array, Float32Array, Float64Array, Int32Array, Int64Array, UInt32Array, UInt64Array,
    };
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

/// Renders a `RasterMark` into a `SceneImageMark` backed by inline RGBA pixel buffers.
#[inline(never)]
fn rasters(rows: &LayerRows, spec: &proto::RasterMark) -> Result<Vec<Drawn>> {
    rasters_cached(rows, spec, &mut None)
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

    // Resolve geometry boxes from `x`, `x2`, `y`, `y2`.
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
        let idx = arrow::array::UInt32Array::from(out_rows);
        arrow::compute::take_record_batch(&rows.table, &idx)?
    };
    Ok(vec![Drawn {
        paint_rows: PaintRows::All,
        mark: mark.into(),
        rows: table,
    }])
}

/// Shades a `RasterMark`'s cell arrays into inline RGBA pixel buffers.
///
/// - In categorical / single-color density mode (scalar or constant `fill`/`color`, grid-valued
///   `opacity`), rows sharing the same data-domain box and dimensions are blended in Oklab
///   weighted by positive cell values, and pixel alpha maps the combined positive density through
///   the `opacity` scale.
/// - In continuous / per-pixel mode (grid-valued `fill`/`color`), each row's cell values map
///   through its `fill`/`color` scale (using a 1025-entry LUT for continuous numeric scales),
///   optionally modulated by scalar or per-pixel `opacity`.
#[inline(never)]
fn shade_rasters(rows: &LayerRows, spec: &proto::RasterMark) -> Result<Vec<CachedRaster>> {
    use arrow::array::{Array, Float32Array, Float64Array, Int64Array};
    use avenger_chart::raster;
    use avenger_color::mix::OklabMixer;
    use avenger_image::RgbaImage;
    use avenger_scales::{
        color_interpolator::ColorInterpolatorConfig,
        scales::{coerce::Coercer, ScaleConfig},
    };

    const LUT_LAST: usize = 1024;

    let len = rows.len();
    let transpose = raster::is_transposed(spec);
    let zero_transparent = spec.zero_transparent == Some(true);

    // Resolve pixel dimensions from explicit `width`/`height` or the `Raster2D` source column.
    let explicit_dim = |channel: Channel| -> Result<Option<Vec<Option<i64>>>> {
        let Some(enc) = rows.encoding(channel) else {
            return Ok(None);
        };
        let vals = match enc.kind.as_ref() {
            Some(
                proto::encoding::Kind::DirectField(name) | proto::encoding::Kind::ScaledField(name),
            ) => {
                let col = rows
                    .column(name)
                    .expect("a valid layer's table or partition has its columns");
                cast(&col, &DataType::Int64)?
            }
            Some(proto::encoding::Kind::DirectValue(v) | proto::encoding::Kind::ScaledValue(v)) => {
                let val = cast(rows.chart.value(v), &DataType::Int64)?;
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
    let (widths, heights) = match (
        explicit_dim(Channel::Width)?,
        explicit_dim(Channel::Height)?,
    ) {
        (Some(w), Some(h)) => (w, h),
        _ => {
            let Some(src) = raster::grid_source_field(rows.mark, &rows.table) else {
                return Ok(Vec::new());
            };
            let Some(col) = rows.column(&src) else {
                return Ok(Vec::new());
            };
            let Some(dims) = raster::dimensions(&col) else {
                return Ok(Vec::new());
            };
            dims
        }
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

    let float_u8 = |v: f32| -> u8 { (v.clamp(0.0, 1.0) * 255.0).round() as u8 };
    let write_pixel = |data: &mut [u8], idx: usize, width: usize, height: usize, px: [u8; 4]| {
        let dst = if transpose {
            let r = idx / width;
            let c = idx % width;
            c * height + r
        } else {
            idx
        };
        let off = dst * 4;
        data[off..off + 4].copy_from_slice(&px);
    };

    let mut cached: Vec<CachedRaster> = Vec::new();

    if color_grid.is_none() {
        // Categorical / single-color density mode.
        let Some(opacity_col) = opacity_grid else {
            return Ok(Vec::new());
        };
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

        // Group rows by data-domain box + pixel dimensions (invariant to pan/zoom/resize).
        let bound_bits = |ch: Channel| -> Result<Vec<u64>> {
            let Some(enc) = rows.encoding(ch) else {
                return Ok(vec![0_u64; len]);
            };
            match enc.kind.as_ref() {
                Some(
                    proto::encoding::Kind::ScaledField(name)
                    | proto::encoding::Kind::DirectField(name),
                ) => {
                    let Some(col) = rows.column(name) else {
                        return Ok(vec![u64::MAX; len]);
                    };
                    let effective = raster::effective_axis_channel(ch, transpose);
                    let vals =
                        raster::domain_values(&col, effective).unwrap_or_else(|| col.clone());
                    let casted = cast(&vals, &DataType::Float64)?;
                    let arr = casted
                        .as_any()
                        .downcast_ref::<Float64Array>()
                        .expect("cast to Float64");
                    Ok(arr
                        .iter()
                        .map(|v| v.map_or(u64::MAX, f64::to_bits))
                        .collect())
                }
                Some(
                    proto::encoding::Kind::ScaledValue(v) | proto::encoding::Kind::DirectValue(v),
                ) => {
                    let casted = cast(rows.chart.value(v), &DataType::Float64)?;
                    let arr = casted
                        .as_any()
                        .downcast_ref::<Float64Array>()
                        .expect("cast to Float64");
                    let bits = if arr.is_empty() || arr.is_null(0) {
                        u64::MAX
                    } else {
                        arr.value(0).to_bits()
                    };
                    Ok(vec![bits; len])
                }
                None => Ok(vec![0_u64; len]),
            }
        };
        let x0_bits = bound_bits(Channel::X)?;
        let x1_bits = bound_bits(Channel::X2)?;
        let y0_bits = bound_bits(Channel::Y)?;
        let y1_bits = bound_bits(Channel::Y2)?;

        type GroupKey = (u64, u64, u64, u64, usize, usize);
        let mut group_order: Vec<GroupKey> = Vec::new();
        let mut groups: std::collections::HashMap<GroupKey, Vec<usize>> =
            std::collections::HashMap::new();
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
            let Some(slice) = raster::list_row(&opacity_col, row) else {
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

        for key in group_order {
            let row_indices = &groups[&key];
            let (_, _, _, _, width, height) = key;
            let cells = width * height;
            let mut palette: Vec<[f32; 4]> = Vec::with_capacity(row_indices.len());
            let mut planes: Vec<Vec<f32>> = Vec::with_capacity(row_indices.len());
            let mut totals = vec![0.0_f64; cells];

            for &row in row_indices {
                let c = at(&key_colors, row).color_or_transparent();
                palette.push(c);
                let slice = raster::list_row(&opacity_col, row).expect("checked above");
                let mut plane = vec![0.0_f32; cells];
                for_each_numeric_cell(&slice, |idx, val| {
                    if val.is_finite() && val > 0.0 {
                        plane[idx] = val as f32;
                        totals[idx] += val;
                    }
                })?;
                planes.push(plane);
            }

            let mut active_indices: Vec<usize> = Vec::new();
            let mut active_totals: Vec<f64> = Vec::new();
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
    } else {
        // Continuous / per-pixel `fill`/`color` mode (with optional scalar or grid `opacity`).
        let color_ch = color_ch.expect("color_grid is Some");
        let color_col = color_grid.expect("checked above");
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

        // Precompute a 1025-entry LUT for continuous numeric color scales so per-pixel shading
        // skips allocating a 4 * W * H Arrow ListArray and interpolating every cell.
        let color_lut: Option<(ScaleConfig, Vec<([u8; 3], f32)>)> = (|| -> Option<_> {
            let scale = color_scale?;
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
        })();

        // If both `fill`/`color` and `opacity` reference `Raster2D` columns, verify matching
        // `(width, height)` dimensions per row (e.g., reject `2x4` combined with `4x2`).
        let color_dims = rows
            .encoding(color_ch)
            .and_then(raster::field_name)
            .and_then(|name| rows.column(name))
            .and_then(|col| raster::dimensions(&col));
        let opacity_dims = rows
            .encoding(Channel::Opacity)
            .and_then(raster::field_name)
            .and_then(|name| rows.column(name))
            .and_then(|col| raster::dimensions(&col));
        if let (Some((cw, ch)), Some((ow, oh))) = (color_dims, opacity_dims) {
            for row in 0..len {
                if let (Some(w1), Some(h1), Some(w2), Some(h2)) =
                    (cw[row], ch[row], ow[row], oh[row])
                {
                    if w1 != w2 || h1 != h2 {
                        return Err(ChartError::Invalid {
                            path: rows.name.clone(),
                            reason: format!(
                                "raster color ({w1}x{h1}) and opacity ({w2}x{h2}) dimensions do \
                                 not match"
                            ),
                        }
                        .into());
                    }
                }
            }
        }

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
            let Some(cell_arr) = raster::list_row(&color_col, row) else {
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

            let op_arr = if let Some(op_col) = &opacity_grid {
                let Some(arr) = raster::list_row(op_col, row) else {
                    continue;
                };
                if arr.len() != cells {
                    return Err(ChartError::Invalid {
                        path: rows.name.clone(),
                        reason: format!(
                            "raster opacity array has {} elements, expected {w_us} x {h_us} = \
                             {cells}",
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
                let mut active_indices: Vec<usize> = Vec::new();
                let mut active_values: Vec<f64> = Vec::new();
                let mut active_opacities: Vec<f64> = Vec::new();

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
                            let ([r, g, b], mut a) = lut[lut_idx];
                            if let Some(op_vals) = &row_opacity {
                                let op = at(op_vals, k);
                                if !op.is_finite() || op <= 0.0 {
                                    continue;
                                }
                                a *= op.clamp(0.0, 1.0);
                            } else if let Some(s_op) = &scalar_opacity {
                                let op = at(s_op, row);
                                if !op.is_finite() || op <= 0.0 {
                                    continue;
                                }
                                a *= op.clamp(0.0, 1.0);
                            }
                            write_pixel(&mut data, idx, w_us, h_us, [r, g, b, float_u8(a)]);
                        }
                    } else {
                        let colors: ScalarOrArray<ColorOrGradient> = match color_scale {
                            Some(scale) => scale.scale_to_color(&active_arr)?,
                            None => Coercer::default().to_color(&active_arr, None)?,
                        };
                        for (k, &idx) in active_indices.iter().enumerate() {
                            let mut rgba = at(&colors, k).color_or_transparent();
                            if let Some(op_vals) = &row_opacity {
                                let op = at(op_vals, k);
                                if !op.is_finite() || op <= 0.0 {
                                    continue;
                                }
                                rgba[3] *= op.clamp(0.0, 1.0);
                            } else if let Some(s_op) = &scalar_opacity {
                                let op = at(s_op, row);
                                if !op.is_finite() || op <= 0.0 {
                                    continue;
                                }
                                rgba[3] *= op.clamp(0.0, 1.0);
                            }
                            write_pixel(
                                &mut data,
                                idx,
                                w_us,
                                h_us,
                                [
                                    float_u8(rgba[0]),
                                    float_u8(rgba[1]),
                                    float_u8(rgba[2]),
                                    float_u8(rgba[3]),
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
                let row_opacity: Option<(Vec<bool>, ScalarOrArray<f32>)> =
                    if let Some(op_arr) = &op_arr {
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
                    let mut rgba = at(&colors, idx).color_or_transparent();
                    if let Some((op_valid, op_vals)) = &row_opacity {
                        if !op_valid[idx] {
                            continue;
                        }
                        let a = at(op_vals, idx);
                        if !a.is_finite() || a <= 0.0 {
                            continue;
                        }
                        rgba[3] *= a.clamp(0.0, 1.0);
                    } else if let Some(s_op) = &scalar_opacity {
                        let a = at(s_op, row);
                        if !a.is_finite() || a <= 0.0 {
                            continue;
                        }
                        rgba[3] *= a.clamp(0.0, 1.0);
                    }
                    write_pixel(
                        &mut data,
                        idx,
                        w_us,
                        h_us,
                        [
                            float_u8(rgba[0]),
                            float_u8(rgba[1]),
                            float_u8(rgba[2]),
                            float_u8(rgba[3]),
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
    }

    Ok(cached)
}

/// The paths of `values`, from SVG path text.
pub(crate) fn path_array(
    values: &ArrayRef,
    _: Option<&ConfiguredScale>,
) -> Result<ScalarOrArray<lyon_path::Path>> {
    Ok(Coercer::default().to_path(values)?)
}

/// The SVG paths of each row, with the first conditional value that selects it.
pub(crate) fn path_values(rows: &LayerRows) -> Result<ScalarOrArray<lyon_path::Path>> {
    Ok(rows
        .resolve(Channel::Path, &path_array)?
        .unwrap_or_else(|| scalar(lyon_path::Path::new())))
}

fn paths(rows: &LayerRows) -> Result<Vec<Drawn>> {
    let anchor = |channel, axis| {
        if rows.has(channel) {
            rows.position(channel)
        } else {
            Ok(scalar(rows.canvas.map_or(0., |fit| fit.local(axis, 0.))))
        }
    };
    let x = anchor(Channel::X, 0)?;
    let y = anchor(Channel::Y, 1)?;
    Ok(vec![Drawn {
        paint_rows: PaintRows::All,
        mark: path_mark(rows, x, y)?.into(),
        rows: rows.table.clone(),
    }])
}

/// The path mark of a layer's rows, each path with its origin at `x` and `y` and turned by its
/// `angle` about it.
pub(crate) fn path_mark(
    rows: &LayerRows,
    x: ScalarOrArray<f32>,
    y: ScalarOrArray<f32>,
) -> Result<ScenePathMark> {
    let angle = rows.numbers_or(Channel::Angle, Property::Angle)?;
    let len = rows.len();
    let transform = ScalarOrArray::new_array(
        (0..len)
            .map(|row| {
                PathTransform::rotation(Angle::degrees(at(&angle, row)))
                    .then_translate(Vector2D::new(at(&x, row), at(&y, row)))
            })
            .collect(),
    );
    let (fill, stroke) = rows.paint()?;
    Ok(ScenePathMark {
        name: rows.name.clone(),
        len: len as u32,
        path: path_values(rows)?,
        fill,
        stroke,
        stroke_width: match rows.numbers(Channel::StrokeWidth)? {
            Some(width) => width,
            None => scalar(stroke_width(rows)?.unwrap_or(0.0)),
        },
        stroke_cap: stroke_cap(rows.style),
        stroke_join: stroke_join(rows.style),
        transform,
        fill_pattern: pattern_fills(row_patterns(rows)?),
        ..Default::default()
    })
}

/// Canvas positions are already local to the fitted rectangle. Scale lengths after resolving
/// channel and style defaults, before the renderer and hit tester consume the same scene.
pub(crate) fn canvas(rows: &LayerRows, mark: &proto::canvas_layer::Mark) -> Result<Vec<Drawn>> {
    use proto::canvas_layer::Mark;
    let fit = rows.canvas.expect("a canvas layer has a fitted view");
    let scale = fit.scale();
    let mut drawn = match mark {
        Mark::Symbol(_) => symbols(rows)?,
        Mark::Line(line) => lines(rows, line.orient)?,
        Mark::Rule(_) => rules(rows)?,
        Mark::Text(text) => texts(rows, TextFormat::of(text))?,
        Mark::Path(_) => paths(rows)?,
        // The image loader needs the final size when it requests a URL.
        Mark::Image(_) => return images(rows),
        // The geometry and the lengths of a shape scale together, where the pass below scales the
        // outlines of paths and leaves the places of symbols.
        Mark::Shape(_) => {
            let (scale, translate) = fit.affine();
            return crate::geo::canvas_shapes(rows, scale, translate);
        }
        Mark::Rect(_) => {
            let axis_span = |first, second, extent, axis: usize| -> Result<_> {
                let Some(lengths) = rows.numbers(extent)? else {
                    return span(rows, first, second, rows.size[axis]);
                };
                let start = rows.position(first)?;
                let mut end = Vec::with_capacity(rows.len());
                for i in 0..rows.len() {
                    let length = at(&lengths, i);
                    if !length.is_finite() || length < 0. {
                        return Err(ChartError::Invalid {
                            path: rows.name.clone(),
                            reason: format!(
                                "a canvas rectangle needs a finite nonnegative `{}`",
                                extent.field_name()
                            ),
                        }
                        .into());
                    }
                    end.push(at(&start, i) + length * scale);
                }
                Ok((start, ScalarOrArray::new_array(end)))
            };
            let x = axis_span(Channel::X, Channel::X2, Channel::Width, 0)?;
            let y = axis_span(Channel::Y, Channel::Y2, Channel::Height, 1)?;
            rect_mark(
                rows,
                x,
                y,
                style_number(rows.style, Property::Inset) * scale,
            )?
        }
    };
    if scale == 1. {
        return Ok(drawn);
    }
    let length = |v: &f32| v * scale;
    for item in &mut drawn {
        match &mut item.mark {
            SceneMark::Rect(m) => {
                m.corner_radius = m.corner_radius.map(length);
                m.stroke_width = m.stroke_width.map(length);
            }
            SceneMark::Symbol(m) => {
                m.stroke_width = m.stroke_width.map(length);
                m.size = m.size.map(|v| v * scale * scale);
            }
            SceneMark::Rule(m) => {
                m.stroke_width = m.stroke_width.map(length);
                if let Some(dash) = &mut m.stroke_dash {
                    *dash = dash.map(|d| d.iter().map(length).collect());
                }
            }
            SceneMark::Line(m) => {
                m.stroke_width *= scale;
                for d in m.stroke_dash.iter_mut().flatten() {
                    *d *= scale;
                }
            }
            SceneMark::Path(m) => {
                m.stroke_width = m.stroke_width.map(length);
                m.transform = m
                    .transform
                    .map(|t| PathTransform::scale(scale, scale).then(t));
            }
            SceneMark::Text(m) => {
                let m = Arc::make_mut(m);
                m.font_size = m.font_size.map(length);
                m.width = m.width.map(|w| match w {
                    LabelWidth::Auto => LabelWidth::Auto,
                    LabelWidth::Fixed(w) => LabelWidth::Fixed(length(w)),
                    LabelWidth::Max(w) => LabelWidth::Max(length(w)),
                });
                m.line_height = m.line_height.map(|h| match h {
                    LabelLineHeight::Auto => LabelLineHeight::Auto,
                    LabelLineHeight::Relative(r) => LabelLineHeight::Relative(*r),
                    LabelLineHeight::Fixed(h) => LabelLineHeight::Fixed(length(h)),
                });
            }
            _ => unreachable!("a canvas mark draws one of the supported primitives"),
        }
    }
    Ok(drawn)
}
