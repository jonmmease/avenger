//! What a tooltip describes: the instance that a target finds at the pointer.

use std::collections::HashMap;

use avenger_geometry::query::{Metric, Nearest, Query, QueryShape, Relation};
use avenger_geometry::rtree::{GeometryInstance, SceneGraphRTree};
use avenger_scenegraph::marks::mark::MarkInstance;

use super::content::{FieldValues, TooltipField};

/// Where a tooltip stands.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TooltipAnchor {
    /// Beside the instance's drawn edge, with a callout to it, so the tooltip stays still while
    /// the pointer moves over the instance.
    #[default]
    Data,
    /// Below and to the right of the pointer, so the pointer stays in view, for an instance
    /// without one point to point at, such as a region of a geo plot.
    Pointer,
}

/// How a target finds its instance at the pointer.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Strategy {
    Exact,
    Nearest { max_radius: f32, metric: Metric },
}

/// An instance that a tooltip describes, with its row: how the target finds the instance at the
/// pointer and among which marks, where its tooltip stands, and which columns the tooltip shows.
/// Only an instance whose mark has rows is found, since a tooltip describes data.
#[derive(Debug, Clone)]
pub struct InstanceTarget {
    strategy: Strategy,
    marks: Option<Vec<String>>,
    pub(crate) anchor: TooltipAnchor,
    pub(crate) title: Option<TooltipField>,
    pub(crate) fields: Option<Vec<TooltipField>>,
    /// The titles of the columns of a tooltip without fields, by the name of the mark and the
    /// column.
    pub(crate) titles: HashMap<(String, String), String>,
    /// Maps `(mark_name, external_caller_name)` -> `table_column_name`.
    pub(crate) aliases: HashMap<(String, String), String>,
    /// Maps `(mark_name, table_column_name)` -> `external_caller_name`.
    pub(crate) external_names: HashMap<(String, String), String>,
    pub(crate) values: Option<FieldValues>,
    pub(crate) swatch: bool,
    pub(crate) tag: Option<usize>,
    pub(crate) excluded_columns: Vec<String>,
}

impl InstanceTarget {
    /// The topmost instance under the pointer.
    pub fn exact() -> Self {
        Self::of(Strategy::Exact)
    }

    /// The instance nearest the pointer, within `max_radius` pixels of it in the plane.
    pub fn nearest(max_radius: f32) -> Self {
        Self::of(Strategy::Nearest {
            max_radius,
            metric: Metric::Euclidean,
        })
    }

    fn of(strategy: Strategy) -> Self {
        Self {
            strategy,
            marks: None,
            anchor: TooltipAnchor::default(),
            title: None,
            fields: None,
            titles: HashMap::new(),
            aliases: HashMap::new(),
            external_names: HashMap::new(),
            values: None,
            swatch: true,
            tag: None,
            excluded_columns: Vec::new(),
        }
    }

    /// The target, measuring a nearest instance's distance by `metric`, such as along x alone.
    /// An exact target, which measures no distance, ignores it.
    pub fn with_metric(mut self, metric: Metric) -> Self {
        if let Strategy::Nearest { metric: own, .. } = &mut self.strategy {
            *own = metric;
        }
        self
    }

    /// The target, among the instances of the marks named `marks` alone.
    pub fn with_marks(mut self, marks: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.marks = Some(marks.into_iter().map(Into::into).collect());
        self
    }

    pub fn with_anchor(mut self, anchor: TooltipAnchor) -> Self {
        self.anchor = anchor;
        self
    }

    /// The target, with `field`'s value as its tooltip's title: a bold first line, beside a
    /// swatch of the instance's color unless the target is
    /// [`without_swatch`](Self::without_swatch).
    pub fn with_title(mut self, field: impl Into<TooltipField>) -> Self {
        self.title = Some(field.into());
        self
    }

    /// The target, without the swatch of the instance's color beside its tooltip's title, for
    /// marks whose color says nothing about the instance.
    pub fn without_swatch(mut self) -> Self {
        self.swatch = false;
        self
    }

    /// The target, with a row for each of `fields`, in order. Without fields, a tooltip shows a
    /// row for each column of the instance's row.
    pub fn with_fields(
        mut self,
        fields: impl IntoIterator<Item = impl Into<TooltipField>>,
    ) -> Self {
        self.fields = Some(fields.into_iter().map(Into::into).collect());
        self
    }

    /// The target, whose tooltip without fields titles a column of a mark by `titles`, each the
    /// name of a mark, the name of its column, and the title, such as the title that the column's
    /// axis shows. A column without a title is titled by its name.
    pub fn with_titles(
        mut self,
        titles: impl IntoIterator<Item = (String, String, String)>,
    ) -> Self {
        self.titles = (titles.into_iter())
            .map(|(mark, column, title)| ((mark, column), title))
            .collect();
        self
    }

    /// Maps table columns of a mark to their caller/external field names: each entry is
    /// `(mark_name, table_column_name, external_name)`.
    pub fn with_column_aliases(
        mut self,
        aliases: impl IntoIterator<Item = (String, String, String)>,
    ) -> Self {
        for (mark, table_col, external) in aliases {
            self.external_names
                .insert((mark.clone(), table_col.clone()), external.clone());
            self.aliases.entry((mark, external)).or_insert(table_col);
        }
        self
    }

    /// Resolves a caller/external column name on `mark` to its Arrow table column name, or
    /// returns `name` unchanged when no alias matches.
    pub fn resolve_column<'a>(&'a self, mark: &str, name: &'a str) -> &'a str {
        super::content::resolve_column(&self.aliases, mark, name)
    }

    /// The target, whose fields' labels bind the values that `values` gives for a row, such as
    /// the parts of a struct, where it gives any.
    pub fn with_values(mut self, values: FieldValues) -> Self {
        self.values = Some(values);
        self
    }

    /// Associates a host-defined tag (such as a custom tooltip slot index) with this target.
    pub fn with_tag(mut self, tag: usize) -> Self {
        self.tag = Some(tag);
        self
    }

    /// Returns the host-defined tag attached via [`Self::with_tag`], if any.
    pub fn tag(&self) -> Option<usize> {
        self.tag
    }

    /// Excludes capture-only internal columns from default tooltip row inference.
    pub fn with_excluded_columns(
        mut self,
        columns: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.excluded_columns = columns.into_iter().map(Into::into).collect();
        self
    }

    /// The instance that the target finds at `pointer` in `tree`.
    pub(crate) fn find<'t>(
        &self,
        tree: &'t SceneGraphRTree,
        pointer: [f32; 2],
    ) -> Option<std::borrow::Cow<'t, GeometryInstance>> {
        let keep = |mark: &MarkInstance| {
            mark.instance_index.is_some()
                && tree.data().rows(&mark.name).is_some()
                && (self.marks.as_ref()).is_none_or(|marks| marks.contains(&mark.name))
        };
        match self.strategy {
            Strategy::Exact => {
                let query = Query::new(QueryShape::Point(pointer), Relation::Intersects)
                    .filter(keep)
                    .limit(1);
                tree.query(&query).into_iter().next()
            }
            Strategy::Nearest { max_radius, metric } => {
                let nearest = Nearest::new(pointer, max_radius)
                    .metric(metric)
                    .filter(keep);
                tree.nearest(nearest)
                    .next()
                    .map(|neighbor| neighbor.instance)
            }
        }
    }
}
