//! Intrinsic labels and the solved boxes that receive pointer and keyboard input.
use crate::{
    encode::{at, scalar},
    guides::text_color,
    layout::{Lowered, SlabId},
    marks::{font_family, font_weight, label_values},
    style::{number as style_number, tree::StyleNodes},
    EvalError,
};
use arrow::array::ArrayRef;
use avenger_chart::{
    proto::node::Node,
    resolve::{Identity, Resolved},
    Chart,
};
use avenger_common::types::{TextAlign, TextBaseline};
use avenger_layout::Size;
use avenger_scenegraph::marks::{mark::SceneMark, rect::SceneRectMark, text::SceneTextMark};
use avenger_style::{ComputedStyle, ComputedStyles, Property};
use avenger_typst_label::LabelEngine;
use std::collections::HashMap;

/// The focus ring drawn around a focusable component or layout instance.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FocusRing {
    pub color: [f32; 4],
    pub width: f32,
    pub offset: f32,
    pub radius: f32,
}

pub(crate) fn focus_ring(style: &ComputedStyle) -> FocusRing {
    let color = style
        .color(Property::OutlineColor)
        .unwrap_or([0.298, 0.471, 0.659, 1.0]);
    let width = if style.keyword(Property::OutlineStyle) == Some("none") {
        0.0
    } else {
        style_number(style, Property::OutlineWidth)
    };
    let offset = style_number(style, Property::OutlineOffset);
    let radius = style_number(style, Property::BorderRadius);
    FocusRing {
        color,
        width,
        offset,
        radius,
    }
}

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

/// A layout target or a focusable component view, in tree order.
#[derive(Clone, Debug)]
pub struct EvaluatedBox {
    pub action: Option<avenger_chart::proto::Action>,
    pub listbox: Option<std::sync::Arc<crate::Select>>,
    pub text_input: Option<std::sync::Arc<crate::TextField>>,
    pub path: String,
    pub traversal: usize,
    pub order: usize,
    pub clip: Option<avenger_layout::Rect>,
    pub rect: [f32; 4],
    pub target: Option<Identity>,
    pub panel: Vec<u8>,
    pub kind: &'static str,
    pub role: String,
    pub keys: Vec<ArrayRef>,
    pub definition: Option<crate::FocusDefinition>,
    pub component: Option<avenger_chart::resolve::Occurrence>,
    pub delegated: bool,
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
    popup: Option<&crate::listbox::OpenStyles>,
    engine: &avenger_typst_label::LabelEngine,
    draws_text_inputs: bool,
    chart: &Chart,
    resolved: &Resolved,
    labels: &Labels,
    lowered: &Lowered,
    solution: &crate::layout::Placed<'_>,
    nodes: &StyleNodes,
    styles: &ComputedStyles,
    marks: &mut Vec<(SlabId, SceneMark)>,
) -> (Vec<EvaluatedBox>, Vec<crate::EvaluatedViewport>) {
    let mut boxes = Vec::new();
    let mut viewports = Vec::new();
    for item in &resolved.tree.boxes {
        let path = &item.path;
        let Some(id) = lowered.nodes.get(path) else {
            continue;
        };
        let Some(region) = solution.region(id) else {
            continue;
        };
        let r = region.content;
        let partition = &resolved.tree.partitions[path];
        if let Node::Layout(layout) = item.node {
            if !layout.id.is_empty() {
                let qualified = item
                    .components
                    .iter()
                    .map(|c| c.id.as_str())
                    .chain([layout.id.as_str()])
                    .collect::<Vec<_>>()
                    .join(".");
                let panel =
                    avenger_chart::resolve::scope_panel(item.components.iter().copied(), partition)
                        .or_else(|| {
                            (!partition.is_empty())
                                .then(|| Identity::given("", partition.clone()).panel_key())
                        });
                viewports.push(crate::EvaluatedViewport {
                    id: qualified,
                    panel,
                    width: r.width.max(0.0),
                    height: r.height.max(0.0),
                    plot_area: None,
                    plot_index: None,
                });
            }
        }
        let view = match item.node {
            Node::Component(c) => Some(c),
            _ => None,
        };
        let (target, kind) = match item.node {
            Node::Text(_) => {
                let label = &labels[path];
                let mut mark = label.mark.clone();
                if styles[nodes.nodes[path].plot]
                    .number(Property::MinWidth)
                    .is_some()
                    && r.width + 0.5 < label.size.width
                {
                    mark.width = avenger_typst_label::LabelWidth::Max(r.width.max(1.)).into();
                    mark.ellipsis = true;
                }
                mark.x = scalar(r.x + label.anchor * r.width);
                mark.y = scalar(r.y + r.height * 0.5);
                marks.push((*id, mark.into()));
                (None, "text_box")
            }
            Node::Layout(p) => (p.interactive().then_some(p), "layout"),

            Node::Component(_) => (None, "component"),
            _ => continue,
        };
        let scope = view
            .and_then(|v| v.scope.as_ref())
            .filter(|s| s.focusable());
        if scope.is_none() && target.is_none() {
            continue;
        }
        let component = scope.map(|s| {
            avenger_chart::resolve::Occurrence::of(
                item.components.iter().copied().chain([s]),
                partition,
            )
        });
        let action = target
            .and_then(|p| p.action.clone())
            .filter(|a| !a.select_mode);
        let delegated_owner = target
            .filter(|p| p.text_input.is_some())
            .and_then(|_| {
                item.components
                    .iter()
                    .rposition(|s| s.focus() == avenger_chart::proto::Focus::Delegated)
            })
            .map(|i| {
                avenger_chart::resolve::Occurrence::of(
                    item.components[..=i].iter().copied(),
                    partition,
                )
            });
        let component = component
            .or_else(|| delegated_owner.clone())
            .or_else(|| item.action_owner(&resolved.tree));
        let show_ring = (component.is_some() && scope.is_none() && delegated_owner.is_none())
            || scope.is_some_and(|s| {
                matches!(
                    s.focus(),
                    avenger_chart::proto::Focus::Ring | avenger_chart::proto::Focus::Delegated
                )
            });
        let ring = show_ring
            .then(|| focus_ring(&styles[nodes.nodes[path].plot]))
            .filter(|ring| ring.width > 0.);
        // Exclude a surrounding facet header and spare space from the parent's
        // slot. Padding belongs to the target.
        let order = lowered.order.get(id).copied().unwrap_or_default();
        let bounds = region.boxed;
        let rect = [bounds.x, bounds.y, bounds.width, bounds.height];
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
        let listbox = target.and_then(|p| {
            let content = p.select_list().unwrap_or(p);
            let menu = content.listbox.as_ref()?;
            let tree = &resolved.tree;
            let owner = avenger_chart::resolve::Occurrence {
                id: tree.nodes[item.target?].identity.given_id()?.to_owned(),
                panel: avenger_chart::resolve::scope_panel(
                    item.components.iter().copied(),
                    partition,
                ),
            };
            let (source, parts) = if p.select_list().is_some() {
                let id = item
                    .components
                    .iter()
                    .map(|s| s.id.as_str())
                    .chain([content.id.as_str()])
                    .collect::<Vec<_>>()
                    .join(".");
                (
                    avenger_chart::resolve::Occurrence {
                        id,
                        panel: owner.panel.clone(),
                    },
                    &nodes.nodes[&format!("{path}.children[1].layout")],
                )
            } else {
                (owner.clone(), &nodes.nodes[path])
            };
            let mut select = crate::Select::new(
                owner,
                source,
                menu,
                rect,
                styles,
                parts.listbox.as_ref().unwrap(),
                popup.unwrap(),
            );
            select.disabled |= p.action.as_ref().is_some_and(|a| a.disabled);
            if select.inline {
                marks.extend(
                    crate::primitive::HostPrimitive::paint_static(&select, engine)
                        .into_iter()
                        .map(|mark| (*id, mark)),
                );
            }
            Some(std::sync::Arc::new(select))
        });
        let text_input = target.and_then(|p| {
            let input = p.text_input.as_ref()?;
            let tree = &resolved.tree;
            let owner = avenger_chart::resolve::Occurrence {
                id: tree.nodes[item.target?].identity.given_id()?.to_owned(),
                panel: avenger_chart::resolve::scope_panel(
                    item.components.iter().copied(),
                    partition,
                ),
            };
            let inner = [r.x, r.y, r.width, r.height];
            let in_panel = solution.panel.is_some_and(|panel| order >= panel.layer);
            let field = crate::TextField::new(
                owner,
                input.clone(),
                rect,
                inner,
                &styles[nodes.nodes[path].plot],
                in_panel,
            );
            if draws_text_inputs || (solution.panel.is_some() && !in_panel) {
                marks.extend(
                    crate::primitive::HostPrimitive::paint_static(&field, engine)
                        .into_iter()
                        .map(|mark| (*id, mark)),
                );
            }
            Some(std::sync::Arc::new(field))
        });
        let component = component.filter(|_| {
            !listbox
                .as_ref()
                .is_some_and(|l| crate::primitive::HostPrimitive::disabled(l.as_ref()))
                && !text_input
                    .as_ref()
                    .is_some_and(|t| crate::primitive::HostPrimitive::disabled(t.as_ref()))
        });
        boxes.push(EvaluatedBox {
            action,
            listbox,
            text_input,
            path: path.clone(),
            traversal: item.traversal,
            order,
            clip: lowered.clip(*id, resolved, solution),
            rect,
            panel: avenger_chart::resolve::scope_panel(item.components.iter().copied(), partition)
                .unwrap_or_else(|| Identity::given("", partition.clone()).panel_key()),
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
            definition: scope
                .map(|s| crate::FocusDefinition::Component(s.module.clone(), s.type_name.clone())),
            component,
            delegated: scope.is_some_and(|s| s.focus() == avenger_chart::proto::Focus::Delegated),
            ring,
        });
    }
    (boxes, viewports)
}
