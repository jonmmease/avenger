use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use avenger_scenegraph::{
    marks::{group::Clip, mark::MarkInstance, mark::SceneMark},
    render::order::{SceneDisplayList, SceneDisplayMark},
    scene_graph::SceneGraph,
};
use avenger_typst_label::LabelEngine;
use geo::BoundingRect;
use geo_svg::{Color, CombineToSVG};
use geo_types::Geometry;
use rstar::{Envelope, RTree, RTreeObject, AABB};

use crate::data::{instance_count, Datum, SceneData, SceneDataError};
use crate::symbol_tree::{
    symbol_tree_cache_key, symbol_tree_eligible, AdjustedSymbolLayer, CachedSymbolTree,
};
use crate::{marks::TextGeometryUtils, shape::ClipArea};

/// One mark instance's hit geometry: every point within its reach of `geometry`.
#[derive(Debug, Clone)]
pub struct GeometryInstance {
    pub mark_instance: MarkInstance,
    /// The instance's shape in scene coordinates. A circle symbol's shape is its center point.
    pub geometry: Geometry<f32>,
    /// How far the fill extends beyond `geometry`: a circle symbol's radius, and 0 otherwise.
    pub radius: f32,
    /// How far the drawn instance extends beyond its fill: half its stroke width, or a text
    /// label's hit margin.
    pub margin: f32,
}

impl GeometryInstance {
    /// How far the drawn instance reaches beyond `geometry`: its radius and its margin, where
    /// neither is negative.
    pub fn reach(&self) -> f32 {
        self.radius.max(0.0) + self.margin.max(0.0)
    }

    /// The box around the geometry, grown by the instance's reach.
    pub fn envelope(&self) -> AABB<[f32; 2]> {
        let reach = self.reach();
        if let Some(bbox) = self.geometry.bounding_rect() {
            AABB::from_corners(
                [bbox.min().x - reach, bbox.min().y - reach],
                [bbox.max().x + reach, bbox.max().y + reach],
            )
        } else {
            // An empty geometry has no box, and its shape is empty, so no query finds it.
            AABB::from_corners([0.0, 0.0], [0.0, 0.0])
        }
    }
}

/// An instance's place in the tree: its global draw order index, its position in
/// `SceneGraphRTree::instances`, and its envelope, found once since the tree asks for it
/// throughout every build and search.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Node {
    /// Where the instance draws among all instances in the tree, bottom first. No two share one.
    pub(crate) draw_index: usize,
    /// Position of the instance inside `SceneGraphRTree::instances`.
    pub(crate) instance_idx: usize,
    pub(crate) envelope: AABB<[f32; 2]>,
}

impl RTreeObject for Node {
    type Envelope = AABB<[f32; 2]>;

    fn envelope(&self) -> Self::Envelope {
        self.envelope
    }
}

/// Instances' positions in `SceneGraphRTree::instances`, by mark path and then instance index.
type Identities = HashMap<Vec<usize>, HashMap<Option<usize>, usize>>;

#[derive(Debug, Clone)]
pub struct SceneGraphRTree {
    /// The R-tree of non-cached instances, relative to the scene graph origin.
    pub(crate) rtree: RTree<Node>,
    /// Non-cached instances, in draw order, bottom first.
    pub(crate) instances: Vec<GeometryInstance>,
    /// Global draw index of each entry in `instances`.
    pub(crate) instance_draw_indices: Vec<usize>,
    /// Cached, transform-aware symbol layers, in ascending `draw_index_start` order.
    pub(crate) adjusted_symbols: Vec<AdjustedSymbolLayer>,
    /// Next global draw index for future `insert()` calls.
    next_draw_index: usize,
    /// The envelope of the scene graph, relative to the scene graph origin.
    pub(crate) envelope: AABB<[f32; 2]>,
    /// Absolute origin of each group.
    group_origins: HashMap<Vec<usize>, [f32; 2]>,
    /// Names of each named group.
    group_names: HashMap<String, Vec<usize>>,
    /// The clip, in scene coordinates, of each clipped mark, by mark path.
    pub(crate) clips: HashMap<Vec<usize>, Clip>,
    /// Each clip with its path's area resolved, for queries, by mark path.
    pub(crate) clip_areas: HashMap<Vec<usize>, ClipArea>,
    /// Each regular instance's index in `instances` by its identity.
    identities: Identities,
    /// Each adjusted symbol layer's index in `adjusted_symbols` by its mark path.
    symbol_paths: HashMap<Vec<usize>, usize>,
    /// The rows behind the marks' instances, from the build that made the tree.
    data: SceneData,
    /// Whether the tree's scene has drawn a newer graph since the tree was made.
    stale: bool,
}

impl SceneGraphRTree {
    #[cfg(test)]
    fn new(
        geometries: Vec<GeometryInstance>,
        group_origins: HashMap<Vec<usize>, [f32; 2]>,
        group_names: HashMap<String, Vec<usize>>,
    ) -> Self {
        let len = geometries.len();
        let instance_draw_indices: Vec<usize> = (0..len).collect();
        let nodes: Vec<Node> = geometries
            .iter()
            .enumerate()
            .map(|(idx, instance)| Node {
                draw_index: idx,
                instance_idx: idx,
                envelope: instance.envelope(),
            })
            .collect();
        let envelope = nodes
            .iter()
            .map(|node| node.envelope)
            .reduce(|a, b| a.merged(&b))
            .unwrap_or_else(|| AABB::from_corners([0.0, 0.0], [0.0, 0.0]));
        let mut identities = HashMap::new();
        for (idx, instance) in geometries.iter().enumerate() {
            identify(&mut identities, instance, idx);
        }
        Self {
            rtree: RTree::bulk_load(nodes),
            instances: geometries,
            instance_draw_indices,
            adjusted_symbols: Vec::new(),
            next_draw_index: len,
            envelope,
            group_origins,
            group_names,
            clips: HashMap::new(),
            clip_areas: HashMap::new(),
            identities,
            symbol_paths: HashMap::new(),
            data: SceneData::new(),
            stale: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn symbol_tree_ptr(&self, mark_path: &[usize]) -> Option<*const CachedSymbolTree> {
        let &layer_idx = self.symbol_paths.get(mark_path)?;
        Some(Arc::as_ptr(&self.adjusted_symbols[layer_idx].base))
    }

    /// Mark the tree stale, as an app does when its scene draws a newer graph and keeps the tree,
    /// such as during a pan. A tree stays stale until its scene builds a new tree.
    pub fn mark_stale(&mut self) {
        self.stale = true;
    }

    /// Whether the tree matches its scene's latest graph, so that its hits are what the scene
    /// shows.
    pub fn is_current(&self) -> bool {
        !self.stale
    }

    pub fn from_scene_graph(
        scene_graph: &SceneGraph,
        text_engine: &LabelEngine,
    ) -> SceneGraphRTree {
        Self::from_scene_graph_reusing(scene_graph, text_engine, None)
    }

    /// Build a tree for `scene_graph`, reusing cached base symbol trees from `previous`.
    pub fn from_scene_graph_reusing(
        scene_graph: &SceneGraph,
        text_engine: &LabelEngine,
        previous: Option<&SceneGraphRTree>,
    ) -> SceneGraphRTree {
        let display_list = SceneDisplayList::from_scene_graph(scene_graph);
        Self::from_display_list(scene_graph, &display_list, text_engine, previous)
    }

    /// The tree of `scene_graph`'s interactive instances, each paired with its row in `data`,
    /// the rows that the scene's build made. Rows for a name that no mark in the scene has pair
    /// with nothing, since a scene can leave a mark out. Fails when several marks share a name
    /// that has rows, or when a mark's rows don't number its instances.
    pub fn from_scene_graph_with_data(
        scene_graph: &SceneGraph,
        data: &SceneData,
        text_engine: &LabelEngine,
    ) -> Result<SceneGraphRTree, SceneDataError> {
        Self::from_scene_graph_with_data_reusing(scene_graph, data, text_engine, None)
    }

    /// Build a tree with rows from `data`, reusing cached base symbol trees from `previous`.
    pub fn from_scene_graph_with_data_reusing(
        scene_graph: &SceneGraph,
        data: &SceneData,
        text_engine: &LabelEngine,
        previous: Option<&SceneGraphRTree>,
    ) -> Result<SceneGraphRTree, SceneDataError> {
        let display_list = SceneDisplayList::from_scene_graph(scene_graph);
        for (name, rows) in data.iter() {
            let mut marks = (display_list.items.iter()).filter_map(|item| match &item.mark {
                SceneDisplayMark::Borrowed(mark) if mark.mark_name() == name => Some(mark),
                _ => None,
            });
            let Some(mark) = marks.next() else {
                continue;
            };
            if marks.next().is_some() {
                return Err(SceneDataError::SharedName(name.to_string()));
            }
            let instances = instance_count(mark);
            if rows.num_rows() != instances {
                return Err(SceneDataError::RowCount {
                    mark: name.to_string(),
                    instances,
                    rows: rows.num_rows(),
                });
            }
        }
        let mut tree = Self::from_display_list(scene_graph, &display_list, text_engine, previous);
        tree.data = data.clone();
        Ok(tree)
    }

    /// The rows behind the tree's instances, by mark name.
    pub fn data(&self) -> &SceneData {
        &self.data
    }

    /// The row of `mark`'s instance, or `None` for an instance without an index, of a mark
    /// without rows, or past its mark's rows.
    pub fn datum(&self, mark: &MarkInstance) -> Option<Datum> {
        let rows = self.data.rows(&mark.name)?;
        let row = mark.instance_index?;
        (row < rows.num_rows()).then(|| Datum {
            rows: rows.clone(),
            row,
        })
    }

    fn from_display_list(
        scene_graph: &SceneGraph,
        display_list: &SceneDisplayList<'_>,
        text_engine: &LabelEngine,
        previous: Option<&SceneGraphRTree>,
    ) -> Self {
        let mut instances: Vec<GeometryInstance> = Vec::new();
        let mut instance_draw_indices: Vec<usize> = Vec::new();
        let mut nodes: Vec<Node> = Vec::new();
        let mut adjusted_symbols: Vec<AdjustedSymbolLayer> = Vec::new();
        let mut symbol_paths: HashMap<Vec<usize>, usize> = HashMap::new();
        let mut next_draw_index = 0usize;

        // Build geometry in the same global bottom-to-top order used by the renderer.
        for item in display_list.ordered_items() {
            let SceneDisplayMark::Borrowed(mark) = &item.mark else {
                continue;
            };
            if !item.interactive {
                continue;
            }
            if let SceneMark::Symbol(sym) = mark {
                if let Some((scale, offset)) = symbol_tree_eligible(sym) {
                    let key = symbol_tree_cache_key(sym);
                    let base = adjusted_symbols
                        .iter()
                        .find(|layer| layer.cache_key == key)
                        .or_else(|| {
                            previous.and_then(|prev| {
                                prev.adjusted_symbols
                                    .iter()
                                    .find(|layer| layer.cache_key == key)
                            })
                        })
                        .map(|layer| layer.base.clone())
                        .unwrap_or_else(|| Arc::new(CachedSymbolTree::new(sym)));
                    let layer_idx = adjusted_symbols.len();
                    let layer_len = base.len;
                    symbol_paths.insert(item.mark_path.clone(), layer_idx);
                    adjusted_symbols.push(AdjustedSymbolLayer {
                        cache_key: key,
                        base,
                        name: sym.name.clone(),
                        mark_path: item.mark_path.clone(),
                        draw_index_start: next_draw_index,
                        scale,
                        translate: [offset[0] + item.origin[0], offset[1] + item.origin[1]],
                        x_wrap: sym.x_wrap.map(|w| avenger_common::types::WrapAdjustment {
                            center: w.center + item.origin[0],
                            period: w.period,
                        }),
                    });
                    next_draw_index += layer_len;
                    continue;
                }
            }
            for geometry in mark.geometry_iter(item.mark_path.clone(), item.origin, text_engine) {
                let instance_idx = instances.len();
                let draw_index = next_draw_index;
                next_draw_index += 1;
                nodes.push(Node {
                    draw_index,
                    instance_idx,
                    envelope: geometry.envelope(),
                });
                instance_draw_indices.push(draw_index);
                instances.push(geometry);
            }
        }

        let mut envelope = nodes
            .iter()
            .map(|node| node.envelope)
            .reduce(|a, b| a.merged(&b));
        for layer in &adjusted_symbols {
            if let Some(layer_env) = layer.screen_envelope() {
                envelope = Some(match envelope {
                    Some(cur) => cur.merged(&layer_env),
                    None => layer_env,
                });
            }
        }
        let envelope = envelope.unwrap_or_else(|| AABB::from_corners([0.0, 0.0], [0.0, 0.0]));

        let mut identities = HashMap::new();
        for (idx, instance) in instances.iter().enumerate() {
            identify(&mut identities, instance, idx);
        }

        let clips: HashMap<Vec<usize>, Clip> = display_list
            .items
            .iter()
            .filter(|item| !matches!(item.clip, Clip::None))
            .map(|item| (item.mark_path.clone(), item.clip.clone()))
            .collect();
        let clip_areas = clips
            .iter()
            .map(|(path, clip)| (path.clone(), ClipArea::new(clip)))
            .collect();

        Self {
            rtree: RTree::bulk_load(nodes),
            instances,
            instance_draw_indices,
            adjusted_symbols,
            next_draw_index,
            envelope,
            group_origins: scene_graph.group_origins(),
            group_names: scene_graph.group_names(),
            clips,
            clip_areas,
            identities,
            symbol_paths,
            data: SceneData::new(),
            stale: false,
        }
    }

    /// Returns the envelope of the entire tree
    pub fn envelope(&self) -> &AABB<[f32; 2]> {
        &self.envelope
    }

    /// Returns the absolute origin of a group
    pub fn group_origin(&self, path: &[usize]) -> Option<[f32; 2]> {
        self.group_origins.get(path).cloned()
    }

    /// Returns the absolute origin of a named group
    pub fn named_group_origin(&self, name: &str) -> Option<[f32; 2]> {
        self.group_names
            .get(name)
            .and_then(|path| self.group_origins.get(path))
            .cloned()
    }

    /// Returns the number of objects in the r-tree
    pub fn size(&self) -> usize {
        self.instances.len()
            + self
                .adjusted_symbols
                .iter()
                .map(|layer| layer.base.len)
                .sum::<usize>()
    }

    /// The tree's instances, in draw order, bottom first.
    pub fn iter(&self) -> impl Iterator<Item = Cow<'_, GeometryInstance>> + '_ {
        TreeIter {
            tree: self,
            regular_pos: 0,
            layer_idx: 0,
            local_idx: 0,
        }
    }

    /// The clip of the mark at `mark_path`, with its path's area resolved.
    pub(crate) fn clip_area(&self, mark_path: &[usize]) -> &ClipArea {
        static NONE: ClipArea = ClipArea::None;
        self.clip_areas.get(mark_path).unwrap_or(&NONE)
    }

    /// The tree's instance with `mark`'s mark path and instance index, or `None` when the tree
    /// holds no such instance.
    pub fn instance(&self, mark: &MarkInstance) -> Option<Cow<'_, GeometryInstance>> {
        if let Some(instance_idx) = self
            .identities
            .get(mark.mark_path.as_slice())
            .and_then(|by_index| by_index.get(&mark.instance_index))
        {
            return self.instances.get(*instance_idx).map(Cow::Borrowed);
        }
        let &layer_idx = self.symbol_paths.get(mark.mark_path.as_slice())?;
        self.adjusted_symbols[layer_idx]
            .instance_by_index(mark.instance_index)
            .map(Cow::Owned)
    }

    /// Insert a new geometry instance into the tree, above the instances it holds
    pub fn insert(&mut self, geometry: GeometryInstance) {
        let draw_index = self.next_draw_index;
        self.next_draw_index += 1;
        let instance_idx = self.instances.len();
        let node = Node {
            draw_index,
            instance_idx,
            envelope: geometry.envelope(),
        };
        self.envelope = self.envelope.merged(&node.envelope);
        identify(&mut self.identities, &geometry, instance_idx);
        self.instance_draw_indices.push(draw_index);
        self.instances.push(geometry);
        self.rtree.insert(node);
    }

    /// Insert multiple geometry instances into an existing tree
    pub fn insert_all(&mut self, geometries: Vec<GeometryInstance>) {
        for geometry in geometries {
            self.insert(geometry);
        }
    }

    pub fn to_svg(&self) -> String {
        self.iter()
            .map(|g| g.geometry.clone())
            .collect::<Vec<_>>()
            .combine_to_svg()
            .unwrap()
            .with_stroke_color(Color::Named("crimson"))
            .with_stroke_opacity(0.5)
            .with_stroke_width(0.5)
            .with_fill_color(Color::Named("blue"))
            .with_fill_opacity(0.2)
            .to_string()
    }
}

struct TreeIter<'a> {
    tree: &'a SceneGraphRTree,
    regular_pos: usize,
    layer_idx: usize,
    local_idx: usize,
}

impl<'a> Iterator for TreeIter<'a> {
    type Item = Cow<'a, GeometryInstance>;

    fn next(&mut self) -> Option<Self::Item> {
        let next_reg = self
            .tree
            .instance_draw_indices
            .get(self.regular_pos)
            .copied();
        let next_sym = self
            .tree
            .adjusted_symbols
            .get(self.layer_idx)
            .map(|layer| layer.draw_index_start + self.local_idx);
        match (next_reg, next_sym) {
            (Some(r), Some(s)) if r <= s => {
                let pos = self.regular_pos;
                self.regular_pos += 1;
                Some(Cow::Borrowed(&self.tree.instances[pos]))
            }
            (Some(_), Some(_)) | (None, Some(_)) => {
                let layer_idx = self.layer_idx;
                let local_idx = self.local_idx;
                self.local_idx += 1;
                if self.local_idx >= self.tree.adjusted_symbols[layer_idx].base.len {
                    self.layer_idx += 1;
                    self.local_idx = 0;
                }
                Some(Cow::Owned(
                    self.tree.adjusted_symbols[layer_idx].materialize(local_idx),
                ))
            }
            (Some(_), None) => {
                let pos = self.regular_pos;
                self.regular_pos += 1;
                Some(Cow::Borrowed(&self.tree.instances[pos]))
            }
            (None, None) => None,
        }
    }
}

/// Record `instance`'s index in `SceneGraphRTree::instances`, by its mark path and instance index.
/// A later instance with the same identity replaces it.
fn identify(identities: &mut Identities, instance: &GeometryInstance, instance_idx: usize) {
    let mark = &instance.mark_instance;
    (identities.entry(mark.mark_path.clone()).or_default())
        .insert(mark.instance_index, instance_idx);
}

pub trait EnvelopeUtils {
    fn height(&self) -> f32;
    fn width(&self) -> f32;
}

impl EnvelopeUtils for AABB<[f32; 2]> {
    fn height(&self) -> f32 {
        self.upper()[1] - self.lower()[1]
    }

    fn width(&self) -> f32 {
        self.upper()[0] - self.lower()[0]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::{Extent, Nearest, Query, QueryShape, Relation};
    use avenger_common::types::FillRule;
    use avenger_scenegraph::{
        marks::{group::SceneGroup, mark::SceneMark, rect::SceneRectMark},
        scene_graph::SceneGraph,
    };
    use avenger_typst_label::bundled_label_engine;
    use geo_types::{Point, Rect};

    fn point_instance(
        mark_path: Vec<usize>,
        instance_index: usize,
        x: f32,
        y: f32,
    ) -> GeometryInstance {
        GeometryInstance {
            mark_instance: MarkInstance {
                name: "points".to_string(),
                mark_path,
                instance_index: Some(instance_index),
            },
            geometry: Geometry::Point(Point::new(x, y)),
            radius: 0.0,
            margin: 0.0,
        }
    }

    fn rect_instance(
        mark_path: Vec<usize>,
        instance_index: usize,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
    ) -> GeometryInstance {
        GeometryInstance {
            mark_instance: MarkInstance {
                name: "rects".to_string(),
                mark_path,
                instance_index: Some(instance_index),
            },
            geometry: Geometry::Rect(Rect::new(
                geo_types::Coord { x: x0, y: y0 },
                geo_types::Coord { x: x1, y: y1 },
            )),
            radius: 0.0,
            margin: 0.0,
        }
    }

    fn test_tree(geometries: Vec<GeometryInstance>) -> SceneGraphRTree {
        SceneGraphRTree::new(geometries, HashMap::new(), HashMap::new())
    }

    /// The mark instance of the topmost instance that `point` hits.
    fn pick(tree: &SceneGraphRTree, point: [f32; 2]) -> Option<MarkInstance> {
        let query = Query::new(QueryShape::Point(point), Relation::Intersects);
        (tree.query(&query).first()).map(|instance| instance.mark_instance.clone())
    }

    /// The instance indices of the instances that `query` finds, in its order.
    fn indices(tree: &SceneGraphRTree, query: &Query) -> Vec<Option<usize>> {
        (tree.query(query).iter())
            .map(|instance| instance.mark_instance.instance_index)
            .collect()
    }

    fn hit_rect(name: &str, zindex: Option<i32>) -> SceneMark {
        SceneRectMark {
            name: name.to_string(),
            x: 0.0.into(),
            y: 0.0.into(),
            width: Some(20.0.into()),
            height: Some(20.0.into()),
            zindex,
            ..Default::default()
        }
        .into()
    }

    fn hit_scene(marks: Vec<SceneMark>) -> SceneGraph {
        SceneGraph {
            marks,
            width: 20.0,
            height: 20.0,
            origin: [0.0, 0.0],
        }
    }

    #[test]
    fn noninteractive_marks_are_excluded_from_scene_graph_rtree_but_not_bounds() {
        let rect = SceneRectMark {
            interactive: Some(false),
            x: 10.0.into(),
            y: 20.0.into(),
            width: Some(30.0.into()),
            height: Some(40.0.into()),
            ..Default::default()
        };
        let scene_mark = SceneMark::Rect(rect);
        let bounds = scene_mark.bounding_box(&bundled_label_engine());
        assert_eq!(bounds.lower(), [10.0, 20.0]);
        assert_eq!(bounds.upper(), [40.0, 60.0]);

        let scene = SceneGraph {
            marks: vec![scene_mark],
            width: 100.0,
            height: 100.0,
            origin: [0.0, 0.0],
        };
        let rtree = SceneGraphRTree::from_scene_graph(&scene, &bundled_label_engine());
        assert_eq!(rtree.size(), 0);
        assert!(pick(&rtree, [20.0, 30.0]).is_none());
    }

    #[test]
    fn marks_take_their_groups_interactive_setting_unless_they_set_their_own() {
        let scene = hit_scene(vec![SceneMark::Group(SceneGroup {
            interactive: Some(false),
            marks: vec![
                hit_rect("inherited", None),
                SceneMark::Group(SceneGroup {
                    origin: [40.0, 0.0],
                    marks: vec![hit_rect("explicit", None).with_interactive(true)],
                    ..Default::default()
                }),
            ],
            ..Default::default()
        })]);
        let rtree = SceneGraphRTree::from_scene_graph(&scene, &bundled_label_engine());

        assert!(pick(&rtree, [10.0, 10.0]).is_none());
        let hit = pick(&rtree, [50.0, 10.0]).expect("the explicitly interactive rect takes hits");
        assert_eq!(hit.mark_path, vec![0, 1, 0]);
    }

    #[test]
    fn top_pick_obeys_translated_rect_and_path_clips() {
        let mut top = hit_rect("clipped", None);
        if let SceneMark::Rect(rect) = &mut top {
            rect.clip = true;
        }
        let scene = hit_scene(vec![
            hit_rect("under", None),
            SceneGroup {
                origin: [3.0, 4.0],
                clip: Clip::Rect {
                    x: 0.0,
                    y: 0.0,
                    width: 5.0,
                    height: 5.0,
                },
                marks: vec![top.clone()],
                ..Default::default()
            }
            .into(),
        ]);
        let tree =
            SceneGraphRTree::from_scene_graph(&scene, &avenger_typst_label::bundled_label_engine());
        assert_eq!(pick(&tree, [4.0, 5.0]).unwrap().name, "clipped");
        assert_eq!(pick(&tree, [10.0, 10.0]).unwrap().name, "under");
        let mut path = lyon_path::Path::builder();
        path.begin(lyon_path::math::point(0.0, 0.0));
        path.line_to(lyon_path::math::point(10.0, 0.0));
        path.line_to(lyon_path::math::point(0.0, 10.0));
        path.close();
        let scene = hit_scene(vec![
            hit_rect("under", None),
            SceneGroup {
                clip: Clip::Path(path.build()),
                marks: vec![top],
                ..Default::default()
            }
            .into(),
        ]);
        let tree =
            SceneGraphRTree::from_scene_graph(&scene, &avenger_typst_label::bundled_label_engine());
        assert_eq!(pick(&tree, [2.0, 2.0]).unwrap().name, "clipped");
        assert_eq!(pick(&tree, [8.0, 8.0]).unwrap().name, "under");
    }

    #[test]
    fn top_pick_uses_global_z_index_before_scene_path() {
        let scene = hit_scene(vec![
            hit_rect("visually_top", Some(10)),
            hit_rect("later_but_under", Some(-10)),
        ]);
        let rtree = SceneGraphRTree::from_scene_graph(&scene, &bundled_label_engine());

        assert_eq!(
            pick(&rtree, [10.0, 10.0]).expect("overlapping rect").name,
            "visually_top"
        );
    }

    #[test]
    fn top_pick_uses_document_order_to_break_equal_z_index_ties() {
        let scene = hit_scene(vec![
            hit_rect("first", Some(2)),
            hit_rect("second", Some(2)),
        ]);
        let rtree = SceneGraphRTree::from_scene_graph(&scene, &bundled_label_engine());

        assert_eq!(
            pick(&rtree, [10.0, 10.0])
                .expect("overlapping equal-z rect")
                .name,
            "second"
        );
    }

    #[test]
    fn inherited_group_z_index_is_global_across_the_chart() {
        let high_group = SceneGroup {
            name: "high_group".into(),
            zindex: Some(20),
            marks: vec![hit_rect("nested_top", None)],
            ..Default::default()
        };
        let scene = hit_scene(vec![
            high_group.into(),
            hit_rect("later_root_but_under", Some(5)),
        ]);
        let rtree = SceneGraphRTree::from_scene_graph(&scene, &bundled_label_engine());

        assert_eq!(
            pick(&rtree, [10.0, 10.0])
                .expect("nested and root overlap")
                .name,
            "nested_top"
        );
    }

    #[test]
    fn later_instance_within_one_mark_is_topmost() {
        let mark = SceneRectMark {
            name: "rects".into(),
            len: 2,
            x: vec![0.0, 0.0].into(),
            y: vec![0.0, 0.0].into(),
            width: Some(vec![20.0, 20.0].into()),
            height: Some(vec![20.0, 20.0].into()),
            ..Default::default()
        };
        let rtree = SceneGraphRTree::from_scene_graph(
            &hit_scene(vec![mark.into()]),
            &bundled_label_engine(),
        );

        assert_eq!(
            pick(&rtree, [10.0, 10.0])
                .expect("overlapping mark instances")
                .instance_index,
            Some(1)
        );
    }

    /// An instance inserted into a built tree draws above its scene's marks.
    #[test]
    fn inserted_instance_is_topmost() {
        let mut tree = SceneGraphRTree::from_scene_graph(
            &hit_scene(vec![hit_rect("under", None)]),
            &bundled_label_engine(),
        );
        let mut probe = rect_instance(vec![1], 0, 0.0, 0.0, 20.0, 20.0);
        probe.mark_instance.name = "probe".to_string();
        tree.insert(probe);
        assert_eq!(pick(&tree, [5.0, 5.0]).unwrap().name, "probe");
    }

    /// An instance is found by its mark path and instance index, whether the tree was built with
    /// it or it was inserted later, among instances with the same index or the same box.
    #[test]
    fn instances_are_found_by_identity() {
        let mut tree = test_tree(vec![
            point_instance(vec![0], 0, 10.0, 10.0),
            point_instance(vec![0], 1, 10.0, 10.0),
            point_instance(vec![1], 0, 10.0, 10.0),
        ]);
        tree.insert(point_instance(vec![1], 1, 30.0, 30.0));
        let find = |path: Vec<usize>, index| {
            let mark = MarkInstance {
                name: "points".to_string(),
                mark_path: path,
                instance_index: Some(index),
            };
            tree.instance(&mark)
                .map(|found| found.mark_instance.clone())
        };
        for (path, index) in [(vec![0], 0), (vec![0], 1), (vec![1], 0), (vec![1], 1)] {
            let found = find(path.clone(), index).unwrap();
            assert_eq!((found.mark_path, found.instance_index), (path, Some(index)));
        }
        assert!(find(vec![0], 2).is_none());
        assert!(find(vec![2], 0).is_none());
    }

    /// The nearest instance is the closest one, however far the query point is: the search ranks
    /// subtrees by their boxes, which bound the distances inside them.
    #[test]
    fn nearest_neighbor_matches_the_closest_instance() {
        let mut seed = 7u64;
        let mut next = move || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 40) as f32 / (1u64 << 24) as f32 * 100.0
        };
        let points: Vec<_> = (0..300).map(|_| [next(), next()]).collect();
        let tree = test_tree(
            points
                .iter()
                .enumerate()
                .map(|(i, p)| point_instance(vec![0], i, p[0], p[1]))
                .collect(),
        );
        let distance = |p: &[f32; 2], q: &[f32; 2]| (p[0] - q[0]).hypot(p[1] - q[1]);
        for _ in 0..200 {
            let query = [next() * 3.0 - 100.0, next() * 3.0 - 100.0];
            let closest = points
                .iter()
                .map(|p| distance(p, &query))
                .fold(f32::INFINITY, f32::min);
            let nearest = Nearest::new(query, f32::INFINITY);
            let found = tree.nearest(nearest).next().unwrap();
            let Geometry::Point(point) = &found.instance.geometry else {
                panic!("point instances");
            };
            assert_eq!(distance(&[point.x(), point.y()], &query), closest);
            assert_eq!(found.distance, closest);
        }
    }

    /// A query returns its matches topmost first, whatever their marks.
    #[test]
    fn queries_return_matches_topmost_first() {
        let tree = test_tree(vec![
            point_instance(vec![1], 2, 12.0, 12.0),
            point_instance(vec![0], 1, 10.0, 10.0),
            point_instance(vec![0], 0, 5.0, 5.0),
            point_instance(vec![0], 3, 30.0, 30.0),
        ]);
        let query = Query::new(
            QueryShape::Rect {
                min: [15.0, 15.0],
                max: [0.0, 0.0],
            },
            Relation::CoveredBy,
        );
        let ids = (tree.query(&query).iter())
            .map(|instance| {
                (
                    instance.mark_instance.mark_path.clone(),
                    instance.mark_instance.instance_index,
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            ids,
            vec![(vec![0], Some(0)), (vec![0], Some(1)), (vec![1], Some(2))]
        );
    }

    /// Circles and polygons select the instances whose centroids they cover.
    #[test]
    fn circles_and_polygons_cover_centroids() {
        let tree = test_tree(vec![
            point_instance(vec![0], 0, 8.0, 8.0),
            point_instance(vec![0], 1, 12.0, 10.0),
            point_instance(vec![0], 2, 18.0, 10.0),
        ]);
        let circle = QueryShape::Circle {
            center: [10.0, 10.0],
            radius: 3.0,
        };
        let query = Query::new(circle, Relation::CoveredBy).extent(Extent::Centroid);
        assert_eq!(indices(&tree, &query), [Some(1), Some(0)]);

        let tree = test_tree(vec![
            point_instance(vec![0], 0, 5.0, 5.0),
            point_instance(vec![0], 1, 12.0, 8.0),
            point_instance(vec![0], 2, 15.0, 18.0),
        ]);
        let triangle = QueryShape::Polygon {
            contours: vec![vec![[0.0, 0.0], [20.0, 0.0], [10.0, 20.0]]],
            fill_rule: FillRule::NonZero,
        };
        let query = Query::new(triangle, Relation::CoveredBy).extent(Extent::Centroid);
        assert_eq!(indices(&tree, &query), [Some(1), Some(0)]);
    }

    #[test]
    fn intersects_selects_marks_that_reach_into_the_shape() {
        let tree = test_tree(vec![
            rect_instance(vec![0], 0, 0.0, 0.0, 5.0, 5.0),
            rect_instance(vec![0], 1, 20.0, 20.0, 30.0, 30.0),
        ]);
        let query = Query::new(
            QueryShape::Rect {
                min: [4.0, 4.0],
                max: [10.0, 10.0],
            },
            Relation::Intersects,
        );
        assert_eq!(indices(&tree, &query), [Some(0)]);
    }

    #[test]
    fn adjusted_symbol_tree_matches_direct_scene_and_reuses_base_cache() {
        use avenger_common::types::{LinearScaleAdjustment, SymbolShape};
        use avenger_scenegraph::marks::symbol::SceneSymbolMark;

        let count = 120usize;
        let base_xs: Vec<f32> = (0..count).map(|i| 10.0 + (i % 12) as f32 * 8.0).collect();
        let base_ys: Vec<f32> = (0..count).map(|i| 10.0 + (i / 12) as f32 * 8.0).collect();
        let sizes: Vec<f32> = (0..count)
            .map(|i| if i % 3 == 0 { 100.0 } else { 36.0 })
            .collect();
        let angles: Vec<f32> = (0..count).map(|i| (i % 4) as f32 * 22.5).collect();
        let shape_idx: Vec<usize> = (0..count).map(|i| i % 2).collect();
        let stroke_w: Vec<f32> = (0..count)
            .map(|i| if i % 5 == 0 { 2.0 } else { 0.0 })
            .collect();
        let shapes = vec![
            SymbolShape::Circle,
            SymbolShape::from_vega_str("square").unwrap(),
        ];

        let x_adj = LinearScaleAdjustment {
            scale: 1.5,
            offset: -10.0,
        };
        let y_adj = LinearScaleAdjustment {
            scale: -0.8,
            offset: 120.0,
        };
        let origin = [15.0, 12.0];
        let clip = Clip::Rect {
            x: 0.0,
            y: 0.0,
            width: 140.0,
            height: 110.0,
        };

        let make_scene = |xs: Vec<f32>,
                          ys: Vec<f32>,
                          x_adjustment: Option<LinearScaleAdjustment>,
                          y_adjustment: Option<LinearScaleAdjustment>,
                          orig: [f32; 2],
                          group_clip: Clip| {
            let under = SceneRectMark {
                name: "under".into(),
                x: 20.0.into(),
                y: 20.0.into(),
                width: Some(80.0.into()),
                height: Some(80.0.into()),
                ..Default::default()
            };
            let sym = SceneSymbolMark {
                name: "pts".into(),
                len: count as u32,
                shapes: shapes.clone(),
                shape_index: shape_idx.clone().into(),
                x: xs.into(),
                y: ys.into(),
                size: sizes.clone().into(),
                angle: angles.clone().into(),
                stroke_width: stroke_w.clone().into(),
                clip: true,
                x_adjustment,
                y_adjustment,
                ..Default::default()
            };
            let over = SceneRectMark {
                name: "over".into(),
                x: 110.0.into(),
                y: 40.0.into(),
                width: Some(25.0.into()),
                height: Some(25.0.into()),
                ..Default::default()
            };
            SceneGraph {
                marks: vec![
                    under.into(),
                    SceneGroup {
                        origin: orig,
                        clip: group_clip,
                        marks: vec![sym.into()],
                        ..Default::default()
                    }
                    .into(),
                    over.into(),
                ],
                width: 200.0,
                height: 200.0,
                origin: [0.0, 0.0],
            }
        };

        let engine = bundled_label_engine();
        let base_scene = make_scene(
            base_xs.clone(),
            base_ys.clone(),
            None,
            None,
            [5.0, 5.0],
            clip.clone(),
        );
        let base_tree = SceneGraphRTree::from_scene_graph_reusing(&base_scene, &engine, None);
        let p0 = base_tree.symbol_tree_ptr(&[1, 0]).unwrap();

        let adj_scene = make_scene(
            base_xs.clone(),
            base_ys.clone(),
            Some(x_adj),
            Some(y_adj),
            origin,
            clip.clone(),
        );
        let adj_tree =
            SceneGraphRTree::from_scene_graph_reusing(&adj_scene, &engine, Some(&base_tree));

        // Base symbol tree is reused across adjustment/origin/clip changes.
        let p1 = adj_tree.symbol_tree_ptr(&[1, 0]).unwrap();
        assert_eq!(p0, p1);

        // Changing base data invalidates the cached symbol tree.
        let mut modified_xs = base_xs.clone();
        modified_xs[0] += 1.0;
        let mod_scene = make_scene(
            modified_xs,
            base_ys.clone(),
            Some(x_adj),
            Some(y_adj),
            origin,
            clip.clone(),
        );
        let mod_tree =
            SceneGraphRTree::from_scene_graph_reusing(&mod_scene, &engine, Some(&adj_tree));
        assert_ne!(mod_tree.symbol_tree_ptr(&[1, 0]).unwrap(), p1);

        // Build an uncached ground-truth reference directly from `geometry_iter` (no
        // `AdjustedSymbolLayer`) so parity is verified against the regular `RTree<Node>` path.
        let direct_xs: Vec<f32> = base_xs
            .iter()
            .map(|x| x * x_adj.scale + x_adj.offset)
            .collect();
        let direct_ys: Vec<f32> = base_ys
            .iter()
            .map(|y| y * y_adj.scale + y_adj.offset)
            .collect();
        let expected_scene = make_scene(direct_xs, direct_ys, None, None, origin, clip);
        let expected_tree = {
            let dl = SceneDisplayList::from_scene_graph(&expected_scene);
            let mut geoms = Vec::new();
            for item in dl.ordered_items() {
                if let SceneDisplayMark::Borrowed(mark) = &item.mark {
                    if item.interactive {
                        geoms.extend(mark.geometry_iter(
                            item.mark_path.clone(),
                            item.origin,
                            &engine,
                        ));
                    }
                }
            }
            let mut tree = SceneGraphRTree::new(
                geoms,
                expected_scene.group_origins(),
                expected_scene.group_names(),
            );
            tree.clips = dl
                .items
                .iter()
                .filter(|item| !matches!(item.clip, Clip::None))
                .map(|item| (item.mark_path.clone(), item.clip.clone()))
                .collect();
            tree.clip_areas = tree
                .clips
                .iter()
                .map(|(path, clip)| (path.clone(), ClipArea::new(clip)))
                .collect();
            tree
        };

        assert_eq!(adj_tree.size(), expected_tree.size());
        let env_a = adj_tree.envelope();
        let env_b = expected_tree.envelope();
        // `adj_tree.envelope()` uses `max_half_ext` conservatively, so it encloses `expected_tree`.
        for i in 0..2 {
            assert!(
                env_a.lower()[i] <= env_b.lower()[i] + 1e-3,
                "axis {i} lower: {} > {}",
                env_a.lower()[i],
                env_b.lower()[i]
            );
            assert!(
                env_a.upper()[i] + 1e-3 >= env_b.upper()[i],
                "axis {i} upper: {} < {}",
                env_a.upper()[i],
                env_b.upper()[i]
            );
        }

        // Compare `instance()` lookup across mark paths and symbol indices.
        for idx in [0usize, 1, 37, 119] {
            let mark = MarkInstance {
                name: "pts".into(),
                mark_path: vec![1, 0],
                instance_index: Some(idx),
            };
            let a = adj_tree.instance(&mark).unwrap();
            let b = expected_tree.instance(&mark).unwrap();
            assert_eq!(a.radius, b.radius);
            assert_eq!(a.margin, b.margin);
            assert_eq!(a.geometry.bounding_rect(), b.geometry.bounding_rect());
        }

        // Compare representative queries (including z-order interleaving, Disjoint, Point limit(1),
        // and Nearest across all three metrics).
        let id_list = |t: &SceneGraphRTree, q: &Query| -> Vec<(Vec<usize>, Option<usize>)> {
            t.query(q)
                .into_iter()
                .map(|g| {
                    (
                        g.mark_instance.mark_path.clone(),
                        g.mark_instance.instance_index,
                    )
                })
                .collect()
        };
        let q_rect = Query::new(
            QueryShape::Rect {
                min: [25.0, 30.0],
                max: [130.0, 100.0],
            },
            Relation::Intersects,
        )
        .extent(Extent::Drawn);
        assert_eq!(
            id_list(&adj_tree, &q_rect),
            id_list(&expected_tree, &q_rect)
        );
        let q_poly = Query::new(
            QueryShape::Polygon {
                contours: vec![vec![[30.0, 30.0], [120.0, 40.0], [80.0, 110.0]]],
                fill_rule: FillRule::NonZero,
            },
            Relation::CoveredBy,
        )
        .extent(Extent::Drawn);
        assert_eq!(
            id_list(&adj_tree, &q_poly),
            id_list(&expected_tree, &q_poly)
        );

        let q_disjoint = Query::new(
            QueryShape::Rect {
                min: [60.0, 60.0],
                max: [90.0, 90.0],
            },
            Relation::Disjoint,
        );
        assert_eq!(
            id_list(&adj_tree, &q_disjoint),
            id_list(&expected_tree, &q_disjoint)
        );

        for pt in [[120.0, 50.0], [60.0, 60.0], [160.0, 60.0], [25.0, 25.0]] {
            let q_pt = Query::new(QueryShape::Point(pt), Relation::Intersects).limit(1);
            assert_eq!(id_list(&adj_tree, &q_pt), id_list(&expected_tree, &q_pt));
        }

        for metric in [
            crate::query::Metric::Euclidean,
            crate::query::Metric::AlongX,
            crate::query::Metric::AlongY,
        ] {
            let a: Vec<_> = adj_tree
                .nearest(Nearest::new([70.0, 65.0], 50.0).metric(metric))
                .take(5)
                .map(|n| {
                    (
                        n.instance.mark_instance.mark_path.clone(),
                        n.instance.mark_instance.instance_index,
                    )
                })
                .collect();
            let b: Vec<_> = expected_tree
                .nearest(Nearest::new([70.0, 65.0], 50.0).metric(metric))
                .take(5)
                .map(|n| {
                    (
                        n.instance.mark_instance.mark_path.clone(),
                        n.instance.mark_instance.instance_index,
                    )
                })
                .collect();
            assert_eq!(a, b);
        }

        // Edge case: NaN coordinate and shorter `indices` slice never panic or leak into Disjoint.
        let mut nan_xs = base_xs.clone();
        nan_xs[0] = f32::NAN;
        let sub_indices: Vec<usize> = (0..105).collect();
        let edge_scene = SceneGraph {
            width: 200.0,
            height: 200.0,
            origin: [0.0, 0.0],
            marks: vec![SceneSymbolMark {
                name: "edge".into(),
                len: count as u32,
                shapes,
                shape_index: shape_idx.into(),
                x: nan_xs.into(),
                y: base_ys.into(),
                size: sizes.into(),
                angle: angles.into(),
                stroke_width: stroke_w.into(),
                indices: Some(Arc::new(sub_indices)),
                ..Default::default()
            }
            .into()],
        };
        let edge_tree = SceneGraphRTree::from_scene_graph(&edge_scene, &engine);
        assert_eq!(edge_tree.size(), 105);
        assert!(!id_list(&edge_tree, &q_disjoint)
            .iter()
            .any(|(_, idx)| *idx == Some(0)));
        assert!(!id_list(&edge_tree, &q_rect)
            .iter()
            .any(|(_, idx)| *idx == Some(0)));
        assert!(edge_tree
            .nearest(Nearest::new([20.0, 20.0], 200.0))
            .all(|n| n.instance.mark_instance.instance_index != Some(0)));
        assert!(edge_tree
            .instance(&MarkInstance {
                name: "edge".into(),
                mark_path: vec![0],
                instance_index: Some(110),
            })
            .is_none());
    }

    #[test]
    fn wrapped_symbol_tree_matches_direct_scene_across_antimeridian() {
        use avenger_common::types::{LinearScaleAdjustment, SymbolShape, WrapAdjustment};
        use avenger_scenegraph::marks::symbol::SceneSymbolMark;

        let count = 120usize;
        let base_xs: Vec<f32> = (0..count).map(|i| 5.0 + (i % 12) as f32 * 10.0).collect();
        let base_ys: Vec<f32> = (0..count).map(|i| 10.0 + (i / 12) as f32 * 10.0).collect();
        let sizes: Vec<f32> = (0..count)
            .map(|i| if i % 3 == 0 { 100.0 } else { 36.0 })
            .collect();
        let shapes = vec![SymbolShape::Circle];

        // Shift the base antimeridian cut (0 / 120) directly to the center of the wrapped view (90).
        let x_adj = LinearScaleAdjustment {
            scale: 1.5,
            offset: 90.0,
        };
        let y_adj = LinearScaleAdjustment {
            scale: 0.9,
            offset: 6.0,
        };
        let x_wrap = WrapAdjustment {
            center: 90.0,
            period: 180.0,
        };
        let origin = [15.0, 12.0];
        let clip = Clip::Rect {
            x: 0.0,
            y: 0.0,
            width: 180.0,
            height: 130.0,
        };

        let make_scene = |xs: Vec<f32>,
                          ys: Vec<f32>,
                          x_adjustment: Option<LinearScaleAdjustment>,
                          y_adjustment: Option<LinearScaleAdjustment>,
                          x_wrap: Option<WrapAdjustment>| SceneGraph {
            marks: vec![SceneGroup {
                origin,
                clip: clip.clone(),
                marks: vec![SceneSymbolMark {
                    name: "pts".into(),
                    len: count as u32,
                    shapes: shapes.clone(),
                    x: xs.into(),
                    y: ys.into(),
                    size: sizes.clone().into(),
                    clip: true,
                    x_adjustment,
                    y_adjustment,
                    x_wrap,
                    ..Default::default()
                }
                .into()],
                ..Default::default()
            }
            .into()],
            width: 220.0,
            height: 160.0,
            origin: [0.0, 0.0],
        };

        let engine = bundled_label_engine();
        let base_scene = make_scene(base_xs.clone(), base_ys.clone(), None, None, None);
        let base_tree = SceneGraphRTree::from_scene_graph_reusing(&base_scene, &engine, None);
        let p0 = base_tree.symbol_tree_ptr(&[0, 0]).unwrap();

        let wrapped_scene = make_scene(
            base_xs.clone(),
            base_ys.clone(),
            Some(x_adj),
            Some(y_adj),
            Some(x_wrap),
        );
        let wrapped_tree =
            SceneGraphRTree::from_scene_graph_reusing(&wrapped_scene, &engine, Some(&base_tree));
        assert_eq!(wrapped_tree.symbol_tree_ptr(&[0, 0]).unwrap(), p0);

        // Ground-truth uncached tree with wrapped screen positions baked into x/y.
        let direct_xs: Vec<f32> = base_xs
            .iter()
            .map(|x| x_wrap.apply(x * x_adj.scale + x_adj.offset))
            .collect();
        let direct_ys: Vec<f32> = base_ys
            .iter()
            .map(|y| y * y_adj.scale + y_adj.offset)
            .collect();
        let expected_scene = make_scene(direct_xs, direct_ys, None, None, None);
        let expected_tree = {
            let dl = SceneDisplayList::from_scene_graph(&expected_scene);
            let mut geoms = Vec::new();
            for item in dl.ordered_items() {
                if let SceneDisplayMark::Borrowed(mark) = &item.mark {
                    if item.interactive {
                        geoms.extend(mark.geometry_iter(
                            item.mark_path.clone(),
                            item.origin,
                            &engine,
                        ));
                    }
                }
            }
            let mut tree = SceneGraphRTree::new(
                geoms,
                expected_scene.group_origins(),
                expected_scene.group_names(),
            );
            tree.clips = dl
                .items
                .iter()
                .filter(|item| !matches!(item.clip, Clip::None))
                .map(|item| (item.mark_path.clone(), item.clip.clone()))
                .collect();
            tree.clip_areas = tree
                .clips
                .iter()
                .map(|(path, clip)| (path.clone(), ClipArea::new(clip)))
                .collect();
            tree
        };

        assert_eq!(wrapped_tree.size(), expected_tree.size());

        // Instance lookup across both sides of the antimeridian cut.
        for idx in [0usize, 11, 60, 119] {
            let mark = MarkInstance {
                name: "pts".into(),
                mark_path: vec![0, 0],
                instance_index: Some(idx),
            };
            let a = wrapped_tree.instance(&mark).unwrap();
            let b = expected_tree.instance(&mark).unwrap();
            assert_eq!(a.radius, b.radius);
            let ra = a.geometry.bounding_rect().unwrap();
            let rb = b.geometry.bounding_rect().unwrap();
            assert!((ra.min().x - rb.min().x).abs() < 1e-3);
            assert!((ra.max().x - rb.max().x).abs() < 1e-3);
        }

        let id_list = |t: &SceneGraphRTree, q: &Query| -> Vec<Option<usize>> {
            t.query(q)
                .into_iter()
                .map(|g| g.mark_instance.instance_index)
                .collect()
        };

        // Rect straddling the wrapped antimeridian cut at x = 90 + origin[0] = 105.
        for extent in [
            Extent::Drawn,
            Extent::Fill,
            Extent::Geometry,
            Extent::Centroid,
        ] {
            let q_rect = Query::new(
                QueryShape::Rect {
                    min: [80.0, 20.0],
                    max: [130.0, 120.0],
                },
                Relation::Intersects,
            )
            .extent(extent);
            assert_eq!(
                id_list(&wrapped_tree, &q_rect),
                id_list(&expected_tree, &q_rect)
            );

            let q_circle = Query::new(
                QueryShape::Circle {
                    center: [105.0, 65.0],
                    radius: 24.0,
                },
                Relation::Intersects,
            )
            .extent(extent);
            assert_eq!(
                id_list(&wrapped_tree, &q_circle),
                id_list(&expected_tree, &q_circle)
            );

            let q_poly = Query::new(
                QueryShape::Polygon {
                    contours: vec![vec![[82.0, 25.0], [128.0, 35.0], [105.0, 115.0]]],
                    fill_rule: FillRule::NonZero,
                },
                Relation::CoveredBy,
            )
            .extent(extent);
            assert_eq!(
                id_list(&wrapped_tree, &q_poly),
                id_list(&expected_tree, &q_poly)
            );
        }

        // Point pick on both sides of the antimeridian cut (base x = 115 wraps to 82.5 + 15 = 97.5).
        for pt in [[97.5, 21.0], [112.5, 21.0], [105.0, 50.0]] {
            let q_pt = Query::new(QueryShape::Point(pt), Relation::Intersects).limit(1);
            assert_eq!(
                id_list(&wrapped_tree, &q_pt),
                id_list(&expected_tree, &q_pt)
            );
        }

        // Nearest neighbor across the wrap cut.
        for metric in [
            crate::query::Metric::Euclidean,
            crate::query::Metric::AlongX,
            crate::query::Metric::AlongY,
        ] {
            let a: Vec<_> = wrapped_tree
                .nearest(Nearest::new([105.0, 65.0], 50.0).metric(metric))
                .take(8)
                .map(|n| n.instance.mark_instance.instance_index)
                .collect();
            let b: Vec<_> = expected_tree
                .nearest(Nearest::new([105.0, 65.0], 50.0).metric(metric))
                .take(8)
                .map(|n| n.instance.mark_instance.instance_index)
                .collect();
            assert_eq!(a, b);
        }
    }
}
