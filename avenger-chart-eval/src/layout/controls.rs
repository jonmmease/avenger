//! A control takes one slot on the host. Measure its own layout at the slot
//! length and reuse that solution to place every child, including local guides.
use super::*;
use avenger_layout::{LayoutError, Solution};

pub(crate) struct Control {
    layout: Layout<SlabId>,
    side: GuideSide,
    offset: f32,
}

impl Control {
    fn solve(&self, length: f32, measurer: &mut Measurer) -> Result<Solution<SlabId>, LayoutError> {
        let mut options = SolveOptions::default();
        if self.side.is_vertical() {
            options.height = Some(length);
        } else {
            options.width = Some(length);
        }
        Ok(self.layout.measure(&options, measurer)?.solution().clone())
    }

    fn thickness(&self, size: Size) -> f32 {
        if self.side.is_vertical() {
            size.width
        } else {
            size.height
        }
    }

    pub(crate) fn place(
        &self,
        index: usize,
        slot: Rect,
        measurer: &mut Measurer,
    ) -> Result<(Solution<SlabId>, Rect), LayoutError> {
        let length = if self.side.is_vertical() {
            slot.height
        } else {
            slot.width
        };
        let solution = match measurer.solutions.remove(&index) {
            Some((at, solution)) if length == at => solution,
            _ => self.solve(length, measurer)?,
        };
        let rect = nearest_edge(
            slot,
            self.side,
            self.thickness(solution.size()),
            self.offset,
        );
        Ok((solution, rect))
    }
}

impl Measurer<'_> {
    pub(super) fn control_measure(&mut self, index: usize, length: f32) -> Option<Measurement> {
        let control = &self.controls[index];
        match control.solve(length, self) {
            Ok(solution) => {
                let thickness = control.thickness(solution.size()) + control.offset;
                self.solutions.insert(index, (length, solution));
                Some(thickness.into())
            }
            Err(error) => {
                self.error.get_or_insert(error);
                None
            }
        }
    }
}

enum Sizing<'a> {
    Intrinsic,
    Layout(&'a proto::Layout, String),
    Plot(usize, &'a ComputedStyle),
}

struct Item {
    slab: Slab<SlabId>,
    track: Track,
    offset: f32,
    full: bool,
}

impl Lowering<'_> {
    pub(super) fn control_slabs(&self, path: &str, ids: &mut Ids) -> Vec<(Side, Hosted)> {
        let mut sides: Vec<(GuideSide, Vec<Item>)> = Vec::new();
        let mut add = |side, item| {
            if let Some((_, items)) = sides.iter_mut().find(|(s, _)| *s == side) {
                items.push(item);
            } else {
                sides.push((side, vec![item]));
            }
        };
        let mut held: Vec<_> = (0..self.widgets.len())
            .filter(|&i| self.widget_owner(i) == Some(path))
            .collect();
        if let SlabId::Plot(index) = ids.nodes[path] {
            let host = &self.resolved.tree.plots[index];
            use avenger_chart::resolve::ControlRef;
            for item in &host.controls {
                let (side, layout, component, sizing) = match item {
                    ControlRef::Widget(widget) => {
                        if let Some(at) = held
                            .iter()
                            .position(|&i| self.widgets[i].evaluated.id == widget.id)
                        {
                            let i = held.remove(at);
                            add(self.widgets[i].side, self.widget_item(i, ids));
                        }
                        continue;
                    }
                    ControlRef::Plot(index) => {
                        let index = *index;
                        let guide_ref = &self.resolved.tree.plots[index];
                        if self
                            .nodes
                            .hidden(self.styles, self.nodes.plot(&guide_ref.path).plot)
                        {
                            continue;
                        }
                        let guide = guide_ref.plot;
                        let component = guide_ref
                            .layers
                            .clone()
                            .find_map(|i| self.nodes.components[i]);
                        (
                            guide_side(guide.guide.as_ref().expect("guide placement")),
                            self.plot(index, ids),
                            component,
                            Sizing::Plot(index, self.plot_area_style(index)),
                        )
                    }
                    ControlRef::View {
                        node: view,
                        slot,
                        placement,
                    } => {
                        let side = guide_side(placement);
                        let path = node_path(view, slot);
                        let component = self.nodes.nodes[&path].component;
                        if self.nodes.hidden(self.styles, self.nodes.nodes[&path].plot) {
                            continue;
                        }
                        let sizing = match view.node.as_ref() {
                            Some(Node::Layout(p)) => Sizing::Layout(p, path),
                            _ => Sizing::Intrinsic,
                        };
                        (
                            side,
                            self.node(view, slot, true, None, ids),
                            component,
                            sizing,
                        )
                    }
                };
                let offset = component
                    .and_then(|node| self.styles[node].number(Property::Offset))
                    .unwrap_or_default()
                    .max(0.);
                let control = Control {
                    layout,
                    side,
                    offset,
                };
                match self.control_item(control, sizing, ids) {
                    Ok(item) => add(side, item),
                    Err(error) => {
                        ids.error.get_or_insert(error);
                    }
                }
            }
        }
        // Shared widgets can belong to a common ancestor of their declarations.
        for i in held {
            add(self.widgets[i].side, self.widget_item(i, ids));
        }
        let mut slabs = Vec::new();
        for (side, items) in sides {
            let side = layout_side(side);
            let mut line = Vec::new();
            for item in items {
                if item.full {
                    flush(&mut slabs, side, &mut line);
                    slabs.push((side, Hosted::Slab(item.slab.space())));
                } else {
                    line.push(item);
                }
            }
            flush(&mut slabs, side, &mut line);
        }
        slabs
    }

    fn widget_item(&self, index: usize, ids: &mut Ids) -> Item {
        let id = ids.slab(SlabId::Widget(index));
        let widget = &self.widgets[index];
        Item {
            slab: Slab::new()
                .id(id)
                .content_key(self.widget_strip(index, id, ids)),
            track: Track::px(widget.extent()[0]),
            offset: widget.offset,
            full: false,
        }
    }

    /// Extra length that a hosted layout can use along the guide. Measure
    /// capacity from the natural slots so padding and gaps count only once.
    fn growth_capacity(
        &self,
        layout: &proto::Layout,
        path: &str,
        vertical: bool,
        solution: &Solution<SlabId>,
        ids: &Ids,
    ) -> f32 {
        use avenger_layout::TrackSize;
        let style = self.plot_style(path);
        if let Some(plan) = self.grids.get(path) {
            let tracks = if vertical { &plan.rows } else { &plan.columns };
            let stretch = vertical
                || matches!(
                    style.keyword(Property::JustifyContent),
                    None | Some("normal" | "stretch")
                );
            return if tracks.iter().any(|t| {
                matches!(t.size, TrackSize::Fr { .. })
                    || (stretch && matches!(t.size, TrackSize::Auto))
            }) {
                f32::INFINITY
            } else {
                0.
            };
        }
        let main = vertical == (style.keyword(Property::FlexDirection) == Some("column"));
        let (length, cap) = if vertical {
            (Property::Height, Property::MaxHeight)
        } else {
            (Property::Width, Property::MaxWidth)
        };
        let mut spare = 0f32;
        for (i, child) in layout.children.iter().enumerate() {
            let slot = format!("{path}.children[{i}]");
            let key = node_path(child, &slot);
            let id = self.nodes.items[&key];
            if self.nodes.hidden(self.styles, id)
                && !child.item.as_ref().is_some_and(|item| item.reserve)
            {
                continue;
            }
            let item = &self.styles[id];
            let region = ids.nodes.get(&key).and_then(|id| solution.region(id));
            let size = |r: Rect| if vertical { r.height } else { r.width };
            if main {
                if item.number(Property::FlexLength).is_some()
                    || style_number(item, Property::FlexGrow) <= 0.
                {
                    continue;
                }
                let Some(max) = item.number(cap) else {
                    return f32::INFINITY;
                };
                let used = region.map_or(0., |r| size(r.slot));
                spare += (max - used).max(0.);
            } else {
                let align = item
                    .keyword(Property::AlignSelf)
                    .filter(|a| *a != "auto")
                    .or_else(|| style.keyword(Property::AlignItems));
                if align != Some("stretch") {
                    continue;
                }
                let Some(SlabId::Plot(index)) = ids.nodes.get(&key) else {
                    return f32::INFINITY;
                };
                let area = self.plot_area_style(*index);
                if area.number(length).is_some() {
                    continue;
                }
                let Some(max) = area.number(cap) else {
                    return f32::INFINITY;
                };
                if let Some(r) = region {
                    spare = spare.max(max - size(r.content));
                }
            }
        }
        spare
    }

    fn control_item(
        &self,
        control: Control,
        sizing: Sizing,
        ids: &mut Ids,
    ) -> Result<Item, LayoutError> {
        let side = control.side;
        let vertical = side.is_vertical();
        let along = if vertical {
            Direction::Vertical
        } else {
            Direction::Horizontal
        };
        let mut measurer = Measurer {
            controls: &[],
            solutions: Default::default(),
            error: None,
            guides: self.guides,
            geo_plots: self.geo_plots,
            widgets: self.widgets,
            engine: self.engine,
            floors: &HashMap::new(),
            raised: false,
        };
        let natural = control
            .layout
            .measure(&SolveOptions::default(), &mut measurer)?;
        let preferred = natural.solution().size().along(along);
        let min = natural.min_size()?.along(along).min(preferred);
        let id = ids.slab(SlabId::Control(ids.controls.len()));
        let mut slab = Slab::new().id(id).max_content(preferred);
        let offset = control.offset;
        ids.controls.push(control);
        let (fixed, full, grow, max) = match sizing {
            Sizing::Intrinsic => (min == preferred, false, false, None),
            Sizing::Layout(p, path) => {
                let extra = self.growth_capacity(p, &path, vertical, natural.solution(), ids);
                (
                    min == preferred && extra == 0.,
                    false,
                    extra > 0.,
                    extra.is_finite().then_some(preferred + extra),
                )
            }
            Sizing::Plot(index, style) => {
                let (length, minimum, cap, hint) = if vertical {
                    (
                        Property::Height,
                        Property::MinHeight,
                        Property::MaxHeight,
                        Property::ContainIntrinsicHeight,
                    )
                } else {
                    (
                        Property::Width,
                        Property::MinWidth,
                        Property::MaxWidth,
                        Property::ContainIntrinsicWidth,
                    )
                };
                let fixed = style.number(length).is_some();
                let full =
                    !fixed && style.number(hint).is_none() && style.number(minimum).is_none();
                // Plot limits apply to the drawing area. The track also
                // holds the axes, legends and overhang of its labels.
                let max = style.number(cap).map(|cap| {
                    let region = natural
                        .solution()
                        .region(&SlabId::Plot(index))
                        .expect("a measured control plot");
                    let content = if vertical {
                        region.content.height
                    } else {
                        region.content.width
                    };
                    preferred + (cap - content).max(0.)
                });
                if let Some(max) = max.filter(|_| full) {
                    slab = slab
                        .max_length(max)
                        .place(Placement::stretch(plot_align(style)));
                }
                (fixed, full, true, max)
            }
        };
        let floor = if fixed { preferred } else { min };
        slab = if vertical {
            slab.min_height(floor)
        } else {
            slab.min_width(floor)
        };
        let track = if fixed {
            slab = slab.max_length(preferred);
            Track::px(preferred)
        } else if grow {
            max.map_or_else(|| Track::fr(1.), |limit| Track::fr_max(1., limit))
        } else {
            Track::auto()
        };
        Ok(Item {
            slab,
            track,
            offset,
            full,
        })
    }
}

fn flush(slabs: &mut Vec<(Side, Hosted)>, side: Side, line: &mut Vec<Item>) {
    if line.is_empty() {
        return;
    }
    let gap = line.iter().map(|i| i.offset).fold(0f32, f32::max);
    let tracks: Vec<_> = line.iter().map(|item| item.track.clone()).collect();
    let mut stack = SlabStack::new(line.drain(..).map(|i| i.slab).collect::<Vec<_>>())
        .flex()
        .gap(Gap::new(gap))
        .wrap(Gap::new(0.));
    for (i, track) in tracks.into_iter().enumerate() {
        stack = stack.track(i, track);
    }
    slabs.push((side, Hosted::Stack(stack)));
}
