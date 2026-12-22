//! Controlled single-line text input evaluation and painting on a `Layout` box.

use std::{ops::Range, sync::Arc};

use avenger_chart::{proto::TextInput, resolve::Occurrence};
use avenger_color::ColorOrGradient;
use avenger_common::types::{FontStyle, FontWeight, TextBaseline};
use avenger_layout::Size;
use avenger_scenegraph::marks::{
    group::{Clip, SceneGroup},
    mark::SceneMark,
    rect::SceneRectMark,
    text::{text_style, SceneTextMark},
};
use avenger_style::ComputedStyle;
use avenger_typst_label::{Affinity, LabelEngine, TextLayout, TextPosition};

use crate::{
    guides::text_color,
    marks::{font_family, font_style, font_weight},
    EvalError,
};

const DEFAULT_WIDTH: f32 = 180.0;
const CARET_WIDTH: f32 = 1.5;

/// Evaluated controlled text input primitive attached to an [`crate::EvaluatedBox`].
#[derive(Clone, Debug)]
pub struct TextField {
    pub owner: Occurrence,
    pub spec: TextInput,
    pub rect: [f32; 4],
    pub inner: [f32; 4],
    pub font_family: String,
    pub font_size: f32,
    pub font_weight: FontWeight,
    pub font_style: FontStyle,
    pub color: [f32; 4],
    pub placeholder_color: [f32; 4],
    pub selection_color: [f32; 4],
    pub caret_color: [f32; 4],
    pub in_panel: bool,
    pub disabled: bool,
}

/// Dynamic visual state painted for a [`TextField`].
#[derive(Clone, Debug)]
pub struct TextFieldPaint<'a> {
    pub text: &'a str,
    pub anchor: usize,
    pub caret: usize,
    pub scroll: f32,
    pub focused: bool,
    pub composition: Option<(&'a str, Option<Range<usize>>)>,
}

/// Intrinsic content size of a single-line text input before CSS padding and border.
pub(crate) fn intrinsic_size(style: &ComputedStyle) -> Size {
    let line_height = (style.font_size() * 1.35).ceil().max(16.0);
    Size::new(DEFAULT_WIDTH, line_height)
}

/// Replace spaces with no-break spaces so trailing spaces are measured and laid out visibly.
fn shown_text(value: &str) -> String {
    value
        .chars()
        .map(|c| match c {
            ' ' | '\t' | '\n' | '\r' => '\u{a0}',
            c => c,
        })
        .collect()
}

fn spaced(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r')
}

/// Laid-out single-line text with offset mapping between raw value bytes and shown NBSP bytes.
pub struct ShownLine {
    value: String,
    shown: String,
    layout: Arc<TextLayout>,
}

impl ShownLine {
    pub fn new(field: &TextField, value: &str, engine: &LabelEngine) -> Result<Self, EvalError> {
        let shown = shown_text(value);
        let mark = SceneTextMark {
            text: shown.clone().into(),
            font: field.font_family.clone().into(),
            font_size: field.font_size.into(),
            font_weight: field.font_weight.into(),
            font_style: field.font_style.into(),
            color: field.color.into(),
            baseline: TextBaseline::Alphabetic.into(),
            ..Default::default()
        };
        let label = mark.labels().next().expect("a text mark with one label");
        let layout = engine.text_layout(&label.label)?;
        Ok(Self {
            value: value.to_owned(),
            shown,
            layout,
        })
    }

    pub fn shown_offset(&self, offset: usize) -> usize {
        let offset = offset.min(self.value.len());
        self.value[..offset]
            .chars()
            .map(|c| {
                if spaced(c) {
                    '\u{a0}'.len_utf8()
                } else {
                    c.len_utf8()
                }
            })
            .sum()
    }

    pub fn offset_of(&self, shown_offset: usize) -> usize {
        let mut shown = 0;
        for (index, c) in self.value.char_indices() {
            if shown >= shown_offset {
                return index;
            }
            shown += if spaced(c) {
                '\u{a0}'.len_utf8()
            } else {
                c.len_utf8()
            };
        }
        self.value.len()
    }

    pub fn hit_test(&self, x: f32) -> TextPosition {
        self.layout.position_at([x, 0.0])
    }

    pub fn offset(&self, position: TextPosition) -> usize {
        self.offset_of(position.offset)
    }

    pub fn unit(&self, position: TextPosition, count: u32) -> Range<usize> {
        match count {
            ..=1 => {
                let offset = self.offset(position);
                offset..offset
            }
            2 => {
                let word = self.layout.word_at(position);
                self.offset_of(word.start)..self.offset_of(word.end)
            }
            _ => 0..self.value.len(),
        }
    }

    pub fn x(&self, offset: usize) -> f32 {
        let pos = TextPosition::new(self.shown_offset(offset), Affinity::Downstream);
        self.layout.caret(pos).x
    }

    pub fn width(&self) -> f32 {
        self.layout
            .selection_rects(0..self.shown.len())
            .iter()
            .map(|r| r.x + r.width)
            .fold(0.0, f32::max)
    }

    pub fn scroll(&self, caret: usize, scroll: f32, width: f32) -> f32 {
        let room = (width - CARET_WIDTH).max(0.0);
        let cx = self.x(caret);
        let end = self.width();
        scroll
            .clamp(cx - room, cx)
            .clamp(0.0, (end - room).max(0.0))
    }

    pub fn selection_rects(&self, range: Range<usize>) -> Vec<avenger_typst_label::TextRect> {
        let start = self.shown_offset(range.start);
        let end = self.shown_offset(range.end);
        self.layout.selection_rects(start..end)
    }
}

impl TextField {
    pub(crate) fn new(
        owner: Occurrence,
        spec: TextInput,
        rect: [f32; 4],
        inner: [f32; 4],
        style: &ComputedStyle,
        in_panel: bool,
    ) -> Self {
        let color = text_color(style);
        let placeholder_color = [color[0], color[1], color[2], color[3] * 0.5];
        let selection_color = [0.298, 0.471, 0.659, 0.28];
        let disabled = spec.disabled;
        Self {
            owner,
            spec,
            rect,
            inner,
            font_family: font_family(style),
            font_size: style.font_size(),
            font_weight: font_weight(style),
            font_style: font_style(style),
            color,
            placeholder_color,
            selection_color,
            caret_color: color,
            in_panel,
            disabled,
        }
    }

    pub fn line_metrics(&self, engine: &LabelEngine) -> [f32; 2] {
        let style = text_style(
            &self.font_family,
            self.font_size,
            self.font_weight,
            self.font_style,
            [0.0; 4],
        );
        engine
            .font_metrics(&style)
            .map_or([self.font_size; 2], |m| [m.ascent, m.ascent + m.descent])
    }

    pub fn layout(&self, value: &str, engine: &LabelEngine) -> Result<ShownLine, EvalError> {
        ShownLine::new(self, value, engine)
    }

    /// Paint the text field contents (text or placeholder, selection, IME underline, caret)
    /// clipped to the inner content box.
    pub fn paint(
        &self,
        state: &TextFieldPaint<'_>,
        engine: &LabelEngine,
    ) -> Result<Vec<SceneMark>, EvalError> {
        let [x, y, width, height] = self.inner;
        if width <= 0.0 || height <= 0.0 {
            return Ok(Vec::new());
        }
        let [ascent, line_height] = self.line_metrics(engine);
        let top = y + (height - line_height) * 0.5;
        let baseline = top + ascent;

        // Splice active IME composition into the displayed text if present.
        let (display, sel_range, caret, caret_shown, composing) =
            if let Some((comp_text, comp_cursor)) = &state.composition {
                let replace = state.anchor.min(state.caret)..state.anchor.max(state.caret);
                let mut merged =
                    String::with_capacity(state.text.len() - replace.len() + comp_text.len());
                merged.push_str(&state.text[..replace.start]);
                merged.push_str(comp_text);
                merged.push_str(&state.text[replace.end..]);
                let start = replace.start;
                let end = start + comp_text.len();
                let (caret, sel) = match comp_cursor {
                    Some(c) => (start + c.end, start + c.start..start + c.end),
                    None => (end, end..end),
                };
                (merged, sel, caret, comp_cursor.is_some(), Some(start..end))
            } else {
                let sel = state.anchor.min(state.caret)..state.anchor.max(state.caret);
                (state.text.to_owned(), sel, state.caret, true, None)
            };

        let shown = self.layout(&display, engine)?;
        let scroll = shown.scroll(caret, state.scroll, width);
        let text_x = x - scroll;
        let mut marks = Vec::new();

        if state.focused && !sel_range.is_empty() {
            for span in shown.selection_rects(sel_range.clone()) {
                marks.push(
                    SceneRectMark {
                        x: (text_x + span.x).into(),
                        y: top.into(),
                        width: Some(span.width.into()),
                        height: Some(line_height.into()),
                        fill: ColorOrGradient::Color(self.selection_color).into(),
                        stroke_width: 0.0.into(),
                        ..Default::default()
                    }
                    .into(),
                );
            }
        }

        if let Some(comp_range) = composing {
            for span in shown.selection_rects(comp_range) {
                marks.push(
                    SceneRectMark {
                        x: (text_x + span.x).into(),
                        y: (baseline + 1.5).into(),
                        width: Some(span.width.into()),
                        height: Some(1.0.into()),
                        fill: ColorOrGradient::Color(self.color).into(),
                        stroke_width: 0.0.into(),
                        ..Default::default()
                    }
                    .into(),
                );
            }
        }

        let (label_text, label_color) = if display.is_empty() && !self.spec.placeholder.is_empty() {
            (self.spec.placeholder.clone(), self.placeholder_color)
        } else {
            (shown.shown.clone(), self.color)
        };

        if !label_text.is_empty() {
            let color = if self.disabled {
                [
                    label_color[0],
                    label_color[1],
                    label_color[2],
                    label_color[3] * 0.5,
                ]
            } else {
                label_color
            };
            marks.push(
                SceneTextMark {
                    name: "text-input".into(),
                    text: label_text.into(),
                    x: text_x.into(),
                    y: baseline.into(),
                    color: color.into(),
                    font: self.font_family.clone().into(),
                    font_size: self.font_size.into(),
                    font_weight: self.font_weight.into(),
                    font_style: self.font_style.into(),
                    baseline: TextBaseline::Alphabetic.into(),
                    ..Default::default()
                }
                .into(),
            );
        }

        if state.focused && caret_shown && sel_range.is_empty() {
            let cx = text_x + shown.x(caret);
            marks.push(
                SceneRectMark {
                    x: cx.into(),
                    y: top.into(),
                    width: Some(CARET_WIDTH.into()),
                    height: Some(line_height.into()),
                    fill: ColorOrGradient::Color(self.caret_color).into(),
                    stroke_width: 0.0.into(),
                    ..Default::default()
                }
                .into(),
            );
        }

        Ok(vec![SceneGroup {
            name: format!("text_input {}", self.owner.id),
            clip: Clip::Rect {
                x,
                y,
                width,
                height,
            },
            marks,
            ..Default::default()
        }
        .into()])
    }

    pub fn paint_static(&self, engine: &LabelEngine) -> Result<Vec<SceneMark>, EvalError> {
        self.paint(
            &TextFieldPaint {
                text: &self.spec.value,
                anchor: 0,
                caret: 0,
                scroll: 0.0,
                focused: false,
                composition: None,
            },
            engine,
        )
    }

    /// Caret bounding rect for host IME candidate window placement.
    pub fn ime_rect(
        &self,
        text: &str,
        caret: usize,
        scroll: f32,
        engine: &LabelEngine,
    ) -> [f32; 4] {
        let [x, y, width, height] = self.inner;
        let [_, line_height] = self.line_metrics(engine);
        let top = y + (height - line_height) * 0.5;
        let cx = self
            .layout(text, engine)
            .map(|shown| {
                let scroll = shown.scroll(caret, scroll, width);
                x - scroll + shown.x(caret)
            })
            .unwrap_or(x);
        [cx, top, CARET_WIDTH, line_height]
    }
}
