//! Reuse the encoded row, including selection masks and scaled colors. Only
//! channels won by a different CSS declaration need a replacement.
use super::*;
use crate::encode::at;
use std::mem;

fn differs(base: &ComputedStyle, style: &ComputedStyle) -> bool {
    [
        Property::Color,
        Property::Fill,
        Property::Stroke,
        Property::Opacity,
        Property::FillOpacity,
        Property::StrokeOpacity,
    ]
    .iter()
    .any(|&p| base.get(p) != style.get(p) || base.important(p) != style.important(p))
}

/// Save the exact paint displaced by a row override, including any
/// ancestor styles. Moving within the layer restores it without recascading.
#[derive(Clone)]
pub(super) struct RowPaint {
    fill: ColorOrGradient,
    stroke: ColorOrGradient,
    width: Option<f32>,
}

fn replace<T: Clone + Sync + PartialEq>(
    values: &mut ScalarOrArray<T>,
    len: usize,
    row: usize,
    value: T,
) -> T {
    let old = at(values, row);
    if old != value {
        if len == 1 {
            *values = ScalarOrArray::new_scalar(value);
        } else {
            values.set_at(len, row, value);
        }
    }
    old
}

impl RowPaint {
    fn swap(mut self, mark: &mut SceneMark, row: usize) -> Self {
        macro_rules! pair {
            ($m:expr) => {{
                let len = $m.len as usize;
                self.fill = replace(&mut $m.fill, len, row, self.fill);
                self.stroke = replace(&mut $m.stroke, len, row, self.stroke);
                self.width = self
                    .width
                    .map(|w| replace(&mut $m.stroke_width, len, row, w));
            }};
        }
        match mark {
            SceneMark::Rect(m) => pair!(m),
            SceneMark::Arc(m) => pair!(m),
            SceneMark::Symbol(m) => pair!(m),
            SceneMark::Path(m) => pair!(m),
            SceneMark::Rule(m) => {
                self.stroke = replace(&mut m.stroke, m.len as usize, row, self.stroke)
            }
            SceneMark::Text(m) => {
                if let ColorOrGradient::Color(c) = self.fill {
                    let m = Arc::make_mut(m);
                    self.fill =
                        ColorOrGradient::Color(replace(&mut m.color, m.len as usize, row, c));
                }
            }
            SceneMark::Area(m) => {
                mem::swap(&mut m.fill, &mut self.fill);
                mem::swap(&mut m.stroke, &mut self.stroke);
                if let Some(width) = &mut self.width {
                    mem::swap(&mut m.stroke_width, width);
                }
            }
            SceneMark::Line(m) => mem::swap(&mut m.stroke, &mut self.stroke),
            SceneMark::Trail(m) => mem::swap(&mut m.stroke, &mut self.stroke),
            _ => {}
        }
        self
    }
}

impl LayerPaint {
    fn changed(&self, a: &ComputedStyles, b: &ComputedStyles) -> bool {
        differs(&a[self.node], &b[self.node])
            || self
                .variants
                .nodes()
                .any(|(_, node)| differs(&a[node], &b[node]))
    }

    fn paint<'a>(&'a self, styles: &'a ComputedStyles) -> impl FnMut(usize) -> RowPaint + 'a {
        let mut fill = self.channels.resolver(styles, false);
        let mut stroke = self.channels.resolver(styles, true);
        move |row| {
            let index = match &self.rows {
                PaintRows::All => row,
                PaintRows::One(first) => *first,
                #[cfg(feature = "geo")]
                PaintRows::Points(indices) => indices[row],
            };
            let stroke = stroke(index);
            let width = self.hidden_width.map(|w| match stroke {
                ColorOrGradient::Color(c) if c[3] == 0. => 0.,
                _ => w,
            });
            RowPaint {
                fill: fill(index),
                stroke,
                width,
            }
        }
    }
}

type Override<'a> = Option<(&'a (String, usize), &'a ComputedStyles)>;

impl InteractionScene {
    pub(super) fn update(
        &self,
        marks: &mut [SceneMark],
        original: &[SceneMark],
        common: &ComputedStyles,
        changed: bool,
        hits: &[Override<'_>; 2],
        next: &mut Vec<(String, usize, RowPaint)>,
    ) {
        for (mark, source) in marks.iter_mut().zip(original) {
            if let (SceneMark::Group(g), SceneMark::Group(b)) = (&mut *mark, source) {
                self.update(&mut g.marks, &b.marks, common, changed, hits, next);
                continue;
            }
            let name = source.mark_name();
            if let Some(layer) = self.layers.get(name) {
                if changed {
                    *mark = source.clone();
                    if layer.changed(&self.base, common) {
                        let count = if matches!(layer.rows, PaintRows::One(_)) {
                            1
                        } else {
                            self.data.rows(name).map_or(1, |rows| rows.num_rows())
                        };
                        let mut paint = layer.paint(common);
                        for row in 0..count {
                            paint(row).swap(mark, row);
                        }
                    }
                } else {
                    for (_, row, saved) in self.previous.iter().filter(|(n, _, _)| n == name) {
                        saved.clone().swap(mark, *row);
                    }
                }
                for ((n, row), styles) in hits.iter().flatten() {
                    if n == name && layer.changed(common, styles) {
                        let saved = layer.paint(styles)(*row).swap(mark, *row);
                        next.push((n.clone(), *row, saved));
                    }
                }
            } else if changed {
                if let (Some(&node), SceneMark::Rect(rect)) =
                    (self.backgrounds.get(name), &mut *mark)
                {
                    let style = &common[node];
                    rect.fill =
                        ColorOrGradient::Color(style_color(style, Property::Background)).into();
                    rect.stroke =
                        ColorOrGradient::Color(style_color(style, Property::BorderColor)).into();
                }
                if let (Some(&node), SceneMark::Text(text)) = (self.labels.get(name), mark) {
                    Arc::make_mut(text).color = crate::guides::text_color(&common[node]).into();
                }
            }
        }
    }
}
