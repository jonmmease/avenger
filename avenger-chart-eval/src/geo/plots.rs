//! Geo plots. When the evaluator prepares a chart, each group of geo plots that share a projection
//! builds its projection from the spec of its first plot, the summary of what it fits, and the
//! inset of its fit, the largest reach of its marks past their places. At each size, the group
//! fits its projection to its plots less the inset, and each plot draws its sphere, its tiles, the
//! lines of its graticule, and its marks through the fitted projector.

use std::{collections::BTreeMap, sync::Arc};

use arrow::{
    array::{Array, ArrayRef, AsArray},
    compute::cast,
    datatypes::{DataType, Float32Type, Float64Type},
    record_batch::RecordBatch,
};
use avenger_chart::{
    layer::{LayerRef, MarkType},
    proto::{
        self, encoding, geo_layer, option_value, projection as spec_projection, spherical_clip,
        Channel, ProjectionType,
    },
    resolve::ProjectionGroup,
};
use avenger_coords::{pieces, GeoProjection, PlotCoords, PlotProjection};
use avenger_geo::{
    paths::row_parts, projections as p, FitSummary, PanMode, Projection, ProjectionImpl, Projector,
    RegionFrame, SphericalClip, Surface, View,
};
use avenger_guides::GuideSide;
use avenger_guides_geo::{
    geometry_marks, make_sphere_marks, GeoFrame, GeometryStyle, Graticule, GraticuleConfig,
    GraticuleStyle, SphereStyle, TileLayer, TileSource,
};
use avenger_image::ImageResolver;
use avenger_scenegraph::marks::{group::SceneGroup, mark::SceneMark, symbol::SceneSymbolMark};
use avenger_style::{ComputedStyle, Property};
use geo_traits::to_geo::ToGeoGeometry;
use geo_types::{Geometry, LineString, MultiLineString, MultiPoint, MultiPolygon, Point, Polygon};
use geoarrow_array::{array::from_arrow_array, GeoArrowArray};

use super::{GeoGuide, GeoInputs, Located, ProjectionNavigation, ProjectionView};
use crate::{
    encode::{numbers, LayerRows, Result},
    guides::{paint_color, text_color, visible},
    marks::{
        font_family, font_weight, image_mark, path_mark, pattern_fills, row_patterns, shape_names,
        shapes, stroke_cap, stroke_join, symbol_mark, text_mark, Drawn, TextFormat,
    },
    polyline::{polyline, rule_lines, series_lines, series_trails, Polyline},
    reach::Reach,
    state::Fit,
    style::number as style_number,
    EvalError, EvalWarning,
};

fn geo_error(error: impl std::fmt::Display) -> EvalError {
    EvalError::Geo(error.to_string())
}

/// The steps between the points of a parallel or of the edge of a box at one latitude, in
/// degrees, which the projection resamples.
const PARALLEL_STEP: f64 = 1.0;

/// The geo plots of a chart, prepared without a size.
pub(crate) struct GeoPlots {
    groups: Vec<GeoGroup>,
    /// The geo plots, by their position in `Tree::plots`.
    plots: BTreeMap<usize, GeoPlot>,
}

/// The views and the carried fits of the projections of a chart's geo plots, which the state of an
/// evaluation keeps across preparations.
#[derive(Default)]
pub(crate) struct ProjectionState {
    /// The view of each projection group that has one, by its position in
    /// `Resolved::projections`.
    pub(crate) views: BTreeMap<usize, GeoView>,
    /// The fit and the summary of the old chart that an update carried to each projection group,
    /// `Keep` or `Extend`, by group.
    pub(crate) carried: BTreeMap<usize, (Fit, FitSummary)>,
}

/// The view of a group of geo plots, such as a pan or a zoom: the projection that it shows, the
/// size of the plots when it last showed, and the fitted view at that size. As the plots resize,
/// the view keeps its rotation, and scales and moves with the fitted view.
#[derive(Clone)]
pub(crate) struct GeoView {
    view: ProjectionView,
    /// The fitted view of the plots when the view last showed, or `None` for a view that an
    /// update carried, which takes the first fit of the new chart as its own.
    fitted: Option<View>,
    /// The rotation and the view of the fitted projection that the view started from.
    start: ([f64; 3], View),
}

impl GeoView {
    /// The projection that the view shows.
    fn projection(&self) -> &Projection {
        let ProjectionView::Geo(projection) = &self.view;
        projection
    }

    /// Whether a navigation moved the view from the fitted projection that it started from. An
    /// evaluation drops a view that did not move, such as the view of a press without a drag, so
    /// the projection fits again.
    fn moved(&self) -> bool {
        let projection = self.projection();
        (projection.rotate, projection.view) != (self.start.0, Some(self.start.1))
    }

    /// Scales and moves the view with the fitted view of its plots, `fitted`: the
    /// places that the fitted view draws at a point of the plots, the view draws at the point that
    /// scales with the fitted view.
    fn resize(&mut self, fitted: &Projection) {
        let Some(new) = fitted.view else {
            return;
        };
        let Some(old) = self.fitted.replace(new) else {
            return;
        };
        if new == old {
            return;
        }
        // Keep the press origin in the same coordinates as the displayed
        // view. Changing cards alone must not count as navigation.
        let ProjectionView::Geo(projection) = &mut self.view;
        let ratio = new.scale / old.scale;
        for view in projection.view.iter_mut().chain([&mut self.start.1]) {
            if *view == old {
                *view = new;
                continue;
            }
            view.scale *= ratio;
            view.translate = [0, 1].map(|axis| {
                new.translate[axis] + (view.translate[axis] - old.translate[axis]) * ratio
            });
        }
    }

    /// The view as an update carries it to a new chart, which takes the new fit as its own.
    pub(crate) fn carried(&self) -> Self {
        Self {
            view: self.view.clone(),
            fitted: None,
            start: self.start,
        }
    }
}

/// The geo plots that share a projection.
struct GeoGroup {
    plots: Vec<usize>,
    /// Whether the group fits the data of its layers, so an update can carry its fit.
    fits_data: bool,
    /// The navigation of the spec of the group's first plot.
    navigation: proto::GeoNavigation,
    /// The projection of the spec, without a view.
    projection: Projection,
    summary: FitSummary,
    /// The largest reach of the marks of the group past their places, toward the left, the
    /// right, the top, and the bottom, by which the fit insets the plot.
    inset: Reach,
    /// Whether the group fits a box or its data, whose projections run past the plot, so its plots
    /// clip to their rectangles. A group that fits the whole sphere fits inside its plots.
    clipped: bool,
}

/// A geo plot, prepared without a size.
struct GeoPlot {
    path: String,
    guide: GeoGuide,
    graticule: Option<Graticule>,
    /// Whether the plot labels its graticule on its rectangle, so its projector clips to it.
    rectangle: bool,
    sphere: Option<SphereStyle>,
    tiles: Option<proto::TileLayer>,
    /// The tile layer, from the tiles of the spec and the image resolver of the host.
    layer: Option<TileLayer>,
}

/// A geo plot at a size: its fitted projection and projector, in the plot's frame.
pub(crate) struct GeoFit {
    /// The fitted projection with its projector at the plot's size.
    projection: Arc<GeoProjection>,
    size: [f32; 2],
    clip: bool,
}

/// The spec of the geo plot at `plot` of `inputs`.
fn spec<'a>(inputs: &GeoInputs<'a>, plot: usize) -> Option<&'a proto::Geo> {
    match inputs.resolved.tree.plots[plot].plot.coord.as_ref()? {
        proto::plot::Coord::Geo(geo) => geo.options.as_ref(),
        _ => None,
    }
}

/// The fit of a spec.
fn fit(spec: &proto::Geo) -> Option<&spec_projection::Fit> {
    spec.projection.as_ref()?.fit.as_ref()
}

impl GeoPlots {
    /// The geo plots of the chart and the projection of each group of them, from the rows of
    /// their layers, `layer_rows`, with the reach of `reach`.
    pub(crate) fn prepare<'r>(
        inputs: &GeoInputs,
        layer_rows: impl Fn(usize) -> LayerRows<'r>,
        reach: &[Option<Vec<Reach>>],
        state: &ProjectionState,
    ) -> Result<Self> {
        let tree = &inputs.resolved.tree;
        let mut groups = Vec::new();
        let mut plots = BTreeMap::new();
        for (index, group) in inputs.resolved.projections.iter().enumerate() {
            let spec = group.spec;
            let projection = projection(spec)?;
            let layers: Vec<usize> = (group.plots.iter())
                .flat_map(|plot| tree.plots[*plot].layers.clone())
                .collect();
            let fit = fit(spec);
            let clipped = !matches!(fit, Some(spec_projection::Fit::WholeSphere(_)));
            let mut summary = FitSummary::default();
            let mut inset = [0.0_f32; 4];
            let fits_data = matches!(fit, None | Some(spec_projection::Fit::Data(_)));
            for layer in &layers {
                let rows = layer_rows(*layer);
                if fits_data {
                    summary = summary.merge(&layer_summary(&projection, &rows)?);
                }
                let reach = match rows.mark.mark_type() {
                    MarkType::Shape => point_reach(&rows)?,
                    _ => {
                        (reach[*layer].as_ref()).map(|reach| reach.iter().fold([0.0; 4], max_reach))
                    }
                };
                if let Some(reach) = reach {
                    inset = max_reach(inset, &reach);
                }
            }
            // A carried fit replaces or extends the summary of the data.
            let summary = match (fits_data, state.carried.get(&index)) {
                (true, Some((Fit::Keep, old))) => *old,
                (true, Some((Fit::Extend, old))) => old.merge(&summary),
                _ => summary,
            };
            let summary = group_summary(&projection, fit, summary)?;
            let geo_group = GeoGroup {
                plots: group.plots.clone(),
                fits_data,
                navigation: spec.navigation.unwrap_or_default(),
                projection,
                summary,
                inset,
                clipped,
            };
            for plot in &group.plots {
                let geo = geo_group.plot(inputs, group, *plot)?;
                plots.insert(*plot, geo);
            }
            groups.push(geo_group);
        }
        Ok(Self { groups, plots })
    }

    /// Loads the tiles of the geo plots through `resolver`.
    pub(crate) fn set_image_resolver(&mut self, resolver: Arc<dyn ImageResolver>) -> Result<()> {
        for plot in self.plots.values_mut() {
            let Some(tiles) = &plot.tiles else {
                continue;
            };
            let zoom = |zoom: Option<u32>, default: u8| zoom.map_or(default, |zoom| zoom as u8);
            let mut source = TileSource::new(tiles.url_template.clone(), resolver.clone())
                .and_then(|source| {
                    source.with_zooms(zoom(tiles.min_zoom, 0)..=zoom(tiles.max_zoom, 19))
                })
                .map_err(geo_error)?;
            if let Some(size) = tiles.tile_size {
                source = source.with_tile_size(size);
            }
            plot.layer = Some(TileLayer::new(source));
        }
        Ok(())
    }

    /// What the layout keeps for the geo plot `plot`.
    pub(crate) fn guide(&self, plot: usize) -> Option<&GeoGuide> {
        self.plots.get(&plot).map(|geo| &geo.guide)
    }

    /// The projection group of the geo plot `plot`.
    pub(crate) fn group_of(&self, plot: usize) -> Option<usize> {
        (self.groups.iter()).position(|group| group.plots.contains(&plot))
    }

    /// The summary of the data of the projection group `group`, when it fits its data, which an
    /// update carries.
    pub(crate) fn data_summary(&self, group: usize) -> Option<FitSummary> {
        let group = self.groups.get(group)?;
        group.fits_data.then_some(group.summary)
    }

    /// The fitted projection of the geo plot `plot` at `size`, without its view, which a
    /// navigation returns to.
    pub(crate) fn home(&self, plot: usize, size: [f32; 2]) -> Option<ProjectionView> {
        let (projection, _) = self.groups[self.group_of(plot)?].fit(size).ok()?;
        Some(ProjectionView::Geo(projection))
    }

    /// The view of the projection of the geo plot `plot` in `state`, to move. A projection without
    /// a view takes its fitted projection at `size` as its view, and the next evaluation drops a
    /// view that still shows that projection.
    pub(crate) fn view_mut<'s>(
        &self,
        state: &'s mut ProjectionState,
        plot: usize,
        size: [f32; 2],
    ) -> Option<&'s mut ProjectionView> {
        let index = self.group_of(plot)?;
        let view = match state.views.entry(index) {
            std::collections::btree_map::Entry::Occupied(view) => {
                let view = view.into_mut();
                view.resize(&self.groups[index].fit(size).ok()?.0);
                view
            }
            std::collections::btree_map::Entry::Vacant(entry) => {
                let (projection, _) = self.groups[index].fit(size).ok()?;
                let fitted = projection.view?;
                entry.insert(GeoView {
                    start: (projection.rotate, fitted),
                    view: ProjectionView::Geo(projection),
                    fitted: Some(fitted),
                })
            }
        };
        Some(&mut view.view)
    }

    /// The view of the projection of the geo plot `plot` in `state`, when it has one.
    pub(crate) fn view(
        &self,
        state: &ProjectionState,
        plot: usize,
        size: [f32; 2],
    ) -> Option<ProjectionView> {
        let index = self.group_of(plot)?;
        let mut local = state.views.get(&index)?.clone();
        local.resize(&self.groups[index].fit(size).ok()?.0);
        Some(local.view)
    }

    /// Removes the view of the projection of the geo plot `plot` from `state`.
    pub(crate) fn clear_view(&self, state: &mut ProjectionState, plot: usize) {
        if let Some(index) = self.group_of(plot) {
            state.views.remove(&index);
        }
    }

    /// The pan mode of the spec of the geo plot `plot` or the projection's own, and the zoom
    /// limits of its spec as scales of the view, from the scale of the fitted projection at `size`.
    pub(crate) fn navigation(&self, plot: usize, size: [f32; 2]) -> Option<ProjectionNavigation> {
        let group = &self.groups[self.group_of(plot)?];
        let navigation = &group.navigation;
        let pan_mode = match proto::PanMode::try_from(navigation.pan_mode) {
            Ok(proto::PanMode::Translate) => PanMode::Translate,
            Ok(proto::PanMode::Longitude) => PanMode::Longitude,
            Ok(proto::PanMode::Sphere) => PanMode::Sphere,
            Ok(proto::PanMode::Unspecified) | Err(_) => group.projection.pan_mode(),
        };
        let fitted = group.fit(size).ok()?.0.view?.scale;
        Some(ProjectionNavigation::Geo {
            pan_mode,
            min_scale: navigation.min_zoom.map(|zoom| zoom * fitted),
            max_scale: navigation.max_zoom.map(|zoom| zoom * fitted),
        })
    }

    /// Fit a shared geographic domain to each visible plot. Plots in
    /// different component boxes can have different sizes and clip extents.
    pub(crate) fn fit(
        &self,
        sizes: &[Option<[f32; 2]>],
        state: &mut ProjectionState,
        warnings: &mut Vec<EvalWarning>,
    ) -> Result<BTreeMap<usize, GeoFit>> {
        state.views.retain(|_, view| view.moved());
        let mut fits = BTreeMap::new();
        for (index, group) in self.groups.iter().enumerate() {
            let mut cached = None;
            let mut first = true;
            for plot in &group.plots {
                let Some(size) = sizes[*plot] else { continue };
                // Adjacent coordinated plots usually have the same dimensions.
                if cached
                    .as_ref()
                    .is_none_or(|(previous, _)| *previous != size)
                {
                    cached = Some((size, group.fit(size)?));
                }
                let (_, (fitted, fits_inset)) = cached.as_ref().unwrap();
                // Keep the shared view in the first visible plot's coordinates.
                // Adapting a second card must not repeatedly round-trip that view.
                let shown = state.views.get_mut(&index).map(|view| {
                    if first {
                        view.resize(fitted);
                    }
                    if view.fitted == fitted.view {
                        return view.projection().clone();
                    }
                    let mut local = view.clone();
                    local.resize(fitted);
                    local.projection().clone()
                });
                first = false;
                let geo = &self.plots[plot];
                if !*fits_inset {
                    warnings.push(EvalWarning::Fit {
                        path: geo.path.clone(),
                        reason: "the plot is too small for its marks, so they reach past its edges"
                            .to_string(),
                    });
                }
                // A view can show places past the plot, so the plot clips to its rectangle.
                let clip = group.clipped || geo.rectangle || shown.is_some();
                let mut projection = shown.unwrap_or_else(|| fitted.clone());
                if clip {
                    projection.clip_extent =
                        Some([[0.0, 0.0], [f64::from(size[0]), f64::from(size[1])]]);
                }
                let projector = projection.build().map_err(geo_error)?;
                fits.insert(
                    *plot,
                    GeoFit {
                        projection: Arc::new(GeoProjection::new(projector, size)),
                        size,
                        clip,
                    },
                );
            }
        }
        Ok(fits)
    }

    /// What the geo plot `plot` draws behind its data at `fit`: its sphere, its tiles, and the
    /// lines of its graticule. A plot with tiles and no image resolver draws without its tiles,
    /// with a warning.
    pub(crate) fn backdrop(
        &self,
        plot: usize,
        fit: &GeoFit,
        warnings: &mut Vec<EvalWarning>,
    ) -> Result<Vec<SceneMark>> {
        let geo = &self.plots[&plot];
        let mut marks = Vec::new();
        if let Some(style) = &geo.sphere {
            marks.push(
                SceneGroup {
                    interactive: Some(false),
                    ..make_sphere_marks(fit.projector(), style)
                }
                .into(),
            );
        }
        match (&geo.tiles, &geo.layer) {
            (Some(_), Some(layer)) => {
                let zoom = layer.source().zoom(fit.projector());
                marks.push(
                    layer
                        .group(fit.projector(), zoom)
                        .map_err(geo_error)?
                        .into(),
                );
            }
            (Some(_), None) => warnings.push(EvalWarning::NotDrawn {
                path: geo.path.clone(),
                reason:
                    "the plot's tiles load through an image resolver, which the evaluator does \
                         not have, so the plot draws without them"
                        .to_string(),
            }),
            (None, _) => {}
        }
        if let Some(graticule) = &geo.graticule {
            marks.push(graticule.view(fit.projector(), fit.size).lines().into());
        }
        Ok(marks)
    }

    /// The labels of the graticule of the geo plot `plot` at `fit` on `side`, in the slab with the
    /// rectangle `slot`.
    pub(crate) fn labels(
        &self,
        plot: usize,
        fit: &GeoFit,
        side: GuideSide,
        slot: [f32; 4],
    ) -> Option<SceneGroup> {
        let graticule = self.plots.get(&plot)?.graticule.as_ref()?;
        let part = graticule.view(fit.projector(), fit.size).part(side)?;
        Some(SceneGroup {
            origin: graticule.origin(side, slot),
            ..part
        })
    }
}

impl GeoGroup {
    /// The projection fitted to plots of `size` less the inset, and whether the inset leaves the
    /// plots an area. A plot without one fits its whole rectangle.
    fn fit(&self, size: [f32; 2]) -> Result<(Projection, bool)> {
        let [width, height] = size.map(|value| f64::from(value).max(1e-6));
        let [left, right, top, bottom] = self.inset.map(f64::from);
        let inset = [[left, top], [width - right, height - bottom]];
        let fits = inset[1][0] > inset[0][0] && inset[1][1] > inset[0][1];
        let range = match fits {
            true => inset,
            false => [[0.0, 0.0], [width, height]],
        };
        let mut projection = self.projection.clone();
        projection.fit(range, &self.summary).map_err(geo_error)?;
        Ok((projection, fits))
    }

    /// The geo plot `plot` of the group `group`, prepared with the group's projection and
    /// summary, which give its aspect and its graticule, and the computed styles of its nodes.
    fn plot(&self, inputs: &GeoInputs, group: &ProjectionGroup, plot: usize) -> Result<GeoPlot> {
        let plot_ref = &inputs.resolved.tree.plots[plot];
        let spec = spec(inputs, plot).unwrap_or(group.spec);
        // The aspect of what the projection fits, which the layout keeps for `aspect-ratio: auto`.
        let aspect = self.summary.aspect().map(|aspect| aspect as f32);
        let nodes = inputs.nodes.plot(&plot_ref.path);
        let styles = inputs.styles;
        let (graticule, rectangle, labels) = match (crate::geo::graticule(spec), &nodes.graticule) {
            (Some(spec), Some(graticule_nodes)) => {
                let config = graticule_config(
                    spec,
                    self.clipped,
                    &styles[graticule_nodes.grid],
                    &styles[graticule_nodes.label],
                );
                let rectangle = config.frame == GeoFrame::Rectangle;
                let sides = config.label_sides.clone();
                let graticule =
                    Graticule::new(&self.projection, &self.summary, &config, inputs.engine)
                        .map_err(geo_error)?;
                let labels = (sides.into_iter())
                    .map(|side| (side, graticule.view_extent(side)))
                    .filter(|(_, extent)| extent.thickness > 0.0)
                    .collect();
                (Some(graticule), rectangle, labels)
            }
            _ => (None, false, Vec::new()),
        };
        // A plot draws its sphere from the computed style of its `sphere`, unless it hides it.
        let sphere = (nodes.sphere.filter(|_| crate::geo::draws_sphere(spec)))
            .map(|node| &styles[node])
            .filter(|style| !style.is_hidden())
            .map(sphere_style);
        Ok(GeoPlot {
            path: plot_ref.path.clone(),
            guide: GeoGuide { aspect, labels },
            graticule,
            rectangle,
            sphere,
            tiles: spec.tiles.clone(),
            layer: None,
        })
    }
}

/// Cached base symbol mark for an orthogonal geo layer (unrotated cylindrical or planar).
///
/// Reuses the projected vertex buffer across `PanMode::Translate` affine deltas and
/// `PanMode::Longitude` periodic antimeridian wraps.
#[derive(Clone, Debug)]
pub(crate) struct CachedGeoSymbolLayer {
    mark: SceneSymbolMark,
    x_scale: avenger_scales::scales::ConfiguredScale,
    y_scale: avenger_scales::scales::ConfiguredScale,
    rows: RecordBatch,
    selection_revision: u64,
}

/// How a `GeoRasterMark` places its shaded texture onto the target geo plot.
pub(crate) enum GeoRasterPlacement {
    /// Raster projection matches the plot's orthogonal projection (unrotated cylindrical or
    /// planar): emit a pixel-aligned `SceneImageMark` (splitting horizontally into 2 cropped
    /// images if straddling the antimeridian cut under `PanMode::Longitude`).
    DirectOrthogonal {
        scales: [avenger_scales::scales::ConfiguredScale; 2],
        wrap_center_deg: Option<f64>,
    },
    /// Raster projection differs from the plot projection, or the plot is non-orthogonal/rotated.
    /// Stage 5 fills this arm using `avenger_geo::tiles::TileMesher` + `SceneMeshImageMark`.
    Reproject { source_projection: String },
}

fn orthogonal_projection_name(kind: avenger_geo::OrthogonalProjectionKind) -> &'static str {
    use avenger_geo::OrthogonalProjectionKind;
    match kind {
        OrthogonalProjectionKind::Equirectangular => "equirectangular",
        OrthogonalProjectionKind::Mercator => "mercator",
        OrthogonalProjectionKind::Miller => "miller",
        OrthogonalProjectionKind::CylindricalEqualArea { .. } => "cylindrical_equal_area",
    }
}

impl GeoFit {
    /// Resolves whether a geo raster with optional `coord` can render via direct orthogonal
    /// placement or requires reprojection.
    pub(crate) fn raster_placement(
        &self,
        coord: Option<&avenger_chart::raster::GeoRasterCoordInfo>,
    ) -> GeoRasterPlacement {
        let Some(ortho) = self.projection.projector().orthogonal() else {
            return GeoRasterPlacement::Reproject {
                source_projection: coord
                    .map(|c| c.projection.clone())
                    .unwrap_or_else(|| "unspecified".to_string()),
            };
        };
        let (plot_proj, wrap_center_deg) = match ortho.surface {
            avenger_geo::OrthogonalSurface::Spherical {
                kind,
                rotate_lon_deg,
            } => (orthogonal_projection_name(kind), Some(-rotate_lon_deg)),
            avenger_geo::OrthogonalSurface::Planar { .. } => ("identity", None),
        };
        let matches_plot = match coord {
            None => true,
            Some(c) => c.kind == "orthogonal" && c.projection == plot_proj,
        };
        if matches_plot {
            GeoRasterPlacement::DirectOrthogonal {
                scales: avenger_coords::orthogonal_geo_scales(&ortho, self.size),
                wrap_center_deg,
            }
        } else {
            GeoRasterPlacement::Reproject {
                source_projection: coord.map(|c| c.projection.clone()).unwrap_or_default(),
            }
        }
    }

    /// Whether the plot clips its marks to its rectangle, because it fits a box or its data, or
    /// its graticule labels the rectangle.
    pub(crate) fn clip(&self) -> bool {
        self.clip
    }

    /// Whether this plot uses separable orthogonal scales that support cached GPU adjustments.
    pub(crate) fn is_orthogonal(&self) -> bool {
        self.projection.projector().orthogonal().is_some()
    }

    /// The separable pixel-output `[x_scale, y_scale]` for an orthogonal geo plot.
    pub(crate) fn orthogonal_scales(&self) -> Option<[avenger_scales::scales::ConfiguredScale; 2]> {
        let ortho = self.projection.projector().orthogonal()?;
        Some(avenger_coords::orthogonal_geo_scales(&ortho, self.size))
    }

    /// The fitted projector of the plot.
    fn projector(&self) -> &Projector {
        self.projection.projector()
    }

    /// The plot's coordinates: separable pixel-output scales on [`OrthogonalGeoProjection`]
    /// for unrotated cylindrical and planar projections, or [`GeoProjection`] without scales
    /// otherwise.
    pub(crate) fn coords(&self) -> PlotCoords {
        avenger_coords::geo_coords(self.projection.clone(), self.size)
    }

    /// The rows of a mark at places that the projection's clip keeps, with their projected
    /// places, or `None` for a mark that projects as it draws, such as a line.
    pub(crate) fn locate(&self, rows: &LayerRows) -> Result<Option<Located>> {
        if !matches!(
            rows.mark.mark_type(),
            MarkType::Symbol | MarkType::Text | MarkType::Image | MarkType::Path
        ) {
            return Ok(None);
        }
        let Some((lon, lat)) = places(rows)? else {
            return Ok(None);
        };
        let mut kept = Vec::with_capacity(rows.len());
        let (mut x, mut y) = (
            Vec::with_capacity(rows.len()),
            Vec::with_capacity(rows.len()),
        );
        for row in 0..rows.len() {
            if let Some([px, py]) = project_point(self.projector(), lon[row], lat[row]) {
                kept.push(row as u32);
                x.push(px);
                y.push(py);
            }
        }
        Ok(Some((kept, [x, y])))
    }
}

fn adjustment_in_bounds(adj: avenger_common::types::LinearScaleAdjustment) -> bool {
    let s = adj.scale.abs();
    adj.scale.is_finite()
        && adj.offset.is_finite()
        && (1e-4..=1e4).contains(&s)
        && adj.offset.abs() <= 1e6
}

fn slice_masks(
    masks: &BTreeMap<Channel, Vec<Vec<bool>>>,
    kept: &[u32],
) -> BTreeMap<Channel, Vec<Vec<bool>>> {
    masks
        .iter()
        .map(|(ch, ch_masks)| {
            let sliced = ch_masks
                .iter()
                .map(|mask| kept.iter().map(|&idx| mask[idx as usize]).collect())
                .collect();
            (*ch, sliced)
        })
        .collect()
}

/// Evaluate or reuse a cached `SceneSymbolMark` on an orthogonal geo plot.
pub(crate) fn symbols_cached(
    rows: &LayerRows,
    fit: &GeoFit,
    cache: &mut Option<CachedGeoSymbolLayer>,
    selection_revision: u64,
) -> Result<Vec<Drawn>> {
    use avenger_common::value::ScalarOrArray;
    use avenger_scales::scales::geo::{LongitudeScale, MERCATOR_MAX_LAT};

    let Some([cur_x, cur_y]) = fit.orthogonal_scales() else {
        *cache = None;
        let located = fit.locate(rows)?;
        let (table, points, masks) = match located {
            Some((kept, pts)) => {
                if kept.len() != rows.len() {
                    (rows.rows(&kept)?, pts, slice_masks(&rows.masks, &kept))
                } else {
                    (rows.table.clone(), pts, rows.masks.clone())
                }
            }
            None => (rows.table.clone(), [Vec::new(), Vec::new()], rows.masks.clone()),
        };
        let owned_rows = LayerRows {
            table,
            canvas: rows.canvas,
            chart: rows.chart,
            layer: rows.layer,
            mark: rows.mark,
            style: rows.style,
            styles: rows.styles,
            node: rows.node,
            variants: rows.variants,
            partition: rows.partition,
            scales: rows.scales.clone(),
            masks,
            kinds: rows.kinds.clone(),
            engine: rows.engine,
            size: rows.size,
            name: rows.name.clone(),
        };
        return marks(
            &owned_rows,
            &geo_layer::Mark::Symbol(proto::GeoSymbolMark::default()),
            fit,
            Some(points),
        );
    };

    if let Some(cached) = cache.as_ref() {
        if cached.selection_revision == selection_revision {
            let x_res = if cached.x_scale.scale_impl.scale_type() == "longitude"
                && cur_x.scale_impl.scale_type() == "longitude"
            {
                LongitudeScale::adjust_wrapped(&cached.x_scale, &cur_x).ok()
            } else {
                cached.x_scale.adjust(&cur_x).ok().map(|adj| (adj, None))
            };
            let y_res = cached.y_scale.adjust(&cur_y).ok();
            if let (Some((x_adj, x_wrap)), Some(y_adj)) = (x_res, y_res) {
                if adjustment_in_bounds(x_adj) && adjustment_in_bounds(y_adj) {
                    let mut mark = cached.mark.clone();
                    mark.clip = fit.clip();
                    mark.x_adjustment = if x_adj.scale == 1.0 && x_adj.offset == 0.0 {
                        None
                    } else {
                        Some(x_adj)
                    };
                    mark.y_adjustment = if y_adj.scale == 1.0 && y_adj.offset == 0.0 {
                        None
                    } else {
                        Some(y_adj)
                    };
                    mark.x_wrap = x_wrap;
                    return Ok(vec![Drawn {
                        paint_rows: crate::marks::PaintRows::All,
                        mark: mark.into(),
                        rows: cached.rows.clone(),
                    }]);
                }
            }
        }
    }

    let Some((lon_arr, lat_arr)) = places_arrays(rows)? else {
        *cache = None;
        return Ok(vec![Drawn {
            paint_rows: crate::marks::PaintRows::All,
            mark: symbol_mark(
                rows,
                ScalarOrArray::new_array(Vec::new()),
                ScalarOrArray::new_array(Vec::new()),
            )?
            .into(),
            rows: rows.table.clone(),
        }]);
    };

    let xs = cur_x.scale(&lon_arr)?;
    let ys = cur_y.scale(&lat_arr)?;
    let xs_f32 = xs.as_primitive::<Float32Type>();
    let ys_f32 = ys.as_primitive::<Float32Type>();
    let is_mercator = cur_y.scale_impl.scale_type() == "mercator_lat";
    let lat_f64 = is_mercator
        .then(|| cast(&lat_arr, &DataType::Float64))
        .transpose()?;
    let lat_vals = lat_f64
        .as_ref()
        .map(|arr| arr.as_primitive::<Float64Type>());

    let len = rows.len();
    let row_ok = |i: usize| {
        if !xs_f32.is_valid(i) || !ys_f32.is_valid(i) {
            return false;
        }
        let (x, y) = (xs_f32.value(i), ys_f32.value(i));
        if !x.is_finite() || !y.is_finite() {
            return false;
        }
        if let Some(lv) = lat_vals {
            if lv.value(i).abs() > MERCATOR_MAX_LAT {
                return false;
            }
        }
        true
    };

    let all_ok = (0..len).all(row_ok);
    let (filtered_table, x_vec, y_vec, kept_indices) = if all_ok {
        (
            rows.table.clone(),
            xs_f32.values().to_vec(),
            ys_f32.values().to_vec(),
            None,
        )
    } else {
        let mut kept = Vec::with_capacity(len);
        let mut x_vec = Vec::with_capacity(len);
        let mut y_vec = Vec::with_capacity(len);
        for i in 0..len {
            if row_ok(i) {
                kept.push(i as u32);
                x_vec.push(xs_f32.value(i));
                y_vec.push(ys_f32.value(i));
            }
        }
        let table = rows.rows(&kept)?;
        (table, x_vec, y_vec, Some(kept))
    };

    let filtered_rows = kept_indices.as_deref().map(|kept| LayerRows {
        table: filtered_table.clone(),
        canvas: rows.canvas,
        chart: rows.chart,
        layer: rows.layer,
        mark: rows.mark,
        style: rows.style,
        styles: rows.styles,
        node: rows.node,
        variants: rows.variants,
        partition: rows.partition,
        scales: rows.scales.clone(),
        masks: slice_masks(&rows.masks, kept),
        kinds: rows.kinds.clone(),
        engine: rows.engine,
        size: rows.size,
        name: rows.name.clone(),
    });
    let build_rows = filtered_rows.as_ref().unwrap_or(rows);
    let mut mark = symbol_mark(
        build_rows,
        ScalarOrArray::new_array(x_vec),
        ScalarOrArray::new_array(y_vec),
    )?;
    mark.clip = fit.clip();

    *cache = Some(CachedGeoSymbolLayer {
        mark: mark.clone(),
        x_scale: cur_x,
        y_scale: cur_y,
        rows: filtered_table.clone(),
        selection_revision,
    });
    Ok(vec![Drawn {
        paint_rows: crate::marks::PaintRows::All,
        mark: mark.into(),
        rows: filtered_table,
    }])
}

/// Evaluate, shade/cache, mask, and place a `GeoRasterMark` onto a geo plot.
pub(crate) fn rasters_cached(
    rows: &LayerRows,
    spec: &proto::GeoRasterMark,
    fit: &GeoFit,
    cache: &mut Option<crate::raster::CachedRasterLayer>,
    carry: &mut std::collections::HashMap<u64, Vec<crate::raster::CachedRaster>>,
    mut selections: crate::raster::RasterSelections<'_>,
) -> Result<Vec<Drawn>> {
    use avenger_common::{
        types::{ImageAlign, ImageBaseline},
        value::ScalarOrArray,
    };
    use avenger_image::RgbaImage;
    use avenger_scales::scales::geo::wrap_degrees;
    use avenger_scenegraph::marks::image::{SceneImageMark, SceneImageSource};
    use arrow::array::{Float64Array, UInt32Array};
    use arrow::compute::take_record_batch;

    let len = rows.len();
    if len == 0 {
        return Ok(Vec::new());
    }

    let source_coord = avenger_chart::raster::grid_source_field(rows.mark, &rows.table)
        .and_then(|name| rows.column(&name))
        .and_then(|col| {
            (0..col.len()).find_map(|r| avenger_chart::raster::geo_raster_coord(&col, r))
        });

    let (scales, wrap_center_deg) = match fit.raster_placement(source_coord.as_ref()) {
        GeoRasterPlacement::DirectOrthogonal {
            scales,
            wrap_center_deg,
        } => (scales, wrap_center_deg),
        GeoRasterPlacement::Reproject { source_projection } => {
            return Err(crate::EvalError::Unsupported(format!(
                "cross-projection geo raster reprojection (source `{source_projection}`) is not \
                 yet supported; render on the matching unrotated orthogonal projection"
            )));
        }
    };

    let [x_scale, y_scale] = scales;
    let transpose = avenger_chart::raster::is_geo_transposed(spec);
    let read_bound = |ch: Channel| -> Result<Vec<Option<f64>>> {
        let Some(bits) =
            crate::raster::raster_bound_bits(rows.chart, rows.mark, &rows.table, transpose, ch)?
        else {
            return Ok(vec![None; len]);
        };
        Ok(bits
            .into_iter()
            .map(|b| b.map(f64::from_bits).filter(|v| v.is_finite()))
            .collect())
    };
    let lon0_vec = read_bound(Channel::Longitude)?;
    let lon1_vec = read_bound(Channel::Longitude2)?;
    let lat0_vec = read_bound(Channel::Latitude)?;
    let lat1_vec = read_bound(Channel::Latitude2)?;

    let (cached, base_opacity, arm_values) = crate::raster::prepare_shaded_rasters(
        rows,
        crate::raster::RasterSpec::from_geo(spec),
        cache,
        carry,
    )?;
    let opacity_enc = rows.encoding(Channel::Opacity);

    let to_f32_scalar = |s: &avenger_scales::scales::ConfiguredScale, v: f64| -> Option<f32> {
        let arr: ArrayRef = Arc::new(Float64Array::from(vec![v]));
        let out = s.scale(&arr).ok()?;
        let f = out.as_primitive::<Float32Type>();
        f.is_valid(0).then(|| f.value(0))
    };

    let [range_x0, range_x1] = [
        x_scale.config.numeric_interval_range().map(|(a, _)| a).unwrap_or(0.0),
        x_scale.config.numeric_interval_range().map(|(_, b)| b).unwrap_or(f64::from(fit.size[0])),
    ];
    let (dom_x0, dom_x1) = x_scale
        .config
        .numeric_interval_domain()
        .unwrap_or((-180.0, 180.0));
    let x_slope = if dom_x1 != dom_x0 {
        (range_x1 - range_x0) / (dom_x1 - dom_x0)
    } else {
        0.0
    };
    let period_px = (x_slope * 360.0).abs();

    let mut out_images: Vec<SceneImageSource> = Vec::with_capacity(cached.len());
    let mut out_left: Vec<f32> = Vec::with_capacity(cached.len());
    let mut out_top: Vec<f32> = Vec::with_capacity(cached.len());
    let mut out_w: Vec<f32> = Vec::with_capacity(cached.len());
    let mut out_h: Vec<f32> = Vec::with_capacity(cached.len());
    let mut out_rows: Vec<u32> = Vec::with_capacity(cached.len());

    let at_f32 = |v: &ScalarOrArray<f32>, i: usize| -> f32 {
        match v.value() {
            avenger_common::value::ScalarOrArrayValue::Scalar(s) => *s,
            avenger_common::value::ScalarOrArrayValue::Array(a) => a[i],
        }
    };

    let flip_vertical = |img: &RgbaImage| -> Arc<RgbaImage> {
        let (w, h) = (img.width as usize, img.height as usize);
        let row_bytes = w * 4;
        let mut flipped = vec![0u8; img.data.len()];
        for r in 0..h {
            let src = r * row_bytes;
            let dst = (h - 1 - r) * row_bytes;
            flipped[dst..dst + row_bytes].copy_from_slice(&img.data[src..src + row_bytes]);
        }
        Arc::new(RgbaImage {
            width: img.width,
            height: img.height,
            data: flipped,
        })
    };

    let crop_horizontal = |img: &RgbaImage, c0: usize, c1: usize| -> Arc<RgbaImage> {
        let (w, h) = (img.width as usize, img.height as usize);
        let cw = c1.saturating_sub(c0);
        let mut out = vec![0u8; cw * h * 4];
        for r in 0..h {
            let src = (r * w + c0) * 4;
            let dst = r * cw * 4;
            out[dst..dst + cw * 4].copy_from_slice(&img.data[src..src + cw * 4]);
        }
        Arc::new(RgbaImage {
            width: cw as u32,
            height: img.height,
            data: out,
        })
    };

    for entry in cached {
        let row = entry.row as usize;
        let (Some(lon0), Some(lon1), Some(lat0), Some(lat1)) = (
            lon0_vec[row],
            lon1_vec[row],
            lat0_vec[row],
            lat1_vec[row],
        ) else {
            continue;
        };
        let (lon_lo, lon_hi) = if lon0 <= lon1 { (lon0, lon1) } else { (lon1, lon0) };
        let (lat_lo, lat_hi) = if lat0 <= lat1 { (lat0, lat1) } else { (lat1, lat0) };
        let (Some(py_lo), Some(py_hi)) = (
            to_f32_scalar(&y_scale, lat_lo),
            to_f32_scalar(&y_scale, lat_hi),
        ) else {
            continue;
        };
        if !py_lo.is_finite() || !py_hi.is_finite() {
            continue;
        }
        let top = py_lo.min(py_hi);
        let h = (py_hi - py_lo).abs();
        if h <= 0.0 {
            continue;
        }
        // Row 0 of GeoRaster holds the upper latitude (`lat_hi`); flip vertically if `lat_hi`
        // maps below `lat_lo` (e.g. `identity` without `reflect_y`).
        let needs_vflip = py_hi > py_lo;

        let raw = base_opacity.as_ref().map_or(1.0_f32, |op| at_f32(op, row));
        let fallback = if raw.is_finite() {
            raw.clamp(0.0, 1.0)
        } else {
            1.0
        };

        let (u0_f64, total_w_f64, mask_x_scale) = match wrap_center_deg {
            None => {
                let (Some(px0), Some(px1)) = (
                    to_f32_scalar(&x_scale, lon_lo),
                    to_f32_scalar(&x_scale, lon_hi),
                ) else {
                    continue;
                };
                if !px0.is_finite() || !px1.is_finite() {
                    continue;
                }
                let left = f64::from(px0.min(px1));
                let w = f64::from((px1 - px0).abs());
                (left, w, x_scale.clone())
            }
            Some(wc) => {
                let span_deg = (lon_hi - lon_lo).min(360.0);
                if span_deg <= 0.0 || x_slope == 0.0 {
                    continue;
                }
                let mid_lon = wc + wrap_degrees(0.5 * (lon_lo + lon_hi) - wc);
                let u_mid = range_x0 + x_slope * (mid_lon - dom_x0);
                let total_w = (span_deg * x_slope).abs();
                let u0 = u_mid - 0.5 * total_w;
                let local_scale = avenger_scales::scales::geo::LongitudeScale::configured_wrapped(
                    (lon_lo, lon_hi),
                    (u0, u0 + total_w),
                    0.5 * (lon_lo + lon_hi),
                );
                (u0, total_w, local_scale)
            }
        };
        if total_w_f64 <= 0.0 {
            continue;
        }

        let Some(mut image) = crate::raster::apply_geo_raster_opacity(
            entry,
            opacity_enc,
            fallback,
            &arm_values,
            row,
            u0_f64 as f32,
            top,
            total_w_f64 as f32,
            h,
            Some(&mask_x_scale),
            Some(&y_scale),
            rows,
            &mut selections,
        )?
        else {
            continue;
        };

        if needs_vflip {
            image = flip_vertical(&image);
        }

        match wrap_center_deg {
            Some(wc) if period_px > 0.0 => {
                let wrap_center_px = range_x0 + x_slope * (wc - dom_x0);
                let cut_lo = wrap_center_px - 0.5 * period_px;
                let cut_hi = wrap_center_px + 0.5 * period_px;
                let u1_f64 = u0_f64 + total_w_f64;
                let img_w = image.width as usize;

                if u0_f64 < cut_lo - 1e-3 && u1_f64 > cut_lo + 1e-3 && img_w >= 2 {
                    let frac = (cut_lo - u0_f64) / total_w_f64;
                    let split = ((frac * img_w as f64).round() as usize).clamp(1, img_w - 1);
                    let left_w = total_w_f64 * (split as f64 / img_w as f64);
                    let right_w = total_w_f64 - left_w;
                    let left_img = crop_horizontal(&image, 0, split);
                    let right_img = crop_horizontal(&image, split, img_w);

                    out_images.push(SceneImageSource::Inline(left_img));
                    out_left.push((u0_f64 + period_px) as f32);
                    out_top.push(top);
                    out_w.push(left_w as f32);
                    out_h.push(h);
                    out_rows.push(entry.row);

                    out_images.push(SceneImageSource::Inline(right_img));
                    out_left.push(cut_lo as f32);
                    out_top.push(top);
                    out_w.push(right_w as f32);
                    out_h.push(h);
                    out_rows.push(entry.row);
                } else if u0_f64 < cut_hi - 1e-3 && u1_f64 > cut_hi + 1e-3 && img_w >= 2 {
                    let frac = (cut_hi - u0_f64) / total_w_f64;
                    let split = ((frac * img_w as f64).round() as usize).clamp(1, img_w - 1);
                    let left_w = total_w_f64 * (split as f64 / img_w as f64);
                    let right_w = total_w_f64 - left_w;
                    let left_img = crop_horizontal(&image, 0, split);
                    let right_img = crop_horizontal(&image, split, img_w);

                    out_images.push(SceneImageSource::Inline(left_img));
                    out_left.push(u0_f64 as f32);
                    out_top.push(top);
                    out_w.push(left_w as f32);
                    out_h.push(h);
                    out_rows.push(entry.row);

                    out_images.push(SceneImageSource::Inline(right_img));
                    out_left.push((cut_hi - period_px) as f32);
                    out_top.push(top);
                    out_w.push(right_w as f32);
                    out_h.push(h);
                    out_rows.push(entry.row);
                } else {
                    out_images.push(SceneImageSource::Inline(image));
                    out_left.push(u0_f64 as f32);
                    out_top.push(top);
                    out_w.push(total_w_f64 as f32);
                    out_h.push(h);
                    out_rows.push(entry.row);
                }
            }
            _ => {
                out_images.push(SceneImageSource::Inline(image));
                out_left.push(u0_f64 as f32);
                out_top.push(top);
                out_w.push(total_w_f64 as f32);
                out_h.push(h);
                out_rows.push(entry.row);
            }
        }
    }

    if out_images.is_empty() {
        return Ok(Vec::new());
    }
    let count = out_images.len() as u32;
    let mark = SceneImageMark {
        name: rows.name.clone(),
        len: count,
        image: ScalarOrArray::new_array(out_images),
        x: ScalarOrArray::new_array(out_left),
        y: ScalarOrArray::new_array(out_top),
        width: ScalarOrArray::new_array(out_w),
        height: ScalarOrArray::new_array(out_h),
        align: ScalarOrArray::new_scalar(ImageAlign::Left),
        baseline: ScalarOrArray::new_scalar(ImageBaseline::Top),
        aspect: false,
        smooth: rows.style.keyword(Property::ImageRendering) == Some("smooth"),
        ..Default::default()
    };
    let table = if out_rows.len() == len && out_rows.iter().enumerate().all(|(i, &r)| r == i as u32)
    {
        rows.table.clone()
    } else {
        let idx = UInt32Array::from(out_rows);
        take_record_batch(&rows.table, &idx)?
    };
    Ok(vec![Drawn {
        paint_rows: crate::marks::PaintRows::All,
        mark: mark.into(),
        rows: table,
    }])
}

/// The scene marks of a layer of a geo plot, whose mark is `mark`, in the plot fitted at its size,
/// with the projected places of a mark at places from [`GeoFit::locate`].
pub(crate) fn marks(
    rows: &LayerRows,
    mark: &geo_layer::Mark,
    fit: &GeoFit,
    points: Option<[Vec<f32>; 2]>,
) -> Result<Vec<Drawn>> {
    use avenger_common::value::ScalarOrArray;
    use geo_layer::Mark;
    let one = |mark: SceneMark| {
        vec![Drawn {
            paint_rows: crate::marks::PaintRows::All,
            mark,
            rows: rows.table.clone(),
        }]
    };
    let at_points = || {
        let [x, y] = points.clone().unwrap_or_default();
        (ScalarOrArray::new_array(x), ScalarOrArray::new_array(y))
    };
    let canvas = |route: i32| proto::Route::try_from(route) == Ok(proto::Route::Canvas);
    Ok(match mark {
        Mark::Symbol(_) => {
            let (x, y) = at_points();
            one(symbol_mark(rows, x, y)?.into())
        }
        Mark::Text(text) => {
            let (x, y) = at_points();
            let format = TextFormat {
                format: &text.format,
                syntax: text.syntax,
            };
            one(text_mark(rows, format, x, y)?.into())
        }
        Mark::Image(_) => {
            let (x, y) = at_points();
            match image_mark(rows, x, y, None)? {
                Some(mark) => one(mark.into()),
                None => Vec::new(),
            }
        }
        Mark::Path(_) => {
            let (x, y) = at_points();
            one(path_mark(rows, x, y)?.into())
        }
        Mark::Line(line) => series_lines(rows, series_polylines(rows, fit, canvas(line.route))?)?,
        Mark::Trail(trail) => {
            series_trails(rows, series_polylines(rows, fit, canvas(trail.route))?)?
        }
        Mark::Rule(rule) => rules(rows, fit, canvas(rule.route))?,
        Mark::Shape(_) => shapes_of(rows, fit)?,
        Mark::Raster(_) => unreachable!("GeoRasterMark routes through geo::rasters_cached"),
    })
}

/// The pieces in pixels of the segment between the places `from` and `to`: a straight line between
/// their pixels for the canvas route, and the projection's route otherwise, such as a great
/// circle.
fn segment(
    projection: &GeoProjection,
    from: [f64; 2],
    to: [f64; 2],
    canvas: bool,
) -> Vec<Vec<[f32; 2]>> {
    if canvas {
        return pieces([projection.pixel(from), projection.pixel(to)]);
    }
    projection.route(from, to)
}

/// The polyline of each series of a line or a trail through its rows along its route.
fn series_polylines(
    rows: &LayerRows,
    fit: &GeoFit,
    canvas: bool,
) -> Result<Vec<(Vec<u32>, Polyline)>> {
    let Some((lon, lat)) = places(rows)? else {
        return Ok(Vec::new());
    };
    let projection = &fit.projection;
    Ok((rows.series()?.into_iter())
        .map(|series| {
            let polyline = polyline(
                &series,
                |row| [lon[row], lat[row]],
                |place| projection.pixel(place),
                |a, b| segment(projection, a, b, canvas),
            );
            (series, polyline)
        })
        .collect())
}

/// One line for each rule, along its route, or along its parallel or its meridian when it misses
/// a second longitude or latitude.
fn rules(rows: &LayerRows, fit: &GeoFit, canvas: bool) -> Result<Vec<Drawn>> {
    let Some((lon, lat)) = places(rows)? else {
        return Ok(Vec::new());
    };
    let lon2 = degrees(rows, Channel::Longitude2)?;
    let lat2 = degrees(rows, Channel::Latitude2)?;
    let projection = &fit.projection;
    let mut lines = Vec::new();
    for row in 0..rows.len() {
        let start = [lon[row], lat[row]];
        let ends = (
            lon2.as_ref().map(|lon2| lon2[row]),
            lat2.as_ref().map(|lat2| lat2[row]),
        );
        let pieces = match ends {
            (None, None) => continue,
            (Some(lon2), Some(lat2)) => segment(projection, start, [lon2, lat2], canvas),
            (Some(lon2), None) => projection.iso_line(1, start[1], Some([start[0], lon2])),
            (None, Some(lat2)) => projection.iso_line(0, start[0], Some([start[1], lat2])),
        };
        let mut polyline = Polyline::default();
        for piece in pieces {
            polyline.push_piece(&piece, [row as u32; 2]);
        }
        lines.push((row, polyline));
    }
    rule_lines(rows, lines)
}

/// The polygons, the lines, and the points of the geometry of each row, as a path mark of
/// polygons, a path mark of lines, and a symbol mark of points, from the computed styles of the
/// layer's `mark` node and its channels.
fn shapes_of(rows: &LayerRows, fit: &GeoFit) -> Result<Vec<Drawn>> {
    let geometry = geometry(rows)?;
    let projected = fit
        .projector()
        .project_geometry(geometry.as_ref())
        .map_err(geo_error)?;
    drawn_shapes(rows, projected.as_ref(), 1.0)
}

/// The shapes of a canvas layer, whose geometry is in the drawing units of its canvas: the
/// geometry times `scale` plus `translate`, in pixels of the drawing group, with the stroke
/// width and the symbols of points scaled with it.
pub(crate) fn canvas_shapes(
    rows: &LayerRows,
    scale: f64,
    translate: [f64; 2],
) -> Result<Vec<Drawn>> {
    let geometry = geometry(rows)?;
    let projector = Projection::planar(false, false)
        .with_view(scale, translate)
        .build()
        .map_err(geo_error)?;
    let placed = projector
        .project_geometry(geometry.as_ref())
        .map_err(geo_error)?;
    drawn_shapes(rows, placed.as_ref(), scale as f32)
}

/// The marks of geometry in pixels, as `shapes_of` describes them. `scale` multiplies the
/// lengths of the styles: the stroke width, and the area of a point's symbol by its square.
fn drawn_shapes(rows: &LayerRows, projected: &dyn GeoArrowArray, scale: f32) -> Result<Vec<Drawn>> {
    use avenger_common::value::ScalarOrArray;
    let (fill, stroke) = rows.paint()?;
    let (shape_list, _) = shapes(&shape_names(rows)?)?;
    let stroke_width = scale
        * match rows.numbers(Channel::StrokeWidth)? {
            Some(widths) => crate::encode::at(&widths, 0),
            None => style_number(rows.style, Property::StrokeWidth),
        };
    let point_size =
        (rows.numbers_or(Channel::Size, Property::Size)?).map(|size| size * scale * scale);
    let style = GeometryStyle {
        fill,
        stroke,
        stroke_width,
        point_size: match point_size.value() {
            avenger_common::value::ScalarOrArrayValue::Array(_) => point_size,
            avenger_common::value::ScalarOrArrayValue::Scalar(size) => {
                ScalarOrArray::new_scalar(*size)
            }
        },
        point_shape: shape_list.into_iter().next().expect("a layer has a shape"),
    };
    let group = geometry_marks(projected, &style).map_err(geo_error)?;
    let parts = row_parts(projected).map_err(geo_error)?;
    let has_polygons = (parts.polygons.iter()).any(|path| path.iter().next().is_some());
    let has_lines = (parts.lines.iter()).any(|path| path.iter().next().is_some());
    let mut names = Vec::new();
    if has_polygons {
        names.push("polygons");
    }
    if has_lines {
        names.push("lines");
    }
    if !parts.points.is_empty() {
        names.push("points");
    }
    let patterns = pattern_fills(row_patterns(rows)?);
    let mut drawn = Vec::new();
    for (mark, kind) in group.marks.into_iter().zip(names) {
        let name = format!("{}/{kind}", rows.name);
        let mut paint_rows = crate::marks::PaintRows::All;
        let (mark, mark_rows) = match mark {
            SceneMark::Path(mut path) => {
                path.name = name;
                path.stroke_cap = stroke_cap(rows.style);
                path.stroke_join = stroke_join(rows.style);
                if kind == "polygons" {
                    path.fill_pattern = patterns.clone();
                }
                (SceneMark::from(path), rows.table.clone())
            }
            SceneMark::Symbol(mut symbol) => {
                symbol.name = name;
                let mark_rows = match symbol.len as usize == rows.len() {
                    true => rows.table.clone(),
                    false => {
                        let points: Vec<u32> =
                            parts.point_rows.iter().map(|row| *row as u32).collect();
                        paint_rows = crate::marks::PaintRows::Points(
                            points.iter().map(|i| *i as usize).collect(),
                        );
                        rows.rows(&points)?
                    }
                };
                (SceneMark::from(symbol), mark_rows)
            }
            other => (other, rows.table.clone()),
        };
        drawn.push(Drawn {
            paint_rows,
            mark,
            rows: mark_rows,
        });
    }
    Ok(drawn)
}

/// The projection of a geo spec, without a view.
fn projection(spec: &proto::Geo) -> Result<Projection> {
    let spec =
        (spec.projection.as_ref()).ok_or_else(|| geo_error("a geo plot has no projection"))?;
    let implementation: Box<dyn ProjectionImpl> = match spec.r#type.as_ref() {
        Some(spec_projection::Type::Builtin(builtin)) => match ProjectionType::try_from(*builtin) {
            Ok(ProjectionType::Identity) => {
                return Ok(Projection::planar(spec.reflect_x, spec.reflect_y))
            }
            Ok(builtin) => builtin_projection(builtin, spec)?,
            Err(_) => return Err(geo_error("a projection has a type of the format")),
        },
        Some(spec_projection::Type::Custom(custom)) => custom_projection(custom)?,
        None => return Err(geo_error("a projection has a type")),
    };
    let mut projection = Projection::planar(false, false);
    projection.surface = Surface::Spherical(Arc::from(implementation));
    match spec.rotate[..] {
        [lambda, phi] => projection.rotate = [lambda, phi, 0.0],
        [lambda, phi, gamma] => projection.rotate = [lambda, phi, gamma],
        _ => {}
    }
    if let [longitude, latitude] = spec.center[..] {
        projection.center = [longitude, latitude];
    }
    if let Some(precision) = spec.precision {
        projection.precision = precision;
    }
    projection.clip = match spec.clip.as_ref().and_then(|clip| clip.clip.as_ref()) {
        None => None,
        Some(spherical_clip::Clip::Antimeridian(_)) => Some(SphericalClip::Antimeridian),
        Some(spherical_clip::Clip::CircleAngle(angle)) => {
            Some(SphericalClip::Circle { angle: *angle })
        }
        Some(spherical_clip::Clip::Region(region)) => Some(SphericalClip::Region {
            polygon: wkb_polygon(&region.polygon)?,
            frame: match proto::RegionFrame::try_from(region.frame) {
                Ok(proto::RegionFrame::View) => RegionFrame::View,
                _ => RegionFrame::Earth,
            },
        }),
    };
    Ok(projection)
}

/// The standard parallels of a conic projection of the type `builtin`: its `parallels`, where one
/// parallel is both, or without them, the defaults of d3-geo, 30 and 30 for `conic_conformal`, and
/// 0 and 60 for the equal-area and the equidistant conic.
fn conic_parallels(builtin: ProjectionType, spec: &proto::Projection) -> [f64; 2] {
    match spec.parallels[..] {
        [parallel] => [parallel, parallel],
        [first, second, ..] => [first, second],
        [] if builtin == ProjectionType::ConicConformal => [30.0, 30.0],
        [] => [0.0, 60.0],
    }
}

/// The avenger-geo projection of the type `builtin` of the renderer, with the parameters of
/// `spec`.
fn builtin_projection(
    builtin: ProjectionType,
    spec: &proto::Projection,
) -> Result<Box<dyn ProjectionImpl>> {
    use ProjectionType as T;
    Ok(match builtin {
        T::EqualEarth => Box::new(p::EqualEarth),
        T::NaturalEarth1 => Box::new(p::NaturalEarth1),
        T::Robinson => Box::new(p::Robinson),
        T::Mollweide => Box::new(p::Mollweide),
        T::Eckert4 => Box::new(p::Eckert4),
        T::WinkelTripel => Box::new(p::WinkelTripel),
        T::Aitoff => Box::new(p::Aitoff),
        T::Sinusoidal => Box::new(p::Sinusoidal),
        T::Equirectangular => Box::new(p::Equirectangular),
        T::Mercator => Box::new(p::Mercator),
        T::TransverseMercator => Box::new(p::TransverseMercator),
        T::Miller => Box::new(p::Miller),
        T::Orthographic => Box::new(p::Orthographic),
        T::Stereographic => Box::new(p::Stereographic),
        T::Gnomonic => Box::new(p::Gnomonic),
        T::AzimuthalEqualArea => Box::new(p::AzimuthalEqualArea),
        T::AzimuthalEquidistant => Box::new(p::AzimuthalEquidistant),
        T::ConicConformal => Box::new(p::ConicConformal::new(conic_parallels(builtin, spec))),
        T::ConicEqualArea => Box::new(p::ConicEqualArea::new(conic_parallels(builtin, spec))),
        T::ConicEquidistant => Box::new(p::ConicEquidistant::new(conic_parallels(builtin, spec))),
        T::CylindricalEqualArea => {
            Box::new(p::CylindricalEqualArea::new(spec.parallel.unwrap_or(38.58)))
        }
        T::Hammer => Box::new(p::Hammer::new(spec.coefficient.unwrap_or(2.0))),
        T::Unspecified | T::Identity => {
            return Err(geo_error("a projection of the sphere has a type"))
        }
    })
}

/// The avenger-geo projection with the typetag name of `custom` and the fields of its serde form
/// from its options.
fn custom_projection(custom: &proto::CustomProjection) -> Result<Box<dyn ProjectionImpl>> {
    let mut fields = serde_json::Map::new();
    for (name, value) in &custom.options {
        let value = match value.value.as_ref() {
            Some(option_value::Value::Boolean(value)) => serde_json::json!(value),
            Some(option_value::Value::Float(value)) => serde_json::json!(value),
            Some(option_value::Value::Integer(value)) => serde_json::json!(value),
            Some(option_value::Value::String(value)) => serde_json::json!(value),
            Some(option_value::Value::Floats(list)) => serde_json::json!(list.values),
            Some(option_value::Value::Strings(list)) => serde_json::json!(list.values),
            None => serde_json::Value::Null,
        };
        fields.insert(name.clone(), value);
    }
    let read = |fields: serde_json::Value| {
        serde_json::from_value::<Box<dyn ProjectionImpl>>(
            serde_json::json!({ "type": custom.name, "fields": fields }),
        )
    };
    // A projection without parameters is a unit struct, whose fields are null, or a struct whose
    // fields all have defaults.
    let read = match fields.is_empty() {
        true => read(serde_json::Value::Null).or_else(|_| read(serde_json::json!({}))),
        false => read(serde_json::Value::Object(fields)),
    };
    read.map_err(|error| geo_error(format!("the projection `{}`: {error}", custom.name)))
}

/// The multipolygon of WKB bytes.
fn wkb_polygon(bytes: &[u8]) -> Result<MultiPolygon<f64>> {
    let wkb = wkb::reader::read_wkb(bytes).map_err(geo_error)?;
    match wkb.to_geometry() {
        Geometry::MultiPolygon(polygons) => Ok(polygons),
        Geometry::Polygon(polygon) => Ok(MultiPolygon(vec![polygon])),
        _ => Err(geo_error("a region clip is a polygon or a multipolygon")),
    }
}

/// The values of the encoding of `channel` of the layer for each of its rows, as degrees, or `None`
/// when the layer does not encode it.
fn degrees(rows: &LayerRows, channel: Channel) -> Result<Option<Vec<f64>>> {
    let Some(value) = (rows.encoding(channel)).and_then(|encoding| encoding.kind.as_ref()) else {
        return Ok(None);
    };
    let values: ArrayRef = match value {
        encoding::Kind::DirectField(name) | encoding::Kind::ScaledField(name) => rows
            .column(name)
            .expect("a valid layer's table or partition has its columns"),
        encoding::Kind::DirectValue(value) | encoding::Kind::ScaledValue(value) => {
            rows.chart.value(value).clone()
        }
    };
    let values = cast(&values, &DataType::Float64)?;
    let values = values.as_primitive::<Float64Type>();
    let len = rows.len();
    Ok(Some(match values.len() == 1 && len != 1 {
        true => vec![values.value(0); len],
        false => values.values().to_vec(),
    }))
}

/// The values of the encoding of `channel` as a Float64 Arrow array matching `rows.len()`.
fn degrees_array(rows: &LayerRows, channel: Channel) -> Result<Option<ArrayRef>> {
    let Some(value) = (rows.encoding(channel)).and_then(|encoding| encoding.kind.as_ref()) else {
        return Ok(None);
    };
    let values: ArrayRef = match value {
        encoding::Kind::DirectField(name) | encoding::Kind::ScaledField(name) => rows
            .column(name)
            .expect("a valid layer's table or partition has its columns"),
        encoding::Kind::DirectValue(value) | encoding::Kind::ScaledValue(value) => {
            rows.chart.value(value).clone()
        }
    };
    let values = cast(&values, &DataType::Float64)?;
    let len = rows.len();
    if values.len() == 1 && len != 1 {
        let v = values.as_primitive::<Float64Type>().value(0);
        return Ok(Some(Arc::new(arrow::array::Float64Array::from(vec![v; len]))));
    }
    Ok(Some(values))
}

fn places_arrays(rows: &LayerRows) -> Result<Option<(ArrayRef, ArrayRef)>> {
    let lon = degrees_array(rows, Channel::Longitude)?;
    let lat = degrees_array(rows, Channel::Latitude)?;
    Ok(lon.zip(lat))
}

/// The longitude and the latitude of each row of the layer, or `None` for a layer without them.
fn places(rows: &LayerRows) -> Result<Option<(Vec<f64>, Vec<f64>)>> {
    let lon = degrees(rows, Channel::Longitude)?;
    let lat = degrees(rows, Channel::Latitude)?;
    Ok(lon.zip(lat))
}

/// The GeoArrow geometry of the `geometry` column of a layer.
fn geometry(rows: &LayerRows) -> Result<Arc<dyn GeoArrowArray>> {
    let name = match (rows.encoding(Channel::Geometry)).and_then(|encoding| encoding.kind.as_ref())
    {
        Some(encoding::Kind::DirectField(name) | encoding::Kind::ScaledField(name)) => name,
        _ => return Err(geo_error("a shape mark takes its `geometry` from a column")),
    };
    let schema = rows.table.schema();
    let field = schema.field_with_name(name)?;
    let column = (rows.table.column_by_name(name)).expect("a valid layer's table has its columns");
    from_arrow_array(column.as_ref(), field).map_err(geo_error)
}

/// The place of the point at `lon` and `lat` in the frame of the projector, or `None` when the
/// clip leaves it out, as the far side of a globe.
fn project_point(projector: &Projector, lon: f64, lat: f64) -> Option<[f32; 2]> {
    match projector.project(&Point::new(lon, lat)) {
        Geometry::Point(point) if point.x().is_finite() && point.y().is_finite() => {
            Some([point.x() as f32, point.y() as f32])
        }
        _ => None,
    }
}

/// The line of a rule from `start`.
enum RuleLine {
    /// A rule without a second position, which draws nothing.
    Point,
    /// A rule to a second place, along its route.
    Segment([f64; 2]),
    /// A rule along its parallel or its meridian.
    Along(LineString<f64>),
}

/// The line of a rule from `start` to its second longitude and latitude: along the parallel of
/// its latitude without a second latitude, along the meridian of its longitude without a second
/// longitude, and along its route with both.
fn rule_line(start: [f64; 2], lon2: Option<f64>, lat2: Option<f64>) -> RuleLine {
    let [lon, lat] = start;
    match (lon2, lat2) {
        (None, None) => RuleLine::Point,
        (Some(lon2), Some(lat2)) => RuleLine::Segment([lon2, lat2]),
        (Some(lon2), None) => RuleLine::Along(parallel(lat, lon, lon2)),
        (None, Some(lat2)) => RuleLine::Along(LineString::from(vec![(lon, lat), (lon, lat2)])),
    }
}

/// The parallel at `lat` from `west` to `east`, with a point at each [`PARALLEL_STEP`], because
/// a parallel is not a great circle.
fn parallel(lat: f64, west: f64, east: f64) -> LineString<f64> {
    let steps = ((east - west).abs() / PARALLEL_STEP).ceil().max(1.0) as usize;
    LineString::from(
        (0..=steps)
            .map(|step| (west + (east - west) * step as f64 / steps as f64, lat))
            .collect::<Vec<_>>(),
    )
}

/// The box of `bounds`, its western, southern, eastern, and northern edges, as a polygon whose
/// north and south edges follow their parallels, wound counterclockwise, so its inside is the box.
/// It crosses the antimeridian when its east is less than its west.
fn lon_lat_box(bounds: &[f64]) -> Result<Polygon<f64>> {
    let [west, south, east, north] = bounds[..] else {
        return Err(geo_error("a box has four edges"));
    };
    let east = match east < west {
        true => east + 360.0,
        false => east,
    };
    let south_edge = parallel(south, west, east);
    let north_edge = parallel(north, east, west);
    let mut ring: Vec<(f64, f64)> = (south_edge.0.iter().chain(&north_edge.0))
        .map(|coord| (coord.x, coord.y))
        .collect();
    ring.push((west, south));
    Ok(Polygon::new(LineString::from(ring), Vec::new()))
}

/// The summary of what a group of geo plots fits: the whole sphere, a box, or the data of its
/// layers, `data`. A group of a projection of the sphere whose data spans no area fits the whole
/// sphere, and a group of the projection `identity` fails.
fn group_summary(
    projection: &Projection,
    fit: Option<&spec_projection::Fit>,
    data: FitSummary,
) -> Result<FitSummary> {
    let summary = match fit {
        Some(spec_projection::Fit::WholeSphere(_)) => projection.summarize_sphere(),
        Some(spec_projection::Fit::Box(fit)) => projection.summarize(&lon_lat_box(&fit.bounds)?),
        Some(spec_projection::Fit::Data(_)) | None => {
            match data.aspect().is_none() && matches!(projection.surface, Surface::Spherical(_)) {
                true => projection.summarize_sphere(),
                false => Ok(data),
            }
        }
    }
    .map_err(geo_error)?;
    if summary.aspect().is_none() {
        return Err(geo_error(
            "a geo plot of the projection `identity` fits data that spans an area",
        ));
    }
    Ok(summary)
}

/// The summary of the data of a layer of a geo plot, as it draws: the geometry of a shape, the
/// line strings of lines and trails, and of rules along their routes, and the places of the other
/// marks.
fn layer_summary(projection: &Projection, rows: &LayerRows) -> Result<FitSummary> {
    let summarize = |geometry: &Geometry<f64>| projection.summarize(geometry).map_err(geo_error);
    if rows.mark.mark_type() == MarkType::Shape {
        return (projection.summarize_geometry(geometry(rows)?.as_ref())).map_err(geo_error);
    }
    if rows.mark.mark_type() == MarkType::Raster {
        let transpose = matches!(
            rows.layer,
            LayerRef::Geo(proto::GeoLayer {
                mark: Some(geo_layer::Mark::Raster(spec)),
                ..
            }) if avenger_chart::raster::is_geo_transposed(spec)
        );
        let read = |ch: Channel| -> Result<Vec<Option<f64>>> {
            let Some(bits) =
                crate::raster::raster_bound_bits(rows.chart, rows.mark, &rows.table, transpose, ch)?
            else {
                return Ok(vec![None; rows.len()]);
            };
            Ok(bits
                .into_iter()
                .map(|b| b.map(f64::from_bits).filter(|v| v.is_finite()))
                .collect())
        };
        let lon0 = read(Channel::Longitude)?;
        let lon1 = read(Channel::Longitude2)?;
        let lat0 = read(Channel::Latitude)?;
        let lat1 = read(Channel::Latitude2)?;
        let mut pts = Vec::with_capacity(rows.len() * 4);
        for row in 0..rows.len() {
            if let (Some(w), Some(e), Some(s), Some(n)) =
                (lon0[row], lon1[row], lat0[row], lat1[row])
            {
                let mid_lon = 0.5 * (w + e);
                let mid_lat = 0.5 * (s + n);
                pts.push((w, s));
                pts.push((w, n));
                pts.push((e, s));
                pts.push((e, n));
                pts.push((mid_lon, s));
                pts.push((mid_lon, n));
                pts.push((w, mid_lat));
                pts.push((e, mid_lat));
            }
        }
        return summarize(&Geometry::MultiPoint(MultiPoint::from(pts)));
    }
    let Some((lon, lat)) = places(rows)? else {
        return Ok(FitSummary::default());
    };
    let points = || {
        MultiPoint::from(
            (lon.iter().zip(&lat))
                .map(|(lon, lat)| (*lon, *lat))
                .collect::<Vec<_>>(),
        )
    };
    let route = match rows.layer {
        LayerRef::Geo(layer) => match &layer.mark {
            Some(geo_layer::Mark::Line(line)) => line.route,
            Some(geo_layer::Mark::Trail(trail)) => trail.route,
            Some(geo_layer::Mark::Rule(rule)) => rule.route,
            _ => 0,
        },
        _ => 0,
    };
    let canvas = proto::Route::try_from(route) == Ok(proto::Route::Canvas);
    match rows.mark.mark_type() {
        MarkType::Line | MarkType::Trail if !canvas => {
            let lines: Vec<LineString<f64>> = (rows.series()?.iter())
                .map(|series| {
                    LineString::from(
                        (series.iter())
                            .map(|row| (lon[*row as usize], lat[*row as usize]))
                            .collect::<Vec<_>>(),
                    )
                })
                .collect();
            summarize(&Geometry::MultiLineString(MultiLineString(lines)))
        }
        MarkType::Rule => {
            let lon2 = degrees(rows, Channel::Longitude2)?;
            let lat2 = degrees(rows, Channel::Latitude2)?;
            let mut lines = Vec::new();
            let mut ends = Vec::new();
            for row in 0..rows.len() {
                let start = [lon[row], lat[row]];
                let line = rule_line(
                    start,
                    lon2.as_ref().map(|lon2| lon2[row]),
                    lat2.as_ref().map(|lat2| lat2[row]),
                );
                match line {
                    RuleLine::Point => ends.push((start[0], start[1])),
                    RuleLine::Segment(end) if canvas => {
                        ends.push((start[0], start[1]));
                        ends.push((end[0], end[1]));
                    }
                    RuleLine::Segment(end) => lines.push(LineString::from(vec![
                        (start[0], start[1]),
                        (end[0], end[1]),
                    ])),
                    RuleLine::Along(line) => lines.push(line),
                }
            }
            Ok(
                summarize(&Geometry::MultiLineString(MultiLineString(lines)))?
                    .merge(&summarize(&Geometry::MultiPoint(MultiPoint::from(ends)))?),
            )
        }
        _ => summarize(&Geometry::MultiPoint(points())),
    }
}

/// How far the symbols of the point geometries of a shape layer reach past their places, at the
/// largest size that its encodings give them, with half its stroke, or `None` for a layer
/// without points.
fn point_reach(rows: &LayerRows) -> Result<Option<Reach>> {
    let parts = row_parts(geometry(rows)?.as_ref()).map_err(geo_error)?;
    if parts.point_rows.is_empty() {
        return Ok(None);
    }
    let sizes = rows.alternatives(Channel::Size, &numbers)?;
    let size = match sizes.is_empty() {
        true => style_number(rows.style, Property::Size),
        false => (sizes.iter())
            .flat_map(|sizes| sizes.as_vec(rows.len(), None))
            .fold(0.0, f32::max),
    };
    let stroke = style_number(rows.style, Property::StrokeWidth) / 2.0;
    Ok(Some([size.max(0.0).sqrt() / 2.0 + stroke; 4]))
}

fn max_reach(a: Reach, b: &Reach) -> Reach {
    [0, 1, 2, 3].map(|side| a[side].max(b[side]))
}

/// The sides of a graticule's spec that label its lines: its labels' own, or the left and the
/// bottom.
fn label_sides(spec: &proto::Graticule) -> Vec<GuideSide> {
    match spec
        .labels
        .as_ref()
        .and_then(|labels| labels.sides.as_ref())
    {
        Some(sides) => {
            let mut sides: Vec<GuideSide> = (sides.sides.iter())
                .filter_map(|side| match proto::Side::try_from(*side).ok()? {
                    proto::Side::Top => Some(GuideSide::Top),
                    proto::Side::Bottom => Some(GuideSide::Bottom),
                    proto::Side::Left => Some(GuideSide::Left),
                    proto::Side::Right => Some(GuideSide::Right),
                    proto::Side::Unspecified => None,
                })
                .collect();
            // A side that repeats counts once.
            let mut seen = Vec::new();
            sides.retain(|side| match seen.contains(side) {
                true => false,
                false => {
                    seen.push(*side);
                    true
                }
            });
            sides
        }
        None => vec![GuideSide::Left, GuideSide::Bottom],
    }
}

/// The configuration of a graticule from its spec and the computed styles of its `grid` and its
/// `label`. Unless the spec sets their frame, its labels sit on the edges of the plot for a plot
/// that `clipped` says fits a box or its data, and on the outline of the projection for a plot
/// that fits the whole sphere. A hidden `label` labels no side.
fn graticule_config(
    spec: &proto::Graticule,
    clipped: bool,
    grid: &ComputedStyle,
    label: &ComputedStyle,
) -> GraticuleConfig {
    let mut lines = avenger_geo::Graticule::default();
    if let [longitude, latitude] = spec.step[..] {
        lines.step_minor = [longitude, latitude];
    }
    if let [longitude, latitude] = spec.step_major[..] {
        lines.step_major = [longitude, latitude];
    }
    let extent = |bounds: &[f64]| match bounds[..] {
        [west, south, east, north] => Some([[west, south], [east, north]]),
        _ => None,
    };
    if let Some(minor) = extent(&spec.extent) {
        lines.extent_minor = minor;
    }
    if let Some(major) = extent(&spec.extent_major) {
        lines.extent_major = major;
    }
    if let Some(precision) = spec.precision {
        lines.precision = precision;
    }
    let labels = spec.labels.as_ref();
    let frame = match proto::GeoFrame::try_from(labels.map_or(0, |labels| labels.frame)) {
        Ok(proto::GeoFrame::Outline) => GeoFrame::Outline,
        Ok(proto::GeoFrame::Rectangle) => GeoFrame::Rectangle,
        _ if clipped => GeoFrame::Rectangle,
        _ => GeoFrame::Outline,
    };
    let shown = visible(grid);
    GraticuleConfig {
        graticule: lines,
        frame,
        label_sides: match visible(label) {
            true => label_sides(spec),
            false => Vec::new(),
        },
        label_format: labels.map_or_else(String::new, |labels| labels.format.clone()),
        style: GraticuleStyle {
            stroke: match shown {
                true => paint_color(grid, Property::Stroke),
                false => [0.0; 4],
            },
            stroke_width: style_number(grid, Property::StrokeWidth),
            label_color: text_color(label),
            label_font_family: font_family(label),
            label_font_size: label.font_size(),
            label_font_weight: font_weight(label),
            label_box: crate::guides::text_box(label),
            label_padding: style_number(label, Property::Margin),
        },
    }
}

/// The style of a sphere from the computed `fill`, `stroke`, and `stroke-width` of its `sphere`,
/// which draws no outline with `stroke: none`.
fn sphere_style(sphere: &ComputedStyle) -> SphereStyle {
    let stroke = paint_color(sphere, Property::Stroke);
    SphereStyle {
        fill: paint_color(sphere, Property::Fill),
        stroke,
        stroke_width: match stroke[3] > 0.0 {
            true => style_number(sphere, Property::StrokeWidth),
            false => 0.0,
        },
    }
}
