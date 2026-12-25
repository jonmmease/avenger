//! The selections and the variables that the live charts of a view share: each change that a
//! live chart reports gives its clauses and the values of its variables to the view's other live
//! charts, and a live chart that builds later takes them too, so a brush in one chart restyles
//! every chart of the result, and the copies of a widget in two charts show one value.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};

use arrow::array::RecordBatch;
use avenger_chart::events::{Event, ViewportSubscription};
use avenger_chart_app::{ChartChange, ChartUpdates, SelectionFocus, TooltipRequest};
use avenger_selection::{Clause, Focus};
use eframe::egui;

use crate::live::{LiveChart, OnChange, OnFocus};

/// A host's callback that hears the focus of each live chart: the id of the chart in egui, and
/// the selection that is about to move there, as a runner of queries takes it, or `None` when
/// none is.
pub(crate) type HostFocus = Arc<dyn Fn(egui::Id, Option<Focus>) + Send + Sync>;

/// A host's callback that hears custom tooltip requests for each live chart.
pub(crate) type HostTooltipRequest =
    Arc<dyn Fn(egui::Id, Option<TooltipRequest>, ChartUpdates) + Send + Sync>;

/// A host's callback that hears the events of the live charts of a view: a frame of
/// `avenger_chart::events`, with the rows of one frame of the window.
pub(crate) type OnEvents = Arc<dyn Fn(RecordBatch) + Send + Sync>;

/// The events of the live charts of a view: whether the charts capture them, and the rows that
/// the charts captured and the view has not given its host. Its clones share them, so the
/// charts of the tables of a column write to the events of the column.
#[derive(Clone, Default)]
pub(crate) struct Events(Arc<Captured>);

#[derive(Default)]
struct Captured {
    capture: AtomicBool,
    viewport_subscription: Mutex<ViewportSubscription>,
    rows: Mutex<Vec<Event>>,
}

impl Events {
    /// Has the live charts capture their events from their next frame, or stop.
    pub(crate) fn set_capture(&self, on: bool) {
        self.0.capture.store(on, Ordering::SeqCst);
    }

    /// Whether the live charts capture their events.
    pub(crate) fn capture(&self) -> bool {
        self.0.capture.load(Ordering::SeqCst)
    }

    /// Configures which laid-out elements emit `type = 'viewport'` rows.
    pub(crate) fn set_viewport_subscription(&self, subscription: ViewportSubscription) {
        let mut held = self
            .0
            .viewport_subscription
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *held = subscription;
    }

    /// Active static viewport subscription for live charts in this view.
    pub(crate) fn viewport_subscription(&self) -> ViewportSubscription {
        self.0
            .viewport_subscription
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Adds the rows `rows` of a chart, after the rows of the charts that showed before it.
    pub(crate) fn push(&self, rows: Vec<Event>) {
        let mut held = self.0.rows.lock().unwrap_or_else(PoisonError::into_inner);
        held.extend(rows);
    }

    /// Gives `on_events` the rows since the last call as one frame, when there are some.
    pub(crate) fn give(&self, on_events: &OnEvents) {
        let rows = {
            let mut held = self.0.rows.lock().unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut *held)
        };
        if !rows.is_empty() {
            on_events(avenger_chart::events::frame(&rows));
        }
    }
}

/// A change that a live chart reported, with the id of the chart.
pub(crate) type HostChange = Arc<dyn Fn(egui::Id, &ChartChange) + Send + Sync>;
// The containing table (or chart), the actual originating chart, and its snapshot.
type Reported = (egui::Id, egui::Id, ChartChange);

pub(crate) struct Links {
    // The host merges the complete lists for these names before sharing.
    pub(crate) managed: Vec<String>,
    /// The clauses of each selection, as the last change that wrote it left them.
    clauses: BTreeMap<String, Vec<Clause>>,
    /// The changes that the live charts reported, by the id of the chart that reported each.
    changes: (Sender<Reported>, Receiver<Reported>),
    /// The host's callback of the focus of the live charts that build from now on.
    on_focus: Option<HostFocus>,
    /// The host's callback for deferred tooltip requests.
    on_tooltip_request: Option<HostTooltipRequest>,
    /// The events of the live charts.
    events: Events,
}

impl Default for Links {
    fn default() -> Self {
        Self {
            clauses: BTreeMap::new(),
            managed: Vec::new(),
            changes: channel(),
            on_focus: None,
            on_tooltip_request: None,
            events: Events::default(),
        }
    }
}

impl Links {
    /// The callback of the changes of the live chart `id`, which an app calls from its own
    /// thread: it sends each change to the view and wakes it.
    pub(crate) fn on_change(&self, id: egui::Id, ctx: &egui::Context) -> OnChange {
        let report = self.on_change_from(id, ctx);
        Arc::new(move |change| report(id, change))
    }

    pub(crate) fn on_change_from(
        &self,
        id: egui::Id,
        ctx: &egui::Context,
    ) -> impl Fn(egui::Id, &ChartChange) + Send + Sync + 'static {
        let (changes, ctx) = (self.changes.0.clone(), ctx.clone());
        move |origin, change| {
            let _ = changes.send((id, origin, change.clone()));
            ctx.request_repaint();
        }
    }

    /// Has `on_focus` hear the focus of the live charts that build from now on.
    pub(crate) fn set_on_focus(&mut self, on_focus: HostFocus) {
        self.on_focus = Some(on_focus);
    }

    pub(crate) fn set_on_tooltip_request(&mut self, on_tooltip_request: HostTooltipRequest) {
        self.on_tooltip_request = Some(on_tooltip_request);
    }

    pub(crate) fn host_tooltip_request(&self) -> Option<HostTooltipRequest> {
        self.on_tooltip_request.clone()
    }

    /// The events of the live charts, which each chart that builds writes to.
    pub(crate) fn events(&self) -> &Events {
        &self.events
    }

    /// Has the live charts that build from now on write to `events`, the events of the view
    /// around this one.
    pub(crate) fn set_events(&mut self, events: &Events) {
        self.events = events.clone();
    }

    /// The host's callback of the focus of the live charts.
    pub(crate) fn host_focus(&self) -> Option<HostFocus> {
        self.on_focus.clone()
    }

    /// The callback of the focus of the live chart `id`, which an app calls from the thread of
    /// its events: it gives the host the focus as a runner of queries takes it, with the id of
    /// the chart. `None` without a callback of the host.
    pub(crate) fn on_focus(&self, id: egui::Id) -> Option<OnFocus> {
        let host = self.on_focus.clone()?;
        Some(Arc::new(move |focus: Option<&SelectionFocus>| {
            host(id, focus.and_then(SelectionFocus::focus));
        }))
    }

    /// Gives `chart`, which just built, the clauses of every selection.
    pub(crate) fn join(&self, chart: &LiveChart) {
        for (name, clauses) in &self.clauses {
            chart.set_clauses(name, clauses.clone());
        }
    }

    /// The host gets the original gesture with its source. Only unmanaged
    /// selections and variables can be shared before the graph accepts it.
    pub(crate) fn receive(&mut self, host: Option<&HostChange>) -> Vec<(egui::Id, ChartChange)> {
        let mut reported = Vec::new();
        while let Ok((source, origin, mut change)) = self.changes.1.try_recv() {
            if let Some(host) = host {
                host(origin, &change);
            }
            change
                .selections
                .retain(|(name, _)| !self.managed.contains(name));
            self.record(&change);
            reported.push((source, change));
        }
        reported
    }

    /// Takes the clauses of the selections of `change` and the values of its variables, which
    /// the charts that build later join.
    pub(crate) fn record(&mut self, change: &ChartChange) {
        for (name, clauses) in &change.selections {
            self.clauses.insert(name.clone(), clauses.clone());
        }
    }

    pub(crate) fn writer_state(&self) -> Option<ChartChange> {
        (!self.managed.is_empty()).then(|| self.all())
    }

    /// The clauses of every selection and the value of every variable, as one change, which a
    /// view that joins the links later takes.
    pub(crate) fn all(&self) -> ChartChange {
        ChartChange {
            selections: (self.clauses.iter())
                .map(|(name, clauses)| (name.clone(), clauses.clone()))
                .collect(),
            ..ChartChange::default()
        }
    }
}

/// Gives `charts` the clauses of the selections of `change`.
pub(crate) fn give<'c>(change: &ChartChange, charts: impl Iterator<Item = &'c LiveChart>) {
    for chart in charts {
        for (name, clauses) in &change.selections {
            chart.set_clauses(name, clauses.clone());
        }
    }
}
