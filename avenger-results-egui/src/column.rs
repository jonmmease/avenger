//! The view of a column of results: the sections of a file, such as the cells of a document or
//! the queries of a chart script, one under the other, under the headings that lead to them, in
//! a view that scrolls.
//!
//! A section of one chart is a live chart at the width of the view and at the height that the
//! chart needs there. A chart that is wider than the view, as a plot of a fixed width, keeps its
//! width, and the column then scrolls sideways. A section of a table, of rows or of charts,
//! shows the table of a [`ResultView`] at one height, with its own scroll. The live charts of
//! the column share their selections and the values of their variables, the charts of the
//! tables' cells too.
//!
//! The wheel zooms a chart with an active navigation under the pointer and scrolls the column
//! elsewhere. The column keeps the place at the top of its visible part where it is on the
//! screen while the sections above it draw at their heights, and it opens at the section that
//! its host names. A section builds its chart's app when it comes within a view's height of the
//! visible part, and frees it, with its texture, when it is farther than a view's height and a
//! half. A chart that builds again takes the views of its scales and its modes as they were.

mod layout;

use std::sync::Arc;

use arrow::array::RecordBatch;
use avenger_chart::results::{QueryResult, Shape};
use avenger_chart::Chart;
use avenger_chart_app::ChartChange;
use eframe::{egui, egui_wgpu::RenderState};

use crate::links::{give, HostChange, Links, OnEvents};
use crate::live::{Kept, LiveChart, Place};
use crate::paged::RowSource;
use crate::view::{ResultView, Shared};
use layout::{Anchor, Layout};

/// The height of a chart that has not built, and of a section whose result has not arrived.
const DEFAULT_HEIGHT: f32 = 300.0;

/// The height of a section of a table.
const TABLE_HEIGHT: f32 = 360.0;

/// The room on the left of the sections, which holds the mark of the opened section, and on
/// their right, which holds the scroll bar.
const LEFT: f32 = 20.0;
const RIGHT: f32 = 16.0;

/// The room over the column, and under a section.
const TOP: f32 = 6.0;
const GAP: f32 = 20.0;

/// The heights of the visible part within which a section builds its chart, and beyond which
/// it frees it.
const NEAR: f32 = 1.0;
const FAR: f32 = 1.5;

/// A section of a column: its key, by which the column finds it again when its outline
/// changes, so that its chart keeps its views and its selections, and its caption.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ColumnSection {
    pub key: String,
    pub caption: Option<String>,
}

/// An item of the outline of a column: a heading, of a level from 1, or a section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ColumnItem {
    Heading { level: u8, text: String },
    Section(ColumnSection),
}

/// What a section shows: a result, one chart or a table with charts, or the rows of a table
/// without charts, which read a page at a time.
#[derive(Clone)]
pub enum SectionContent {
    Result(Arc<QueryResult>),
    Rows(Arc<dyn RowSource>),
}

/// A row of the column.
enum Row {
    Heading {
        level: u8,
        text: String,
    },
    /// A section, by its index among the sections.
    Section(usize),
}

/// What finds a row again after the outline changes.
#[derive(Clone, Debug, PartialEq)]
enum RowId {
    Heading(u8, String),
    Section(String),
}

struct Section {
    key: String,
    caption: Option<String>,
    /// The errors of the section's last run, which show over what it showed before.
    errors: Vec<String>,
    body: Body,
    /// The height of the section's chart when it last drew.
    height: Option<f32>,
    /// Whether the last frame drew the section.
    shown: bool,
}

enum Body {
    /// The result of the section has not arrived.
    Waiting,
    Chart(Box<ChartBody>),
    Table(Box<TableBody>),
}

struct ChartBody {
    chart: Chart,
    live: Option<LiveChart>,
    /// The error of an app that failed to build, so that it builds once.
    failed: Option<String>,
    /// The views and the modes of the live chart that the section freed.
    kept: Option<Kept>,
}

struct TableBody {
    view: ResultView,
    id: egui::Id,
    /// Whether the view reports its changes to the column and holds the column's selections.
    linked: bool,
}

impl Body {
    /// Drops the charts of the body and their textures.
    fn clear(&mut self, state: &RenderState) {
        match std::mem::replace(self, Body::Waiting) {
            Body::Chart(body) => {
                if let Some(live) = body.live {
                    live.free(state);
                }
            }
            Body::Table(mut table) => table.view.clear(state),
            Body::Waiting => {}
        }
    }
}

/// The view of a column: see the module.
#[derive(Default)]
pub struct ColumnView {
    rows: Vec<Row>,
    sections: Vec<Section>,
    /// The key of the section that the column opened at, which carries a mark.
    opened: Option<String>,
    /// The place at the top of the visible part, which stays where it is on the screen.
    anchor: Option<(RowId, f32)>,
    /// The scroll offset of the last frame.
    offset: f32,
    links: Links,
    on_change: Option<HostChange>,
    /// The host's callback of the events of the live charts.
    on_events: Option<OnEvents>,
    /// The first id of the results of the next table.
    tables: u64,
    /// Whether a section waits to build its chart, so that the host asks for another frame.
    building: bool,
    /// Whether the chart cells of the tables run their charts' apps, as
    /// [`ResultView::interactive`].
    pub interactive: bool,
}

impl ColumnView {
    pub fn new() -> Self {
        Self::default()
    }

    /// Apply a single accepted snapshot to all sections, including tables
    /// whose chart cells will mount after scrolling.
    pub fn set_clauses(&mut self, change: &ChartChange, managed: &[String]) {
        self.links.managed = managed.to_vec();
        self.links.record(change);
        for section in &mut self.sections {
            match &mut section.body {
                Body::Chart(body) => give(change, body.live.iter()),
                Body::Table(table) => table.view.set_clauses(change, managed),
                _ => {}
            }
        }
    }

    /// Has `on_change` hear the gestures of the column's live charts.
    pub fn set_on_change(&mut self, on_change: impl Fn(&ChartChange) + Send + Sync + 'static) {
        self.set_on_change_from(move |_, change| on_change(change));
    }

    /// Report the view that supplied each complete gesture snapshot.
    pub fn set_on_change_from(
        &mut self,
        on_change: impl Fn(egui::Id, &ChartChange) + Send + Sync + 'static,
    ) {
        self.on_change = Some(Arc::new(on_change));
    }

    /// Has `on_focus` hear the focus of each live chart of the column that builds from now on,
    /// as [`ResultView::set_on_focus`](crate::ResultView::set_on_focus) describes.
    pub fn set_on_focus(
        &mut self,
        on_focus: impl Fn(egui::Id, Option<avenger_selection::Focus>) + Send + Sync + 'static,
    ) {
        self.links.set_on_focus(Arc::new(on_focus));
    }

    /// Registers a callback invoked when a live chart in this column requests or clears a deferred
    /// tooltip.
    pub fn set_on_tooltip_request(
        &mut self,
        on_tooltip_request: impl Fn(egui::Id, Option<avenger_chart_app::TooltipRequest>, avenger_chart_app::ChartUpdates)
            + Send
            + Sync
            + 'static,
    ) {
        self.links
            .set_on_tooltip_request(Arc::new(on_tooltip_request));
    }

    /// Has `on_events` hear the events of the column's live charts, as
    /// [`ResultView::set_on_events`](crate::ResultView::set_on_events) describes: the rows of
    /// the charts of one frame of the window make one frame of events, in the order of the
    /// charts in the column.
    pub fn set_on_events(&mut self, on_events: impl Fn(RecordBatch) + Send + Sync + 'static) {
        self.on_events = Some(Arc::new(on_events));
    }

    /// Has the live charts of the column capture the events of their inputs, or stop, as
    /// [`ResultView::capture_events`](crate::ResultView::capture_events) describes.
    pub fn capture_events(&mut self, on: bool) {
        self.links.events().set_capture(on);
    }

    /// Configures which laid-out elements emit `type = 'viewport'` rows for live charts.
    pub fn set_viewport_subscription(
        &mut self,
        subscription: avenger_chart::events::ViewportSubscription,
    ) {
        self.links.events().set_viewport_subscription(subscription);
    }

    /// Whether the column has no section.
    pub fn is_empty(&self) -> bool {
        self.sections.is_empty()
    }

    /// Gives the column the outline `items`. A section whose key the column already has keeps
    /// what it shows, with the views and the selections of its chart, and a section that the
    /// outline leaves out drops its charts. A column that had no outline opens at the section
    /// `opened`, under the headings directly above it, and marks it. A later outline keeps the
    /// place of the column, and moves the mark.
    pub fn set_outline(
        &mut self,
        items: Vec<ColumnItem>,
        opened: Option<&str>,
        state: &RenderState,
    ) {
        let first = self.rows.is_empty();
        let mut before = std::mem::take(&mut self.sections);
        self.rows.clear();
        for item in items {
            match item {
                ColumnItem::Heading { level, text } => self.rows.push(Row::Heading { level, text }),
                ColumnItem::Section(ColumnSection { key, caption }) => {
                    let known = before.iter().position(|section| section.key == key);
                    let mut section = match known {
                        Some(index) => before.swap_remove(index),
                        None => Section {
                            key,
                            caption: None,
                            errors: Vec::new(),
                            body: Body::Waiting,
                            height: None,
                            shown: false,
                        },
                    };
                    section.caption = caption;
                    self.rows.push(Row::Section(self.sections.len()));
                    self.sections.push(section);
                }
            }
        }
        for mut section in before {
            section.body.clear(state);
        }
        self.opened = opened.map(str::to_string);
        if first {
            self.anchor = None;
            self.offset = 0.0;
            let section = opened.and_then(|key| {
                (self.rows.iter()).position(|row| self.row_id(row) == RowId::Section(key.into()))
            });
            if let Some(mut row) = section {
                while row > 0 && matches!(self.rows[row - 1], Row::Heading { .. }) {
                    row -= 1;
                }
                self.anchor = Some((self.row_id(&self.rows[row]), 0.0));
            }
        }
    }

    /// Shows `content` in the section `key`, in place of what it showed, and drops its errors.
    /// A section of one chart that takes another chart keeps its views and its selections, and
    /// holds or refits its layout by `layout`, as [`ResultView::set_result`] does.
    pub fn set_content(
        &mut self,
        key: &str,
        content: SectionContent,
        layout: avenger_chart_app::Layout,
        state: &RenderState,
    ) {
        let Some(section) = self.sections.iter_mut().find(|section| section.key == key) else {
            return;
        };
        section.errors.clear();
        let chart = match &content {
            SectionContent::Result(result) if result.shape() == Shape::Chart => {
                result.chart(0, 0).cloned()
            }
            _ => None,
        };
        match (chart, content) {
            (Some(chart), _) => match &mut section.body {
                Body::Chart(body) => {
                    if body.chart != chart {
                        if let Some(live) = &body.live {
                            live.set_chart(chart.clone(), layout);
                        }
                        body.chart = chart;
                        body.failed = None;
                    }
                }
                body => {
                    body.clear(state);
                    *body = Body::Chart(Box::new(ChartBody {
                        chart,
                        live: None,
                        failed: None,
                        kept: None,
                    }));
                }
            },
            (None, content) => {
                if !matches!(section.body, Body::Table(_)) {
                    section.body.clear(state);
                    self.tables += 1;
                    section.body = Body::Table(Box::new(TableBody {
                        view: ResultView::numbered(self.tables << 32),
                        id: egui::Id::new(("column table", &section.key)),
                        linked: false,
                    }));
                }
                let Body::Table(table) = &mut section.body else {
                    unreachable!("a table");
                };
                match content {
                    SectionContent::Result(result) => table.view.set_result(result, layout, state),
                    SectionContent::Rows(source) => table.view.set_rows(source, state),
                }
            }
        }
    }

    /// Shows the errors `errors` of the last run of the section `key` over what the section
    /// showed before, which stays.
    pub fn set_errors(&mut self, key: &str, errors: Vec<String>) {
        if let Some(section) = self.sections.iter_mut().find(|section| section.key == key) {
            section.errors = errors;
        }
    }

    /// Drops the outline and the textures of the charts.
    pub fn clear(&mut self, state: &RenderState) {
        for section in &mut self.sections {
            section.body.clear(state);
        }
        self.sections.clear();
        self.rows.clear();
        self.anchor = None;
        self.offset = 0.0;
    }

    /// Restyles the charts with `shared`'s cascade and preferences, as [`ResultView::restyle`].
    pub fn restyle(&mut self, shared: &Shared<'_>) {
        for section in &mut self.sections {
            match &mut section.body {
                Body::Chart(body) => {
                    if let Some(live) = &body.live {
                        live.restyle(shared.cascade.clone(), shared.preferences.clone());
                    }
                }
                Body::Table(table) => table.view.restyle(shared),
                Body::Waiting => {}
            }
        }
    }

    /// Whether a table of the column shows chart cells, the cells that
    /// [`ColumnView::interactive`] makes live.
    pub fn shows_chart_cells(&self) -> bool {
        self.sections.iter().any(|section| match &section.body {
            Body::Table(table) => table.view.shows_chart_cells(),
            _ => false,
        })
    }

    /// Whether a chart of the column still works, or a section waits to build its chart, so
    /// that the host asks for another frame.
    pub fn busy(&self) -> bool {
        self.building
            || self.sections.iter().any(|section| match &section.body {
                Body::Chart(body) => body.live.as_ref().is_some_and(LiveChart::busy),
                Body::Table(table) => table.view.busy(),
                Body::Waiting => false,
            })
    }

    /// What finds `row` again after the outline changes.
    fn row_id(&self, row: &Row) -> RowId {
        match row {
            Row::Heading { level, text } => RowId::Heading(*level, text.clone()),
            Row::Section(index) => RowId::Section(self.sections[*index].key.clone()),
        }
    }

    /// The place of the column's anchor among its rows.
    fn anchored(&self) -> Option<Anchor> {
        let (id, below) = self.anchor.as_ref()?;
        let row = (self.rows.iter()).position(|row| self.row_id(row) == *id)?;
        Some(Anchor { row, below: *below })
    }

    /// The galleys and the sizes of the rows at the width `width` of the sections.
    fn measure(&self, ui: &egui::Ui, width: f32) -> Vec<Measured> {
        let visuals = ui.visuals();
        let painter = ui.painter();
        (self.rows.iter())
            .map(|row| match row {
                Row::Heading { level, text } => {
                    let (size, above) = heading_size(*level);
                    let color = match level {
                        1..=3 => visuals.strong_text_color(),
                        _ => visuals.text_color(),
                    };
                    let font = egui::FontId::proportional(size);
                    let galley = painter.layout(text.clone(), font, color, width);
                    let height = above + galley.size().y + 6.0;
                    Measured::Heading {
                        galley,
                        above,
                        height,
                    }
                }
                Row::Section(index) => {
                    let section = &self.sections[*index];
                    let errors = (!section.errors.is_empty()).then(|| {
                        let font = egui::FontId::monospace(12.0);
                        let text = section.errors.join("\n");
                        painter.layout(text, font, visuals.error_fg_color, width)
                    });
                    let caption = section.caption.as_ref().map(|caption| {
                        let font = egui::FontId::proportional(12.0);
                        painter.layout(caption.clone(), font, visuals.weak_text_color(), width)
                    });
                    let mut failed = None;
                    let (body, body_width) = match &section.body {
                        Body::Waiting => (
                            if errors.is_some() {
                                0.0
                            } else {
                                DEFAULT_HEIGHT
                            },
                            width,
                        ),
                        Body::Table(_) => (TABLE_HEIGHT, width),
                        Body::Chart(body) => match (&body.live, &body.failed) {
                            (_, Some(message)) => {
                                let font = egui::FontId::monospace(12.0);
                                let galley = painter.layout(
                                    message.clone(),
                                    font,
                                    visuals.error_fg_color,
                                    width,
                                );
                                let height = galley.size().y;
                                failed = Some(galley);
                                (height, width)
                            }
                            (Some(live), None) => (
                                (live.content_height().or(section.height))
                                    .unwrap_or(DEFAULT_HEIGHT),
                                live.min_width().map_or(width, |min| min.max(width)),
                            ),
                            (None, None) => (section.height.unwrap_or(DEFAULT_HEIGHT), width),
                        },
                    };
                    let over = errors.as_ref().map_or(0.0, |galley| galley.size().y + 6.0);
                    let under = caption.as_ref().map_or(0.0, |galley| galley.size().y + 4.0);
                    Measured::Section {
                        index: *index,
                        errors,
                        failed,
                        caption,
                        body,
                        width: body_width,
                        height: over + body + under + GAP,
                    }
                }
            })
            .collect()
    }

    /// Builds the charts of the sections near the visible part, one in a frame, and frees those
    /// that are far from it. Returns whether a chart built or was freed, which changes the
    /// heights of the rows.
    fn build_and_free(
        &mut self,
        measured: &[Measured],
        layout: &Layout,
        visible: Visible,
        ctx: &egui::Context,
        shared: &Shared<'_>,
    ) -> bool {
        let Visible {
            offset,
            view,
            width,
        } = visible;
        let mut changed = false;
        self.building = false;
        let mut built = false;
        for (row, measure) in measured.iter().enumerate() {
            let Measured::Section { index, .. } = measure else {
                continue;
            };
            let section = &mut self.sections[*index];
            let Body::Chart(body) = &mut section.body else {
                continue;
            };
            let near = layout.within(row, offset, view, NEAR);
            let far = !layout.within(row, offset, view, FAR);
            if far {
                if let Some(live) = body.live.take() {
                    section.height = live.content_height().or(section.height);
                    body.kept = Some(live.kept());
                    live.free(shared.state);
                    changed = true;
                }
            } else if near && body.live.is_none() && body.failed.is_none() {
                if built {
                    // One app builds in a frame, so the window stays live while a column opens.
                    self.building = true;
                    continue;
                }
                built = true;
                changed = true;
                let id = egui::Id::new(("column chart", &section.key));
                let height = section.height.unwrap_or(DEFAULT_HEIGHT);
                let live = LiveChart::new(
                    body.chart.clone(),
                    shared.cascade.clone(),
                    shared.preferences.clone(),
                    shared.engine.clone(),
                    shared.images,
                    [width, height],
                    Place::Column,
                    id,
                    shared.runtime,
                    ctx,
                    shared.state,
                    Some(self.links.on_change(id, ctx)),
                    self.links.on_focus(id),
                    self.links.host_tooltip_request(),
                    self.links.events(),
                );
                match live {
                    Ok(live) => {
                        self.links.join(&live);
                        if let Some(kept) = &body.kept {
                            live.restore(kept);
                        }
                        section.height = live.content_height().or(section.height);
                        body.live = Some(live);
                    }
                    Err(message) => {
                        body.failed = Some(format!("The chart cannot run: {message}"));
                    }
                }
            }
        }
        if self.building {
            ctx.request_repaint();
        }
        changed
    }

    /// Shows the column in the rest of `ui`, and returns an error of a table of the column, for
    /// the host to show.
    pub fn show(&mut self, ui: &mut egui::Ui, shared: &Shared<'_>) -> Option<String> {
        let error = self.show_column(ui, shared);
        // The events of the frame, after every chart took its input.
        if let Some(on_events) = &self.on_events {
            self.links.events().give(on_events);
        }
        error
    }

    fn show_column(&mut self, ui: &mut egui::Ui, shared: &Shared<'_>) -> Option<String> {
        let ctx = ui.ctx().clone();
        // Each change that a chart reported goes to the other charts, and then to the host.
        for (source, change) in self.links.receive(self.on_change.as_ref()) {
            for section in &mut self.sections {
                match &mut section.body {
                    Body::Chart(body) => {
                        give(&change, body.live.iter().filter(|live| live.id() != source));
                    }
                    Body::Table(table) if table.id != source => table.view.share(&change),
                    _ => {}
                }
            }
        }
        let scale = ctx.pixels_per_point();
        let snap = |length: f32| (length * scale).round() / scale;
        ui.add_space(TOP);
        let view = ui.available_size();
        let width = snap((view.x - LEFT - RIGHT).max(1.0));
        // A chart that the last frame drew lays out at the width of this frame before the rows
        // take their heights, so that no frame draws it at the height of another width.
        for section in &mut self.sections {
            let Body::Chart(body) = &mut section.body else {
                continue;
            };
            if let Some(live) = (body.live.as_mut()).filter(|_| section.shown) {
                let wide = live.min_width().map_or(width, |min| min.max(width));
                live.fit(ui, wide, shared.state, shared.runtime);
                section.height = live.content_height().or(section.height);
            }
            section.shown = false;
        }
        // The rows, and the offset that keeps the anchor where it is.
        let mut measured = self.measure(ui, width);
        let mut layout = Layout::new(measured.iter().map(Measured::height));
        let offset = |layout: &Layout, column: &Self| {
            (column.anchored())
                .and_then(|anchor| layout.offset(anchor))
                .unwrap_or(column.offset)
        };
        let visible = Visible {
            offset: offset(&layout, self),
            view: view.y,
            width,
        };
        if self.build_and_free(&measured, &layout, visible, &ctx, shared) {
            measured = self.measure(ui, width);
            layout = Layout::new(measured.iter().map(Measured::height));
        }
        let at = offset(&layout, self);
        let content = (measured.iter())
            .filter_map(|measure| match measure {
                Measured::Section { width, .. } => Some(*width),
                Measured::Heading { .. } => None,
            })
            .fold(width, f32::max);
        let mut area = egui::ScrollArea::both()
            .id_salt("avenger column")
            .auto_shrink(false);
        // An offset that the rows above the anchor moved takes the place of the area's own.
        if (at - self.offset).abs() > 0.5 {
            area = area.vertical_scroll_offset(at);
        }
        let Self {
            sections,
            links,
            opened,
            interactive,
            ..
        } = self;
        let mut error = None;
        let mut resized = false;
        let output = area.show_viewport(ui, |ui, viewport| {
            ui.set_min_size(egui::vec2(LEFT + content + RIGHT, layout.total()));
            let origin = ui.min_rect().min;
            for (row, measure) in measured.iter().enumerate() {
                let (top, height) = (layout.top(row), layout.height(row));
                // A row outside the visible part draws nothing.
                if top + height < viewport.min.y || top > viewport.max.y {
                    continue;
                }
                let at = egui::pos2(snap(origin.x + LEFT), snap(origin.y + top));
                match measure {
                    Measured::Heading { galley, above, .. } => {
                        let at = at + egui::vec2(0.0, *above);
                        ui.painter()
                            .galley(at, galley.clone(), ui.visuals().text_color());
                    }
                    Measured::Section {
                        index,
                        errors,
                        failed,
                        caption,
                        body,
                        width,
                        ..
                    } => {
                        let section = &mut sections[*index];
                        section.shown = true;
                        if opened.as_deref() == Some(section.key.as_str()) {
                            let rule = egui::Rect::from_min_size(
                                egui::pos2(snap(origin.x + 7.0), at.y),
                                egui::vec2(3.0, height - GAP),
                            );
                            let color = ui.visuals().selection.bg_fill;
                            ui.painter().rect_filled(rule, 1.5, color);
                        }
                        let mut at = at;
                        if let Some(errors) = errors {
                            let color = ui.visuals().error_fg_color;
                            ui.painter().galley(at, errors.clone(), color);
                            at.y += errors.size().y + 6.0;
                        }
                        let rect = egui::Rect::from_min_size(at, egui::vec2(*width, snap(*body)));
                        match &mut section.body {
                            Body::Waiting => {}
                            Body::Chart(chart) => {
                                if let Some(failed) = failed {
                                    let color = ui.visuals().error_fg_color;
                                    ui.painter().galley(at, failed.clone(), color);
                                } else if let Some(live) = &mut chart.live {
                                    live.show(
                                        ui,
                                        rect,
                                        shared.state,
                                        shared.runtime,
                                        shared.settle,
                                    );
                                    // The chart laid out at its new width, and tells the
                                    // height that the next frame gives it.
                                    let needs = live.content_height();
                                    if needs.is_some_and(|needs| (needs - body).abs() > 0.5) {
                                        resized = true;
                                    }
                                    section.height = needs.or(section.height);
                                }
                            }
                            Body::Table(table) => {
                                if !table.linked {
                                    table
                                        .view
                                        .set_on_change_from(links.on_change_from(table.id, &ctx));
                                    if let Some(on_focus) = links.host_focus() {
                                        table
                                            .view
                                            .set_on_focus(move |id, focus| on_focus(id, focus));
                                    }
                                    if let Some(on_tip) = links.host_tooltip_request() {
                                        table.view.set_on_tooltip_request(
                                            move |id, req, updates| on_tip(id, req, updates),
                                        );
                                    }
                                    table.view.set_clauses(&links.all(), &links.managed);
                                    table.view.join_events(links.events());
                                    table.linked = true;
                                }
                                table.view.interactive = *interactive;
                                let stroke = ui.visuals().widgets.noninteractive.bg_stroke;
                                ui.painter().rect_stroke(
                                    rect,
                                    2.0,
                                    stroke,
                                    egui::StrokeKind::Outside,
                                );
                                let builder =
                                    egui::UiBuilder::new().max_rect(rect).id_salt(table.id);
                                let mut child = ui.new_child(builder);
                                child.set_clip_rect(rect.intersect(ui.clip_rect()));
                                if let Some(message) = table.view.show(&mut child, shared) {
                                    error.get_or_insert(message);
                                }
                            }
                        }
                        if let Some(caption) = caption {
                            let at = egui::pos2(at.x, rect.bottom() + 4.0);
                            let color = ui.visuals().weak_text_color();
                            ui.painter().galley(at, caption.clone(), color);
                        }
                    }
                }
            }
        });
        if resized {
            ctx.request_repaint();
        }
        self.offset = output.state.offset.y;
        self.anchor = (layout.anchor(self.offset))
            .map(|anchor| (self.row_id(&self.rows[anchor.row]), anchor.below));
        error
    }
}

/// The visible part of the column: its scroll offset, its height, and the width of its sections.
#[derive(Clone, Copy)]
struct Visible {
    offset: f32,
    view: f32,
    width: f32,
}

/// A row of the column as a frame draws it: its galleys and its sizes.
enum Measured {
    Heading {
        galley: Arc<egui::Galley>,
        /// The room over the heading's text.
        above: f32,
        height: f32,
    },
    Section {
        index: usize,
        errors: Option<Arc<egui::Galley>>,
        /// The error of a chart whose app failed to build, in place of the chart.
        failed: Option<Arc<egui::Galley>>,
        caption: Option<Arc<egui::Galley>>,
        /// The height of the section's chart or table.
        body: f32,
        /// The width of the section's chart or table.
        width: f32,
        height: f32,
    },
}

impl Measured {
    fn height(&self) -> f32 {
        match self {
            Measured::Heading { height, .. } | Measured::Section { height, .. } => *height,
        }
    }
}

/// The size of the text of a heading of the level `level`, and the room over it.
fn heading_size(level: u8) -> (f32, f32) {
    match level {
        0 | 1 => (24.0, 14.0),
        2 => (20.0, 12.0),
        3 => (17.0, 10.0),
        4 => (15.0, 8.0),
        5 => (14.0, 6.0),
        _ => (13.0, 6.0),
    }
}
