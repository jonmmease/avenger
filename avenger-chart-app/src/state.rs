//! The state of a chart app: its chart prepared to evaluate, the plots of its last evaluation, the
//! registry of the tools that its plots and layers declare, and the callbacks that hear its
//! changes. The chart's modes, which decide the tools that are active, are the evaluator's.

use std::{collections::BTreeMap, sync::Arc};

use arrow::array::ArrayRef;
use avenger_app_tools::brushes::Lasso;
use avenger_chart::{
    builder::Value,
    events::Event,
    proto::{self, encoding, layer_tool, tool, Channel},
    resolve::{Id, Identity, Layer},
    ChangeMessage, Chart, FocusMessage,
};
use avenger_chart_eval::{
    change, ChartEvaluator, EvalError, EvalWarning, EvaluatedPlot, ProjectionIdentity,
    ProjectionView, Registry, ScaleIdentity,
};
use avenger_common::time::{Duration, Instant};
use avenger_coords::PlotCoords;
use avenger_scales::{scalar::Scalar, scales::ConfiguredScale};
use avenger_selection::{Clause, Condition, PixelGrid, Resolution, SelectionState};
use avenger_style::{Cascade, Preferences};
use avenger_typst_label::LabelEngine;

use crate::{
    events::Capture,
    focus::KeyboardFocus,
    updates::{ChartUpdates, PreparedUpdate},
};

/// What one gesture changed, which a chart app reports to its host: the domains of the scales and
/// the projections that a navigation settled, the selections that a brush, a navigation, or a
/// widget wrote, and the variables that a widget set. A navigation of `x` and `y` reports both of its scales in one change, with the
/// selections that its scales read, so a host can load the data of the next chart with one query.
#[derive(Clone, Debug, Default)]
pub struct ChartChange {
    /// The domain that each scale a navigation moved shows when the navigation settles: the domain
    /// of the scale's view, or its fitted domain after a double click returned it home.
    pub domains: Vec<(ScaleIdentity, ArrayRef)>,
    /// The projection that each projection a navigation moved shows when the navigation settles,
    /// at the size of its geo plots: the projection's view, or its fitted projection after a double
    /// click returned it home.
    pub projections: Vec<(ProjectionIdentity, ProjectionView)>,
    /// Each selection that the gesture wrote, by name, with all of its clauses.
    pub selections: Vec<(String, Vec<Clause>)>,
    /// The names of the chart's modes that are on, when the host turned one on or off.
    pub modes: Option<Vec<String>>,
    /// Whether the gesture ended, at a release, a click, a double click, or a wheel that stopped.
    pub settled: bool,
}

impl ChartChange {
    /// The clauses of the selection `name`, when the gesture wrote it.
    pub fn selection(&self, name: &str) -> Option<&[Clause]> {
        (self.selections.iter())
            .find(|(written, _)| written == name)
            .map(|(_, clauses)| clauses.as_slice())
    }

    /// The change in the format, as a page sends it to its server: its domains, its selections,
    /// its modes, and whether it settled, without its projections. It fails for a domain or a
    /// clause that the format cannot hold, such as a value of a type that Arrow cannot write.
    pub fn to_message(&self) -> Result<ChangeMessage, EvalError> {
        let domains = (self.domains.iter()).map(|(identity, domain)| {
            proto::ScaleDomain::new(change::scale_key(identity), Value::list(domain.clone()))
        });
        let selections = (self.selections.iter())
            .map(|(name, clauses)| {
                let clauses = (clauses.iter())
                    .map(change::clause_to_format)
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(proto::SelectionClauses::new(name.clone()).clauses(clauses))
            })
            .collect::<Result<Vec<_>, EvalError>>()?;
        let mut builder = proto::ChartChange::builder()
            .domains(domains)
            .selections(selections)
            .settled(self.settled);
        if let Some(modes) = &self.modes {
            builder = builder.modes(proto::ModesOn::builder().names(modes.clone()));
        }
        Ok(ChangeMessage::new(builder)?)
    }

    /// The change of `message`, as a server reads what a page sent, without projections.
    pub fn from_message(message: &ChangeMessage) -> Result<Self, EvalError> {
        let change = message.message();
        let domains = (change.domains.iter())
            .map(|domain| {
                let scale = domain.scale.as_ref().expect("a valid domain has a scale");
                let values = domain
                    .domain
                    .as_ref()
                    .expect("a valid domain has its values");
                (
                    change::scale_identity(message, scale),
                    message.list_elements(values),
                )
            })
            .collect();
        let selections = (change.selections.iter())
            .map(|selection| {
                let clauses = (selection.clauses.iter())
                    .map(|clause| change::clause_from_format(message, clause))
                    .collect::<Result<Vec<_>, _>>()?;
                Ok((selection.name.clone(), clauses))
            })
            .collect::<Result<Vec<_>, EvalError>>()?;
        Ok(Self {
            domains,
            projections: Vec::new(),
            selections,
            modes: change.modes.as_ref().map(|modes| modes.names.clone()),
            settled: change.settled,
        })
    }

    /// Whether the change holds no domain, no projection, no selection, and no modes.
    fn is_empty(&self) -> bool {
        self.domains.is_empty()
            && self.projections.is_empty()
            && self.selections.is_empty()
            && self.modes.is_none()
    }
}

/// Which changes a chart app reports to its host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Reports {
    /// Every change, such as each move of a brush's drag, so the host can follow a gesture.
    #[default]
    Every,
    /// The changes when a gesture settles, with the selections that the gesture wrote before it,
    /// so brushes and navigations report alike.
    Settled,
}

/// A plot whose selection can pre-aggregate, under the pointer before a gesture, which a host can
/// prepare data for, such as a table of the other views' aggregates by the selection's keys: its
/// selection, the owner of its clauses with its partition values, and each dimension that its
/// clauses check. A box that selects whole cells of every dimension that it covers and a point
/// selection can pre-aggregate.
#[derive(Clone, Debug, PartialEq)]
pub struct SelectionFocus {
    pub selection: String,
    pub owner: Identity,
    pub dimensions: Vec<FocusDimension>,
}

/// A dimension of a focused selection: the column and the channel of the conditions that its
/// clauses write, and the grid of a box's cells, or `None` for the sets of a point selection's
/// keys and of the selection's scope, whose channel is unspecified.
#[derive(Clone, Debug, PartialEq)]
pub struct FocusDimension {
    pub column: String,
    pub channel: Channel,
    pub grid: Option<PixelGrid>,
}

impl SelectionFocus {
    /// The focus as the runner of the chart's queries takes it, such as a chart graph of
    /// avenger-query-graph: the selection by its name, the owner by the id of its clauses, and
    /// the column and the grid of each dimension. `None` for an owner with partition values, the
    /// owner of a facet, whose clauses a runner does not pre-aggregate, and for an owner without
    /// an id, which writes no clause.
    pub fn focus(&self) -> Option<avenger_selection::Focus> {
        if !self.owner.partition.is_empty() {
            return None;
        }
        Some(avenger_selection::Focus {
            selection: self.selection.clone(),
            owner: self.owner.given_id()?.to_string(),
            dimensions: (self.dimensions.iter())
                .map(|dimension| avenger_selection::FocusDimension {
                    column: dimension.column.clone(),
                    grid: dimension.grid.clone(),
                })
                .collect(),
        })
    }

    /// The message of the format of `focus`, as a page sends it to the host of its queries: the
    /// focus, or a message without one for no focus, as when the pointer leaves the plot. A focus
    /// that the format does not hold is no focus: the focus of an owner without an id, and a
    /// focus with a grid of a scale that has no message, such as a custom scale.
    pub fn to_message(focus: Option<&Self>) -> Result<FocusMessage, EvalError> {
        let focused = focus.and_then(|focus| {
            let dimensions = (focus.dimensions.iter())
                .map(|dimension| {
                    let builder = proto::FocusDimension::new(dimension.column.clone())
                        .channel(dimension.channel);
                    Some(match &dimension.grid {
                        Some(grid) => builder.grid(change::grid_to_format(grid)?),
                        None => builder,
                    })
                })
                .collect::<Option<Vec<_>>>()?;
            let partition = (focus.owner.partition.iter()).map(|(column, value)| {
                proto::PartitionValue::new(column.clone(), Value::scalar(value.clone()))
            });
            Some(
                proto::FocusedSelection::new(
                    focus.selection.clone(),
                    focus.owner.given_id()?,
                    dimensions,
                )
                .partition(partition),
            )
        });
        let mut builder = proto::SelectionFocus::builder();
        if let Some(focused) = focused {
            builder = builder.focused(focused);
        }
        Ok(FocusMessage::new(builder)?)
    }

    /// The focus of `message`, as the host of a chart's queries reads what a page sent, or `None`
    /// for a message without a focus.
    pub fn from_message(message: &FocusMessage) -> Option<Self> {
        let focused = message.message().focused.as_ref()?;
        let partition = (focused.partition.iter())
            .map(|value| {
                let found = value.value.as_ref().expect("a valid partition has a value");
                (value.column.clone(), message.value(found).clone())
            })
            .collect();
        Some(Self {
            selection: focused.selection.clone(),
            owner: Identity {
                id: Id::Given(focused.owner.clone()),
                partition,
            },
            dimensions: (focused.dimensions.iter())
                .map(|dimension| FocusDimension {
                    column: dimension.column.clone(),
                    channel: dimension.channel(),
                    grid: (dimension.grid.as_ref())
                        .map(|grid| change::grid_from_format(message, grid)),
                })
                .collect(),
        })
    }
}

/// The callback that hears the changes of an app.
pub(crate) type OnChange = Arc<dyn Fn(&ChartChange) + Send + Sync>;

/// The callback that hears the focus of an app's selections.
pub(crate) type OnFocus = Arc<dyn Fn(Option<&SelectionFocus>) + Send + Sync>;

/// The owner of a declaration's clauses and the name of a selection that it declares, which name
/// an area of a brush.
pub(crate) type SelectionArea = (Identity, String);

/// The tools that a plot or a layer declares, in the order of their declarations. A layer's tools
/// act on its marks alone, and its clauses are its own.
pub(crate) struct Declaration {
    /// The position of the plot in `Tree::plots`, and in the plots of an evaluation.
    pub(crate) plot: usize,
    /// The position of the layer among the plot's layers, for a layer's tools.
    pub(crate) layer: Option<usize>,
    pub(crate) tools: Vec<proto::Tool>,
    /// The titles of the columns of the layers whose marks the tools act on, by the layer's
    /// position among the plot's layers: the title of the first encoding of the layer that reads
    /// the column and sets one, as its axis or its legend shows it.
    pub(crate) titles: Vec<(usize, String, String)>,
    /// Caller/external column name aliases for each layer: `(layer_position, table_column,
    /// external_name)`.
    pub(crate) aliases: Vec<(usize, String, String)>,
}

fn encoding_column(encoding: &proto::Encoding) -> Option<&str> {
    match &encoding.kind {
        Some(encoding::Kind::ScaledField(column) | encoding::Kind::DirectField(column)) => {
            Some(column.as_str())
        }
        _ => None,
    }
}

/// The titles of the columns of `layer`: the title of the first encoding or detail entry that
/// reads each column and sets one.
fn titles(position: usize, layer: &Layer) -> Vec<(usize, String, String)> {
    let mut titles: Vec<(usize, String, String)> = Vec::new();
    for (_, encoding) in layer.mark.encodings() {
        let Some(column) = encoding_column(encoding) else {
            continue;
        };
        let title = encoding.title.as_deref().unwrap_or_default();
        if !title.is_empty() && !titles.iter().any(|(_, known, _)| known == column) {
            titles.push((position, column.to_string(), title.to_string()));
        }
    }
    for detail in layer.layer.detail() {
        let title = detail.title.as_deref().unwrap_or_default();
        if !title.is_empty() && !titles.iter().any(|(_, known, _)| known == &detail.column) {
            titles.push((position, detail.column.clone(), title.to_string()));
        }
    }
    titles
}

/// External caller names for table columns of `layer`, from `selection_field` on encodings and
/// `field` on `DetailField` entries.
fn aliases(position: usize, layer: &Layer) -> Vec<(usize, String, String)> {
    let mut aliases: Vec<(usize, String, String)> = Vec::new();
    for (_, encoding) in layer.mark.encodings() {
        let Some(column) = encoding_column(encoding) else {
            continue;
        };
        if !encoding.selection_field.is_empty()
            && encoding.selection_field != column
            && !aliases.iter().any(|(_, known, _)| known == column)
        {
            aliases.push((
                position,
                column.to_string(),
                encoding.selection_field.clone(),
            ));
        }
    }
    for detail in layer.layer.detail() {
        if !detail.field.is_empty()
            && detail.field != detail.column
            && !aliases.iter().any(|(_, known, _)| known == &detail.column)
        {
            aliases.push((position, detail.column.clone(), detail.field.clone()));
        }
    }
    aliases
}

fn collect_custom_tooltips(declarations: &[Declaration]) -> Vec<crate::tooltip::CustomTooltipSpec> {
    let mut specs = Vec::new();
    for decl in declarations {
        for tool in &decl.tools {
            if let Some(tool::Kind::Tooltip(tooltip)) = &tool.kind {
                if let Some(content) = &tooltip.content {
                    if !specs
                        .iter()
                        .any(|s: &crate::tooltip::CustomTooltipSpec| s.content == *content)
                    {
                        specs.push(crate::tooltip::CustomTooltipSpec {
                            content: content.clone(),
                        });
                    }
                }
            }
        }
    }
    specs
}

/// The tools that the plots and the layers of `chart` declare, built once when the app installs
/// the chart, so each tool finds its plots by a lookup.
fn declarations(chart: &Chart) -> Vec<Declaration> {
    let resolved = chart.resolve();
    let mut declarations = Vec::new();
    for (index, plot) in resolved.tree.plots.iter().enumerate() {
        let layers = &resolved.tree.layers[plot.layers.clone()];
        if !plot.plot.tools.is_empty() {
            declarations.push(Declaration {
                plot: index,
                layer: None,
                tools: plot.plot.tools.clone(),
                titles: (layers.iter().enumerate())
                    .flat_map(|(position, layer)| titles(position, layer))
                    .collect(),
                aliases: (layers.iter().enumerate())
                    .flat_map(|(position, layer)| aliases(position, layer))
                    .collect(),
            });
        }
        for (position, layer) in resolved.tree.layers[plot.layers.clone()].iter().enumerate() {
            let tools: Vec<proto::Tool> = (layer.layer.tools().iter())
                .filter_map(|declared| {
                    let kind = match declared.kind.clone()? {
                        layer_tool::Kind::Tooltip(tooltip) => tool::Kind::Tooltip(tooltip),
                        layer_tool::Kind::Select(select) => tool::Kind::Select(select),
                    };
                    Some(proto::Tool { kind: Some(kind) })
                })
                .collect();
            if !tools.is_empty() {
                declarations.push(Declaration {
                    plot: index,
                    layer: Some(position),
                    tools,
                    titles: titles(position, layer),
                    aliases: aliases(position, layer),
                });
            }
        }
    }
    declarations
}

/// A declaration of the last evaluation: its plot, the owner of its clauses, the marks that its
/// tools act on, the coordinates of its positions, and its tools.
pub(crate) struct Declared<'a> {
    pub(crate) index: usize,
    pub(crate) plot: &'a EvaluatedPlot,
    /// The position of the layer among the plot's layers, for a layer's declaration.
    pub(crate) layer: Option<usize>,
    pub(crate) owner: &'a Identity,
    pub(crate) marks: Vec<String>,
    pub(crate) coords: &'a PlotCoords,
    pub(crate) tools: &'a [proto::Tool],
    /// Whether the declaration is a plot's, whose navigation and selections share its area.
    pub(crate) plot_tools: bool,
    /// The titles of the columns of the marks that the tools act on: the name of a mark, a
    /// column, and its title.
    pub(crate) titles: Vec<(String, String, String)>,
    /// Caller/external column name aliases for the marks that the tools act on: the name of a
    /// mark, its table column, and its external name.
    pub(crate) aliases: Vec<(String, String, String)>,
}

/// Whether `clause` is the clause of `owner`: its id and its partition values. A clause names its
/// owner by id, and an owner without one writes no clause.
pub(crate) fn wrote(owner: &Identity, clause: &Clause) -> bool {
    owner.given_id() == Some(clause.owner.as_str()) && clause.partition.matches(&owner.partition)
}

/// The state of a chart app: the chart, prepared to evaluate at any size with the views of its
/// scales, the clauses of its selections, and its modes, and the plots of its last evaluation.
pub struct ChartAppState {
    pub(crate) interaction: crate::interaction::Interaction,
    pub(crate) evaluator: ChartEvaluator,
    /// The tools of the chart's plots and layers.
    declarations: Vec<Declaration>,
    pub(crate) plots: Vec<EvaluatedPlot>,
    pub(crate) boxes: Vec<avenger_chart_eval::EvaluatedBox>,
    pub(crate) warnings: Vec<EvalWarning>,
    /// Whether the host leaves the height of the app free, so the chart lays out at the width of
    /// the app and at the height that it needs at that width.
    pub(crate) free_height: bool,
    /// The size that the chart needs at the width of the app, as of the last evaluation: of every
    /// chart under a free height, and otherwise of a chart of widget leaves alone.
    pub(crate) content_size: Option<[f32; 2]>,
    /// The width that the chart needs, as of the last evaluation, while the app is narrower than
    /// it or near it.
    pub(crate) min_width: Option<f32>,
    /// The scales that navigations move in place of the scales whose domains read a selection,
    /// by plot and channel, until the next build writes them to their selections.
    pub(crate) moved: Vec<(Identity, Channel, ConfiguredScale)>,
    /// Whether a pan/zoom navigation gesture is currently in progress.
    pub(crate) navigating: bool,
    /// Last scene size passed to `ChartBuild::build`, used to mark resize-triggered viewport
    /// selection syncs as settled.
    pub(crate) last_size: Option<[f32; 2]>,
    /// Last viewport selection conditions written per active `(plot_identity, selection)`.
    /// Preserved across `install()` so chart refreshes (e.g. datashade re-bins) with an
    /// unchanged viewport do not re-emit spurious selection updates.
    pub(crate) viewport_clauses: Vec<(SelectionArea, Vec<Condition>)>,
    pub(crate) updates: ChartUpdates,
    on_change: Option<OnChange>,
    reports: Reports,
    on_focus: Option<OnFocus>,
    /// The selection under the pointer, as the app last reported it.
    pub(crate) focused: Option<SelectionFocus>,
    /// The selections written since the last report, in the order of their first writes.
    written: Vec<String>,
    /// Monotonic time of the current input or wake.
    pub(crate) now: Instant,
    /// When the app last reported a change, which throttles the reports of a gesture.
    reported: Option<Instant>,
    /// Each lasso with keys, by its area: its paths and the keys that they wrote, so a lasso
    /// stays drawn while its owner's clause holds those keys.
    pub(crate) lassos: Vec<(SelectionArea, Lasso<Vec<Scalar>>)>,
    /// The latest acknowledged chart `edit_revision`.
    pub(crate) edit_revision: u64,
    /// The preferences of the reader, such as the color scheme, which the chart's styles and the
    /// app's tooltips and brushes follow.
    pub(crate) preferences: Preferences,
    /// Physical screen pixels per logical CSS pixel reported in `size.<id>.pixel_ratio`.
    pub(crate) pixel_ratio: f32,
    /// The rows of the events that the app captures for its host.
    pub(crate) capture: Capture,
    /// Whether the host gives this chart keyboard focus.
    pub(crate) host_focused: bool,
    /// What holds the keyboard focus of the chart.
    pub(crate) keyboard: Option<KeyboardFocus>,
    /// Whether the focus of an instance shows its ring: the Tab key gave it the focus, or a key
    /// was pressed while it had the focus.
    pub(crate) visible: bool,
    pub(crate) popup: crate::listbox::Popup,
    pub(crate) form: crate::surface::Form,
    pub(crate) text_inputs: crate::text_input::TextInputs,
    /// The focusable instances of the last evaluation, in the order of the Tab key.
    pub(crate) stops: Arc<[crate::focus::Stop]>,
    pub(crate) on_tooltip_request: Option<crate::tooltip::OnTooltipRequest>,
    pub(crate) custom_tooltips: Vec<crate::tooltip::CustomTooltipSpec>,
    pub(crate) tooltip_async: Arc<std::sync::Mutex<crate::tooltip::TooltipAsyncState>>,
}

impl ChartAppState {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        chart: Chart,
        cascade: Arc<Cascade>,
        engine: &LabelEngine,
        registry: &Registry,
        updates: ChartUpdates,
        on_change: Option<OnChange>,
        reports: Reports,
        on_focus: Option<OnFocus>,
    ) -> Result<Self, EvalError> {
        let declarations = declarations(&chart);
        let custom_tooltips = collect_custom_tooltips(&declarations);
        let edit_revision = updates.initial_editors(&chart).revision();
        Ok(Self {
            interaction: Default::default(),
            evaluator: ChartEvaluator::new(chart, cascade, engine.clone(), registry.clone())?,
            declarations,
            plots: Vec::new(),
            boxes: Vec::new(),
            warnings: Vec::new(),
            free_height: false,
            content_size: None,
            min_width: None,
            moved: Vec::new(),
            navigating: false,
            last_size: None,
            viewport_clauses: Vec::new(),
            updates,
            on_change,
            reports,
            on_focus,
            focused: None,
            written: Vec::new(),
            now: Instant::now(),
            reported: None,
            lassos: Vec::new(),
            edit_revision,
            preferences: Preferences::default(),
            pixel_ratio: 1.0,
            capture: Capture::default(),
            host_focused: false,
            keyboard: None,
            visible: false,
            popup: Default::default(),
            form: Default::default(),
            text_inputs: Default::default(),
            stops: Arc::default(),
            on_tooltip_request: None,
            custom_tooltips,
            tooltip_async: Arc::default(),
        })
    }

    /// The preferences of the reader that the app draws at.
    pub fn preferences(&self) -> &Preferences {
        &self.preferences
    }

    /// The chart that the app shows.
    pub fn chart(&self) -> &Chart {
        self.evaluator.chart()
    }

    /// The evaluator of the chart, with the views of its scales and the clauses of its
    /// selections.
    pub fn evaluator(&self) -> &ChartEvaluator {
        &self.evaluator
    }

    /// The plots of the last evaluation.
    pub fn plots(&self) -> &[EvaluatedPlot] {
        &self.plots
    }

    /// The interactive boxes of the last evaluation.
    pub fn boxes(&self) -> &[avenger_chart_eval::EvaluatedBox] {
        &self.boxes
    }

    /// The events of the app since the last call, in the order of their inputs: a row of
    /// `avenger_chart::events` for each input of the window that the table of events holds,
    /// while [`ChartUpdates::capture_events`] asks for them. A press, a release, a move, a
    /// leave, a turn of the wheel, and a key each make a row, and a click and a double click
    /// make a row after the row of their release. A move replaces the move directly before it
    /// among the rows that the host has not taken, so a host that takes the rows once in each
    /// of its frames gets one move for a frame. Adjacent wheel rows with identical modifiers
    /// combine until this call. The latest row keeps the total travel and whether any input
    /// was consumed. `frame` of `avenger_chart::events` makes the
    /// batch of the rows, which the log of a document takes.
    ///
    /// A row holds the mark of the chart's scene under the pointer and its keys, when a layer
    /// of the row's plot draws it, the ids of the marks and of the facets of the plot, the keys
    /// of the facets, and the position of the pointer through the scales of each layer. The
    /// plot of a row is the plot under the pointer. During a press on a plot, it is the plot of
    /// the press, and a pointer that leaves the plot has the position of the plot's nearest
    /// edge. `consumed` holds for an input that a stream consumed or that stopped at a scene
    /// above the chart's.
    pub fn take_events(&mut self) -> Vec<Event> {
        self.capture.take()
    }

    /// Whether any `type = 'viewport'` rows are currently queued in this app.
    pub fn has_pending_viewports(&self) -> bool {
        self.capture.has_pending_viewports()
    }

    /// Whether any queued `type = 'viewport'` row requires layout settle (mount, size, plot_area,
    /// or pixel_ratio change) as opposed to a domain-only `navigate()` change.
    pub fn has_pending_viewport_settle(&self) -> bool {
        self.capture.has_pending_viewport_settle()
    }

    /// Unique `mark_id`s of queued `type = 'viewport'` rows, sorted for diagnostics.
    pub fn pending_viewport_ids(&self) -> Vec<String> {
        self.capture.pending_viewport_ids()
    }

    /// Removes and returns queued `type = 'viewport'` rows, preserving any other queued events.
    pub fn take_viewport_events(&mut self) -> Vec<Event> {
        self.capture.take_viewport_events()
    }

    /// Drops queued `type = 'viewport'` rows when a settle cap is reached.
    pub fn drop_pending_viewports(&mut self) -> Vec<String> {
        self.capture.drop_pending_viewports()
    }

    /// Active static viewport subscription configured for this app.
    pub fn viewport_subscription(&self) -> &avenger_chart::events::ViewportSubscription {
        &self.capture.viewport_subscription
    }

    /// The warnings of the last evaluation.
    pub fn warnings(&self) -> &[EvalWarning] {
        &self.warnings
    }

    /// The size that the chart needs at the width of the app, which a host that gives the chart
    /// the height of its content reads after each build. Under [`ChartApp::free_height`], it is
    /// the size that the chart laid out at: the width of the app, and the height that the chart
    /// needs at it. Otherwise it is that size for a chart of widget leaves alone, whatever the
    /// height of the app, and `None` for a chart with a plot, which takes the size of the app.
    /// `None` before the first evaluation.
    ///
    /// [`ChartApp::free_height`]: crate::ChartApp::free_height
    pub fn content_size(&self) -> Option<[f32; 2]> {
        self.content_size
    }

    /// Tell the chart whether it owns keyboard focus in the host before processing
    /// inputs or refreshing. Only a focused chart can autofocus a newly mounted field.
    pub fn set_host_focused(&mut self, focused: bool) {
        self.host_focused = focused;
    }

    /// Whether a control inside the chart owns keyboard focus.
    pub fn has_focus(&self) -> bool {
        self.keyboard.is_some()
    }

    /// A scrolling host changed the canvas under a stationary pointer. Recheck
    /// CSS on the next refresh without injecting a move into the event log.
    /// Pass `None` when the pointer lies outside the chart.
    pub fn set_style_pointer(&mut self, at: Option<[f32; 2]>) {
        self.interaction.reposition(at);
    }

    /// The popup bounds in chart pixels, for hosts with their own scroll region.
    pub fn popup_bounds(&self) -> Option<[f32; 4]> {
        self.form.bounds().or_else(|| self.popup.list())
    }

    /// The keys that the chart keeps from its page after its last inputs, as
    /// [`KeptKeys`](crate::KeptKeys) describes.
    pub fn kept_keys(&self) -> crate::KeptKeys {
        crate::focus::kept_keys(self)
    }

    /// The smallest width at which the chart lays out inside the app, while the app is narrower
    /// than it or within a few pixels of it: the width that holds the plots of a fixed width, the
    /// columns of a wrap at their minimum, and the guides. In a narrower app the chart reaches
    /// past the right edge, so a host that scrolls gives the app at least this width, and reads
    /// it after each build. `None` while the chart fits with room, and before the first
    /// evaluation.
    pub fn min_width(&self) -> Option<f32> {
        self.min_width
    }

    /// The names of the chart's modes that are on, which decide the tools that are active.
    pub fn modes(&self) -> Vec<&str> {
        self.evaluator.modes()
    }

    /// Whether a plot of the chart declares a navigation that is active in the chart's modes,
    /// so a wheel over the chart can zoom it. A host that scrolls its charts, such as a column
    /// of them, gives the wheel to a chart that navigates and scrolls over another. `false`
    /// before the first evaluation.
    pub fn navigates(&self) -> bool {
        self.declaring().any(|declared| {
            declared.plot_tools && crate::tools::navigation_of(self, declared.owner).is_some()
        })
    }

    /// Installs `update` in place of the current chart, which carries the views of its scales and
    /// the clauses of its selections by the update's options.
    pub(crate) fn install(&mut self, update: PreparedUpdate) -> Result<(), EvalError> {
        let PreparedUpdate { chart, options } = update;
        let declarations = declarations(chart.chart());
        let custom_tooltips = collect_custom_tooltips(&declarations);
        self.evaluator.install(chart, &options)?;
        self.declarations = declarations;
        self.custom_tooltips = custom_tooltips;
        self.moved.clear();
        let mut async_state = self
            .tooltip_async
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        async_state.data_revision += 1;
        async_state.generation += 1;
        async_state.active_key = None;
        async_state.ready = None;
        async_state.dirty = false;
        async_state.requested = false;
        Ok(())
    }

    pub(crate) fn tooltip_needs_refresh(&self) -> bool {
        let mut async_state = self
            .tooltip_async
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut async_state.dirty)
    }

    pub(crate) fn clear_custom_tooltip(&self) {
        let had_active = {
            let mut async_state = self
                .tooltip_async
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let had = async_state.active_key.take().is_some() || async_state.requested;
            if had {
                async_state.generation += 1;
                async_state.ready = None;
                async_state.dirty = false;
                async_state.requested = false;
            }
            had
        };
        if had_active {
            if let Some(cb) = &self.on_tooltip_request {
                cb(None);
            }
        }
    }

    pub(crate) fn custom_tooltip_tag(&self, content: &proto::TooltipContent) -> Option<usize> {
        self.custom_tooltips
            .iter()
            .position(|spec| spec.content == *content)
    }

    /// Refits the layout when the chart shows no view, as after a double click returned its last
    /// plot home: the chart then shows its fitted domains, in the layout of those domains.
    pub(crate) fn refit_at_home(&mut self) {
        if !self.evaluator.shows_views() {
            self.evaluator.refit_layout();
        }
    }

    /// The declarations of the last evaluation, whose tools key their state by the identities of
    /// their owners.
    pub(crate) fn declaring(&self) -> impl Iterator<Item = Declared<'_>> {
        self.declarations.iter().filter_map(|declaration| {
            let plot = self.plots.get(declaration.plot)?;
            plot.input_bounds()?;
            let (owner, marks, coords) = match declaration.layer {
                None => {
                    let marks = (plot.layers.iter())
                        .flat_map(|layer| layer.marks.iter().cloned())
                        .collect();
                    (&plot.identity, marks, &plot.coords)
                }
                Some(position) => {
                    let layer = plot.layers.get(position).filter(|l| !l.suppressed)?;
                    (&layer.identity, layer.marks.clone(), &layer.coords)
                }
            };
            let expand = |entries: &[(usize, String, String)]| {
                entries
                    .iter()
                    .flat_map(|(position, column, value)| {
                        let marks = plot.layers.get(*position).map(|layer| &layer.marks);
                        (marks.into_iter().flatten())
                            .map(|mark| (mark.clone(), column.clone(), value.clone()))
                    })
                    .collect()
            };
            let titles = expand(&declaration.titles);
            let aliases = expand(&declaration.aliases);
            Some(Declared {
                index: declaration.plot,
                plot,
                layer: declaration.layer,
                owner,
                marks,
                coords,
                tools: &declaration.tools,
                plot_tools: declaration.layer.is_none(),
                titles,
                aliases,
            })
        })
    }

    /// The index and the plot of the last evaluation with `identity`.
    pub(crate) fn plot(&self, identity: &Identity) -> Option<(usize, &EvaluatedPlot)> {
        (self.plots.iter().enumerate()).find(|(_, plot)| plot.identity == *identity)
    }

    /// Find a tool's plot without assembling its mark and tooltip lists on each pointer move.
    pub(crate) fn tool_plot(&self, owner: &Identity) -> Option<(usize, &EvaluatedPlot)> {
        self.plots.iter().enumerate().find(|(_, p)| {
            &p.identity == owner
                || p.layers
                    .iter()
                    .any(|l| !l.suppressed && &l.identity == owner)
        })
    }

    /// The declaration of the last evaluation whose owner is `owner`.
    pub(crate) fn declared(&self, owner: &Identity) -> Option<Declared<'_>> {
        self.declaring().find(|declared| declared.owner == owner)
    }

    /// The resolution of the selection `name`.
    pub(crate) fn resolution(&self, name: &str) -> Resolution {
        (self.evaluator.selections().get(name)).map_or(Resolution::Union, |state| state.resolution)
    }

    /// The clause of the selection `name` that `owner` shows: the one clause of a global
    /// selection, or else its own.
    pub(crate) fn clause(&self, name: &str, owner: &Identity) -> Option<&Clause> {
        let state = self.evaluator.selections().get(name)?;
        match state.resolution {
            Resolution::Global => state.clauses.first(),
            _ => (state.clauses.iter()).find(|clause| wrote(owner, clause)),
        }
    }

    /// Writes the clause of `owner` to the selection `name`: `conditions`, or no clause without
    /// conditions. It replaces every clause of a global selection, and otherwise the owner's own,
    /// and the next report holds the selection.
    pub(crate) fn write(&mut self, name: &str, owner: &Identity, conditions: Vec<Condition>) {
        let resolution = self.resolution(name);
        let mut selections = self.evaluator.selections().clone();
        let state = (selections.entry(name.to_string()))
            .or_insert_with(|| SelectionState::new(resolution, Vec::new()));
        match resolution {
            Resolution::Global => state.clauses.clear(),
            _ => state.clauses.retain(|clause| !wrote(owner, clause)),
        }
        if !conditions.is_empty() {
            let id = owner.given_id();
            let mut clause = Clause::new(id.expect("the owner of a selection has an id"));
            for (column, value) in &owner.partition {
                clause = clause.partition(column, Scalar(value.clone()));
            }
            clause.conditions = conditions;
            state.clauses.push(clause);
        }
        self.evaluator.set_selections(selections);
        self.touch(name);
    }

    /// Holds the selection `name` in the next report, such as a selection that a navigation
    /// wrote before it settled.
    pub(crate) fn touch(&mut self, name: &str) {
        if !self.written.iter().any(|written| written == name) {
            self.written.push(name.to_string());
        }
    }

    /// Sets the clauses of the selection `name` with the resolution that it has, and leaves a
    /// selection that the chart does not define undefined.
    pub(crate) fn set_clauses(&mut self, name: &str, clauses: Vec<Clause>) {
        let Some(resolution) =
            (self.evaluator.selections().get(name)).map(|state| state.resolution)
        else {
            return;
        };
        self.set_selection(name, Some(SelectionState::new(resolution, clauses)));
    }

    /// Turns on the modes `names` that the chart declares, and turns off its other toggles.
    pub(crate) fn set_modes_on(&mut self, names: &[String]) {
        let declared: Vec<(String, bool)> = (self.chart().message().modes.iter())
            .map(|mode| (mode.name.clone(), mode.group.is_empty()))
            .collect();
        for (name, toggle) in declared {
            match names.contains(&name) {
                true => self.evaluator.set_mode(name, true),
                false if toggle => self.evaluator.set_mode(name, false),
                false => {}
            }
        }
    }

    /// Sets the state of the selection `name`, or removes it for `None`.
    pub(crate) fn set_selection(&mut self, name: &str, state: Option<SelectionState>) {
        let mut selections: BTreeMap<String, SelectionState> = self.evaluator.selections().clone();
        match state {
            Some(state) => selections.insert(name.to_string(), state),
            None => selections.remove(name),
        };
        self.evaluator.set_selections(selections);
    }

    /// Reports `focus` when it differs from the focus that the app last reported.
    pub(crate) fn focus(&mut self, focus: Option<SelectionFocus>) {
        if self.focused == focus {
            return;
        }
        self.focused = focus;
        if let Some(on_focus) = &self.on_focus {
            on_focus(self.focused.as_ref());
        }
    }

    /// Reports `change` with the selections written since the last report and their clauses, and
    /// the variables set since then and their values. It reports nothing without a domain, a
    /// projection, a selection, a variable, or modes, and with [`Reports::Settled`], nothing
    /// before the gesture settles, whose report holds the selections written and the variables
    /// set until then.
    pub(crate) fn report(&mut self, mut change: ChartChange) {
        if self.reports == Reports::Settled && !change.settled {
            return;
        }
        // A gesture of select tools or of a widget reports at most once in their throttle, and
        // the selections that it wrote and the variables that it set meanwhile join its next
        // report.
        let selecting = change.domains.is_empty()
            && change.projections.is_empty()
            && change.modes.is_none()
            && !self.written.is_empty();
        if selecting && !change.settled {
            let throttle = self.throttle();
            if (self.reported)
                .is_some_and(|reported| self.now.saturating_duration_since(reported) < throttle)
            {
                return;
            }
        }
        change.selections = std::mem::take(&mut self.written)
            .into_iter()
            .map(|name| {
                let clauses =
                    (self.evaluator.selections().get(&name)).map(|state| state.clauses.clone());
                (name, clauses.unwrap_or_default())
            })
            .collect();
        if change.is_empty() {
            return;
        }
        if let Some(on_change) = &self.on_change {
            on_change(&change);
        }
        self.reported = Some(self.now);
    }

    /// The throttle of the reports of the selections written and the variables set since the last
    /// report: the least throttle of the select or navigate tools that write the selections, or
    /// the throttle of a tool that sets none.
    fn throttle(&self) -> Duration {
        let milliseconds = (self.declarations.iter())
            .flat_map(|declaration| {
                let plot = declaration.plot;
                declaration
                    .tools
                    .iter()
                    .filter_map(move |tool| match &tool.kind {
                        Some(proto::tool::Kind::Select(select))
                            if self.written.contains(&select.selection) =>
                        {
                            Some(select.throttle.unwrap_or(THROTTLE))
                        }
                        Some(proto::tool::Kind::Navigate(navigate)) => {
                            if !navigate.selection.is_empty()
                                && self.written.contains(&navigate.selection)
                            {
                                Some(navigate.throttle.unwrap_or(THROTTLE))
                            } else if navigate.selection.is_empty() && navigate.throttle.is_some() {
                                let writes_written = self
                                    .plots
                                    .get(plot)
                                    .into_iter()
                                    .flat_map(|p| p.kind.navigated().iter().copied())
                                    .filter(|channel| {
                                        navigate.channels.is_empty()
                                            || navigate.channels.contains(&(*channel as i32))
                                    })
                                    .any(|channel| {
                                        self.evaluator
                                            .domain_selection(plot, channel)
                                            .is_some_and(|name| self.written.contains(&name))
                                    });
                                writes_written.then_some(navigate.throttle).flatten()
                            } else {
                                None
                            }
                        }
                        _ => None,
                    })
            })
            .min()
            .unwrap_or(THROTTLE);
        Duration::from_millis(milliseconds.into())
    }
}

/// The throttle of a select tool that sets none, in milliseconds.
const THROTTLE: u32 = 20;
