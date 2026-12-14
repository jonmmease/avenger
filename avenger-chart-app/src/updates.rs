//! The one path by which a host changes a chart app: `ChartUpdates`, a handle that any thread clones
//! and sends to, which carries updates of the chart and of the style inputs, and the commands of the
//! app's state. The app prepares each new chart as a job of its runtime, never on the sending
//! thread and never on the render loop, and it applies the updates and the commands in the order
//! of the calls. A native host that draws frame after frame can wait a moment at its frame for
//! the chart that prepares, with [`ChartUpdates::settle`], so the frame shows a chart that
//! arrived as the frame started.

use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use arrow::array::ArrayRef;
use avenger_app::{
    task::{BoxError, Task},
    waker::{AppWaker, Refresh},
};
use avenger_chart::Chart;
use avenger_chart_eval::{
    Carry, EvalError, Fit, Fitted, Layout, PreparedChart, Registry, ScaleIdentity, UpdateOptions,
    Views,
};
use avenger_selection::{Clause, SelectionState};
use avenger_style::{Cascade, Preferences};
use avenger_typst_label::LabelEngine;

/// An update of a chart app: a new chart with what the app carries over from the chart that it
/// replaces, new style inputs as the cascade of a style table, or both. The chart carries the
/// fitted domain of each scale and the fit of each projection ([`Fit`]), the views of pans and
/// zooms ([`Views`]), the clauses of each selection ([`Carry`]), and the layout ([`Layout`]). A
/// chart converts to an update with the defaults, which fit each scale and each projection to the
/// new rows, keep the views and the clauses, and hold the layout.
#[derive(Clone, Default)]
#[must_use]
pub struct ChartUpdate {
    chart: Option<Chart>,
    styles: Option<Arc<Cascade>>,
    options: UpdateOptions,
    interaction: Option<u32>,
}

impl ChartUpdate {
    /// An update to `chart`, with the defaults.
    pub fn new(chart: Chart) -> Self {
        Self {
            chart: Some(chart),
            ..Self::default()
        }
    }

    /// An update of the style inputs alone: the cascade of a new style table, such as after an
    /// edit of a stylesheet, which keeps the chart and its encoded rows.
    pub fn styles(cascade: Arc<Cascade>) -> Self {
        Self {
            styles: Some(cascade),
            ..Self::default()
        }
    }

    /// The update with new style inputs too.
    pub fn with_styles(mut self, cascade: Arc<Cascade>) -> Self {
        self.styles = Some(cascade);
        self
    }

    /// The input batch that produced this replacement in the active view.
    /// Omitting it leaves keyboard focus alone when new fields appear.
    pub fn after_input(mut self, interaction: Option<u32>) -> Self {
        self.interaction = interaction;
        self
    }

    /// The fit of every scale and every projection without an override, `Fit::Refit` by default.
    pub fn fit(mut self, fit: Fit) -> Self {
        self.options = self.options.fit(fit);
        self
    }

    /// The fit of the scale or the projection with `identity`, in place of the fit of every scale
    /// and every projection.
    pub fn fit_of(mut self, identity: impl Into<Fitted>, fit: Fit) -> Self {
        self.options = self.options.fit_of(identity, fit);
        self
    }

    /// Whether the scales keep the views of pans and zooms, `Views::Keep` by default.
    pub fn views(mut self, views: Views) -> Self {
        self.options = self.options.views(views);
        self
    }

    /// Whether the new chart holds the layout of the chart that it replaces, `Layout::Hold` by
    /// default: no strip around the plots of the new chart is smaller than it was, so the plots
    /// stay where they are unless a strip needs more room. A host passes `Layout::Refit` for a new
    /// version of the chart, such as after an edit of its source, so each strip takes the size of
    /// its content.
    pub fn layout(mut self, layout: Layout) -> Self {
        self.options = self.options.layout(layout);
        self
    }

    /// The carry of every selection without an override, `Carry::Keep` by default.
    pub fn selections(mut self, carry: Carry) -> Self {
        self.options = self.options.selections(carry);
        self
    }

    /// The carry of the selection `name`, in place of the carry of every selection.
    pub fn selection(mut self, name: impl Into<String>, carry: Carry) -> Self {
        self.options = self.options.selection(name, carry);
        self
    }
}

impl From<Chart> for ChartUpdate {
    fn from(chart: Chart) -> Self {
        Self::new(chart)
    }
}

/// A new chart prepared to install, with the options of its update.
pub(crate) struct PreparedUpdate {
    pub(crate) chart: PreparedChart,
    pub(crate) options: UpdateOptions,
}

// Track text-field lifetimes when charts arrive. A newer chart can overtake
// preparation of an intermediate chart where the editor was absent.
#[derive(Clone, Default)]
pub(crate) struct Editors(Arc<BTreeMap<String, Editor>>);

#[derive(Clone)]
struct Editor {
    binding: (String, Option<String>, bool, bool),
    generation: u64,
    interaction: Option<u32>,
}

impl Editors {
    fn next(chart: &Chart, previous: &Self, generation: u64, interaction: Option<u32>) -> Self {
        use avenger_chart::proto::{self, widget::Kind, TextInputUpdate};
        if chart.variables().is_empty() {
            return Self::default();
        }
        // Read only declarations, without resolving scales and layout on the
        // sender's thread. Chart validation already checked copies agree.
        fn visit(node: &proto::Node, widget: &mut impl FnMut(&proto::Widget)) {
            use proto::node::Node;
            match &node.node {
                Some(Node::Widget(leaf)) => leaf.widget.iter().for_each(widget),
                Some(Node::Plot(plot)) => plot.widgets.iter().for_each(widget),
                Some(Node::Concat(c)) => c.children.iter().for_each(|n| visit(n, widget)),
                Some(Node::Wrap(w)) => w.children.iter().for_each(|n| visit(n, widget)),
                Some(Node::Empty(_)) | None => {}
            }
        }
        let mut editors = BTreeMap::new();
        visit(chart.root(), &mut |widget| {
            let Some(Kind::TextInput(input)) = &widget.kind else {
                return;
            };
            let binding = (
                widget.variable().unwrap().to_owned(),
                input.submissions.clone(),
                input.update() == TextInputUpdate::Submit,
                input.clear_on_submit(),
            );
            let editor = previous
                .0
                .get(&widget.id)
                .filter(|old| old.binding == binding)
                .cloned()
                .unwrap_or(Editor {
                    binding,
                    generation,
                    interaction,
                });
            editors.insert(widget.id.clone(), editor);
        });
        Self(Arc::new(editors))
    }

    pub(crate) fn generation(&self, id: &str) -> Option<u64> {
        self.0.get(id).map(|e| e.generation)
    }

    pub(crate) fn interaction(&self, id: &str) -> Option<u32> {
        self.0.get(id)?.interaction
    }
}

/// A command that waits for the app's next build, in the order of the calls.
enum Command {
    /// An update: the sequence number of its chart, which the task of the handle prepares, and its
    /// style inputs.
    Update {
        chart: Option<u64>,
        editors: Editors,
        styles: Option<Arc<Cascade>>,
    },
    Mode(String, bool),
    /// The state of a selection, or `None` to clear it.
    Selection(String, Option<SelectionState>),
    /// The clauses of a selection, with the resolution that the chart gives it.
    Clauses(String, Vec<Clause>),
    /// The value of a variable.
    Variable(String, ArrayRef),
    /// The modes that are on, which turn off the chart's other toggles.
    ModesOn(Vec<String>),
    /// The domains of scale views by the identity of their scale.
    Views(Vec<(ScaleIdentity, ArrayRef)>),
    /// The removal of every scale view.
    ResetViews,
    /// A refit of the layout.
    RefitLayout,
    Preferences(Preferences),
    /// Whether the app captures the events of its inputs.
    CaptureEvents(bool),
}

/// What the app applies at a build: a prepared chart, new style inputs, a mode on or off, the
/// state of a selection, the value of a variable, or the reader's preferences, in the order of
/// the calls.
pub(crate) enum Applied {
    Chart(Box<PreparedUpdate>, Editors),
    Styles(Arc<Cascade>),
    Mode(String, bool),
    Selection(String, Option<SelectionState>),
    Clauses(String, Vec<Clause>),
    Variable(String, ArrayRef),
    ModesOn(Vec<String>),
    Views(Vec<(ScaleIdentity, ArrayRef)>),
    ResetViews,
    RefitLayout,
    Preferences(Preferences),
    CaptureEvents(bool),
}

/// A chart whose preparation waits for an app to bind the handle.
struct Unprepared {
    sequence: u64,
    chart: Chart,
    options: UpdateOptions,
}

#[derive(Default)]
struct Queue {
    commands: VecDeque<Command>,
    editors: Editors,
    installed: Editors,
    /// The sequence number of the next chart.
    next: u64,
    /// The newest chart sent before an app bound the handle.
    unprepared: Option<Unprepared>,
    waker: Option<AppWaker>,
    /// The label engine and the registry of the app, which prepare the charts.
    preparer: Option<(LabelEngine, Registry)>,
}

/// The one handle through which a host changes a chart app, from any thread: updates of the chart
/// and of the style inputs, the chart's modes, the states of selections, and the values of
/// variables. The app applies
/// them in the order of the calls at its builds. It prepares each new chart as a job of its
/// runtime, so a native host gives the built app a multi-thread runtime with
/// `AvengerApp::with_runtime`. Updates that wait together merge: a newer chart overtakes the
/// preparation of an older one, whose options it replaces, and the commands between them still
/// apply in order. A chart that is prepared applies at the next build, also while a newer chart
/// prepares, so the app shows each chart of a host that sends one in each frame. A chart that fails to prepare keeps the app's chart, and [`ChartUpdates::error`]
/// reports its error. Clones share the handle, which serves one app.
#[derive(Clone, Default)]
pub struct ChartUpdates {
    queue: Arc<Mutex<Queue>>,
    task: Task<u64, Arc<Mutex<Option<PreparedUpdate>>>>,
}

impl ChartUpdates {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn initial_editors(&self, chart: &Chart) -> Editors {
        let mut queue = self.queue();
        // The first queued chart may predate the app. Reuse its generation
        // for bindings that were present from the start.
        let first = queue.commands.iter().find_map(|command| match command {
            Command::Update {
                chart: Some(_),
                editors,
                ..
            } => Some(editors),
            _ => None,
        });
        let initial = Editors::next(chart, first.unwrap_or(&Editors::default()), 0, None);
        queue.installed = initial.clone();
        if queue.next == 0 {
            queue.editors = initial.clone();
        }
        initial
    }

    pub(crate) fn current_editor(&self, id: &str, installed: &Editors) -> bool {
        self.queue().editors.generation(id) == installed.generation(id)
    }

    /// Sends `update`, such as a bare chart with the default options.
    pub fn send(&self, update: impl Into<ChartUpdate>) {
        let ChartUpdate {
            chart,
            styles,
            options,
            interaction,
        } = update.into();
        let (waker, request) = {
            let mut queue = self.queue();
            let sequence = chart.as_ref().map(|_| {
                let sequence = queue.next;
                queue.next += 1;
                sequence
            });
            let editors = if let Some(chart) = &chart {
                queue.editors = Editors::next(chart, &queue.editors, queue.next, interaction);
                queue.editors.clone()
            } else {
                Editors::default()
            };
            queue.commands.push_back(Command::Update {
                chart: sequence,
                editors,
                styles,
            });
            let request = match (sequence.zip(chart), &queue.preparer) {
                (Some((sequence, chart)), Some((engine, registry))) => {
                    Some((sequence, chart, options, engine.clone(), registry.clone()))
                }
                (Some((sequence, chart)), None) => {
                    queue.unprepared = Some(Unprepared {
                        sequence,
                        chart,
                        options,
                    });
                    None
                }
                (None, _) => None,
            };
            (queue.waker.clone(), request)
        };
        if let Some((sequence, chart, options, engine, registry)) = request {
            self.prepare(sequence, chart, options, engine, registry);
        }
        if let Some(waker) = waker {
            waker.request(Refresh::Rebuild);
        }
    }

    /// Turns the chart's mode `name` on or off, as a mode widget does: turning on a mode of a group
    /// turns off the group's other modes, and turning one off does nothing. A mode that the chart
    /// does not declare is off until a chart that declares it is installed. The app reports no
    /// change.
    pub fn set_mode(&self, name: impl Into<String>, on: bool) {
        self.command(Command::Mode(name.into(), on));
    }

    /// Sets the state of the selection `name`, such as to restore a saved selection. The app
    /// draws its brushes and styles its rows, and reports no change.
    pub fn set_selection(&self, name: &str, state: SelectionState) {
        self.command(Command::Selection(name.to_string(), Some(state)));
    }

    /// Clears the selection `name`.
    pub fn clear_selection(&self, name: &str) {
        self.command(Command::Selection(name.to_string(), None));
    }

    /// Sets the clauses of the selection `name`, with the resolution that the chart gives it, such
    /// as the clauses of a [`ChartChange`](crate::ChartChange) from another app or a saved state.
    /// No clauses clear the selection. A selection that the chart does not define stays undefined,
    /// so a host can send one chart's selections to another that defines only some of them. The
    /// app draws its brushes and styles its rows, and reports no change.
    pub fn set_clauses(&self, name: &str, clauses: Vec<Clause>) {
        self.command(Command::Clauses(name.to_string(), clauses));
    }

    /// Sets the variable `name` to `value`, a scalar of the type of the variable, such as the
    /// value of a [`ChartChange`](crate::ChartChange) from another app or a saved state. The
    /// widgets of the variable draw the value, and the extent of a slider holds a value outside
    /// its domain. A variable that the chart does not declare, and a value of another type than
    /// the variable's, set nothing, so a host can send one chart's variables to another that
    /// declares only some of them. The app reports no change.
    pub fn set_variable(&self, name: &str, value: ArrayRef) {
        self.command(Command::Variable(name.to_string(), value));
    }

    /// Turns on the modes `names`, as the modes of a [`ChartChange`](crate::ChartChange) or a saved
    /// state name them, and turns off the chart's other toggles. A mode of a group turns off as
    /// another mode of its group turns on, and a mode that the chart does not declare is left out.
    /// The app reports no change.
    pub fn set_modes_on(&self, names: Vec<String>) {
        self.command(Command::ModesOn(names));
    }

    /// Sets the views of the scales `views`, each the domain that a scale shows by the identity of
    /// the scale, as the domains of a [`ChartChange`](crate::ChartChange) or a saved state give
    /// them. A scale that the chart does not have, or that a navigation cannot move, keeps its fit.
    /// The app reports no change.
    pub fn set_views(&self, views: Vec<(ScaleIdentity, ArrayRef)>) {
        self.command(Command::Views(views));
    }

    /// Removes every scale view, so that each scale fits its domain again. When the chart then
    /// shows no view of a projection either, its layout refits. The app reports no change.
    pub fn reset_views(&self) {
        self.command(Command::ResetViews);
    }

    /// Refits the layout: each strip around the plots takes the size of its content, as in a
    /// chart that draws for the first time. Between refits the app holds its layout, so its plots
    /// stay still while the content around them changes. The app refits when its size changes,
    /// when its style inputs change, and when a double click returns its last plot home. The app
    /// reports no change.
    pub fn refit_layout(&self) {
        self.command(Command::RefitLayout);
    }

    /// Sets the preferences of the reader, such as the color scheme, which `@media` conditions of
    /// the chart's styles test, and which the app's widgets, tooltips, and brushes follow. A
    /// host whose surface turns dark sends the dark color scheme with the styles of its new
    /// background. The app reports no change.
    pub fn set_preferences(&self, preferences: Preferences) {
        self.command(Command::Preferences(preferences));
    }

    /// Starts or stops the capture of the events of the app: a row of the events of a document
    /// for each input of the app's window, which the host takes with
    /// [`ChartAppState::take_events`](crate::ChartAppState::take_events). A host starts the
    /// capture while a query of its document reads the events. The app captures nothing by
    /// default, and reports no change.
    pub fn capture_events(&self, on: bool) {
        self.command(Command::CaptureEvents(on));
    }

    /// The error of the last chart that failed to prepare, until a newer chart.
    pub fn error(&self) -> Option<Arc<BoxError>> {
        self.task.error()
    }

    /// Waits on this thread until the chart that prepares is prepared, or until `deadline`, so
    /// the app's next build applies the chart. A host calls it at a frame, before the app's
    /// refresh, with a deadline that leaves the frame the time to draw: a chart that arrives as
    /// a frame starts then shows in that frame, where its preparation would otherwise end just
    /// after the frame's build. The call returns at once when no chart prepares.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn settle(&self, deadline: std::time::Instant) {
        self.task.wait(deadline);
    }

    /// Whether a chart waits to prepare or prepares.
    pub fn pending(&self) -> bool {
        self.task.pending().is_some() || self.queue().unprepared.is_some()
    }

    fn command(&self, command: Command) {
        let waker = {
            let mut queue = self.queue();
            queue.commands.push_back(command);
            queue.waker.clone()
        };
        if let Some(waker) = waker {
            waker.request(Refresh::Rebuild);
        }
    }

    /// Prepares the chart of the update `sequence` as a job of the app's runtime.
    fn prepare(
        &self,
        sequence: u64,
        chart: Chart,
        options: UpdateOptions,
        engine: LabelEngine,
        registry: Registry,
    ) {
        self.task.request(sequence, move |_cancel| async move {
            let chart = PreparedChart::new(chart, &engine, &registry)?;
            let update = PreparedUpdate { chart, options };
            Ok::<_, EvalError>(Arc::new(Mutex::new(Some(update))))
        });
    }

    /// The task that prepares the charts, which the app attaches.
    pub(crate) fn task(&self) -> &Task<u64, Arc<Mutex<Option<PreparedUpdate>>>> {
        &self.task
    }

    /// Binds the handle to its app: the waker that a command wakes, and the label engine and the
    /// registry that prepare the charts. A chart sent before prepares now.
    pub(crate) fn bind(&self, waker: AppWaker, engine: &LabelEngine, registry: &Registry) {
        let (waiting, unprepared) = {
            let mut queue = self.queue();
            queue.waker = Some(waker.clone());
            queue.preparer = Some((engine.clone(), registry.clone()));
            (!queue.commands.is_empty(), queue.unprepared.take())
        };
        if let Some(Unprepared {
            sequence,
            chart,
            options,
        }) = unprepared
        {
            self.prepare(sequence, chart, options, engine.clone(), registry.clone());
        }
        if waiting {
            waker.request(Refresh::Rebuild);
        }
    }

    /// What the app applies at a build, in the order of the calls: every command up to the first
    /// update whose chart still prepares. A prepared chart applies, also when a newer chart
    /// waits behind it. A chart whose preparation a newer chart stopped applies nothing, and a
    /// chart that failed to prepare applies nothing, with its error in [`ChartUpdates::error`].
    pub(crate) fn take(&self) -> Vec<Applied> {
        let mut queue = self.queue();
        let mut applied = Vec::new();
        while let Some(command) = queue.commands.pop_front() {
            match command {
                Command::Mode(mode, on) => applied.push(Applied::Mode(mode, on)),
                Command::Selection(name, state) => applied.push(Applied::Selection(name, state)),
                Command::Clauses(name, clauses) => applied.push(Applied::Clauses(name, clauses)),
                Command::Variable(name, value) => applied.push(Applied::Variable(name, value)),
                Command::ModesOn(names) => applied.push(Applied::ModesOn(names)),
                Command::Views(views) => applied.push(Applied::Views(views)),
                Command::ResetViews => applied.push(Applied::ResetViews),
                Command::RefitLayout => applied.push(Applied::RefitLayout),
                Command::Preferences(preferences) => {
                    applied.push(Applied::Preferences(preferences))
                }
                Command::CaptureEvents(on) => applied.push(Applied::CaptureEvents(on)),
                Command::Update {
                    chart,
                    styles,
                    editors,
                } => {
                    if let Some(styles) = styles {
                        applied.push(Applied::Styles(styles));
                    }
                    let Some(sequence) = chart else {
                        continue;
                    };
                    let latest = self.task.latest();
                    if let Some(done) = latest.filter(|done| done.key == sequence) {
                        let update = (done.value.lock())
                            .unwrap_or_else(PoisonError::into_inner)
                            .take();
                        if let Some(update) = update {
                            queue.installed = editors.clone();
                            applied.push(Applied::Chart(Box::new(update), editors));
                        }
                        continue;
                    }
                    let preparing = self.task.pending() == Some(sequence)
                        || queue.unprepared.as_ref().map(|chart| chart.sequence) == Some(sequence);
                    // The later commands wait for a chart that prepares, and a chart that failed
                    // applies nothing.
                    if preparing {
                        queue.commands.push_front(Command::Update {
                            chart: Some(sequence),
                            editors,
                            styles: None,
                        });
                        break;
                    }
                    // A failed replacement leaves the displayed editor in charge.
                    if sequence + 1 == queue.next {
                        queue.editors = queue.installed.clone();
                    }
                }
            }
        }
        applied
    }

    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
