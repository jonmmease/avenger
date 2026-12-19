//! Movies filtered by three independent variables. The host translates each edit
//! into the active clauses of an intersecting selection. Each enable checkbox
//! suspends its filter without losing edits. Run with `--svg PATH` for a still.

use std::{
    collections::BTreeMap,
    io::Cursor,
    sync::{Arc, Mutex},
};

use arrow::{
    array::{Array, ArrayRef, AsArray, Float64Array, RecordBatch},
    compute::{cast, concat_batches, filter_record_batch},
    csv::ReaderBuilder,
    datatypes::{DataType, Field, Schema},
    util::display::array_value_to_string,
};
use avenger_chart::prelude::*;
use avenger_chart_app::{ChartApp, ChartUpdates, Reports};
use avenger_chart_eval::{ChartEvaluator, Registry};
use avenger_format_datetime_d3::D3DateTimeFormatProvider;
use avenger_format_number_d3::D3NumberFormatProvider;
use avenger_selection::{Clause as FilterClause, Condition};
use avenger_style::{Cascade, Env, HostInputs, ParseOptions, Sheet, SourceId, StyleTable};
use avenger_svg::SvgRenderer;
use avenger_typst_label::LabelEngine;
use avenger_winit_wgpu::WinitWgpuAvengerApp;

const TITLE: &str = "title";
const IMDB: &str = "imdb_rating";
const ROTTEN_TOMATOES: &str = "rotten_tomatoes_rating";
const GENRE: &str = "genre";
const YEAR: &str = "year";

/// The genres of the movies.
const GENRES: [&str; 6] = [
    "Action",
    "Adventure",
    "Comedy",
    "Drama",
    "Horror",
    "Thriller/Suspense",
];

/// The selection of the widgets.
const FILTER: &str = "filter";

/// The size of the window, and of the SVG that `--svg` writes.
const SIZE: [f32; 2] = [960.0, 640.0];

/// The movies of the six genres, from the data of `movie-search`, which the binary embeds, with
/// their years as floating-point numbers, so that a slider can run over them.
fn movies() -> RecordBatch {
    let schema = Arc::new(Schema::new(vec![
        Field::new(TITLE, DataType::Utf8, false),
        Field::new(IMDB, DataType::Float64, false),
        Field::new(ROTTEN_TOMATOES, DataType::Float64, false),
        Field::new(GENRE, DataType::Utf8, true),
        Field::new(YEAR, DataType::Int64, false),
    ]));
    let csv = Cursor::new(include_str!("../../movie-search/data/movies.csv"));
    let reader = (ReaderBuilder::new(schema.clone()).with_header(true))
        .build(csv)
        .unwrap();
    let batches = reader.collect::<Result<Vec<_>, _>>().unwrap();
    let movies = concat_batches(&schema, &batches).unwrap();
    let genres = movies.column_by_name(GENRE).unwrap().as_string::<i32>();
    let keep = genres
        .iter()
        .map(|genre| Some(genre.is_some_and(|genre| GENRES.contains(&genre))))
        .collect();
    let movies = filter_record_batch(&movies, &keep).unwrap();
    let years = cast(movies.column_by_name(YEAR).unwrap(), &DataType::Float64).unwrap();
    let schema = movies.schema();
    let columns = (schema.fields().iter().zip(movies.columns())).map(|(field, column)| match field
        .name()
        .as_str()
    {
        YEAR => (YEAR.to_string(), years.clone()),
        name => (name.to_string(), column.clone()),
    });
    RecordBatch::try_from_iter(columns).unwrap()
}

/// A domain that fits a summary of the movies' values of `column`: its values.
fn fitted(movies: &RecordBatch, column: &str) -> WidgetDomainBuilder {
    let values = movies.column_by_name(column).unwrap().clone();
    WidgetDomain::summary(WidgetSummaryDomain::new(Value::list(values)))
}

/// The width of the leaf of the genres, in pixels.
const GENRES_WIDTH: f64 = 150.0;

/// The widgets of the plot of the movies, which stand above it: the years and the least IMDB
/// rating.
fn sliders(movies: &RecordBatch) -> [WidgetBuilder; 2] {
    let years = Widget::range_slider(
        RangeSliderWidget::new("years", fitted(movies, YEAR))
            .step(1.0)
            .readout(Labels::builder().format("d")),
    )
    .id("years")
    .orient(Side::Top)
    .title("Years");
    let rating = Widget::slider(
        SliderWidget::new("rating", fitted(movies, IMDB))
            .step(0.1)
            .readout(Labels::builder().format(".1f")),
    )
    .id("rating")
    .orient(Side::Top)
    .title("IMDB rating at least");
    [years, rating]
}

/// The check box list of the genres, the widget of a leaf, which lists the genres by name.
fn genres() -> WidgetBuilder {
    Widget::checkboxes(CheckboxesWidget::new(
        "genres",
        WidgetDomain::explicit(GENRES.to_vec()),
    ))
    .id("genres")
    .width(GENRES_WIDTH)
    .title("Genres")
}

/// The opacity of the movies: opaque inside the selection, and faded outside it.
fn filtered() -> EncodingBuilder {
    let selected = Predicate::selected(FILTER);
    Encoding::direct_value(0.05).conditional([ConditionalValue::direct_value(selected, 0.7)])
}

/// An encoding of `column` through a scale whose axis has `title`.
fn axis(column: &str, title: &str) -> EncodingBuilder {
    Encoding::scaled_field(column).axis(Axis::builder().title(title))
}

/// The tooltip of a movie: its title, its ratings, its genre, and its year.
fn tooltip() -> TooltipBuilder {
    let field = |column: &str, title: &str, format: &str| {
        TooltipField::builder()
            .column(column)
            .title(title)
            .format(format)
    };
    Tooltip::builder()
        .nearest(true)
        .max_radius(12.0)
        .title(TooltipTitle::builder().column(TITLE))
        .fields([
            field(IMDB, "IMDB", ".1f"),
            field(ROTTEN_TOMATOES, "Rotten Tomatoes", "d"),
            TooltipField::builder().column(GENRE).title("Genre"),
            field(YEAR, "Year", "d"),
        ])
}

/// The chart: the movies' ratings, colored by genre, with the sliders that filter them, in a row
/// with the leaf of the genres.
fn chart(movies: &RecordBatch) -> Chart {
    let symbols = CartesianLayer::symbol(
        movies.clone(),
        SymbolMark::builder()
            .x(axis(ROTTEN_TOMATOES, "Rotten Tomatoes rating"))
            .y(axis(IMDB, "IMDB rating"))
            .color(GENRE)
            .opacity(filtered()),
    );
    let plot = Plot::cartesian([symbols])
        .id("movies")
        .tools([ToolBuilder::from(tooltip())])
        .widgets(sliders(movies));
    let enable = |name: &str, title: &str| {
        WidgetNode::new(Widget::checkbox(CheckboxWidget::new(name)).title(title))
    };
    let panel = Concat::new(Direction::Column).children([
        enable("use_years", "Filter years"),
        enable("use_rating", "Filter rating"),
        enable("use_genres", "Filter genres"),
        WidgetNode::new(genres()),
    ]);
    let row = Concat::new(Direction::Row).children([NodeBuilder::from(plot), panel.into()]);
    let years = DataType::Struct(
        ["low", "high"]
            .map(|field| Field::new(field, DataType::Float64, true))
            .into_iter()
            .collect(),
    );
    Chart::builder(row)
        .number_format_syntax("d3")
        .datetime_format_syntax("d3")
        .variables([
            Variable::new(
                "years",
                Value::scalar(arrow::array::new_null_array(&years, 1)),
            ),
            Variable::new(
                "rating",
                Value::scalar(arrow::array::new_null_array(&DataType::Float64, 1)),
            ),
            Variable::new(
                "genres",
                Value::scalar(arrow::array::new_null_array(
                    &DataType::new_list(DataType::Utf8, true),
                    1,
                )),
            ),
            Variable::new("use_years", true),
            Variable::new("use_rating", true),
            Variable::new("use_genres", true),
        ])
        .selections([
            Selection::new(FILTER, SelectionResolution::Intersect).external_owners([
                "year_filter",
                "rating_filter",
                "genre_filter",
            ]),
        ])
        .build()
        .unwrap()
}

fn engine() -> LabelEngine {
    avenger_typst_label::bundled_label_engine()
        .with_number_formatting(Arc::new(D3NumberFormatProvider::new()))
        .with_datetime_formatting(Arc::new(D3DateTimeFormatProvider::new()))
}

/// The cascade of the base stylesheet.
fn cascade() -> Arc<Cascade> {
    let mut no_files = |url: &str, _: Option<&str>| Err(format!("no file `{url}`"));
    let options = ParseOptions {
        allow_import: true,
        ..Default::default()
    };
    let (sheet, diagnostics) = Sheet::load(
        "@import 'std:base.css';",
        None,
        SourceId(1),
        options,
        &mut no_files,
    );
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    Arc::new(Cascade::new(
        &StyleTable::new().with_author(sheet, Env::new()),
    ))
}

/// A condition as text: the ends of a range, a null end unbounded, or the values of a set.
fn describe(condition: &Condition) -> String {
    let values = |array: &arrow::array::ArrayRef| {
        (0..array.len())
            .map(|row| match array.is_null(row) {
                true => "…".to_string(),
                false => array_value_to_string(array, row).unwrap_or_default(),
            })
            .collect::<Vec<_>>()
    };
    match condition {
        Condition::Range { column, ends, .. } => {
            format!("{column} in {}", values(ends).join(".."))
        }
        Condition::Set {
            columns,
            values: sets,
            complement,
            ..
        } => {
            let sets = sets
                .iter()
                .map(|set| values(set).join(", "))
                .collect::<Vec<_>>();
            let within = if *complement { "not in" } else { "in" };
            format!("{} {within} [{}]", columns.join(", "), sets.join("; "))
        }
        condition => format!("{condition:?}"),
    }
}

/// Every report contains only the variables that changed. Recompute the whole
/// selection from our snapshot so disabling one filter leaves the others alone.
fn filters(values: &BTreeMap<String, ArrayRef>) -> Vec<FilterClause> {
    let active = |key: &str| {
        values
            .get(key)
            .filter(|v| !v.is_null(0) && values[&format!("use_{key}")].as_boolean().value(0))
    };
    let range = |column: &str, low: f64, high: Option<f64>| Condition::Range {
        column: column.into(),
        channel: None,
        ends: Arc::new(Float64Array::from(vec![Some(low), high])),
        exclude_start: false,
        exclude_end: false,
        cells: None,
    };
    let mut clauses = Vec::new();
    if let Some(span) = active("years") {
        let year = |name: &str| {
            span.as_struct()
                .column_by_name(name)
                .unwrap()
                .as_primitive::<arrow::datatypes::Float64Type>()
                .value(0)
        };
        clauses.push(FilterClause::new("year_filter").condition(range(
            YEAR,
            year("low"),
            Some(year("high")),
        )));
    }
    if let Some(rating) = active("rating") {
        let minimum = rating
            .as_primitive::<arrow::datatypes::Float64Type>()
            .value(0);
        clauses.push(FilterClause::new("rating_filter").condition(range(IMDB, minimum, None)));
    }
    if let Some(genres) = active("genres") {
        clauses.push(
            FilterClause::new("genre_filter").condition(Condition::values(
                GENRE,
                None,
                genres.as_list::<i32>().value(0),
            )),
        );
    }
    clauses
}

fn movie_app(size: [f32; 2], settled: impl Fn(Vec<String>) + Send + Sync + 'static) -> ChartApp {
    let chart = chart(&movies());
    let values = Mutex::new(
        chart
            .variables()
            .iter()
            .map(|v| {
                (
                    v.name.clone(),
                    chart.value(v.initial.as_ref().unwrap()).clone(),
                )
            })
            .collect::<BTreeMap<_, _>>(),
    );
    let updates = ChartUpdates::new();
    ChartApp::new(chart, cascade(), engine())
        .size(size)
        .updates(&updates)
        .reports(Reports::Every)
        .on_change(move |change| {
            let clauses = {
                let mut values = values.lock().unwrap();
                values.extend(change.variables.iter().cloned());
                filters(&values)
            };
            if change.settled {
                settled(
                    clauses
                        .iter()
                        .map(|clause| describe(&clause.conditions[0]))
                        .collect(),
                );
            }
            updates.set_clauses(FILTER, clauses);
        })
}

/// Writes the chart at `SIZE` as SVG to `path`.
fn write_svg(path: &str) {
    let engine = engine();
    let evaluator =
        ChartEvaluator::new(chart(&movies()), cascade(), engine.clone(), Registry::new());
    let [width, height] = SIZE;
    let scene = (evaluator
        .unwrap()
        .evaluate(&HostInputs::sized(width, height)))
    .unwrap()
    .scene;
    let svg = SvgRenderer::new()
        .render_scene_graph(&scene, &engine)
        .unwrap();
    std::fs::write(path, svg).unwrap();
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let [_, flag, path] = args.as_slice() {
        if flag == "--svg" {
            write_svg(path);
            return;
        }
    }
    let app = movie_app(SIZE, |clauses| {
        if clauses.is_empty() {
            println!("All movies");
        } else {
            println!("{}", clauses.join(" and "));
        }
    });
    let avenger_app = pollster::block_on(app.build()).expect("Failed to create AvengerApp");
    let tokio_runtime = tokio::runtime::Builder::new_multi_thread().build().unwrap();
    let avenger_app =
        (avenger_app.with_runtime(tokio_runtime.handle().clone())).expect("a multi-thread runtime");
    let (mut app, event_loop) =
        WinitWgpuAvengerApp::new_and_event_loop(avenger_app, 2.0, tokio_runtime);
    event_loop
        .run_app(&mut app)
        .expect("Failed to run event loop");
}

#[cfg(test)]
mod tests;
