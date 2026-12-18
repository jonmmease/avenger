//! Translate computed item styles into solver placements. Logical paths stay
//! with the source tree even when a static parent is skipped for geometry.
use super::*;
use avenger_layout::{BoxPlacement, Frame, Offset, Overlay};
use avenger_style::NodeId;

pub(super) fn absolute(style: &ComputedStyle) -> bool {
    style.keyword(Property::Position) == Some("absolute")
}

fn edge(style: &ComputedStyle, prop: Property) -> Option<Offset> {
    style
        .number(prop)
        .map(Offset::Px)
        .or_else(|| style.percentage(prop).map(Offset::Fraction))
}

pub(super) fn relative(child: Layout<SlabId>, style: &ComputedStyle) -> Layout<SlabId> {
    if style.keyword(Property::Position) != Some("relative") {
        return child;
    }
    let shift = |start, end| {
        edge(style, start).unwrap_or_else(|| match edge(style, end) {
            Some(Offset::Px(v)) => Offset::Px(-v),
            Some(Offset::Fraction(v)) => Offset::Fraction(-v),
            None => Offset::Px(0.),
        })
    };
    child.relative(
        shift(Property::Left, Property::Right),
        shift(Property::Top, Property::Bottom),
    )
}

fn axis(style: &ComputedStyle, horizontal: bool) -> BoxPlacement {
    use Property::*;
    let (a, b, align, size, min, max) = if horizontal {
        (Left, Right, JustifySelf, Width, MinWidth, MaxWidth)
    } else {
        (Top, Bottom, AlignSelf, Height, MinHeight, MaxHeight)
    };
    let start = edge(style, a);
    let end = edge(style, b);
    let size = style.number(size);
    let centered = style.keyword(PositionArea) == Some("center");
    let placement = match style.keyword(align) {
        Some("auto") | None if centered => Placement::fit(avenger_layout::Position::Center),
        Some("auto") | None if size.is_none() && start.is_some() && end.is_some() => {
            Placement::stretch(avenger_layout::Position::Start)
        }
        Some("auto") | None => Placement::fit(avenger_layout::Position::Start),
        explicit => alignment(explicit),
    };
    let min = style.number(min);
    let max = style.number(max).map(|v| v.max(min.unwrap_or_default()));
    BoxPlacement {
        start,
        end,
        placement,
        size,
        min,
        max,
    }
}

#[derive(Default)]
struct Scope<'a> {
    // None records a duplicate, which cannot be used as an anchor.
    anchors: HashMap<&'a str, Option<(SlabId, Frame)>>,
    attachments: Vec<(&'a proto::Node, String, NodeId)>,
}

impl<'a> Scope<'a> {
    fn name(&mut self, style: &'a ComputedStyle, id: SlabId, frame: Frame) {
        if let Some(name) = style.string(Property::AnchorName) {
            self.anchors
                .entry(name)
                .and_modify(|v| *v = None)
                .or_insert(Some((id, frame)));
        }
    }

    // Visit only the continuous layout tree of this containing block.
    // Child charts, repeated panels and positioned layouts have their own scope.
    fn collect(&mut self, l: &'a Lowering, ids: &Ids, layout: &'a proto::Layout, path: &str) {
        for (i, child) in layout.children.iter().enumerate() {
            let slot = format!("{path}.children[{i}]");
            let path = node_path(child, &slot);
            let node = l.nodes.items[&path];
            let style = &l.styles[node];
            if style.is_hidden() || matches!(child.node, Some(Node::Empty(_))) {
                continue;
            }
            if absolute(style) {
                self.attachments.push((child, slot, node));
                continue;
            }
            if let Some(&id) = ids.nodes.get(&path) {
                self.name(style, id, Frame::Outer);
                if let SlabId::Plot(index) = id {
                    self.name(l.plot_area_style(index), id, Frame::Content);
                }
            }
            if let Some(Node::Layout(nested)) = &child.node {
                if style.keyword(Property::Position) == Some("static") {
                    self.collect(l, ids, nested, &path);
                }
            }
        }
    }
}

impl Lowering<'_> {
    pub(super) fn attach(
        &self,
        mut host: Layout<SlabId>,
        layout: &proto::Layout,
        path: &str,
        ids: &mut Ids,
    ) -> Layout<SlabId> {
        let mut scope = Scope::default();
        scope.name(self.plot_style(path), ids.nodes[path], Frame::Outer);
        scope.collect(self, ids, layout, path);
        let parent = ids.layer;
        for (child, slot, node) in scope.attachments {
            let style = &self.styles[node];
            ids.next_layer += 1;
            ids.layer = ids.next_layer;
            let drawing = self.node(child, &slot, true, Some(style), ids);
            let mut overlay = Overlay::new(drawing)
                .position(axis(style, true), axis(style, false))
                .frame(Frame::Padding);
            if let Some(name) = style.string(Property::PositionAnchor) {
                if let Some(&Some((target, frame))) = scope.anchors.get(name) {
                    overlay = overlay.anchor(target).frame(frame);
                    if let (Frame::Content, SlabId::Plot(i)) = (frame, target) {
                        if let Some(proto::plot::Coord::Canvas(canvas)) =
                            &self.resolved.tree.plots[i].plot.coord
                        {
                            let view = canvas.options.as_ref().and_then(|o| o.bounds());
                            overlay = overlay.map_frame(move |r| {
                                let ([dx, dy], [w, h]) = avenger_coords::CanvasProjection::new(
                                    [r.width, r.height],
                                    view,
                                )
                                .frame();
                                Rect::new(r.x + dx, r.y + dy, w, h)
                            });
                        }
                    }
                } else {
                    ids.warnings.push(crate::EvalWarning::Anchor {
                        path: slot,
                        reason: format!(
                            "anchor {name} is missing or ambiguous, using the containing layout"
                        ),
                    });
                }
            }
            host = host.overlay(overlay);
        }
        ids.layer = parent;
        host
    }
}
