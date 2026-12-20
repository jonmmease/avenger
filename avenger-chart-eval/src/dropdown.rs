//! A compact list. The only in-flow box is the trigger. Row offsets are
//! computed once, so looking up a pointer or a visible range is logarithmic.
use crate::{
    guides::text_color,
    marks::{font_family, font_weight},
};
use avenger_chart::{proto::Dropdown, resolve::Occurrence};
use avenger_color::ColorOrGradient;
use avenger_common::types::TextBaseline;
use avenger_scenegraph::marks::{mark::SceneMark, rect::SceneRectMark, text::SceneTextMark};
use avenger_style::{ComputedStyle, Property};
use avenger_typst_label::LabelWidth;

type Color = [f32; 4];
type Bounds = [f32; 4];

#[derive(Debug, Clone)]
pub struct Select {
    pub owner: Occurrence,
    pub menu: Dropdown,
    pub rect: Bounds,
    pub tops: Vec<f32>,
    pub height: f32,
    pub extent: f32,
    pub limit: f32,
    pub selected: Option<usize>,
    pub disabled: bool,
    label: SceneTextMark,
    foreground: Color,
    background: Color,
    accent: Color,
    radius: f32,
}

fn rect([x, y, w, h]: Bounds, fill: Color, stroke: Color, width: f32, radius: f32) -> SceneMark {
    SceneRectMark {
        name: "dropdown".into(),
        x: x.into(),
        y: y.into(),
        width: Some(w.max(0.).into()),
        height: Some(h.max(0.).into()),
        fill: ColorOrGradient::Color(fill).into(),
        stroke: ColorOrGradient::Color(stroke).into(),
        stroke_width: width.into(),
        corner_radius: radius.into(),
        interactive: Some(false),
        ..Default::default()
    }
    .into()
}
fn alpha(mut color: Color, factor: f32) -> Color {
    color[3] *= factor;
    color
}

impl Select {
    pub(crate) fn new(
        owner: Occurrence,
        menu: &Dropdown,
        rect: Bounds,
        style: &ComputedStyle,
    ) -> Self {
        let height = (style.font_size() + 14.).max(26.);
        let mut extent = 3.;
        let mut group = "";
        let mut tops = Vec::with_capacity(menu.options.len());
        for row in &menu.options {
            if !row.group.is_empty() && group != row.group {
                extent += height;
            }
            group = &row.group;
            tops.push(extent);
            extent += height;
        }
        let selected = menu.options.iter().position(|r| r.token == menu.selected);
        let disabled = menu.disabled
            || !menu
                .options
                .iter()
                .any(|r| !r.disabled && (r.token != "NULL" || menu.selected != "NULL"));
        Self {
            owner,
            menu: menu.clone(),
            rect,
            tops,
            height,
            extent: extent + 3.,
            limit: height * 8. + 6.,
            selected,
            disabled,
            foreground: text_color(style),
            background: style.color(Property::Background).unwrap_or([1.; 4]),
            accent: style
                .color(Property::AccentColor)
                .unwrap_or([0.18, 0.45, 0.75, 1.]),
            radius: style.number(Property::BorderRadius).unwrap_or(6.),
            label: SceneTextMark {
                name: "dropdown-label".into(),
                interactive: Some(false),
                wrap: false,
                ellipsis: true,
                font: font_family(style).into(),
                font_weight: font_weight(style).into(),
                font_size: style.font_size().into(),
                baseline: TextBaseline::Middle.into(),
                ..Default::default()
            },
        }
    }
    fn text(&self, x: f32, y: f32, width: f32, s: &str, color: Color) -> SceneMark {
        SceneTextMark {
            x: x.into(),
            y: y.into(),
            width: LabelWidth::Max(width.max(1.)).into(),
            text: s.to_owned().into(),
            color: color.into(),
            ..self.label.clone()
        }
        .into()
    }
    pub fn value(&self) -> (&str, bool) {
        if let Some(i) = self.selected {
            let row = &self.menu.options[i];
            (&row.label, row.disabled)
        } else if self.menu.selected != "NULL" {
            (&self.menu.fallback, true)
        } else if self.menu.options.is_empty() {
            (&self.menu.empty_label, false)
        } else {
            (&self.menu.placeholder, false)
        }
    }
    pub fn face(&self, open: bool) -> [SceneMark; 2] {
        let [x, y, w, h] = self.rect;
        let (value, unavailable) = self.value();
        let message = if unavailable {
            format!("{value} (unavailable)")
        } else {
            value.to_owned()
        };
        let muted = self.selected.is_none() || self.disabled || unavailable;
        let color = alpha(self.foreground, if muted { 0.65 } else { 1. });
        [
            self.text(x + 10., y + h / 2., w - 38., &message, color),
            self.text(
                x + w - 21.,
                y + h / 2.,
                18.,
                if open { "▴" } else { "▾" },
                color,
            ),
        ]
    }
    pub fn list(&self, [_, height]: [f32; 2]) -> Bounds {
        let [x, y, w, h] = self.rect;
        let desired = self.extent.min(self.limit);
        let below = (height - y - h).max(0.);
        if below >= desired || below >= y {
            [x, y + h, w, below.min(desired)]
        } else {
            let size = y.min(desired);
            [x, y - size, w, size]
        }
    }
    pub fn hit(&self, y: f32) -> Option<usize> {
        let i = self.tops.partition_point(|&top| top <= y).checked_sub(1)?;
        (y < self.tops[i] + self.height && !self.menu.options[i].disabled).then_some(i)
    }
    pub fn paint(
        &self,
        list: Bounds,
        scroll: f32,
        cursor: usize,
        hover: Option<usize>,
        pressed: bool,
    ) -> Vec<SceneMark> {
        let [x, y, w, h] = self.rect;
        let [_, top, _, size] = list;
        let mut marks = vec![
            rect(
                [x + 1., y.min(top) + 1., w - 2., size + h - 2.],
                self.background,
                self.accent,
                2.,
                self.radius,
            ),
            rect(
                [x + 2., y.max(top), w - 4., 1.],
                alpha(self.foreground, 0.3),
                [0.; 4],
                0.,
                0.,
            ),
        ];
        marks.extend(self.face(true));
        let clip = Some(avenger_layout::Rect::new(
            x + 2.,
            top + 2.,
            (w - 4.).max(0.),
            (size - 4.).max(0.),
        ));
        let mut add = |mark| marks.push(avenger_geometry::place_mark(mark, 0, clip));
        let start = self.tops.partition_point(|t| *t + self.height <= scroll);
        for i in start..self.tops.len() {
            let row = &self.menu.options[i];
            let offset = self.tops[i] - scroll;
            if offset > size + self.height {
                break;
            }
            let y = top + offset;
            let mid = y + self.height / 2.;
            if !row.group.is_empty() && (i == 0 || row.group != self.menu.options[i - 1].group) {
                add(self.text(
                    x + 11.,
                    mid - self.height,
                    w - 22.,
                    &row.group,
                    alpha(self.foreground, 0.7),
                ));
            }
            let selected = self.selected == Some(i);
            let over = hover == Some(i);
            let color = if row.disabled {
                alpha(self.foreground, 0.48)
            } else {
                self.foreground
            };
            let fill = if over && pressed {
                0.25
            } else if over {
                0.16
            } else if selected {
                0.1
            } else {
                0.
            };
            add(rect(
                [x + 4., y + 1., w - 8., self.height - 2.],
                alpha(self.accent, fill),
                self.accent,
                if cursor == i { 1. } else { 0. },
                3.,
            ));
            if selected {
                add(self.text(x + 9., mid, 17., "✓", self.accent));
            }
            add(self.text(x + 27., mid, w - 40., &row.label, color));
        }
        if self.extent > size {
            add(rect(
                [
                    x + w - 7.,
                    top + size * scroll / self.extent,
                    3.,
                    size * size / self.extent,
                ],
                alpha(self.foreground, 0.5),
                [0.; 4],
                0.,
                1.5,
            ));
        }
        marks
    }
}
