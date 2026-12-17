//! Offscreen frame accounting. The replay clock never supplies these timestamps.
pub(super) mod draw;
pub(super) mod export;
use super::{Host, Options};
use hdrhistogram::Histogram;
use serde::Serialize;
use serde_json::json;
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn process_cpu() -> Option<u64> {
    use rustix::time::{clock_gettime_dynamic, ClockId, DynamicClockId};
    let ts = clock_gettime_dynamic(DynamicClockId::Known(ClockId::ProcessCPUTime)).ok()?;
    u64::try_from(ts.tv_sec)
        .ok()?
        .checked_mul(1_000_000_000)?
        .checked_add(ts.tv_nsec.try_into().ok()?)
}

#[cfg(windows)]
fn process_cpu() -> Option<u64> {
    use windows_sys::Win32::{
        Foundation::FILETIME,
        System::Threading::{GetCurrentProcess, GetProcessTimes},
    };
    let mut created = FILETIME::default();
    let mut exited = created;
    let mut kernel = created;
    let mut user = created;
    // SAFETY: All four pointers refer to distinct writable FILETIMEs. The
    // pseudo-handle refers to our process and requires no cleanup.
    if unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return None;
    }
    let ticks = |t: FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
    ticks(kernel).checked_add(ticks(user))?.checked_mul(100)
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn process_cpu() -> Option<u64> {
    None
}

fn clock_source() -> &'static str {
    if cfg!(windows) {
        "GetProcessTimes"
    } else if cfg!(any(target_os = "macos", target_os = "linux")) {
        "CLOCK_PROCESS_CPUTIME_ID"
    } else {
        "unavailable"
    }
}

fn ns(d: Duration) -> u64 {
    d.as_nanos().try_into().unwrap_or(u64::MAX)
}

fn ms(n: u64) -> f64 {
    n as f64 / 1e6
}

#[derive(Default)]
struct Cpu {
    count: u64,
    sum: u128,
    wall: u128,
}

impl Cpu {
    fn record(&mut self, cpu: Option<u64>, wall: u64) {
        if let Some(cpu) = cpu {
            self.count += 1;
            self.sum += u128::from(cpu);
            self.wall += u128::from(wall);
        }
    }

    fn summary(&self, frames: u64) -> CpuSummary {
        let total = (self.count > 0).then_some(self.sum as f64 / 1e6);
        CpuSummary {
            source: clock_source(),
            status: if frames == 0 {
                "empty"
            } else if self.count == 0 {
                "unavailable"
            } else if self.count == frames {
                "ok"
            } else {
                "partial"
            },
            count: self.count,
            total_ms: total,
            mean_ms: total.map(|t| t / self.count as f64),
            wall_ratio: (self.wall > 0).then(|| self.sum as f64 / self.wall as f64),
        }
    }
}

#[derive(Serialize)]
struct CpuSummary {
    source: &'static str,
    status: &'static str,
    count: u64,
    total_ms: Option<f64>,
    mean_ms: Option<f64>,
    wall_ratio: Option<f64>,
}

impl CpuSummary {
    fn print(&self, name: &str) {
        eprintln!(
            "{name} process CPU ({}, {}, {} samples)   total {} ms   mean {} ms   CPU/wall {}",
            self.source,
            self.status,
            self.count,
            number(self.total_ms),
            number(self.mean_ms),
            number(self.wall_ratio)
        );
    }
}

const LIMIT: u64 = 3_600_000_000_000;

struct Series {
    hist: Histogram<u64>,
    sum: u128,
    max: u64,
    overflow: u64,
}

impl Default for Series {
    fn default() -> Self {
        Self {
            hist: Histogram::new_with_bounds(1, LIMIT, 3).unwrap(),
            sum: 0,
            max: 0,
            overflow: 0,
        }
    }
}

#[derive(Serialize)]
struct Stats {
    count: u64,
    mean_ms: Option<f64>,
    p50_ms: Option<f64>,
    p90_ms: Option<f64>,
    p95_ms: Option<f64>,
    p99_ms: Option<f64>,
    max_ms: Option<f64>,
    overflow: u64,
}

impl Series {
    fn record(&mut self, n: u64) {
        self.sum += u128::from(n);
        self.max = self.max.max(n);
        self.overflow += u64::from(n > LIMIT);
        // The histogram covers the entire clamped range, including zero.
        self.hist.record(n.min(LIMIT)).unwrap();
    }

    fn stats(&self) -> Stats {
        let count = self.hist.len();
        let percentile = |p: u64| {
            let rank = (u128::from(count) * u128::from(p)).div_ceil(100);
            (count > 0 && rank <= u128::from(count - self.overflow)).then(|| {
                ms(self
                    .hist
                    .value_at_percentile(p as f64)
                    .min(self.max)
                    .min(LIMIT))
            })
        };
        Stats {
            count,
            mean_ms: (count > 0).then(|| self.sum as f64 / count as f64 / 1e6),
            p50_ms: percentile(50),
            p90_ms: percentile(90),
            p95_ms: percentile(95),
            p99_ms: percentile(99),
            max_ms: (count > 0).then(|| ms(self.max)),
            overflow: self.overflow,
        }
    }
}

fn number(value: Option<f64>) -> String {
    value.map_or_else(|| "-".into(), |v| format!("{v:.3}"))
}

fn budget(n: u64, fps: u32, multiple: u64) -> bool {
    u128::from(n) * u128::from(fps) > u128::from(multiple) * 1_000_000_000
}

#[derive(Default)]
struct Budget {
    over: u64,
    double: u64,
}

impl Budget {
    fn record(&mut self, n: u64, fps: u32) {
        self.over += u64::from(budget(n, fps, 1));
        self.double += u64::from(budget(n, fps, 2));
    }

    fn print(&self, name: &str, count: u64) {
        let desc = |n| {
            if count == 0 {
                format!("{n}")
            } else {
                format!("{n} ({:.2}%)", 100. * n as f64 / count as f64)
            }
        };
        eprintln!(
            "{name} over budget {}   over twice budget {}",
            desc(self.over),
            desc(self.double)
        );
    }
}

#[derive(Clone, Copy, Default)]
struct Sample {
    frame: u64,
    line: usize,
    step_frame: u64,
    virtual_ns: i64,
    video_samples: Option<u64>,
    event_rows: usize,
    input: u64,
    update: u64,
    results: u64,
    prepare: u64,
    cpu: Option<u64>,
    recording: Option<u64>,
    reporting: u64,
    input_rows: usize,
    charts_changed: usize,
    draw: Option<draw::Draw>,
}

impl Sample {
    fn wall(&self) -> u64 {
        self.input + self.update + self.results + self.prepare
    }

    fn total(&self) -> u64 {
        self.wall() + self.draw.map_or(0, |d| d.wall)
    }

    fn detail(&self) -> serde_json::Value {
        let mut detail = json!({"frame":self.frame,"line":self.line,"step_frame":self.step_frame,
            "wall_ms":ms(self.wall()),"input_ms":ms(self.input),"update_ms":ms(self.update),
            "results_ms":ms(self.results),"prepare_ms":ms(self.prepare)});
        if let Some(draw) = self.draw {
            detail["render_ms"] = json!(ms(draw.wall));
            detail["update_render_ms"] = json!(ms(self.total()));
        }
        detail
    }
}

pub(super) struct Timing {
    sample: Sample,
    start: Instant,
    input_end: Option<Instant>,
    pub(super) update_end: Option<Instant>,
    results_end: Option<Instant>,
}

impl Timing {
    pub(super) fn start(frame: u64, line: usize, step_frame: u64) -> Self {
        let sample = Sample {
            frame,
            line,
            step_frame,
            cpu: process_cpu(),
            ..Sample::default()
        };
        Self {
            sample,
            start: Instant::now(),
            input_end: None,
            update_end: None,
            results_end: None,
        }
    }

    pub(super) fn input(&mut self, rows: usize) {
        self.sample.input_rows = rows;
        self.input_end = Some(Instant::now());
    }

    pub(super) fn results(&mut self) {
        self.results_end = Some(Instant::now());
    }

    pub(super) fn finish_tick(&mut self, changed: usize) {
        let end = Instant::now();
        let cpu = process_cpu();
        let input = self.input_end.expect("host finished input");
        let results = self.results_end.expect("host finished pass");
        let update = self.update_end.unwrap_or(results);
        let s = &mut self.sample;
        s.cpu = cpu.and_then(|c| c.checked_sub(s.cpu?));
        s.input = ns(input - self.start);
        s.update = ns(update - input);
        s.results = ns(results - update);
        s.prepare = ns(end - results);
        s.charts_changed = changed;
    }

    pub(super) fn restart(&mut self) {
        self.start = Instant::now();
    }
    pub(super) fn events(&mut self, rows: usize) {
        self.sample.event_rows = rows;
    }
    pub(super) fn recording(&mut self, count: u64) {
        self.sample.video_samples = Some(count);
        self.restart();
    }
    pub(super) fn recorded(&mut self, count: u64) {
        self.sample.video_samples = self.sample.video_samples.map(|start| count - start);
        self.sample.recording = Some(ns(self.start.elapsed()));
    }
}

pub(super) struct Profile {
    fps: u32,
    export: Option<export::Export>,
    metrics: BTreeMap<&'static str, Series>,
    cpu: Cpu,
    budget: Budget,
    draw_budget: Budget,
    draw_cpu: Cpu,
    slowest: Vec<Sample>,
}

impl Profile {
    pub(super) fn open(
        options: &Options,
        host: &Host,
        path: Option<&std::path::Path>,
    ) -> Result<Option<Self>, String> {
        if !options.profile && options.profile_out.is_none() && !options.profile_render {
            return Ok(None);
        }
        let export = path
            .map(|path| export::Export::open(options, host, path))
            .transpose()
            .map_err(|e| format!("cannot open profile: {e:#}"))?;
        let mut metrics: BTreeMap<_, _> = [
            "wall",
            "input",
            "update",
            "results",
            "prepare",
            "with_input",
            "with_changes",
            "reporting",
        ]
        .into_iter()
        .map(|k| (k, Series::default()))
        .collect();
        if options.video.record.is_some() {
            metrics.insert("recording", Series::default());
        }
        if options.profile_render {
            for key in ["render", "render_changed", "update_render"] {
                metrics.insert(key, Series::default());
            }
            if options.wgpu {
                for key in ["submit", "wait"] {
                    metrics.insert(key, Series::default());
                }
            }
        }
        Ok(Some(Self {
            draw_budget: Budget::default(),
            draw_cpu: Cpu::default(),
            export,
            fps: options.fps,
            metrics,
            cpu: Cpu::default(),
            budget: Budget::default(),
            slowest: Vec::with_capacity(6),
        }))
    }

    pub(super) fn finish_export(&mut self) -> Result<Option<tempfile::TempPath>, String> {
        self.export
            .take()
            .map(|out| out.finish(self.metrics["wall"].hist.len()))
            .transpose()
            .map_err(|e| format!("cannot finalize profile: {e:#}"))
    }

    pub(super) fn finish_frame(&mut self, timing: Timing, elapsed: Duration) -> Result<(), String> {
        let mut sample = timing.sample;
        sample.reporting = ns(timing.start.elapsed());
        if let Some(export) = &mut self.export {
            sample.virtual_ns = elapsed
                .as_nanos()
                .try_into()
                .map_err(|_| "virtual time exceeds the profile range")?;
            export
                .append(sample)
                .map_err(|e| format!("cannot write profile: {e:#}"))?;
        }
        self.add(sample);
        Ok(())
    }

    fn add(&mut self, s: Sample) {
        let wall = s.wall();
        let mut record = |key: &str, n| self.metrics.get_mut(key).unwrap().record(n);
        record("wall", wall);
        record("input", s.input);
        record("update", s.update);
        record("results", s.results);
        record("prepare", s.prepare);
        record("reporting", s.reporting);
        if let Some(n) = s.recording {
            record("recording", n);
        }
        if s.input_rows > 0 {
            record("with_input", wall);
        }
        if s.charts_changed > 0 {
            record("with_changes", wall);
        }
        if let Some(draw) = s.draw {
            record("render", draw.wall);
            if draw.changed {
                record("render_changed", draw.wall);
            }
            if let Some(submit) = draw.submit() {
                record("submit", submit);
            }
            if let Some(wait) = draw.wait {
                record("wait", wait);
            }
            record("update_render", s.total());
            self.draw_cpu.record(draw.cpu, draw.wall);
            self.draw_budget.record(s.total(), self.fps);
        }
        self.cpu.record(s.cpu, wall);
        self.budget.record(wall, self.fps);
        let index = self
            .slowest
            .partition_point(|other| other.total() >= s.total());
        if index < 5 {
            self.slowest.insert(index, s);
            self.slowest.truncate(5);
        }
    }

    pub(super) fn report(&self, options: &Options, host: &Host, json: bool) {
        let metrics: BTreeMap<_, _> = self
            .metrics
            .iter()
            .map(|(&key, series)| (key, series.stats()))
            .collect();
        let frames = metrics["wall"].count;
        let cpu = self.cpu.summary(frames);
        let fps = self.fps;
        let seconds = frames as f64 / f64::from(fps);
        let budget = 1000. / f64::from(fps);
        let final_size = host.target().app.size();
        let log = format!("{:?}", options.log).to_lowercase();
        let video = options
            .video
            .record
            .as_ref()
            .map(|_| options.video.video_fps);
        let backend = (options.profile_render || video.is_some()).then_some(if options.wgpu {
            "wgpu"
        } else {
            "cpu"
        });
        let percent = |n| (frames > 0).then(|| 100. * n as f64 / frames as f64);
        if json {
            let mut report = json!({
                "version": 1, "kind": "profile", "frames": frames, "fps": fps,
                "duration": seconds, "budget_ms": budget,
                "changed_frames": metrics["with_changes"].count,
                "input_frames": metrics["with_input"].count,
                "over_budget": self.budget.over, "over_double_budget": self.budget.double,
                "over_budget_pct": percent(self.budget.over),
                "over_double_budget_pct": percent(self.budget.double),
                "final_size": final_size, "initial_log": log, "video_fps": video,
                "renderer": backend, "cpu": cpu, "metrics": metrics,
                "profile_out": options.profile_out.as_ref().map(|p|p.to_string_lossy()),
                "slowest": self.slowest.iter().map(Sample::detail).collect::<Vec<_>>()
            });
            if options.profile_render {
                report["render"] = json!({
                    "chart":host.input+1,"scale":options.profile_scale,"policy":"every_frame",
                    "cpu":self.draw_cpu.summary(frames),
                    "over_budget":self.draw_budget.over,"over_double_budget":self.draw_budget.double,
                    "over_budget_pct":percent(self.draw_budget.over),"over_double_budget_pct":percent(self.draw_budget.double)
                });
            }
            println!("{report}");
            return;
        }
        eprintln!("Offscreen profile   {frames} frames   {seconds:.3}s virtual   {fps} fps   {budget:.3} ms budget");
        eprintln!(
            "Final input chart {}x{}   initial log {log}",
            final_size[0], final_size[1]
        );
        if let Some(rate) = video {
            eprintln!("Recording {rate} fps ({})", backend.unwrap());
        }
        if let Some(path) = &options.profile_out {
            eprintln!("Frame data {}", path.display());
        }
        self.budget.print("Update wall", frames);
        if options.profile_render {
            eprintln!(
                "Drawing chart {} every frame ({}, scale {})",
                host.input + 1,
                backend.unwrap(),
                options.profile_scale
            );
            self.draw_budget.print("Update + render", frames);
        }
        eprintln!(
            "{:<17} {:>8} {:>10} {:>10} {:>10} {:>10} {:>10} {:>10}",
            "Time (ms)", "frames", "mean", "p50", "p90", "p95", "p99", "max"
        );
        for key in [
            "wall",
            "input",
            "update",
            "results",
            "prepare",
            "with_input",
            "with_changes",
            "render",
            "render_changed",
            "submit",
            "wait",
            "update_render",
            "reporting",
            "recording",
        ] {
            if key == "reporting" {
                eprintln!("Outside the frame budget");
            }
            let Some(s) = metrics.get(key) else { continue };
            eprintln!(
                "{key:<17} {:>8} {:>10} {:>10} {:>10} {:>10} {:>10} {:>10}",
                s.count,
                number(s.mean_ms),
                number(s.p50_ms),
                number(s.p90_ms),
                number(s.p95_ms),
                number(s.p99_ms),
                number(s.max_ms)
            );
            if s.overflow > 0 {
                eprintln!("  {} over histogram range", s.overflow);
            }
        }
        cpu.print("Update");
        if options.profile_render {
            self.draw_cpu.summary(frames).print("Render");
        }
        if frames > 0 {
            let extra = if options.profile_render {
                "     Render      Total"
            } else {
                ""
            };
            eprintln!("Slowest frames (ms)\n    Frame     Line     Step       Wall      Input     Update    Results    Prepare{extra}");
            for s in &self.slowest {
                eprintln!(
                    "{:>9} {:>8} {:>8} {:>10.3} {:>10.3} {:>10.3} {:>10.3} {:>10.3}{}",
                    s.frame,
                    s.line,
                    s.step_frame,
                    ms(s.wall()),
                    ms(s.input),
                    ms(s.update),
                    ms(s.results),
                    ms(s.prepare),
                    s.draw.map_or_else(String::new, |d| format!(
                        " {:>10.3} {:>10.3}",
                        ms(d.wall),
                        ms(s.total())
                    ))
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_budgets_and_bounded_quantiles() {
        assert!(!budget(10_000_000, 100, 1));
        assert!(budget(10_000_001, 100, 1));
        assert!(!budget(33_333_333, 60, 2));
        assert!(budget(33_333_334, 60, 2));
        assert!(budget(u64::MAX, u32::MAX, 2));
        let mut extreme = Series::default();
        extreme.record(LIMIT + 1);
        assert!(extreme.stats().p50_ms.is_none());
        let mut series = Series::default();
        assert_eq!(series.stats().p99_ms, None);
        for _ in 0..91 {
            series.record(0);
        }
        for _ in 0..8 {
            series.record(1_000_000);
        }
        series.record(LIMIT + 1);
        assert!((series.stats().p99_ms.unwrap() - 1.).abs() < 0.001);
        series.record(LIMIT + 2);
        let stats = series.stats();
        assert_eq!(stats.p90_ms, Some(0.));
        assert!((stats.p95_ms.unwrap() - 1.).abs() < 0.001);
        assert_eq!(stats.p99_ms, None);
        assert_eq!(stats.overflow, 2);
        assert_eq!(stats.max_ms, Some(ms(LIMIT + 2)));
        assert_eq!(series.sum, 8_000_000 + 2 * u128::from(LIMIT) + 3);
    }

    #[test]
    fn a_gpu_wait_counts_once_and_stays_outside_the_update() {
        let draw = draw::Draw {
            wall: 20_000_000,
            wait: Some(15_000_000),
            cpu: None,
            stats: None,
            changed: true,
            dimensions: avenger_common::canvas::CanvasDimensions {
                size: [100., 50.],
                scale: 1.,
            },
        };
        let s = Sample {
            input: 1_000_000,
            draw: Some(draw),
            ..Sample::default()
        };
        assert_eq!(draw.submit(), Some(5_000_000));
        assert_eq!(s.total(), 21_000_000);
        assert!(budget(s.total(), 60, 1));
        assert!(!budget(s.wall(), 60, 1));
    }

    #[test]
    fn cpu_uses_only_paired_samples() {
        let mut cpu = Cpu::default();
        cpu.record(None, 200);
        assert_eq!(cpu.summary(1).total_ms, None);
        cpu.record(Some(0), 0);
        assert_eq!(cpu.summary(2).wall_ratio, None);
        cpu.record(Some(50), 25);
        let s = cpu.summary(3);
        assert_eq!(s.count, 2);
        assert_eq!(s.status, "partial");
        assert_eq!(s.wall_ratio, Some(2.));
    }

    #[test]
    fn phase_boundaries_partition_the_tick() {
        let mut t = Timing::start(1, 3, 1);
        t.start = Instant::now() - Duration::from_millis(10);
        t.input_end = Some(t.start + Duration::from_millis(1));
        t.update_end = Some(t.start + Duration::from_millis(3));
        t.results_end = Some(t.start + Duration::from_millis(6));
        t.sample.cpu = Some(u64::MAX);
        t.finish_tick(2);
        assert_eq!(
            (t.sample.input, t.sample.update, t.sample.results),
            (1_000_000, 2_000_000, 3_000_000)
        );
        assert_eq!(t.sample.cpu, None);
        assert_eq!(t.sample.charts_changed, 2);
    }
}
