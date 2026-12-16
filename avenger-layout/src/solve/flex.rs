//! Integration of flex containers with the width-first measurement passes.
use super::{H, Solver, box_max, length, place};
use crate::explain::{FlexItemExplanation, FlexLineExplanation};
use crate::flex::{self, Item};
use crate::lower::{FlexNode, NodeKind};
use crate::{Direction, FlexWrap};
use std::hash::Hash;
use std::ops::Range;

#[derive(Default)]
pub(super) struct FlexState {
    pub lines: Vec<Range<usize>>,
    pub range: (f64, f64),
    items: Vec<Item>,
    natural: f64,
    pub explanation: Vec<FlexLineExplanation>,
}

fn explain_line(
    path: &[crate::PathStep],
    dir: Direction,
    line: &Range<usize>,
    free: f64,
    items: &[Item],
) -> FlexLineExplanation {
    FlexLineExplanation {
        path: path.to_vec(),
        direction: dir,
        children: line.clone(),
        free: free as f32,
        items: items
            .iter()
            .map(|i| FlexItemExplanation {
                base: i.base as f32,
                inner_base: i.inner as f32,
                min: i.min as f32,
                max: i.max.is_finite().then_some(i.max as f32),
                grow: i.grow as f32,
                shrink: i.shrink as f32,
                size: i.size as f32,
                frozen: i.frozen.unwrap(),
            })
            .collect(),
    }
}

/// A line's cross size is the largest contribution on it.
fn cross(flex: &FlexNode, line: Range<usize>, sizes: &[f64]) -> f64 {
    flex.items[line]
        .iter()
        .map(|&(child, _)| sizes[child])
        .fold(0.0, f64::max)
}

/// Use absolute endpoints to avoid cumulative rounding drift. Only move
/// an edge when a hard minimum needs another pixel. Fixed slots may overflow.
fn line_slot(
    snap: Option<super::Snap>,
    cursor: f64,
    size: f64,
    previous_end: f64,
    min: Option<f64>,
) -> (f64, f64) {
    let Some(snap) = snap else {
        return (cursor, cursor + size);
    };
    let start = previous_end.max(cursor);
    let Some(min) = min else {
        return (start, start + size);
    };
    let floor = snap.round(start) + snap.up(min);
    let end = (cursor + size).max(start);
    (start, if snap.round(end) < floor { floor } else { end })
}

impl<Id: Clone + Eq + Hash> Solver<'_, '_, Id> {
    /// A flex container reports its intrinsic need to a parent. A definite
    /// slot can still be smaller, in which case items overflow *inside* it.
    pub(super) fn placement_min(&self, node: usize, direction: Direction) -> f64 {
        let state = &self.states[direction.index()];
        if self.tree.flex(node).is_none() {
            return state.box_min[node];
        }
        f64::from(self.tree.nodes[node].min.along(direction))
            .max(self.slab_length_min(direction, node))
            + state.contain[node].iter().sum::<f64>()
    }

    fn item(&self, child: usize, sizing: crate::node::FlexSizing, dir: Direction) -> Item {
        let state = &self.states[dir.index()];
        let node = &self.tree.nodes[child];
        let padding = dir
            .sides()
            .iter()
            .map(|s| f64::from(node.padding[s.index()]))
            .sum();
        let hard = state.box_min[child];
        let intrinsic = if dir == H {
            hard.max(self.min_content_width(child) + state.contain[child].iter().sum::<f64>())
        } else {
            hard
        };
        // A bare leaf has no preferred content size. Use an explicit basis
        // for it, while respecting a host that actually answered zero.
        let mut fit = state.box_fit[child];
        if fit == 0.
            && matches!(node.kind, NodeKind::Leaf { .. })
            && self.max_content_of(child, dir).is_none()
        {
            fit = f64::from(sizing.basis.unwrap_or_default().min(node.max.along(dir)));
        }
        Item::new(sizing, hard, intrinsic, fit, padding)
    }

    pub(super) fn measure_flex(&mut self, node: usize, dir: Direction, flex: &FlexNode) {
        let gap = flex.gap(dir);
        let (minimum, preferred) = if dir == flex.direction {
            let items: Vec<_> = flex
                .items
                .iter()
                .map(|&(child, sizing)| self.item(child, sizing, dir))
                .collect();
            let gaps = flex::gaps(items.len(), gap);
            let minimum = if flex.wrap == FlexWrap::NoWrap {
                items.iter().map(Item::minimum).sum::<f64>() + gaps
            } else {
                items.iter().map(Item::minimum).fold(0.0, f64::max)
            };
            let preferred = items.iter().map(|i| i.natural).sum::<f64>() + gaps;
            let data = self.flex.entry(node).or_default();
            data.items = items;
            data.natural = preferred;
            (minimum, preferred)
        } else {
            let state = &self.states[dir.index()];
            let lines = &mut self.flex.entry(node).or_default().lines;
            // A column's width is measured before its main axis.
            if dir == H && !flex.items.is_empty() && lines.is_empty() {
                lines.push(0..flex.items.len());
            }
            let extent = |sizes: &[f64]| {
                lines
                    .iter()
                    .map(|line| cross(flex, line.clone(), sizes))
                    .sum::<f64>()
                    + flex::gaps(lines.len(), gap)
            };
            let preferred = extent(&state.box_fit);
            // Wrapped lines retain their natural heights even under overflow.
            let minimum = if flex.wrap == FlexWrap::NoWrap {
                extent(&state.box_min)
            } else {
                preferred
            };
            (minimum, preferred)
        };
        let n = &self.tree.nodes[node];
        let min = minimum
            .max(f64::from(n.min.along(dir)))
            .max(self.slab_length_min(dir, node));
        self.set_box(
            dir,
            node,
            min,
            preferred.min(f64::from(n.max.along(dir))).max(min),
        );
    }

    pub(super) fn allocate_flex(
        &mut self,
        node: usize,
        dir: Direction,
        flex: &FlexNode,
        open: bool,
    ) {
        let state = &self.states[dir.index()];
        let data = &self.flex[&node];
        let range = data.range;
        let available = length(range);
        let gap = flex.gap(dir);
        let mut slots = Vec::with_capacity(flex.items.len());
        if dir == flex.direction {
            let data = self.flex.get_mut(&node).unwrap();
            // A natural request sums bounded contributions on one line. Reapplying
            // basis and factors here could wrap or shrink those same contributions.
            let natural = open && (available - data.natural).abs() < 1e-4;
            let mode = if natural { FlexWrap::NoWrap } else { flex.wrap };
            data.lines = flex::collect(&data.items, mode, available, gap);
            data.explanation.clear();
            for line in &data.lines {
                let items = &mut data.items[line.clone()];
                let free = if natural {
                    for i in items.iter_mut() {
                        i.size = i.natural;
                        i.frozen = Some(crate::FlexFreeze::Natural);
                    }
                    0.
                } else {
                    flex::resolve(items, available - flex::gaps(items.len(), gap))
                };
                let (before, extra) =
                    crate::tracks::distribution(flex.justify, free.max(0.), items.len());
                let mut cursor = range.0 + before;
                let mut end = range.0;
                for (item, &(child, sizing)) in items.iter().zip(&flex.items[line.clone()]) {
                    let minimum = sizing.length.is_none().then_some(state.box_min[child]);
                    let slot = line_slot(self.snap, cursor, item.size, end, minimum);
                    end = slot.1;
                    slots.push(slot);
                    cursor += item.size + gap + extra;
                }
                if self.options.explain {
                    data.explanation.push(explain_line(
                        &self.tree.nodes[node].path,
                        dir,
                        line,
                        free,
                        items,
                    ));
                }
            }
        } else if !data.lines.is_empty() {
            let natural = |line: &Range<usize>| cross(flex, line.clone(), &state.box_fit);
            let total =
                data.lines.iter().map(natural).sum::<f64>() + flex::gaps(data.lines.len(), gap);
            let extra = (available - total).max(0.) / data.lines.len() as f64;
            let mut cursor = range.0;
            let mut end = cursor;
            for line in &data.lines {
                let line_size = if flex.wrap == FlexWrap::NoWrap {
                    available
                } else {
                    natural(line) + extra
                };
                let line_range = if flex.wrap == FlexWrap::NoWrap {
                    range
                } else {
                    let floor = cross(flex, line.clone(), &state.box_min);
                    line_slot(self.snap, cursor, line_size, end, Some(floor))
                };
                end = line_range.1;
                for &(child, sizing) in &flex.items[line.clone()] {
                    let align = sizing.align.unwrap_or(flex.align);
                    let min = self.placement_min(child, dir);
                    let max = box_max(self.tree, state, child, dir);
                    slots.push(if length(line_range) < min {
                        (line_range.0, line_range.0 + min)
                    } else {
                        place(line_range, min, state.box_fit[child], max, align)
                    });
                }
                cursor += line_size + gap;
            }
        }
        // Preserve the assigned line budget, but put trailing guides past
        // overflowing items so a wide first line cannot cover a guide.
        let mut end = state.content[node].1;
        for (&(child, _), slot) in flex.items.iter().zip(slots) {
            self.place_node(dir, child, slot);
            end = end.max(self.states[dir.index()].boxed[child].1);
        }
        let state = &mut self.states[dir.index()];
        state.edge[node][1] = end - state.content[node].1;
    }
}
