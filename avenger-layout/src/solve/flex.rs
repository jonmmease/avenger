//! Integration of flex containers with the width-first measurement passes.
use super::{H, Solver, box_max, length, place};
use crate::explain::{FlexItemExplanation, FlexLineExplanation};
use crate::flex::{self, Item};
use crate::lower::FlexNode;
use crate::{Direction, FlexWrap};
use std::hash::Hash;
use std::ops::Range;

#[derive(Default)]
pub(super) struct FlexState {
    pub lines: Vec<Range<usize>>,
    pub range: (f64, f64),
    items: Vec<Item>,
    pub explanation: Vec<FlexLineExplanation>,
}

/// A line's cross size is the largest contribution on it.
fn cross(flex: &FlexNode, line: Range<usize>, sizes: &[f64]) -> f64 {
    flex.items[line]
        .iter()
        .map(|&(child, _)| sizes[child])
        .fold(0.0, f64::max)
}

impl<Id: Clone + Eq + Hash> Solver<'_, '_, Id> {
    /// A flex container reports its intrinsic need to a parent. A definite
    /// slot can still be smaller, in which case items overflow *inside* it.
    pub(super) fn flex_floor(&self, node: usize, direction: Direction) -> f64 {
        let state = &self.states[direction.index()];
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
        Item::new(sizing, hard, intrinsic, state.box_fit[child], padding)
    }

    pub(super) fn measure_flex(&mut self, node: usize, dir: Direction, flex: &FlexNode) {
        let gap = flex.gap[dir.index()];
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
            self.flex.entry(node).or_default().items = items;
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
            (extent(&state.box_min), extent(&state.box_fit))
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

    pub(super) fn allocate_flex(&mut self, node: usize, dir: Direction, flex: &FlexNode) {
        let state = &self.states[dir.index()];
        let data = self.flex.get_mut(&node).unwrap();
        let range = data.range;
        let available = length(range);
        let gap = flex.gap[dir.index()];
        let mut slots = Vec::with_capacity(flex.items.len());
        if dir == flex.direction {
            data.lines = flex::collect(&data.items, flex.wrap, available, gap);
            data.explanation.clear();
            for line in &data.lines {
                let items = &mut data.items[line.clone()];
                let free = flex::resolve(items, available - flex::gaps(items.len(), gap));
                let (before, extra) =
                    crate::tracks::distribution(flex.justify, free.max(0.), items.len());
                let mut cursor = range.0 + before;
                for item in items.iter() {
                    slots.push((cursor, cursor + item.size));
                    cursor += item.size + gap + extra;
                }
                if self.options.explain {
                    data.explanation.push(FlexLineExplanation {
                        path: self.tree.nodes[node].path.clone(),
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
                    });
                }
            }
        } else if !data.lines.is_empty() {
            let natural = |line: &Range<usize>| cross(flex, line.clone(), &state.box_fit);
            let total =
                data.lines.iter().map(natural).sum::<f64>() + flex::gaps(data.lines.len(), gap);
            let extra = (available - total).max(0.) / data.lines.len() as f64;
            let mut cursor = range.0;
            for line in &data.lines {
                let line_size = if flex.wrap == FlexWrap::NoWrap {
                    available
                } else {
                    natural(line) + extra
                };
                for &(child, sizing) in &flex.items[line.clone()] {
                    let align = sizing.align.unwrap_or(flex.align);
                    let min = state.box_min[child];
                    let max = box_max(self.tree, state, child, dir);
                    slots.push(if line_size < min {
                        (cursor, cursor + min)
                    } else {
                        place(
                            (cursor, cursor + line_size),
                            min,
                            state.box_fit[child],
                            max,
                            align,
                        )
                    });
                }
                cursor += line_size + gap;
            }
        }
        for (&(child, _), slot) in flex.items.iter().zip(slots) {
            self.place_node(dir, child, slot);
        }
    }
}
