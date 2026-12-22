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
    fn solve(&self, length: f32, measurer: &mut Measurer) -> Result<Measured<SlabId>, LayoutError> {
        let mut options = SolveOptions::default();
        if self.side.is_vertical() {
            options.height = Some(length);
        } else {
            options.width = Some(length);
        }
        self.layout.measure(&options, measurer)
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
    ) -> Result<(Measured<SlabId>, Rect), LayoutError> {
        let length = if self.side.is_vertical() {
            slot.height
        } else {
            slot.width
        };
        let measured = match measurer.control_measurements.remove(&index) {
            Some((at, measured)) if length == at => measured,
            _ => self.solve(length, measurer)?,
        };
        let rect = nearest_edge(
            slot,
            self.side,
            self.thickness(measured.solution().size()),
            self.offset,
        );
        Ok((measured, rect))
    }
}

impl Measurer<'_> {
    // The layout callback can record an error but cannot return it.
    pub(crate) fn check_controls(&mut self) -> Result<(), LayoutError> {
        self.error.take().map_or(Ok(()), Err)
    }

    pub(super) fn control_measure(&mut self, index: usize, length: f32) -> Option<Measurement> {
        let control = &self.controls[index];
        match control.solve(length, self) {
            Ok(measured) => {
                let thickness = control.thickness(measured.solution().size()) + control.offset;
                self.control_measurements.insert(index, (length, measured));
                Some(thickness.into())
            }
            Err(error) => {
                self.error.get_or_insert(error);
                None
            }
        }
    }
}

/// A control is measured in its own coordinate space. Keep its solution so
/// local guides can still resolve their representatives, and translate the
/// boxes once at lookup for drawing, focus and input.
pub(crate) struct Placed<'a> {
    host: &'a Solution<SlabId>,
    pub panel: Option<crate::PanelFrame>,
    controls: Vec<(Rect, Measured<SlabId>)>,
    owners: HashMap<SlabId, usize>,
}

pub(crate) struct PlacedRegion<'a> {
    pub id: Option<SlabId>,
    pub path: (Option<usize>, &'a [avenger_layout::PathStep]),
    pub content: Rect,

    pub boxed: Rect,
}

impl<'a> Placed<'a> {
    pub fn new(
        host: &'a Solution<SlabId>,
        lowered: &Lowered,
        measurer: &mut Measurer,
    ) -> Result<Self, LayoutError> {
        let mut placed = Self {
            host,
            panel: None,
            controls: Vec::new(),
            owners: HashMap::new(),
        };
        for (i, control) in lowered.controls.iter().enumerate() {
            let Some(slot) = host.region(&SlabId::Control(i)) else {
                continue;
            };
            let (measured, frame) = control.place(i, slot.content, measurer)?;
            let owner = placed.controls.len();
            placed.owners.extend(
                measured
                    .solution()
                    .regions()
                    .filter_map(|r| r.id.map(|id| (id, owner))),
            );
            placed.controls.push((frame, measured));
        }
        measurer.check_controls()?;
        Ok(placed)
    }

    pub(crate) fn place_panel(
        &mut self,
        lowered: &Lowered,
        measurer: &mut Measurer,
        request: &crate::PanelRequest,
    ) -> Result<(), LayoutError> {
        let Some(panel) = lowered.panels.iter().find(|p| p.owner == request.owner) else {
            return Ok(());
        };
        let Some(trigger) = self.region(&panel.trigger).map(|r| r.boxed) else {
            return Ok(());
        };
        let [width, height] = request.viewport;
        if width <= 0. || height <= 0. || trigger.width <= 0. || trigger.height <= 0. {
            return Ok(());
        }
        let options = SolveOptions::default();
        let natural = panel.layout.measure(&options, measurer)?;
        let w = natural
            .solution()
            .size()
            .width
            .max(trigger.width)
            .min(width);
        let measured = panel.layout.measure_reusing(
            &natural,
            &SolveOptions {
                width: Some(w),
                ..options
            },
            measurer,
        )?;
        let size = measured.solution().size();
        let x = trigger.x.clamp(0., (width - w).max(0.));
        let (y, h) = crate::evaluator::popup_span(
            trigger.y,
            trigger.bottom(),
            height,
            size.height,
            size.height,
        );
        let max_scroll = (size.height - h).max(0.);
        let scroll = request.scroll.clamp(0., max_scroll);
        let frame = Rect::new(x, y - scroll, w, size.height);
        let owner = self.controls.len();
        self.owners.extend(
            measured
                .solution()
                .regions()
                .filter_map(|r| r.id.map(|id| (id, owner))),
        );
        self.controls.push((frame, measured));
        self.panel = Some(crate::PanelFrame {
            rect: Rect::new(x, y, w, h),
            scroll,
            max_scroll,
            layer: panel.layer,
        });
        measurer.check_controls()
    }

    pub(super) fn controls(&self) -> impl Iterator<Item = &Measured<SlabId>> {
        self.controls.iter().map(|(_, measured)| measured)
    }

    pub fn stopped_at_limit(&self) -> bool {
        self.host.explanation().stopped_at_limit
            || self
                .controls()
                .any(|m| m.solution().explanation().stopped_at_limit)
    }

    pub fn region(&self, id: &SlabId) -> Option<PlacedRegion<'_>> {
        self.lookup(id, false)
    }

    pub fn representative(&self, id: &SlabId) -> Option<PlacedRegion<'_>> {
        self.lookup(id, true)
    }

    fn lookup(&self, id: &SlabId, representative: bool) -> Option<PlacedRegion<'_>> {
        let owner = self.owners.get(id).copied();
        let (origin, solution) = match owner {
            Some(i) => (self.controls[i].0, self.controls[i].1.solution()),
            None => (Rect::default(), self.host),
        };
        let r = if representative {
            solution.representative(id)
        } else {
            solution.region(id)
        }?;
        let translate = |r: Rect| Rect {
            x: r.x + origin.x,
            y: r.y + origin.y,
            ..r
        };
        Some(PlacedRegion {
            id: r.id,
            path: (owner, &r.path),
            content: translate(r.content),

            boxed: translate(r.boxed),
        })
    }
}

enum Sizing<'a> {
    Widget,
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

// The sizing wrapper around a plot contains its exported guides too.
// A plot-area cap, by contrast, limits only the drawable content.
fn remaining_length(
    path: &str,
    max: f32,
    vertical: bool,
    solution: &Solution<SlabId>,
    ids: &Ids,
) -> Option<f32> {
    let id = ids.nodes.get(path)?;
    let region = solution.region(id)?;
    let rect = if matches!(id, SlabId::Plot(_)) {
        region.outer
    } else {
        region.boxed
    };
    let used = if vertical { rect.height } else { rect.width };
    Some((max - used).max(0.))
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
            for (position, item) in host.controls.iter().enumerate() {
                let (side, node, view) = match item {
                    ControlRef::Widget(_) => {
                        if let Some(at) = held
                            .iter()
                            .position(|&i| {
                                let group = &self.resolved.widgets[self.widgets[i].group];
                                group.members.iter().any(|m| {
                                    matches!(m.site, avenger_chart::resolve::WidgetSite::Plot(p) if p == index)
                                        && m.index == position
                                })
                            })
                        {
                            let i = held.remove(at);
                            if let Some(entry) = self.hosted_widget(path, i, ids) {
                                add(self.widgets[i].side, entry);
                            }
                        }
                        continue;
                    }
                    ControlRef::View {
                        node: view, slot, ..
                    } => {
                        let key = node_path(view, slot);
                        let nodes = &self.nodes.nodes[&key];
                        (
                            crate::guides::side(&self.styles[nodes.plot]),
                            nodes.plot,
                            Some((*view, key)),
                        )
                    }
                };
                let style = &self.styles[node];
                if style.is_hidden() {
                    continue;
                }
                let offset = style.number(Property::Offset).unwrap_or_default().max(0.);
                let anchor = self.control_anchor(path, style, None, ids);
                let entry =
                    self.hosted_item(
                        path,
                        style,
                        side,
                        offset,
                        view,
                        anchor,
                        ids,
                        |ids| match item {
                            ControlRef::View { node, slot, .. } => {
                                self.node(node, slot, true, None, ids)
                            }
                            ControlRef::Widget(_) => unreachable!(),
                        },
                    );
                if let Some(entry) = entry {
                    add(side, entry);
                }
            }
        }
        // Shared widgets have one physical occurrence at their common ancestor.
        for i in held {
            if let Some(entry) = self.hosted_widget(path, i, ids) {
                add(self.widgets[i].side, entry);
            }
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

    // Split before measuring slabs. Absolute controls participate only in
    // the host solve's placement pass. In-flow controls keep local measures.
    #[allow(clippy::too_many_arguments)]
    fn hosted_item(
        &self,
        path: &str,
        style: &ComputedStyle,
        side: GuideSide,
        offset: f32,
        view: Option<(&proto::Node, String)>,
        anchor: Option<(SlabId, avenger_layout::Frame)>,
        ids: &mut Ids,
        build: impl FnOnce(&mut Ids) -> Layout<SlabId>,
    ) -> Option<Item> {
        let parent = ids.layer;
        if anchor.is_some() || style.keyword(Property::Position) == Some("relative") {
            ids.next_layer += 1;
            ids.layer = ids.next_layer;
        }
        let first = ids.layer;
        let layout = build(ids);
        ids.layer = parent;
        if let Some(anchor) = anchor {
            self.float_control(path, layout, style, anchor, first, ids);
            return None;
        }
        let layout = position::relative(sized(layout, style, None), style);
        let control = Control {
            layout,
            side,
            offset,
        };
        match self.control_item(control, view, style, ids) {
            Ok(entry) => Some(entry),
            Err(e) => {
                ids.error.get_or_insert(e);
                None
            }
        }
    }

    fn hosted_widget(&self, path: &str, index: usize, ids: &mut Ids) -> Option<Item> {
        let widget = &self.widgets[index];
        let style = &self.styles[self.nodes.widgets[widget.group].widget];
        let anchor = self.control_anchor(path, style, Some(widget.group), ids);
        // Keep the native guide slab on anchor failure too. Its own
        // measurement handles width, including an explicit width.
        if anchor.is_none()
            && style.keyword(Property::Position) != Some("relative")
            && [
                Property::Height,
                Property::MinWidth,
                Property::MinHeight,
                Property::MaxWidth,
                Property::MaxHeight,
            ]
            .into_iter()
            .all(|p| style.number(p).is_none())
        {
            return Some(self.widget_item(index, ids));
        }
        self.hosted_item(
            path,
            style,
            widget.side,
            widget.offset,
            None,
            anchor,
            ids,
            |ids| {
                let id = ids.slab(SlabId::Leaf(index));
                Leaf::new()
                    .id(id)
                    .content_key(self.widget_strip(index, id, ids))
                    .into()
            },
        )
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
        for (i, child) in flow_children(layout).iter().enumerate() {
            let slot = format!("{path}.children[{i}]");
            let key = node_path(child, &slot);
            let id = self.nodes.items[&key];
            let item = &self.styles[id];
            if position::absolute(item)
                || (item.is_hidden() && !child.item.as_ref().is_some_and(|item| item.reserve))
            {
                continue;
            }
            let node = ids.nodes.get(&key);
            let region = node.and_then(|id| solution.region(id));
            let size = |r: Rect| if vertical { r.height } else { r.width };
            // Plot limits apply inside the guides. Flex limits cap the whole slot.
            let mut inner_spare = f32::INFINITY;
            let (inner, inner_key) = self.sizing_view(child, key, |path, style| {
                if style.number(length).is_some() {
                    inner_spare = 0.;
                } else if let Some(remaining) = style
                    .number(cap)
                    .and_then(|max| remaining_length(path, max, vertical, solution, ids))
                {
                    inner_spare = inner_spare.min(remaining);
                }
            });
            let inner_node = ids.nodes.get(&inner_key);
            let plot_spare = match (inner_node, inner_node.and_then(|id| solution.region(id))) {
                (Some(SlabId::Plot(index)), Some(r)) => {
                    let area = self.plot_area_style(*index);
                    if area.number(length).is_some() {
                        Some(0.)
                    } else {
                        Some(
                            area.number(cap)
                                .map_or(f32::INFINITY, |max| (max - size(r.content)).max(0.)),
                        )
                    }
                }
                _ => None,
            };
            if main {
                if style_number(item, Property::FlexGrow) <= 0. {
                    continue;
                }
                let used = region.map_or_else(
                    || {
                        // A hidden reserved item keeps its basis but has no painted region.
                        let min = if vertical {
                            Property::MinHeight
                        } else {
                            Property::MinWidth
                        };
                        flex_basis(item, length)
                            .unwrap_or_default()
                            .max(style_number(item, min))
                    },
                    |r| size(r.slot),
                );
                let available = item
                    .number(cap)
                    .map_or(f32::INFINITY, |max| (max - used).max(0.));
                spare += available
                    .min(inner_spare)
                    .min(plot_spare.unwrap_or(f32::INFINITY));
            } else {
                let align = item
                    .keyword(Property::AlignSelf)
                    .filter(|a| *a != "auto")
                    .or_else(|| style.keyword(Property::AlignItems));
                if align != Some("stretch") || item.number(length).is_some() {
                    continue;
                }
                let Some(region) = region else { continue };
                // A stretched label or empty cell can fill the slot, but has no
                // content that can use more length. Look through nested layouts.
                let available = match inner {
                    Some(Node::Layout(nested)) => {
                        self.growth_capacity(nested, &inner_key, vertical, solution, ids)
                    }
                    _ => plot_spare.unwrap_or(0.),
                };
                let remaining = item
                    .number(cap)
                    .map_or(f32::INFINITY, |max| (max - size(region.slot)).max(0.));
                spare = spare.max(available.min(remaining).min(inner_spare));
            }
            if spare.is_infinite() {
                break;
            }
        }
        spare
    }

    fn control_item(
        &self,
        control: Control,
        view: Option<(&proto::Node, String)>,
        style: &ComputedStyle,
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
            control_measurements: Default::default(),
            error: None,
            guides: self.guides,
            geo_plots: self.geo_plots,
            widgets: self.widgets,
            engine: self.engine,
            floors: &held_strips(&ids.slabs, &ids.strips, &ids.contents, self.floors),
            raised: false,
        };
        let natural = control
            .layout
            .measure(&SolveOptions::default(), &mut measurer)?;
        if let Some(error) = measurer.error {
            return Err(error);
        }
        let preferred = natural.solution().size().along(along);
        let min = natural.min_size()?.along(along).min(preferred);
        let id = ids.slab(SlabId::Control(ids.controls.len()));
        let mut slab = Slab::new().id(id).max_content(preferred);
        let offset = control.offset;
        ids.controls.push(control);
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
        // The outer slot includes every wrapper. An inner cap limits the
        // remaining growth after those wrappers and local guides are measured.
        let mut fixed_length = style.number(length).is_some();
        let mut has_min = style.number(minimum).is_some();
        let mut limit = style.number(cap);
        let sizing = if let Some((node, path)) = view {
            let (inner, key) = self.sizing_view(node, path, |path, child| {
                fixed_length |= child.number(length).is_some();
                has_min |= child.number(minimum).is_some();
                if let Some(remaining) = child
                    .number(cap)
                    .and_then(|max| remaining_length(path, max, vertical, natural.solution(), ids))
                {
                    let total = preferred + remaining;
                    limit = Some(limit.map_or(total, |l| l.min(total)));
                }
            });
            match inner {
                Some(Node::Plot(_)) => match ids.nodes.get(&key) {
                    Some(SlabId::Plot(i)) => Sizing::Plot(*i, self.plot_area_style(*i)),
                    _ => Sizing::Intrinsic,
                },
                Some(Node::Layout(p)) => Sizing::Layout(p, key),
                _ => Sizing::Intrinsic,
            }
        } else {
            Sizing::Widget
        };
        let (fixed, full, grow, max) = if fixed_length {
            (true, false, false, None)
        } else {
            match sizing {
                // A shifted widget keeps the length of its guide slot.
                Sizing::Widget => (true, false, false, None),
                Sizing::Intrinsic => (min == preferred, false, false, None),
                Sizing::Layout(p, ref path) => {
                    let extra = self.growth_capacity(p, path, vertical, natural.solution(), ids);
                    (
                        min == preferred && extra == 0.,
                        false,
                        extra > 0.,
                        extra.is_finite().then_some(preferred + extra),
                    )
                }
                Sizing::Plot(index, area) => {
                    let fixed = area.number(length).is_some();
                    let full = !fixed
                        && area.number(hint).is_none()
                        && area.number(minimum).is_none()
                        && !has_min;
                    // Plot limits apply to the drawing area. The track also
                    // holds the axes, legends and overhang of its labels.
                    let max = area.number(cap).map(|cap| {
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
                    (fixed, full, true, max)
                }
            }
        };
        let max = match (max, limit) {
            (Some(a), Some(b)) => Some(a.min(b).max(min)),
            (None, Some(b)) => Some(b.max(min)),
            (a, None) => a,
        };
        if let (true, Some(limit), Sizing::Plot(_, area)) = (full, max, &sizing) {
            slab = slab
                .max_length(limit)
                .place(Placement::stretch(plot_align(area)));
        }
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
