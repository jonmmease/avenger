//! Flex lengths are independent per line. The base survives clamping because
//! both the shrink weight and the initial free space depend on the original.
use std::ops::Range;

use crate::FlexWrap;
use crate::explain::FlexFreeze;
use crate::node::FlexSizing;

#[derive(Debug)]
pub(super) struct Item {
    pub base: f64,
    pub inner: f64,
    pub min: f64,
    pub max: f64,
    pub grow: f64,
    pub shrink: f64,
    pub size: f64,
    pub frozen: Option<FlexFreeze>,
    pub natural: f64,
    adjustment: f64,
}

impl Item {
    pub fn new(sizing: FlexSizing, hard: f64, intrinsic: f64, fit: f64, padding: f64) -> Self {
        let fixed = sizing.length.map(f64::from);
        let cap = sizing.max.map_or(f64::INFINITY, f64::from);
        let min =
            fixed.unwrap_or_else(|| sizing.min.map_or(intrinsic.min(cap), f64::from).max(hard));
        let max = fixed.unwrap_or(cap.max(min));
        // Match browser border-box sizing when the basis is smaller than
        // padding. Only a deliberately fixed slot can cut into the padding.
        let base = fixed.unwrap_or_else(|| sizing.basis.map_or(fit, f64::from).max(padding));
        let grow = f64::from(sizing.grow.unwrap_or(0.0));
        let shrink = if fixed.is_some() {
            0.0
        } else {
            f64::from(sizing.shrink.unwrap_or(1.0))
        };
        let mut natural = fit;
        if grow == 0.0 {
            natural = natural.min(base);
        }
        if shrink == 0.0 {
            natural = natural.max(base);
        }
        Self {
            base,
            inner: (base - padding).max(0.0),
            min,
            max,
            grow,
            shrink,
            natural: natural.clamp(min, max),
            size: base.clamp(min, max),
            frozen: None,
            adjustment: 0.0,
        }
    }

    pub fn minimum(&self) -> f64 {
        if self.shrink == 0.0 {
            self.size
        } else {
            self.min
        }
    }

    fn factor(&self, grow: bool) -> f64 {
        if grow { self.grow } else { self.shrink }
    }

    fn weight(&self, grow: bool) -> f64 {
        if grow {
            self.grow
        } else {
            self.shrink * self.inner
        }
    }
}

pub(super) fn gaps(count: usize, gap: f64) -> f64 {
    count.saturating_sub(1) as f64 * gap
}

/// Collect using the hypothetical sizes, before resolving the flexible lengths.
/// The first item on each line always fits by itself for this purpose.
pub(super) fn collect(items: &[Item], mode: FlexWrap, width: f64, gap: f64) -> Vec<Range<usize>> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut used = 0.0;
    for (i, item) in items.iter().enumerate() {
        if mode != FlexWrap::NoWrap && i > start && used + gap + item.size > width + 1e-4 {
            if mode == FlexWrap::OnePerLine {
                return (0..items.len()).map(|i| i..i + 1).collect();
            }
            lines.push(start..i);
            start = i;
            used = 0.0;
        }
        if i > start {
            used += gap;
        }
        used += item.size;
    }
    if start < items.len() {
        lines.push(start..items.len());
    }
    lines
}

/// CSS Flexbox section 9.7. The budget excludes gaps. Return the signed space left
/// for justification (or the amount of overflow when negative).
pub(super) fn resolve(items: &mut [Item], budget: f64) -> f64 {
    let grow = items.iter().map(|i| i.size).sum::<f64>() < budget;
    for i in items.iter_mut() {
        if i.factor(grow) == 0.0 || (grow && i.base > i.size) || (!grow && i.base < i.size) {
            i.frozen = Some(FlexFreeze::Inflexible);
        }
    }
    let free = |items: &[Item]| {
        budget
            - items
                .iter()
                .map(|i| if i.frozen.is_some() { i.size } else { i.base })
                .sum::<f64>()
    };
    let initial = free(items);
    loop {
        let mut factors = 0.0;
        let mut weights = 0.0;
        for i in items.iter().filter(|i| i.frozen.is_none()) {
            factors += i.factor(grow);
            weights += i.weight(grow);
        }
        let mut space = free(items);
        if factors == 0.0 {
            return space;
        }
        if factors < 1.0 && (initial * factors).abs() < space.abs() {
            space = initial * factors;
        }
        let mut violation = 0.0;
        for i in items.iter_mut().filter(|i| i.frozen.is_none()) {
            let share = if weights > 0.0 {
                i.weight(grow) / weights
            } else {
                0.0
            };
            let target = i.base + space * share;
            i.size = target.clamp(i.min, i.max);
            i.adjustment = i.size - target;
            violation += i.adjustment;
        }
        // Each nonzero sum has at least one term with its sign.
        for i in items.iter_mut().filter(|i| i.frozen.is_none()) {
            if violation == 0.0
                || (violation > 0.0 && i.adjustment > 0.0)
                || (violation < 0.0 && i.adjustment < 0.0)
            {
                i.frozen = Some(if i.adjustment > 0.0 {
                    FlexFreeze::Minimum
                } else if i.adjustment < 0.0 {
                    FlexFreeze::Maximum
                } else {
                    FlexFreeze::Distributed
                });
            }
        }
    }
}
