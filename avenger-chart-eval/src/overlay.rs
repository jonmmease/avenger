//! Solve each foreground in its own coordinate space. Only the base is measured
//! by the parent layout. A solved child supplies the same translation and clip to
//! its plots, guides, labels and input targets.
use crate::{
    layout::{Lowered, Measurer, SlabId},
    EvalError,
};
use avenger_chart::{
    proto::{
        self, plot::Coord, OverlayAnchor as Anchor, OverlayReference, OverlayStretch as Stretch,
    },
    resolve::Resolved,
};
use avenger_layout::{Layout, PathStep, Rect, Size, Solution, SolveOptions};
use avenger_scenegraph::marks::mark::SceneMark;
use std::collections::HashMap;

pub(crate) struct Foreground {
    base: SlabId,
    root: bool,
    plot: bool,
    anchor: Anchor,
    stretch: Stretch,
    inset: f32,
    offset: [f32; 2],
    clip: bool,
    layout: Layout<SlabId>,
}

impl Foreground {
    pub fn new(base: SlabId, root: bool, p: &proto::Anchored, layout: Layout<SlabId>) -> Self {
        let plot = p.relative_to() == OverlayReference::Plot;
        Self {
            base,
            root,
            plot,
            anchor: p.anchor(),
            stretch: p.stretch(),
            inset: p.inset,
            offset: [p.dx, p.dy],
            clip: p.clip.unwrap_or(plot),
            layout,
        }
    }

    fn options(&self, frame: Rect) -> SolveOptions {
        SolveOptions {
            width: matches!(self.stretch, Stretch::X | Stretch::Both)
                .then_some((frame.width - 2. * self.inset).max(0.)),
            height: matches!(self.stretch, Stretch::Y | Stretch::Both)
                .then_some((frame.height - 2. * self.inset).max(0.)),
            ..Default::default()
        }
    }

    fn origin(&self, frame: Rect, size: Size) -> [f32; 2] {
        use Anchor::*;
        let x = match self.anchor {
            TopLeft | Left | BottomLeft => 0.,
            TopRight | Right | BottomRight => 1.,
            _ => 0.5,
        };
        let y = match self.anchor {
            TopLeft | Top | TopRight => 0.,
            BottomLeft | Bottom | BottomRight => 1.,
            _ => 0.5,
        };
        let align = |start: f32, span: f32, length: f32, fraction: f32| {
            let inset = self.inset.min(0.5 * span);
            start + inset + fraction * (span - 2. * inset - length)
        };
        [
            align(frame.x, frame.width, size.width, x) + self.offset[0],
            align(frame.y, frame.height, size.height, y) + self.offset[1],
        ]
    }
}

struct Plane {
    solution: Solution<SlabId>,
    origin: [f32; 2],
    clip: Option<Rect>,
    foreground: bool,
}
impl Plane {
    fn translate(&self, mut r: Rect) -> Rect {
        r.x += self.origin[0];
        r.y += self.origin[1];
        r
    }
}

pub(crate) struct Placed {
    planes: Vec<Plane>,
    owners: HashMap<SlabId, usize>,
}

pub(crate) struct Region<'a> {
    pub content: Rect,
    pub path: (usize, &'a [PathStep]),
    pub id: Option<SlabId>,
}

impl Placed {
    pub fn solve(
        base: Solution<SlabId>,
        lowered: &Lowered,
        resolved: &Resolved,
        measurer: &mut Measurer,
    ) -> Result<Self, EvalError> {
        let mut placed = Self {
            planes: vec![Plane {
                solution: base,
                origin: [0., 0.],
                clip: None,
                foreground: false,
            }],
            owners: HashMap::new(),
        };
        for front in &lowered.overlays {
            let parent = &placed.planes[placed.owner(&front.base)];
            let region = parent.solution.region(&front.base).expect("solved base");
            let frame = if front.plot {
                let mut r = region.content;
                let SlabId::Plot(i) = front.base else {
                    unreachable!("validated plot base")
                };
                if let Some(Coord::Canvas(canvas)) = &resolved.tree.plots[i].plot.coord {
                    let ([dx, dy], [w, h]) = avenger_coords::CanvasProjection::new(
                        [r.width, r.height],
                        canvas.options.as_ref().and_then(|o| o.bounds()),
                    )
                    .frame();
                    r = Rect::new(r.x + dx, r.y + dy, w, h);
                }
                r
            } else if front.root {
                let size = parent.solution.size();
                Rect::new(0., 0., size.width, size.height)
            } else {
                region.outer
            };
            let frame = parent.translate(frame);
            let measured = front.layout.measure(&front.options(frame), measurer)?;
            let solution = measured.solution();
            let origin = front.origin(frame, solution.size());
            let clip = if front.clip {
                Some(parent.clip.map_or(frame, |r| r.intersection(frame)))
            } else {
                parent.clip
            };
            let index = placed.planes.len();
            placed.owners.extend(
                solution
                    .regions()
                    .filter_map(|r| r.id.map(|id| (id, index))),
            );
            placed.planes.push(Plane {
                foreground: true,
                solution: solution.clone(),
                origin,
                clip,
            });
        }
        if let Some(error) = measurer.error.take() {
            return Err(error.into());
        }
        for (index, control) in lowered.controls.iter().enumerate() {
            let id = SlabId::Control(index);
            let slot = placed.region(&id).expect("hosted control slot").content;
            let (solution, frame) = control.place(index, slot, measurer)?;
            // The control owns its margins and focus outline. Only an enclosing overlay clips it.
            let clip = placed.clip(&id);
            let owner = placed.planes.len();
            placed.owners.extend(
                solution
                    .regions()
                    .filter_map(|r| r.id.map(|id| (id, owner))),
            );
            placed.planes.push(Plane {
                solution,
                origin: [frame.x, frame.y],
                foreground: placed.foreground(&id),
                clip,
            });
        }
        Ok(placed)
    }
    fn owner(&self, id: &SlabId) -> usize {
        self.owners.get(id).copied().unwrap_or(0)
    }
    pub fn foreground(&self, id: &SlabId) -> bool {
        self.planes[self.owner(id)].foreground
    }
    pub fn clip(&self, id: &SlabId) -> Option<Rect> {
        self.planes[self.owner(id)].clip
    }
    pub fn region(&self, id: &SlabId) -> Option<Region<'_>> {
        self.lookup(id, false)
    }
    pub fn representative(&self, id: &SlabId) -> Option<Region<'_>> {
        self.lookup(id, true)
    }
    fn lookup(&self, id: &SlabId, representative: bool) -> Option<Region<'_>> {
        let owner = self.owner(id);
        let plane = &self.planes[owner];
        let region = if representative {
            plane.solution.representative(id)
        } else {
            plane.solution.region(id)
        }?;
        Some(Region {
            content: plane.translate(region.content),
            path: (owner, &region.path),
            id: region.id,
        })
    }
}

impl Placed {
    /// Renderers and the hit index both sort by global z-index. Give each
    /// successive part of the tree a disjoint range, retaining the local
    /// ordering of backgrounds, grids, marks and axes within each part.
    pub fn paint(
        &self,
        lowered: &Lowered,
        parts: Vec<(SlabId, SceneMark)>,
        marks: &mut Vec<SceneMark>,
    ) {
        if lowered.overlays.is_empty() && lowered.controls.is_empty() {
            marks.extend(parts.into_iter().map(|(_, m)| m));
            return;
        }
        // Interactive hosts draw built-in widgets in a separate scene above the
        // chart. Give them the same priority in still exports.
        let widget_order = lowered.order.values().copied().max().unwrap_or_default() + 1;
        for (id, mark) in parts {
            // Chart backgrounds use -2 and axes use +1. A range of four
            // keeps all parts of each foreground above its base.
            let order = match id {
                SlabId::Leaf(_) | SlabId::Widget(_) if !lowered.overlays.is_empty() => widget_order,
                _ => lowered.order.get(&id).copied().unwrap_or_default(),
            };
            marks.push(avenger_geometry::place_mark(
                mark,
                order as i32 * 4,
                self.clip(&id),
            ));
        }
    }
}
