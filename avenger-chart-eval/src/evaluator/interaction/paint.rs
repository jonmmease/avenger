//! Reuse the encoded row, including selection masks and scaled colors. Only
//! channels won by a different CSS declaration need a replacement.
use super::*;
use crate::encode::at;
use avenger_color::apply_opacity_to_color;

type Colors = ScalarOrArray<ColorOrGradient>;
#[derive(Clone)]
pub(super) struct Channels {
    color: Option<Colors>,
    paint: [(Colors, bool); 2],
    opacity: [Option<ScalarOrArray<f32>>; 3],
}
fn get<T: Sync + Clone>(array: &ScalarOrArray<T>, row: usize) -> T {
    at(array, if row < array.len() { row } else { 0 })
}

impl Channels {
    pub(super) fn new(rows: &LayerRows) -> Result<Self> {
        let paint = |p, c| -> Result<_> {
            if let Some(colors) = rows.colors(c)? {
                return Ok((colors, true));
            }
            Ok((rows.paint_of(p, c)?, false))
        };
        Ok(Self {
            color: rows.colors(Channel::Color)?,
            paint: [
                paint(Property::Fill, Channel::Fill)?,
                paint(Property::Stroke, Channel::Stroke)?,
            ],
            opacity: [
                rows.numbers(Channel::Opacity)?,
                rows.numbers(Channel::FillOpacity)?,
                rows.numbers(Channel::StrokeOpacity)?,
            ],
        })
    }
    fn value(
        &self,
        node: NodeId,
        styles: &ComputedStyles,
        base: &ComputedStyle,
        row: usize,
        stroke: bool,
    ) -> ColorOrGradient {
        let style = &styles[node];
        let i = usize::from(stroke);
        let prop = [Property::Fill, Property::Stroke][i];
        let (encoded, inline) = &self.paint[i];
        let paint = if (*inline && !style.important(prop))
            || (!*inline
                && base.get(prop) == style.get(prop)
                && base.get(Property::Color) == style.get(Property::Color)
                && base.important(prop) == style.important(prop)
                && base.important(Property::Color) == style.important(Property::Color))
        {
            get(encoded, row)
        } else {
            let color = self
                .color
                .as_ref()
                .filter(|_| !style.important(Property::Color))
                .map(|a| get(a, row));
            let paint = match color {
                Some(ColorOrGradient::Color(c)) => styles.paint_with(node, prop, c),
                _ => style.paint(prop),
            };
            match paint {
                Paint::Color(c) => ColorOrGradient::Color(c),
                Paint::None => ColorOrGradient::transparent(),
            }
        };
        let opacity = |index: usize, p| {
            self.opacity[index]
                .as_ref()
                .filter(|_| !style.important(p))
                .map_or_else(|| style.number(p).unwrap_or(1.), |v| get(v, row))
        };
        apply_opacity_to_color(
            &paint,
            opacity(0, Property::Opacity)
                * opacity(i + 1, [Property::FillOpacity, Property::StrokeOpacity][i]),
        )
    }
}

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

fn set<T: Clone + Sync + PartialEq>(
    values: &mut ScalarOrArray<T>,
    len: usize,
    row: usize,
    value: T,
) {
    if row < len && get(values, row) != value {
        if len == 1 {
            *values = ScalarOrArray::new_scalar(value);
        } else {
            values.set_at(len, row, value);
        }
    }
}

impl LayerPaint {
    fn patch(
        &self,
        mark: &mut SceneMark,
        row: usize,
        styles: &ComputedStyles,
        base: &ComputedStyle,
    ) {
        let index = match &self.rows {
            PaintRows::All => row,
            PaintRows::One(first) => *first,
            #[cfg(feature = "geo")]
            PaintRows::Points(indices) => indices[row],
        };
        let color = |stroke| self.channels.value(self.node, styles, base, index, stroke);
        macro_rules! pair {
            ($m:expr) => {{
                let len = $m.len as usize;
                set(&mut $m.fill, len, row, color(false));
                set(&mut $m.stroke, len, row, color(true));
            }};
        }
        match mark {
            SceneMark::Rect(m) => pair!(m),
            SceneMark::Arc(m) => pair!(m),
            SceneMark::Symbol(m) => pair!(m),
            SceneMark::Path(m) => pair!(m),
            SceneMark::Rule(m) => set(&mut m.stroke, m.len as usize, row, color(true)),
            SceneMark::Text(m) => {
                if let ColorOrGradient::Color(c) = color(false) {
                    let m = Arc::make_mut(m);
                    set(&mut m.color, m.len as usize, row, c);
                }
            }
            SceneMark::Area(m) => {
                m.fill = color(false);
                m.stroke = color(true);
            }
            SceneMark::Line(m) => m.stroke = color(true),
            SceneMark::Trail(m) => m.stroke = color(true),
            _ => {}
        }
    }
}

impl InteractionScene {
    pub(super) fn update(
        &self,
        marks: &mut [SceneMark],
        original: &[SceneMark],
        variants: &Variants,
        changed: bool,
        over: Option<&(String, usize)>,
        down: Option<&(String, usize)>,
    ) {
        let common = &variants.common;
        for (mark, source) in marks.iter_mut().zip(original) {
            if let (SceneMark::Group(g), SceneMark::Group(b)) = (&mut *mark, source) {
                self.update(&mut g.marks, &b.marks, variants, changed, over, down);
                continue;
            }
            let name = source.mark_name();
            if let Some(layer) = self.layers.get(name) {
                let node = layer.node;
                let base = &self.base[node];
                if changed {
                    *mark = source.clone();
                    if differs(base, &common[node]) {
                        let count = if matches!(layer.rows, PaintRows::One(_)) {
                            1
                        } else {
                            self.data.rows(name).map_or(1, |rows| rows.num_rows())
                        };
                        for row in 0..count {
                            layer.patch(mark, row, common, base);
                        }
                    }
                } else {
                    for (_, row) in self.previous.iter().filter(|(n, _)| n == name) {
                        layer.patch(mark, *row, common, base);
                    }
                }
                for hit in over.into_iter().chain(down).filter(|(n, _)| n == name) {
                    let styles = match (over == Some(hit), down == Some(hit)) {
                        (true, true) => variants.both.as_ref(),
                        (true, false) => variants.over.as_ref(),
                        _ => variants.down.as_ref(),
                    };
                    if let Some(styles) = styles.filter(|s| differs(&common[node], &s[node])) {
                        layer.patch(mark, hit.1, styles, base);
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
