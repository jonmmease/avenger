//! The examples of the events, the document of `examples/quarto-events`, on a copy of the
//! project: `avenger check` gives the document no warning, so each of its reads of the events
//! runs incrementally, and each example runs through the live graph of a session of
//! `avenger view`, before any event and after the events of a use of its charts. An app of a
//! chart, as a window holds one, captures the events of each step, and each chart of each run
//! evaluates.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use arrow::array::{AsArray, Float64Array, RecordBatch};
use arrow::datatypes::{DataType, Float64Type};
use avenger_app::app::AvengerApp;
use avenger_chart::{
    events::{frame, types, Event},
    Chart,
};
use avenger_chart_app::ChartAppState;
use avenger_cli::view::{Outcome, Section, Session};
use avenger_common::time::Instant;
use avenger_eventstream::window::{
    ElementState, Key, MouseButton, NamedKey, WindowCursorMoved, WindowEvent, WindowKeyboardInput,
    WindowMouseInput,
};
use avenger_query_graph::chart_graph::NextTick;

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
    /// The time of the latest tick, on the clock of the ticks of the document.
    clock: std::time::Duration,
}

/// About the time of a frame, in milliseconds: the time from a tick to the next one at which
/// no period of the document ends.
const FRAME: u64 = 16;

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
            clock: std::time::Duration::ZERO,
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

    /// The numbers of the columns `columns` of the table `table` of the chart of the cell
    /// `number`, each row rounded to whole numbers, sorted.
    fn numbers(&self, number: usize, table: usize, columns: &[&str]) -> Vec<Vec<i64>> {
        let table = &self.chart(number).tables()[table];
        let columns: Vec<Float64Array> = (columns.iter())
            .map(|column| {
                let values = table.column_by_name(column).expect("the column");
                let values = arrow::compute::cast(values, &DataType::Float64).unwrap();
                values.as_primitive::<Float64Type>().clone()
            })
            .collect();
        let mut rows: Vec<Vec<i64>> = (0..table.num_rows())
            .map(|row| (columns.iter().map(|c| c.value(row).round() as i64)).collect())
            .collect();
        rows.sort();
        rows
    }

    /// Pushes `frames` to the session, one after the other, as a window does, and keeps the
    /// charts of the sections that each run changed.
    async fn push(&mut self, frames: Vec<RecordBatch>) {
        for frame in frames {
            let outcome = self.session.pushed(vec![frame]).await;
            self.keep(outcome);
        }
    }

    /// A tick of the schedules `after` milliseconds after the tick before it, on the clock of
    /// the ticks of the document, as a window gives it, and keeps the charts of the sections
    /// that the run changed. Each tick is a frame, so the statements of each frame run, and a
    /// statement of a period runs when its period ended.
    async fn tick(&mut self, after: u64) {
        self.clock += std::time::Duration::from_millis(after);
        let outcome = self.session.ticked(Vec::new(), Some(self.clock)).await;
        self.keep(outcome);
    }

    /// Keeps the charts of the sections of `outcome`, the outcome of a run after a frame or a
    /// tick.
    fn keep(&mut self, outcome: Option<Outcome>) {
        match outcome {
            None => {}
            Some(Outcome::Sections(sections)) => self.take(sections),
            Some(Outcome::Column(column)) => self.take(column.sections),
            Some(Outcome::Failed(errors)) => panic!("the run fails: {errors:?}"),
            Some(_) => panic!("a run gives the sections of the column"),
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

    /// Presses the key `key`, and gives the rows of the input.
    async fn key(&mut self, key: NamedKey) -> Vec<Event> {
        let input = WindowEvent::KeyboardInput(WindowKeyboardInput {
            key: Key::Named(key),
            state: ElementState::Pressed,
            text: None,
        });
        self.app.update(&input, Instant::now()).await;
        self.app.state_mut().take_events()
    }

    /// The place in the first plot of the position (`x`, `y`) of an image of 800 by 600.
    fn image(&self, x: f32, y: f32) -> [f32; 2] {
        let [left, top, width, height] = self.app.state().plots()[0].rect;
        [left + x / 800.0 * width, top + (1.0 - y / 600.0) * height]
    }

    /// The frames of a press on the mark `mark` at `from` and of a move to `to`: a drag in
    /// progress.
    async fn pull(&mut self, mark: &str, from: [f32; 2], to: [f32; 2]) -> Vec<RecordBatch> {
        let moved = self.to(from).await;
        let pressed = self.button(ElementState::Pressed).await;
        assert_eq!(pressed[0].mark.as_deref(), Some(mark));
        vec![frame(&moved), frame(&pressed), frame(&self.to(to).await)]
    }

    /// The frames of a drag from `from`, on the mark `mark`, to `to`.
    async fn drag(&mut self, mark: &str, from: [f32; 2], to: [f32; 2]) -> Vec<RecordBatch> {
        let mut frames = self.pull(mark, from, to).await;
        frames.push(frame(&self.button(ElementState::Released).await));
        frames
    }

    /// The frames of a press and a release at `position`, whose last row is of the type
    /// `kind`, on the mark `mark`.
    async fn tap(&mut self, mark: &str, position: [f32; 2], kind: &str) -> Vec<RecordBatch> {
        let moved = self.to(position).await;
        let mut rows = self.button(ElementState::Pressed).await;
        rows.extend(self.button(ElementState::Released).await);
        let last = rows.last().unwrap();
        assert_eq!((last.ty.as_str(), last.mark.as_deref()), (kind, Some(mark)));
        vec![frame(&moved), frame(&rows)]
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

/// The annotation of an image: a drag on the image draws a rectangle, a click in a rectangle
/// selects it and shows its handles, a drag of its body moves it, a drag of a handle resizes
/// it, and the Delete key removes it.
#[tokio::test(flavor = "multi_thread")]
async fn the_rectangles_follow_the_drags_the_clicks_and_the_delete_key() {
    let (_directory, root) = project();
    let mut document = Document::open(&root).await;
    let boxes = |document: &Document| document.numbers(7, 1, &["x0", "y0", "x1", "y1"]);
    let handles = |document: &Document| document.chart(7).tables()[2].num_rows();
    assert!(boxes(&document).is_empty());

    // A drag on the image draws a rectangle, which follows the pointer and is not selected.
    let mut pointer = Pointer::on(document.chart(7)).await;
    let (from, to) = (pointer.image(100.0, 100.0), pointer.image(200.0, 150.0));
    let frames = pointer.pull("photo", from, to).await;
    document.push(frames).await;
    assert_eq!(boxes(&document), [[100, 100, 200, 150]]);
    let mut frames = vec![frame(&pointer.to(pointer.image(300.0, 300.0)).await)];
    frames.push(frame(&pointer.button(ElementState::Released).await));
    document.push(frames).await;
    assert_eq!(boxes(&document), [[100, 100, 300, 300]]);
    assert_eq!(handles(&document), 0);

    // A second one, drawn from its top right corner, has its corners in order.
    let (from, to) = (pointer.image(700.0, 500.0), pointer.image(500.0, 400.0));
    let frames = pointer.drag("photo", from, to).await;
    document.push(frames).await;
    let drawn = [[100, 100, 300, 300], [500, 400, 700, 500]];
    assert_eq!(boxes(&document), drawn);

    // A click inside the first one, whose fill is faint, selects it.
    let mut pointer = Pointer::on(document.chart(7)).await;
    let inside = pointer.image(200.0, 200.0);
    let frames = pointer.tap("boxes", inside, types::CLICK).await;
    document.push(frames).await;
    assert_eq!(boxes(&document), drawn);
    assert_eq!(handles(&document), 4);

    // A drag of its body moves it by the way of the pointer. Its keys are its corners at the
    // press, which are floating-point numbers.
    let mut pointer = Pointer::on(document.chart(7)).await;
    let (from, to) = (pointer.image(200.0, 200.0), pointer.image(250.0, 220.0));
    let frames = pointer.drag("boxes", from, to).await;
    document.push(frames).await;
    assert_eq!(
        boxes(&document),
        [[150, 120, 350, 320], [500, 400, 700, 500]]
    );
    assert_eq!(handles(&document), 4);

    // A drag of the handle of its top right corner resizes it.
    let mut pointer = Pointer::on(document.chart(7)).await;
    let (from, to) = (pointer.image(350.0, 320.0), pointer.image(400.0, 400.0));
    let frames = pointer.drag("handles", from, to).await;
    document.push(frames).await;
    assert_eq!(
        boxes(&document),
        [[150, 120, 400, 400], [500, 400, 700, 500]]
    );
    assert_eq!(handles(&document), 4);

    // The Delete key removes the selected one, and the other stays.
    let frames = vec![frame(&pointer.key(NamedKey::Delete).await)];
    document.push(frames).await;
    assert_eq!(boxes(&document), [[500, 400, 700, 500]]);
    assert_eq!(handles(&document), 0);

    // A press on the image selects none, so the key then removes none.
    let mut pointer = Pointer::on(document.chart(7)).await;
    let inside = pointer.image(600.0, 450.0);
    let mut frames = pointer.tap("boxes", inside, types::CLICK).await;
    let beside = pointer.image(100.0, 500.0);
    frames.extend(pointer.tap("photo", beside, types::CLICK).await);
    frames.push(frame(&pointer.key(NamedKey::Delete).await));
    document.push(frames).await;
    assert_eq!(boxes(&document), [[500, 400, 700, 500]]);
    assert_eq!(handles(&document), 0);
}

/// The pen: each click adds a corner to the outline of a shape, a double click closes the
/// shape, whose outline goes back to its first corner, and the next click starts a shape.
#[tokio::test(flavor = "multi_thread")]
async fn the_clicks_of_the_pen_are_the_corners_of_its_shapes() {
    let (_directory, root) = project();
    let mut document = Document::open(&root).await;
    let corners = |document: &Document| document.chart(8).tables()[1].num_rows();
    assert_eq!(corners(&document), 0);

    let mut pointer = Pointer::on(document.chart(8)).await;
    for (count, [x, y]) in [[100.0, 100.0], [400.0, 100.0], [400.0, 300.0]]
        .into_iter()
        .enumerate()
    {
        let position = pointer.image(x, y);
        let frames = pointer.tap("sheet", position, types::CLICK).await;
        document.push(frames).await;
        assert_eq!(corners(&document), count + 1);
    }

    // The second click at one place is a double click, which closes the shape: its outline
    // has its three corners and its first corner again.
    let position = pointer.image(400.0, 300.0);
    let frames = pointer.tap("sheet", position, types::DOUBLE_CLICK).await;
    document.push(frames).await;
    assert_eq!(corners(&document), 4);

    // The next click starts a shape.
    let position = pointer.image(600.0, 500.0);
    let frames = pointer.tap("sheet", position, types::CLICK).await;
    document.push(frames).await;
    assert_eq!(corners(&document), 5);
}

/// The game of pairs: a click turns a card, two cards of one symbol stay face up, and two
/// others turn back at the tick of the clock after a second.
#[tokio::test(flavor = "multi_thread")]
async fn the_game_of_pairs_keeps_a_pair_and_turns_two_other_cards_back() {
    let (_directory, root) = project();
    let mut document = Document::open(&root).await;
    // The symbols of the cards that are face up, sorted, and the number of the found cards.
    let faces = |document: &Document| -> Vec<String> {
        let table = &document.chart(9).tables()[1];
        let values = table.column_by_name("symbol").expect("the column");
        let mut texts: Vec<String> = (0..table.num_rows())
            .map(|row| arrow::util::display::array_value_to_string(values, row).unwrap())
            .collect();
        texts.sort();
        texts
    };
    let found = |document: &Document| -> usize {
        let shades = document.column(9, "shade");
        shades.iter().filter(|shade| *shade == "gold").count()
    };
    assert_eq!(document.chart(9).tables()[0].num_rows(), 16);
    assert_eq!((faces(&document), found(&document)), (vec![], 0));
    assert_eq!(document.column(10, "label"), ["0 turns"]);

    // The cards 0 and 9 show one symbol: the pair stays face up.
    for (card, up) in [("0", vec!["A"]), ("9", vec!["A", "A"])] {
        let frames = click_on(document.chart(9), "cards", card).await;
        document.push(frames).await;
        assert_eq!(faces(&document), up);
    }
    assert_eq!(found(&document), 2);
    assert_eq!(document.column(10, "label"), ["1 turns"]);

    // A click on a found card is no click of a turn.
    let frames = click_on(document.chart(9), "cards", "0").await;
    document.push(frames).await;
    assert_eq!(faces(&document), ["A", "A"]);

    // The cards 1 and 2 show two symbols: they are face up, and a tick within the second
    // leaves them so.
    for (card, up) in [("1", vec!["A", "A", "B"]), ("2", vec!["A", "A", "B", "C"])] {
        let frames = click_on(document.chart(9), "cards", card).await;
        document.push(frames).await;
        assert_eq!(faces(&document), up);
    }
    // The period of the clock starts at the first tick with a time, and ends at the second.
    document.tick(100).await;
    document.tick(100).await;
    assert_eq!(faces(&document), ["A", "A", "B", "C"]);
    // After the second, a tick of the clock turns them back, and the pair stays.
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    document.tick(100).await;
    assert_eq!(
        (faces(&document), found(&document)),
        (vec!["A".to_string(); 2], 2)
    );
    assert_eq!(document.column(10, "label"), ["2 turns"]);
}

/// The numbers of the column `column` of the first table of `chart` that has it.
fn values(chart: &Chart, column: &str) -> Vec<f64> {
    let table = (chart.tables().iter())
        .find(|table| table.column_by_name(column).is_some())
        .unwrap_or_else(|| panic!("a table of the chart has the column {column}"));
    let values = arrow::compute::cast(table.column_by_name(column).unwrap(), &DataType::Float64);
    values
        .unwrap()
        .as_primitive::<Float64Type>()
        .values()
        .to_vec()
}

/// The texts of the column `label` of the first table of `chart` that has it.
fn labels(chart: &Chart) -> Vec<String> {
    let table = (chart.tables().iter())
        .find(|table| table.column_by_name("label").is_some())
        .expect("a table of the chart has the column label");
    let labels = table.column_by_name("label").unwrap();
    (0..table.num_rows())
        .map(|row| arrow::util::display::array_value_to_string(labels, row).unwrap())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_game_of_a_bird_runs_from_a_click_to_a_crash_and_back_to_the_start() {
    use std::time::Duration;
    let (_directory, root) = project();
    let mut document = Document::open(&root).await;
    let frame = FRAME;
    let words = |document: &Document| labels(document.chart(11));
    // The bottom of the bird, which is 2.7 under its height: 47.3 at the start.
    let foot = |document: &Document| values(document.chart(11), "foot")[0];
    let waits = |document: &Document| (foot(document) - 47.3).abs() < 1e-9;
    let edges = |document: &Document| values(document.chart(11), "edge");
    // A click on the sky, away from the bird, the pipes, and the words.
    async fn click(document: &mut Document) {
        let mut pointer = Pointer::on(document.chart(11)).await;
        let position = pointer.image(100.0, 500.0);
        let frames = pointer.tap("sky", position, types::CLICK).await;
        document.push(frames).await;
    }

    // The start: the bird waits in the middle, and the frames and the chances change nothing.
    assert_eq!(words(&document), ["Click to start"]);
    document.tick(frame).await;
    document.tick(1500).await;
    document.tick(frame).await;
    assert_eq!(words(&document), ["Click to start"]);
    assert!(waits(&document) && edges(&document).is_empty());

    // A click starts the game: the number of the pipes shows, and the frames move the bird up.
    click(&mut document).await;
    let started = tokio::time::Instant::now();
    assert_eq!(words(&document), ["0"]);
    tokio::time::sleep_until(started + Duration::from_millis(200)).await;
    document.tick(frame).await;
    let risen = foot(&document);
    assert!(risen > 49.3 && risen < 61.3, "{risen}");

    // A new chance is a pipe at the right edge, which the frames move left.
    document.tick(1500).await;
    document.tick(frame).await;
    let made = edges(&document);
    assert!(
        made.len() == 1 && made[0] > 90.0 && made[0] <= 100.0,
        "{made:?}"
    );
    // A press of the space bar flaps, as a click does, and throws the bird up: without it, the
    // bird is under the sky 1.5 seconds after the start.
    tokio::time::sleep_until(started + Duration::from_millis(600)).await;
    let mut pointer = Pointer::on(document.chart(11)).await;
    let frames = vec![crate::frame(&pointer.key(NamedKey::Space).await)];
    document.push(frames).await;
    tokio::time::sleep_until(started + Duration::from_millis(1600)).await;
    document.tick(frame).await;
    let flapped = foot(&document);
    assert!(flapped > 0.0, "{flapped}");
    assert!(edges(&document)[0] < made[0]);
    assert_eq!(words(&document), ["0"]);

    // The bird falls to the bottom of the sky. The frame of the collision writes the row of the crash,
    // and the game is over in that tick: its clock stops, so the bird and the pipe stay.
    tokio::time::sleep_until(started + Duration::from_millis(2800)).await;
    document.tick(frame).await;
    assert_eq!(words(&document), ["0", "Game over"]);
    let (fallen, stopped) = (foot(&document), edges(&document));
    assert!(fallen < 0.0, "{fallen}");
    tokio::time::sleep(Duration::from_millis(50)).await;
    document.tick(frame).await;
    document.tick(1500).await;
    document.tick(frame).await;
    assert_eq!(words(&document), ["0", "Game over"]);
    assert!(foot(&document) == fallen && edges(&document) == stopped);

    // One more click returns to the start, and the next starts a game without the old pipes.
    click(&mut document).await;
    assert_eq!(words(&document), ["Click to start"]);
    assert!(waits(&document) && edges(&document).is_empty());
    click(&mut document).await;
    document.tick(frame).await;
    assert_eq!(words(&document), ["0"]);
    assert!(foot(&document) > 47.2 && edges(&document).is_empty());
}

/// The graph of the page of the document, which the engine of Quarto writes to a file, plays
/// the game of a bird as the session of a window does: the frames of a click start it, the
/// ticks of its periods move the bird and make a pipe, and the row of the crash ends it.
#[tokio::test(flavor = "multi_thread")]
async fn the_graph_of_the_page_of_the_document_plays_the_game_of_a_bird() {
    use avenger_query_graph::chart_graph::ChartGraph;
    use std::io::Write;
    use std::process::Stdio;
    use std::time::Duration;
    let (_directory, root) = project();
    let document = root.join(DOCUMENT);
    let request = serde_json::json!({
        "protocol": 2,
        "document": document,
        "text": std::fs::read_to_string(&document).unwrap(),
        "image": {"format": "svg", "scale": 1.0},
        "colorSchemes": ["light"],
        "error": false,
        "interactive": true,
        "projectDir": root,
    });
    let mut child = Command::new(env!("CARGO_BIN_EXE_avenger"))
        .arg("quarto2-engine")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(request.to_string().as_bytes()).unwrap();
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    let response: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(output.status.success(), "{response}");
    assert_eq!(response.get("warnings"), None);
    // The cell of the game is an element of the graph of the document.
    let html = response["cells"][10]["outputs"][0]["data"]["text/html"]
        .as_str()
        .expect("an element of the page");
    let name = html
        .split("graph=\"")
        .nth(1)
        .expect("an element of a graph");
    let name = name.split('"').next().unwrap();
    let bytes = std::fs::read(root.join("_avenger/graphs").join(name)).unwrap();
    let session = avenger_sql::bake::baked_session().unwrap();
    let graph = ChartGraph::decode(&bytes, &session.state()).unwrap();
    assert!(graph.reads_events());
    assert_eq!(graph.next_tick(), Some(NextTick::Frame));

    // The chart of the bird of a run of the graph: the chart with the column `foot`, the bottom
    // of the bird.
    let (clauses, variables) = (BTreeMap::new(), BTreeMap::new());
    let bird = || async {
        let ran = graph.run(&clauses, &variables, None).await.unwrap();
        let charts = ran.iter().map(|batches| {
            let bytes = batches[0].column(0).as_binary_view().value(0).to_vec();
            Chart::from_bytes(bytes).unwrap()
        });
        let found = charts.into_iter().find(|chart| {
            let mut tables = chart.tables().iter();
            tables.any(|table| table.column_by_name("foot").is_some())
        });
        found.expect("the chart of the bird")
    };
    // A tick at the time `at`, in milliseconds on the clock of the ticks: each is a frame, and
    // the chance of a pipe, of a period of 1500 milliseconds, runs when its period ended.
    let tick = |at: u64| {
        let (graph, clauses, variables) = (&graph, &clauses, &variables);
        async move {
            let at = Duration::from_millis(at);
            graph.tick(at, clauses, variables).await.unwrap()
        }
    };
    let start = bird().await;
    assert_eq!(labels(&start), ["Click to start"]);
    assert!(!tick(16).await);

    let mut pointer = Pointer::on(&start).await;
    let position = pointer.image(100.0, 500.0);
    for frame in pointer.tap("sky", position, types::CLICK).await {
        graph.push(frame).await.unwrap();
    }
    let started = tokio::time::Instant::now();
    assert_eq!(labels(&bird().await), ["0"]);
    tokio::time::sleep_until(started + Duration::from_millis(200)).await;
    assert!(tick(32).await);
    assert!(values(&bird().await, "foot")[0] > 49.3);
    assert!(tick(1532).await);
    assert!(tick(1548).await);
    assert_eq!(values(&bird().await, "edge").len(), 1);

    // The bird falls to the bottom of the sky, and the tick of the collision ends the game.
    tokio::time::sleep_until(started + Duration::from_millis(1700)).await;
    assert!(tick(1564).await);
    let over = bird().await;
    assert_eq!(labels(&over), ["0", "Game over"]);
    assert!(values(&over, "foot")[0] < 0.0);
    assert_eq!(graph.fallbacks(), Vec::<String>::new());
}
