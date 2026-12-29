//! The style fields of the format as inline styles of their nodes, as Appendix B of the style
//! proposal maps them: a present field is an inline declaration of its node, and an absent field
//! declares nothing. Each message has one function, and [`STYLE_FIELDS`] lists the fields that
//! they map, which a test checks against the descriptors of the format.

use avenger_chart::proto::{
    self, cartesian_layer, geo_layer, polar_layer, Align, Side, TextAlign, TextBaseline,
    TextWidthMode,
};
use avenger_style::{Element, NodeId, Property, StyleTree};

use crate::EvalWarning;

/// The style fields that this module maps, by message, with the elements of the nodes that the
/// message styles: every field of the format that is neither content nor deferred to a later
/// evaluator, which `tests/style_fields.rs` checks. A composition maps to its own
/// element, and a coordinate plot also has a `plot-area`.
/// `tests/naming.rs` checks the field names against the parts of these elements.
#[doc(hidden)]
pub const STYLE_FIELDS: &[(&str, &[Element], &[&str])] = &[
    (
        "Layout",
        &[Element::Layout],
        &[
            "padding",
            "padding_top",
            "padding_right",
            "padding_bottom",
            "padding_left",
            "gap",
            "row_gap",
            "column_gap",
            "align_items",
            "justify_content",
            "flex_direction",
            "flex_wrap",
            "display",
            "grid_template_columns",
            "grid_template_rows",
            "position",
            "top",
            "right",
            "bottom",
            "left",
            "anchor_name",
            "position_anchor",
            "position_area",
            "justify_items",
            "background",
            "border_color",
            "border_width",
            "border_radius",
        ],
    ),
    (
        "LayoutItem",
        Element::LAYOUT_ITEMS,
        &[
            "flex_basis",
            "auto_basis",
            "flex_grow",
            "flex_shrink",
            "min_width",
            "min_height",
            "max_width",
            "max_height",
            "align_self",
            "row",
            "column",
            "row_span",
            "column_span",
            "position",
            "top",
            "right",
            "bottom",
            "left",
            "anchor_name",
            "position_anchor",
            "position_area",
            "width",
            "height",
            "justify_self",
        ],
    ),
    (
        "TextBox",
        &[Element::TextBox],
        &[
            "background",
            "border_color",
            "border_width",
            "border_radius",
            "text_align",
            "font_family",
            "font_size",
            "font_weight",
            "color",
        ],
    ),
    (
        "Chart",
        &[Element::Chart],
        &[
            "padding_top",
            "padding_right",
            "padding_bottom",
            "padding_left",
        ],
    ),
    (
        "Plot",
        &[Element::Chart, Element::Plot, Element::PlotArea],
        &[
            "width",
            "height",
            "max_width",
            "max_height",
            "min_width",
            "min_height",
            "preferred_width",
            "preferred_height",
        ],
    ),
    (
        "Concat",
        &[
            Element::HConcat,
            Element::VConcat,
            Element::FacetRow,
            Element::FacetColumn,
        ],
        &["gap"],
    ),
    (
        "Wrap",
        &[Element::Wrap, Element::FacetWrap],
        &["min_column_width", "max_columns", "gap"],
    ),
    (
        "Facet",
        &[Element::Facet],
        &[
            "title",
            "orient",
            "labels",
            "tick_length",
            "tick_stroke",
            "tick_stroke_width",
            "rule_stroke",
            "rule_stroke_width",
        ],
    ),
    ("Cartesian", &[Element::PlotArea], &["aspect_ratio"]),
    (
        "Geo",
        &[Element::Plot, Element::PlotArea],
        &[
            "ratio",
            "none",
            "sphere_fill",
            "sphere_stroke",
            "sphere_stroke_width",
        ],
    ),
    (
        "Graticule",
        &[Element::Graticule],
        &["labels", "grid_stroke", "grid_stroke_width"],
    ),
    (
        "Title",
        &[Element::Title],
        &[
            "display",
            "orient",
            "text_align",
            "font_family",
            "font_size",
            "font_weight",
            "color",
            "subtitle",
        ],
    ),
    (
        "Subtitle",
        &[Element::Subtitle],
        &["font_family", "font_size", "font_weight", "color"],
    ),
    ("SymbolMark", &[Element::Mark], &["filled"]),
    ("BarMark", &[Element::Mark], &["corner_radius"]),
    (
        "CanvasRectMark",
        &[Element::Mark],
        &["corner_radius", "inset"],
    ),
    ("RectMark", &[Element::Mark], &["corner_radius", "inset"]),
    (
        "TextMark",
        &[Element::Mark],
        &[
            "align",
            "baseline",
            "font_family",
            "max_lines",
            "white_space",
            "text_overflow",
            "width_mode",
        ],
    ),
    (
        "ImageMark",
        &[Element::Mark],
        &["align", "baseline", "object_fit", "image_rendering"],
    ),
    ("RasterMark", &[Element::Mark], &["image_rendering"]),
    ("GeoRasterMark", &[Element::Mark], &["image_rendering"]),
    ("PolarSymbolMark", &[Element::Mark], &["filled"]),
    ("PolarBarMark", &[Element::Mark], &["corner_radius"]),
    (
        "PolarRectMark",
        &[Element::Mark],
        &["corner_radius", "inset"],
    ),
    (
        "PolarTextMark",
        &[Element::Mark],
        &[
            "font_family",
            "max_lines",
            "white_space",
            "text_overflow",
            "width_mode",
            "radius_side",
            "theta_side",
            "text_orient",
        ],
    ),
    ("GeoSymbolMark", &[Element::Mark], &["filled"]),
    (
        "GeoTextMark",
        &[Element::Mark],
        &[
            "align",
            "baseline",
            "font_family",
            "max_lines",
            "white_space",
            "text_overflow",
            "width_mode",
        ],
    ),
    (
        "GeoImageMark",
        &[Element::Mark],
        &["align", "baseline", "object_fit", "image_rendering"],
    ),
    (
        "Axis",
        &[Element::Axis],
        &[
            "title",
            "orient",
            "labels",
            "value_count",
            "ticks",
            "tick_length",
            "tick_stroke",
            "rule",
            "rule_stroke",
            "grid",
            "grid_stroke",
            "grid_stroke_width",
            "levels",
            "angle",
        ],
    ),
    ("NestedAxisLevel", &[Element::Level], &["labels"]),
    (
        "Labels",
        &[Element::Label],
        &[
            "display",
            "font_family",
            "font_size",
            "font_weight",
            "color",
            "angle",
            "text_orient",
            "text_align",
            "vertical_align",
            "margin",
        ],
    ),
    (
        "Legend",
        &[Element::Legend],
        &[
            "title",
            "labels",
            "orient",
            "background",
            "border_color",
            "border_radius",
            "padding",
            "wrap",
            "columns",
            "column_gap",
            "row_gap",
            "value_count",
            "swatches",
            "ramp_thickness",
            "ramp_margin",
            "ramp_max_length",
            "ticks",
            "tick_length",
            "tick_stroke",
            "rule",
            "rule_stroke",
        ],
    ),
    (
        "Attribution",
        &[Element::Attribution],
        &[
            "orient",
            "text_align",
            "separator",
            "separator_space",
            "font_family",
            "font_size",
            "font_weight",
            "color",
            "line_gap",
            "background",
            "border_color",
            "border_radius",
            "padding",
        ],
    ),
    ("Scale", &[Element::Scale], &["values", "scheme"]),
    (
        "BandScale",
        &[Element::Scale],
        &["padding_inner", "padding_outer"],
    ),
    ("PointScale", &[Element::Scale], &["padding"]),
    (
        "NestedBandScale",
        &[Element::Scale],
        &["padding_inner", "padding_outer"],
    ),
];

/// The values of a range as a style `Value::List`: colors parsed as `Value::Color`, numbers as
/// `Value::Numeric`, lists such as dashes as `Value::Sequence`, and other strings preserved
/// verbatim as `Value::String`.
fn range_value(values: &arrow::array::ArrayRef) -> Option<avenger_style::Value> {
    use arrow::{
        array::{Array, AsArray},
        datatypes::{DataType, Float64Type},
    };
    use avenger_style::{
        values::{Calc, Unit},
        Value,
    };

    if values.is_empty() {
        return None;
    }
    fn leaf(mut dt: &DataType) -> &DataType {
        while let DataType::Dictionary(_, value) = dt {
            dt = value;
        }
        dt
    }
    let text = |values: &arrow::array::ArrayRef| -> Vec<String> {
        let values = arrow::compute::cast(values, &DataType::Utf8).expect("a range casts to text");
        let strings = values.as_string::<i32>();
        (0..strings.len())
            .map(|index| strings.value(index).to_string())
            .collect()
    };
    let numeric_values = |values: &arrow::array::ArrayRef| -> Vec<Value> {
        let values =
            arrow::compute::cast(values, &DataType::Float64).expect("a numeric range casts to f64");
        values
            .as_primitive::<Float64Type>()
            .iter()
            .flatten()
            .map(|value| Value::Numeric(Calc::Leaf(value as f32, Unit::Number)))
            .collect()
    };
    let list = |index: usize| -> arrow::array::ArrayRef {
        match values.data_type() {
            DataType::List(_) => values.as_list::<i32>().value(index),
            DataType::LargeList(_) => values.as_list::<i64>().value(index),
            _ => values.as_fixed_size_list().value(index),
        }
    };
    let items = match values.data_type() {
        DataType::List(_) | DataType::LargeList(_) | DataType::FixedSizeList(..) => (0..values
            .len())
            .map(|index| {
                let inner = list(index);
                let parts = if leaf(inner.data_type()).is_numeric() {
                    numeric_values(&inner)
                } else {
                    text(&inner).into_iter().map(Value::String).collect()
                };
                Value::Sequence(parts)
            })
            .collect(),
        dt if leaf(dt).is_numeric() => numeric_values(values),
        dt if leaf(dt).is_string() => text(values)
            .into_iter()
            .map(|item| {
                Property::Color
                    .parse_value(&item)
                    .unwrap_or(Value::String(item))
            })
            .collect(),
        _ => text(values).into_iter().map(Value::String).collect(),
    };
    Some(Value::List(items))
}

/// A style tree under construction, with a warning for each style field whose text is not a value
/// of its property.
pub(crate) struct Styled {
    pub(crate) tree: StyleTree,
    pub(crate) warnings: Vec<EvalWarning>,
}

impl std::ops::Deref for Styled {
    type Target = StyleTree;

    fn deref(&self) -> &StyleTree {
        &self.tree
    }
}

impl std::ops::DerefMut for Styled {
    fn deref_mut(&mut self) -> &mut StyleTree {
        &mut self.tree
    }
}

/// Sets the inline style of `property` on `node` from CSS text. The reader does not check the CSS
/// text of the format's style fields, such as a color, so text that is not a value of the
/// property sets nothing, the styles give the property, and a warning names the text.
fn set(tree: &mut Styled, node: NodeId, property: Property, text: &str) {
    match property.parse_value(text) {
        Some(value) => tree.set_inline(node, property, value),
        None => {
            let element = tree.node(node).element;
            tree.warnings.push(EvalWarning::NotDrawn {
                path: format!("a style field of `{element}`"),
                reason: format!(
                    "`{text}` is not a value of `{}`, so the styles give it",
                    property.name()
                ),
            });
        }
    }
}

fn px(tree: &mut Styled, node: NodeId, property: Property, value: Option<f32>) {
    if let Some(value) = value {
        set(tree, node, property, &format!("{value}px"));
    }
}

fn deg(tree: &mut Styled, node: NodeId, property: Property, value: Option<f32>) {
    if let Some(value) = value {
        set(tree, node, property, &format!("{value}deg"));
    }
}

/// A CSS color, or nothing for an empty string.
fn color(tree: &mut Styled, node: NodeId, property: Property, value: &str) {
    if !value.is_empty() {
        set(tree, node, property, value);
    }
}

pub(super) fn keyword(tree: &mut Styled, node: NodeId, property: Property, value: Option<&str>) {
    if let Some(value) = value {
        set(tree, node, property, value);
    }
}

/// Whether a part shows, as `display`: `none` to hide it, and `block` to show it whatever the
/// stylesheets say.
fn shown(tree: &mut Styled, node: NodeId, display: Option<bool>) {
    let display = display.map(|display| match display {
        true => "block",
        false => "none",
    });
    keyword(tree, node, Property::Display, display);
}

pub(super) fn side(side: i32) -> Option<&'static str> {
    match Side::try_from(side).ok()? {
        Side::Unspecified => None,
        Side::Top => Some("top"),
        Side::Bottom => Some("bottom"),
        Side::Left => Some("left"),
        Side::Right => Some("right"),
    }
}

/// The `text-align` of labels, titles, and attributions: the start, the center, or the end of
/// their line.
fn text_align(align: i32) -> Option<&'static str> {
    match TextAlign::try_from(align).ok()? {
        TextAlign::Unspecified => None,
        TextAlign::Start => Some("start"),
        TextAlign::Center => Some("center"),
        TextAlign::End => Some("end"),
    }
}

/// The `align` of a text or an image mark: the left, the center, or the right of its box at its
/// position.
fn align(align: i32) -> Option<&'static str> {
    match Align::try_from(align).ok()? {
        Align::Unspecified => None,
        Align::Left => Some("left"),
        Align::Center => Some("center"),
        Align::Right => Some("right"),
    }
}

fn vertical_align(baseline: i32) -> Option<&'static str> {
    match TextBaseline::try_from(baseline).ok()? {
        TextBaseline::Unspecified => None,
        TextBaseline::Top => Some("top"),
        TextBaseline::Middle => Some("middle"),
        TextBaseline::Alphabetic => Some("alphabetic"),
        TextBaseline::Bottom => Some("bottom"),
    }
}

/// The fields of a font and its color, as `font-family`, `font-size`, `font-weight`, and `color`
/// of their node.
struct Font<'a> {
    family: &'a str,
    size: Option<f32>,
    weight: Option<f32>,
    color: &'a str,
}

impl<'a> Font<'a> {
    fn of_title(title: &'a proto::Title) -> Self {
        Font {
            family: &title.font_family,
            size: title.font_size,
            weight: title.font_weight,
            color: &title.color,
        }
    }

    fn of_subtitle(subtitle: &'a proto::Subtitle) -> Self {
        Font {
            family: &subtitle.font_family,
            size: subtitle.font_size,
            weight: subtitle.font_weight,
            color: &subtitle.color,
        }
    }

    fn of_labels(labels: &'a proto::Labels) -> Self {
        Font {
            family: &labels.font_family,
            size: labels.font_size,
            weight: labels.font_weight,
            color: &labels.color,
        }
    }
}

fn font(tree: &mut Styled, node: NodeId, font: Font) {
    if !font.family.is_empty() {
        set(tree, node, Property::FontFamily, font.family);
    }
    px(tree, node, Property::FontSize, font.size);
    if let Some(weight) = font.weight {
        set(tree, node, Property::FontWeight, &weight.to_string());
    }
    color(tree, node, Property::Color, font.color);
}

/// A guide's title on its `title` node: whether it shows, and its font.
fn guide_title(tree: &mut Styled, node: NodeId, title: Option<&proto::Title>) {
    let Some(title) = title else { return };
    shown(tree, node, title.display);
    font(tree, node, Font::of_title(title));
}

/// A guide's labels on its `label` node: whether they show, their font, and how they turn, align,
/// and stand apart from what they label. The reader accepts each setting only on the holders that
/// draw it.
fn guide_labels(tree: &mut Styled, node: NodeId, labels: Option<&proto::Labels>) {
    let Some(labels) = labels else { return };
    shown(tree, node, labels.display);
    font(tree, node, Font::of_labels(labels));
    deg(tree, node, Property::Angle, labels.angle);
    keyword(
        tree,
        node,
        Property::TextOrient,
        polar_orient(labels.text_orient),
    );
    keyword(
        tree,
        node,
        Property::TextAlign,
        text_align(labels.text_align),
    );
    keyword(
        tree,
        node,
        Property::VerticalAlign,
        vertical_align(labels.vertical_align),
    );
    px(tree, node, Property::Margin, labels.margin);
}

/// Inline decoration shared by layouts, text boxes, legends and attributions.
fn boxed(
    tree: &mut Styled,
    node: NodeId,
    background: &str,
    border_color: &str,
    border_width: Option<f32>,
    border_radius: Option<f32>,
    padding: Option<f32>,
) {
    color(tree, node, Property::Background, background);
    // A color supplies a solid border. Its width can still come from CSS.
    if !border_color.is_empty() {
        color(tree, node, Property::BorderColor, border_color);
        set(tree, node, Property::BorderStyle, "solid");
    }
    px(tree, node, Property::BorderWidth, border_width);
    px(tree, node, Property::BorderRadius, border_radius);
    for property in [
        Property::PaddingTop,
        Property::PaddingRight,
        Property::PaddingBottom,
        Property::PaddingLeft,
    ] {
        px(tree, node, property, padding);
    }
}

/// `Chart.padding_top`, `padding_right`, `padding_bottom`, and `padding_left`, as the paddings of
/// the root `chart`.
pub(crate) fn chart(tree: &mut Styled, node: NodeId, chart: &proto::Chart) {
    px(tree, node, Property::PaddingTop, chart.padding_top);
    px(tree, node, Property::PaddingRight, chart.padding_right);
    px(tree, node, Property::PaddingBottom, chart.padding_bottom);
    px(tree, node, Property::PaddingLeft, chart.padding_left);
}

/// `Plot.width` and `height`, and the aspects of Cartesian and geo plots, on its `plot-area`: a ratio,
/// or for `Geo.aspect_ratio` of `none`, `none`.
pub(crate) fn plot_area(tree: &mut Styled, node: NodeId, plot: &proto::Plot) {
    px(tree, node, Property::Width, plot.width);
    px(tree, node, Property::Height, plot.height);
    px(tree, node, Property::MinWidth, plot.min_width);
    px(tree, node, Property::MinHeight, plot.min_height);
    px(
        tree,
        node,
        Property::ContainIntrinsicWidth,
        plot.preferred_width,
    );
    px(
        tree,
        node,
        Property::ContainIntrinsicHeight,
        plot.preferred_height,
    );
    px(tree, node, Property::MaxWidth, plot.max_width);
    px(tree, node, Property::MaxHeight, plot.max_height);
    let aspect = match &plot.coord {
        Some(proto::plot::Coord::Cartesian(cartesian)) => (cartesian.options.as_ref())
            .and_then(|options| options.aspect_ratio)
            .map(|ratio| format!("{ratio} / 1")),
        Some(proto::plot::Coord::Geo(geo)) => {
            match (geo.options.as_ref()).and_then(|options| options.aspect_ratio.as_ref()) {
                Some(proto::geo::AspectRatio::Ratio(ratio)) => Some(format!("{ratio} / 1")),
                Some(proto::geo::AspectRatio::None(_)) => Some("none".to_string()),
                None => None,
            }
        }
        _ => None,
    };
    if let Some(aspect) = aspect {
        set(tree, node, Property::AspectRatio, &aspect);
    }
}

/// `Concat.gap` on the `plot` of a concat.
pub(crate) fn concat(tree: &mut Styled, node: NodeId, concat: &proto::Concat) {
    px(tree, node, Property::RowGap, concat.gap);
    px(tree, node, Property::ColumnGap, concat.gap);
}

/// `Wrap.gap`, `min_column_width`, and `max_columns` on the `plot` of a wrap.
pub(crate) fn wrap(tree: &mut Styled, node: NodeId, wrap: &proto::Wrap) {
    px(tree, node, Property::RowGap, wrap.gap);
    px(tree, node, Property::ColumnGap, wrap.gap);
    px(tree, node, Property::MinColumnWidth, wrap.min_column_width);
    if let Some(columns) = wrap.max_columns {
        set(tree, node, Property::MaxColumns, &columns.to_string());
    }
}

/// The nodes of a facet and its parts.
#[derive(Clone, Debug)]
pub(crate) struct FacetNodes {
    pub(crate) facet: NodeId,
    pub(crate) title: NodeId,
    pub(crate) label: NodeId,
    pub(crate) tick: NodeId,
    pub(crate) rule: NodeId,
}

/// A `Facet` on its nodes.
pub(crate) fn facet(tree: &mut Styled, nodes: &FacetNodes, facet: &proto::Facet) {
    keyword(tree, nodes.facet, Property::Orient, side(facet.orient));
    guide_title(tree, nodes.title, facet.title.as_ref());
    guide_labels(tree, nodes.label, facet.labels.as_ref());
    px(tree, nodes.tick, Property::Length, facet.tick_length);
    color(tree, nodes.tick, Property::Stroke, &facet.tick_stroke);
    px(
        tree,
        nodes.tick,
        Property::StrokeWidth,
        facet.tick_stroke_width,
    );
    color(tree, nodes.rule, Property::Stroke, &facet.rule_stroke);
    px(
        tree,
        nodes.rule,
        Property::StrokeWidth,
        facet.rule_stroke_width,
    );
}

/// A `Title` on its `title` node, and its subtitle's style on its `subtitle` node.
pub(crate) fn title(
    tree: &mut Styled,
    title_node: NodeId,
    subtitle_node: Option<NodeId>,
    title: &proto::Title,
) {
    keyword(tree, title_node, Property::Orient, side(title.orient));
    keyword(
        tree,
        title_node,
        Property::TextAlign,
        text_align(title.text_align),
    );
    font(tree, title_node, Font::of_title(title));
    if let (Some(node), Some(subtitle)) = (subtitle_node, title.subtitle.as_ref()) {
        font(tree, node, Font::of_subtitle(subtitle));
    }
}

/// Whether a symbol mark fills its symbols with `color` or outlines them with it: `true` is
/// `fill: auto; stroke: none`, and `false` is `fill: none; stroke: currentColor`. Each writes
/// both properties, so either one undoes the other in a stylesheet.
fn filled(tree: &mut Styled, node: NodeId, filled: Option<bool>) {
    let (fill, stroke) = match filled {
        Some(true) => ("auto", "none"),
        Some(false) => ("none", "currentColor"),
        None => return,
    };
    set(tree, node, Property::Fill, fill);
    set(tree, node, Property::Stroke, stroke);
}

/// The style fields of a Cartesian mark on its `mark` node.
pub(crate) fn mark(tree: &mut Styled, node: NodeId, mark: &cartesian_layer::Mark) {
    use cartesian_layer::Mark;
    match mark {
        Mark::Symbol(symbol) => filled(tree, node, symbol.filled),
        Mark::Bar(bar) => px(tree, node, Property::CornerRadius, bar.corner_radius),
        Mark::Rect(rect) => {
            px(tree, node, Property::CornerRadius, rect.corner_radius);
            px(tree, node, Property::Inset, rect.inset);
        }
        Mark::Text(text) => text_mark(tree, node, text),
        Mark::Image(image) => image_mark(tree, node, image),
        Mark::Raster(raster) => image_rendering_field(tree, node, raster.image_rendering),
        Mark::Line(_) | Mark::Trail(_) | Mark::Area(_) | Mark::Rule(_) | Mark::Path(_) => {}
    }
}

pub(crate) fn canvas_mark(tree: &mut Styled, node: NodeId, mark: &proto::canvas_layer::Mark) {
    use proto::canvas_layer::Mark;
    match mark {
        Mark::Symbol(symbol) => filled(tree, node, symbol.filled),
        Mark::Rect(rect) => {
            px(tree, node, Property::CornerRadius, rect.corner_radius);
            px(tree, node, Property::Inset, rect.inset);
        }
        Mark::Text(text) => text_mark(tree, node, text),
        Mark::Image(image) => image_mark(tree, node, image),
        Mark::Line(_) | Mark::Rule(_) | Mark::Path(_) | Mark::Shape(_) => {}
    }
}

fn text_mark(tree: &mut Styled, node: NodeId, text: &proto::TextMark) {
    text_fields(
        tree,
        node,
        TextFields {
            font_family: &text.font_family,
            max_lines: text.max_lines,
            white_space: text.white_space,
            text_overflow: text.text_overflow,
            width_mode: text.width_mode,
        },
    );
    text_anchor(tree, node, text.align, text.baseline);
}

fn image_mark(tree: &mut Styled, node: NodeId, image: &proto::ImageMark) {
    image_fields(
        tree,
        node,
        image.align,
        image.baseline,
        image.object_fit,
        image.image_rendering,
    )
}

/// The `align` and the `baseline` of a text mark on its `mark` node.
fn text_anchor(tree: &mut Styled, node: NodeId, align_of_mark: i32, baseline: i32) {
    keyword(tree, node, Property::Align, align(align_of_mark));
    keyword(tree, node, Property::Baseline, vertical_align(baseline));
}

/// The fields of an image mark on its `mark` node.
fn image_fields(
    tree: &mut Styled,
    node: NodeId,
    align: i32,
    baseline: i32,
    object_fit: i32,
    image_rendering: i32,
) {
    keyword(tree, node, Property::Align, self::align(align));
    let baseline = match proto::ImageBaseline::try_from(baseline).unwrap_or_default() {
        proto::ImageBaseline::Unspecified => None,
        proto::ImageBaseline::Top => Some("top"),
        proto::ImageBaseline::Middle => Some("middle"),
        proto::ImageBaseline::Bottom => Some("bottom"),
    };
    keyword(tree, node, Property::Baseline, baseline);
    let fit = match proto::ObjectFit::try_from(object_fit).unwrap_or_default() {
        proto::ObjectFit::Unspecified => None,
        proto::ObjectFit::Contain => Some("contain"),
        proto::ObjectFit::Fill => Some("fill"),
    };
    keyword(tree, node, Property::ObjectFit, fit);
    image_rendering_field(tree, node, image_rendering);
}

fn image_rendering_field(tree: &mut Styled, node: NodeId, image_rendering: i32) {
    let rendering = match proto::ImageRendering::try_from(image_rendering).unwrap_or_default() {
        proto::ImageRendering::Unspecified => None,
        proto::ImageRendering::Auto => Some("auto"),
        proto::ImageRendering::Smooth => Some("smooth"),
        proto::ImageRendering::Pixelated => Some("pixelated"),
    };
    keyword(tree, node, Property::ImageRendering, rendering);
}

/// The style fields of a geo mark on its `mark` node.
pub(crate) fn geo_mark(tree: &mut Styled, node: NodeId, mark: &geo_layer::Mark) {
    use geo_layer::Mark;
    match mark {
        Mark::Symbol(symbol) => filled(tree, node, symbol.filled),
        Mark::Text(text) => {
            text_fields(
                tree,
                node,
                TextFields {
                    font_family: &text.font_family,
                    max_lines: text.max_lines,
                    white_space: text.white_space,
                    text_overflow: text.text_overflow,
                    width_mode: text.width_mode,
                },
            );
            text_anchor(tree, node, text.align, text.baseline);
        }
        Mark::Image(image) => image_fields(
            tree,
            node,
            image.align,
            image.baseline,
            image.object_fit,
            image.image_rendering,
        ),
        Mark::Raster(raster) => {
            if let Ok(rendering) = proto::ImageRendering::try_from(raster.image_rendering) {
                image_fields(tree, node, 0, 0, 0, rendering as i32);
            }
        }
        Mark::Line(_) | Mark::Trail(_) | Mark::Rule(_) | Mark::Path(_) | Mark::Shape(_) => {}
    }
}

/// The sphere's fields of a `Geo` on the `sphere` of its geo plot: `sphere_fill`,
/// `sphere_stroke`, and `sphere_stroke_width` as its `fill`, its `stroke`, and its `stroke-width`.
pub(crate) fn sphere(tree: &mut Styled, node: NodeId, geo: &proto::Geo) {
    color(tree, node, Property::Fill, &geo.sphere_fill);
    color(tree, node, Property::Stroke, &geo.sphere_stroke);
    px(tree, node, Property::StrokeWidth, geo.sphere_stroke_width);
}

/// The nodes of the parts of a graticule.
#[derive(Clone, Debug)]
pub(crate) struct GraticuleNodes {
    pub(crate) grid: NodeId,
    pub(crate) label: NodeId,
}

/// A `Graticule` on its nodes.
pub(crate) fn graticule(tree: &mut Styled, nodes: &GraticuleNodes, graticule: &proto::Graticule) {
    color(tree, nodes.grid, Property::Stroke, &graticule.grid_stroke);
    px(
        tree,
        nodes.grid,
        Property::StrokeWidth,
        graticule.grid_stroke_width,
    );
    guide_labels(tree, nodes.label, graticule.labels.as_ref());
}

/// The fields that the text marks of every coordinate system share.
struct TextFields<'a> {
    font_family: &'a str,
    max_lines: Option<u32>,
    white_space: i32,
    text_overflow: i32,
    width_mode: i32,
}

/// The shared fields of a text mark on its `mark` node.
fn text_fields(tree: &mut Styled, node: NodeId, text: TextFields) {
    if !text.font_family.is_empty() {
        set(tree, node, Property::FontFamily, text.font_family);
    }
    if let Some(lines) = text.max_lines {
        set(tree, node, Property::MaxLines, &lines.to_string());
    }
    let white_space = match proto::WhiteSpace::try_from(text.white_space).unwrap_or_default() {
        proto::WhiteSpace::Unspecified => None,
        proto::WhiteSpace::Normal => Some("normal"),
        proto::WhiteSpace::Nowrap => Some("nowrap"),
    };
    keyword(tree, node, Property::WhiteSpace, white_space);
    let overflow = match proto::TextOverflow::try_from(text.text_overflow).unwrap_or_default() {
        proto::TextOverflow::Unspecified => None,
        proto::TextOverflow::Clip => Some("clip"),
        proto::TextOverflow::Ellipsis => Some("ellipsis"),
    };
    keyword(tree, node, Property::TextOverflow, overflow);
    let mode = match TextWidthMode::try_from(text.width_mode).unwrap_or_default() {
        TextWidthMode::Unspecified => None,
        TextWidthMode::Max => Some("max"),
        TextWidthMode::Fixed => Some("fixed"),
    };
    keyword(tree, node, Property::WidthMode, mode);
}

/// The keyword of a `PolarTextOrient`, or `None` when it is unspecified.
fn polar_orient(orient: i32) -> Option<&'static str> {
    match proto::PolarTextOrient::try_from(orient).ok()? {
        proto::PolarTextOrient::Unspecified => None,
        proto::PolarTextOrient::Radial => Some("radial"),
        proto::PolarTextOrient::Tangential => Some("tangential"),
    }
}

/// The style fields of a polar mark on its `mark` node.
pub(crate) fn polar_mark(tree: &mut Styled, node: NodeId, mark: &polar_layer::Mark) {
    use polar_layer::Mark;
    match mark {
        Mark::Symbol(symbol) => filled(tree, node, symbol.filled),
        Mark::Bar(bar) => px(tree, node, Property::CornerRadius, bar.corner_radius),
        Mark::Rect(rect) => {
            px(tree, node, Property::CornerRadius, rect.corner_radius);
            px(tree, node, Property::Inset, rect.inset);
        }
        Mark::Text(text) => {
            text_fields(
                tree,
                node,
                TextFields {
                    font_family: &text.font_family,
                    max_lines: text.max_lines,
                    white_space: text.white_space,
                    text_overflow: text.text_overflow,
                    width_mode: text.width_mode,
                },
            );
            let radius_side = match proto::RadiusSide::try_from(text.radius_side).ok() {
                Some(proto::RadiusSide::Outward) => Some("outward"),
                Some(proto::RadiusSide::Middle) => Some("middle"),
                Some(proto::RadiusSide::Inward) => Some("inward"),
                _ => None,
            };
            keyword(tree, node, Property::RadiusSide, radius_side);
            let theta_side = match proto::ThetaSide::try_from(text.theta_side).ok() {
                Some(proto::ThetaSide::Clockwise) => Some("clockwise"),
                Some(proto::ThetaSide::Middle) => Some("middle"),
                Some(proto::ThetaSide::Counterclockwise) => Some("counterclockwise"),
                _ => None,
            };
            keyword(tree, node, Property::ThetaSide, theta_side);
            keyword(
                tree,
                node,
                Property::TextOrient,
                polar_orient(text.text_orient),
            );
        }
        Mark::Line(_) | Mark::Trail(_) | Mark::Area(_) | Mark::Rule(_) => {}
    }
}

/// The nodes of an axis and its parts.
#[derive(Clone, Debug)]
pub(crate) struct AxisNodes {
    pub(crate) axis: NodeId,
    pub(crate) title: NodeId,
    pub(crate) label: NodeId,
    /// The variants of the `label` of an axis: an `other` over a column of lumps, which styles the
    /// label of the Other group, and a `null` where the scale has a NULL category, which styles
    /// its label.
    pub(crate) variants: crate::variants::Variants,
    pub(crate) tick: NodeId,
    pub(crate) rule: NodeId,
    pub(crate) grid: NodeId,
    /// The `level` of each level of a nested band axis, with its `label`.
    pub(crate) levels: Vec<(NodeId, NodeId)>,
}

/// The fields that an `Axis` and the axis of a colorbar share, on the axis's node and its parts.
#[allow(clippy::too_many_arguments)]
fn axis_fields(
    tree: &mut Styled,
    axis: NodeId,
    title: NodeId,
    label: NodeId,
    tick: NodeId,
    rule: NodeId,
    fields: AxisFields,
) {
    keyword(tree, axis, Property::Orient, side(fields.orient));
    guide_title(tree, title, fields.title);
    guide_labels(tree, label, fields.labels);
    shown(tree, tick, fields.ticks);
    shown(tree, rule, fields.rule);
    if let Some(count) = fields.value_count {
        set(tree, axis, Property::ValueCount, &count.to_string());
    }
    px(tree, tick, Property::Length, fields.tick_length);
    color(tree, tick, Property::Stroke, fields.tick_stroke);
    color(tree, rule, Property::Stroke, fields.rule_stroke);
}

/// The fields of an axis that an `Axis` and the axis of a colorbar share.
struct AxisFields<'a> {
    orient: i32,
    title: Option<&'a proto::Title>,
    labels: Option<&'a proto::Labels>,
    value_count: Option<f64>,
    ticks: Option<bool>,
    tick_length: Option<f32>,
    tick_stroke: &'a str,
    rule: Option<bool>,
    rule_stroke: &'a str,
}

/// An `Axis` on its nodes.
pub(crate) fn axis(tree: &mut Styled, nodes: &AxisNodes, axis: &proto::Axis) {
    axis_fields(
        tree,
        nodes.axis,
        nodes.title,
        nodes.label,
        nodes.tick,
        nodes.rule,
        AxisFields {
            orient: axis.orient,
            title: axis.title.as_ref(),
            labels: axis.labels.as_ref(),
            value_count: match axis.value_placement {
                Some(proto::axis::ValuePlacement::ValueCount(count)) => Some(count),
                _ => None,
            },
            ticks: axis.ticks,
            tick_length: axis.tick_length,
            tick_stroke: &axis.tick_stroke,
            rule: axis.rule,
            rule_stroke: &axis.rule_stroke,
        },
    );
    shown(tree, nodes.grid, axis.grid);
    color(tree, nodes.grid, Property::Stroke, &axis.grid_stroke);
    px(
        tree,
        nodes.grid,
        Property::StrokeWidth,
        axis.grid_stroke_width,
    );
    for (level, (_, label_node)) in axis.levels.iter().zip(&nodes.levels) {
        guide_labels(tree, *label_node, level.labels.as_ref());
    }
}

/// The `Axis` of `theta` or `radius` on its nodes, in a plot whose angles start at `start_angle`:
/// the fields of every axis, the orient of its labels, and its `angle`, which runs from the start
/// angle, so its initial 0 is the start angle, as an absent `angle` is.
pub(crate) fn polar_axis(
    tree: &mut Styled,
    nodes: &AxisNodes,
    axis_message: &proto::Axis,
    start_angle: f32,
) {
    axis(tree, nodes, axis_message);
    let angle = axis_message.angle.map(|angle| angle - start_angle);
    deg(tree, nodes.axis, Property::Angle, angle);
}

/// The nodes of a symbol legend and its parts.
#[derive(Clone, Debug)]
pub(crate) struct LegendNodes {
    pub(crate) legend: NodeId,
    pub(crate) title: NodeId,
    pub(crate) swatch: NodeId,
    pub(crate) label: NodeId,
    /// The variants of the `label` of a legend: an `other` over a column of lumps, which styles
    /// the label of the Other group, and a `null` where the scale has a NULL category, which
    /// styles its label.
    pub(crate) variants: crate::variants::Variants,
}

/// A `Legend` on its nodes.
pub(crate) fn legend(tree: &mut Styled, nodes: &LegendNodes, legend: &proto::Legend) {
    let node = nodes.legend;
    keyword(tree, node, Property::Orient, side(legend.orient));
    let wrap = match proto::LegendWrap::try_from(legend.wrap).unwrap_or_default() {
        proto::LegendWrap::Flow => Some("flow"),
        proto::LegendWrap::Grid => Some("grid"),
        // A count of columns lays out a grid.
        proto::LegendWrap::Unspecified => legend.columns.map(|_| "grid"),
    };
    keyword(tree, node, Property::Wrap, wrap);
    if let Some(columns) = legend.columns {
        set(tree, node, Property::Columns, &columns.to_string());
    }
    px(tree, node, Property::ColumnGap, legend.column_gap);
    px(tree, node, Property::RowGap, legend.row_gap);
    legend_box(tree, node, legend);
    if let Some(proto::legend::ValuePlacement::ValueCount(count)) = legend.value_placement {
        set(tree, node, Property::ValueCount, &count.to_string());
    }
    shown(tree, nodes.swatch, legend.swatches);
    guide_title(tree, nodes.title, legend.title.as_ref());
    guide_labels(tree, nodes.label, legend.labels.as_ref());
}

/// The box behind a legend on its `legend` node.
fn legend_box(tree: &mut Styled, node: NodeId, legend: &proto::Legend) {
    boxed(
        tree,
        node,
        &legend.background,
        &legend.border_color,
        None,
        legend.border_radius,
        legend.padding,
    );
}

/// The nodes of a colorbar and its parts.
#[derive(Clone, Debug)]
pub(crate) struct ColorbarNodes {
    pub(crate) legend: NodeId,
    pub(crate) title: NodeId,
    pub(crate) ramp: NodeId,
    pub(crate) label: NodeId,
    pub(crate) tick: NodeId,
    pub(crate) rule: NodeId,
}

/// A `Legend` in the form of a colorbar on its nodes.
pub(crate) fn colorbar(tree: &mut Styled, nodes: &ColorbarNodes, legend: &proto::Legend) {
    px(tree, nodes.ramp, Property::Thickness, legend.ramp_thickness);
    px(
        tree,
        nodes.ramp,
        Property::MaxLength,
        legend.ramp_max_length,
    );
    px(tree, nodes.ramp, Property::Margin, legend.ramp_margin);
    legend_box(tree, nodes.legend, legend);
    axis_fields(
        tree,
        nodes.legend,
        nodes.title,
        nodes.label,
        nodes.tick,
        nodes.rule,
        AxisFields {
            orient: legend.orient,
            title: legend.title.as_ref(),
            labels: legend.labels.as_ref(),
            value_count: match legend.value_placement {
                Some(proto::legend::ValuePlacement::ValueCount(count)) => Some(count),
                _ => None,
            },
            ticks: legend.ticks,
            tick_length: legend.tick_length,
            tick_stroke: &legend.tick_stroke,
            rule: legend.rule,
            rule_stroke: &legend.rule_stroke,
        },
    );
}

/// An `Attribution` on its `attribution` node.
pub(crate) fn attribution(tree: &mut Styled, node: NodeId, attribution: &proto::Attribution) {
    keyword(tree, node, Property::Orient, side(attribution.orient));
    keyword(
        tree,
        node,
        Property::TextAlign,
        text_align(attribution.text_align),
    );
    if !attribution.separator.is_empty() {
        let separator = &attribution.separator;
        let quoted = format!(
            "\"{}\"",
            separator.replace('\\', "\\\\").replace('"', "\\\"")
        );
        set(tree, node, Property::Separator, &quoted);
    }
    px(
        tree,
        node,
        Property::SeparatorSpace,
        attribution.separator_space,
    );
    font(
        tree,
        node,
        Font {
            family: &attribution.font_family,
            size: attribution.font_size,
            weight: attribution.font_weight,
            color: &attribution.color,
        },
    );
    px(tree, node, Property::LineGap, attribution.line_gap);
    boxed(
        tree,
        node,
        &attribution.background,
        &attribution.border_color,
        None,
        attribution.border_radius,
        attribution.padding,
    );
}

/// The range and the paddings of a scale's spec on its `scale` node: a palette as `scheme`, and a
/// list of values as `range`. `reverse` is content, which reverses the range that the styles
/// compute. The paddings of a nested band scale,
/// which can differ for each level, are content.
pub(crate) fn scale(
    tree: &mut Styled,
    node: NodeId,
    spec: &proto::Scale,
    chart: &avenger_chart::Chart,
) {
    use proto::scale::Type;
    match &spec.range {
        Some(proto::scale::Range::Scheme(palette)) => set(tree, node, Property::Scheme, palette),
        Some(proto::scale::Range::Values(values)) => {
            if let Some(value) = range_value(&chart.list_elements(values)) {
                tree.set_inline(node, Property::Range, value);
            }
        }
        None => {}
    }
    let number = |tree: &mut Styled, property: Property, value: Option<f64>| {
        if let Some(value) = value {
            set(tree, node, property, &value.to_string());
        }
    };
    match &spec.r#type {
        Some(Type::Band(band)) => {
            number(tree, Property::PaddingInner, band.padding_inner);
            number(tree, Property::PaddingOuter, band.padding_outer);
        }
        Some(Type::Point(point)) => number(tree, Property::PaddingOuter, point.padding),
        Some(Type::NestedBand(nested)) => {
            let list = |tree: &mut Styled, property: Property, values: &[f64]| {
                if !values.is_empty() {
                    let values: Vec<String> = values.iter().map(f64::to_string).collect();
                    set(tree, node, property, &values.join(" "));
                }
            };
            list(tree, Property::PaddingInner, &nested.padding_inner);
            list(tree, Property::PaddingOuter, &nested.padding_outer);
        }
        _ => {}
    }
}

pub(crate) fn layout(tree: &mut Styled, node: NodeId, p: &proto::Layout) {
    for (prop, text) in [
        (Property::Position, &p.position),
        (Property::Top, &p.top),
        (Property::Right, &p.right),
        (Property::Bottom, &p.bottom),
        (Property::Left, &p.left),
        (Property::AnchorName, &p.anchor_name),
        (Property::PositionAnchor, &p.position_anchor),
        (Property::PositionArea, &p.position_area),
    ] {
        if !text.is_empty() {
            set(tree, node, prop, text);
        }
    }

    use avenger_style::{
        values::{Calc, Unit},
        Value,
    };
    use proto::track::Size;
    boxed(
        tree,
        node,
        &p.background,
        &p.border_color,
        p.border_width,
        p.border_radius,
        None,
    );
    for (prop, template) in [
        (Property::GridTemplateColumns, &p.grid_template_columns),
        (Property::GridTemplateRows, &p.grid_template_rows),
    ] {
        if let Some(template) = template {
            let tracks = &template.tracks;
            tree.set_inline(
                node,
                prop,
                Value::Sequence(
                    tracks
                        .iter()
                        .map(|track| match track.size {
                            None => Value::Keyword("auto"),
                            Some(Size::Length(px)) => Value::Numeric(Calc::Leaf(px, Unit::Px)),
                            Some(Size::Fr(n)) => Value::Fraction(n),
                        })
                        .collect(),
                ),
            );
        }
    }
    px(tree, node, Property::ColumnGap, p.column_gap.or(p.gap));
    px(tree, node, Property::RowGap, p.row_gap.or(p.gap));
    px(
        tree,
        node,
        Property::PaddingTop,
        p.padding_top.or(p.padding),
    );
    px(
        tree,
        node,
        Property::PaddingRight,
        p.padding_right.or(p.padding),
    );
    px(
        tree,
        node,
        Property::PaddingBottom,
        p.padding_bottom.or(p.padding),
    );
    px(
        tree,
        node,
        Property::PaddingLeft,
        p.padding_left.or(p.padding),
    );
    keyword(
        tree,
        node,
        Property::Display,
        match p.display() {
            proto::LayoutDisplay::Flex => Some("flex"),
            proto::LayoutDisplay::Grid => Some("grid"),
            proto::LayoutDisplay::None => Some("none"),
            _ => None,
        },
    );
    keyword(
        tree,
        node,
        Property::FlexDirection,
        match p.flex_direction() {
            proto::FlexDirection::Row => Some("row"),
            proto::FlexDirection::Column => Some("column"),
            _ => None,
        },
    );
    keyword(
        tree,
        node,
        Property::FlexWrap,
        match p.flex_wrap() {
            proto::FlexWrap::Wrap => Some("wrap"),
            proto::FlexWrap::Nowrap => Some("nowrap"),
            _ => None,
        },
    );
    for (property, alignment) in [
        (Property::AlignItems, p.align_items()),
        (Property::JustifyItems, p.justify_items()),
    ] {
        keyword(
            tree,
            node,
            property,
            match alignment {
                proto::CrossAlignment::Start => Some("start"),
                proto::CrossAlignment::Center => Some("center"),
                proto::CrossAlignment::End => Some("end"),
                proto::CrossAlignment::Stretch => Some("stretch"),
                _ => None,
            },
        );
    }
    keyword(
        tree,
        node,
        Property::JustifyContent,
        match p.justify_content() {
            proto::JustifyContent::Normal => Some("normal"),
            proto::JustifyContent::Start => Some("start"),
            proto::JustifyContent::Center => Some("center"),
            proto::JustifyContent::End => Some("end"),
            proto::JustifyContent::SpaceBetween => Some("space-between"),
            proto::JustifyContent::SpaceAround => Some("space-around"),
            proto::JustifyContent::SpaceEvenly => Some("space-evenly"),
            proto::JustifyContent::Stretch => Some("stretch"),
            _ => None,
        },
    );
    cursor(tree, node, p.cursor());
}

pub(crate) fn cursor(tree: &mut Styled, node: NodeId, cursor: proto::Cursor) {
    use proto::Cursor as C;
    keyword(
        tree,
        node,
        Property::Cursor,
        match cursor {
            C::Unspecified => None,
            C::Auto => Some("auto"),
            C::Default => Some("default"),
            C::ContextMenu => Some("context-menu"),
            C::Help => Some("help"),
            C::Pointer => Some("pointer"),
            C::Progress => Some("progress"),
            C::Wait => Some("wait"),
            C::Cell => Some("cell"),
            C::Crosshair => Some("crosshair"),
            C::Text => Some("text"),
            C::VerticalText => Some("vertical-text"),
            C::Alias => Some("alias"),
            C::Copy => Some("copy"),
            C::Move => Some("move"),
            C::NoDrop => Some("no-drop"),
            C::NotAllowed => Some("not-allowed"),
            C::Grab => Some("grab"),
            C::Grabbing => Some("grabbing"),
            C::AllScroll => Some("all-scroll"),
            C::ZoomIn => Some("zoom-in"),
            C::ZoomOut => Some("zoom-out"),
            C::EResize => Some("e-resize"),
            C::NResize => Some("n-resize"),
            C::NeResize => Some("ne-resize"),
            C::NwResize => Some("nw-resize"),
            C::SResize => Some("s-resize"),
            C::SeResize => Some("se-resize"),
            C::SwResize => Some("sw-resize"),
            C::WResize => Some("w-resize"),
            C::EwResize => Some("ew-resize"),
            C::NsResize => Some("ns-resize"),
            C::NeswResize => Some("nesw-resize"),
            C::NwseResize => Some("nwse-resize"),
            C::ColResize => Some("col-resize"),
            C::RowResize => Some("row-resize"),
        },
    );
}

pub(crate) fn item(tree: &mut Styled, node: NodeId, p: &proto::LayoutItem) {
    for (prop, text) in [
        (Property::Position, &p.position),
        (Property::Top, &p.top),
        (Property::Right, &p.right),
        (Property::Bottom, &p.bottom),
        (Property::Left, &p.left),
        (Property::AnchorName, &p.anchor_name),
        (Property::PositionAnchor, &p.position_anchor),
        (Property::PositionArea, &p.position_area),
    ] {
        if !text.is_empty() {
            set(tree, node, prop, text);
        }
    }
    px(tree, node, Property::Width, p.width);
    px(tree, node, Property::Height, p.height);
    for class in &p.classes {
        tree.add_class(node, class.clone());
    }
    for (property, line) in [
        (Property::GridRowStart, p.row),
        (Property::GridColumnStart, p.column),
        (Property::GridRowEnd, p.row_span),
        (Property::GridColumnEnd, p.column_span),
    ] {
        if let Some(n) = line {
            tree.set_inline(node, property, avenger_style::Value::Integer(i64::from(n)));
        }
    }
    px(tree, node, Property::MinWidth, p.min_width);
    px(tree, node, Property::MaxWidth, p.max_width);
    px(tree, node, Property::MinHeight, p.min_height);
    px(tree, node, Property::MaxHeight, p.max_height);
    for (prop, value) in [
        (Property::FlexGrow, p.flex_grow),
        (Property::FlexShrink, p.flex_shrink),
    ] {
        if let Some(value) = value {
            set(tree, node, prop, &value.to_string());
        }
    }
    use proto::layout_item::Basis;
    match p.basis {
        Some(Basis::FlexBasis(v)) => px(tree, node, Property::FlexBasis, Some(v)),
        Some(Basis::AutoBasis(_)) => keyword(tree, node, Property::FlexBasis, Some("auto")),
        None => {}
    }
    for (property, alignment) in [
        (Property::AlignSelf, p.align_self()),
        (Property::JustifySelf, p.justify_self()),
    ] {
        keyword(
            tree,
            node,
            property,
            match alignment {
                proto::ItemAlignment::Start => Some("start"),
                proto::ItemAlignment::Center => Some("center"),
                proto::ItemAlignment::End => Some("end"),
                proto::ItemAlignment::Stretch => Some("stretch"),
                proto::ItemAlignment::Auto => Some("auto"),
                _ => None,
            },
        );
    }
}

pub(crate) fn text_box(tree: &mut Styled, node: NodeId, p: &proto::TextBox) {
    boxed(
        tree,
        node,
        &p.background,
        &p.border_color,
        p.border_width,
        p.border_radius,
        None,
    );
    font(
        tree,
        node,
        Font {
            family: &p.font_family,
            size: p.font_size,
            weight: p.font_weight,
            color: &p.color,
        },
    );
    keyword(tree, node, Property::TextAlign, text_align(p.text_align));
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use arrow::{
        array::{ArrayRef, Float64Array, ListArray, StringArray},
        datatypes::Float64Type,
    };
    use avenger_style::{
        values::{Calc, Unit},
        Value,
    };

    use super::range_value;

    #[test]
    fn range_value_preserves_patterns_colors_numbers_and_dash_lists() {
        let patterns: ArrayRef = Arc::new(StringArray::from(vec![
            "none",
            "dots 2",
            "diagonal-down; ink auto 0.35",
            "stripes 45 8 1.5 + stripes -45 8 1.5; ink rgba(26, 51, 153, 0.5) 1; anchor mark",
        ]));
        assert_eq!(
            range_value(&patterns),
            Some(Value::List(vec![
                Value::String("none".into()),
                Value::String("dots 2".into()),
                Value::String("diagonal-down; ink auto 0.35".into()),
                Value::String(
                    "stripes 45 8 1.5 + stripes -45 8 1.5; ink rgba(26, 51, 153, 0.5) 1; anchor mark"
                        .into()
                ),
            ]))
        );

        let colors: ArrayRef =
            Arc::new(StringArray::from(vec!["#4c78a8", "rgb(255, 0, 0)", "navy"]));
        let Some(Value::List(items)) = range_value(&colors) else {
            panic!("expected color list");
        };
        assert_eq!(items.len(), 3);
        assert!(items.iter().all(|item| matches!(item, Value::Color(_))));

        let numbers: ArrayRef = Arc::new(Float64Array::from(vec![0.3, 0.8]));
        assert_eq!(
            range_value(&numbers),
            Some(Value::List(vec![
                Value::Numeric(Calc::Leaf(0.3, Unit::Number)),
                Value::Numeric(Calc::Leaf(0.8, Unit::Number)),
            ]))
        );

        let dashes: ArrayRef = Arc::new(ListArray::from_iter_primitive::<Float64Type, _, _>([
            Some(vec![]),
            Some(vec![Some(1.0), Some(0.0)]),
            Some(vec![Some(4.0), Some(2.0)]),
        ]));
        assert_eq!(
            range_value(&dashes),
            Some(Value::List(vec![
                Value::Sequence(vec![]),
                Value::Sequence(vec![
                    Value::Numeric(Calc::Leaf(1.0, Unit::Number)),
                    Value::Numeric(Calc::Leaf(0.0, Unit::Number)),
                ]),
                Value::Sequence(vec![
                    Value::Numeric(Calc::Leaf(4.0, Unit::Number)),
                    Value::Numeric(Calc::Leaf(2.0, Unit::Number)),
                ]),
            ]))
        );
    }
}
