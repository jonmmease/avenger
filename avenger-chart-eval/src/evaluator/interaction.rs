//! A view's CSS paint bindings. The dispatch tree stays immutable, even when
//! the hovered mark becomes transparent. No layout or scale state lives here.
use super::*;
use crate::marks::{Drawn, PaintRows};
use avenger_chart::resolve::{Id, Occurrence};
use avenger_common::value::ScalarOrArray;
use avenger_geometry::{
    query::{Query, QueryShape, Relation},
    rtree::SceneGraphRTree,
};
use avenger_style::NodeId;
use std::collections::HashMap;

mod paint;
use crate::encode::PaintChannels;
use paint::RowPaint;

#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    node: NodeId,
    datum: Option<(String, usize)>,
}

struct Region {
    editor: bool,
    node: NodeId,
    bounds: avenger_layout::Rect,
    clip: Option<avenger_layout::Rect>,
    order: usize,
    identity: Identity,
}

struct LayerPaint {
    node: NodeId,
    order: usize,
    identity: Identity,
    keys: Vec<String>,
    channels: Arc<PaintChannels>,
    variants: crate::variants::Variants,
    interactive: bool,
    hidden_width: Option<f32>,
    rows: PaintRows,
}

struct Owner {
    node: NodeId,
    id: Occurrence,
    keys: Vec<String>,
}

/// Bindings for one evaluation. A mark node can have thousands of instances
/// but only the hovered and pressed rows can differ from its shared style.
pub struct InteractionScene {
    tree: StyleTree,
    cascade: Arc<Cascade>,
    host: HostInputs,
    base: ComputedStyles,
    regions: Vec<Region>,
    layouts: HashMap<String, Identity>,
    owners: Vec<Owner>,
    layers: HashMap<String, LayerPaint>,
    backgrounds: HashMap<String, NodeId>,
    labels: HashMap<String, NodeId>,
    data: SceneData,
    original: Vec<SceneMark>,
    current: Option<Variants>,
    previous: Vec<(String, usize, RowPaint)>,
}

impl InteractionScene {
    pub(super) fn new(
        input: &ChartEvaluator,
        resolved: &Resolved,
        styles: &ComputedStyles,
        host: &HostInputs,
        lowered: &Lowered,
        solution: &layout::Placed,
    ) -> Self {
        let nodes = &input.nodes;
        let mut out = Self {
            tree: input.tree.clone(),
            cascade: input.cascade.clone(),
            host: host.clone(),
            base: styles.clone(),
            regions: vec![],
            layouts: resolved
                .tree
                .boxes
                .iter()
                .filter_map(|b| {
                    let target = &resolved.tree.nodes[b.target?];
                    Some((b.path.clone(), target.identity.clone()))
                })
                .collect(),
            owners: vec![],
            layers: HashMap::new(),
            backgrounds: HashMap::from([("background".into(), nodes.chart)]),
            labels: HashMap::new(),
            data: SceneData::new(),
            original: vec![],
            current: None,
            previous: vec![],
        };
        for (node, _, name) in &lowered.items {
            out.backgrounds.insert(name.clone(), *node);
        }
        for b in &resolved.tree.boxes {
            let Some(id) = lowered.nodes.get(&b.path) else {
                continue;
            };
            let Some(region) = solution.region(id) else {
                continue;
            };
            let node = nodes.nodes[&b.path].plot;
            let partition = &resolved.tree.partitions[&b.path];
            let mut identity = Identity {
                id: Id::Path(b.path.clone()),
                partition: partition.clone(),
            };
            match b.node {
                Node::Layout(p) => {
                    if p.interactive == Some(false) {
                        continue;
                    }
                    if let Some(id) = b.action_owner(&resolved.tree) {
                        out.owners.push(Owner {
                            node,
                            id,
                            keys: vec!["Enter".into(), "Space".into()],
                        });
                    }
                    if let Some(target) = out.layouts.get(&b.path) {
                        identity = target.clone();
                    }
                }
                Node::Component(c) => {
                    let scope = c.scope.as_ref().unwrap();
                    let owner =
                        Occurrence::of(b.components.iter().copied().chain([scope]), partition);
                    identity = Identity::given(&owner.id, partition.clone());
                    out.owners.push(Owner {
                        node,
                        id: owner,
                        keys: scope.activation_keys.clone(),
                    });
                }
                Node::Text(_) => {
                    out.labels.insert(b.path.clone(), node);
                }
                _ => continue,
            }
            out.regions.push(Region {
                editor: b
                    .components
                    .last()
                    .is_some_and(|s| s.focus() == avenger_chart::proto::Focus::Delegated),
                node,
                identity: out.scoped(&b.path, identity),
                bounds: region.boxed,
                clip: lowered.clip(*id, resolved, solution),
                order: lowered.order.get(id).copied().unwrap_or_default(),
            });
        }
        for (i, p) in resolved.tree.plots.iter().enumerate() {
            let node = nodes.plot_areas[i];
            out.backgrounds
                .insert(format!("{}/background", p.name), node);
            for tool in &nodes.tool_keys[i] {
                if tool.chain.iter().any(|n| styles[*n].is_hidden()) {
                    continue;
                }
                out.owners.push(Owner {
                    node: *tool.chain.last().unwrap(),
                    id: tool.owner.clone(),
                    keys: tool.activation_keys.clone(),
                });
            }
        }
        out
    }

    // Anonymous descendants travel with their keyed layout, including a hit
    // on its label. A sibling index outside that layout is not a stable key.
    fn scoped(&self, path: &str, mut identity: Identity) -> Identity {
        let mut parent = path;
        while let Some((prefix, _)) = parent.rsplit_once('.') {
            if let Some(layout) = self.layouts.get(prefix) {
                if let Id::Path(id) = &mut identity.id {
                    *id = format!(
                        "{}\0{}",
                        layout.given_id().expect("a layout target has an id"),
                        &path[prefix.len()..]
                    );
                }
                identity.partition.extend(layout.partition.clone());
                break;
            }
            parent = prefix;
        }
        identity
    }

    pub(super) fn layer(
        &mut self,
        rows: &LayerRows,
        layer: &Layer,
        order: usize,
        drawn: &[Drawn],
    ) -> Result<()> {
        if rows.mark.mark_type() == avenger_chart::layer::MarkType::Raster {
            return Ok(());
        }
        let channels = Arc::new(PaintChannels::new(rows)?);
        // A hidden stroke has zero geometric width. Only the painted scene
        // needs its CSS width when an interaction reveals it.
        let hidden_width = (!rows.has(Channel::StrokeWidth)
            && !channels.strokes(rows.styles, rows.len()))
        .then(|| {
            crate::style::number(rows.style, Property::StrokeWidth)
                * rows.canvas.map_or(1., |c| c.scale())
        });
        for mark in drawn {
            self.layers.insert(
                mark.mark.mark_name().to_string(),
                LayerPaint {
                    node: rows.node,
                    order,
                    identity: self.scoped(&layer.path, layer.identity.clone()),
                    keys: layer.layer.keys().to_vec(),
                    channels: channels.clone(),
                    variants: rows.variants,
                    interactive: layer.layer.interactive(),
                    hidden_width,
                    rows: mark.paint_rows.clone(),
                },
            );
        }
        Ok(())
    }

    pub(super) fn finish(
        &mut self,
        plots: &[EvaluatedPlot],
        data: &SceneData,
        marks: &[SceneMark],
    ) {
        self.data = data.clone();
        self.original = marks.to_vec();
        for p in plots {
            let [x, y, w, h] = p.rect;
            let node = self.backgrounds[&format!("{}/background", p.name)];
            self.regions.push(Region {
                editor: false,
                node,
                identity: self.scoped(&p.path, p.identity.clone()),
                bounds: avenger_layout::Rect::new(x, y, w, h),
                clip: p.clip,
                order: p.order,
            });
        }
    }

    /// CSS can see passive boxes without registering new event targets.
    pub fn hit(&self, tree: &SceneGraphRTree, at: [f32; 2]) -> Option<Hit> {
        let inside = |r: avenger_layout::Rect| {
            at[0] >= r.x && at[1] >= r.y && at[0] < r.right() && at[1] < r.bottom()
        };
        let region = self
            .regions
            .iter()
            .filter(|r| inside(r.bounds) && r.clip.is_none_or(inside))
            .max_by_key(|r| (r.order, r.node));
        // Native text paints above its host. Keep the passive CSS path
        // without offering the press to a mark underneath the editor.
        if let Some(r) = region.filter(|r| r.editor) {
            return Some(Hit {
                node: r.node,
                datum: None,
            });
        }
        let query = Query::new(QueryShape::Point(at), Relation::Intersects)
            .filter(|m| self.layers.contains_key(&m.name))
            .limit(1);
        if let Some(found) = tree.query(&query).first() {
            let mark = &found.mark_instance;
            let layer = &self.layers[&mark.name];

            if region.is_none_or(|r| r.order <= layer.order) {
                return Some(Hit {
                    node: layer.node,
                    datum: Some((mark.name.clone(), mark.instance_index.unwrap_or(0))),
                });
            }
        }
        region.map(|r| Hit {
            node: r.node,
            datum: None,
        })
    }

    /// Retain a press across re-evaluation only if its typed key is still unique.
    pub fn carry(&self, old: &Self, hit: &Hit) -> Option<Hit> {
        if let Some((name, row)) = &hit.datum {
            let before = old.layers.get(name)?;
            let previous = old.data.rows(name)?;
            let mut found = None;
            for (next_name, layer) in &self.layers {
                if !layer.interactive
                    || layer.identity != before.identity
                    || layer.keys != before.keys
                {
                    continue;
                }
                let rows = self.data.rows(next_name)?;
                let index = if layer.keys.is_empty() {
                    if *row >= rows.num_rows()
                        || (matches!(layer.rows, PaintRows::One(_)) && name != next_name)
                    {
                        continue;
                    }
                    *row
                } else {
                    let matches = |i: &usize| {
                        layer.keys.iter().all(|key| {
                            match (previous.column_by_name(key), rows.column_by_name(key)) {
                                (Some(a), Some(b)) => a.slice(*row, 1) == b.slice(*i, 1),
                                (None, None) => layer.identity.partition.contains_key(key),
                                _ => false,
                            }
                        })
                    };
                    if matches!(layer.rows, PaintRows::One(_)) {
                        if rows.num_rows() == 0 || !matches(&0) {
                            continue;
                        }
                        0
                    } else {
                        let mut indices = (0..rows.num_rows()).filter(matches);
                        let Some(index) = indices.next() else {
                            continue;
                        };
                        if indices.next().is_some() {
                            return None;
                        }
                        index
                    }
                };
                if found.is_some() {
                    return None;
                }
                found = Some(Hit {
                    node: layer.node,
                    datum: Some((next_name.clone(), index)),
                });
            }
            return found;
        }
        let r = old.regions.iter().find(|r| r.node == hit.node)?;
        let mut matches = self.regions.iter().filter(|n| {
            n.identity == r.identity
                && self.tree.node(n.node).element == old.tree.node(r.node).element
        });
        let node = matches.next()?.node;
        if matches.next().is_some() {
            return None;
        }
        Some(Hit { node, datum: None })
    }

    pub fn activates(&self, id: &Occurrence, name: &str) -> bool {
        self.owners
            .iter()
            .any(|o| o.id == *id && o.keys.iter().any(|k| k == name))
    }

    pub fn outline(&self, owner: &Occurrence) -> Option<[f32; 4]> {
        let node = self.owners.iter().find(|o| &o.id == owner)?.node;
        self.current.as_ref()?.common[node].color(Property::OutlineColor)
    }

    pub fn cursor(&self, hover: Option<&Hit>) -> Option<avenger_common::cursor::CursorIcon> {
        use avenger_common::cursor::CursorIcon as C;
        let keyword = self.base[hover?.node].keyword(Property::Cursor)?;
        Some(match keyword {
            "auto" => return None,
            "default" => C::Default,
            "context-menu" => C::ContextMenu,
            "help" => C::Help,
            "pointer" => C::Pointer,
            "progress" => C::Progress,
            "wait" => C::Wait,
            "cell" => C::Cell,
            "crosshair" => C::Crosshair,
            "text" => C::Text,
            "vertical-text" => C::VerticalText,
            "alias" => C::Alias,
            "copy" => C::Copy,
            "move" => C::Move,
            "no-drop" => C::NoDrop,
            "not-allowed" => C::NotAllowed,
            "grab" => C::Grab,
            "grabbing" => C::Grabbing,
            "all-scroll" => C::AllScroll,
            "zoom-in" => C::ZoomIn,
            "zoom-out" => C::ZoomOut,
            "e-resize" => C::EResize,
            "n-resize" => C::NResize,
            "ne-resize" => C::NeResize,
            "nw-resize" => C::NwResize,
            "s-resize" => C::SResize,
            "se-resize" => C::SeResize,
            "sw-resize" => C::SwResize,
            "w-resize" => C::WResize,
            "ew-resize" => C::EwResize,
            "ns-resize" => C::NsResize,
            "nesw-resize" => C::NeswResize,
            "nwse-resize" => C::NwseResize,
            "col-resize" => C::ColResize,
            "row-resize" => C::RowResize,
            _ => return None,
        })
    }

    fn path(&self, mut node: NodeId) -> Vec<NodeId> {
        let mut path = vec![node];
        while let Some(parent) = self.tree.parent(node) {
            path.push(parent);
            node = parent;
        }
        path
    }

    pub fn repaint<'a>(
        &mut self,
        scene: &mut SceneGraph,
        hover: Option<&Hit>,
        press: Option<&Hit>,
        keyboard: Option<&Occurrence>,
        keys: impl Iterator<Item = &'a str> + Clone,
    ) {
        let shared = |hit: Option<&Hit>| {
            hit.map(|hit| {
                let mut nodes = self.path(hit.node);
                if hit.datum.is_some() {
                    nodes.remove(0);
                }
                nodes
            })
            .unwrap_or_default()
        };
        let mut state = Paths {
            hover: shared(hover),
            active: shared(press),
            over: hover.filter(|h| h.datum.is_some()).map(|h| h.node),
            down: press.filter(|h| h.datum.is_some()).map(|h| h.node),
        };
        for owner in &self.owners {
            if keyboard == Some(&owner.id)
                && keys
                    .clone()
                    .any(|k| owner.keys.iter().any(|name| name == k))
            {
                state.active.extend(self.path(owner.node));
            }
        }
        let changed = self.current.as_ref().is_none_or(|v| v.paths != state);
        if changed {
            self.current = Some(Variants::new(state, |h, a| {
                self.cascade
                    .compute_with_state(&self.tree, &self.host, h, a)
            }));
        }
        let over = hover.and_then(|h| h.datum.as_ref());
        let down = press.and_then(|h| h.datum.as_ref());
        let variants = self.current.as_ref().unwrap();
        let hits = match (over, down) {
            (Some(a), Some(b)) if a == b => [variants.both.as_ref().map(|s| (a, s)), None],
            _ => [
                over.zip(variants.over.as_ref()),
                down.zip(variants.down.as_ref()),
            ],
        };
        let mut next = Vec::new();
        self.update(
            &mut scene.marks,
            &self.original,
            &variants.common,
            changed,
            &hits,
            &mut next,
        );
        self.previous = next;
    }
}

#[derive(PartialEq)]
struct Paths {
    hover: Vec<NodeId>,
    active: Vec<NodeId>,
    over: Option<NodeId>,
    down: Option<NodeId>,
}
struct Variants {
    paths: Paths,
    common: ComputedStyles,
    over: Option<ComputedStyles>,
    down: Option<ComputedStyles>,
    both: Option<ComputedStyles>,
}
impl Variants {
    fn new(paths: Paths, compute: impl Fn(&[NodeId], &[NodeId]) -> ComputedStyles) -> Self {
        let Paths {
            hover,
            active,
            over,
            down,
        } = &paths;
        let mut h = hover.clone();
        h.extend(*over);
        let mut a = active.clone();
        a.extend(*down);
        Self {
            common: compute(hover, active),
            over: over.map(|_| compute(&h, active)),
            down: down.map(|_| compute(hover, &a)),
            both: over.filter(|_| over == down).map(|_| compute(&h, &a)),
            paths,
        }
    }
}
