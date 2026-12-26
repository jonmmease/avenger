//! Offscreen playback of scripted chart input.

mod cursor;
mod encoder;
mod host;
mod input;
mod profile;
pub(crate) mod report;
mod script;
mod video;

use crate::{parse_size, render};
use avenger_query_graph::ReplayClock;
use avenger_sql_project::ChartQuery;
use chrono::{DateTime, Utc};
use host::Host;
use report::Snapshot;
use script::{Line, Log, Report, Step};
use serde_json::json;
use std::{
    collections::HashMap,
    io::{self, BufRead, Write},
    path::PathBuf,
    process::ExitCode,
    time::Duration,
};

#[derive(clap::Args)]
pub(crate) struct Options {
    /// Chart script, FILE#LABEL or FILE:LINE.
    #[arg(required_unless_present = "cursor_license")]
    target: Option<String>,
    /// UTF-8 interaction script, or - for a line-oriented stream.
    #[arg(long, required_unless_present = "cursor_license")]
    script: Option<String>,
    /// Print the Android cursor artwork license and exit.
    #[arg(long, exclusive = true)]
    cursor_license: bool,
    /// Use WGPU for PNG snapshots, video and profiled draws. The default is CPU rendering.
    #[arg(long)]
    wgpu: bool,
    /// Report offscreen frame timings and the five slowest updates at the end of playback.
    #[arg(long)]
    profile: bool,
    /// Write one row per frame to a new local .parquet file and report the summary.
    #[arg(long, value_name = "profile.parquet")]
    profile_out: Option<PathBuf>,
    /// Draw the input chart every frame and include offscreen render timings.
    #[arg(long, conflicts_with = "record")]
    profile_render: bool,
    /// Pixels per logical pixel for profiled draws (0 < scale <= 16).
    #[arg(long, requires = "profile_render", default_value_t = 1.)]
    profile_scale: f32,
    /// Logical input size, WxH.
    #[arg(long)]
    size: Option<String>,
    /// Choose the input chart by ROW[.COLUMN].
    #[arg(long)]
    chart: Option<String>,
    /// Virtual frames per second.
    #[arg(long, default_value_t = 120)]
    fps: u32,
    /// Start of frame zero in UTC.
    #[arg(long, default_value = "2026-01-01T00:00:00Z")]
    start: String,
    /// Initial level of playback logging.
    #[arg(long, value_enum, default_value = "off")]
    log: Log,
    /// Set the chart color scheme and recording cursor contrast.
    #[arg(long, default_value = "light", value_parser = ["light", "dark"])]
    color_scheme: String,
    /// Apply a stylesheet after the project's styles.
    #[arg(long)]
    style: Option<PathBuf>,
    /// Enable a chart mode. Repeat to enable several.
    #[arg(long = "mode", value_name = "MODE")]
    modes: Vec<String>,
    /// Seconds to wait for each chart, its images or a profiled WGPU submission.
    #[arg(long, default_value_t = 10.)]
    timeout: f64,
    #[command(flatten)]
    video: Video,
}

impl Options {
    // Clap requires both for playback, but neither for --cursor-license.
    fn target(&self) -> &str {
        self.target.as_deref().expect("playback requires a target")
    }

    fn script(&self) -> &str {
        self.script.as_deref().expect("playback requires a script")
    }
}

#[derive(clap::Args)]
struct Video {
    /// Record the input chart with pointer, click and keyboard cues.
    #[arg(long)]
    record: Option<PathBuf>,
    /// Video samples per virtual second.
    #[arg(long, default_value_t = 30, requires = "record")]
    video_fps: u32,
    /// Pixels per logical pixel in a video (0 < scale <= 16). PNG shots always use scale 1.
    #[arg(long, default_value_t = 1., requires = "record")]
    video_scale: f32,
    /// Use this ffmpeg executable, even for MP4 or MOV on macOS.
    #[arg(long, requires = "record")]
    ffmpeg: Option<PathBuf>,
    /// Output options for ffmpeg, after --.
    #[arg(last = true, requires = "record", value_name = "FFMPEG_OPTIONS")]
    arguments: Vec<String>,
}

pub(crate) fn run(options: Options, json: bool) -> ExitCode {
    if options.cursor_license {
        print!("{}", include_str!("cursors/NOTICE"));
        return ExitCode::SUCCESS;
    }
    let script = options.script();
    let result: Result<u8, String> = (|| {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .map_err(|e| e.to_string())?;
        let size = parse_size(options.size.as_deref())?;
        if options.fps == 0 {
            return Err("--fps must be positive".into());
        }
        let timeout =
            Duration::try_from_secs_f64(options.timeout).map_err(|_| "invalid timeout")?;
        let start = options
            .start
            .parse::<DateTime<Utc>>()
            .or_else(|_| {
                DateTime::parse_from_str(&options.start, "%Y-%m-%d %H:%M:%S%.f%#z")
                    .map(|t| t.to_utc())
            })
            .map_err(|_| "invalid start timestamp")?;
        let render = render::Options {
            size,
            scale: 1.,
            wgpu: options.wgpu,
            color_scheme: if options.color_scheme == "dark" {
                avenger_style::ColorScheme::Dark
            } else {
                avenger_style::ColorScheme::Light
            },
            transparent: false,
            style: options.style.clone(),
            modes: options.modes.clone(),
            chart: options.chart.clone(),
            rows: 10,
            timeout,
            runtime: rt.handle().clone(),
        };
        if options.profile_render {
            cursor::check_scale("--profile-scale", options.profile_scale)?;
        }
        let recording = options.video.record.is_some();
        if recording {
            let video = &options.video;
            if video.video_fps == 0 || video.video_fps > i32::MAX as u32 {
                return Err("invalid --video-fps".into());
            }
            cursor::check_scale("--video-scale", video.video_scale)?;
            if !video.native(cfg!(target_os = "macos")) {
                let exe = video.ffmpeg.clone().unwrap_or_else(|| "ffmpeg".into());
                let exists = |path: &std::path::Path| {
                    path.is_file() || (cfg!(windows) && path.with_extension("exe").is_file())
                };
                if !exists(&exe)
                    && !std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
                        .any(|p| exists(&p.join(&exe)))
                {
                    return Err(format!("{} not found. Install ffmpeg or set --ffmpeg PATH. On macOS, plain MP4 and MOV use AVFoundation.",exe.display()));
                }
            }
        }
        let profile_path = profile::export::validate(&options).map_err(|e| format!("{e:#}"))?;
        let mut buffer = Vec::new();
        let stream = script == "-";
        let mut status = 0;
        if !stream {
            let source = std::fs::read_to_string(script).map_err(|e| format!("{script}: {e}"))?;
            for (idx, raw) in source.lines().enumerate() {
                match script::parse(raw, idx + 1, options.fps, recording) {
                    Ok(Some(line)) => buffer.push(line),
                    Ok(None) => {}
                    Err(e) => {
                        diagnostic(script, idx + 1, raw, &e, json);
                        status = 1;
                    }
                }
            }
            if status != 0 {
                return Ok(status);
            }
        }
        rt.block_on(play_script(
            &options,
            json,
            start,
            render,
            buffer,
            profile_path,
        ))
    })();
    let code = match result {
        Ok(code) => code,
        Err(e) => {
            diagnostic(script, 1, "", &e, json);
            2
        }
    };
    if json {
        println!("{}", json!({"version":1,"kind":"end","status":code}));
    }
    ExitCode::from(code)
}

async fn play_script(
    options: &Options,
    json: bool,
    start: DateTime<Utc>,
    render: render::Options,
    mut buffer: Vec<Line>,
    profile_path: Option<PathBuf>,
) -> Result<u8, String> {
    let recording = options.video.record.is_some();
    let stream = options.script() == "-";
    let clock = ReplayClock::new(start);
    let target = options.target();
    let host = match Host::open(target, clock, &render, json).await {
        Ok(host) => host,
        Err(e) => {
            let file = target.split(['#', ':']).next().unwrap_or_default();
            let status = if std::path::Path::new(file).exists() {
                1
            } else {
                2
            };
            diagnostic(target, 1, "", &e, json);
            return Ok(status);
        }
    };
    let mut player = Player {
        profile: None,
        recorder: None,
        probe: None,
        output_failed: false,
        recovered: false,
        host,
        start,
        render,
        json,
        options,
        frame: 0,
        log: options.log,
        reports: (stream
            || buffer
                .iter()
                .any(|l| matches!(l.step, Step::Show(Report::Events))))
        .then(Vec::new),
        queries: HashMap::new(),
        previous: Snapshot::default(),
    };
    if !stream && !player.check(&buffer).await {
        return Ok(1);
    }
    player.profile = profile::Profile::open(options, &player.host, profile_path.as_deref())?;
    if options.profile_render {
        player.probe = Some(
            profile::draw::Probe::open(&player.host, &player.render, options.profile_scale).await?,
        );
    }
    if recording {
        player.recorder =
            Some(video::Recorder::open(&player.host, &options.video, &player.render).await?);
    }
    if let Err(e) = player.frame(None, &[], 0, 1, &[]).await {
        if player.output_failed {
            return Err(e);
        }
        diagnostic(target, 1, "", &e, json);
        return Ok(1);
    }
    if stream {
        let mut depth = 0usize;
        let mut invalid = false;
        // Bound read-ahead when a producer sends a long stream. A dedicated
        // blocking reader cannot hold a Tokio worker while waiting for input.
        let (send, mut receive) = tokio::sync::mpsc::channel(1);
        std::thread::spawn(move || {
            for item in io::stdin().lock().lines().enumerate() {
                if send.blocking_send(item).is_err() {
                    break;
                }
            }
        });
        while let Some((i, raw)) = receive.recv().await {
            let raw = raw.map_err(|e| e.to_string())?;
            let line = match script::parse(&raw, i + 1, options.fps, recording) {
                Ok(Some(line)) => line,
                Ok(None) => continue,
                Err(e) => {
                    diagnostic("<stdin>", i + 1, &raw, &e, json);
                    player.recovered = true;
                    // Even a malformed header owns its body through the matching
                    // end. Never replay the remaining lines of a damaged block.
                    if raw.trim_start().split([' ', '\t', '#', ';']).next() == Some("repeat") {
                        depth += 1;
                    }
                    invalid = depth != 0;
                    continue;
                }
            };
            match line.step {
                Step::Repeat(_) => depth += 1,
                Step::End => depth = depth.saturating_sub(1),
                _ => {}
            }
            buffer.push(line);
            if depth > 0 {
                continue;
            }
            if invalid || !player.check(&buffer).await {
                player.recovered = true;
            } else if let Err(code) = player.play(&buffer).await {
                return Ok(code);
            }
            invalid = false;
            buffer.clear();
            player.queries.clear();
            io::stdout().flush().map_err(|e| e.to_string())?;
        }
        if depth != 0 {
            if !invalid {
                let line = &buffer[0];
                diagnostic(
                    "<stdin>",
                    line.number,
                    &line.text,
                    "repeat needs an end",
                    json,
                );
            }
            return Ok(1);
        }
    } else if let Err(code) = player.play(&buffer).await {
        return Ok(code);
    }
    // Only completed playback publishes the movie. Fatal exits above drop
    // the recorder, while a stream can reach EOF after recoverable errors.
    let pending = player
        .profile
        .as_mut()
        .map(profile::Profile::finish_export)
        .transpose()?
        .flatten();
    if let Some(recorder) = player.recorder {
        let frames = recorder.count;
        recorder.finish()?;
        let duration = frames as f64 / f64::from(options.video.video_fps);
        let path = options.video.record.as_ref().unwrap();
        if json {
            println!(
                "{}",
                json!({"version":1,"kind":"video","path":path,"frames":frames,"duration":duration})
            );
        } else {
            println!("wrote {}  {frames} frames  {duration:.3}s", path.display());
        }
    }
    if let (Some(temporary), Some(path)) = (pending, profile_path) {
        temporary.persist_noclobber(&path).map_err(|e| {
            let video = if recording {
                " The movie was already saved."
            } else {
                ""
            };
            format!("cannot publish profile {}: {e}.{video}", path.display())
        })?;
    }
    if let Some(profile) = player.profile {
        profile.report(options, &player.host, json);
    }
    Ok(u8::from(player.recovered))
}

fn diagnostic(path: &str, line: usize, text: &str, error: &str, as_json: bool) {
    diagnostic_with_help(path, line, text, error, None, as_json)
}

fn diagnostic_with_help(
    path: &str,
    line: usize,
    text: &str,
    error: &str,
    help: Option<String>,
    as_json: bool,
) {
    use crate::report::{Report, Severity};
    let path = std::path::Path::new(if path == "-" { "<stdin>" } else { path });
    let word = error
        .split('"')
        .nth(1)
        .filter(|token| text.contains(token))
        .or_else(|| error.split('`').nth(1).filter(|token| text.contains(token)))
        .or_else(|| text.split_whitespace().last())
        .unwrap_or("");
    let start = text.rfind(word).unwrap_or(0);
    let mut report = Report::at(
        path,
        text,
        (start, start + word.len()),
        Severity::Error,
        error.into(),
        "interact",
    )
    .with_help(help);
    if let Some(range) = &mut report.range {
        range.start.line = line;
        range.end.line = line;
    }
    if as_json {
        json_diagnostic(report);
    } else {
        crate::report::Output::new(false).write_diagnostics(&mut io::stderr(), vec![report]);
    }
}

fn json_diagnostic(report: crate::report::Report) {
    let output = crate::report::Output::new(true);
    let mut value = output.diagnostic_values(vec![report]).pop().unwrap();
    value["version"] = json!(1);
    value["kind"] = json!("diagnostic");
    println!("{value}");
}

struct Player<'a> {
    host: Host,
    profile: Option<profile::Profile>,
    recorder: Option<video::Recorder>,
    probe: Option<profile::draw::Probe>,
    output_failed: bool,
    /// Playback continued after a diagnostic in the input stream.
    recovered: bool,
    start: DateTime<Utc>,
    render: render::Options,
    json: bool,
    options: &'a Options,
    frame: u64,
    log: Log,
    // Only show events needs frames older than the most recent step.
    reports: Option<Vec<datafusion::arrow::array::RecordBatch>>,
    previous: Snapshot,
    queries: HashMap<usize, Box<ChartQuery>>,
}

impl Player<'_> {
    async fn plan(&mut self, sql: &str) -> Result<Box<ChartQuery>, String> {
        let target = self.host.session.target_mut();
        // Analyze the whole document. Even the first cell can read event
        // fields defined by a mark in a later cell.
        let mut text = target.text.clone();
        if target.document.is_none() {
            let end = target
                .statement
                .as_ref()
                .map(|s| s.end)
                .or_else(|| crate::statement::queries(&text).last().map(|s| s.end))
                .ok_or("the target has no query")?;
            text.truncate(end);
        }
        if !text.trim_end().ends_with(';') {
            text.push_str("\n;");
        }
        text.push('\n');
        text.push_str(sql);
        let render::Planned::Query(query) =
            render::plan_text(target, &text, &avenger_sql::analysis::Overrides::new())
                .await
                .map_err(host::failure)?;
        Ok(query)
    }

    async fn check(&mut self, lines: &[Line]) -> bool {
        let state = Snapshot::of(&self.host);
        let mut ok = true;
        let mut stack = Vec::new();
        let mut positioned = self.host.driver.position.is_some();
        // Only the first pointer action can depend on the position from a
        // previous iteration. Check that boundary without expanding repeats.
        let mut needs_initial_position = None;
        for line in lines {
            let error = match &line.step {
                Step::Repeat(count) => {
                    stack.push((line, *count, needs_initial_position.take()));
                    None
                }
                Step::End => match stack.pop() {
                    None => Some("end without a repeat".to_string()),
                    Some((_, count, outer)) => {
                        let missing =
                            count > 1 && needs_initial_position == Some(true) && !positioned;
                        needs_initial_position = outer.or(needs_initial_position);
                        missing.then(|| {
                            "no pointer position for the next repetition. Start the block with `move X Y`".into()
                        })
                    }
                },
                Step::Input(inputs, _) => {
                    use script::Action::*;
                    let mut error = None;
                    for input in inputs {
                        let name = match input.action {
                            Move(_) | Scroll(..) | Click(..) | Leave => {
                                needs_initial_position.get_or_insert(false);
                                positioned = !matches!(input.action, Leave);
                                continue;
                            }
                            TimedMove(_) => "a timed move",
                            Button(_, true) => "down",
                            Button(_, false) => "up",
                            _ => continue,
                        };
                        needs_initial_position.get_or_insert(true);
                        if !positioned {
                            error = Some(format!(
                                "{name} needs a pointer position. Use `move X Y` first"
                            ));
                            break;
                        }
                    }
                    error
                }
                Step::Show(Report::Variables(Some(name)))
                    if !state.variables.contains_key(name) =>
                {
                    Some(format!("no variable `{name}` in the document"))
                }
                Step::Show(Report::Selections(Some(name)))
                    if !state.selections.contains_key(name) =>
                {
                    Some(format!("no selection `{name}` in the document"))
                }
                Step::Show(Report::Rows(Some(n))) if *n > self.host.cells.len() => {
                    Some(format!("no chart {n}"))
                }
                Step::Show(Report::Query { sql, .. }) => match self.plan(sql).await {
                    Ok(query) => {
                        self.queries.insert(line.number, query);
                        None
                    }
                    Err(e) => Some(e),
                },
                _ => None,
            };
            if let Some(error) = error {
                let help = match &line.step {
                    Step::Show(Report::Variables(_)) => Some(format!(
                        "available variables: {}",
                        state
                            .variables
                            .keys()
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(", ")
                    )),
                    Step::Show(Report::Selections(_)) => Some(format!(
                        "available selections: {}",
                        state
                            .selections
                            .keys()
                            .cloned()
                            .collect::<Vec<_>>()
                            .join(", ")
                    )),
                    Step::Show(Report::Rows(_)) => {
                        Some("use show charts to list the chart numbers".to_string())
                    }
                    _ => None,
                };
                diagnostic_with_help(
                    self.options.script(),
                    line.number,
                    &line.text,
                    &error,
                    help,
                    self.json,
                );
                ok = false;
            }
        }
        for (line, _, _) in stack {
            diagnostic(
                self.options.script(),
                line.number,
                &line.text,
                "repeat needs an end",
                self.json,
            );
            ok = false;
        }
        ok
    }

    async fn play(&mut self, lines: &[Line]) -> Result<(), u8> {
        // A file has a known final report. A stream can ask for another
        // report at any point up to EOF.
        let last_report = lines
            .iter()
            .rposition(|l| matches!(l.step, Step::Show(Report::Events)));
        let mut i = 0;
        let mut stack = Vec::new();
        let mut repeat = Vec::new();
        while let Some(line) = lines.get(i) {
            i += 1;
            let result = match &line.step {
                Step::Repeat(n) => {
                    stack.push(i);
                    repeat.push((1, *n));
                    continue;
                }
                Step::End => {
                    let (at, total) = repeat.last_mut().expect("validated repeat");
                    if *at < *total {
                        *at += 1;
                        i = *stack.last().unwrap();
                    } else {
                        stack.pop();
                        repeat.pop();
                    }
                    continue;
                }
                Step::Log(log) => {
                    self.log = *log;
                    continue;
                }
                Step::Input(inputs, n) => {
                    let mut result = Ok(());
                    for index in 0..*n {
                        result = self.frame(Some(line), inputs, index, *n, &repeat).await;
                        if result.is_err() {
                            break;
                        }
                    }
                    result
                }
                Step::Show(_) | Step::Shot(_) => self.report(line, &repeat).await,
            };
            if self.options.script() != "-"
                && last_report == Some(i - 1)
                && repeat.iter().all(|(at, total)| at == total)
            {
                self.reports = None;
            }
            let inspection = matches!(line.step, Step::Show(_) | Step::Shot(_));
            if let Err(e) = result {
                diagnostic(
                    self.options.script(),
                    line.number,
                    &line.text,
                    &e,
                    self.json,
                );
                // A failed inspection leaves the chart and clock intact. Keep
                // playing the stream, including any remaining repeat iterations.
                if !inspection || self.options.script() != "-" {
                    return Err(
                        if self.output_failed || matches!(line.step, Step::Shot(_)) {
                            2
                        } else {
                            1
                        },
                    );
                }
                self.recovered = true;
            }
            if inspection {
                io::stdout().flush().map_err(|_| 2)?;
            }
        }
        Ok(())
    }

    fn seconds(&self) -> f64 {
        self.frame as f64 / f64::from(self.options.fps)
    }

    async fn frame(
        &mut self,
        line: Option<&Line>,
        inputs: &[script::Input],
        idx: u64,
        count: u64,
        repeat: &[(u32, u32)],
    ) -> Result<(), String> {
        let time = self.seconds();
        let elapsed = Duration::try_from_secs_f64(time).map_err(|_| "frame time out of range")?;
        let delta = chrono::Duration::from_std(elapsed).map_err(|_| "frame time out of range")?;
        self.host.clock.set_time(
            self.start
                .checked_add_signed(delta)
                .ok_or("frame time out of range")?,
        );
        // Frame zero installs the initial state before the first command.
        let mut timing = line
            .filter(|_| self.profile.is_some())
            .map(|l| profile::Timing::start(self.frame, l.number, idx + 1));
        let changed = self
            .host
            .tick(elapsed, inputs, idx, count, timing.as_mut())
            .await?;
        if let Some(t) = &mut timing {
            t.finish_tick(changed.len());
        }
        if let Some(probe) = &mut self.probe {
            if let Err(e) = probe.draw(
                &self.host,
                timing.as_mut(),
                changed.contains(&self.host.input),
            ) {
                self.output_failed = true;
                return Err(e);
            }
        }
        if let Some(recorder) = &mut self.recorder {
            if let Some(t) = &mut timing {
                t.recording(recorder.count);
            }
            if let Err(error) = recorder
                .tick(&self.host, self.frame, self.options.fps)
                .await
            {
                self.output_failed = true;
                return Err(error);
            }
            if let Some(t) = &mut timing {
                t.recorded(recorder.count);
            }
        }
        if let Some(t) = &mut timing {
            t.restart();
        }
        let state = Snapshot::of(&self.host);
        let captured = self.host.recorded.take();
        if let Some(t) = &mut timing {
            t.events(captured.iter().map(|batch| batch.num_rows()).sum());
        }
        if self.log != Log::Off {
            let events = report::event_rows(&captured)?;
            let diff = state.changes(&self.previous);
            if self.log == Log::Frames
                || !events.is_empty()
                || !changed.is_empty()
                || !diff.variables.is_empty()
                || !diff.selections.is_empty()
            {
                let start = Line {
                    number: 0,
                    text: "start".into(),
                    step: Step::Input(vec![], 1),
                };
                let line = line.unwrap_or(&start);
                let (variables, vars) = diff.describe(true, None, "variable ")?;
                let (selections, sels) = diff.describe(false, None, "selection ")?;
                let mut lines: Vec<_> = events.iter().map(report::event_text).collect();
                lines.extend(vars);
                lines.extend(sels);
                let mut charts = Vec::new();
                for index in changed {
                    let rows = self.host.cells[index]
                        .chart
                        .tables()
                        .first()
                        .map_or(0, |t| t.num_rows());
                    lines.push(format!("chart {}  {rows} rows", index + 1));
                    charts.push(json!({"chart":index+1,"rows":rows}));
                }
                if self.json {
                    println!(
                        "{}",
                        json!({"version":1,"kind":"step","line":line.number,"repeat":repeat,"text":line.text,"frame":idx+1,"frames":count,"time":time,"events":events,"variables":variables,"selections":selections,"charts":charts})
                    );
                } else {
                    report::print(&report::header(line, time, repeat, idx, count), &lines);
                }
            }
        }
        self.previous = state;
        if let Some(pending) = &mut self.reports {
            pending.extend(captured);
        }
        if let (Some(profile), Some(t)) = (&mut self.profile, timing) {
            if let Err(e) = profile.finish_frame(t, elapsed) {
                self.output_failed = true;
                return Err(e);
            }
        }
        self.frame += 1;
        Ok(())
    }

    async fn report(&mut self, line: &Line, repeat: &[(u32, u32)]) -> Result<(), String> {
        let kind = line.text.split_whitespace().nth(1).unwrap_or_default();
        let (mut fields, lines) = match &line.step {
            Step::Show(Report::Charts) => {
                let mut charts = Vec::new();
                let mut lines = Vec::new();
                for (i, cell) in self.host.cells.iter().enumerate() {
                    let (n, input) = (i + 1, i == self.host.input);
                    let [w, h] = cell.app.size();
                    let unit = if cell.unit.is_empty() {
                        self.options.target()
                    } else {
                        &cell.unit
                    };
                    lines.push(format!(
                        "chart {n}  {unit}  {w}x{h}{}",
                        if input { "  input" } else { "" }
                    ));
                    charts.push(json!({"chart":n,"unit":unit,"width":w,"height":h,"input":input}));
                }
                (json!({"charts":charts}), lines)
            }
            Step::Show(Report::Variables(name) | Report::Selections(name)) => {
                let vars = matches!(line.step, Step::Show(Report::Variables(_)));
                let (value, lines) = self.previous.describe(vars, name.as_deref(), "")?;
                (
                    if vars {
                        json!({"variables":value})
                    } else {
                        json!({"selections":value})
                    },
                    lines,
                )
            }
            Step::Show(Report::Events) => {
                let pending = self.reports.as_mut().expect("event report requested");
                let events = report::event_rows(pending)?;
                pending.clear();
                let lines = events.iter().map(report::event_text).collect();
                (json!({"events":events}), lines)
            }
            Step::Show(Report::Rows(n)) => {
                let chart = &self.host.cells[n.map_or(self.host.input, |n| n - 1)].chart;
                report::table(
                    chart.tables().get(..1).unwrap_or_default(),
                    Some(self.render.rows),
                    self.json,
                )?
            }
            Step::Show(Report::Query { limited, .. }) => {
                let graph = self
                    .host
                    .session
                    .graph()
                    .ok_or("this session has no graph")?;
                let plan = self.queries[&line.number]
                    .inspection_plan(graph, &self.previous.variables)
                    .map_err(|e| e.to_string())?;
                let rows = graph
                    .inspect(plan, &self.host.session.clauses())
                    .await
                    .map_err(|e| e.to_string())?;
                report::table(&rows, (!limited).then_some(self.render.rows), self.json)?
            }
            Step::Shot(path) => {
                let path = std::path::Path::new(path);
                let scene = self.host.scene();
                let bytes = render::draw(
                    &scene,
                    render::Format::of(path)?,
                    &self.render,
                    &self.host.renderer,
                )
                .await?;
                std::fs::write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))?;
                (
                    json!({"path":path}),
                    vec![format!("wrote {}", path.display())],
                )
            }
            _ => unreachable!(),
        };
        let time = self.seconds();
        if self.json {
            let request = if matches!(line.step, Step::Shot(_)) {
                "shot"
            } else {
                kind
            };
            let mut value = json!({"version":1,"kind":"report","line":line.number,"text":line.text,"time":time,"request":request,"repeat":repeat});
            value
                .as_object_mut()
                .unwrap()
                .append(fields.as_object_mut().unwrap());
            println!("{value}");
        } else {
            report::print(&report::header(line, time, repeat, 0, 1), &lines);
        }
        Ok(())
    }
}
