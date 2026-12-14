//! Intrinsic labels and the solved boxes that receive pointer and keyboard input.
use crate::{
    encode::{at, scalar},
    guides::text_color,
    layout::{Lowered, SlabId},
    marks::{font_family, font_weight, label_values},
    style::tree::StyleNodes,
    widgets::{focus_ring, own_widget_style},
    EvalError, FocusRing,
};
use arrow::array::ArrayRef;
use avenger_chart::{
    proto::{self, node::Node},
    resolve::{Identity, Resolved},
    Chart,
};
use avenger_common::types::{TextAlign, TextBaseline};
use avenger_layout::Size;
use avenger_scenegraph::marks::{mark::SceneMark, rect::SceneRectMark, text::SceneTextMark};
use avenger_style::{ComputedStyles, Property};
use avenger_typst_label::LabelEngine;
use std::collections::HashMap;

pub(crate) struct Label {
    pub size: Size,
    mark: SceneTextMark,
    anchor: f32,
}
pub(crate) type Labels = HashMap<String, Label>;

pub(crate) fn labels(
    resolved: &Resolved,
    chart: &Chart,
    nodes: &StyleNodes,
    styles: &ComputedStyles,
    engine: &LabelEngine,
) -> Result<Labels, EvalError> {
    let mut labels = Labels::new();
    for item in &resolved.tree.boxes {
        let Node::Text(text) = item.node else {
            continue;
        };
        let path = &item.path;
        let style = &styles[nodes.nodes[path].plot];
        let (align, anchor) = match style.keyword(Property::TextAlign) {
            Some("center") => (TextAlign::Center, 0.5),
            Some("end") => (TextAlign::Right, 1.),
            _ => (TextAlign::Left, 0.),
        };
        let mut mark = SceneTextMark {
            name: path.clone(),
            interactive: Some(false),
            clip: false,
            wrap: false,
            font: scalar(font_family(style)),
            font_size: scalar(style.font_size()),
            font_weight: scalar(font_weight(style)),
            color: scalar(text_color(style)),
            align: scalar(align),
            baseline: scalar(TextBaseline::Middle),
            ..Default::default()
        };
        let mut size = Size::new(text.min_width.unwrap_or_default(), style.font_size());
        // Measure candidates first so that the final mark always holds the actual value.
        for array in text
            .measure_over
            .iter()
            .map(|r| chart.list_elements(r))
            .chain(std::iter::once(
                chart.value(text.value.as_ref().unwrap()).clone(),
            ))
        {
            let (strings, syntax) = label_values(engine, &array, text)?;
            mark.text_syntax = syntax;
            for row in 0..array.len() {
                mark.text = scalar(at(&strings, row));
                let label = mark.labels().next().unwrap();
                let bounds = engine.bounds(&label.label)?;
                size.width = size.width.max(bounds.width);
                size.height = size.height.max(bounds.height);
            }
        }
        labels.insert(path.clone(), Label { size, mark, anchor });
    }
    Ok(labels)
}

/// A stack target or a focusable component view, in tree order.
#[derive(Clone, Debug)]
pub struct EvaluatedBox {
    pub path: String,
    pub plots_before: usize,
    pub order: usize,
    pub clip: Option<avenger_layout::Rect>,
    pub rect: [f32; 4],
    pub target: Option<Identity>,
    pub panel: Vec<u8>,
    pub kind: &'static str,
    pub role: String,
    pub keys: Vec<ArrayRef>,
    pub component: Option<String>,
    pub repeated: bool,
    pub ring: Option<FocusRing>,
}

impl EvaluatedBox {
    pub fn contains(&self, [x, y]: [f32; 2]) -> bool {
        let [left, top, w, h] = self.rect;
        self.clip
            .is_none_or(|r| x >= r.x && y >= r.y && x < r.right() && y < r.bottom())
            && x >= left
            && y >= top
            && x < left + w
            && y < top + h
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn draw(
    chart: &Chart,
    resolved: &Resolved,
    labels: &Labels,
    lowered: &Lowered,
    solution: &crate::overlay::Placed,
    nodes: &StyleNodes,
    styles: &ComputedStyles,
    marks: &mut Vec<(SlabId, SceneMark)>,
) -> Vec<EvaluatedBox> {
    let mut boxes = Vec::new();
    for item in &resolved.tree.boxes {
        let path = &item.path;
        let id = &lowered.nodes[path];
        let Some(region) = solution.region(id) else {
            continue;
        };
        let r = region.content;
        let view = item.node.view();
        let (target, kind) = match item.node {
            Node::Text(_) => {
                let label = &labels[path];
                let mut mark = label.mark.clone();
                mark.x = scalar(r.x + label.anchor * r.width);
                mark.y = scalar(r.y + r.height * 0.5);
                marks.push((*id, mark.into()));
                (None, "text_box")
            }
            Node::Panel(p) => (
                p.interactive.then_some(p),
                if p.direction == proto::Direction::Row as i32 {
                    "flex_row"
                } else {
                    "flex_column"
                },
            ),
            Node::Overlay(_) => (None, "overlay"),
            Node::Flow(_) => (None, "flex_wrap"),
            Node::Concat(_) => (None, "concat"),
            Node::Wrap(_) => (None, "wrap"),
            _ => continue,
        };
        let scope = view.filter(|v| v.focusable).and_then(|v| v.scopes.first());
        if scope.is_none() && target.is_none() {
            continue;
        }
        let ring = nodes.nodes[path]
            .component
            .filter(|_| view.is_some_and(|v| v.focusable && !v.own_focus_ring))
            .map(|node| focus_ring(&styles[node], &own_widget_style(styles)))
            .filter(|ring| ring.width > 0.);
        // Exclude a surrounding facet header and spare space from the parent's
        // slot. Padding belongs to the target.
        let mut base = item.node;
        let mut base_path = path.clone();
        while let Node::Overlay(p) = base {
            base_path =
                crate::guides::node_path(&p.children[0], &format!("{base_path}.children[0]"));
            base = p.children[0].node.as_ref().unwrap();
        }
        let pad = match base {
            Node::Panel(_) | Node::Flow(_) => {
                crate::layout::padding(&styles[nodes.nodes[&base_path].plot])
            }
            _ => avenger_layout::Edges::default(),
        };
        let order = lowered.order.get(id).copied().unwrap_or_default();
        let rect = [
            r.x - pad.left,
            r.y - pad.top,
            r.width + pad.left + pad.right,
            r.height + pad.top + pad.bottom,
        ];
        if order > 0 && target.is_some() {
            // The event stream only clicks when the press and release hit
            // the same mark. Keep a button above the changing marks behind it.
            marks.push((
                *id,
                SceneRectMark {
                    name: path.clone(),
                    x: rect[0].into(),
                    y: rect[1].into(),
                    width: Some(rect[2].into()),
                    height: Some(rect[3].into()),
                    fill: avenger_color::ColorOrGradient::Color([0.; 4]).into(),
                    stroke_width: 0.0.into(),
                    interactive: Some(true),
                    zindex: Some(-2),
                    ..Default::default()
                }
                .into(),
            ));
        }
        boxes.push(EvaluatedBox {
            path: path.clone(),
            plots_before: item.plots_before,
            order,
            clip: solution.clip(id),
            rect,
            panel: Identity::given("", resolved.tree.partitions[path].clone()).panel_key(),
            target: item
                .target
                .map(|index| resolved.tree.nodes[index].identity.clone()),
            kind,
            keys: target
                .into_iter()
                .flat_map(|p| p.key_values.iter())
                .map(|k| chart.partition_value(k).clone())
                .collect(),
            role: target.map(|p| p.role.clone()).unwrap_or_default(),
            component: scope.map(|s| s.id.clone()),
            repeated: scope.is_some_and(|s| !s.panel_columns.is_empty()),
            ring,
        });
    }
    boxes
}
