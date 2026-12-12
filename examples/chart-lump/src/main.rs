//! The top genres of movies, lumped by `lump` in a query of avenger-sql, and shown by a chart app.
//!
//! The example reads the movies of `movie-search` into a DataFusion session and lumps their genres to the 5
//! with the most movies, with the rest in the Other group, and the movies without a genre in the
//! NULL category of their own, which `null_category` keeps by default:
//!
//! ```sql
//! IMPORT MODULE cinema.movies; FROM movies |> EXTEND lump(genre, n => 5) OVER () AS lumped
//! ```
//!
//! The bars on the left count the movies of each lumped genre, with the kept genres by their
//! counts, then the Other bar, black with stripes, labeled with its number of genres, and the
//! NULL bar last, dark gray with dots, labeled "No genre". The plot on the right shows each
//! movie's IMDB rating against its Rotten Tomatoes rating, colored by its lumped genre, with a
//! legend that ends with Other and the NULL category and a tooltip of the movie.
//!
//! A click on a bar selects its genre, a click on the NULL bar selects the movies without a genre,
//! and a click on the Other bar selects every genre outside the kept ones and NULL. A Shift+click
//! adds a bar to the selection or removes it. The selection names the
//! source column `genre`, not the lumps, so the movies of the scatter plot test their own genres,
//! and a query could filter its rows by the selection before it lumps them again. Both plots gray
//! the bars and the movies outside the selection.

use std::{io::Cursor, sync::Arc};

use arrow::{
    array::RecordBatch,
    compute::concat_batches,
    csv::ReaderBuilder,
    datatypes::{DataType, Field, Schema},
};
use avenger_chart::prelude::*;
use avenger_chart_app::{ChartApp, ChartChange, Reports};
use avenger_format_datetime_d3::D3DateTimeFormatProvider;
use avenger_format_number_d3::D3NumberFormatProvider;
use avenger_style::{Cascade, Env, ParseOptions, Sheet, SourceId, StyleTable};
use avenger_typst_label::LabelEngine;
use avenger_winit_wgpu::WinitWgpuAvengerApp;
use datafusion::prelude::SessionContext;

/// The number of genres that the lump keeps.
const KEPT: usize = 5;

/// The selection of the genres.
const GENRES: &str = "genres";

/// The size of the window.
const SIZE: [f32; 2] = [1200.0, 600.0];

/// The movies, from the data of `movie-search`, which the binary embeds.
fn movies() -> RecordBatch {
    let schema = Arc::new(Schema::new(vec![
        Field::new("title", DataType::Utf8, false),
        Field::new("imdb_rating", DataType::Float64, false),
        Field::new("rotten_tomatoes_rating", DataType::Float64, false),
        Field::new("genre", DataType::Utf8, true),
        Field::new("year", DataType::Int64, false),
    ]));
    let csv = Cursor::new(include_str!("../../movie-search/data/movies.csv"));
    let reader = (ReaderBuilder::new(schema.clone()).with_header(true))
        .build(csv)
        .unwrap();
    let batches = reader.collect::<Result<Vec<_>, _>>().unwrap();
    concat_batches(&schema, &batches).unwrap()
}

/// The tables of the chart, from the movies through avenger-sql: each movie with its lumped
/// genre, and the number of movies of each lumped genre.
struct Tables {
    movies: RecordBatch,
    genres: RecordBatch,
}

async fn tables(movies: RecordBatch) -> datafusion::error::Result<Tables> {
    let ctx = SessionContext::new();
    avenger_sql::register(&ctx)?;
    ctx.register_batch("movies", movies)?;
    let lumped = format!("IMPORT MODULE cinema.movies; FROM movies |> EXTEND lump(genre, n => {KEPT}) OVER () AS lumped");
    let cinema =
        avenger_sql::catalog::ModuleMount::from_schema(&ctx, vec!["cinema".into()], "public")
            .await?;
    let collect = |text: String| {
        let cinema = cinema.clone();
        let ctx = ctx.clone();
        async move {
            let frame = avenger_sql::sql_with_mounts(&ctx, &text, &[cinema]).await?;
            let schema = Arc::new(frame.schema().as_arrow().clone());
            let batches = frame.collect().await?;
            Ok::<_, datafusion::error::DataFusionError>(concat_batches(&schema, &batches)?)
        }
    };
    Ok(Tables {
        movies: collect(lumped.clone()).await?,
        genres: collect(format!(
            "{lumped} |> AGGREGATE COUNT(*) AS movies GROUP BY lumped"
        ))
        .await?,
    })
}

/// The color of a lumped genre, light gray outside the selection.
fn color() -> EncodingBuilder {
    Encoding::scaled_field("lumped")
        .legend(Legend::builder().title("Genre"))
        .conditional([ConditionalValue::direct_value(
            Predicate::negate(Predicate::selected(GENRES)),
            "lightgray",
        )])
}

/// The bars of the number of movies of each lumped genre, where a click selects a genre and a
/// click on the Other bar selects every genre outside the kept ones.
fn bars(genres: &RecordBatch) -> PlotBuilder {
    // The label and the tooltip title of the Other bar name the number of genres it holds.
    let genre = "#if other [#value (#count)] else if null [No genre] else [#value]";
    let labels = Labels::builder().markup(genre);
    let x = Encoding::scaled_field("lumped")
        .selection_field("genre")
        .axis(Axis::builder().title("Genre").labels(labels));
    let y = Encoding::scaled_field("movies").axis(Axis::builder().title("Movies"));
    let tooltip = Tooltip::builder()
        .title(TooltipTitle::builder().column("lumped").markup(genre))
        .fields([TooltipField::builder().column("movies").title("Movies")]);
    let bars = CartesianLayer::bar(genres.clone(), BarMark::builder().x(x).y(y).color(color()))
        .id("bars")
        .tools([LayerToolBuilder::from(tooltip)]);
    let points = PointSelect::builder().channels([Channel::X]).toggle(true);
    Plot::cartesian([bars])
        .id("genres")
        .title("Click a genre, Shift+click for more")
        .tools([Select::point(GENRES, points)])
}

/// The ratings of the movies, colored by their lumped genres.
fn ratings(movies: &RecordBatch) -> PlotBuilder {
    let x = Encoding::scaled_field("rotten_tomatoes_rating")
        .axis(Axis::builder().title("Rotten Tomatoes rating"));
    let y = Encoding::scaled_field("imdb_rating").axis(Axis::builder().title("IMDB rating"));
    let tooltip = Tooltip::builder()
        .nearest(true)
        .max_radius(10.0)
        .title(TooltipTitle::builder().column("title"))
        .fields([
            TooltipField::builder().column("genre").title("Genre"),
            TooltipField::builder().column("lumped").title("Group"),
            TooltipField::builder()
                .column("year")
                .title("Year")
                .format("d"),
        ]);
    let symbols = CartesianLayer::symbol(
        movies.clone(),
        SymbolMark::builder().x(x).y(y).color(color()).opacity(0.7),
    )
    .id("movies")
    .tools([LayerToolBuilder::from(tooltip)]);
    Plot::cartesian([symbols]).id("ratings").title("Ratings")
}

/// The chart: the bars of the lumped genres beside the ratings of the movies.
fn chart(tables: &Tables) -> Chart {
    Chart::builder(Concat::new(Direction::Row).children([
        NodeBuilder::from(bars(&tables.genres)),
        ratings(&tables.movies).into(),
    ]))
    .number_format_syntax("d3")
    .datetime_format_syntax("d3")
    .selections([Selection::new(GENRES, SelectionResolution::Union)])
    .build()
    .unwrap()
}

fn engine() -> LabelEngine {
    avenger_typst_label::bundled_label_engine()
        .with_number_formatting(Arc::new(D3NumberFormatProvider::new()))
        .with_datetime_formatting(Arc::new(D3DateTimeFormatProvider::new()))
}

/// The stylesheet: the base stylesheet, with the Other group black, so it stands apart from the
/// light gray of the movies outside the selection, and the Other bar striped.
const STYLES: &str = r#"
@import 'std:base.css';
mark > other { color: black; }
mark[type=bar] > other { pattern: "diagonal-down"; }
mark > null { color: #79706e; }
mark[type=bar] > null { pattern: "dots"; }
"#;

/// The cascade of the stylesheet.
fn cascade() -> Arc<Cascade> {
    let mut no_files = |url: &str, _: Option<&str>| Err(format!("no file `{url}`"));
    let options = ParseOptions {
        allow_import: true,
        ..Default::default()
    };
    let (sheet, diagnostics) = Sheet::load(STYLES, None, SourceId(1), options, &mut no_files);
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    Arc::new(Cascade::new(
        &StyleTable::new().with_author(sheet, Env::new()),
    ))
}

/// Prints the genres of each settled selection.
fn report(change: &ChartChange) {
    for (name, clauses) in &change.selections {
        if clauses.is_empty() {
            println!("{name}: every genre");
        }
        for clause in clauses {
            println!("{name}: {:?}", clause.conditions);
        }
    }
}

fn main() {
    let tokio_runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let tables = tokio_runtime.block_on(tables(movies())).unwrap();
    let app = ChartApp::new(chart(&tables), cascade(), engine())
        .size(SIZE)
        .reports(Reports::Settled)
        .on_change(report);
    let avenger_app = pollster::block_on(app.build()).expect("Failed to create AvengerApp");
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
