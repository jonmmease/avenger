//! The examples of the events, the document of `examples/quarto-events`, on a copy of the
//! project: `avenger check` gives the document no warning, so each of its reads of the events
//! runs incrementally, and each example runs through the live graph of a session of
//! `avenger view`, before any event and after the events of a use of its charts. An app of a
//! chart, as a window holds one, captures the events of each step, and each chart of each run
//! evaluates.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use arrow::array::RecordBatch;
use avenger_app::app::AvengerApp;
use avenger_chart::{
    events::{frame, types, Event},
    Chart,
};
use avenger_chart_app::ChartAppState;
use avenger_cli::view::{Outcome, Section, Session};
use avenger_common::time::Instant;
use avenger_eventstream::window::{
    ElementState, MouseButton, WindowCursorMoved, WindowEvent, WindowMouseInput,
};

const DOCUMENT: &str = "reports/events.av.qmd";

/// A copy of the example project in a temporary directory, by its canonical root.
fn project() -> (tempfile::TempDir, PathBuf) {
    fn walk(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let path = entry.unwrap().path();
            let target = to.join(path.file_name().unwrap());
            match path.is_dir() {
                true => walk(&path, &target),
                false => drop(std::fs::copy(&path, &target).unwrap()),
            }
        }
    }
    let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../examples/quarto-events");
    let directory = tempfile::tempdir().unwrap();
    for part in ["avenger.toml", "data", "reports", "styles"] {
        let (from, to) = (example.join(part), directory.path().join(part));
        match from.is_dir() {
            true => walk(&from, &to),
            false => drop(std::fs::copy(&from, &to).unwrap()),
        }
    }
    let root = directory.path().canonicalize().unwrap();
    (directory, root)
}

/// The charts of the document of a session, by the keys of their sections, which the outcomes
/// of the session's runs keep current.
struct Document {
    session: Session,
    keys: Vec<String>,
    charts: BTreeMap<String, Chart>,
}

impl Document {
    /// The session of the example's document, whose every cell runs and evaluates.
    async fn open(root: &Path) -> Self {
        let path = root.join(DOCUMENT);
        let (session, first) = Session::open(path.to_str().unwrap()).await.unwrap();
        assert!(session.reads_events());
        let Outcome::Column(column) = first else {
            panic!("the document runs as a column");
        };
        let mut document = Self {
            session,
            keys: column.sections.iter().map(|(key, _)| key.clone()).collect(),
            charts: BTreeMap::new(),
        };
        document.take(column.sections);
        assert_eq!(document.charts.len(), document.keys.len());
        document
    }

    /// Keeps the charts of `sections`, each of which ran and evaluates.
    fn take(&mut self, sections: Vec<(String, Section)>) {
        for (key, section) in sections {
            let result = match section {
                Section::Ran(result) => result,
                Section::Rows(_) => panic!("the section {key} has a chart"),
                Section::Failed(errors) => panic!("the section {key} runs: {errors:?}"),
            };
            let chart = result.chart(0, result.chart_columns()[0]).unwrap().clone();
            evaluate(&chart);
            self.charts.insert(key, chart);
        }
    }

    /// The chart of the cell `number` of the document, from 1.
    fn chart(&self, number: usize) -> &Chart {
        &self.charts[&self.keys[number - 1]]
    }

    /// The values of the column `column` of the first table of the chart of the cell `number`,
    /// each as its text, sorted.
    fn column(&self, number: usize, column: &str) -> Vec<String> {
        let table = &self.chart(number).tables()[0];
        let values = table.column_by_name(column).expect("the column");
        let mut texts: Vec<String> = (0..table.num_rows())
            .map(|row| arrow::util::display::array_value_to_string(values, row).unwrap())
            .collect();
        texts.sort();
        texts
    }

    /// Pushes `frames` to the session, one after the other, as a window does, and keeps the
    /// charts of the sections that each run changed.
    async fn push(&mut self, frames: Vec<RecordBatch>) {
        for frame in frames {
            match self.session.pushed(vec![frame]).await {
                None => {}
                Some(Outcome::Sections(sections)) => self.take(sections),
                Some(Outcome::Column(column)) => self.take(column.sections),
                Some(Outcome::Failed(errors)) => panic!("the frame runs: {errors:?}"),
                Some(_) => panic!("a frame gives the sections of the column"),
            }
        }
    }
}

/// Evaluates `chart` at the size of a window.
fn evaluate(chart: &Chart) {
    let engine = avenger_sql_project::charts::label_engine();
    let cascade = avenger_style::chart_cascade("#ffffff", false, []);
    let registry = avenger_chart_eval::Registry::new();
    let mut evaluator =
        avenger_chart_eval::ChartEvaluator::new(chart.clone(), cascade, engine, registry).unwrap();
    evaluator
        .evaluate(&avenger_style::HostInputs::sized(640.0, 400.0))
        .unwrap();
}

/// An app of a chart that captures its events, as a window holds one.
struct Pointer {
    app: AvengerApp<ChartAppState>,
}

impl Pointer {
    async fn on(chart: &Chart) -> Self {
        let updates = avenger_chart_app::ChartUpdates::new();
        let engine = avenger_sql_project::charts::label_engine();
        let cascade = avenger_style::chart_cascade("#ffffff", false, []);
        let app = avenger_chart_app::ChartApp::new(chart.clone(), cascade, engine)
            .size([640.0, 400.0])
            .updates(&updates)
            .build()
            .await
            .unwrap();
        let mut app = app.with_runtime(tokio::runtime::Handle::current()).unwrap();
        updates.capture_events(true);
        app.refresh().await;
        Self { app }
    }

    /// Moves the pointer to `position`, and gives the rows of the move.
    async fn to(&mut self, position: [f32; 2]) -> Vec<Event> {
        let moved = WindowEvent::CursorMoved(WindowCursorMoved { position });
        self.app.update(&moved, Instant::now()).await;
        self.app.state_mut().take_events()
    }

    /// Presses or releases the left button, and gives the rows of the input.
    async fn button(&mut self, state: ElementState) -> Vec<Event> {
        let button = MouseButton::Left;
        let input = WindowEvent::MouseInput(WindowMouseInput { state, button });
        self.app.update(&input, Instant::now()).await;
        self.app.state_mut().take_events()
    }

    /// Moves the pointer over the first plot, on a grid of 4 pixels, until the row of its move
    /// is on an instance of the mark `mark` whose first key is `key`. Returns the position.
    async fn find(&mut self, mark: &str, key: &str) -> [f32; 2] {
        let [left, top, width, height] = self.app.state().plots()[0].rect;
        for row in 0..(height as usize / 4) {
            for step in 0..(width as usize / 4) {
                let position = [left + 2.0 + 4.0 * step as f32, top + 2.0 + 4.0 * row as f32];
                let rows = self.to(position).await;
                let on = rows.last().is_some_and(|event| {
                    event.mark.as_deref() == Some(mark)
                        && event.key_texts.first().cloned().flatten().as_deref() == Some(key)
                });
                if on {
                    return position;
                }
            }
        }
        panic!("the pointer finds the instance {key} of the mark {mark}");
    }

    /// The frames of a click on the instance of `mark` whose first key is `key`: the move that
    /// reaches it, and the press, the release, and the click.
    async fn click(&mut self, mark: &str, key: &str) -> Vec<RecordBatch> {
        let position = self.find(mark, key).await;
        let moved = self.to(position).await;
        let mut rows = self.button(ElementState::Pressed).await;
        rows.extend(self.button(ElementState::Released).await);
        let kinds: Vec<&str> = rows.iter().map(|row| row.ty.as_str()).collect();
        assert_eq!(kinds, [types::MOUSE_DOWN, types::MOUSE_UP, types::CLICK]);
        vec![frame(&moved), frame(&rows)]
    }
}

/// The frames of a click on the instance `key` of the mark `mark` of `chart`.
async fn click_on(chart: &Chart, mark: &str, key: &str) -> Vec<RecordBatch> {
    Pointer::on(chart).await.click(mark, key).await
}

#[test]
fn the_document_has_no_warning() {
    let (_directory, root) = project();
    let output = Command::new(env!("CARGO_BIN_EXE_avenger"))
        .arg("check")
        .current_dir(&root)
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "{text}");
    assert_eq!(text, "");
}

/// The drill-down: a click on a bar shows the places under it, with a crumb of each level on
/// the way, a click on the bar of a city stays at its level, and a click on a crumb, a text
/// mark, goes back to its level.
#[tokio::test(flavor = "multi_thread")]
async fn the_drill_down_follows_the_clicks_on_its_bars_and_on_its_crumbs() {
    let (_directory, root) = project();
    let mut document = Document::open(&root).await;
    let continents = ["Africa", "Americas", "Asia", "Europe"];
    assert_eq!(document.column(1, "label"), ["All"]);
    assert_eq!(document.column(2, "label"), continents);

    let frames = click_on(document.chart(2), "bars", "Europe").await;
    document.push(frames).await;
    assert_eq!(document.column(1, "label"), ["All", "Europe"]);
    assert_eq!(document.column(2, "label"), ["France", "Germany", "Spain"]);

    let frames = click_on(document.chart(2), "bars", "Europe/France").await;
    document.push(frames).await;
    assert_eq!(document.column(1, "label"), ["All", "Europe", "France"]);
    assert_eq!(document.column(2, "label"), ["Lyon", "Marseille", "Paris"]);

    // The bar of a city leads to the level of the city, so the click stays.
    let frames = click_on(document.chart(2), "bars", "Europe/France").await;
    document.push(frames).await;
    assert_eq!(document.column(1, "label"), ["All", "Europe", "France"]);
    assert_eq!(document.column(2, "label"), ["Lyon", "Marseille", "Paris"]);

    // A click on the crumb of Europe, then on the crumb of the root.
    let frames = click_on(document.chart(1), "crumbs", "Europe").await;
    document.push(frames).await;
    assert_eq!(document.column(1, "label"), ["All", "Europe"]);
    assert_eq!(document.column(2, "label"), ["France", "Germany", "Spain"]);
    let frames = click_on(document.chart(1), "crumbs", "").await;
    document.push(frames).await;
    assert_eq!(document.column(1, "label"), ["All"]);
    assert_eq!(document.column(2, "label"), continents);
}

/// The rows of a clicked bar: the second chart has no point before a click, and the penguins
/// of the species of the latest click after it.
#[tokio::test(flavor = "multi_thread")]
async fn the_points_are_the_penguins_of_the_clicked_bar() {
    let (_directory, root) = project();
    let mut document = Document::open(&root).await;
    assert_eq!(document.chart(4).tables()[0].num_rows(), 0);
    for (species, penguins) in [("Gentoo", 124), ("Chinstrap", 68)] {
        let frames = click_on(document.chart(3), "species_bars", species).await;
        document.push(frames).await;
        assert_eq!(document.chart(4).tables()[0].num_rows(), penguins);
    }
}

/// The extent of a drag: the bars count every penguin before a drag, and the penguins whose
/// body mass is in the extent of the drag during it and after it.
#[tokio::test(flavor = "multi_thread")]
async fn the_bars_count_the_penguins_in_the_extent_of_a_drag() {
    let (_directory, root) = project();
    let mut document = Document::open(&root).await;
    let counts = |document: &Document| -> i64 {
        let counts = document.column(6, "count(*)");
        counts
            .iter()
            .map(|count| count.parse::<i64>().unwrap())
            .sum()
    };
    assert_eq!(counts(&document), 344);

    let mut pointer = Pointer::on(document.chart(5)).await;
    let [left, top, width, height] = pointer.app.state().plots()[0].rect;
    let at = |share: f32| [left + share * width, top + 0.5 * height];
    let mut frames = vec![frame(&pointer.to(at(0.5)).await)];
    frames.push(frame(&pointer.button(ElementState::Pressed).await));
    frames.push(frame(&pointer.to(at(0.6)).await));
    document.push(frames).await;
    // The drag is in progress, and the bars follow it.
    let narrow = counts(&document);
    assert!(0 < narrow && narrow < 344, "{narrow}");

    let mut frames = vec![frame(&pointer.to(at(0.8)).await)];
    frames.push(frame(&pointer.button(ElementState::Released).await));
    document.push(frames).await;
    let wide = counts(&document);
    assert!(narrow < wide && wide < 344, "{narrow} {wide}");

    // A move after the release is of no drag.
    let frames = vec![frame(&pointer.to(at(0.2)).await)];
    document.push(frames).await;
    assert_eq!(counts(&document), wide);
}
