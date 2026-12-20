//! Keep the encoded values separate from CSS. A hover can change a variant
//! node's paint, but never which rows belong to that node.
use super::*;
use avenger_color::apply_opacity_to_color;
use avenger_style::Paint;
use std::collections::HashMap;

struct Input<T: Clone + Sync> {
    values: Option<ScalarOrArray<T>>,
    variants: Vec<(NodeId, Vec<bool>)>,
}

impl<T: Clone + Sync> Input<T> {
    fn new(rows: &LayerRows, channel: Channel, values: Option<ScalarOrArray<T>>) -> Self {
        let variants = rows
            .variants
            .nodes()
            .filter_map(|(variant, node)| Some((node, rows.styled_rows(variant, channel)?)))
            .collect();
        Self { values, variants }
    }

    fn varies(&self) -> bool {
        !self.variants.is_empty()
            || self
                .values
                .as_ref()
                .is_some_and(|v| matches!(v.value(), ScalarOrArrayValue::Array(_)))
    }

    fn variant(&self, row: usize) -> Option<NodeId> {
        self.variants
            .iter()
            .rev()
            .find_map(|(node, mask)| mask[row].then_some(*node))
    }

    fn value(&self, row: usize) -> Option<T> {
        self.values.as_ref().map(|values| at(values, row))
    }
}

pub(crate) struct PaintChannels {
    node: NodeId,
    color: Input<ColorOrGradient>,
    paint: [Input<ColorOrGradient>; 2],
    opacity: Input<f32>,
    alpha: [Input<f32>; 2],
}

impl PaintChannels {
    pub(crate) fn new(rows: &LayerRows) -> Result<Self> {
        let color = |c| -> Result<_> { Ok(Input::new(rows, c, rows.resolve(c, &colors)?)) };
        let number = |c| -> Result<_> { Ok(Input::new(rows, c, rows.numbers(c)?)) };
        Ok(Self {
            node: rows.node,
            color: color(Channel::Color)?,
            paint: [color(Channel::Fill)?, color(Channel::Stroke)?],
            opacity: number(Channel::Opacity)?,
            alpha: [
                number(Channel::FillOpacity)?,
                number(Channel::StrokeOpacity)?,
            ],
        })
    }

    /// Reuse currentColor calculations across rows during a full draw. A
    /// pointer move uses the same resolver for just the affected row.
    pub(crate) fn resolver<'a>(
        &'a self,
        styles: &'a ComputedStyles,
        stroke: bool,
    ) -> impl FnMut(usize) -> ColorOrGradient + 'a {
        let i = usize::from(stroke);
        let prop = [Property::Fill, Property::Stroke][i];
        let alpha = [Property::FillOpacity, Property::StrokeOpacity][i];
        let input = &self.paint[i];
        let mark = &styles[self.node];
        let mut cache = HashMap::new();
        move |row| {
            let opacity = |input: &Input<f32>, p| {
                if mark.important(p) {
                    return mark.number(p).unwrap_or(1.);
                }
                if let Some(node) = input.variant(row) {
                    return styles[node].number(p).unwrap_or(1.);
                }
                input.value(row).or_else(|| mark.number(p)).unwrap_or(1.)
            };
            let paint = |paint| match paint {
                Paint::None => ColorOrGradient::transparent(),
                Paint::Color(c) => ColorOrGradient::Color(c),
            };
            let mut resolve = || {
                let variant = input.variant(row);
                if input.values.is_some() && !mark.important(prop) {
                    return match variant {
                        Some(node) => paint(styles[node].paint(prop)),
                        None => input.value(row).unwrap(),
                    };
                }
                let node = if input.values.is_some() {
                    self.node
                } else {
                    variant.unwrap_or(self.node)
                };
                let style = &styles[node];
                if self.color.values.is_none()
                    || mark.important(Property::Color)
                    || !matches!(
                        style.get(prop),
                        Computed::Keyword("auto") | Computed::CurrentColor { .. }
                    )
                {
                    return paint(style.paint(prop));
                }
                let color = match self.color.variant(row) {
                    Some(id) => ColorOrGradient::Color(
                        styles[id]
                            .color(Property::Color)
                            .unwrap_or([0., 0., 0., 1.]),
                    ),
                    None => self.color.value(row).unwrap(),
                };
                match color {
                    ColorOrGradient::Color(c)
                        if matches!(style.get(prop), Computed::CurrentColor { .. }) =>
                    {
                        cache
                            .entry((node, c.map(f32::to_bits)))
                            .or_insert_with(|| paint(styles.paint_with(node, prop, c)))
                            .clone()
                    }
                    ColorOrGradient::Color(c) => paint(styles.paint_with(node, prop, c)),
                    gradient => gradient,
                }
            };
            let color =
                apply_opacity_to_color(&resolve(), opacity(&self.opacity, Property::Opacity));
            apply_opacity_to_color(&color, opacity(&self.alpha[i], alpha))
        }
    }

    fn varies(&self, stroke: bool) -> bool {
        let i = usize::from(stroke);
        self.paint[i].varies()
            || self.color.varies()
            || self.opacity.varies()
            || self.alpha[i].varies()
    }

    pub(crate) fn strokes(&self, styles: &ComputedStyles, len: usize) -> bool {
        let count = if self.varies(true) { len } else { 1 };
        (0..count)
            .map(self.resolver(styles, true))
            .any(|color| match color {
                ColorOrGradient::Color(c) => c[3] > 0.,
                ColorOrGradient::GradientIndex(_) => true,
            })
    }

    pub(super) fn all(
        &self,
        styles: &ComputedStyles,
        len: usize,
        stroke: bool,
    ) -> ScalarOrArray<ColorOrGradient> {
        let mut resolve = self.resolver(styles, stroke);
        if self.varies(stroke) {
            ScalarOrArray::new_array((0..len).map(resolve).collect())
        } else {
            scalar(resolve(0))
        }
    }
}
