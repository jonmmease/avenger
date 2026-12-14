//! The tables of tracks of a chart. avenger-layout places nested rows and columns in one table of
//! tracks, so the plots of a facet grid line up. A concat inside a concat of its direction adds its
//! children to the tracks of its parent, a concat of the other direction spans as many tracks as
//! its widest or tallest child, and every other child spans the tracks of its parent across the
//! parent's direction. Each child of a wrap starts a table of its own. A concat of widget leaves
//! alone, a panel, takes one cell of the table around it, as a plot does, and is a table of its
//! own for its children, so a plot beside a column of widgets stands in one row.
//!
//! The concats that declare a track and the plots that fix their sizes give each track its size: a
//! fixed length, the largest that they give it, which wins over a share, or a share, which must be
//! equal wherever it is declared.

use std::{
    collections::{BTreeSet, HashMap},
    ops::Range,
};

use crate::{
    proto::{self, node::Node, track, Channel},
    resolve::{ProjectionGroup, ScaleGroup, Tree},
    Chart, ChartError,
};

type Result<T> = std::result::Result<T, ChartError>;

/// The direction of the tracks of a concat: its columns, 0, for a row, and its rows, 1, for a
/// column.
pub(crate) fn direction(concat: &proto::Concat) -> usize {
    match proto::Direction::try_from(concat.direction) {
        Ok(proto::Direction::Column) => 1,
        _ => 0,
    }
}

/// The name of a direction of tracks in errors.
fn tracks_name(direction: usize) -> &'static str {
    match direction {
        0 => "column",
        _ => "row",
    }
}

/// Whether `nodes` hold a widget leaf and no plot, below concats and wraps too: widget leaves
/// alone, with or without empty cells. A concat of such children is a panel, which takes one cell
/// of the table around it and is a table of its own for its children.
pub fn widgets_alone<'a>(nodes: impl IntoIterator<Item = &'a proto::Node>) -> bool {
    // The count of the widget leaves, and whether a plot stands among them.
    fn count(node: &proto::Node, leaves: &mut usize, plot: &mut bool) {
        match &node.node {
            Some(Node::Overlay(p)) => count(&p.children[0], leaves, plot),
            Some(Node::Widget(_)) => *leaves += 1,
            Some(Node::Plot(_) | Node::Panel(_) | Node::Flow(_) | Node::Text(_)) => *plot = true,
            Some(Node::Concat(concat)) => {
                (concat.children.iter()).for_each(|child| count(child, leaves, plot));
            }
            Some(Node::Wrap(wrap)) => {
                (wrap.children.iter()).for_each(|child| count(child, leaves, plot));
            }
            Some(Node::Empty(_)) | None => {}
        }
    }
    let (mut leaves, mut plot) = (0, false);
    for node in nodes {
        count(node, &mut leaves, &mut plot);
    }
    leaves > 0 && !plot
}

/// The count of column tracks and of row tracks that the children of `concat` stand in.
fn tracks_of(concat: &proto::Concat) -> [usize; 2] {
    let along = direction(concat);
    let mut extent = [0, 0];
    for child in &concat.children {
        let child = self::extent(child);
        extent[along] += child[along];
        extent[1 - along] = extent[1 - along].max(child[1 - along]);
    }
    // A concat without children holds one track in each direction, as an empty cell does.
    extent.map(|count| count.max(1))
}

/// The count of column tracks and of row tracks that `node` spans in its table. A panel spans
/// one of each, whatever the tracks of its own table.
pub(crate) fn extent(node: &proto::Node) -> [usize; 2] {
    match &node.node {
        Some(Node::Overlay(p)) => extent(&p.children[0]),
        Some(Node::Concat(concat)) if !widgets_alone(&concat.children) => tracks_of(concat),
        _ => [1, 1],
    }
}

/// The place of a node in its table: the column tracks and the row tracks that it spans.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    /// The index of its table, in tree order.
    pub table: usize,
    /// The column tracks and the row tracks that the node spans.
    pub tracks: [Range<usize>; 2],
}

/// The tables of a chart: the place of each node, and the size of each track that a concat or a
/// plot gives.
pub struct Tables {
    /// The place of each node that is not empty, by the path of its node, such as
    /// `root.concat.children[1]`.
    places: HashMap<String, Place>,
    /// The size of each track, by its table, its direction, and its index, with the path of the
    /// first node that gives it: a track with a size, and for a share, its maximum.
    sizes: HashMap<(usize, usize, usize), (proto::Track, String)>,
}

impl Tables {
    /// The place of the node at `path`, such as `root.concat.children[1]`, or `None` for an empty
    /// cell.
    pub fn place(&self, path: &str) -> Option<&Place> {
        self.places.get(path)
    }

    /// The size that the concats and the plots give a track, a track with a size, or `None` when
    /// none gives one, which is a share of weight 1.
    pub fn size(&self, table: usize, direction: usize, index: usize) -> Option<&proto::Track> {
        self.sizes
            .get(&(table, direction, index))
            .map(|(track, _)| track)
    }

    /// Gives a track the size of `track` from the node at `path`: a fixed length takes the largest
    /// of the lengths that it gets and wins over a share, and two different shares, by weight or
    /// by maximum, are a conflict.
    fn give(&mut self, key: (usize, usize, usize), track: proto::Track, path: &str) -> Result<()> {
        use track::Size;
        let Some((known, first)) = self.sizes.get_mut(&key) else {
            self.sizes.insert(key, (track, path.to_string()));
            return Ok(());
        };
        match (&known.size, &track.size) {
            (Some(Size::Length(a)), Some(Size::Length(b))) => {
                known.size = Some(Size::Length(a.max(*b)))
            }
            (Some(Size::Share(_)), Some(Size::Length(_))) => *known = track,
            (Some(Size::Length(_)), Some(Size::Share(_))) => {}
            (Some(Size::Share(_)), Some(Size::Share(_)))
                if size_key(Some(known)) == size_key(Some(&track)) => {}
            (Some(Size::Share(_)), Some(Size::Share(_))) => {
                return Err(ChartError::invalid(
                    path,
                    format!(
                        "`{first}` and `{path}` give {} {} of their table different shares, which is a conflict",
                        tracks_name(key.1),
                        key.2
                    ),
                ));
            }
            (None, _) | (_, None) => unreachable!("a track that a node gives has a size"),
        }
        Ok(())
    }
}

/// A size of a track, equal for sizes that mean one size: a fixed length, or the weight and the
/// maximum of a share.
type SizeKey = (Option<f32>, (f32, Option<f32>));

fn size_key(track: Option<&proto::Track>) -> SizeKey {
    match track.and_then(|track| track.size.as_ref()) {
        Some(track::Size::Length(length)) => (Some(*length), (0.0, None)),
        Some(track::Size::Share(share)) => (None, (*share, track.and_then(|track| track.max))),
        None => (None, (1.0, None)),
    }
}

/// The track of a fixed length.
fn length(length: f32) -> proto::Track {
    proto::Track {
        size: Some(track::Size::Length(length)),
        ..Default::default()
    }
}

/// The tables of `chart`.
pub(crate) fn tables(chart: &Chart) -> Result<Tables> {
    let mut tables = Tables {
        places: HashMap::new(),
        sizes: HashMap::new(),
    };
    let root = chart.root();
    let mut count = 0;
    place(
        root,
        "root",
        0,
        [0, 0],
        extent(root),
        false,
        &mut count,
        &mut tables,
    )?;
    Ok(tables)
}

#[allow(clippy::too_many_arguments)]
fn place(
    node: &proto::Node,
    path: &str,
    table: usize,
    start: [usize; 2],
    span: [usize; 2],
    cell: bool,
    count: &mut usize,
    tables: &mut Tables,
) -> Result<()> {
    let tracks = [start[0]..start[0] + span[0], start[1]..start[1] + span[1]];
    // A widget leaf and a panel take their places as a plot does, and give their tracks no size.
    if !matches!(node.node, Some(Node::Empty(_))) {
        tables.places.insert(
            path.to_string(),
            Place {
                table,
                tracks: tracks.clone(),
            },
        );
    }
    match &node.node {
        Some(Node::Overlay(p)) => {
            place(
                &p.children[0],
                &format!("{path}.overlay.children[0]"),
                table,
                start,
                span,
                cell,
                count,
                tables,
            )?;
            *count += 1;
            place(
                &p.children[1],
                &format!("{path}.overlay.children[1]"),
                *count,
                [0, 0],
                extent(&p.children[1]),
                false,
                count,
                tables,
            )?;
        }
        // A plot that fixes its size fixes its tracks, except in a cell of a wrap, whose sizes
        // come from the wrap.
        Some(Node::Plot(plot)) => {
            for (i, view) in plot.guide_views.iter().enumerate() {
                *count += 1;
                place(
                    view,
                    &format!("{path}.plot.guide_views[{i}]"),
                    *count,
                    [0, 0],
                    extent(view),
                    false,
                    count,
                    tables,
                )?;
            }
            if cell {
                return Ok(());
            }
            for (along, size) in [(0, plot.width), (1, plot.height)] {
                let Some(length) = size else { continue };
                let path = format!("{path}.plot");
                if tracks[along].len() != 1 {
                    return Err(ChartError::invalid(
                        path,
                        format!(
                            "the plot spans {} {}s of its table, so it fixes no one {} length",
                            tracks[along].len(),
                            tracks_name(along),
                            tracks_name(along)
                        ),
                    ));
                }
                tables.give(
                    (table, along, tracks[along].start),
                    self::length(length),
                    &path,
                )?;
            }
        }
        Some(Node::Concat(concat)) => {
            // A panel starts a table of its own, which holds its children.
            let (table, start, span) = match widgets_alone(&concat.children) {
                true => {
                    *count += 1;
                    (*count, [0, 0], tracks_of(concat))
                }
                false => (table, start, span),
            };
            let along = direction(concat);
            let mut offset = start[along];
            for (index, child) in concat.children.iter().enumerate() {
                let child_extent = extent(child);
                let mut child_start = start;
                child_start[along] = offset;
                let mut child_span = span;
                child_span[along] = child_extent[along];
                let track = (concat.tracks.get(index)).filter(|track| track.size.is_some());
                if let Some(track) = track {
                    let path = format!("{path}.concat");
                    if child_extent[along] != 1 {
                        return Err(ChartError::invalid(
                            format!("{path}.tracks[{index}]"),
                            format!(
                                "child {index} spans {} {}s of its table, so its track has no size",
                                child_extent[along],
                                tracks_name(along)
                            ),
                        ));
                    }
                    tables.give((table, along, offset), *track, &path)?;
                }
                let child_path = format!("{path}.concat.children[{index}]");
                place(
                    child,
                    &child_path,
                    table,
                    child_start,
                    child_span,
                    false,
                    count,
                    tables,
                )?;
                offset += child_extent[along];
            }
        }
        Some(
            Node::Panel(proto::Panel { children, .. })
            | Node::Flow(proto::FlowPanel { children, .. }),
        ) => {
            let kind = if matches!(node.node, Some(Node::Panel(_))) {
                "panel"
            } else {
                "flow"
            };
            for (index, child) in children.iter().enumerate() {
                *count += 1;
                place(
                    child,
                    &format!("{path}.{kind}.children[{index}]"),
                    *count,
                    [0, 0],
                    extent(child),
                    false,
                    count,
                    tables,
                )?;
            }
        }
        Some(Node::Wrap(wrap)) => {
            for (index, child) in wrap.children.iter().enumerate() {
                *count += 1;
                let child_path = format!("{path}.wrap.children[{index}]");
                place(
                    child,
                    &child_path,
                    *count,
                    [0, 0],
                    extent(child),
                    true,
                    count,
                    tables,
                )?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// The tracks whose lengths the plots of shared position scales match, and the nodes that declare
/// each match.
pub struct Matches {
    /// The matched tracks, by their table, their direction, and their index.
    pub tracks: BTreeSet<(usize, usize, usize)>,
    /// The owners of the scales whose plots match their lengths, with the direction of each.
    pub owners: BTreeSet<(String, usize)>,
}

/// The matches of the plots of each shared `x`, `y`, and projection whose plots stand in more than
/// one track: along the columns for `x`, along the rows for `y`, and along both for a projection.
/// A shared position scale has one length in every plot, and the geo plots of a shared projection
/// fit one view, so those plots must stand in one track each, and their tracks must have equal
/// sizes.
pub(crate) fn matches(
    tree: &Tree,
    groups: &[ScaleGroup],
    projections: &[ProjectionGroup],
    tables: &Tables,
) -> Result<Matches> {
    let mut matches = Matches {
        tracks: BTreeSet::new(),
        owners: BTreeSet::new(),
    };
    for group in groups {
        let along = match group.channel {
            Channel::X => 0,
            Channel::Y => 1,
            _ => continue,
        };
        let plots: BTreeSet<usize> = group
            .members
            .iter()
            .map(|member| tree.layers[member.layer].plot)
            .collect();
        let shared = format!("`{}`", group.channel.field_name());
        matches.plots(tree, tables, &plots, &group.owner, along, &shared)?;
    }
    for projection in projections {
        let plots: BTreeSet<usize> = projection.plots.iter().copied().collect();
        for along in [0, 1] {
            matches.plots(
                tree,
                tables,
                &plots,
                &projection.owner,
                along,
                "a projection",
            )?;
        }
    }
    Ok(matches)
}

impl Matches {
    /// Matches the tracks along `along` of `plots`, which share what `shared` names and whose
    /// owner is `owner`, when they stand in more than one track.
    fn plots(
        &mut self,
        tree: &Tree,
        tables: &Tables,
        plots: &BTreeSet<usize>,
        owner: &str,
        along: usize,
        shared: &str,
    ) -> Result<()> {
        // The place of a plot is the place of its node, whose path ends before `.plot`.
        let places: Vec<(&str, &Place)> = (plots.iter())
            .filter_map(|plot| {
                let path = tree.plots[*plot].path.as_str();
                Some((path, tables.places.get(path.strip_suffix(".plot")?)?))
            })
            .collect();
        let Some((_, first)) = places.first() else {
            return Ok(());
        };
        if places.iter().all(|(_, place)| {
            place.table == first.table && place.tracks[along] == first.tracks[along]
        }) {
            return Ok(());
        }
        let name = tracks_name(along);
        let mut size: Option<(SizeKey, String)> = None;
        for (path, place) in &places {
            let tracks = &place.tracks[along];
            if tracks.len() != 1 {
                return Err(ChartError::invalid(
                    owner,
                    format!(
                        "the plot `{path}` spans {} {name}s, and the plots that share {shared} across {name}s stand in one {name} each, so they can take one length",
                        tracks.len()
                    ),
                ));
            }
            let declared = size_key(tables.size(place.table, along, tracks.start));
            let label = format!("{name} {} of the table of `{path}`", tracks.start);
            match &size {
                Some((first, first_label)) if *first != declared => {
                    return Err(ChartError::invalid(
                        owner,
                        format!(
                            "the plots that share {shared} stand in {first_label} and {label}, whose sizes differ, so they cannot take one length"
                        ),
                    ));
                }
                Some(_) => {}
                None => size = Some((declared, label)),
            }
            self.tracks.insert((place.table, along, tracks.start));
        }
        self.owners.insert((owner.to_string(), along));
        Ok(())
    }
}
