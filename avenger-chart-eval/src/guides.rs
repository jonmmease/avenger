//! The guides of a chart: an axis of each position scale that has one in each of its plots, the
//! legends and colorbars of the other scales, the titles of plots, concats, and wraps, the
//! attribution of each plot, and the facets of concats and wraps, each configured from the
//! computed styles of its nodes and the content fields of the format.

use std::{collections::HashMap, num::NonZeroUsize, sync::Arc};

use arrow::{
    array::{ArrayRef, AsArray, Float64Array},
    compute::cast,
    datatypes::DataType,
};
use avenger_chart::{
    layer::MarkType,
    proto::{self, encoding, CalendarUnit, Channel},
    resolve::{scale_channel, Resolved, ScaleGroup},
    Chart,
};
use avenger_color::ColorOrGradient;
use avenger_common::{
    pattern::PatternFills,
    types::{SymbolShape, TextAlign, TextBaseline, TextSyntaxMode},
    value::ScalarOrArray,
};
use avenger_guides::{
    attribution::{Attribution, AttributionAlign, AttributionConfig},
    axis::{Axis, AxisConfig, AxisStyle, AxisTickInterval, AxisTicks, NestedBandAxisLevelConfig},
    facet::{FacetGuide, FacetGuideConfig, FacetGuidePart, FacetGuideStyle},
    label_variant::{vary_labels, LabelVariant},
    legend::{
        Colorbar, ColorbarConfig, Legend, LegendConfig, LegendLayout, LegendStyle, LegendSwatches,
        LegendWrap, LineSwatches, SymbolSwatches,
    },
    title::{Title, TitleAlign, TitleConfig, TitleTextStyle},
    BackgroundStyle, GuideSide, TextBox,
};
use avenger_scales::scales::{
    coerce::Coercer, domain_summary::SummaryKind, fitting::FittingScale, ConfiguredScale,
};
use avenger_style::{Computed, ComputedStyle, ComputedStyles, Paint, Property};
use avenger_typst_label::{
    bind, escape_text, LabelEngine, LabelLineHeight, LabelValue, LabelValues,
};

use crate::{
    marks::{font_family, font_style, font_weight},
    style::{color as style_color, number as style_number},
    style::{
        inline::{AxisNodes, FacetNodes},
        tree::{owner_path, GuideNodes, StyleNodes},
    },
    EvalError,
};

type Result<T> = std::result::Result<T, EvalError>;

/// The axis of a position scale group, on its side of the plot.
pub(crate) struct AxisGuide {
    /// The position of the group in `Resolved::scales`.
    pub(crate) group: usize,
    /// The plots that can share this axis, within the scale group.
    pub(crate) alignment: usize,
    pub(crate) side: GuideSide,
    pub(crate) axis: Axis,
    /// Whether the axis draws grid lines across the plot.
    pub(crate) grid: bool,
    /// The computed `offset` of its `axis` node: its distance from the plot.
    pub(crate) offset: f32,
    /// What its title draws, so equal titles of different scales collapse and merge.
    pub(crate) title_key: String,
    /// Its title and its configuration, from which it rebuilds to show a view.
    title: String,
    config: AxisConfig,
    /// The domain of the view that it shows, or `None` for the fitted domain.
    pub(crate) view: Option<ArrayRef>,
    /// The revision of what it shows, which the content keys of its slabs hold, so the layout
    /// measures it again when it shows a new view.
    pub(crate) revision: u64,
}

impl AxisGuide {
    /// Shows `view`, a scale whose domain replaces the fitted domain of `fitting`, or the fitted
    /// domain without one, at `revision`. An axis of categories shows no view.
    pub(crate) fn set_view(
        &mut self,
        view: Option<&ConfiguredScale>,
        fitting: &FittingScale,
        revision: u64,
        engine: &LabelEngine,
    ) -> Result<()> {
        let fitting = view.map_or_else(|| fitting.clone(), |view| fitting.with_view(view));
        self.axis = Axis::continuous(fitting, &self.title, &self.config, engine)?;
        self.view = view.map(|view| view.domain().clone());
        self.revision = revision;
        Ok(())
    }
}

/// A legend or a colorbar.
pub(crate) enum LegendGuide {
    Legend(Box<Legend>),
    Colorbar(Box<Colorbar>),
}

/// A legend or a colorbar on its side of the plot, with the longest length of a colorbar.
pub(crate) struct LegendSlot {
    /// The position of its first scale group in `Resolved::scales`, whose owner holds it.
    pub(crate) group: usize,
    pub(crate) guide: LegendGuide,
    pub(crate) side: GuideSide,
    pub(crate) max_length: Option<f32>,
    /// The computed `offset` of its `legend` node: its distance from the axes of the plot, and from
    /// the legend before it on its side.
    pub(crate) offset: f32,
}

/// The title of a plot, a concat, or a wrap on its side, with its distance from what stands inside
/// it.
pub(crate) struct TitleGuide {
    pub(crate) title: Title,
    pub(crate) side: GuideSide,
    pub(crate) offset: f32,
}

/// A plot's attribution on its side, with its distance from what stands inside it.
pub(crate) struct AttributionGuide {
    pub(crate) attribution: Attribution,
    pub(crate) side: GuideSide,
    pub(crate) offset: f32,
}

/// The guides that a plot shows: its axes, in the order of its position groups, the legends of its
/// scales, and its attribution.
#[derive(Default)]
pub(crate) struct PlotGuides {
    /// Positions in `Guides::axes`.
    pub(crate) axes: Vec<usize>,
    /// Positions in `Guides::legends`.
    pub(crate) legends: Vec<usize>,
    /// The position of its attribution in `Guides::attributions`.
    pub(crate) attribution: Option<usize>,
}

/// The title and the labels of a facet: the facet guide of a concat over the values of its
/// children, which the concat's slabs hold, or of a child of a wrap over its one value, which the
/// child's slabs hold.
pub(crate) struct FacetSlot {
    pub(crate) guide: FacetGuide,
    pub(crate) side: GuideSide,
    /// The path of the node whose slabs hold the guide.
    pub(crate) host: String,
    /// The paths of the nodes that the labels label, in the order of the values.
    pub(crate) children: Vec<String>,
    /// The name of the guide's tags: the facet's column for the guide of a concat, so the facets
    /// of one column collapse, and the path of the wrap for the guides of its children, whose
    /// titles merge on the wrap.
    pub(crate) name: String,
    /// The path of the node that declares the rules of the guide's tags: the innermost node that
    /// holds every facet of the column, or the wrap.
    pub(crate) owner: String,
    /// Whether the guide labels a child of a wrap.
    pub(crate) wrap: bool,
}

/// The parts of a facet, in the order of their slabs from the children.
pub(crate) const FACET_PARTS: [FacetGuidePart; 2] = [FacetGuidePart::Labels, FacetGuidePart::Title];

/// The prepared guides of a chart. A guide of a scale that several plots share is prepared once,
/// and each plot shows it.
pub(crate) struct Guides {
    pub(crate) axes: Vec<AxisGuide>,
    pub(crate) legends: Vec<LegendSlot>,
    pub(crate) titles: Vec<TitleGuide>,
    /// The title of each plot, concat, and wrap that has one, by its path.
    pub(crate) title_of: HashMap<String, usize>,
    pub(crate) attributions: Vec<AttributionGuide>,
    /// The guides of each plot, in the order of `Tree::plots`.
    pub(crate) plots: Vec<PlotGuides>,
    pub(crate) facets: Vec<FacetSlot>,
}

/// What the guides read: the chart, its models, its style nodes and their computed styles, the
/// fitting scale of each position group, and the scale of each other group.
pub(crate) struct GuideInputs<'a> {
    pub(crate) chart: &'a Chart,
    pub(crate) resolved: &'a Resolved<'a>,
    pub(crate) nodes: &'a StyleNodes,
    pub(crate) styles: &'a ComputedStyles,
    pub(crate) engine: &'a LabelEngine,
    /// The fitting scale of each position group, by its position in `Resolved::scales`.
    pub(crate) positions: &'a [Option<FittingScale>],
    /// The scale of each non-position group, by its position in `Resolved::scales`.
    pub(crate) scales: &'a [Option<ConfiguredScale>],
    /// The kind of fit of each group, by its position in `Resolved::scales`.
    pub(crate) kinds: &'a [avenger_chart::FitKind],
    /// The lumps of each group whose members read columns of lumps, by its position in
    /// `Resolved::scales`.
    pub(crate) lumps: &'a [Option<crate::lumps::Lumps>],
}

// ---------------------------------------------------------------------------------------------
// Computed styles

/// The computed color of `property` of a node as a paint: a color, or transparent for none.
pub(crate) fn paint_color(style: &ComputedStyle, property: Property) -> [f32; 4] {
    match style.paint(property) {
        Paint::Color(color) => color,
        Paint::None => [0.0, 0.0, 0.0, 0.0],
    }
}

/// The values and the variants of the labels of a band or a point axis of the scale group `group`
/// with the label nodes `label` and `variants`: those of its lumps, with the labels of the Other
/// group and the NULL category in the styles of their variant nodes, or for an axis whose label
/// has a `null` node, those of the NULL category alone, in the type of the group's values, or
/// `None`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn category_labels(
    chart: &Chart,
    resolved: &avenger_chart::resolve::Resolved,
    group: &ScaleGroup,
    lumps: Option<&crate::lumps::Lumps>,
    label: avenger_style::NodeId,
    variants: crate::variants::Variants,
    styles: &avenger_style::ComputedStyles,
    tick_format: &str,
    engine: &LabelEngine,
) -> Result<Option<avenger_guides::axis::CategoryLabels>> {
    use crate::variants::Variant;
    let variant =
        |of: Variant| (variants.node(of)).map(|node| label_variant(&styles[label], &styles[node]));
    if let Some(lumps) = lumps {
        let labels = lumps.category_labels(
            tick_format,
            variant(Variant::Other),
            variant(Variant::Null),
            engine,
        )?;
        return Ok(Some(labels));
    }
    let (Some(null), Some(data_type)) = (
        variant(Variant::Null),
        crate::style::tree::values_type(chart, resolved, group),
    ) else {
        return Ok(None);
    };
    let categories = arrow::array::new_null_array(&data_type, 1);
    let values = avenger_guides::axis::category_values(&categories, vec![LabelValue::None]);
    Ok(Some(avenger_guides::axis::CategoryLabels {
        categories,
        values,
        variants: vec![Some(null)],
    }))
}

/// How the text style of `other`, the variant node of a guide's `label`, differs from `label`'s.
pub(crate) fn label_variant(label: &ComputedStyle, other: &ComputedStyle) -> LabelVariant {
    fn differs<T: PartialEq>(label: T, other: T) -> Option<T> {
        (label != other).then_some(other)
    }
    let italic = |style: &ComputedStyle| style.keyword(Property::FontStyle) == Some("italic");
    LabelVariant {
        color: differs(text_color(label), text_color(other)),
        font_family: differs(font_family(label), font_family(other)),
        font_size: differs(label.font_size(), other.font_size()),
        font_weight: differs(font_weight(label), font_weight(other)),
        italic: differs(italic(label), italic(other)),
    }
}

/// The computed text color of a node: its `fill`, which `auto` makes its `color`.
pub(crate) fn text_color(style: &ComputedStyle) -> [f32; 4] {
    match style.paint(Property::Fill) {
        Paint::None => style_color(style, Property::Color),
        _ => paint_color(style, Property::Fill),
    }
}

/// The box that a guide's label or title lays out its lines in, from the computed `max-width`,
/// `white-space`, `max-lines`, `text-overflow`, and `line-height` of its node, as a text mark
/// reads them: lines wrap at the width unless `white-space` is `nowrap`, and a `line-height`
/// number multiplies the font size.
pub(crate) fn text_box(style: &ComputedStyle) -> TextBox {
    let max_width = style.number(Property::MaxWidth);
    TextBox {
        max_width,
        wrap: max_width.is_some() && style.keyword(Property::WhiteSpace) != Some("nowrap"),
        max_lines: (style.integer(Property::MaxLines))
            .and_then(|lines| NonZeroUsize::new(lines as usize)),
        ellipsis: style.keyword(Property::TextOverflow) == Some("ellipsis"),
        line_height: match style.get(Property::LineHeight) {
            Computed::Number(distance) => LabelLineHeight::Fixed(*distance),
            Computed::Ratio(factor) => LabelLineHeight::Fixed(factor * style.font_size()),
            _ => LabelLineHeight::Auto,
        },
    }
}

pub(crate) fn side(style: &ComputedStyle) -> GuideSide {
    match style.keyword(Property::Orient) {
        Some("top" | "top-left" | "top-right") => GuideSide::Top,
        Some("left") => GuideSide::Left,
        Some("right") => GuideSide::Right,
        _ => GuideSide::Bottom,
    }
}

/// The opposite side, along which a second axis of a direction stands.
fn opposite(side: GuideSide) -> GuideSide {
    match side {
        GuideSide::Top => GuideSide::Bottom,
        GuideSide::Bottom => GuideSide::Top,
        GuideSide::Left => GuideSide::Right,
        GuideSide::Right => GuideSide::Left,
    }
}

/// The computed background of a box: its `background`, its border when it shows, its radius, and
/// its padding.
fn background(style: &ComputedStyle) -> BackgroundStyle {
    let border = style
        .keyword(Property::BorderStyle)
        .is_some_and(|line| line != "none")
        && style_number(style, Property::BorderWidth) > 0.0;
    BackgroundStyle {
        fill: ColorOrGradient::Color(style_color(style, Property::Background)),
        stroke: border
            .then(|| style.color(Property::BorderColor))
            .flatten()
            .map(ColorOrGradient::Color),
        corner_radius: style_number(style, Property::BorderRadius),
        padding: style_number(style, Property::PaddingTop),
    }
}

/// The computed `offset` of a guide: its distance from what stands inside it.
fn offset(style: &ComputedStyle) -> f32 {
    style_number(style, Property::Offset)
}

pub(crate) fn visible(style: &ComputedStyle) -> bool {
    !style.is_hidden()
}

/// The syntax of a title: a `Title` with a text, which the producer writes, reads its syntax, Typst
/// markup when it is unset, and a title from the data, such as the titles of an axis's encodings or
/// a facet's column, has no `Title`, or one without a text, and is plain.
pub(crate) fn title_syntax(title: Option<&proto::Title>) -> TextSyntaxMode {
    let Some(title) = authored(title) else {
        return TextSyntaxMode::Plain;
    };
    match proto::TextSyntax::try_from(title.syntax).unwrap_or_default() {
        proto::TextSyntax::Plain => TextSyntaxMode::Plain,
        proto::TextSyntax::PlainLines => TextSyntaxMode::PlainLines,
        proto::TextSyntax::Typst | proto::TextSyntax::Unspecified => TextSyntaxMode::TypstMarkup,
    }
}

// ---------------------------------------------------------------------------------------------
// Titles of scales

/// The default title of a scale group's guide: the distinct titles of the encodings of its
/// members, in tree order, joined by `, `, where a column's title is its name.
fn default_title(resolved: &Resolved, group: &ScaleGroup, columns: bool) -> String {
    let mut titles: Vec<String> = Vec::new();
    for member in &group.members {
        // A layer that fits no scale leaves the guide of the scale as the other layers give it.
        if scale_channel(member.channel) != member.channel || !member.fits {
            continue;
        }
        let Some(encoding) = resolved.tree.layers[member.layer]
            .mark
            .encoding(member.channel)
        else {
            continue;
        };
        let title = match (&encoding.title, &encoding.kind) {
            (Some(title), _) => title.clone(),
            (None, Some(encoding::Kind::DirectField(name) | encoding::Kind::ScaledField(name)))
                if columns =>
            {
                name.clone()
            }
            _ => String::new(),
        };
        if !title.is_empty() && !titles.contains(&title) {
            titles.push(title);
        }
    }
    titles.join(", ")
}

/// The title of a guide: its own text, or without one, the default title of its scale.
fn guide_title(title: Option<&proto::Title>, default: impl FnOnce() -> String) -> String {
    match authored(title) {
        Some(title) => title.text.clone(),
        None => default(),
    }
}

/// `title` when it has a text, which the producer writes, and not only styles the title that a
/// part gives.
pub(crate) fn authored(title: Option<&proto::Title>) -> Option<&proto::Title> {
    title.filter(|title| !title.text.is_empty())
}

// ---------------------------------------------------------------------------------------------
// Axes

fn axis_spec(group: &ScaleGroup) -> proto::Axis {
    group.axis.clone().unwrap_or_default()
}

/// The values that an axis or a colorbar marks in place of the scale's ticks: a list of values, or
/// a step.
#[derive(Clone, Copy)]
pub(crate) enum SpecTicks<'a> {
    Values(&'a proto::ValueRef),
    Step(&'a proto::ValueStep),
}

impl<'a> SpecTicks<'a> {
    pub(crate) fn of_axis(axis: &'a proto::Axis) -> Option<Self> {
        use proto::axis::ValuePlacement;
        match axis.value_placement.as_ref()? {
            ValuePlacement::Values(values) => Some(SpecTicks::Values(values)),
            ValuePlacement::ValueStep(step) => Some(SpecTicks::Step(step)),
            ValuePlacement::ValueCount(_) => None,
        }
    }

    fn of_legend(legend: &'a proto::Legend) -> Option<Self> {
        use proto::legend::ValuePlacement;
        match legend.value_placement.as_ref()? {
            ValuePlacement::Values(values) => Some(SpecTicks::Values(values)),
            ValuePlacement::ValueStep(step) => Some(SpecTicks::Step(step)),
            ValuePlacement::ValueCount(_) => None,
        }
    }
}

/// The ticks of `spec` in place of the scale's: a list of values, or a start and a step, of
/// numbers or of calendar units.
fn ticks(chart: &Chart, spec: Option<SpecTicks>) -> Option<AxisTicks> {
    match spec? {
        SpecTicks::Values(values) => Some(AxisTicks::Values(chart.list_elements(values))),
        SpecTicks::Step(step) => {
            let start = step.start.as_ref().map(|start| chart.value(start));
            match step.interval() {
                CalendarUnit::Unspecified => {
                    Some(AxisTicks::StartStep(AxisTickInterval::Numeric {
                        start: start.and_then(start_number).unwrap_or(0.0),
                        step: step.step,
                    }))
                }
                unit => {
                    let count = step.step as i64;
                    let civil = i32::try_from(count).unwrap_or(i32::MAX);
                    let (months, days, nanos) = match unit {
                        CalendarUnit::Month => (civil, 0, 0),
                        CalendarUnit::Day => (0, civil, 0),
                        _ => (0, 0, count.saturating_mul(1_000_000)),
                    };
                    Some(AxisTicks::StartStep(AxisTickInterval::Temporal {
                        start_millis: start.and_then(start_millis).unwrap_or(0),
                        months,
                        days,
                        nanos,
                    }))
                }
            }
        }
    }
}

/// The number of `start`, a value of one element, as a number.
fn start_number(start: &ArrayRef) -> Option<f64> {
    let number = cast(start, &DataType::Float64).ok()?;
    let number = number.as_primitive::<arrow::datatypes::Float64Type>();
    number.iter().next().flatten()
}

/// The instant of `start`, a date or a timestamp of one element, in milliseconds since the Unix
/// epoch.
fn start_millis(start: &ArrayRef) -> Option<i64> {
    use arrow::datatypes::{Date64Type, TimeUnit, TimestampMillisecondType};
    let millis = match start.data_type() {
        DataType::Date32 | DataType::Date64 => {
            let dates = cast(start, &DataType::Date64).ok()?;
            let dates = dates.as_primitive::<Date64Type>();
            dates.iter().next().flatten()
        }
        DataType::Timestamp(_, zone) => {
            let instants = cast(
                start,
                &DataType::Timestamp(TimeUnit::Millisecond, zone.clone()),
            )
            .ok()?;
            let instants = instants.as_primitive::<TimestampMillisecondType>();
            instants.iter().next().flatten()
        }
        _ => None,
    };
    millis
}

/// The style of an axis's parts from their computed styles.
#[allow(clippy::too_many_arguments)]
pub(crate) fn axis_style(
    chart: &Chart,
    axis: &ComputedStyle,
    title: &ComputedStyle,
    label: &ComputedStyle,
    tick: &ComputedStyle,
    rule: &ComputedStyle,
    grid: Option<&ComputedStyle>,
    spec_ticks: Option<SpecTicks>,
    title_syntax: TextSyntaxMode,
) -> AxisStyle {
    let label_align = match label.keyword(Property::TextAlign) {
        Some("start") => Some(TextAlign::Left),
        Some("center") => Some(TextAlign::Center),
        Some("end") => Some(TextAlign::Right),
        _ => None,
    };
    let label_baseline = match label.keyword(Property::VerticalAlign) {
        Some("top") => Some(TextBaseline::Top),
        Some("middle") => Some(TextBaseline::Middle),
        Some("alphabetic") => Some(TextBaseline::Alphabetic),
        Some("bottom") => Some(TextBaseline::Bottom),
        _ => None,
    };
    let ticks_shown = visible(tick);
    let mut style = AxisStyle {
        value_count: axis.number(Property::ValueCount).map(f64::from),
        value_spacing: axis.number(Property::ValueSpacing),
        // `value-thinning: true` thins the explicit ticks of the spec, such as `Axis.values`, to
        // the axis's length.
        value_thinning: axis.boolean(Property::ValueThinning).unwrap_or(false),
        ticks: ticks(chart, spec_ticks),
        tick_length: match ticks_shown {
            true => style_number(tick, Property::Length),
            false => 0.0,
        },
        tick_color: paint_color(tick, Property::Stroke),
        labels_visible: visible(label),
        // `auto` draws the thinnest labels that keep apart, horizontal, slanted at 315 degrees, or
        // turned to 270 degrees.
        label_angle: label.number(Property::Angle).unwrap_or(0.0),
        label_angles: match label.keyword(Property::Angle) {
            Some("auto") => vec![0.0, 315.0, 270.0],
            _ => Vec::new(),
        },
        label_align,
        label_baseline,
        label_color: text_color(label),
        label_font_family: font_family(label),
        label_font_size: label.font_size(),
        label_font_weight: font_weight(label),
        label_box: text_box(label),
        title_visible: visible(title),
        title_syntax,
        title_color: text_color(title),
        title_font_family: font_family(title),
        title_font_size: title.font_size(),
        title_font_weight: font_weight(title),
        title_box: text_box(title),
        title_margin: Some(style_number(title, Property::Margin)),
        domain_color: match visible(rule) {
            true => paint_color(rule, Property::Stroke),
            false => [0.0; 4],
        },
        ..AxisStyle::default()
    };
    if let Some(grid) = grid {
        style.grid_color = paint_color(grid, Property::Stroke);
        style.grid_width = style_number(grid, Property::StrokeWidth);
    }
    // `parity` and `greedy` both keep an even pattern of labels apart.
    style.label_thinning = match label.keyword(Property::Overlap) {
        Some("none") => avenger_guides::axis::LabelThinning::None,
        _ => avenger_guides::axis::LabelThinning::Stride,
    };
    style
}

/// The axes of the position groups that have one, with the side of each from the computed
/// `orient` of its `axis` node. A second axis of a direction whose side meets the first's stands
/// on the other side, and draws no grid lines.
fn axes(inputs: &GuideInputs) -> Result<(Vec<AxisGuide>, Vec<Vec<usize>>)> {
    let mut axes: Vec<AxisGuide> = Vec::new();
    let mut plots: Vec<Vec<usize>> = vec![Vec::new(); inputs.resolved.tree.plots.len()];
    for (plot_index, plot_axes) in plots.iter_mut().enumerate() {
        // The axes of the plot so far, by channel and side.
        let mut seen: Vec<(Channel, GuideSide)> = Vec::new();
        for (index, group) in inputs.resolved.scales.iter().enumerate() {
            let Some(alignment) = group
                .alignments
                .iter()
                .position(|a| a.plots.binary_search(&plot_index).is_ok())
            else {
                continue;
            };
            let Some(Some(GuideNodes::Axis(nodes))) = inputs.nodes.guides.get(index) else {
                continue;
            };
            let Some(Some(fitting)) = inputs.positions.get(index) else {
                continue;
            };
            // `display: none` on the axis hides its parts and its grid lines.
            if inputs.styles[nodes.axis].is_hidden() {
                continue;
            }
            // The second scale of a channel in a plot has its axis on the other side.
            let mut side = side(&inputs.styles[nodes.axis]);
            let first = seen.iter().find(|(channel, _)| *channel == group.channel);
            let second = first.is_some();
            if first.is_some_and(|(_, first)| *first == side) {
                side = opposite(side);
            }
            seen.push((group.channel, side));
            let existing = (axes.iter()).position(|axis| {
                axis.group == index && axis.alignment == alignment && axis.side == side
            });
            let axis = match existing {
                Some(axis) => axis,
                None => {
                    let inset = inputs.resolved.tree.plots[plot_index].inset(group.channel);
                    let fitting = fitting.clone().with_inset(inset);
                    axes.push(axis(
                        inputs, index, alignment, nodes, &fitting, side, second,
                    )?);
                    axes.len() - 1
                }
            };
            plot_axes.push(axis);
        }
    }
    Ok((axes, plots))
}

/// The axis of `alignment` in group `index`, on `side`, which is the second axis of its
/// channel in its plot when `second` holds, without grid lines.
fn axis(
    inputs: &GuideInputs,
    index: usize,
    alignment: usize,
    nodes: &AxisNodes,
    fitting: &FittingScale,
    side: GuideSide,
    second: bool,
) -> Result<AxisGuide> {
    {
        let styles = inputs.styles;
        let group = &inputs.resolved.scales[index];
        let spec = axis_spec(group);
        let grid = visible(&styles[nodes.grid]) && !second;
        let title_syntax = title_syntax(spec.title.as_ref());
        let mut style = axis_style(
            inputs.chart,
            &styles[nodes.axis],
            &styles[nodes.title],
            &styles[nodes.label],
            &styles[nodes.tick],
            &styles[nodes.rule],
            Some(&styles[nodes.grid]),
            SpecTicks::of_axis(&spec),
            title_syntax,
        );
        // The key axis of bars of bins ticks at the edges of the bins, unless the spec or the
        // styles give its ticks or their count.
        if style.ticks.is_none() && style.value_count.is_none() {
            if let Some(edges) = crate::bins::edges(inputs.resolved, index, inputs.kinds) {
                style.ticks = Some(edges);
                style.value_thinning = true;
            }
        }
        let labels = spec.labels.as_ref();
        let tick_format = labels.map_or_else(String::new, |labels| labels.format.clone());
        style.category_labels = category_labels(
            inputs.chart,
            inputs.resolved,
            group,
            inputs.lumps[index].as_ref(),
            nodes.label,
            nodes.variants,
            styles,
            &tick_format,
            inputs.engine,
        )?;
        let config = AxisConfig {
            side,
            tick_format,
            tick_label: labels
                .map(|labels| labels.markup.clone())
                .filter(|markup| !markup.is_empty()),
            style,
        };
        let nested = matches!(group.spec.r#type, Some(proto::scale::Type::NestedBand(_)));
        let title = guide_title(spec.title.as_ref(), || {
            default_title(inputs.resolved, group, !nested)
        });
        let engine = inputs.engine;
        // The axis follows the scale's implementation, so a custom scale of categories draws
        // the axis of the categories of its kind.
        let axis = match fitting.scale().scale_impl.scale_type() {
            "band" => Axis::band(fitting.clone(), &title, &config, engine)?,
            "point" => Axis::point(fitting.clone(), &title, &config, engine)?,
            "nested_band" => {
                let leaf_position = nodes.levels.len().saturating_sub(1);
                let auto_hide_leaf = leaf_position > 0
                    && styles[nodes.levels[leaf_position].1].keyword(Property::Display)
                        == Some("auto")
                    && leaf_encoded_by_visible_legend(inputs, group, leaf_position);
                let levels: Vec<NestedBandAxisLevelConfig> = (nodes.levels.iter())
                    .enumerate()
                    .map(|(position, (_, label))| {
                        let message = spec.levels.get(position);
                        let title = message.and_then(|level| level.title.clone());
                        let is_visible = if position == leaf_position && auto_hide_leaf {
                            false
                        } else {
                            visible(&styles[*label])
                        };
                        NestedBandAxisLevelConfig {
                            visible: is_visible,
                            // An empty title leaves the level out of the axis's title.
                            title_visible: title.as_deref() != Some(""),
                            title: title.filter(|title| !title.is_empty()),
                            // `auto` takes the angle of the axis's labels at the innermost
                            // visible level, and 0 at the levels outside it.
                            label_angle: styles[*label].number(Property::Angle),
                            tick_format: (message.and_then(|level| level.labels.as_ref()))
                                .map(|labels| labels.format.clone())
                                .filter(|format| !format.is_empty()),
                        }
                    })
                    .collect();
                Axis::nested_band(fitting.clone(), &title, &levels, &config, engine)?
            }
            _ => Axis::continuous(fitting.clone(), &title, &config, engine)?,
        };
        Ok(AxisGuide {
            group: index,
            alignment,
            side,
            axis,
            grid,
            offset: offset(&styles[nodes.axis]),
            // Equal titles can merge across scales within a frame.
            title_key: if group.alignments.len() == 1 {
                format!("{side:?} {title}")
            } else {
                format!("{side:?} {:?} {title}", group.alignments[alignment].owner)
            },
            title,
            config,
            view: None,
            revision: 0,
        })
    }
}

/// Whether the leaf level of a nested band scale group is also encoded by a visible discrete
/// symbol legend on the same layer, making the leaf's axis labels redundant.
fn leaf_encoded_by_visible_legend(
    inputs: &GuideInputs,
    group: &ScaleGroup,
    leaf_level: usize,
) -> bool {
    if leaf_level == 0 {
        return false;
    }
    for member in &group.members {
        if !member.fits || scale_channel(member.channel) != member.channel {
            continue;
        }
        let layer = &inputs.resolved.tree.layers[member.layer];
        let Some(encoding::Kind::ScaledField(struct_col_name)) = layer
            .mark
            .encoding(member.channel)
            .and_then(|encoding| encoding.kind.as_ref())
        else {
            continue;
        };
        let Some(raw_col) = layer.table.column_by_name(struct_col_name) else {
            continue;
        };
        let Some(struct_col) = unwrap_struct_column(raw_col) else {
            continue;
        };
        let Some(struct_arr) = struct_col.as_struct_opt() else {
            continue;
        };
        if struct_arr.num_columns() <= leaf_level {
            continue;
        }
        let leaf_field_name = struct_arr.fields()[leaf_level].name();
        let leaf_array = struct_arr.column(leaf_level);
        for (other_index, other_group) in inputs.resolved.scales.iter().enumerate() {
            if !matches!(
                other_group.channel,
                Channel::Color
                    | Channel::Fill
                    | Channel::Stroke
                    | Channel::Pattern
                    | Channel::Shape
                    | Channel::StrokeDasharray
            ) {
                continue;
            }
            let visible_legend = matches!(
                inputs.nodes.guides.get(other_index),
                Some(Some(GuideNodes::Legend(legend_nodes)))
                    if !inputs.styles[legend_nodes.legend].is_hidden()
            );
            if !visible_legend {
                continue;
            }
            let discrete = inputs
                .scales
                .get(other_index)
                .and_then(Option::as_ref)
                .is_some_and(|scale| {
                    scale.scale_impl.summary_kind() == Some(SummaryKind::Categories)
                });
            if !discrete {
                continue;
            }
            for other_member in &other_group.members {
                if !other_member.fits || other_member.layer != member.layer {
                    continue;
                }
                let Some(encoding::Kind::ScaledField(legend_col_name)) = layer
                    .mark
                    .encoding(other_member.channel)
                    .and_then(|encoding| encoding.kind.as_ref())
                else {
                    continue;
                };
                let Some(legend_array) = layer.table.column_by_name(legend_col_name) else {
                    continue;
                };
                let matched = if layer.table.num_rows() == 0 {
                    leaf_field_name == legend_col_name
                } else {
                    same_leaf_values(leaf_array, legend_array)
                };
                if matched {
                    return true;
                }
            }
        }
    }
    false
}

/// Unwraps a struct column, casting a dictionary-encoded struct column to its value type.
fn unwrap_struct_column(column: &ArrayRef) -> Option<ArrayRef> {
    if column.as_struct_opt().is_some() {
        return Some(column.clone());
    }
    if let DataType::Dictionary(_, value_type) = column.data_type() {
        if matches!(value_type.as_ref(), DataType::Struct(_)) {
            return cast(column, value_type).ok();
        }
    }
    None
}

/// Unwraps a dictionary-encoded array to its value type, falling back to the original array.
fn unwrap_dictionary(array: &ArrayRef) -> ArrayRef {
    if let DataType::Dictionary(_, value_type) = array.data_type() {
        if let Ok(unwrapped) = cast(array, value_type) {
            return unwrapped;
        }
    }
    array.clone()
}

/// Unwraps a `{key, label}` (or `{label, key}`) labeled path component struct, including
/// dictionary-encoded wrappers, to its `key` column.
fn unwrap_labeled_key(array: &ArrayRef) -> ArrayRef {
    let array = unwrap_dictionary(array);
    if let Some(struct_arr) = array.as_struct_opt() {
        if struct_arr.fields().len() == 2 && struct_arr.column_by_name("label").is_some() {
            if let Some(key) = struct_arr.column_by_name("key") {
                return unwrap_dictionary(key);
            }
        }
    }
    array
}

/// Whether a nested path's leaf column matches a legend channel's column, supporting `{key, label}`
/// and `{label, key}` labeled path components, dictionary-encoded arrays, and string array
/// encodings (`Utf8`, `LargeUtf8`, `Utf8View`).
fn same_leaf_values(leaf: &ArrayRef, legend: &ArrayRef) -> bool {
    if leaf.as_ref() == legend.as_ref() {
        return true;
    }
    let leaf = unwrap_labeled_key(leaf);
    let legend = unwrap_labeled_key(legend);
    normalized_equal(&leaf, &legend)
}

fn normalized_equal(a: &ArrayRef, b: &ArrayRef) -> bool {
    let a = unwrap_dictionary(a);
    let b = unwrap_dictionary(b);
    if a.data_type() == b.data_type() {
        return a.as_ref() == b.as_ref();
    }
    let is_string = |dt: &DataType| {
        matches!(
            dt,
            DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View
        )
    };
    if is_string(a.data_type()) && is_string(b.data_type()) {
        let a = if *a.data_type() == DataType::Utf8 {
            a
        } else if let Ok(casted) = cast(&a, &DataType::Utf8) {
            casted
        } else {
            return false;
        };
        let b = if *b.data_type() == DataType::Utf8 {
            b
        } else if let Ok(casted) = cast(&b, &DataType::Utf8) {
            casted
        } else {
            return false;
        };
        return a.as_ref() == b.as_ref();
    }
    false
}

// ---------------------------------------------------------------------------------------------
// Legends

/// The swatch values of one channel of a legend's entries.
enum Swatch {
    Color(Vec<ColorOrGradient>),
    Fill(Vec<ColorOrGradient>),
    Stroke(Vec<ColorOrGradient>),
    Opacity(Vec<f32>),
    Size(Vec<f32>),
    StrokeWidth(Vec<f32>),
    Angle(Vec<f32>),
    Shape(Vec<String>),
    StrokeDash(Vec<Vec<f32>>),
    Pattern(PatternFills),
}

impl Swatch {
    /// Repeats the swatch of the last entry for one more entry, which the legend hides.
    fn repeat_last(&mut self) {
        fn repeat<T: Clone>(values: &mut Vec<T>) {
            if let Some(last) = values.last().cloned() {
                values.push(last);
            }
        }
        match self {
            Self::Color(values) | Self::Fill(values) | Self::Stroke(values) => repeat(values),
            Self::Opacity(values)
            | Self::Size(values)
            | Self::StrokeWidth(values)
            | Self::Angle(values) => repeat(values),
            Self::Shape(values) => repeat(values),
            Self::StrokeDash(values) => repeat(values),
            Self::Pattern(fills) => {
                let len = match fills.0.value() {
                    avenger_common::value::ScalarOrArrayValue::Array(values) => values.len(),
                    avenger_common::value::ScalarOrArrayValue::Scalar(_) => 1,
                };
                let mut values = fills.0.as_vec(len, None);
                values.push(None);
                *fills = PatternFills(ScalarOrArray::new_array(values));
            }
        }
    }
}

/// The values of `values` through `scale` as the swatch of `channel`, or `None` for a channel
/// that a swatch does not draw.
fn swatch(channel: Channel, scale: &ConfiguredScale, values: &ArrayRef) -> Result<Option<Swatch>> {
    let len = values.len();
    let numbers = || -> Result<Vec<f32>> { Ok(scale.scale_to_numeric(values)?.as_vec(len, None)) };
    let colors =
        || -> Result<Vec<ColorOrGradient>> { Ok(scale.scale_to_color(values)?.as_vec(len, None)) };
    Ok(Some(match channel {
        Channel::Color => Swatch::Color(colors()?),
        Channel::Fill => Swatch::Fill(colors()?),
        Channel::Stroke => Swatch::Stroke(colors()?),
        Channel::Opacity | Channel::FillOpacity | Channel::StrokeOpacity | Channel::Weight => {
            Swatch::Opacity(numbers()?)
        }
        Channel::Size => Swatch::Size(numbers()?),
        Channel::StrokeWidth => Swatch::StrokeWidth(numbers()?),
        Channel::Angle => Swatch::Angle(numbers()?),
        Channel::Shape => Swatch::Shape(scale.scale_to_string(values)?.as_vec(len, None)),
        Channel::StrokeDasharray => Swatch::StrokeDash(
            Coercer::default()
                .to_stroke_dash(&scale.scale(values)?)?
                .as_vec(len, None),
        ),
        Channel::Pattern => Swatch::Pattern(PatternFills(ScalarOrArray::new_array(
            scale.scale_to_pattern(values)?.as_vec(len, None),
        ))),
        _ => return Ok(None),
    }))
}

/// The label text of maps of values through the labels' markup, which reads their names, or the
/// `value` of each map without markup.
fn bound_text(values: Vec<LabelValues>, markup: &str) -> Result<(Vec<String>, TextSyntaxMode)> {
    if !markup.is_empty() {
        let text = (values.iter())
            .map(|values| bind(markup, values))
            .collect::<std::result::Result<_, _>>()?;
        return Ok((text, TextSyntaxMode::TypstMarkup));
    }
    let values = (values.into_iter())
        .map(|mut values| values.shift_remove("value").unwrap_or(LabelValue::None))
        .collect();
    label_text(values, "")
}

/// The label text of `values` through the labels' markup, where `#value` is the formatted value,
/// or the formatted values, as plain text unless one of them is markup.
fn label_text(values: Vec<LabelValue>, markup: &str) -> Result<(Vec<String>, TextSyntaxMode)> {
    if !markup.is_empty() {
        let text = (values.into_iter())
            .map(|value| bind(markup, &LabelValues::from([("value".into(), value)])))
            .collect::<std::result::Result<_, _>>()?;
        return Ok((text, TextSyntaxMode::TypstMarkup));
    }
    let any_markup = values
        .iter()
        .any(|value| matches!(value, LabelValue::Markup(_)));
    let text = (values.into_iter())
        .map(|value| match value {
            LabelValue::Markup(markup) => markup,
            LabelValue::Str(text) if any_markup => escape_text(&text),
            LabelValue::Str(text) => text,
            _ => String::new(),
        })
        .collect();
    let syntax = match any_markup {
        true => TextSyntaxMode::TypstMarkup,
        false => TextSyntaxMode::Plain,
    };
    Ok((text, syntax))
}

fn numbers(values: &ArrayRef) -> Result<Vec<f64>> {
    let values = cast(values, &DataType::Float64)?;
    Ok((values.as_any())
        .downcast_ref::<Float64Array>()
        .expect("a Float64 array")
        .iter()
        .flatten()
        .collect())
}

/// The entries of the legend of a scale: its categories, the bins of a quantize, a quantile, or a
/// threshold scale, or the ticks of another continuous scale at `value_count`, or the scale's
/// default count without one, with each entry's input to the scale and its label.
fn entries(
    scale: &ConfiguredScale,
    spec: &proto::Legend,
    value_count: Option<f64>,
    chart: &Chart,
    engine: &LabelEngine,
    lumps: Option<&crate::lumps::Lumps>,
) -> Result<(ArrayRef, Vec<String>, TextSyntaxMode)> {
    let labels = spec.labels.as_ref();
    let pattern = labels.map_or("", |labels| labels.format.as_str());
    let markup = labels.map_or("", |labels| labels.markup.as_str());
    let formatted = |values: &ArrayRef| -> Result<Vec<LabelValue>> {
        Ok(engine.format_array(values, pattern, scale.tick_precision_sharing())?)
    };
    let scale_type = scale.scale_impl.scale_type();
    match scale_type {
        "quantize" | "quantile" | "threshold" => {
            // The edges between bins, and for a quantize scale, the ends of its domain.
            let edges: Vec<f64> = match scale_type {
                "quantize" => {
                    let (low, high) = scale.numeric_interval_domain()?;
                    let bins = scale.range().len().max(1);
                    (0..=bins)
                        .map(|bin| low + (high - low) * bin as f64 / bins as f64)
                        .collect()
                }
                "quantile" => numbers(&scale.ticks(None)?)?,
                _ => numbers(scale.domain())?,
            };
            let edge_values: ArrayRef = Arc::new(Float64Array::from(edges.clone()));
            let (text, syntax) = label_text(formatted(&edge_values)?, markup)?;
            let between = |pair: &[String]| format!("{} – {}", pair[0], pair[1]);
            // Each bin's entry is the scale at a value inside it: its middle for a quantize
            // scale, and its start, or below the first edge, for the others.
            let (inside, labels): (Vec<f64>, Vec<String>) = if scale_type == "quantize" {
                (
                    edges
                        .windows(2)
                        .map(|pair| (pair[0] + pair[1]) / 2.0)
                        .collect(),
                    text.windows(2).map(between).collect(),
                )
            } else if let (Some(first), Some(last)) = (text.first(), text.last()) {
                let mut inside = vec![edges[0] - edges[0].abs().max(1.0)];
                inside.extend(&edges);
                let mut labels = vec![format!("< {first}")];
                labels.extend(text.windows(2).map(between));
                labels.push(format!("≥ {last}"));
                (inside, labels)
            } else {
                (vec![0.0], vec![String::new()])
            };
            let values: ArrayRef = Arc::new(Float64Array::from(inside));
            let values = cast(&values, scale.domain().data_type()).unwrap_or(values);
            Ok((values, labels, syntax))
        }
        _ if matches!(scale_type, "band" | "point" | "nested_band" | "ordinal") => {
            let values = scale.domain().clone();
            let label_values = match lumps {
                Some(lumps) => lumps.label_values(&values, pattern, engine)?,
                None => avenger_guides::axis::category_values(&values, formatted(&values)?),
            };
            let (labels, syntax) = bound_text(label_values, markup)?;
            Ok((values, labels, syntax))
        }
        _ => {
            let values = match &spec.value_placement {
                Some(proto::legend::ValuePlacement::Values(values)) => chart.list_elements(values),
                _ => scale.ticks(value_count)?,
            };
            let (labels, syntax) = label_text(formatted(&values)?, markup)?;
            Ok((values, labels, syntax))
        }
    }
}

/// The value of the constant encoding of `channel` of a mark, when it has no conditional values:
/// the value that every row of the layer draws.
fn constant_value<'c>(
    chart: &'c Chart,
    mark: &dyn avenger_chart::layer::MarkMessage,
    channel: Channel,
) -> Option<&'c ArrayRef> {
    let encoding = mark.encoding(channel)?;
    match &encoding.kind {
        Some(encoding::Kind::DirectValue(value)) if encoding.conditional.is_empty() => {
            Some(chart.value(value))
        }
        _ => None,
    }
}

fn constant_color(
    chart: &Chart,
    mark: &dyn avenger_chart::layer::MarkMessage,
    channel: Channel,
) -> Result<Option<ColorOrGradient>> {
    constant_value(chart, mark, channel)
        .map(|value| {
            Ok(crate::encode::at(
                &Coercer::default().to_color(value, None)?,
                0,
            ))
        })
        .transpose()
}

fn constant_number(
    chart: &Chart,
    mark: &dyn avenger_chart::layer::MarkMessage,
    channel: Channel,
) -> Result<Option<f32>> {
    constant_value(chart, mark, channel)
        .map(|value| {
            Ok(crate::encode::at(
                &Coercer::default().to_numeric(value, None)?,
                0,
            ))
        })
        .transpose()
}

fn constant_string(
    chart: &Chart,
    mark: &dyn avenger_chart::layer::MarkMessage,
    channel: Channel,
) -> Result<Option<String>> {
    constant_value(chart, mark, channel)
        .map(|value| {
            let text = cast(value, &DataType::Utf8)?;
            Ok(text.as_string::<i32>().value(0).to_string())
        })
        .transpose()
}

/// The distinct columns that the encodings of `group` scale, in order.
fn scaled_columns(resolved: &Resolved, group: &ScaleGroup) -> Vec<String> {
    let mut columns: Vec<String> = (group.members.iter())
        .filter(|member| member.fits)
        .filter_map(|member| {
            let encoding = resolved.tree.layers[member.layer]
                .mark
                .encoding(member.channel)?;
            match &encoding.kind {
                Some(encoding::Kind::ScaledField(name)) => Some(name.clone()),
                _ => None,
            }
        })
        .collect();
    columns.sort();
    columns.dedup();
    columns
}

/// Whether an encoding reads data (a scaled or direct field, or conditional values).
fn is_data_encoded(encoding: &proto::Encoding) -> bool {
    !encoding.conditional.is_empty()
        || matches!(
            encoding.kind,
            Some(encoding::Kind::ScaledField(_) | encoding::Kind::DirectField(_))
        )
}

/// A symbol legend before its swatches are made.
struct LegendDraft {
    /// The scale group of its first scale.
    group: usize,
    /// The `swatch` node of the `pattern` scale merged into this legend, if any.
    pattern_swatch: Option<avenger_style::NodeId>,
    /// Whether the last entry counts the entries past `max-entries`, which draws no swatch.
    rest: bool,
    spec: proto::Legend,
    /// The categories of a discrete scale, which merge legends with equal categories.
    categories: Option<ArrayRef>,
    /// The columns that the scale's encodings scale, which merge legends of one column.
    columns: Vec<String>,
    title: String,
    labels: Vec<String>,
    label_syntax: TextSyntaxMode,
    swatches: Vec<Swatch>,
}

/// A legend or a colorbar before the legends merge.
enum Pending {
    Colorbar(LegendSlot),
    Legend(Box<LegendDraft>),
}

/// The legends and the colorbars of the plot, in the order of their scales. Symbol legends whose
/// scales encode the same columns and hold the same categories in the same order, and whose specs
/// are equal, merge, and their titles join, so the `color` and the `shape` of one column show one
/// legend, and two columns whose categories happen to be equal show two.
fn legends(inputs: &GuideInputs) -> Result<Vec<LegendSlot>> {
    let mut pending: Vec<Pending> = Vec::new();
    for (index, group) in inputs.resolved.scales.iter().enumerate() {
        let Some(Some(scale)) = inputs.scales.get(index) else {
            continue;
        };
        let hidden = match inputs.nodes.guides.get(index) {
            Some(Some(GuideNodes::Colorbar(nodes))) => inputs.styles[nodes.legend].is_hidden(),
            Some(Some(GuideNodes::Legend(nodes))) => inputs.styles[nodes.legend].is_hidden(),
            _ => false,
        };
        if hidden {
            continue;
        }
        match inputs.nodes.guides.get(index) {
            Some(Some(GuideNodes::Colorbar(_))) => {
                pending.push(Pending::Colorbar(colorbar(inputs, index, group, scale)?));
            }
            Some(Some(GuideNodes::Legend(nodes))) => {
                let spec = group.legend.clone().unwrap_or_default();
                let value_count = inputs.styles[nodes.legend]
                    .number(Property::ValueCount)
                    .map(f64::from);
                let (values, mut labels, label_syntax) = entries(
                    scale,
                    &spec,
                    value_count,
                    inputs.chart,
                    inputs.engine,
                    inputs.lumps[index].as_ref(),
                )?;
                // A legend longer than `max-entries` ends with an entry that counts the rest.
                let max_entries = inputs.styles[nodes.legend].integer(Property::MaxEntries);
                let rest = match max_entries {
                    Some(max) if labels.len() > max as usize => labels.len() - (max as usize - 1),
                    _ => 0,
                };
                let values = match rest {
                    0 => values,
                    rest => {
                        labels.truncate(labels.len() - rest);
                        labels.push(format!("…{rest} more"));
                        values.slice(0, values.len() - rest)
                    }
                };
                let Some(mut swatch) = swatch(group.channel, scale, &values)? else {
                    continue;
                };
                if rest > 0 {
                    swatch.repeat_last();
                }
                let title = guide_title(spec.title.as_ref(), || {
                    default_title(inputs.resolved, group, true)
                });
                let categories = (scale.scale_impl.summary_kind() == Some(SummaryKind::Categories))
                    .then(|| scale.domain().clone());
                let columns = scaled_columns(inputs.resolved, group);
                let owner = owner_path(&inputs.nodes.nodes, &group.owner);
                let merged = pending.iter_mut().find_map(|pending| match pending {
                    // Two scales of one kind of swatch, such as two independent color scales,
                    // keep their legends apart, so each shows its own swatches, and only the
                    // legends of one owner merge.
                    Pending::Legend(draft)
                        if draft.spec == spec
                            && !columns.is_empty()
                            && draft.columns == columns
                            && owner_path(
                                &inputs.nodes.nodes,
                                &inputs.resolved.scales[draft.group].owner,
                            ) == owner
                            && matches!((&draft.categories, &categories),
                                (Some(a), Some(b)) if a.as_ref() == b.as_ref())
                            && !(draft.swatches.iter()).any(|known| {
                                std::mem::discriminant(known) == std::mem::discriminant(&swatch)
                            }) =>
                    {
                        Some(draft)
                    }
                    _ => None,
                });
                match merged {
                    Some(draft) => {
                        if !title.is_empty() && !draft.title.split(", ").any(|known| known == title)
                        {
                            draft.title = match draft.title.is_empty() {
                                true => title,
                                false => format!("{}, {title}", draft.title),
                            };
                        }
                        if group.channel == Channel::Pattern {
                            draft.pattern_swatch = Some(nodes.swatch);
                        }
                        draft.swatches.push(swatch);
                    }
                    None => pending.push(Pending::Legend(Box::new(LegendDraft {
                        group: index,
                        pattern_swatch: (group.channel == Channel::Pattern).then_some(nodes.swatch),
                        rest: rest > 0,
                        spec,
                        categories,
                        columns,
                        title,
                        labels,
                        label_syntax,
                        swatches: vec![swatch],
                    }))),
                }
            }
            _ => {}
        }
    }
    pending
        .into_iter()
        .map(|pending| match pending {
            Pending::Colorbar(slot) => Ok(slot),
            Pending::Legend(draft) => legend(inputs, *draft),
        })
        .collect()
}

/// `values` of the entries of a legend, with `with` on each entry of `entries`.
fn replaced<T: Clone + Send + Sync>(
    values: &ScalarOrArray<T>,
    entries: &[bool],
    with: T,
) -> ScalarOrArray<T> {
    ScalarOrArray::new_array(
        (values.as_vec(entries.len(), None).into_iter().zip(entries))
            .map(|(value, other)| if *other { with.clone() } else { value })
            .collect(),
    )
}

/// Whether each of the `len` entries of a legend whose categories are `categories` is in
/// `variant`, the Other group of a lump or the NULL category, or `None` for a legend without such
/// an entry.
fn variant_entries(
    variant: crate::variants::Variant,
    categories: Option<&ArrayRef>,
    len: usize,
) -> Option<Vec<bool>> {
    let mask = variant.mask(categories?)?;
    let entries: Vec<bool> = (0..len)
        .map(|entry| mask.get(entry).copied().unwrap_or(false))
        .collect();
    entries.contains(&true).then_some(entries)
}

/// A symbol legend from its draft: its swatches draw the mark of its first scale's first layer,
/// with that layer's computed style for the channels that the legend does not show.
fn legend(inputs: &GuideInputs, draft: LegendDraft) -> Result<LegendSlot> {
    let group = &inputs.resolved.scales[draft.group];
    let Some(GuideNodes::Legend(nodes)) = &inputs.nodes.guides[draft.group] else {
        unreachable!("a symbol legend has the nodes of one");
    };
    let styles = inputs.styles;
    let layer_index = group.lead().layer;
    let layer = &inputs.resolved.tree.layers[layer_index];
    let mark_style = &styles[inputs.nodes.marks[layer_index]];
    let len = draft.labels.len();
    let line = matches!(
        layer.mark.mark_type(),
        MarkType::Line | MarkType::Trail | MarkType::Rule
    );
    // The swatches draw the constant encodings of the layer, as its marks do.
    let constant = |channel| constant_color(inputs.chart, layer.mark, channel);
    let number = |channel| constant_number(inputs.chart, layer.mark, channel);
    let constant_opacity = || -> Result<Option<Vec<f32>>> {
        Ok(number(Channel::Opacity)?.map(|opacity| vec![opacity; len]))
    };
    let mark_color = match constant(Channel::Color)? {
        Some(color) => color,
        None => ColorOrGradient::Color(style_color(mark_style, Property::Color)),
    };
    // A swatch paints as its marks do: a paint that reads `currentColor` takes the color of the
    // swatch, and a gradient takes the place of the paint as it is.
    let mark_node = inputs.nodes.marks[layer_index];
    let through = |property: Property, color: &ColorOrGradient| -> ColorOrGradient {
        match color {
            ColorOrGradient::Color(color) => match styles.paint_with(mark_node, property, *color) {
                Paint::None => ColorOrGradient::transparent(),
                Paint::Color(color) => ColorOrGradient::Color(color),
            },
            gradient => gradient.clone(),
        }
    };
    let follows = |property: Property| {
        matches!(
            mark_style.get(property),
            Computed::Keyword("auto") | Computed::CurrentColor { .. }
        )
    };
    let styled = |property: Property| through(property, &mark_color);
    let entries = |property: Property, colors: &[ColorOrGradient]| {
        ScalarOrArray::new_array(
            colors
                .iter()
                .map(|color| through(property, color))
                .collect(),
        )
    };
    // The entries of the Other group of a lump and of the NULL category draw as the rows of the
    // variant do, through the layer's variant node, in the order in which the variants apply.
    let others: Vec<(Vec<bool>, avenger_style::NodeId)> = (inputs.nodes.variants[layer_index])
        .nodes()
        .filter_map(|(variant, node)| {
            Some((
                variant_entries(variant, draft.categories.as_ref(), len)?,
                node,
            ))
        })
        .collect();
    let other_paint = |other: avenger_style::NodeId, property: Property| {
        let color = style_color(&styles[other], Property::Color);
        match styles.paint_with(other, property, color) {
            Paint::None => ColorOrGradient::transparent(),
            Paint::Color(color) => ColorOrGradient::Color(color),
        }
    };
    let swatches = if line {
        let mut swatches = LineSwatches {
            stroke: ScalarOrArray::new_scalar(
                constant(Channel::Stroke)?.unwrap_or_else(|| styled(Property::Stroke)),
            ),
            stroke_width: ScalarOrArray::new_scalar(match number(Channel::StrokeWidth)? {
                Some(width) => width,
                None => style_number(mark_style, Property::StrokeWidth),
            }),
            ..Default::default()
        };
        let mut opacity = constant_opacity()?;
        for swatch in draft.swatches {
            match swatch {
                Swatch::Color(colors) => swatches.stroke = entries(Property::Stroke, &colors),
                Swatch::Stroke(colors) | Swatch::Fill(colors) => {
                    swatches.stroke = ScalarOrArray::new_array(colors)
                }
                Swatch::StrokeWidth(widths) | Swatch::Size(widths) => {
                    swatches.stroke_width = ScalarOrArray::new_array(widths)
                }
                Swatch::StrokeDash(dashes) => {
                    swatches.stroke_dash = ScalarOrArray::new_array(
                        (dashes.into_iter())
                            .map(|dash| (!dash.is_empty()).then_some(dash))
                            .collect(),
                    )
                }
                Swatch::Opacity(values) => opacity = Some(values),
                _ => {}
            }
        }
        for (entries, other) in &others {
            let stroke = other_paint(*other, Property::Stroke);
            let width = style_number(&styles[*other], Property::StrokeWidth);
            let dash = crate::encode::style_dashes(&styles[*other]);
            swatches.stroke = replaced(&swatches.stroke, entries, stroke);
            swatches.stroke_width = replaced(&swatches.stroke_width, entries, width);
            swatches.stroke_dash = replaced(&swatches.stroke_dash, entries, dash);
        }
        if let Some(opacity) = opacity {
            swatches.stroke = faded(&swatches.stroke, &opacity, len);
        }
        if draft.rest {
            swatches.stroke = faded(&swatches.stroke, &shown(len), len);
        }
        LegendSwatches::Lines(swatches)
    } else {
        let swatch_style = &styles[nodes.swatch];
        let shape = match layer.mark.mark_type() {
            MarkType::Bar | MarkType::Rect | MarkType::Area => "square".to_string(),
            MarkType::Symbol => match constant_string(inputs.chart, layer.mark, Channel::Shape)? {
                Some(shape) => shape,
                None => mark_style
                    .string(Property::Shape)
                    .expect("a mark has a shape")
                    .to_string(),
            },
            _ => swatch_style
                .string(Property::Shape)
                .expect("a swatch has a shape")
                .to_string(),
        };
        let shape = SymbolShape::from_vega_str(&shape).unwrap_or_default();
        let pattern_swatch_style = draft.pattern_swatch.map(|node| &styles[node]);
        let has_color_or_fill_swatch = draft
            .swatches
            .iter()
            .any(|s| matches!(s, Swatch::Color(_) | Swatch::Fill(_)));
        let has_fill_encoding = layer
            .mark
            .encoding(Channel::Fill)
            .is_some_and(is_data_encoded);
        let constant_fill = constant(Channel::Fill)?;
        let layer_encodes_fill = has_fill_encoding
            || (constant_fill.is_none()
                && follows(Property::Fill)
                && layer
                    .mark
                    .encoding(Channel::Color)
                    .is_some_and(is_data_encoded));
        let fills = has_fill_encoding
            || constant_fill.is_some()
            || !follows(Property::Stroke)
            || follows(Property::Fill);
        let neutral_pattern_swatch =
            pattern_swatch_style.is_some() && !has_color_or_fill_swatch && layer_encodes_fill;
        let mark_fill = constant_fill.unwrap_or_else(|| styled(Property::Fill));
        let mark_stroke = constant(Channel::Stroke)?.unwrap_or_else(|| styled(Property::Stroke));
        let strokes = matches!(&mark_stroke, ColorOrGradient::Color(color) if color[3] > 0.0);
        let mark_stroke_width = match (strokes, number(Channel::StrokeWidth)?) {
            (false, _) => 0.0,
            (true, Some(width)) => width,
            (true, None) => style_number(mark_style, Property::StrokeWidth),
        };
        let swatch_paint = |style: &ComputedStyle, property: Property| match style.get(property) {
            Computed::Color(color) | Computed::CurrentColor { color, .. } => {
                Some(ColorOrGradient::Color(*color))
            }
            Computed::Keyword("none") => Some(ColorOrGradient::transparent()),
            _ => None,
        };
        let resolved_swatch_paint = |property: Property| {
            swatch_paint(swatch_style, property)
                .map(|paint| (paint, swatch_style))
                .or_else(|| {
                    pattern_swatch_style
                        .and_then(|style| swatch_paint(style, property).map(|paint| (paint, style)))
                })
        };
        let fill = if neutral_pattern_swatch {
            resolved_swatch_paint(Property::Fill)
                .map_or_else(|| mark_fill.clone(), |(paint, _)| paint)
        } else {
            mark_fill.clone()
        };
        let (stroke, stroke_width) = if neutral_pattern_swatch {
            match resolved_swatch_paint(Property::Stroke) {
                Some((paint, style)) => {
                    let width = match &paint {
                        ColorOrGradient::Color(color) if color[3] > 0.0 => {
                            style_number(style, Property::StrokeWidth)
                        }
                        _ => 0.0,
                    };
                    (paint, width)
                }
                None => (mark_stroke.clone(), mark_stroke_width),
            }
        } else {
            (mark_stroke.clone(), mark_stroke_width)
        };
        let swatch_size = swatch_style
            .number(Property::Size)
            .or_else(|| pattern_swatch_style.and_then(|style| style.number(Property::Size)));
        let size = match (swatch_size, number(Channel::Size)?) {
            (Some(swatch), Some(mark)) => swatch.max(mark),
            (Some(size), None) | (None, Some(size)) => size,
            (None, None) => mark_style.number(Property::Size).unwrap_or(30.0),
        };
        let mut swatches = SymbolSwatches {
            shape: ScalarOrArray::new_scalar(shape),
            size: ScalarOrArray::new_scalar(size),
            angle: ScalarOrArray::new_scalar(match number(Channel::Angle)? {
                Some(angle) => angle,
                None => crate::style::angle(mark_style),
            }),
            fill: ScalarOrArray::new_scalar(fill),
            stroke: ScalarOrArray::new_scalar(stroke),
            stroke_width: ScalarOrArray::new_scalar(stroke_width),
            ..Default::default()
        };
        let mut opacity = constant_opacity()?;
        for swatch in draft.swatches {
            match swatch {
                Swatch::Color(colors) => {
                    swatches.fill = entries(Property::Fill, &colors);
                    if strokes {
                        swatches.stroke = entries(Property::Stroke, &colors);
                    }
                }
                Swatch::Fill(colors) => swatches.fill = ScalarOrArray::new_array(colors),
                Swatch::Stroke(colors) => swatches.stroke = ScalarOrArray::new_array(colors),
                Swatch::Size(sizes) => swatches.size = ScalarOrArray::new_array(sizes),
                Swatch::Shape(names) => {
                    let shapes = (names.iter())
                        .map(|name| SymbolShape::from_vega_str(name).unwrap_or_default())
                        .collect();
                    swatches.shape = ScalarOrArray::new_array(shapes);
                }
                Swatch::Angle(angles) => swatches.angle = ScalarOrArray::new_array(angles),
                Swatch::Pattern(patterns) => {
                    swatches.fill_pattern = patterns;
                    if !fills {
                        swatches.fill = ScalarOrArray::new_scalar(ColorOrGradient::transparent());
                    }
                }
                Swatch::Opacity(values) => opacity = Some(values),
                Swatch::StrokeWidth(widths) => {
                    swatches.stroke_width = ScalarOrArray::new_array(widths)
                }
                Swatch::StrokeDash(_) => {}
            }
        }
        for (entries, other) in &others {
            let (fill, stroke) = (
                other_paint(*other, Property::Fill),
                other_paint(*other, Property::Stroke),
            );
            let strokes = matches!(&stroke, ColorOrGradient::Color(color) if color[3] > 0.0);
            let width = match strokes {
                true => style_number(&styles[*other], Property::StrokeWidth),
                false => 0.0,
            };
            let shape = (styles[*other].string(Property::Shape))
                .and_then(|name| SymbolShape::from_vega_str(name).ok())
                .unwrap_or_default();
            if !neutral_pattern_swatch || fill != mark_fill {
                swatches.fill = replaced(&swatches.fill, entries, fill);
            }
            if !neutral_pattern_swatch || stroke != mark_stroke {
                swatches.stroke = replaced(&swatches.stroke, entries, stroke);
                swatches.stroke_width = replaced(&swatches.stroke_width, entries, width);
            }
            swatches.shape = replaced(&swatches.shape, entries, shape);
        }
        if let Some(opacity) = opacity {
            swatches.fill = faded(&swatches.fill, &opacity, len);
            swatches.stroke = faded(&swatches.stroke, &opacity, len);
        }
        if draft.rest {
            swatches.fill = faded(&swatches.fill, &shown(len), len);
            swatches.stroke = faded(&swatches.stroke, &shown(len), len);
        }
        LegendSwatches::Symbols(swatches)
    };
    let legend_style = &styles[nodes.legend];
    let title_style = &styles[nodes.title];
    let label_style = &styles[nodes.label];
    // The labels of the Other group of a lump and of the NULL category take the styles of the
    // label's variant nodes.
    let mut variants: Vec<Option<LabelVariant>> = vec![None; draft.labels.len()];
    for (variant, node) in nodes.variants.nodes() {
        let Some(entries) = variant_entries(variant, draft.categories.as_ref(), draft.labels.len())
        else {
            continue;
        };
        let style = label_variant(label_style, &styles[node]);
        for (label, is) in variants.iter_mut().zip(entries) {
            if is {
                *label = Some(style.clone());
            }
        }
    }
    let (labels, label_syntax) = vary_labels(draft.labels, draft.label_syntax, &variants);
    let spec = &draft.spec;
    let style = LegendStyle {
        background: background(legend_style),
        title_color: text_color(title_style),
        title_font_family: font_family(title_style),
        title_font_size: title_style.font_size(),
        title_font_weight: font_weight(title_style),
        title_syntax: title_syntax(spec.title.as_ref()),
        title_box: text_box(title_style),
        label_color: text_color(label_style),
        label_font_family: font_family(label_style),
        label_font_size: label_style.font_size(),
        label_font_weight: font_weight(label_style),
        label_syntax,
        label_box: text_box(label_style),
        column_gap: style_number(legend_style, Property::ColumnGap),
        row_gap: style_number(legend_style, Property::RowGap),
    };
    let side = side(legend_style);
    let wrap = match legend_style.keyword(Property::Wrap) {
        Some("grid") => LegendWrap::Grid {
            columns: legend_style
                .integer(Property::Columns)
                .and_then(|columns| NonZeroUsize::new(columns as usize)),
        },
        _ => LegendWrap::Flow,
    };
    let title = (visible(title_style) && !draft.title.is_empty()).then_some(draft.title);
    let config = LegendConfig {
        title,
        text: ScalarOrArray::new_array(labels),
        swatches,
        text_padding: style_number(label_style, Property::Margin),
        layout: LegendLayout { side, wrap },
        style,
    };
    let legend = Legend::new(&config, inputs.engine)?;
    Ok(LegendSlot {
        group: draft.group,
        guide: LegendGuide::Legend(Box::new(legend)),
        side,
        max_length: None,
        offset: offset(legend_style),
    })
}

/// The opacity of the swatches of a legend of `len` entries whose last entry counts the rest: every
/// swatch but the last.
fn shown(len: usize) -> Vec<f32> {
    let mut opacity = vec![1.0; len];
    if let Some(last) = opacity.last_mut() {
        *last = 0.0;
    }
    opacity
}

/// `colors` with their alpha times `opacity`.
fn faded(
    colors: &ScalarOrArray<ColorOrGradient>,
    opacity: &[f32],
    len: usize,
) -> ScalarOrArray<ColorOrGradient> {
    let colors = colors.as_vec(len, None);
    ScalarOrArray::new_array(
        (colors.iter().zip(opacity))
            .map(|(color, opacity)| avenger_color::apply_opacity_to_color(color, *opacity))
            .collect(),
    )
}

/// The colorbar of a continuous color scale, configured from the computed styles of its
/// `legend[type=colorbar]` node and its parts.
fn colorbar(
    inputs: &GuideInputs,
    index: usize,
    group: &ScaleGroup,
    scale: &ConfiguredScale,
) -> Result<LegendSlot> {
    let Some(GuideNodes::Colorbar(nodes)) = &inputs.nodes.guides[index] else {
        unreachable!("a colorbar has the nodes of one");
    };
    let styles = inputs.styles;
    let axis_spec = group.legend.clone().unwrap_or_default();
    let legend_style = &styles[nodes.legend];
    let side = side(legend_style);
    let style = axis_style(
        inputs.chart,
        legend_style,
        &styles[nodes.title],
        &styles[nodes.label],
        &styles[nodes.tick],
        &styles[nodes.rule],
        None,
        SpecTicks::of_legend(&axis_spec),
        title_syntax(axis_spec.title.as_ref()),
    );
    let labels = axis_spec.labels.as_ref();
    let ramp = &styles[nodes.ramp];
    let config = ColorbarConfig {
        axis: AxisConfig {
            side,
            tick_format: labels.map_or_else(String::new, |labels| labels.format.clone()),
            tick_label: labels
                .map(|labels| labels.markup.clone())
                .filter(|markup| !markup.is_empty()),
            style,
        },
        thickness: style_number(ramp, Property::Thickness),
        axis_gap: style_number(ramp, Property::Margin),
        background: background(legend_style),
    };
    let title = guide_title(axis_spec.title.as_ref(), || {
        default_title(inputs.resolved, group, true)
    });
    let colorbar = Colorbar::new(scale, &title, &config, inputs.engine)?;
    Ok(LegendSlot {
        group: index,
        guide: LegendGuide::Colorbar(Box::new(colorbar)),
        side,
        max_length: ramp.number(Property::MaxLength),
        offset: offset(legend_style),
    })
}

// ---------------------------------------------------------------------------------------------
// Titles and attributions

fn title_text_style(style: &ComputedStyle, syntax: TextSyntaxMode) -> TitleTextStyle {
    TitleTextStyle {
        font_family: font_family(style),
        font_size: style.font_size(),
        font_weight: font_weight(style),
        font_style: font_style(style),
        color: text_color(style),
        syntax,
        text_box: text_box(style),
    }
}

/// The title of the plot, concat, or wrap at `path`, with its subtitle, from the computed styles
/// of their nodes.
fn title(inputs: &GuideInputs, path: &str, title: &proto::Title) -> Result<Option<TitleGuide>> {
    let node = &inputs.nodes.nodes[path];
    let Some(title_node) = node.title else {
        return Ok(None);
    };
    let styles = inputs.styles;
    let style = &styles[title_node];
    if style.is_hidden() {
        return Ok(None);
    }
    let syntax = title_syntax(Some(title));
    let side = match style.keyword(Property::Orient) {
        Some("bottom" | "bottom-left" | "bottom-right") => GuideSide::Bottom,
        Some("left") => GuideSide::Left,
        Some("right") => GuideSide::Right,
        _ => GuideSide::Top,
    };
    let align = match style.keyword(Property::TextAlign) {
        Some("center") => TitleAlign::Center,
        Some("end") => TitleAlign::End,
        _ => TitleAlign::Start,
    };
    let subtitle_style = (node.subtitle).map(|node| title_text_style(&styles[node], syntax));
    let config = TitleConfig {
        side,
        align,
        title: title_text_style(style, syntax),
        subtitle: subtitle_style.unwrap_or_else(|| TitleConfig::default().subtitle),
        ..TitleConfig::default()
    };
    let subtitle_hidden = (node.subtitle).is_some_and(|node| styles[node].is_hidden());
    let subtitle = (title.subtitle.as_ref())
        .map(|subtitle| subtitle.text.as_str())
        .filter(|text| !text.is_empty() && !subtitle_hidden);
    Ok(Some(TitleGuide {
        title: Title::new(&title.text, subtitle, &config, inputs.engine)?,
        side,
        offset: offset(style),
    }))
}

/// The attribution of the plot at `plot` in `Tree::plots`, from the computed style of its node.
fn attribution(inputs: &GuideInputs, plot: usize) -> Result<Option<AttributionGuide>> {
    let spec = &inputs.resolved.tree.plots[plot].plot.attribution;
    let (Some(spec), Some(node)) = (spec, inputs.nodes.attributions[plot]) else {
        return Ok(None);
    };
    let style = &inputs.styles[node];
    if style.is_hidden() {
        return Ok(None);
    }
    let side = match side(style) {
        GuideSide::Top => GuideSide::Top,
        _ => GuideSide::Bottom,
    };
    let config = AttributionConfig {
        side,
        align: match style.keyword(Property::TextAlign) {
            Some("start") => AttributionAlign::Start,
            _ => AttributionAlign::End,
        },
        separator: (style.string(Property::Separator))
            .expect("`separator` computes to a string")
            .to_string(),
        separator_space: style_number(style, Property::SeparatorSpace),
        font_family: font_family(style),
        font_size: style.font_size(),
        font_weight: font_weight(style),
        color: text_color(style),
        line_gap: style_number(style, Property::LineGap),
        background: background(style),
    };
    Ok(Some(AttributionGuide {
        attribution: Attribution::new(&spec.credits, &config, inputs.engine)?,
        side,
        offset: offset(style),
    }))
}

// ---------------------------------------------------------------------------------------------
// Facets

/// The facets of the concat or the wrap `node` at `path`, and of the nodes below it.
fn facets(
    inputs: &GuideInputs,
    node: &proto::Node,
    path: &str,
    slots: &mut Vec<FacetSlot>,
    boundary: &str,
) -> Result<()> {
    use proto::node::Node;
    let (kind, children, facet) = match &node.node {
        Some(Node::Concat(concat)) => ("concat", &concat.children[..], concat.facet.as_ref()),
        Some(Node::Wrap(wrap)) => ("wrap", &wrap.children[..], wrap.facet.as_ref()),
        Some(Node::Component(p)) => ("component", &p.children[..], None),
        Some(Node::Layout(p)) => ("layout", &p.children[..], None),
        _ => return Ok(()),
    };
    let path = format!("{path}.{kind}");
    let child_slot = |index: usize| format!("{path}.children[{index}]");
    let child_paths: Vec<String> = (children.iter().enumerate())
        .map(|(index, child)| node_path(child, &child_slot(index)))
        .collect();
    if let (Some(facet), Some(nodes)) = (facet, inputs.nodes.facets.get(&path)) {
        if !inputs.styles[nodes.facet].is_hidden() {
            match kind {
                "concat" => {
                    let guide = facet_guide(inputs, &child_paths, facet, nodes)?;
                    slots.push(FacetSlot {
                        side: side(&inputs.styles[nodes.facet]),
                        guide,
                        host: path.clone(),
                        children: child_paths.clone(),
                        name: format!("{boundary}/{}", facet.column),
                        owner: String::new(),
                        wrap: false,
                    });
                }
                _ => {
                    for child in &child_paths {
                        let guide = facet_guide(inputs, std::slice::from_ref(child), facet, nodes)?;
                        slots.push(FacetSlot {
                            side: side(&inputs.styles[nodes.facet]),
                            guide,
                            host: child.clone(),
                            children: vec![child.clone()],
                            name: path.clone(),
                            owner: path.clone(),
                            wrap: true,
                        });
                    }
                }
            }
        }
    }
    for (index, child) in children.iter().enumerate() {
        let slot = child_slot(index);
        let boundary = if matches!(kind, "component" | "layout") {
            &slot
        } else {
            boundary
        };
        facets(inputs, child, &slot, slots, boundary)?;
    }
    Ok(())
}

/// The path of the node `node` in the slot `slot`, such as `root.concat.children[1].plot`.
pub(crate) fn node_path(node: &proto::Node, slot: &str) -> String {
    use proto::node::Node;
    let kind = match node.node.as_ref().expect("a valid node has a kind") {
        Node::Plot(_) => "plot",
        Node::Concat(_) => "concat",
        Node::Wrap(_) => "wrap",
        Node::Empty(_) => "empty",
        Node::Component(_) => "component",
        Node::Layout(_) => "layout",
        Node::Text(_) => "text",
    };
    format!("{slot}.{kind}")
}

/// The facet guide of `facet` over the values of its column in the partitions of the nodes at
/// `children`, in their order, from the computed styles of the facet's nodes.
fn facet_guide(
    inputs: &GuideInputs,
    children: &[String],
    facet: &proto::Facet,
    nodes: &FacetNodes,
) -> Result<FacetGuide> {
    let partitions = &inputs.resolved.tree.partitions;
    let values: Vec<&dyn arrow::array::Array> = (children.iter())
        .map(|child| {
            partitions[child]
                .get(&facet.column)
                .expect("each child of a facet holds a value of its column")
                .as_ref()
        })
        .collect();
    let values = arrow::compute::concat(&values)?;
    let styles = inputs.styles;
    let facet_style = &styles[nodes.facet];
    let label = &styles[nodes.label];
    let title_style = &styles[nodes.title];
    let rule = &styles[nodes.rule];
    let title_syntax = title_syntax(facet.title.as_ref());
    let style = FacetGuideStyle {
        label_padding: style_number(label, Property::Margin),
        // `auto` reads along the guide.
        label_angle: label.number(Property::Angle),
        label_color: text_color(label),
        label_font_family: font_family(label),
        label_font_size: label.font_size(),
        label_font_weight: font_weight(label),
        label_box: text_box(label),
        tick_length: style_number(&styles[nodes.tick], Property::Length),
        rule_color: paint_color(rule, Property::Stroke),
        rule_width: style_number(rule, Property::StrokeWidth),
        title_visible: visible(title_style),
        title_syntax,
        title_color: text_color(title_style),
        title_font_family: font_family(title_style),
        title_font_size: title_style.font_size(),
        title_font_weight: font_weight(title_style),
        title_box: text_box(title_style),
        title_padding: style_number(title_style, Property::Margin),
        ..FacetGuideStyle::default()
    };
    let labels = facet.labels.as_ref();
    let config = FacetGuideConfig {
        side: side(facet_style),
        label_format: labels.map_or_else(String::new, |labels| labels.format.clone()),
        label: labels
            .map(|labels| labels.markup.clone())
            .filter(|markup| !markup.is_empty()),
        style,
    };
    let title = guide_title(facet.title.as_ref(), || facet.column.clone());
    Ok(FacetGuide::new(&values, &title, &config, inputs.engine)?)
}

/// The titles of the plot, concat, or wrap `node` in the slot `slot` and of the nodes below it,
/// by path.
fn node_titles(
    inputs: &GuideInputs,
    node: &proto::Node,
    slot: &str,
    titles: &mut Vec<TitleGuide>,
    title_of: &mut HashMap<String, usize>,
) -> Result<()> {
    use proto::node::Node;
    let path = node_path(node, slot);
    let (spec, children) = match node.node.as_ref().expect("a valid node has a kind") {
        Node::Plot(plot) => (plot.title.as_ref(), &[][..]),
        Node::Concat(concat) => (concat.title.as_ref(), &concat.children[..]),
        Node::Wrap(wrap) => (wrap.title.as_ref(), &wrap.children[..]),
        Node::Component(p) => (None, &p.children[..]),
        Node::Layout(p) => (None, &p.children[..]),
        Node::Text(_) | Node::Empty(_) => return Ok(()),
    };
    if let Some(spec) = spec {
        if let Some(guide) = title(inputs, &path, spec)? {
            titles.push(guide);
            title_of.insert(path.clone(), titles.len() - 1);
        }
    }
    for (index, child) in children.iter().enumerate() {
        node_titles(
            inputs,
            child,
            &format!("{path}.children[{index}]"),
            titles,
            title_of,
        )?;
    }
    Ok(())
}

/// The innermost common ancestor of the nodes at `a` and `b`, by their paths.
fn common(a: &str, b: &str) -> String {
    let a: Vec<&str> = a.split('.').collect();
    let b: Vec<&str> = b.split('.').collect();
    (a.iter())
        .zip(&b)
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| *a)
        .collect::<Vec<_>>()
        .join(".")
}

/// The guides of a chart: the axes of each plot, the legends and colorbars of the other scales,
/// the titles of plots, concats, and wraps, the attribution of each plot, and the facets.
pub(crate) fn guides(inputs: &GuideInputs) -> Result<Guides> {
    let (axes, plot_axes) = axes(inputs)?;
    let legends = legends(inputs)?;
    let tree = &inputs.resolved.tree;
    let mut plots: Vec<PlotGuides> = (plot_axes.into_iter())
        .map(|axes| PlotGuides {
            axes,
            ..PlotGuides::default()
        })
        .collect();
    // A legend shows in each plot of its scales, and its owner's rules decide how many draw.
    // A control that reads a host scale never duplicates its legend.
    for (index, legend) in legends.iter().enumerate() {
        let mut shown: Vec<usize> = Vec::new();
        for member in &inputs.resolved.scales[legend.group].members {
            let plot = tree.layers[member.layer].plot;
            if !member.fits && tree.plots[plot].host.is_some() {
                continue;
            }
            if !shown.contains(&plot) {
                shown.push(plot);
            }
        }
        for plot in shown {
            plots[plot].legends.push(index);
        }
    }
    let mut attributions = Vec::new();
    for (index, plot) in plots.iter_mut().enumerate() {
        if let Some(attribution) = attribution(inputs, index)? {
            attributions.push(attribution);
            plot.attribution = Some(attributions.len() - 1);
        }
    }
    let mut titles = Vec::new();
    let mut title_of = HashMap::new();
    node_titles(
        inputs,
        inputs.chart.root(),
        "root",
        &mut titles,
        &mut title_of,
    )?;
    let mut slots = Vec::new();
    facets(inputs, inputs.chart.root(), "root", &mut slots, "root")?;
    for plot in &tree.plots {
        for control in &plot.controls {
            let avenger_chart::resolve::ControlRef::View { slot, node, .. } = control;
            facets(inputs, node, slot, &mut slots, slot)?;
            node_titles(inputs, node, slot, &mut titles, &mut title_of)?;
        }
    }
    // The facets of a column collapse below the innermost node that holds them all.
    let mut owners: HashMap<String, String> = HashMap::new();
    for slot in slots.iter().filter(|slot| !slot.wrap) {
        owners
            .entry(slot.name.clone())
            .and_modify(|owner| *owner = common(owner, &slot.host))
            .or_insert_with(|| slot.host.clone());
    }
    for slot in slots.iter_mut().filter(|slot| !slot.wrap) {
        slot.owner = owners[&slot.name].clone();
    }
    Ok(Guides {
        axes,
        legends,
        titles,
        title_of,
        attributions,
        plots,
        facets: slots,
    })
}

#[cfg(test)]
mod tests;
