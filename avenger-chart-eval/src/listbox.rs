//! Inline and floating lists share the same measured rows and scroll window.
use crate::{
    guides::text_color,
    marks::{font_family, font_weight},
};
use avenger_chart::{proto::ListBox, resolve::Occurrence};
use avenger_color::ColorOrGradient;
use avenger_common::types::TextBaseline;
use avenger_scenegraph::marks::{mark::SceneMark, rect::SceneRectMark, text::SceneTextMark};
use avenger_style::{ComputedStyle, Property};
use avenger_typst_label::LabelWidth;

use avenger_style::{Cascade, ComputedStyles, Element, HostInputs, NodeId, StyleTree};

// Reuse row templates for checked and unchecked interaction states.
const DISABLED: usize = 1;
const HOVER: usize = 2;
const ACTIVE: usize = 3;
fn variant(checked: bool, state: usize) -> usize {
    usize::from(checked) + 2 * state
}
#[derive(Debug, Clone)]
pub(crate) struct Parts {
    pub(crate) trigger: NodeId,
    popup: NodeId,
    group: NodeId,
    check: NodeId,
    cursor: NodeId,
    rows: [(NodeId, NodeId); 8],
}
fn icon(tree: &mut StyleTree, parent: NodeId, role: &str) -> NodeId {
    let plot = tree.add(parent, Element::Plot);
    let mark = tree.add(plot, Element::Mark);
    tree.set_attribute(mark, "role", role);
    mark
}
impl Parts {
    pub(crate) fn build(tree: &mut StyleTree, popup: NodeId, menu: &ListBox) -> Self {
        let trigger = popup;
        if menu.disabled || menu.options.iter().all(|r| r.disabled) {
            tree.set_attribute(trigger, "disabled", "");
        }
        let group = tree.add(popup, Element::TextBox);
        tree.add_class(group, "listbox-group");
        let check = icon(tree, popup, "listbox-check");
        let cursor = icon(tree, popup, "listbox-cursor");
        let rows = std::array::from_fn(|i| {
            let row = tree.add(popup, Element::Layout);
            tree.add_class(row, "listbox-option");
            if i & 1 != 0 {
                tree.set_attribute(row, "checked", "");
            }
            if i / 2 == DISABLED {
                tree.set_attribute(row, "disabled", "");
            }
            let label = tree.add(row, Element::TextBox);
            tree.add_class(label, "listbox-label");
            (row, label)
        });
        Self {
            trigger,
            popup,
            group,
            check,
            cursor,
            rows,
        }
    }
}
pub(crate) type OpenStyles = ComputedStyles;
pub(crate) fn open_styles(
    nodes: &crate::style::tree::StyleNodes,
    tree: &StyleTree,
    cascade: &Cascade,
    host: &HostInputs,
) -> Option<OpenStyles> {
    let mut parts = nodes
        .nodes
        .values()
        .filter_map(|n| n.listbox.as_ref())
        .peekable();
    parts.peek()?;
    // Resolve all row states in a single additional cascade, without any
    // dependence on option count, scroll position or the current cursor.
    let mut tree = tree.clone();
    let mut hover = Vec::new();
    let mut active = Vec::new();
    for p in parts {
        if p.trigger != p.popup {
            tree.set_attribute(p.trigger, "open", "");
        }
        for (i, &(row, label)) in p.rows.iter().enumerate() {
            if i / 2 >= HOVER {
                hover.extend([row, label]);
            }
            if i / 2 == ACTIVE {
                active.extend([row, label]);
            }
        }
    }
    Some(cascade.compute_with_state(&tree, host, &hover, &active))
}

#[derive(Debug, Clone)]
struct RowStyle {
    label: SceneTextMark,
    color: Color,
    fill: Color,
    radius: f32,
}
fn label(style: &ComputedStyle) -> SceneTextMark {
    SceneTextMark {
        name: "listbox-label".into(),
        interactive: Some(false),
        wrap: false,
        ellipsis: true,
        font: font_family(style).into(),
        font_weight: font_weight(style).into(),
        font_size: style.font_size().into(),
        baseline: TextBaseline::Middle.into(),
        ..Default::default()
    }
}

type Color = [f32; 4];
type Bounds = [f32; 4];

#[derive(Debug, Clone)]
pub struct Select {
    pub owner: Occurrence,
    pub source: Occurrence,
    pub inline: bool,
    pub menu: ListBox,
    pub rect: Bounds,
    pub tops: Vec<f32>,
    pub height: f32,
    pub extent: f32,
    pub limit: f32,
    pub selected: Option<usize>,
    pub disabled: bool,
    foreground: Color,
    check: Color,
    cursor: Color,
    divider: Color,
    group: SceneTextMark,
    group_color: Color,
    rows: Box<[RowStyle; 8]>,
    inset: f32,
    left: f32,
    background: Color,
    accent: Color,
    radius: f32,
    border_width: f32,
}

fn rect([x, y, w, h]: Bounds, fill: Color, stroke: Color, width: f32, radius: f32) -> SceneMark {
    SceneRectMark {
        name: "listbox".into(),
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
        source: Occurrence,
        menu: &ListBox,
        rect: Bounds,
        styles: &ComputedStyles,
        parts: &Parts,
        open: &ComputedStyles,
    ) -> Self {
        use Property::*;
        let style = &styles[parts.trigger];
        let popup = &open[parts.popup];
        let option = &open[parts.rows[0].0];
        let padding = |s: &ComputedStyle, k| s.number(k).unwrap_or_default();
        let height = (open[parts.rows[0].1].font_size()
            + padding(option, PaddingTop)
            + padding(option, PaddingBottom))
        .max(16.);
        let mut extent = padding(popup, PaddingTop);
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
        let selected = menu
            .options
            .iter()
            .position(|r| Some(&r.token) == menu.selected.as_ref());
        let disabled = menu.disabled || menu.options.iter().all(|r| r.disabled);
        let icon = |id| crate::guides::paint_color(&open[id], Stroke);
        let rows = Box::new(parts.rows.map(|(id, text)| RowStyle {
            label: label(&open[text]),
            color: text_color(&open[text]),
            fill: open[id].color(Background).unwrap_or([0.; 4]),
            radius: padding(&open[id], BorderRadius),
        }));
        Self {
            inline: parts.trigger == parts.popup,
            owner,
            source,
            menu: menu.clone(),
            rect,
            tops,
            height,
            extent: extent + padding(popup, PaddingBottom),
            limit: popup.number(MaxHeight).unwrap_or(height * 8. + 6.),
            selected,
            disabled,
            rows,
            foreground: text_color(&open[parts.rows[0].1]),
            check: icon(parts.check),
            cursor: icon(parts.cursor),
            group: label(&open[parts.group]),
            group_color: text_color(&open[parts.group]),
            divider: popup.color(BorderColor).unwrap_or([0.; 4]),
            background: popup.color(Background).unwrap_or([1.; 4]),
            accent: open[parts.trigger]
                .color(BorderColor)
                .unwrap_or([0.18, 0.45, 0.75, 1.]),
            radius: padding(style, BorderRadius),
            border_width: padding(popup, BorderWidth),
            inset: padding(popup, PaddingLeft),
            left: padding(option, PaddingLeft),
        }
    }
    fn text(
        template: &SceneTextMark,
        x: f32,
        y: f32,
        width: f32,
        s: &str,
        color: Color,
    ) -> SceneMark {
        SceneTextMark {
            x: x.into(),
            y: y.into(),
            width: LabelWidth::Max(width.max(1.)).into(),
            text: s.to_owned().into(),
            color: color.into(),
            ..template.clone()
        }
        .into()
    }
    pub fn value(&self) -> (&str, bool) {
        if let Some(i) = self.selected {
            let row = &self.menu.options[i];
            (&row.label, row.disabled)
        } else {
            (&self.menu.value_label, false)
        }
    }
    /// The resting and focused views start on the same row, including
    /// when the selected token is several pages down.
    pub fn initial_scroll(&self, size: f32) -> f32 {
        self.selected
            .map(|i| (self.tops[i] + self.height - size).max(0.))
            .unwrap_or_default()
    }
    pub fn visible(&self, scroll: f32, size: f32) -> std::ops::Range<usize> {
        self.tops.partition_point(|t| *t + self.height <= scroll)
            ..self.tops.partition_point(|t| *t < scroll + size)
    }
    pub fn list(&self, [_, height]: [f32; 2]) -> Bounds {
        let [x, y, w, h] = self.rect;
        if self.inline {
            return self.rect;
        }
        let desired = self.extent.min(self.limit);
        let (top, height) =
            crate::evaluator::popup_span(y, y + h, height, desired, self.height + 4.);
        [x, top, w, height]
    }
    pub fn hit(&self, y: f32) -> Option<usize> {
        let i = self.tops.partition_point(|&top| top <= y).checked_sub(1)?;
        (y < self.tops[i] + self.height && !self.menu.options[i].disabled).then_some(i)
    }
    /// Return `(y_offset, height)` of the scrollbar thumb within a viewport of `size`.
    pub fn scrollbar_thumb(&self, size: f32, scroll: f32) -> Option<(f32, f32)> {
        if self.extent <= size || size <= 0. {
            return None;
        }
        let thumb = (size * size / self.extent).max(18.).min(size);
        let track = (size - thumb).max(0.);
        let max_scroll = (self.extent - size).max(1.);
        Some((track * (scroll / max_scroll).clamp(0., 1.), thumb))
    }
    /// Map a thumb top offset within `size` back to a clamped scroll offset.
    pub fn scroll_for_thumb(&self, size: f32, offset: f32) -> f32 {
        let Some((_, thumb)) = self.scrollbar_thumb(size, 0.) else {
            return 0.;
        };
        let max_scroll = (self.extent - size).max(0.);
        let track = size - thumb;
        if track <= 0. {
            return 0.;
        }
        (offset / track * max_scroll).clamp(0., max_scroll)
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
        let mut marks = Vec::new();
        if self.inline {
            let bw = self.border_width;
            let frame = if bw > 0. {
                [x + bw / 2., top + bw / 2., w - bw, size - bw]
            } else {
                list
            };
            marks.push(rect(
                frame,
                self.background,
                if bw > 0. { self.divider } else { [0.; 4] },
                bw,
                (self.radius - bw / 2.).max(0.),
            ));
        } else if top < y + h - 0.01 && top + size > y + 0.01 {
            marks.push(rect(
                [x + 1., top + 1., w - 2., size - 2.],
                self.background,
                self.accent,
                2.,
                self.radius,
            ));
        } else {
            // Keep the author's trigger visible. Square only the joined edge.
            let seam = y.max(top);
            let radius = self.radius.min(size / 2.).min(h / 2.);
            marks.push(rect(list, self.background, [0.; 4], 0., radius));
            marks.push(rect(
                [x, seam - radius, w, 2. * radius],
                self.background,
                [0.; 4],
                0.,
                0.,
            ));
            marks.push(rect(
                [x + 2., seam, w - 4., 1.],
                self.divider,
                [0.; 4],
                0.,
                0.,
            ));
            marks.push(rect(
                [x + 1., y.min(top) + 1., w - 2., size + h - 2.],
                [0.; 4],
                self.accent,
                2.,
                radius,
            ));
        }
        let clip = Some(avenger_layout::Rect::new(
            x + 2.,
            top + 2.,
            (w - 4.).max(0.),
            (size - 4.).max(0.),
        ));
        let mut add = |mark| marks.push(avenger_geometry::place_mark(mark, 0, clip));
        if self.menu.options.is_empty() {
            add(Self::text(
                &self.group,
                x + 11.,
                top + self.height / 2.,
                w - 22.,
                &self.menu.no_options_label,
                self.group_color,
            ));
        }
        // The next row can have a group heading in the last visible slot.
        let visible = self.visible(scroll, size);
        for i in visible.start..(visible.end + 1).min(self.tops.len()) {
            let row = &self.menu.options[i];
            let offset = self.tops[i] - scroll;
            if offset > size + self.height {
                break;
            }
            let y = top + offset;
            let mid = y + self.height / 2.;
            if !row.group.is_empty() && (i == 0 || row.group != self.menu.options[i - 1].group) {
                add(Self::text(
                    &self.group,
                    x + 11.,
                    mid - self.height,
                    w - 22.,
                    &row.group,
                    self.group_color,
                ));
            }
            if i == visible.end {
                break;
            }
            let selected = self.selected == Some(i);
            let over = hover == Some(i);
            let state = if row.disabled {
                DISABLED
            } else if over && pressed {
                ACTIVE
            } else if over {
                HOVER
            } else {
                0
            };
            let style = &self.rows[variant(selected, state)];
            // The stroke straddles its path. Inset the cursor half a pixel
            // so the painted edge never grows past the row background.
            let bounds = [
                x + self.inset,
                y + 1.,
                w - 2. * self.inset,
                self.height - 2.,
            ];
            add(rect(bounds, style.fill, [0.; 4], 0., style.radius));
            if cursor == i {
                let [left, top, width, height] = bounds;
                add(rect(
                    [left + 0.5, top + 0.5, width - 1., height - 1.],
                    [0.; 4],
                    self.cursor,
                    1.,
                    (style.radius - 0.5).max(0.),
                ));
            }
            if selected {
                add(Self::text(
                    &style.label,
                    x + self.inset + self.left,
                    mid,
                    17.,
                    "✓",
                    self.check,
                ));
            }
            let start = self.inset + self.left + 18.;
            add(Self::text(
                &style.label,
                x + start,
                mid,
                w - start - 12.,
                &row.label,
                style.color,
            ));
        }
        if let Some((thumb_y, thumb_h)) = self.scrollbar_thumb(size, scroll) {
            add(rect(
                [x + w - 7., top + thumb_y, 3., thumb_h],
                alpha(self.foreground, 0.5),
                [0.; 4],
                0.,
                1.5,
            ));
        }
        marks
    }
}
