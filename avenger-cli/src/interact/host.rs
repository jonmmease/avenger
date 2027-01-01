//! A document has one session and an offscreen app for each chart cell.

use super::{input::Driver, script::Input};
use crate::{
    render::{self, Renderer},
    report::{Report, Severity},
    view::{Outcome, Section, Session},
};
use avenger_app::app::AvengerApp;
use avenger_chart::{events::frame, results::QueryResult, Chart};
use avenger_chart_app::{
    viewport_oscillation_warning, ChartApp, ChartAppState, ChartChange, ChartUpdate, ChartUpdates,
    Layout, TooltipRequest, MAX_SETTLE_PASSES,
};
use avenger_query_graph::ReplayClock;
use avenger_scenegraph::scene_graph::SceneGraph;
use avenger_style::Cascade;
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub(super) fn failure(error: render::Failure) -> String {
    match error {
        render::Failure::Usage(error) => error,
        render::Failure::Reports(reports) => reports
            .into_iter()
            .map(|r| r.message)
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

pub(super) struct Cell {
    pub unit: String,
    row: usize,
    column: usize,
    pub chart: Chart,
    pub app: AvengerApp<ChartAppState>,
    updates: ChartUpdates,
}

impl Cell {
    pub fn scene(&self) -> SceneGraph {
        let [width, height] = self.app.size();
        SceneGraph {
            width,
            height,
            origin: [0., 0.],
            marks: self
                .app
                .scenes()
                .iter()
                .flat_map(|s| s.marks.clone())
                .collect(),
        }
    }

    async fn settle(&mut self, now: Instant, timeout: Duration) -> Result<(), String> {
        // Wait before taking the rebuild request. Otherwise the task can finish
        // between refresh and pending(), leaving the old hit tree for an input.
        let deadline = Instant::now()
            .checked_add(timeout)
            .ok_or("timeout out of range")?;
        self.updates.settle(deadline);
        if self.updates.pending() {
            return Err(format!(
                "chart {} did not finish preparing within {timeout:?}",
                self.unit
            ));
        }
        if let Some(e) = self.updates.error() {
            return Err(e.to_string());
        }
        self.app.refresh_at(now).await;
        Ok(())
    }
}

#[derive(Default)]
struct Reports {
    changes: Vec<(u64, ChartChange)>,
    foci: Vec<(u64, Option<avenger_selection::Focus>)>,
    tooltips: Vec<(usize, Option<TooltipRequest>)>,
}

pub(super) struct Host {
    pub session: Session,
    pub cells: Vec<Cell>,
    pub input: usize,
    pub renderer: Renderer,
    pub driver: Driver,
    pub clock: Arc<ReplayClock>,
    pub recorded: avenger_streaming::EventRecording,
    pub origin: Instant,
    reports: Arc<Mutex<Reports>>,
    timeout: Duration,
    json: bool,
}

type Results = Vec<(String, Arc<QueryResult>)>;

fn results(outcome: Outcome) -> Result<(Option<String>, Results), String> {
    let (target, sections) = match outcome {
        Outcome::Published { result, .. } => {
            return match result {
                Some(result) => results(*result),
                None => Ok((None, vec![])),
            }
        }
        Outcome::Ran(chart) => return Ok((Some(String::new()), vec![(String::new(), chart)])),
        Outcome::Column(column) => (column.opened, column.sections),
        Outcome::Sections(sections) => (None, sections),
        Outcome::Failed(errors) => return Err(errors.join("\n")),
        Outcome::Rows(_) => return Err("the target is a table without a chart".into()),
        Outcome::StyleFailed(error) => return Err(error),
        Outcome::Restyled(_) => return Err("unexpected stylesheet reload".into()),
    };
    let mut cells = Vec::new();
    for (unit, section) in sections {
        match section {
            Section::Ran(chart) => cells.push((unit, chart)),
            Section::Failed(errors) => return Err(errors.join("\n")),
            Section::Rows(_) => {}
        }
    }
    Ok((target, cells))
}

impl Host {
    pub async fn open(
        target: &str,
        clock: Arc<ReplayClock>,
        options: &render::Options,
        json: bool,
    ) -> Result<Self, String> {
        let mut events = avenger_streaming::EventQueue::new(avenger_chart::events::schema())
            .map_err(|error| error.to_string())?;
        let recorded = events.record();
        let (session, outcome) = Session::open_replay(target, &clock, events).await?;
        let viewport_sub = session.viewport_subscription();
        let initial = session.clauses();
        let (opened, results) = results(outcome)?;
        let renderer = Renderer::new(options, &session.target().files)?;
        let sheets = session.stylesheet().sheet.iter().chain(&renderer.extra);
        let cascade: Arc<Cascade> = avenger_style::chart_cascade(
            options.color_scheme.background(),
            false,
            session.stylesheet().components(),
            sheets,
        );
        let reports = Arc::new(Mutex::new(Reports::default()));
        let mut cells = Vec::new();
        let mut input = None;
        let origin = Instant::now();
        let name = opened
            .as_deref()
            .or_else(|| results.first().map(|(unit, _)| unit.as_str()));
        for (unit, result) in &results {
            let chosen = if Some(unit.as_str()) == name {
                Some(match &options.chart {
                    Some(pick) => render::pick(result, pick)?,
                    None if result.num_rows() == 1 && result.chart_columns().len() == 1 => {
                        render::pick(result, "1")?
                    }
                    None => {
                        return Err(
                            "use --chart ROW[.COLUMN] to choose the chart that receives input"
                                .into(),
                        )
                    }
                })
            } else {
                None
            };
            for row in 0..result.num_rows() {
                for column in result.chart_columns() {
                    let Some(chart) = result.chart(row, column) else {
                        continue;
                    };
                    let index = cells.len();
                    let is_input = chosen.is_some_and(|c| std::ptr::eq(c, chart));
                    if is_input {
                        input = Some(index);
                    }
                    let size = match if is_input { options.size } else { [None, None] } {
                        [Some(w), Some(h)] => [w, h],
                        sides => render::natural_size(chart, &cascade, options, &renderer, sides)
                            .map_err(failure)?,
                    };
                    let updates = ChartUpdates::new();
                    updates.capture_events(true);
                    updates.set_viewport_subscription(viewport_sub.clone());
                    updates.set_pixel_ratio(1.0);
                    for (name, clauses) in &initial {
                        updates.set_clauses(name, clauses.clone());
                    }
                    updates.set_preferences(options.color_scheme.preferences());
                    for mode in &options.modes {
                        if is_input && !chart.message().modes.iter().any(|m| m.name == *mode) {
                            return Err(format!("unknown chart mode {mode:?}"));
                        }
                        updates.set_mode(mode.clone(), true);
                    }
                    let changed = reports.clone();
                    let focused = reports.clone();
                    let tip_reports = reports.clone();
                    let cell_index = cells.len();
                    let time = clock.clone();
                    let app =
                        ChartApp::new(chart.clone(), cascade.clone(), renderer.engine.clone())
                            .images(renderer.images.clone())
                            .updates(&updates)
                            .size(size)
                            .on_change(move |change| {
                                changed
                                    .lock()
                                    .unwrap()
                                    .changes
                                    .push((index as u64, change.clone()))
                            })
                            .on_focus(move |focus| {
                                focused
                                    .lock()
                                    .unwrap()
                                    .foci
                                    .push((index as u64, focus.and_then(|f| f.focus())))
                            })
                            .on_tooltip_request(move |req| {
                                tip_reports.lock().unwrap().tooltips.push((cell_index, req))
                            })
                            .build()
                            .await
                            .map_err(|e| e.to_string())?
                            .with_runtime(options.runtime.clone())
                            .map_err(|e| e.to_string())?
                            .with_clock(move || time.time().timestamp_micros());
                    let mut cell = Cell {
                        unit: unit.clone(),
                        row,
                        column,
                        chart: chart.clone(),
                        app,
                        updates,
                    };
                    cell.app.state_mut().set_host_focused(is_input);
                    cell.settle(origin, options.timeout).await?;
                    cells.push(cell);
                }
            }
        }
        let input = input.ok_or("no input chart at the requested target")?;
        let mut host = Self {
            session,
            recorded,
            cells,
            input,
            renderer,
            clock,
            origin,
            reports,
            driver: Driver::default(),
            timeout: options.timeout,
            json,
        };
        host.settle_viewports(origin, 0).await?;
        Ok(host)
    }

    async fn settle_viewports(
        &mut self,
        now: Instant,
        start_pass: usize,
    ) -> Result<Vec<usize>, String> {
        let sub = self.session.viewport_subscription();
        let mut changed = Vec::new();
        for pass in start_pass..=MAX_SETTLE_PASSES {
            let mut captured = Vec::new();
            if sub.is_active() {
                for cell in &mut self.cells {
                    captured.extend(cell.app.state_mut().take_viewport_events());
                }
            }
            let changes = std::mem::take(&mut self.reports.lock().unwrap().changes);
            if captured.is_empty() && changes.is_empty() {
                break;
            }
            if pass == MAX_SETTLE_PASSES && !captured.is_empty() {
                let mut ids = std::collections::BTreeSet::new();
                for row in &captured {
                    if let Some(id) = &row.mark_id {
                        ids.insert(id.clone());
                    }
                }
                let ids: Vec<String> = ids.into_iter().collect();
                eprintln!("warning: {}", viewport_oscillation_warning(&ids));
                break;
            }
            let frames = if captured.is_empty() {
                Vec::new()
            } else {
                vec![frame(&captured)]
            };
            let has_debounced = self
                .session
                .graph()
                .is_some_and(avenger_query_graph::chart_graph::ChartGraph::has_debounced_streams);
            let at = has_debounced.then(|| now.saturating_duration_since(self.origin));
            let outcome = self
                .session
                .pass_with_timing(changes, frames, at, None)
                .await;
            if let Some(outcome) = outcome {
                let published = match &outcome {
                    Outcome::Published { change, .. } => Some(change.selections.clone()),
                    _ => None,
                };
                for (unit, result) in results(outcome)?.1 {
                    for (i, cell) in self
                        .cells
                        .iter_mut()
                        .enumerate()
                        .filter(|(_, c)| c.unit == unit)
                    {
                        let chart = result
                            .chart(cell.row, cell.column)
                            .ok_or("a chart disappeared during viewport settle")?;
                        if cell.chart == *chart {
                            continue;
                        }
                        cell.chart = chart.clone();
                        cell.updates
                            .send(ChartUpdate::new(chart.clone()).layout(Layout::Hold));
                        cell.settle(now, self.timeout).await?;
                        if !changed.contains(&i) {
                            changed.push(i);
                        }
                    }
                }
                if let Some(selections) = published {
                    for (index, cell) in self.cells.iter_mut().enumerate() {
                        for (name, clauses) in &selections {
                            cell.updates.set_clauses(name, clauses.clone());
                        }
                        cell.settle(now, self.timeout).await?;
                        if !changed.contains(&index) {
                            changed.push(index);
                        }
                    }
                }
            }
        }
        Ok(changed)
    }

    pub fn target(&self) -> &Cell {
        &self.cells[self.input]
    }

    pub async fn tick(
        &mut self,
        elapsed: Duration,
        inputs: &[Input],
        index: u64,
        count: u64,
        mut timing: Option<&mut super::profile::Timing>,
    ) -> Result<Vec<usize>, String> {
        let now = self
            .origin
            .checked_add(elapsed)
            .ok_or("frame time out of range")?;
        self.driver.begin();
        let cell = &mut self.cells[self.input];
        for input in inputs {
            let (modifiers, events) = self.driver.events(input, index, count, cell.app.size());
            cell.app.set_modifiers(modifiers);
            for event in events {
                cell.app.update_at(&event, now).await;
            }
        }
        let mut captured = Vec::new();
        for cell in &mut self.cells {
            cell.settle(now, self.timeout).await?;
            captured.extend(cell.app.state_mut().take_events());
        }
        let had_viewport = captured
            .iter()
            .any(|row| row.ty == avenger_chart::events::types::VIEWPORT);
        let reports = std::mem::take(&mut *self.reports.lock().unwrap());
        if !reports.foci.is_empty() {
            self.session.focused(reports.foci).await;
        }
        let frames = if captured.is_empty() {
            vec![]
        } else {
            vec![frame(&captured)]
        };
        // Opening the session already ran the schedules for frame zero.
        let has_debounced = self
            .session
            .graph()
            .is_some_and(avenger_query_graph::chart_graph::ChartGraph::has_debounced_streams);
        let at = ((!elapsed.is_zero() && self.session.next_tick().is_some())
            || (has_debounced && (!frames.is_empty() || !reports.changes.is_empty())))
        .then_some(elapsed);
        let mut changed = Vec::new();
        let split = timing.as_deref_mut().map(|t| {
            t.input(captured.len());
            &mut t.update_end
        });
        let outcome = self
            .session
            .pass_with_timing(reports.changes, frames, at, split)
            .await;
        if let Some(t) = timing {
            t.results();
        }
        if let Some(outcome) = outcome {
            let published = match &outcome {
                Outcome::Published { change, .. } => Some(change.selections.clone()),
                _ => None,
            };
            for (unit, result) in results(outcome)?.1 {
                for (i, cell) in self
                    .cells
                    .iter_mut()
                    .enumerate()
                    .filter(|(_, c)| c.unit == unit)
                {
                    let chart = result
                        .chart(cell.row, cell.column)
                        .ok_or("a chart disappeared during replay")?;
                    if cell.chart == *chart {
                        continue;
                    }
                    cell.chart = chart.clone();
                    cell.updates
                        .send(ChartUpdate::new(chart.clone()).layout(Layout::Hold));
                    cell.settle(now, self.timeout).await?;
                    changed.push(i);
                }
            }
            // A restyle can change the scene without replacing the chart.
            if let Some(selections) = published {
                for (index, cell) in self.cells.iter_mut().enumerate() {
                    for (name, clauses) in &selections {
                        cell.updates.set_clauses(name, clauses.clone());
                    }
                    cell.settle(now, self.timeout).await?;
                    if !changed.contains(&index) {
                        changed.push(index);
                    }
                }
            }
        }
        let start_pass = usize::from(had_viewport);
        for index in self.settle_viewports(now, start_pass).await? {
            if !changed.contains(&index) {
                changed.push(index);
            }
        }
        // Settle any deferred tooltip requests read-only without triggering normal graph ticks.
        let mut tooltip_reqs = reports.tooltips;
        tooltip_reqs.extend(std::mem::take(&mut self.reports.lock().unwrap().tooltips));
        if !tooltip_reqs.is_empty() {
            if let Some(graph) = self.session.graph().cloned() {
                let clauses = self.session.clauses();
                let mut latest: std::collections::BTreeMap<usize, Option<TooltipRequest>> =
                    Default::default();
                for (cell_idx, req) in tooltip_reqs {
                    latest.insert(cell_idx, req);
                }
                for (cell_idx, req) in latest {
                    let Some(req) = req else {
                        continue;
                    };
                    let chart_idx = self
                        .session
                        .chart_index_for_unit(&self.cells[cell_idx].unit);
                    let reply =
                        crate::view::run_tooltip_reply(&graph, chart_idx, req, &clauses).await;
                    self.cells[cell_idx].updates.send_tooltip(reply);
                    self.cells[cell_idx].app.refresh_at(now).await;
                    if !changed.contains(&cell_idx) {
                        changed.push(cell_idx);
                    }
                }
            }
        }
        Ok(changed)
    }

    pub fn scene(&self) -> SceneGraph {
        let scene = self.target().scene();
        self.wait_for_images(&scene);
        scene
    }

    pub fn wait_for_images(&self, scene: &SceneGraph) {
        let urls = scene.image_urls();
        if !urls.is_empty() {
            self.renderer
                .wait_for_images(&urls, scene.external_image_mark_urls(), self.timeout);
            if self.json {
                for message in self.renderer.warnings() {
                    let report = Report::file(
                        &self.session.target().file,
                        Severity::Warning,
                        message,
                        "interact",
                    );
                    super::json_diagnostic(report);
                }
            } else {
                self.renderer.print_warnings();
            }
        }
    }
}
