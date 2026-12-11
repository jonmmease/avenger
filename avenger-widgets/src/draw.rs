//! Drawing and text measurement helpers for built-in widgets.

use std::sync::Arc;

use avenger_color::ColorOrGradient;
use avenger_common::types::{TextAlign, TextBaseline, TextSyntaxMode};
use avenger_scenegraph::marks::mark::SceneMark;
use avenger_scenegraph::marks::rect::SceneRectMark;
use avenger_scenegraph::marks::text::SceneTextMark;
use avenger_typst_label::{LabelError, TextBounds, TextLayout};

use crate::style::{TextStyle, WidgetStyle};
use crate::widget::WidgetContext;

/// A box as `[x, y, width, height]`.
pub(crate) type Bounds = [f32; 4];

/// The text of a label or a title and its syntax: plain text, which a `&str` or a `String` gives,
/// or Typst markup.
#[derive(Debug, Clone, PartialEq)]
pub struct Text {
    pub(crate) source: String,
    pub(crate) syntax: TextSyntaxMode,
}

impl From<&str> for Text {
    fn from(text: &str) -> Self {
        Self::plain(text)
    }
}

impl From<String> for Text {
    fn from(text: String) -> Self {
        Self::plain(text)
    }
}

impl From<&String> for Text {
    fn from(text: &String) -> Self {
        Self::plain(text.as_str())
    }
}

impl Text {
    /// `text` as it is.
    pub fn plain(text: impl Into<String>) -> Self {
        Self::new(text, TextSyntaxMode::Plain)
    }

    /// `source` as Typst markup, such as `*Weight* in $"kg"$`.
    pub fn markup(source: impl Into<String>) -> Self {
        Self::new(source, TextSyntaxMode::TypstMarkup)
    }

    /// `source` in the syntax `syntax`.
    pub fn new(source: impl Into<String>, syntax: TextSyntaxMode) -> Self {
        Self {
            source: source.into(),
            syntax,
        }
    }

    /// The source text.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// The syntax of the source text.
    pub fn syntax(&self) -> TextSyntaxMode {
        self.syntax
    }

    /// The text in the font of `text`, with its top left corner at `at`.
    pub(crate) fn mark(
        &self,
        name: &str,
        at: [f32; 2],
        color: [f32; 4],
        text: &TextStyle,
    ) -> SceneTextMark {
        SceneTextMark {
            name: name.to_string(),
            len: 1,
            text: self.source.clone().into(),
            text_syntax: self.syntax,
            x: at[0].into(),
            y: at[1].into(),
            align: TextAlign::Left.into(),
            baseline: TextBaseline::Top.into(),
            color: color.into(),
            font: text.font_family.clone().into(),
            font_size: text.font_size.into(),
            font_weight: text.font_weight.into(),
            font_style: text.font_style.into(),
            ..Default::default()
        }
    }

    /// The text's box in the font of `text`.
    pub(crate) fn bounds(
        &self,
        cx: &WidgetContext<'_>,
        text: &TextStyle,
    ) -> Result<TextBounds, LabelError> {
        let mark = self.mark("", [0.0; 2], [0.0; 4], text);
        let label = mark.labels().next().expect("a text mark with one label");
        cx.engine.bounds(&label.label)
    }

    /// The text's layout in the font of `text`, for carets and selections.
    pub(crate) fn layout(
        &self,
        cx: &WidgetContext<'_>,
        text: &TextStyle,
    ) -> Result<Arc<TextLayout>, LabelError> {
        let mark = self.mark("", [0.0; 2], [0.0; 4], text);
        let label = mark.labels().next().expect("a text mark with one label");
        cx.engine.text_layout(&label.label)
    }

    /// The text's width and height in the font of `text`, or zeros if typesetting fails. The
    /// widget reports the error when drawing.
    pub(crate) fn size(&self, cx: &WidgetContext<'_>, text: &TextStyle) -> [f32; 2] {
        self.bounds(cx, text)
            .map_or([0.0; 2], |bounds| [bounds.width, bounds.height])
    }
}

/// A box filled with `fill` and outlined with `border`.
pub(crate) fn rect(
    name: &str,
    [x, y, width, height]: Bounds,
    fill: [f32; 4],
    border: [f32; 4],
    border_width: f32,
    corner_radius: f32,
) -> SceneRectMark {
    SceneRectMark {
        name: name.to_string(),
        x: x.into(),
        y: y.into(),
        width: Some(width.into()),
        height: Some(height.into()),
        fill: ColorOrGradient::Color(fill).into(),
        stroke: ColorOrGradient::Color(border).into(),
        stroke_width: border_width.into(),
        corner_radius: corner_radius.into(),
        ..Default::default()
    }
}

/// A focus ring around `bounds`, whose corners have `corner_radius`.
pub(crate) fn focus_ring(bounds: Bounds, corner_radius: f32, style: &WidgetStyle) -> SceneMark {
    let [x, y, width, height] = bounds;
    let out = style.focus_offset + style.focus_width / 2.0;
    let ring_width = (width + 2.0 * out).max(0.0);
    let ring_height = (height + 2.0 * out).max(0.0);
    let rx = x + (width - ring_width) / 2.0;
    let ry = y + (height - ring_height) / 2.0;
    let ring = rect(
        "focus_ring",
        [rx, ry, ring_width, ring_height],
        [0.0; 4],
        style.focus_color,
        style.focus_width,
        (corner_radius + out).max(0.0),
    );
    SceneRectMark {
        interactive: Some(false),
        ..ring
    }
    .into()
}

/// An invisible hit target over `bounds`. Draw it after a control label so a press activates
/// the control instead of selecting text through an overlying text selection scene.
pub(crate) fn cover([x, y, width, height]: Bounds) -> SceneMark {
    SceneRectMark {
        name: "cover".to_string(),
        interactive: Some(true),
        x: x.into(),
        y: y.into(),
        width: Some(width.into()),
        height: Some(height.into()),
        ..Default::default()
    }
    .into()
}

/// Whether `bounds` contains `point`.
pub(crate) fn holds([x, y, width, height]: Bounds, [px, py]: [f32; 2]) -> bool {
    (x..=x + width).contains(&px) && (y..=y + height).contains(&py)
}
