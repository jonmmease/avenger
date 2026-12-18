//! Resolve each attachment against final in-flow geometry.
use super::{Solver, box_max, length};
use crate::{
    BoxPlacement, Direction, Frame, LayoutError, Overflow, Rect,
    lower::{OverlayNode, Tree},
};
use std::{collections::HashMap, hash::Hash};

/// Merging can move slab IDs. Bind them after that step but before
/// measurement. Wrap variants keep the same indices and can change which
/// representative draws a slab.
pub(super) fn bind_anchors<Id: Eq + Hash>(tree: &mut Tree<Id>) -> Result<(), LayoutError> {
    if !tree.overlays.iter().any(|o| o.anchor.is_some()) {
        return Ok(());
    }
    let ids: HashMap<_, _> = tree
        .nodes
        .iter()
        .enumerate()
        .filter_map(|(i, n)| n.id.as_ref().map(|id| (id, i)))
        .collect();
    for overlay in &mut tree.overlays {
        if let Some(id) = overlay.anchor.take() {
            let root = tree.nodes[overlay.reference_node].root;
            overlay.reference_node = *ids
                .get(&id)
                .filter(|&&i| tree.nodes[i].root == root)
                .ok_or_else(|| LayoutError::InvalidValue {
                    path: tree.nodes[overlay.root].path.clone(),
                    field: "anchor outside the host's flow",
                })?;
        }
    }
    Ok(())
}

type Ranges = [(f64, f64); 2];

fn rect([x, y]: Ranges) -> Rect {
    Rect::from_solver_ranges(x, y)
}

pub(super) fn finite(rect: Rect) -> bool {
    [
        rect.x,
        rect.y,
        rect.width,
        rect.height,
        rect.right(),
        rect.bottom(),
    ]
    .into_iter()
    .all(f32::is_finite)
}

impl<Id: Clone + Eq + Hash> Solver<'_, '_, Id> {
    /// Guides outside the allocated box. Flush guides reserve no space
    /// in flow but still count when we pin the visible edge of a panel.
    fn outside(&self, node: usize, dir: Direction) -> [f64; 2] {
        let state = &self.states[dir.index()];
        let entry = &self.tree.nodes[node];
        [0, 1].map(|k| {
            let side = dir.sides()[k];
            if entry.overflow[side.index()] != Overflow::Flush {
                return state.export[node][k];
            }
            let reach = self.slab_base(dir, node, k) + self.slab_sum(dir, node, side);
            (reach.max(self.overhang_reach(dir, node, k)) - self.inset(node, side)).max(0.)
        })
    }

    fn frame(&self, node: usize, frame: Frame) -> Ranges {
        let entry = &self.tree.nodes[node];
        Direction::BOTH.map(|dir| {
            let d = dir.index();
            let state = &self.states[d];
            match frame {
                Frame::Content => state.content[node],
                Frame::Padding => {
                    let sides = dir.sides();
                    let [before, after] = sides.map(|s| f64::from(entry.padding.side(s)));
                    let [leading, trailing] = sides.map(|s| self.border_width(node, s));
                    let (start, end) = state.content[node];
                    let (left, right) = state.boxed[node];
                    let low = (start - before).max(left + leading).min(right);
                    (low, (end + after).min(right - trailing).max(low))
                }
                Frame::Outer => {
                    let [before, after] = self.outside(node, dir);
                    let (start, end) = state.boxed[node];
                    // Guides follow the aspect-fitted content. Any gutter
                    // between that content and the box absorbs their reach.
                    let (inner_start, inner_end) = state.content[node];
                    let [leading, trailing] = state.contain[node];
                    let mut outer = (
                        start.min(inner_start - leading - before),
                        end.max(inner_end + trailing + after),
                    );
                    // A definite flex slot can overflow after measurement.
                    // Its trailing guides are placed past the last item.
                    if self.tree.flex(node).is_some() && state.edge[node][1] > 0. {
                        for &band in &entry.slabs[dir.sides()[1].index()] {
                            outer.1 = outer.1.max(state.slot[band].1);
                        }
                    }
                    outer
                }
                Frame::Root => {
                    let slot = state.slot[entry.root];
                    if entry.root == 0 {
                        (0., slot.1 + self.padding()[d][1])
                    } else {
                        slot
                    }
                }
            }
        })
    }

    pub(super) fn padding_frame(&self, node: usize) -> Rect {
        rect(self.frame(node, Frame::Padding))
    }

    pub(super) fn outer(&self, node: usize) -> Rect {
        rect(self.frame(node, Frame::Outer))
    }

    fn reference(&self, overlay: &OverlayNode<Id>) -> Result<Ranges, LayoutError> {
        let tree = self.tree;
        let node = overlay.reference_node;
        let anchor = tree.nodes[node].represented_by.unwrap_or(node);
        let frame = self.frame(anchor, overlay.frame);
        if !finite(rect(frame)) {
            return Err(LayoutError::CoordinateOverflow);
        }
        let Some(map) = &overlay.mapping else {
            return Ok(frame);
        };
        let mapped = (map.0)(rect(frame));
        if !finite(mapped) {
            return Err(LayoutError::CoordinateOverflow);
        }
        if mapped.width < 0. || mapped.height < 0. {
            return Err(LayoutError::InvalidValue {
                path: tree.nodes[overlay.root].path.clone(),
                field: "negative mapped extent",
            });
        }
        let range = |start: f32, size: f32| (f64::from(start), f64::from(start) + f64::from(size));
        Ok([
            range(mapped.x, mapped.width),
            range(mapped.y, mapped.height),
        ])
    }

    pub(super) fn solve_attachments(&mut self) -> Result<(), LayoutError> {
        let tree = self.tree;
        for overlay in &tree.overlays {
            let frame = self.reference(overlay)?;
            self.references.insert(overlay.root, rect(frame));
            self.placements = Some(&overlay.placements);
            let available = [0, 1].map(|d| {
                let (start, end) = frame[d];
                overlay.placements[d].range(start, end - start)
            });
            self.solve_root(
                overlay.root,
                available.map(|(start, _)| start),
                available.map(|(_, span)| Some(span)),
            )?;
            if self.recounted() {
                break;
            }
        }
        Ok(())
    }

    pub(super) fn root_slot(
        &self,
        dir: Direction,
        root: usize,
        origin: f64,
        available: Option<f64>,
    ) -> (f64, f64) {
        let d = dir.index();
        let state = &self.states[d];
        let open = if self.minimums {
            state.box_min[root]
        } else {
            state.box_fit[root]
        };
        let span = available.unwrap_or(open);
        let Some(placements) = self.placements else {
            return (origin, origin + span);
        };
        let placement = placements[d];
        let mut minimum = self.placement_min(root, dir);
        if placement.fits() {
            // A fit box must have room for its smallest line. A definite
            // flex slot can instead let the items overflow inside it.
            minimum = state.box_min[root];
            if d == 0 {
                minimum = minimum
                    .max(self.min_content_width(root) + state.contain[root].iter().sum::<f64>());
            }
        }
        let (start, end) = self.positioned_range(root, dir, placement, span, minimum);
        (origin + start, origin + end)
    }

    /// Use the same available height for aspect fitting, before imposing
    /// the minimum derived from the as-yet uncapped column widths.
    pub(super) fn positioned_range(
        &self,
        root: usize,
        dir: Direction,
        placement: BoxPlacement,
        span: f64,
        minimum: f64,
    ) -> (f64, f64) {
        let state = &self.states[dir.index()];
        let [before, after] = self.outside(root, dir);
        let extra = before + after;
        let mut min = (minimum + extra).max(f64::from(placement.min.unwrap_or_default()));
        let mut max = (box_max(self.tree, state, root, dir) + extra)
            .min(placement.max.map_or(f64::INFINITY, f64::from));
        // Enforce pixel bounds before alignment. Expanding from the start
        // afterward would move a pinned end edge by a device pixel.
        if let Some(snap) = self.snap {
            min = snap.up(min);
            max = snap.down(max);
        }
        let (delta, size) = placement.allocate(span, state.box_fit[root] + extra, min, max);
        (delta + before, delta + size - after)
    }

    /// Keep relative moves out of intrinsic and track calculations. Translate each
    /// final range once, before any dependent attachment reads it. A relative
    /// node keeps its own slot, while descendants move with their parent.
    pub(super) fn displace(&mut self, root: usize) {
        if self.shifts.is_empty() {
            return;
        }
        for i in self.tree.members(root) {
            let node = &self.tree.nodes[i];
            for dir in Direction::BOTH {
                let d = dir.index();
                let state = &mut self.states[d];
                let inherited = node.parent.map_or(0., |p| self.shifts[p][d]);
                let own = node.relative.map_or(0., |offset| {
                    let span = length(node.parent.map_or(state.slot[i], |p| state.content[p]));
                    let delta = offset[d].resolve(span);
                    self.snap.map_or(delta, |s| s.round(delta))
                });
                let shift = inherited + own;
                self.shifts[i][d] = shift;
                let translate = |(a, b): (f64, f64)| (a + shift, b + shift);
                let slot = state.slot[i];
                state.slot[i] = (slot.0 + inherited, slot.1 + inherited);
                state.boxed[i] = translate(state.boxed[i]);
                state.content[i] = translate(state.content[i]);
                if let Some(owner) = self.plans[d].owner_plan[i]
                    && let Some(a) = &mut state.owners[owner].allocation
                {
                    for x in &mut a.starts {
                        *x += shift;
                    }
                }
                if let Some(flex) = self.tree.flex(i)
                    && flex.direction != dir
                {
                    let data = self.flex.get_mut(&i).unwrap();
                    for r in &mut data.cross {
                        *r = translate(*r);
                    }
                }
            }
        }
    }
}
