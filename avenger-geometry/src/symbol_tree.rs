use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::{Arc, OnceLock};

use avenger_common::{
    types::{SymbolShape, WrapAdjustment},
    value::{ScalarOrArray, ScalarOrArrayValue},
};
use avenger_scenegraph::marks::{mark::MarkInstance, symbol::SceneSymbolMark};
use geo::{BoundingRect, Rotate, Scale, Translate};
use geo_types::{Geometry, Point};
use lyon_path::math::{Angle, Transform, Vector};
use rstar::{RTree, RTreeObject, AABB};

use crate::lyon_utils::IntoGeoType;
use crate::marks::has_curves;
use crate::rtree::GeometryInstance;

/// Minimum symbol count before building a separate transform-aware cached sub-tree.
const MIN_CACHED_SYMBOLS: usize = 100;

/// Compact node storing an unadjusted symbol center and its index within a `CachedSymbolTree`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SymbolCenterNode {
    pub(crate) local_index: u32,
    pub(crate) point: [f32; 2],
}

impl RTreeObject for SymbolCenterNode {
    type Envelope = AABB<[f32; 2]>;

    fn envelope(&self) -> Self::Envelope {
        AABB::from_point(self.point)
    }
}

/// Returns `(scale, offset)` when `mark` is eligible for a cached, transform-aware symbol tree.
pub(crate) fn symbol_tree_eligible(mark: &SceneSymbolMark) -> Option<([f32; 2], [f32; 2])> {
    if (mark.len as usize) < MIN_CACHED_SYMBOLS {
        return None;
    }
    let sx = mark.x_adjustment.map_or(1.0, |a| a.scale);
    let sy = mark.y_adjustment.map_or(1.0, |a| a.scale);
    let ox = mark.x_adjustment.map_or(0.0, |a| a.offset);
    let oy = mark.y_adjustment.map_or(0.0, |a| a.offset);
    if !sx.is_finite()
        || !sy.is_finite()
        || sx == 0.0
        || sy == 0.0
        || !ox.is_finite()
        || !oy.is_finite()
    {
        return None;
    }
    if let Some(wrap) = mark.x_wrap {
        if !(wrap.period > 0.0 && wrap.period.is_finite() && wrap.center.is_finite()) {
            return None;
        }
    }
    Some(([sx, sy], [ox, oy]))
}

/// Hash of the immutable, unadjusted geometry of a `SceneSymbolMark`.
/// Excludes `name`, `mark_path`, `origin`, `clip`, adjustments, and paint fields.
pub(crate) fn symbol_tree_cache_key(mark: &SceneSymbolMark) -> u64 {
    let mut hasher = DefaultHasher::new();
    "symbol-tree".hash(&mut hasher);
    mark.len.hash(&mut hasher);
    mark.shapes.hash(&mut hasher);
    mark.stroke_width.hash(&mut hasher);
    mark.shape_index.hash(&mut hasher);
    mark.x.hash(&mut hasher);
    mark.y.hash(&mut hasher);
    mark.size.hash(&mut hasher);
    mark.angle.hash(&mut hasher);
    mark.indices.hash(&mut hasher);
    hasher.finish()
}

fn value_at<T: Sync + Clone>(arr: &ScalarOrArray<T>, raw_index: usize) -> &T {
    match arr.value() {
        ScalarOrArrayValue::Scalar(value) => value,
        ScalarOrArrayValue::Array(values) => &values[raw_index],
    }
}

/// Immutable base R-tree and compact column storage for an instanced symbol mark.
#[derive(Debug)]
pub(crate) struct CachedSymbolTree {
    pub(crate) rtree: RTree<SymbolCenterNode>,
    x: ScalarOrArray<f32>,
    y: ScalarOrArray<f32>,
    size: ScalarOrArray<f32>,
    angle: ScalarOrArray<f32>,
    shape_index: ScalarOrArray<usize>,
    stroke_width: ScalarOrArray<f32>,
    indices: Option<Arc<Vec<usize>>>,
    shapes: Vec<SymbolShape>,
    unit_polygons: Vec<Option<Geometry<f32>>>,
    pub(crate) len: usize,
    pub(crate) max_half_ext: [f32; 2],
    index_lookup: OnceLock<HashMap<usize, usize>>,
}

impl CachedSymbolTree {
    pub(crate) fn new(mark: &SceneSymbolMark) -> Self {
        let len = mark.len as usize;
        let unit_polygons: Vec<Option<Geometry<f32>>> = mark
            .shapes
            .iter()
            .map(|shape| match shape {
                SymbolShape::Path(path) if !has_curves(path) => Some(path.as_geo_type(0.1, true)),
                _ => None,
            })
            .collect();
        let unit_abs_ext: Vec<Option<[f32; 2]>> = unit_polygons
            .iter()
            .map(|poly| {
                poly.as_ref().and_then(|geom| {
                    let bbox = geom.bounding_rect()?;
                    Some([
                        bbox.min().x.abs().max(bbox.max().x.abs()),
                        bbox.min().y.abs().max(bbox.max().y.abs()),
                    ])
                })
            })
            .collect();

        let mut nodes = Vec::with_capacity(len);
        let mut max_hx: f32 = 0.0;
        let mut max_hy: f32 = 0.0;
        let indices = mark.indices.as_ref();

        for local_index in 0..len {
            let raw_index = indices.map_or(local_index, |idx| idx[local_index]);
            let x = *value_at(&mark.x, raw_index);
            let y = *value_at(&mark.y, raw_index);
            if x.is_finite() && y.is_finite() {
                nodes.push(SymbolCenterNode {
                    local_index: local_index as u32,
                    point: [x, y],
                });
            }

            let size = (*value_at(&mark.size, raw_index)).max(0.0);
            let scale = size.sqrt();
            let angle = *value_at(&mark.angle, raw_index);
            let shape_idx = *value_at(&mark.shape_index, raw_index);
            let half_sw = (*value_at(&mark.stroke_width, raw_index)).max(0.0) * 0.5;

            let (hx, hy) = match (&mark.shapes[shape_idx], unit_abs_ext[shape_idx]) {
                (SymbolShape::Circle, _) => {
                    let r = scale * 0.5 + half_sw;
                    (r, r)
                }
                (SymbolShape::Path(_), Some([ux, uy])) => {
                    let rad = angle.to_radians();
                    let (sin, cos) = (rad.sin().abs(), rad.cos().abs());
                    (
                        scale * (ux * cos + uy * sin) + half_sw,
                        scale * (ux * sin + uy * cos) + half_sw,
                    )
                }
                (SymbolShape::Path(path), None) => {
                    let transform = Transform::scale(scale, scale).then_rotate(Angle::degrees(angle));
                    let geom = path.clone().transformed(&transform).as_geo_type(0.1, true);
                    if let Some(bbox) = geom.bounding_rect() {
                        (
                            bbox.min().x.abs().max(bbox.max().x.abs()) + half_sw,
                            bbox.min().y.abs().max(bbox.max().y.abs()) + half_sw,
                        )
                    } else {
                        (half_sw, half_sw)
                    }
                }
            };
            if hx.is_finite() {
                max_hx = max_hx.max(hx);
            }
            if hy.is_finite() {
                max_hy = max_hy.max(hy);
            }
        }

        Self {
            rtree: RTree::bulk_load(nodes),
            x: mark.x.clone(),
            y: mark.y.clone(),
            size: mark.size.clone(),
            angle: mark.angle.clone(),
            shape_index: mark.shape_index.clone(),
            stroke_width: mark.stroke_width.clone(),
            indices: mark.indices.clone(),
            shapes: mark.shapes.clone(),
            unit_polygons,
            len,
            max_half_ext: [max_hx, max_hy],
            index_lookup: OnceLock::new(),
        }
    }

    pub(crate) fn instance_index_at(&self, local_index: usize) -> usize {
        self.indices
            .as_ref()
            .map_or(local_index, |idx| idx[local_index])
    }

    pub(crate) fn local_index_for(&self, instance_index: usize) -> Option<usize> {
        match &self.indices {
            None => (instance_index < self.len).then_some(instance_index),
            Some(indices) => self
                .index_lookup
                .get_or_init(|| {
                    indices
                        .iter()
                        .enumerate()
                        .map(|(local, &inst)| (inst, local))
                        .collect()
                })
                .get(&instance_index)
                .copied(),
        }
    }
}

/// Lightweight per-scene wrapper mapping a cached base symbol tree into screen coordinates.
#[derive(Debug, Clone)]
pub(crate) struct AdjustedSymbolLayer {
    pub(crate) base: Arc<CachedSymbolTree>,
    pub(crate) name: String,
    pub(crate) mark_path: Vec<usize>,
    pub(crate) draw_index_start: usize,
    pub(crate) scale: [f32; 2],
    pub(crate) translate: [f32; 2],
    /// Optional periodic X wrap in screen space (`center` already includes `item.origin[0]`).
    pub(crate) x_wrap: Option<WrapAdjustment>,
}

impl AdjustedSymbolLayer {
    pub(crate) fn screen_point(&self, base_pt: [f32; 2]) -> [f32; 2] {
        let mut sx = base_pt[0] * self.scale[0] + self.translate[0];
        if let Some(wrap) = self.x_wrap {
            sx = wrap.apply(sx);
        }
        [sx, base_pt[1] * self.scale[1] + self.translate[1]]
    }

    /// Map a base-space AABB to a conservative screen-space AABB expanded by `max_half_ext`.
    pub(crate) fn screen_envelope_from_base(&self, base_aabb: &AABB<[f32; 2]>) -> AABB<[f32; 2]> {
        let [lo_x, lo_y] = base_aabb.lower();
        let [hi_x, hi_y] = base_aabb.upper();
        let [sx, sy] = self.scale;
        let [tx, ty] = self.translate;
        let [hx, hy] = self.base.max_half_ext;
        let (x0, x1) = (lo_x * sx + tx, hi_x * sx + tx);
        let (y0, y1) = (lo_y * sy + ty, hi_y * sy + ty);
        let (min_x, max_x) = match self.x_wrap {
            None => (x0.min(x1), x0.max(x1)),
            Some(wrap) => {
                let (ux0, ux1) = (x0.min(x1), x0.max(x1));
                let full_lo = wrap.center - 0.5 * wrap.period;
                let full_hi = wrap.center + 0.5 * wrap.period;
                if ux1 - ux0 >= wrap.period {
                    (full_lo, full_hi)
                } else {
                    let wx0 = wrap.apply(ux0);
                    let wx1 = wrap.apply(ux1);
                    if wx0 <= wx1 {
                        (wx0, wx1)
                    } else {
                        // The box straddles the wrap cut; bound conservatively to the full period.
                        (full_lo, full_hi)
                    }
                }
            }
        };
        let (min_y, max_y) = (y0.min(y1), y0.max(y1));
        AABB::from_corners([min_x - hx, min_y - hy], [max_x + hx, max_y + hy])
    }

    /// Map a screen-space query AABB into one or more conservative base-space center AABBs.
    ///
    /// Returns a single AABB when `x_wrap` is `None`, or up to two clipped periodic AABBs when
    /// a wrapped query straddles the base antimeridian cut.
    pub(crate) fn base_envelopes_from_screen(
        &self,
        screen_aabb: &AABB<[f32; 2]>,
    ) -> Vec<AABB<[f32; 2]>> {
        let [lo_x, lo_y] = screen_aabb.lower();
        let [hi_x, hi_y] = screen_aabb.upper();
        let [sx, sy] = self.scale;
        let [tx, ty] = self.translate;
        let [hx, hy] = self.base.max_half_ext;
        let (sx0, sx1) = (lo_x - hx, hi_x + hx);
        let (sy0, sy1) = (lo_y - hy, hi_y + hy);
        let (by0, by1) = ((sy0 - ty) / sy, (sy1 - ty) / sy);
        let (min_y, max_y) = (by0.min(by1), by0.max(by1));
        let pad_y = 1e-4 + (max_y.abs().max(min_y.abs())) * 1e-5;
        let (by_lo, by_hi) = (min_y - pad_y, max_y + pad_y);

        let (bx0, bx1) = ((sx0 - tx) / sx, (sx1 - tx) / sx);
        let (min_x, max_x) = (bx0.min(bx1), bx0.max(bx1));
        // Small pad guards against f32 rounding on inverse scale/translate.
        let pad_x = 1e-4 + (max_x.abs().max(min_x.abs())) * 1e-5;
        let (bx_lo, bx_hi) = (min_x - pad_x, max_x + pad_x);

        let Some(wrap) = self.x_wrap else {
            return vec![AABB::from_corners([bx_lo, by_lo], [bx_hi, by_hi])];
        };
        if self.base.rtree.size() == 0 {
            return Vec::new();
        }
        let root_env = self.base.rtree.root().envelope();
        let (rmin, rmax) = (root_env.lower()[0], root_env.upper()[0]);
        if (sx1 - sx0) >= wrap.period {
            return vec![AABB::from_corners([rmin, by_lo], [rmax, by_hi])];
        }
        let base_period = wrap.period / sx.abs();
        let k_start = ((rmin - bx_hi) / base_period).floor() as i32;
        let k_end = ((rmax - bx_lo) / base_period).ceil() as i32;
        let mut out = Vec::with_capacity(2);
        for k in k_start..=k_end {
            let shift = k as f32 * base_period;
            let c_lo = (bx_lo + shift).max(rmin);
            let c_hi = (bx_hi + shift).min(rmax);
            if c_lo <= c_hi {
                out.push(AABB::from_corners([c_lo, by_lo], [c_hi, by_hi]));
            }
        }
        out
    }

    pub(crate) fn screen_envelope(&self) -> Option<AABB<[f32; 2]>> {
        if self.base.rtree.size() == 0 {
            return None;
        }
        Some(self.screen_envelope_from_base(&self.base.rtree.root().envelope()))
    }

    pub(crate) fn mark_instance(&self, local_index: usize) -> MarkInstance {
        MarkInstance {
            name: self.name.clone(),
            mark_path: self.mark_path.clone(),
            instance_index: Some(self.base.instance_index_at(local_index)),
        }
    }

    pub(crate) fn materialize(&self, local_index: usize) -> GeometryInstance {
        let base = &self.base;
        let raw_index = base.instance_index_at(local_index);
        let x_base = *value_at(&base.x, raw_index);
        let y_base = *value_at(&base.y, raw_index);
        let center = self.screen_point([x_base, y_base]);
        let size = *value_at(&base.size, raw_index);
        let angle = *value_at(&base.angle, raw_index);
        let shape_idx = *value_at(&base.shape_index, raw_index);
        let stroke_width = *value_at(&base.stroke_width, raw_index);
        let half_stroke_width = stroke_width / 2.0;
        let scale = size.sqrt();

        let (geometry, radius) = match (&base.shapes[shape_idx], &base.unit_polygons[shape_idx]) {
            (SymbolShape::Circle, _) => (
                Geometry::Point(Point::new(center[0], center[1])),
                scale / 2.0,
            ),
            (SymbolShape::Path(_), Some(unit)) => (
                unit.scale_around_point(scale, scale, Point::new(0.0, 0.0))
                    .rotate_around_point(angle, Point::new(0.0, 0.0))
                    .translate(center[0], center[1]),
                0.0,
            ),
            (SymbolShape::Path(path), None) => {
                let transform = Transform::scale(scale, scale)
                    .then_rotate(Angle::degrees(angle))
                    .then_translate(Vector::new(center[0], center[1]));
                (
                    path.clone().transformed(&transform).as_geo_type(0.1, true),
                    0.0,
                )
            }
        };

        GeometryInstance {
            mark_instance: MarkInstance {
                name: self.name.clone(),
                mark_path: self.mark_path.clone(),
                instance_index: Some(raw_index),
            },
            geometry,
            radius,
            margin: half_stroke_width,
        }
    }

    pub(crate) fn instance_by_index(&self, instance_index: Option<usize>) -> Option<GeometryInstance> {
        let local = self.base.local_index_for(instance_index?)?;
        Some(self.materialize(local))
    }
}
