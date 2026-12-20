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
    fn collect(&mut self, l: &'a Lowering, ids: &Ids, children: &'a [proto::Node], path: &str) {
        for (i, child) in children.iter().enumerate() {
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
            if style.keyword(Property::Position) == Some("static") {
                match &child.node {
                    Some(Node::Layout(p)) => self.collect(l, ids, flow_children(p), &path),
                    Some(Node::Component(c)) => self.collect(l, ids, &c.children, &path),
                    _ => {}
                }
            }
        }
    }
}

impl Lowering<'_> {
    pub(super) fn attach(
        &self,
        mut host: Layout<SlabId>,
        children: &[proto::Node],
        path: &str,
        ids: &mut Ids,
    ) -> Layout<SlabId> {
        let mut scope = Scope::default();
        scope.name(self.plot_style(path), ids.nodes[path], Frame::Outer);
        scope.collect(self, ids, children, path);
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
                        overlay = map_plot(overlay, self.resolved, i);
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

// Resolve the viewport once from the host projection, before applying offsets.
// The solver and the paint/input clip must use exactly the same fitted frame.
fn drawing_frame(resolved: &Resolved, i: usize) -> impl Fn(Rect) -> Rect + use<> {
    let canvas = match &resolved.tree.plots[i].plot.coord {
        Some(proto::plot::Coord::Canvas(c)) => Some(c.options.as_ref().and_then(|o| o.bounds())),
        _ => None,
    };
    move |r| {
        let Some(view) = canvas else { return r };
        let ([dx, dy], [w, h]) =
            avenger_coords::CanvasProjection::new([r.width, r.height], view).frame();
        Rect::new(r.x + dx, r.y + dy, w, h)
    }
}

fn map_plot(overlay: Overlay<SlabId>, resolved: &Resolved, i: usize) -> Overlay<SlabId> {
    overlay.map_frame(drawing_frame(resolved, i))
}

impl Lowered {
    pub(crate) fn clip(&self, id: SlabId, resolved: &Resolved, solution: &Placed) -> Option<Rect> {
        let &plot = self.clips.get(self.order.get(&id)?)?;
        let rect = solution.region(&SlabId::Plot(plot))?.content;
        Some(drawing_frame(resolved, plot)(rect))
    }
}

impl Lowering<'_> {
    // A normal host resolves names locally, including in a repeated facet.
    // A merged widget can use a unique named frame among its declarations.
    pub(super) fn control_anchor(
        &self,
        path: &str,
        style: &ComputedStyle,
        widget: Option<usize>,
        ids: &mut Ids,
    ) -> Option<(SlabId, Frame)> {
        if !absolute(style) {
            return None;
        }
        let host = ids.nodes[path];
        let name = style.string(Property::PositionAnchor);
        let outer = if path == "root.plot" {
            Frame::Root
        } else {
            Frame::Outer
        };
        if let SlabId::Plot(index) = host {
            if name.is_none() {
                let area = style.keyword(Property::PositionArea) == Some("center");
                return Some((
                    SlabId::Plot(index),
                    if area { Frame::Content } else { outer },
                ));
            }
        }
        let mut scope = Scope::default();
        if let Some(name) = name {
            scope.name(self.plot_style(path), host, outer);
            if let SlabId::Plot(i) = host {
                scope.name(self.plot_area_style(i), host, Frame::Content);
            } else if let Some(widget) = widget {
                for m in &self.resolved.widgets[widget].members {
                    let avenger_chart::resolve::WidgetSite::Plot(i) = m.site else {
                        continue;
                    };
                    let plot = &self.resolved.tree.plots[i];
                    let style = self.plot_style(&plot.path);
                    let node = self.nodes.nodes[&plot.path].plot;
                    let owner = self.nodes.nodes[path].plot;
                    if !ids.nodes.contains_key(&plot.path)
                        || std::iter::successors(Some(node), |&n| self.tree.parent(n))
                            .take_while(|&n| n != owner)
                            .any(|n| self.styles[n].is_hidden() || absolute(&self.styles[n]))
                    {
                        continue;
                    }
                    scope.name(style, SlabId::Plot(i), Frame::Outer);
                    scope.name(self.plot_area_style(i), SlabId::Plot(i), Frame::Content);
                }
            }
            if let Some(&Some(found)) = scope.anchors.get(name) {
                return Some(found);
            }
        }
        ids.warnings.push(crate::EvalWarning::Anchor {
            path: path.to_owned(),
            reason: match name {
                Some(name) => {
                    format!("anchor {name} is missing or ambiguous, using the control's side")
                }
                None => {
                    "a shared widget needs a unique named anchor, using the widget's side".into()
                }
            },
        });
        None
    }

    pub(super) fn float_control(
        &self,
        path: &str,
        drawing: Layout<SlabId>,
        style: &ComputedStyle,
        (target, frame): (SlabId, Frame),
        first: usize,
        ids: &mut Ids,
    ) {
        let mut overlay = Overlay::new(drawing)
            .position(axis(style, true), axis(style, false))
            .frame(frame);
        if target != ids.nodes[path] {
            overlay = overlay.anchor(target);
        }
        if let (Frame::Content, SlabId::Plot(i)) = (frame, target) {
            overlay = map_plot(overlay, self.resolved, i);
            for layer in first..=ids.next_layer {
                ids.clips.insert(layer, i);
            }
        }
        ids.overlays
            .entry(path.to_owned())
            .or_default()
            .push(overlay);
    }
}
