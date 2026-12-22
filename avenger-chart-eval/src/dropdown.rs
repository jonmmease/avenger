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

use avenger_style::{Cascade, ComputedStyles, Element, HostInputs, NodeId, StyleTree};

fn disabled(menu: &Dropdown) -> bool {
    menu.disabled
        || !menu
            .options
            .iter()
            .any(|r| !r.disabled && (r.token != "NULL" || menu.selected != "NULL"))
}

// Reuse the same descendant templates for every value. The first two bits
// encode clear and checked. The remaining bits select the interaction state.
const DISABLED: usize = 1;
const HOVER: usize = 2;
const ACTIVE: usize = 3;
fn variant(clear: bool, checked: bool, state: usize) -> usize {
    usize::from(clear) + 2 * usize::from(checked) + 4 * state
}
#[derive(Debug, Clone)]
pub(crate) struct Parts {
    owner: NodeId,
    trigger: NodeId,
    value: NodeId,
    chevron: NodeId,
    unavailable: NodeId,
    popup: NodeId,
    group: NodeId,
    check: NodeId,
    cursor: NodeId,
    rows: [(NodeId, NodeId); 16],
}
fn icon(tree: &mut StyleTree, parent: NodeId, role: &str) -> NodeId {
    let plot = tree.add(parent, Element::Plot);
    let mark = tree.add(plot, Element::Mark);
    tree.set_attribute(mark, "role", role);
    mark
}
impl Parts {
    pub(crate) fn build(tree: &mut StyleTree, trigger: NodeId, menu: &Dropdown) -> Self {
        let root = tree.parent(trigger).unwrap();
        let owner = tree
            .parent(root)
            .filter(|id| tree.node(*id).element == Element::Component)
            .unwrap_or(root);
        if disabled(menu) {
            tree.set_attribute(owner, "disabled", "");
        }
        let value = tree.add(trigger, Element::TextBox);
        let prompt = menu.selected == "NULL" && !menu.options.iter().any(|r| r.token == "NULL");
        tree.set_id(
            value,
            if !prompt {
                "value"
            } else if menu.options.is_empty() {
                "empty"
            } else {
                "placeholder"
            },
        );
        let chevron = icon(tree, trigger, "dropdown-chevron");
        let unavailable = icon(tree, trigger, "dropdown-unavailable");
        let popup = tree.add(root, Element::Layout);
        tree.set_id(popup, "popup");
        let group = tree.add(popup, Element::TextBox);
        tree.add_class(group, "dropdown-group");
        let check = icon(tree, popup, "dropdown-check");
        let cursor = icon(tree, popup, "dropdown-cursor");
        let rows = std::array::from_fn(|i| {
            let row = tree.add(popup, Element::Layout);
            tree.add_class(row, "dropdown-option");
            if i & 1 != 0 {
                tree.add_class(row, "dropdown-clear");
            }
            if i & 2 != 0 {
                tree.set_attribute(row, "checked", "");
            }
            if i / 4 == DISABLED {
                tree.set_attribute(row, "disabled", "");
            }
            let label = tree.add(row, Element::TextBox);
            tree.add_class(label, "dropdown-label");
            (row, label)
        });
        Self {
            owner,
            trigger,
            value,
            chevron,
            unavailable,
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
        .filter_map(|n| n.dropdown.as_ref())
        .peekable();
    parts.peek()?;
    // Resolve all row states in a single additional cascade, without any
    // dependence on option count, scroll position or the current cursor.
    let mut tree = tree.clone();
    let mut hover = Vec::new();
    let mut active = Vec::new();
    for p in parts {
        tree.set_attribute(p.owner, "open", "");
        hover.extend([p.owner, p.popup]);
        for (i, &(row, label)) in p.rows.iter().enumerate() {
            if i / 4 >= HOVER {
                hover.extend([row, label]);
            }
            if i / 4 == ACTIVE {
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
        name: "dropdown-label".into(),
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
    chevron: Color,
    unavailable: Color,
    check: Color,
    cursor: Color,
    divider: Color,
    group: SceneTextMark,
    group_color: Color,
    rows: Box<[RowStyle; 16]>,
    inset: f32,
    left: f32,
    trigger_left: f32,
    trigger: Color,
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
        let selected = menu.options.iter().position(|r| r.token == menu.selected);
        let disabled = disabled(menu);
        let icon = |id| crate::guides::paint_color(&open[id], Stroke);
        let rows = Box::new(parts.rows.map(|(id, text)| RowStyle {
            label: label(&open[text]),
            color: text_color(&open[text]),
            fill: open[id].color(Background).unwrap_or([0.; 4]),
            radius: padding(&open[id], BorderRadius),
        }));
        Self {
            owner,
            menu: menu.clone(),
            rect,
            tops,
            height,
            extent: extent + padding(popup, PaddingBottom),
            limit: popup.number(MaxHeight).unwrap_or(height * 8. + 6.),
            selected,
            disabled,
            rows,
            label: label(&styles[parts.value]),
            foreground: text_color(&styles[parts.value]),
            chevron: icon(parts.chevron),
            unavailable: icon(parts.unavailable),
            check: icon(parts.check),
            cursor: icon(parts.cursor),
            group: label(&open[parts.group]),
            group_color: text_color(&open[parts.group]),
            divider: popup.color(BorderColor).unwrap_or([0.; 4]),
            trigger: open[parts.trigger].color(Background).unwrap_or([1.; 4]),
            background: popup.color(Background).unwrap_or([1.; 4]),
            accent: open[parts.trigger]
                .color(BorderColor)
                .unwrap_or([0.18, 0.45, 0.75, 1.]),
            radius: padding(style, BorderRadius),
            inset: padding(popup, PaddingLeft),
            left: padding(option, PaddingLeft),
            trigger_left: padding(style, PaddingLeft) + padding(style, BorderWidth),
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
        let color = alpha(
            if unavailable {
                self.unavailable
            } else {
                self.foreground
            },
            if muted { 0.65 } else { 1. },
        );
        [
            Self::text(
                &self.label,
                x + self.trigger_left,
                y + h / 2.,
                w - self.trigger_left - 28.,
                &message,
                color,
            ),
            Self::text(
                &self.label,
                x + w - 21.,
                y + h / 2.,
                18.,
                if open { "▴" } else { "▾" },
                self.chevron,
            ),
        ]
    }
    pub fn list(&self, [_, height]: [f32; 2]) -> Bounds {
        let [x, y, w, h] = self.rect;
        let desired = self.extent.min(self.limit);
        let below = (height - y - h).max(0.);
        // A short canvas (e.g. one hosted field) may have no free side.
        // Keep a scrollable list in the viewport even if it covers the field.
        if below.max(y) < self.height + 4. {
            let size = desired.min(height);
            return [x, (y + h).min(height - size).max(0.), w, size];
        }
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
                self.divider,
                [0.; 4],
                0.,
                0.,
            ),
        ];
        marks.insert(
            1,
            rect(
                [x + 2., y + 2., w - 4., h - 4.],
                self.trigger,
                [0.; 4],
                0.,
                (self.radius - 2.).max(0.),
            ),
        );
        if top < y + h - 0.01 && top + size > y + 0.01 {
            marks = vec![rect(
                [x + 1., top + 1., w - 2., size - 2.],
                self.background,
                self.accent,
                2.,
                self.radius,
            )];
        } else {
            marks.extend(self.face(true));
        }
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
                add(Self::text(
                    &self.group,
                    x + 11.,
                    mid - self.height,
                    w - 22.,
                    &row.group,
                    self.group_color,
                ));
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
            let style = &self.rows[variant(row.token == "NULL", selected, state)];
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
