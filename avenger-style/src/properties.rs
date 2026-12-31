//! The properties of the style language: their names, grammars, inheritance, initial values, and
//! the elements that accept them, which cover the style fields of the avenger-chart format.

use cssparser::Parser;

use crate::{
    values::{self, Syntax, Value},
    vocab::{
        with_views,
        Element::{self, *},
    },
};

pub(crate) const EDGE: Syntax = Syntax::Edge;
const LENGTH: Syntax = Syntax::Length { min: None };
const SIZE: Syntax = Syntax::Length { min: Some(0.0) };
const UNIT: Syntax = Syntax::Number {
    min: Some(0.0),
    max: Some(1.0),
};
const NON_NEGATIVE: Syntax = Syntax::Number {
    min: Some(0.0),
    max: None,
};
/// The paddings of a scale: one number, or one for each level of a nested band scale, outermost
/// first.
const PADDINGS: Syntax = Syntax::Any(&[NON_NEGATIVE, Syntax::Repeat(&NON_NEGATIVE, 2, 8)]);
const POSITIVE_INTEGER: Syntax = Syntax::Integer { min: 1 };
const SIZE_OR_AUTO: Syntax = Syntax::Any(&[SIZE, Syntax::Keywords(&["auto"])]);
const SIZE_OR_NONE: Syntax = Syntax::Any(&[SIZE, Syntax::Keywords(&["none"])]);
const PAINT: Syntax = Syntax::Any(&[Syntax::Keywords(&["auto", "none"]), Syntax::Color]);
const LINE_STYLE: Syntax = Syntax::Keywords(&["none", "solid", "dashed", "dotted"]);
const CURSOR: Syntax = Syntax::Keywords(&[
    "auto",
    "default",
    "context-menu",
    "help",
    "pointer",
    "progress",
    "wait",
    "cell",
    "crosshair",
    "text",
    "vertical-text",
    "alias",
    "copy",
    "move",
    "no-drop",
    "not-allowed",
    "grab",
    "grabbing",
    "all-scroll",
    "zoom-in",
    "zoom-out",
    "e-resize",
    "n-resize",
    "ne-resize",
    "nw-resize",
    "s-resize",
    "se-resize",
    "sw-resize",
    "w-resize",
    "ew-resize",
    "ns-resize",
    "nesw-resize",
    "nwse-resize",
    "col-resize",
    "row-resize",
]);
const OUTPUT_OR_AUTO: Syntax = Syntax::Any(&[Syntax::Keywords(&["auto"]), Syntax::OutputItem]);

/// The plot area can opt out of forced colors but has no independent display.
const ADJUSTABLE: &[Element] = with_views!(
    Chart,
    Tooltip,
    Tool,
    Title,
    Subtitle,
    Mark,
    Axis,
    Legend,
    Facet,
    Scale,
    Attribution,
    Graticule,
    Sphere,
    Level,
    Label,
    Tick,
    Rule,
    Grid,
    Swatch,
    Ramp,
    Empty,
    PlotArea,
);
const DISPLAYABLE: &[Element] = match ADJUSTABLE {
    [nodes @ .., PlotArea] => nodes,
    _ => unreachable!(),
};

/// The nodes that read `color`: through a text, a paint, `currentColor`, or the nodes below them.
const COLORED: &[Element] = with_views!(
    Chart,
    Tooltip,
    Tool,
    Title,
    Subtitle,
    PlotArea,
    Mark,
    Axis,
    Legend,
    Facet,
    Scale,
    Attribution,
    Graticule,
    Label,
    Tick,
    Rule,
    Grid,
    Swatch,
);
/// The nodes that draw text, and the nodes above them, which pass a font to them.
const FONTED: &[Element] = with_views!(
    Chart,
    Tooltip,
    Tool,
    Title,
    Subtitle,
    Mark,
    Axis,
    Legend,
    Facet,
    Attribution,
    Graticule,
    Label,
);
/// The nodes that draw text in a style of their own, and the nodes above them.
const STYLED_TEXTS: &[Element] = with_views!(Chart, Tooltip, Tool, Title, Subtitle, Mark, Label);
/// The nodes that lay out text in a box of their own: text marks, and the labels and titles of
/// guides.
const TEXT_BOXES: &[Element] = &[Mark, Title, Subtitle, Label];
/// The nodes that fill a shape or a text.
const FILLED: &[Element] = &[Mark, Title, Subtitle, Attribution, Label, Sphere, Swatch];
/// The nodes that stroke a line or an outline.
const STROKED: &[Element] = &[Mark, Tick, Rule, Grid, Sphere, Swatch];
const LINES: &[Element] = &[Mark, Tick, Rule, Grid];
/// The lines and the outline of a geo plot's sphere.
const OUTLINES: &[Element] = &[Mark, Tick, Rule, Grid, Sphere, Swatch];
const PADDED: &[Element] = with_views!(Chart, Tooltip, Legend, Attribution);
const BOXES: &[Element] = with_views!(Chart, Tooltip, PlotArea, Legend, Attribution, Empty);
const ITEMS: &[Element] = Element::LAYOUT_ITEMS;
/// The nodes that can have keyboard focus, which draw a focus ring.
const FOCUS: &[Element] = &[Component, Tool, Layout];
const MARK: &[Element] = &[Mark];
const GAPPED: &[Element] = &[
    Layout,
    HConcat,
    VConcat,
    Wrap,
    FacetRow,
    FacetColumn,
    FacetWrap,
    Legend,
];
const WRAPPED: &[Element] = &[Wrap, FacetWrap];
const PLOT_AREA: &[Element] = &[PlotArea];
const SCALE: &[Element] = &[Scale];

// The sets of elements of the properties are bits of a `u64`.
const _: () = assert!(Element::ALL.len() <= 64);

/// A set of elements as bits, by their positions in `Element`, up to 64 elements.
const fn element_mask(elements: &[Element]) -> u64 {
    let mut mask = 0;
    let mut index = 0;
    while index < elements.len() {
        mask |= 1 << elements[index] as u32;
        index += 1;
    }
    mask
}

macro_rules! properties {
    ($($variant:ident = $name:literal, $inherited:literal, $syntax:expr, $initial:literal, $elements:expr;)+) => {
        /// A longhand property.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum Property {
            $($variant,)+
        }

        impl Property {
            pub const ALL: &'static [Property] = &[$(Property::$variant,)+];

            /// The property's CSS name.
            pub fn name(self) -> &'static str {
                match self {
                    $(Property::$variant => $name,)+
                }
            }

            /// The property of a CSS name.
            pub fn from_name(name: &str) -> Option<Property> {
                match name {
                    $($name => Some(Property::$variant),)+
                    _ => None,
                }
            }

            /// The grammar of the property's values: the union of its grammars on every element
            /// that accepts it.
            pub fn syntax(self) -> &'static Syntax {
                match self {
                    $(Property::$variant => {
                        const SYNTAX: Syntax = $syntax;
                        &SYNTAX
                    })+
                }
            }

            /// Whether a node without a declaration of the property takes its parent's value.
            #[inline]
            pub fn is_inherited(self) -> bool {
                const INHERITED: &[bool] = &[$($inherited,)+];
                INHERITED[self as usize]
            }

            /// The elements of `elements` as bits, by their positions in `Element`.
            #[inline]
            fn element_mask(self) -> u64 {
                const MASKS: &[u64] = &[$(element_mask($elements),)+];
                MASKS[self as usize]
            }

            /// The initial value, as CSS text. Some properties have an initial value that depends
            /// on the node, which the cascade gives instead.
            pub fn initial(self) -> &'static str {
                match self {
                    $(Property::$variant => $initial,)+
                }
            }

            /// The elements whose nodes accept the property. A declaration on another node has no
            /// effect.
            pub fn elements(self) -> &'static [Element] {
                match self {
                    $(Property::$variant => $elements,)+
                }
            }
        }
    };
}

properties! {
    // Size and composition.
    Width = "width", false, SIZE_OR_AUTO, "auto", with_views!(PlotArea, Mark, Empty);
    Height = "height", false, SIZE_OR_AUTO, "auto", with_views!(PlotArea, Mark, Empty);
    Position = "position", false, Syntax::Keywords(&["static", "relative", "absolute"]), "static", ITEMS;
    Top = "top", false, EDGE, "auto", ITEMS;
    Right = "right", false, EDGE, "auto", ITEMS;
    Bottom = "bottom", false, EDGE, "auto", ITEMS;
    Left = "left", false, EDGE, "auto", ITEMS;
    AnchorName = "anchor-name", false, Syntax::Any(&[Syntax::DashedIdent, Syntax::Keywords(&["none"])]), "none", with_views!(PlotArea);
    PositionAnchor = "position-anchor", false, Syntax::Any(&[Syntax::DashedIdent, Syntax::Keywords(&["auto"])]), "auto", ITEMS;
    PositionArea = "position-area", false, Syntax::Keywords(&["none", "center"]), "none", ITEMS;
    ContainIntrinsicWidth = "contain-intrinsic-width", false, SIZE_OR_NONE, "none", PLOT_AREA;
    ContainIntrinsicHeight = "contain-intrinsic-height", false, SIZE_OR_NONE, "none", PLOT_AREA;
    AspectRatio = "aspect-ratio", false, Syntax::Any(&[Syntax::Ratio, Syntax::Keywords(&["auto", "none"])]), "auto", PLOT_AREA;
    Step = "step", false, SIZE_OR_NONE, "none", SCALE;
    PaddingTop = "padding-top", false, SIZE, "0", PADDED;
    PaddingRight = "padding-right", false, SIZE, "0", PADDED;
    PaddingBottom = "padding-bottom", false, SIZE, "0", PADDED;
    PaddingLeft = "padding-left", false, SIZE, "0", PADDED;
    Columns = "columns", false, Syntax::Any(&[POSITIVE_INTEGER, Syntax::Keywords(&["auto", "none"])]), "auto", &[HConcat, Legend];
    MaxColumns = "max-columns", false, Syntax::Any(&[POSITIVE_INTEGER, Syntax::Keywords(&["none"])]), "none", WRAPPED;
    MinColumnWidth = "min-column-width", false, SIZE_OR_AUTO, "auto", WRAPPED;
    Align = "align", false, Syntax::Any(&[Syntax::Boolean, Syntax::Keywords(&["auto", "left", "center", "right"])]), "auto", &[PlotArea, Mark];
    FlexDirection = "flex-direction", false, Syntax::Keywords(&["row", "column"]), "row", &[Layout];
    FlexWrap = "flex-wrap", false, Syntax::Keywords(&["nowrap", "wrap"]), "nowrap", &[Layout];
    GridTemplateColumns = "grid-template-columns", false, Syntax::GridTemplate, "none", &[Layout];
    GridTemplateRows = "grid-template-rows", false, Syntax::GridTemplate, "none", &[Layout];
    GridColumnStart = "grid-column-start", false, Syntax::GridStart, "auto", ITEMS;
    GridColumnEnd = "grid-column-end", false, Syntax::GridEnd, "auto", ITEMS;
    GridRowStart = "grid-row-start", false, Syntax::GridStart, "auto", ITEMS;
    GridRowEnd = "grid-row-end", false, Syntax::GridEnd, "auto", ITEMS;
    JustifyItems = "justify-items", false, Syntax::Keywords(&["start", "center", "end", "stretch"]), "stretch", &[Layout];
    JustifySelf = "justify-self", false, Syntax::Keywords(&["auto", "start", "center", "end", "stretch"]), "auto", ITEMS;
    AlignItems = "align-items", false, Syntax::Keywords(&["start", "center", "end", "stretch"]), "stretch", &[Layout];
    JustifyContent = "justify-content", false, Syntax::Keywords(&["normal", "start", "center", "end", "space-between", "space-around", "space-evenly", "stretch"]), "normal", &[Layout];
    AlignSelf = "align-self", false, Syntax::Keywords(&["auto", "start", "center", "end", "stretch"]), "auto", ITEMS;
    FlexGrow = "flex-grow", false, NON_NEGATIVE, "0", ITEMS;
    FlexShrink = "flex-shrink", false, NON_NEGATIVE, "1", ITEMS;
    FlexBasis = "flex-basis", false, SIZE_OR_AUTO, "auto", ITEMS;
    MinWidth = "min-width", false, SIZE_OR_AUTO, "auto", with_views!(PlotArea, Empty);
    MinHeight = "min-height", false, SIZE_OR_AUTO, "auto", with_views!(PlotArea, Empty);
    RowGap = "row-gap", false, SIZE, "0", GAPPED;
    ColumnGap = "column-gap", false, SIZE, "0", GAPPED;

    // Paint and marks.
    Color = "color", true, Syntax::Color, "black", COLORED;
    Fill = "fill", true, PAINT, "auto", FILLED;
    Stroke = "stroke", true, PAINT, "auto", STROKED;
    Opacity = "opacity", false, UNIT, "1", MARK;
    FillOpacity = "fill-opacity", false, UNIT, "1", MARK;
    StrokeOpacity = "stroke-opacity", false, UNIT, "1", MARK;
    StrokeWidth = "stroke-width", false, SIZE, "1", OUTLINES;
    StrokeDasharray = "stroke-dasharray", false, Syntax::Any(&[Syntax::Keywords(&["none"]), Syntax::Dash]), "none", LINES;
    StrokeLinecap = "stroke-linecap", false, Syntax::Keywords(&["butt", "round", "square"]), "butt", MARK;
    StrokeLinejoin = "stroke-linejoin", false, Syntax::Keywords(&["miter", "round", "bevel"]), "miter", MARK;
    Shape = "shape", false, Syntax::Shape, "circle", &[Mark, Swatch];
    Angle = "angle", false, Syntax::Any(&[Syntax::Angle, Syntax::Keywords(&["auto"])]), "0", &[Mark, Title, Axis, Label];
    Size = "size", false, Syntax::Any(&[NON_NEGATIVE, Syntax::Percentage, Syntax::Keywords(&["auto"])]), "30", &[Mark, Swatch];
    ContinuousSize = "continuous-size", false, SIZE, "5", MARK;
    BinSpacing = "bin-spacing", false, SIZE, "0", MARK;
    BandPosition = "band-position", false, UNIT, "0.5", MARK;
    CornerRadius = "corner-radius", false, SIZE, "0", MARK;
    PadAngle = "pad-angle", false, Syntax::Angle, "0", MARK;
    Inset = "inset", false, SIZE, "0", MARK;
    Baseline = "baseline", false, Syntax::Keywords(&["top", "middle", "bottom", "alphabetic", "line-top", "line-bottom"]), "middle", MARK;
    WidthMode = "width-mode", false, Syntax::Keywords(&["max", "fixed"]), "max", MARK;
    WhiteSpace = "white-space", false, Syntax::Keywords(&["normal", "nowrap"]), "normal", TEXT_BOXES;
    TextOverflow = "text-overflow", false, Syntax::Keywords(&["clip", "ellipsis"]), "clip", TEXT_BOXES;
    RadiusSide = "radius-side", false, Syntax::Keywords(&["outward", "middle", "inward"]), "outward", MARK;
    ThetaSide = "theta-side", false, Syntax::Keywords(&["clockwise", "middle", "counterclockwise"]), "middle", MARK;
    TextOrient = "text-orient", false, Syntax::Keywords(&["horizontal", "radial", "tangential"]), "horizontal", &[Mark, Label];
    ObjectFit = "object-fit", false, Syntax::Keywords(&["contain", "fill"]), "contain", MARK;
    ImageRendering = "image-rendering", false, Syntax::Keywords(&["auto", "smooth", "pixelated"]), "auto", MARK;
    Pattern = "pattern", false, Syntax::Pattern, "none", &[Mark, Swatch];

    // Text.
    FontSize = "font-size", true, SIZE, "1rem", FONTED;
    FontWeight = "font-weight", true, Syntax::FontWeight, "normal", FONTED;
    FontFamily = "font-family", true, Syntax::FontFamilies, "sans-serif", FONTED;
    FontStyle = "font-style", true, Syntax::Keywords(&["normal", "italic"]), "normal", STYLED_TEXTS;
    LineHeight = "line-height", true, Syntax::Any(&[Syntax::Keywords(&["normal"]), Syntax::Number { min: Some(0.0), max: None }, SIZE]), "normal", with_views!(Chart, Tooltip, Tool, Mark, Axis, Legend, Facet, Graticule, Title, Subtitle, Label);
    MaxWidth = "max-width", false, SIZE_OR_NONE, "none", with_views!(PlotArea, Mark, Title, Subtitle, Label, Empty);
    MaxHeight = "max-height", false, SIZE_OR_NONE, "none", with_views!(PlotArea, Empty);
    MaxLines = "max-lines", false, Syntax::Any(&[POSITIVE_INTEGER, Syntax::Keywords(&["none"])]), "none", TEXT_BOXES;
    TextAlign = "text-align", false, Syntax::Keywords(&["start", "center", "end", "auto"]), "auto", &[Title, Label, Attribution, TextBox];
    VerticalAlign = "vertical-align", false, Syntax::Keywords(&["top", "middle", "bottom", "alphabetic", "auto"]), "auto", &[Label];

    // Guides.
    Orient = "orient", false, Syntax::Keywords(&["top", "bottom", "left", "right", "top-left", "top-right", "bottom-left", "bottom-right"]), "bottom", &[Axis, Legend, Facet, Title, Attribution, Component, Layout, TextBox, Plot];
    Wrap = "wrap", false, Syntax::Keywords(&["flow", "grid"]), "flow", &[Legend];
    ValueCount = "value-count", false, Syntax::Any(&[Syntax::Number { min: Some(0.0), max: None }, Syntax::Keywords(&["auto"])]), "auto", &[Axis, Legend];
    ValueSpacing = "value-spacing", false, SIZE_OR_AUTO, "auto", &[Axis];
    ValueThinning = "value-thinning", false, Syntax::Boolean, "false", &[Axis];
    MaxEntries = "max-entries", false, Syntax::Any(&[Syntax::Integer { min: 2 }, Syntax::Keywords(&["none"])]), "none", &[Legend];
    Length = "length", false, SIZE, "5", &[Tick];
    Margin = "margin", false, LENGTH, "0", &[Label, Title, Ramp];
    Offset = "offset", false, LENGTH, "0", &[Axis, Legend, Facet, Title, Attribution, Component, Layout, TextBox, Plot];
    Thickness = "thickness", false, SIZE, "16", &[Ramp];
    MaxLength = "max-length", false, SIZE_OR_NONE, "none", &[Ramp];
    Overlap = "overlap", false, Syntax::Keywords(&["none", "parity", "greedy"]), "none", &[Label];
    Separator = "separator", false, Syntax::String, "\" · \"", &[Attribution];
    SeparatorSpace = "separator-space", false, SIZE, "4", &[Attribution];
    LineGap = "line-gap", false, SIZE, "2", &[Attribution];

    // Boxes, visibility, focus, and forced colors.
    Background = "background", false, Syntax::Color, "transparent", BOXES;
    BorderWidth = "border-width", false, SIZE, "1", BOXES;
    BorderStyle = "border-style", false, LINE_STYLE, "none", BOXES;
    BorderColor = "border-color", false, Syntax::Color, "currentColor", BOXES;
    BorderRadius = "border-radius", false, SIZE, "0", BOXES;
    // The focus ring of a widget, which applies only through `:focus-visible`. `auto` keeps the
    // widget's own style and color.
    OutlineWidth = "outline-width", false, SIZE, "2", FOCUS;
    OutlineStyle = "outline-style", false, Syntax::Keywords(&["auto", "none", "solid"]), "auto", FOCUS;
    OutlineColor = "outline-color", false, Syntax::Any(&[Syntax::Keywords(&["auto"]), Syntax::Color]), "auto", FOCUS;
    OutlineOffset = "outline-offset", false, LENGTH, "2", FOCUS;
    // Whether the node draws: `true` or `block` draws it, `false` or `none` hides it, and `auto`
    // lets the guide decide.
    Display = "display", false, Syntax::Any(&[Syntax::Boolean, Syntax::Keywords(&["auto", "block", "none", "flex", "grid"])]), "true", DISPLAYABLE;
    Cursor = "cursor", true, CURSOR, "auto", ADJUSTABLE;
    ForcedColorAdjust = "forced-color-adjust", true, Syntax::Keywords(&["auto", "none"]), "auto", ADJUSTABLE;

    // Scales.
    Scheme = "scheme", false, Syntax::Scheme, "auto", SCALE;
    Range = "range", false, Syntax::Any(&[Syntax::Keywords(&["auto"]), Syntax::OutputList]), "auto", SCALE;
    Unknown = "unknown", false, OUTPUT_OR_AUTO, "auto", SCALE;
    Other = "other", false, OUTPUT_OR_AUTO, "auto", SCALE;
    PaddingInner = "padding-inner", false, PADDINGS, "0.1", SCALE;
    PaddingOuter = "padding-outer", false, PADDINGS, "0.05", SCALE;
}

impl Property {
    /// Whether the property draws the focus ring, which applies only through `:focus-visible`.
    pub fn is_outline(self) -> bool {
        matches!(
            self,
            Property::OutlineWidth
                | Property::OutlineStyle
                | Property::OutlineColor
                | Property::OutlineOffset
        )
    }

    #[inline]
    /// Whether the property applies to `element`. Every property applies to a variant of its
    /// parent, `other` or `null`, which takes what its parent takes.
    pub fn applies_to(self, element: Element) -> bool {
        element.is_variant() || self.element_mask() & (1 << element as u32) != 0
    }

    /// Parses a value of the property from CSS text without `var()`, `env()`, or a CSS-wide
    /// keyword, such as the value of a style field of a chart.
    pub fn parse_value(self, text: &str) -> Option<Value> {
        let mut input = Parser::new(text);
        values::parse_all(self.syntax(), &mut input).ok()
    }
}

/// A shorthand property, which a stylesheet writes and which sets its longhands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Shorthand {
    /// One to four lengths for the sides, and with one number the paddings of a scale.
    Padding,
    Inset,
    Border,
    Outline,
    /// One length for rows and columns, or two for rows and then columns.
    Gap,
    Flex,
    GridColumn,
    GridRow,
    /// `none`, or one length for the width and the height, or two for the width and then the
    /// height, that a plot counts at when nothing gives it a size.
    ContainIntrinsicSize,
    /// Every property except the outline properties and the custom properties. It takes only a
    /// CSS-wide keyword.
    All,
}

impl Shorthand {
    pub const ALL: &'static [Shorthand] = &[
        Shorthand::Inset,
        Shorthand::Padding,
        Shorthand::Border,
        Shorthand::Outline,
        Shorthand::Gap,
        Shorthand::Flex,
        Shorthand::GridColumn,
        Shorthand::GridRow,
        Shorthand::ContainIntrinsicSize,
        Shorthand::All,
    ];

    pub fn from_name(name: &str) -> Option<Shorthand> {
        Some(match name {
            "inset" => Shorthand::Inset,
            "padding" => Shorthand::Padding,
            "border" => Shorthand::Border,
            "outline" => Shorthand::Outline,
            "grid-column" => Shorthand::GridColumn,
            "grid-row" => Shorthand::GridRow,
            "flex" => Shorthand::Flex,
            "gap" => Shorthand::Gap,
            "contain-intrinsic-size" => Shorthand::ContainIntrinsicSize,
            "all" => Shorthand::All,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Shorthand::Inset => "inset",
            Shorthand::Padding => "padding",
            Shorthand::Border => "border",
            Shorthand::Outline => "outline",
            Shorthand::Gap => "gap",
            Shorthand::GridColumn => "grid-column",
            Shorthand::GridRow => "grid-row",
            Shorthand::Flex => "flex",
            Shorthand::ContainIntrinsicSize => "contain-intrinsic-size",
            Shorthand::All => "all",
        }
    }

    /// The longhands that the shorthand sets.
    pub fn longhands(self) -> Vec<Property> {
        match self {
            Shorthand::Inset => vec![
                Property::Top,
                Property::Right,
                Property::Bottom,
                Property::Left,
                Property::Inset,
            ],
            Shorthand::Padding => vec![
                Property::PaddingTop,
                Property::PaddingRight,
                Property::PaddingBottom,
                Property::PaddingLeft,
                Property::PaddingInner,
                Property::PaddingOuter,
            ],
            Shorthand::Border => vec![
                Property::BorderWidth,
                Property::BorderStyle,
                Property::BorderColor,
            ],
            Shorthand::Outline => vec![
                Property::OutlineWidth,
                Property::OutlineStyle,
                Property::OutlineColor,
            ],
            Shorthand::GridColumn => vec![Property::GridColumnStart, Property::GridColumnEnd],
            Shorthand::GridRow => vec![Property::GridRowStart, Property::GridRowEnd],
            Shorthand::Flex => vec![
                Property::FlexGrow,
                Property::FlexShrink,
                Property::FlexBasis,
            ],
            Shorthand::Gap => vec![Property::RowGap, Property::ColumnGap],
            Shorthand::ContainIntrinsicSize => vec![
                Property::ContainIntrinsicWidth,
                Property::ContainIntrinsicHeight,
            ],
            Shorthand::All => (Property::ALL.iter())
                .copied()
                .filter(|property| !property.is_outline())
                .collect(),
        }
    }

    /// Whether the shorthand sets outline properties, which apply only through `:focus-visible`.
    pub fn is_outline(self) -> bool {
        self == Shorthand::Outline
    }
}
