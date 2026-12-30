//! `avenger view`: a native window on the result of a chart script, or of a cell of a Quarto
//! document, which stays current as the project's files change. The window shows the result with
//! avenger-results-egui: the chart alone, live, or the table of the result, whose chart cells open
//! their charts. Two buttons switch the color scheme, which starts from the
//! system's, or from `--color-scheme`.
//!
//! A query shows with the queries of its file that change it and that it changes, as a column:
//! the cells of a document that have values, under the headings of the document that lead to
//! them, or the queries of a chart script. A query changes another when its brush or its widget
//! writes a selection that the other reads, or its widget sets a variable that the other
//! reads. So a chart shows with the widgets and the brushes that filter it, and a chart with a
//! brush shows with the charts that its brush filters, as in the document's page. The column opens at the query of the target, which carries a mark. A
//! file alone, a chart script or a document without a cell and without a line, shows every one
//! of its queries. A query that no other changes and that changes no other shows alone, and so does a statement that is not
//! the value of its cell, or that makes a table.
//!
//! A thread of its own keeps the [`Session`]: it opens the project, runs the chart, watches the
//! project's files, and sends what each burst of changes does to the window, with the window's
//! title, which follows a statement's line. A run that fails keeps the result before, and its
//! errors show in a bar at the bottom of the window and on standard error. The window opens at
//! once, in front, and says that the project loads until it opens.
//!
//! A chart with a reader of new events follows the events of the window. While the graph
//! of the session reads the events, the charts of the window capture them, and the window sends
//! the session the frame of events of each of its frames.
//!
//! A chart whose script has a statement with a schedule follows its ticks. The session's
//! thread keeps a clock, gives the graph the time of each tick, and asks the graph when it
//! wants its next one. While the graph wants a tick at each frame, as it does for a statement
//! of each frame, the window draws frame after frame and tells the thread each one as it
//! starts.
//!
//! The events and the schedules run in passes: a pass gives the graph the frames of events
//! that wait, runs the statements that are due, and runs the graph again, once, when a table
//! that it reads or a value changed. While the window tells its frames, a pass runs at each
//! frame of the window and at no other time, so the events wait for the next frame, and a
//! period of milliseconds is due at the first frame at or after its time. Otherwise a pass runs
//! when events arrive and at the time that the graph wants. The graph keeps the times of its
//! periods, so a tick that runs late does not delay the ticks after it, and a tick that the
//! thread missed is not made up. A period shorter than a frame runs once in about each frame.
//!
//! The pass of a frame runs while the window draws that frame, and the next frame shows its
//! chart. A frame waits a moment, [`FRAME_WAIT`] at most, for the pass before it when that pass
//! runs late, and for the chart of a pass to prepare, so a pass that takes a little more than
//! a frame's time still shows in its frame, and the charts come one in each frame.

mod session;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use avenger_chart_app::ChartChange;
use avenger_query_graph::chart_graph::NextTick;
use avenger_results_egui::{
    describe_change, ChartState, ColumnView, Exec, Images, Layout, ResultView, SectionContent,
    Shared, Surface,
};
use avenger_sql_project::charts::label_engine;
use avenger_sql_project::watch::{Burst, Watch};
use avenger_sql_project::ProjectFiles;
use avenger_style::{Cascade, ColorScheme, Preferences, Sheet};
use avenger_typst_label::LabelEngine;
use datafusion::arrow::array::RecordBatch;
use eframe::egui;

use crate::images::ProjectImages;
pub(crate) use session::{lines, outcome};
pub use session::{Column, Outcome, Section, Session};

/// What the session's thread sends the window.
pub(crate) enum Message {
    /// The project opened, with its stylesheet, or not.
    Opened(Result<Box<avenger_sql_project::ProjectStylesheet>, String>),
    /// What a change did to the chart, and whether its charts hold their layouts: they hold them
    /// after a gesture, so their plots stay still, and refit them after a change of a file.
    Outcome(Outcome, Layout),
    /// The window's title: the chart's file, with its statement's line now, its cell, and what
    /// its statement shows.
    Title(String),
    /// Whether the charts of the window capture their events, which they do while the graph of
    /// the session reads the events.
    Capture(bool),
    /// Which laid-out elements emit `type = 'viewport'` rows.
    ViewportSubscription(avenger_chart::events::ViewportSubscription),
    /// Whether the window tells the session's thread each of its frames, and draws frame after
    /// frame, which it does while the graph of the session holds a `SET` with a schedule of
    /// each frame.
    Frames(bool),
    /// The pass of a frame that the window told ended, after its outcome.
    Passed,
}

/// The longest that a frame of the window waits, from its start, for the pass of the frame
/// before it and for a chart to prepare: about half of a frame of a display of 120 Hz, which
/// leaves the frame the time to draw.
const FRAME_WAIT: Duration = Duration::from_millis(4);

/// Opens a window on `chart`, a chart script, `doc.av.qmd#NAME`, or a statement as `FILE:LINE`, in
/// the color scheme `scheme`, or the system's, until the window closes.
pub fn run(chart: String, scheme: Option<ColorScheme>) -> Result<(), String> {
    let title = format!("avenger view {chart}");
    window(title, scheme, move |sink| follow(chart, sink))
}

/// What the window tells the thread that drives it: the state of the chart that fills the window,
/// when it first shows and when a gesture on it settles, with a line that names what the gesture
/// changed.
pub(crate) struct WindowEvent {
    pub(crate) state: ChartState,
    pub(crate) change: Option<String>,
}

/// What the thread that drives a window sends it through: the window's messages, each of which
/// wakes it, whether the window closed, the window's events, and the fetcher of the images of
/// its charts, which the thread gives the files of its project.
pub(crate) struct Sink {
    batches: crossbeam_channel::Receiver<Batch>,
    sender: Sender<Message>,
    images: ProjectImages,
    window_images: Arc<Images>,
    ctx: egui::Context,
    closed: Arc<AtomicBool>,
    events: crossbeam_channel::Receiver<WindowEvent>,
    foci: crossbeam_channel::Receiver<ChartFocus>,
    tooltips: crossbeam_channel::Receiver<TooltipMsg>,
    ticks: crossbeam_channel::Receiver<()>,
}

/// The focus that a live chart of the window reported: the id of the chart, and the selection
/// that is about to move there, or `None` when none is.
pub(crate) type ChartFocus = (u64, Option<avenger_selection::Focus>);

/// A deferred tooltip request emitted by a live chart, paired with its update handle.
pub(crate) type TooltipMsg = (
    u64,
    Option<avenger_chart_app::TooltipRequest>,
    avenger_chart_app::ChartUpdates,
);

/// Runs a deferred tooltip request read-only against `graph` and decodes its `CHART` output.
pub(crate) async fn run_tooltip_reply(
    graph: &avenger_query_graph::chart_graph::ChartGraph,
    chart_idx: usize,
    req: avenger_chart_app::TooltipRequest,
    clauses: &std::collections::BTreeMap<String, Vec<avenger_selection::Clause>>,
) -> avenger_chart_app::TooltipReply {
    use datafusion::common::{ParamValues, ScalarValue};
    let result = async {
        let params: Vec<_> = req
            .params
            .iter()
            .map(|(name, arr)| {
                ScalarValue::try_from_array(arr, 0)
                    .map(|s| (name.clone(), s))
                    .map_err(|e| e.to_string())
            })
            .collect::<Result<_, _>>()?;
        let batches = graph
            .run_tooltip(chart_idx, req.slot, ParamValues::from(params), clauses)
            .await
            .map_err(|e| e.to_string())?;
        let Some(batch) = batches
            .first()
            .filter(|b| b.num_rows() > 0 && b.num_columns() > 0)
        else {
            return Ok(None);
        };
        avenger_chart::charts_from_arrow(batch.column(0), avenger_chart::Decode::Auto)
            .map(|mut charts| charts.pop().flatten())
            .map_err(|e| e.to_string())
    }
    .await;
    avenger_chart_app::TooltipReply {
        generation: req.generation,
        slot: req.slot,
        result,
    }
}

impl Sink {
    /// Sends `message` to the window and wakes it, or `false` when the window closed.
    pub(crate) fn send(&self, message: Message) -> bool {
        let sent = self.sender.send(message).is_ok();
        self.ctx.request_repaint();
        sent
    }

    /// Refresh the window's image root and invalidate images affected by file changes.
    pub(crate) fn set_files(&self, files: &ProjectFiles, paths: &[PathBuf]) {
        self.images.refresh(&self.window_images, files, paths);
    }

    /// Whether the window closed.
    pub(crate) fn closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// What the window reports: the state of the chart that fills it.
    pub(crate) fn events(&self) -> &crossbeam_channel::Receiver<WindowEvent> {
        &self.events
    }

    /// The foci of the live charts of the window, where the pointer rests or presses.
    pub(crate) fn foci(&self) -> &crossbeam_channel::Receiver<ChartFocus> {
        &self.foci
    }

    /// The frames of the window, while the session asked for them with [`Message::Frames`]: at
    /// most one waits, so a thread that is slower than the window ticks once for the frames
    /// that it missed.
    pub(crate) fn ticks(&self) -> &crossbeam_channel::Receiver<()> {
        &self.ticks
    }

    /// Closes the window.
    pub(crate) fn close(&self) {
        self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }
}

/// Opens a window titled `title`, in the color scheme `scheme`, or the system's, and runs `drive`
/// on a thread of its own with the window's [`Sink`], until the window closes.
pub(crate) fn window(
    title: String,
    scheme: Option<ColorScheme>,
    drive: impl FnOnce(Sink) + Send + 'static,
) -> Result<(), String> {
    let options = eframe::NativeOptions {
        // The window opens in front, with focus, though a terminal starts it.
        viewport: egui::ViewportBuilder::default()
            .with_title(title.clone())
            .with_inner_size([960.0, 720.0])
            .with_active(true),
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    eframe::run_native(
        &title,
        options,
        Box::new(move |cc| {
            let window = Window::new(cc, drive, scheme).map_err(|error| error.to_string())?;
            Ok(Box::new(window))
        }),
    )
    .map_err(|error| error.to_string())
}

/// The reports and captured rows of one UI update travel together.
struct Batch {
    changes: Vec<(u64, ChartChange)>,
    frames: Vec<RecordBatch>,
}

/// The window.
struct Window {
    changes: crossbeam_channel::Receiver<(u64, ChartChange)>,
    frames: crossbeam_channel::Receiver<RecordBatch>,
    batches: crossbeam_channel::Sender<Batch>,
    runtime: Exec,
    view: ResultView,
    /// The column of the queries of a file, which shows in place of the one result while the
    /// session runs a column.
    column: ColumnView,
    /// Whether the window shows the column.
    columns: bool,
    /// What the window reports to the session's thread.
    events: crossbeam_channel::Sender<WindowEvent>,
    /// The changes of the gestures on the chart that settled, from the chart's app.
    settled: Receiver<ChartChange>,
    /// Whether the chart that fills the window has reported its state since it last changed.
    reported: bool,
    images: Arc<Images>,
    image_warnings: Vec<String>,
    engine: LabelEngine,
    /// The project's entry stylesheet and component default stylesheets.
    sheet: Option<Sheet>,
    component_sheets: Vec<Sheet>,
    surface: Surface,
    cascade: Arc<Cascade>,
    preferences: Preferences,
    /// SQL and stylesheet edits recover independently.
    errors: Vec<String>,
    style_errors: Vec<String>,
    /// Whether the project has not opened yet.
    opening: bool,
    messages: Receiver<Message>,
    /// Whether the window closed, which ends the session's thread.
    closed: Arc<AtomicBool>,
    /// Whether the window asked for focus, which it does on its first frame.
    focused: bool,
    /// Whether the window tells the session's thread each of its frames, through `ticks`.
    each_frame: bool,
    ticks: crossbeam_channel::Sender<()>,
    /// The frames that the window told whose passes have not ended.
    passing: u32,
    /// The time until which this frame waits for a chart that prepares, in the frames of a
    /// schedule of each frame.
    settle: Option<Instant>,
}

impl Window {
    fn new(
        cc: &eframe::CreationContext<'_>,
        drive: impl FnOnce(Sink) + Send + 'static,
        scheme: Option<ColorScheme>,
    ) -> Result<Self, String> {
        match scheme {
            Some(ColorScheme::Dark) => cc.egui_ctx.set_theme(egui::Theme::Dark),
            Some(ColorScheme::Light) => cc.egui_ctx.set_theme(egui::Theme::Light),
            None => cc.egui_ctx.set_theme(egui::ThemePreference::System),
        }
        let runtime = Exec::new().map_err(|error| error.to_string())?;
        let images = ProjectImages::new()?;
        let window_images = Arc::new(Images::new(&cc.egui_ctx, images.options()));
        let (sender, messages) = channel();
        let closed = Arc::new(AtomicBool::new(false));
        let (events, window_events) = crossbeam_channel::unbounded();
        // The charts' apps report each gesture that settles, and the gestures that write
        // selections or set variables, which the session's runs read.
        let (settle, settled) = channel();
        let (written, changes) = crossbeam_channel::unbounded();
        let mut view = ResultView::new();
        let mut column = ColumnView::new();
        {
            let ctx = cc.egui_ctx.clone();
            let on_change = move |id: egui::Id, change: &ChartChange| {
                if !change.selections.is_empty() {
                    let _ = written.send((id.value(), change.clone()));
                }
                if change.settled {
                    let _ = settle.send(change.clone());
                    ctx.request_repaint();
                }
            };
            view.set_on_change_from(on_change.clone());
            column.set_on_change_from(on_change);
        }
        // The charts' apps report the selection that is about to move, which the session's runs
        // prepare for.
        let (focused, foci) = crossbeam_channel::unbounded();
        {
            let on_focus = move |chart: egui::Id, focus: Option<avenger_selection::Focus>| {
                let _ = focused.send((chart.value(), focus));
            };
            view.set_on_focus(on_focus.clone());
            column.set_on_focus(on_focus);
        }
        // The charts' apps give the rows of their events, while the session asks for them, which
        // the session pushes to the graph of its charts.
        let (captured, frames) = crossbeam_channel::unbounded();
        {
            let on_events = move |frame: RecordBatch| {
                let _ = captured.send(frame);
            };
            view.set_on_events(on_events.clone());
            column.set_on_events(on_events);
        }
        let (tip_tx, tip_rx) = crossbeam_channel::unbounded();
        {
            let on_tip = move |chart: egui::Id,
                               req: Option<avenger_chart_app::TooltipRequest>,
                               updates: avenger_chart_app::ChartUpdates| {
                let _ = tip_tx.send((chart.value(), req, updates));
            };
            view.set_on_tooltip_request(on_tip.clone());
            column.set_on_tooltip_request(on_tip);
        }
        let (batches, incoming) = crossbeam_channel::unbounded();
        let (ticks, ticked) = crossbeam_channel::bounded(1);
        {
            let sink = Sink {
                sender,
                images,
                window_images: window_images.clone(),
                ctx: cc.egui_ctx.clone(),
                closed: closed.clone(),
                events: window_events,
                batches: incoming,
                foci,
                tooltips: tip_rx,
                ticks: ticked,
            };
            std::thread::Builder::new()
                .name("avenger-view".into())
                .spawn(move || drive(sink))
                .map_err(|error| error.to_string())?;
        }
        let surface = Surface::of(&cc.egui_ctx.style().visuals);
        Ok(Self {
            runtime,
            view,
            column,
            columns: false,
            events,
            settled,
            reported: false,
            images: window_images,
            image_warnings: Vec::new(),
            engine: label_engine(),
            sheet: None,
            component_sheets: Vec::new(),
            cascade: surface.cascade([], []),
            preferences: surface.preferences(),
            surface,
            errors: Vec::new(),
            style_errors: Vec::new(),
            opening: true,
            messages,
            closed,
            focused: false,
            each_frame: false,
            changes,
            frames,
            batches,
            ticks,
            passing: 0,
            settle: None,
        })
    }

    /// The charts' shared state on `state`.
    fn shared<'a>(&'a self, state: &'a eframe::egui_wgpu::RenderState) -> Shared<'a> {
        Shared {
            state,
            runtime: &self.runtime,
            cascade: &self.cascade,
            preferences: &self.preferences,
            engine: &self.engine,
            images: &self.images,
            settle: self.settle,
        }
    }

    /// Restyles the charts with the surface of the window's visuals and the project's stylesheet.
    fn restyle(&mut self, state: &eframe::egui_wgpu::RenderState) {
        self.cascade = self
            .surface
            .cascade(self.component_sheets.iter(), self.sheet.iter());
        self.preferences = self.surface.preferences();
        let mut view = std::mem::take(&mut self.view);
        view.restyle(&self.shared(state));
        self.view = view;
        let mut column = std::mem::take(&mut self.column);
        column.restyle(&self.shared(state));
        self.column = column;
    }

    /// Shows the one result in place of the column, whose charts it drops.
    fn show_result(&mut self, state: &eframe::egui_wgpu::RenderState) {
        if std::mem::take(&mut self.columns) {
            self.column.clear(state);
        }
        self.errors.clear();
    }

    /// Shows `section` in the section `key` of the column: its result, its rows, or its errors
    /// over what it showed before.
    fn show_section(
        &mut self,
        key: &str,
        section: Section,
        layout: Layout,
        state: &eframe::egui_wgpu::RenderState,
    ) {
        match section {
            Section::Ran(result) => {
                (self.column).set_content(key, SectionContent::Result(result), layout, state);
            }
            Section::Rows(source) => {
                (self.column).set_content(key, SectionContent::Rows(source), layout, state);
            }
            Section::Failed(errors) => {
                for error in &errors {
                    eprintln!("{error}");
                }
                self.column.set_errors(key, errors);
            }
        }
    }

    /// Takes the messages of the session's thread: those that wait, and then, until `deadline`,
    /// those of the passes of the frames that the window told, so a pass that runs a little
    /// late still shows in this frame.
    fn receive(
        &mut self,
        ctx: &egui::Context,
        state: &eframe::egui_wgpu::RenderState,
        deadline: Instant,
    ) {
        while let Ok(message) = self.messages.try_recv() {
            self.take(message, ctx, state);
        }
        while self.passing > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.messages.recv_timeout(left) {
                Ok(message) => self.take(message, ctx, state),
                Err(_) => break,
            }
        }
    }

    /// Takes the message `message` of the session's thread.
    fn take(
        &mut self,
        message: Message,
        ctx: &egui::Context,
        state: &eframe::egui_wgpu::RenderState,
    ) {
        match message {
            Message::Title(title) => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
            }
            Message::Capture(on) => {
                self.view.capture_events(on);
                self.column.capture_events(on);
            }
            Message::ViewportSubscription(sub) => {
                self.view.set_viewport_subscription(sub.clone());
                self.column.set_viewport_subscription(sub);
            }
            Message::Frames(on) => self.each_frame = on,
            Message::Passed => self.passing = self.passing.saturating_sub(1),
            Message::Opened(Ok(stylesheet)) => {
                self.opening = false;
                self.component_sheets = stylesheet.components().cloned().collect();
                self.sheet = stylesheet.sheet;
                self.restyle(state);
            }
            Message::Opened(Err(error)) => {
                self.opening = false;
                self.report(vec![error]);
            }
            Message::Outcome(
                Outcome::Published {
                    result,
                    change,
                    managed,
                },
                layout,
            ) => {
                if let Some(result) = result {
                    self.take(Message::Outcome(*result, layout), ctx, state);
                }
                self.view.set_clauses(&change, &managed);
                self.column.set_clauses(&change, &managed);
            }
            Message::Outcome(Outcome::Ran(result), layout) => {
                self.show_result(state);
                self.view.set_result(result, layout, state);
                self.reported = false;
            }
            Message::Outcome(Outcome::Rows(source), _) => {
                self.show_result(state);
                self.view.set_rows(source, state);
            }
            Message::Outcome(Outcome::Column(column), layout) => {
                if !std::mem::replace(&mut self.columns, true) {
                    self.view.clear(state);
                }
                self.errors.clear();
                let Column {
                    outline,
                    opened,
                    sections,
                } = column;
                (self.column).set_outline(outline, opened.as_deref(), state);
                for (key, section) in sections {
                    self.show_section(&key, section, layout, state);
                }
            }
            Message::Outcome(Outcome::Sections(sections), layout) => {
                self.errors.clear();
                for (key, section) in sections {
                    self.show_section(&key, section, layout, state);
                }
            }
            Message::Outcome(Outcome::Failed(errors), _) => self.report(errors),
            Message::Outcome(Outcome::StyleFailed(error), _) => {
                eprintln!("{error}");
                self.style_errors = vec![error];
            }
            Message::Outcome(Outcome::Restyled(stylesheet), _) => {
                let errors: Vec<String> = (stylesheet.diagnostics.iter())
                    .map(|diagnostic| match stylesheet.path(diagnostic.span.source) {
                        Some(path) => format!("{path}: error: {}", diagnostic.message),
                        None => format!("error: {}", diagnostic.message),
                    })
                    .collect();
                for error in &errors {
                    eprintln!("{error}");
                }
                self.style_errors = errors;
                self.component_sheets = stylesheet.components().cloned().collect();
                self.sheet = stylesheet.sheet;
                self.restyle(state);
            }
        }
    }

    /// Shows `errors` in the bar and on standard error.
    fn report(&mut self, errors: Vec<String>) {
        for error in &errors {
            eprintln!("{error}");
        }
        self.errors = errors;
    }
}

impl eframe::App for Window {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        let Some(state) = frame.wgpu_render_state() else {
            return;
        };
        if !self.focused {
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            self.focused = true;
        }
        // The frame waits until this time, at most, for a pass that runs late and for a chart
        // that prepares.
        let deadline = Instant::now() + FRAME_WAIT;
        self.receive(ctx, state, deadline);
        // The charts wait only in the frames of a schedule, where a chart comes at each frame:
        // a chart of a brush or of a widget prepares while the window draws on.
        self.settle = self.each_frame.then_some(deadline);
        // A frame of a schedule of each frame: the session's thread runs its pass while the
        // window draws this frame, which shows the chart of the pass before, and the window
        // draws its next frame. A frame that the thread has not taken yet stands for this one
        // too.
        if self.each_frame {
            if self.ticks.try_send(()).is_ok() {
                self.passing += 1;
            }
            ctx.request_repaint();
        }
        // The charts follow the window's visuals: their background and their color scheme.
        let surface = Surface::of(&ctx.style().visuals);
        if surface != self.surface {
            self.surface = surface;
            self.restyle(state);
        }
        egui::TopBottomPanel::top("bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                let (cells, interactive) = match self.columns {
                    true => (
                        self.column.shows_chart_cells(),
                        &mut self.column.interactive,
                    ),
                    false => (self.view.shows_chart_cells(), &mut self.view.interactive),
                };
                if cells {
                    ui.checkbox(interactive, "Interactive cells")
                        .on_hover_text("The chart cells of a table pan, zoom, and show tooltips");
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    theme_toggle(ui, ctx);
                });
            });
        });
        if !self.errors.is_empty()
            || !self.style_errors.is_empty()
            || !self.image_warnings.is_empty()
        {
            egui::TopBottomPanel::bottom("errors").show(ctx, |ui| {
                let color = ui.visuals().error_fg_color;
                egui::ScrollArea::vertical()
                    .max_height(160.0)
                    .show(ui, |ui| {
                        for error in self.errors.iter().chain(&self.style_errors) {
                            ui.label(egui::RichText::new(error).monospace().color(color));
                        }
                        for warning in &self.image_warnings {
                            ui.label(
                                egui::RichText::new(warning)
                                    .monospace()
                                    .color(ui.visuals().warn_fg_color),
                            );
                        }
                    });
            });
        }
        egui::CentralPanel::default().show(ctx, |ui| {
            if self.opening {
                // A project's modules can take a while to load.
                ui.centered_and_justified(|ui| {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Loading the project…");
                    });
                });
                return;
            }
            let error = match self.columns {
                true => {
                    let mut column = std::mem::take(&mut self.column);
                    let error = column.show(ui, &self.shared(state));
                    self.column = column;
                    error
                }
                false => {
                    let mut view = std::mem::take(&mut self.view);
                    let error = view.show(ui, &self.shared(state));
                    self.view = view;
                    error
                }
            };
            if let Some(error) = error {
                self.report(vec![error]);
            }
        });
        if !self.changes.is_empty() || !self.frames.is_empty() {
            let _ = self.batches.send(Batch {
                changes: self.changes.try_iter().collect(),
                frames: self.frames.try_iter().collect(),
            });
        }
        // Keep image diagnostics independent of SQL errors. Replacing the list also
        // removes warnings when an image recovers or a chart leaves the window.
        let warnings: Vec<_> = self
            .images
            .take_image_failures()
            .into_iter()
            .map(|(url, reason)| crate::images::warning(&url, &reason))
            .collect();
        if self.image_warnings != warnings {
            self.image_warnings = warnings;
            ctx.request_repaint();
        }
        // The chart's state, once its chart builds and after each gesture that settles, which is
        // only then built, since it formats every scale's domain.
        let changes: Vec<ChartChange> = self.settled.try_iter().collect();
        if !self.reported || !changes.is_empty() {
            if let Some(state) = self.view.chart_state() {
                if !self.reported {
                    self.reported = true;
                    let _ = self.events.send(WindowEvent {
                        state: state.clone(),
                        change: None,
                    });
                }
                for change in changes {
                    let _ = self.events.send(WindowEvent {
                        state: state.clone(),
                        change: describe_change(&change, &state),
                    });
                }
            }
        }
        if self.view.busy() || self.column.busy() {
            ctx.request_repaint();
        }
    }
}

impl Drop for Window {
    /// Ends the session's thread with the window.
    fn drop(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
    }
}

/// The session's thread: opens the project of `chart`, runs the chart, and follows the changes of
/// its files, sending each outcome to the window and waking it, until the window closes.
fn follow(chart: String, sink: Sink) {
    let send = |message: Message| sink.send(message);
    // `block_on` keeps the non-`Send` session futures on this thread while spawned DataFusion and
    // query-graph partition tasks run in parallel across worker threads.
    let Ok(runtime) = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    else {
        send(Message::Opened(Err(
            "the session's runtime does not start".into()
        )));
        return;
    };
    let (mut session, outcome) = match runtime.block_on(Session::open(&chart)) {
        Ok(opened) => opened,
        Err(error) => {
            send(Message::Opened(Err(error)));
            return;
        }
    };
    session.listen(sink.batches.clone());
    sink.set_files(session.files(), &[]);
    let sheet = session.stylesheet().clone();
    let mut title = session.title();
    if !send(Message::Opened(Ok(Box::new(sheet))))
        || !send(Message::Title(title.clone()))
        || !send(Message::Outcome(outcome, Layout::Refit))
    {
        return;
    }
    // The charts capture their events while the graph of the session reads them, which a
    // change of the chart's files can start and end.
    let mut capture = false;
    let mut viewport_sub = avenger_chart::events::ViewportSubscription::None;
    let mut captures = |session: &Session| {
        let on = session.reads_events();
        let next_sub = session.viewport_subscription();
        let ok_cap = std::mem::replace(&mut capture, on) == on || sink.send(Message::Capture(on));
        let ok_sub = std::mem::replace(&mut viewport_sub, next_sub.clone()) == next_sub
            || sink.send(Message::ViewportSubscription(next_sub));
        ok_cap && ok_sub
    };
    if !captures(&session) {
        return;
    }
    // The clock of the session's ticks, whose times the graph keeps through the changes of
    // the chart's files, and the time of the latest tick.
    let clock = Instant::now();
    let mut ticked: Option<Duration> = None;
    // Whether the window tells its frames, as it does while the graph of the session wants a
    // tick at each frame. A tick and a change of the chart's files can change what the graph
    // wants.
    let mut each_frame = false;
    let schedules = |session: &Session, each_frame: &mut bool| {
        let on = session.next_tick() == Some(NextTick::Frame);
        std::mem::replace(each_frame, on) == on || sink.send(Message::Frames(on))
    };
    if !schedules(&session, &mut each_frame) {
        return;
    }
    // The frames of events that wait for the next pass, in the order of their capture.
    let mut held: Vec<RecordBatch> = Vec::new();
    let (wake, wakes) = crossbeam_channel::unbounded();
    let watch_project = |session: &Session| {
        let wake = wake.clone();
        Watch::new(&session.watched_directory(), move || {
            let _ = wake.send(());
        })
    };
    let Ok(mut watch) = watch_project(&session) else {
        send(Message::Outcome(
            Outcome::Failed(vec![format!(
                "{}: the window cannot watch its files, so it shows the chart as it first ran",
                session.watched_directory().display()
            )]),
            Layout::Refit,
        ));
        return;
    };
    let mut changes = Vec::new();
    let tooltip_rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .ok();
    let mut tooltip_tasks: std::collections::HashMap<u64, tokio::task::JoinHandle<()>> =
        Default::default();
    while !sink.closed() {
        let wait = match watch.changed() {
            Burst::Ended(events) => {
                for (_, task) in tooltip_tasks.drain() {
                    task.abort();
                }
                let paths: Vec<PathBuf> = events.iter().map(|path| canonical(path)).collect();
                // The charts of a new version of a file lay out at the sizes of their content.
                let root = session.watched_directory();
                let outcomes = runtime.block_on(session.changed(&paths));
                if session.watched_directory() != root {
                    match watch_project(&session) {
                        Ok(next) => watch = next,
                        Err(error) => {
                            send(Message::Outcome(
                                Outcome::Failed(vec![error.to_string()]),
                                Layout::Refit,
                            ));
                            return;
                        }
                    }
                }
                // Keep the reported path if a link replaced a cached image.
                sink.set_files(session.files(), &events);
                for outcome in outcomes {
                    if !send(Message::Outcome(outcome, Layout::Refit)) {
                        return;
                    }
                }
                if !captures(&session) || !schedules(&session, &mut each_frame) {
                    return;
                }
                // The statement's line follows edits around it.
                if session.title() != title {
                    title = session.title();
                    if !send(Message::Title(title.clone())) {
                        return;
                    }
                }
                continue;
            }
            Burst::Waiting(time) => time,
            Burst::Quiet => Duration::from_millis(500),
        };
        // The time where the graph wants its next tick, when it wants none at each frame:
        // about a frame after the latest tick at the earliest, as for a period shorter than a
        // frame, and for a tick that failed.
        let next = match session.next_tick() {
            Some(NextTick::At(at)) => Some(ticked.map_or(at, |ticked| at.max(ticked + FRAME))),
            Some(NextTick::Frame) | None => None,
        };
        // While the window tells its frames, a pass runs at each of them, and the wait ends at
        // no time of the graph. Otherwise the wait ends at the next tick, and at once for the
        // events that waited for a frame of a schedule that a change of the files took away.
        let now = clock.elapsed();
        let wait = match each_frame {
            true => wait,
            false if !held.is_empty() => Duration::ZERO,
            false => next.map_or(wait, |at| wait.min(at.saturating_sub(now))),
        };
        let mut framed = false;
        let mut first = None;
        // `view` shows the chart's state in the chart alone, so its reports go unread.
        while sink.events().try_recv().is_ok() {}
        crossbeam_channel::select! {
            recv(wakes) -> _ => {}
            recv(sink.batches) -> batch => first=batch.ok(),
            recv(sink.foci()) -> focus => {
                // Of the foci that arrived meanwhile, the session keeps the latest.
                let mut foci: Vec<ChartFocus> = focus.into_iter().collect();
                foci.extend(sink.foci().try_iter());
                runtime.block_on(session.focused(foci));
            }
            recv(sink.tooltips) -> tip => {
                if let Ok((chart_id, req, updates)) = tip {
                    if let Some(prev) = tooltip_tasks.remove(&chart_id) {
                        prev.abort();
                    }
                    if let (Some(req), Some(graph), Some(rt)) =
                        (req, session.graph().cloned(), tooltip_rt.as_ref())
                    {
                        let clauses = session.clauses();
                        let ctx = sink.ctx.clone();
                        let handle = rt.spawn(async move {
                            let reply = run_tooltip_reply(&graph, 0, req, &clauses).await;
                            updates.send_tooltip(reply);
                            ctx.request_repaint();
                        });
                        tooltip_tasks.insert(chart_id, handle);
                    }
                }
            }
            recv(sink.ticks()) -> _ => framed = true,
            default(wait) => {}
        }
        // The frames that arrived meanwhile wait with the frames before them.
        for batch in first.into_iter().chain(sink.batches.try_iter()) {
            held.extend(batch.frames);
            changes.extend(batch.changes);
        }
        let input = session
            .graph()
            .is_some_and(|graph| graph.has_input_statements());
        // While the window tells its frames, the events and the tick wait for the next of
        // them.
        if each_frame && !framed {
            if !input && !changes.is_empty() {
                if let Some(outcome) = runtime.block_on(session.pass_from(
                    std::mem::take(&mut changes),
                    Vec::new(),
                    None,
                )) {
                    if !send(Message::Outcome(outcome, Layout::Hold)) {
                        return;
                    }
                }
            }
            continue;
        }
        // A tick at a frame that the window told, or at the time that the graph wanted. The
        // graph keeps the times of its periods, so a tick that runs late does not delay the
        // ticks after it, and a tick that the thread missed is not made up.
        let now = clock.elapsed();
        let has_debounced = session
            .graph()
            .is_some_and(avenger_query_graph::chart_graph::ChartGraph::has_debounced_streams);
        let tick = (framed || next.is_some_and(|at| at <= now)).then_some(now);
        let pass_at = tick.or_else(|| {
            (has_debounced && (!held.is_empty() || !changes.is_empty())).then_some(now)
        });
        if pass_at.is_none() && held.is_empty() && changes.is_empty() {
            continue;
        }
        ticked = tick.or(ticked);
        // One pass: the frames of events go to the graph in their order, the statements that
        // are due run, and the graph runs once after them.
        let frames = std::mem::take(&mut held);
        if let Some(outcome) =
            runtime.block_on(session.pass_from(std::mem::take(&mut changes), frames, pass_at))
        {
            if !send(Message::Outcome(outcome, Layout::Hold)) {
                return;
            }
        }
        // The window waits for the pass of a frame that it told.
        if framed && !send(Message::Passed) {
            return;
        }
        if tick.is_some() && !schedules(&session, &mut each_frame) {
            return;
        }
    }
}

/// About the time of a frame: the least time between two ticks that the window does not
/// make at its frames.
const FRAME: Duration = Duration::from_millis(16);

/// Draws the dark and light theme toggles as mouse-only buttons so keyboard navigation (Tab,
/// arrows, Space) in interactive charts and games cannot move focus into the top bar.
fn theme_toggle(ui: &mut egui::Ui, ctx: &egui::Context) -> (egui::Response, egui::Response) {
    let dark = ctx.style().visuals.dark_mode;
    let dark_btn = ui
        .add(egui::Button::selectable(dark, "🌙").sense(egui::Sense::CLICK))
        .on_hover_text("Dark");
    if dark_btn.clicked() {
        ctx.set_theme(egui::Theme::Dark);
    }
    let light_btn = ui
        .add(egui::Button::selectable(!dark, "☀").sense(egui::Sense::CLICK))
        .on_hover_text("Light");
    if light_btn.clicked() {
        ctx.set_theme(egui::Theme::Light);
    }
    (dark_btn, light_btn)
}

/// The canonical path of `path`, or for a file that went away, its directory's with its name.
pub(crate) fn canonical(path: &std::path::Path) -> PathBuf {
    match std::fs::canonicalize(path) {
        Ok(path) => path,
        Err(_) => match (
            path.parent().and_then(|p| std::fs::canonicalize(p).ok()),
            path.file_name(),
        ) {
            (Some(parent), Some(name)) => parent.join(name),
            _ => path.to_path_buf(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_toggle_is_mouse_only_and_never_takes_keyboard_focus() {
        let ctx = egui::Context::default();
        ctx.set_theme(egui::Theme::Light);

        let draw = |input: egui::RawInput| {
            let mut centers = (egui::Pos2::ZERO, egui::Pos2::ZERO);
            let _ = ctx.run(input, |ctx| {
                egui::TopBottomPanel::top("bar").show(ctx, |ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let (dark_btn, light_btn) = theme_toggle(ui, ctx);
                        centers = (dark_btn.rect.center(), light_btn.rect.center());
                    });
                });
            });
            centers
        };

        // Initial layout pass.
        let (dark_center, light_center) = draw(egui::RawInput::default());
        assert!(!ctx.style().visuals.dark_mode);
        assert!(ctx.memory(|m| m.focused()).is_none());

        // Keyboard navigation (Tab, arrows, Space) must never focus the theme buttons.
        for key in [
            egui::Key::Tab,
            egui::Key::ArrowRight,
            egui::Key::ArrowLeft,
            egui::Key::Space,
        ] {
            let mut input = egui::RawInput::default();
            input.events.push(egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            });
            draw(input);
            assert!(
                ctx.memory(|m| m.focused()).is_none(),
                "key {key:?} must not move focus to the theme toggle"
            );
            assert!(!ctx.style().visuals.dark_mode);
        }

        let click = |pos: egui::Pos2| {
            let mut down = egui::RawInput::default();
            down.events.push(egui::Event::PointerMoved(pos));
            down.events.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            });
            let mut up = egui::RawInput::default();
            up.events.push(egui::Event::PointerMoved(pos));
            up.events.push(egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            });
            (down, up)
        };

        let (down, up) = click(dark_center);
        draw(down);
        draw(up);
        draw(egui::RawInput::default());
        assert!(ctx.style().visuals.dark_mode);
        assert!(ctx.memory(|m| m.focused()).is_none());

        let (down, up) = click(light_center);
        draw(down);
        draw(up);
        draw(egui::RawInput::default());
        assert!(!ctx.style().visuals.dark_mode);
        assert!(ctx.memory(|m| m.focused()).is_none());
    }
}
