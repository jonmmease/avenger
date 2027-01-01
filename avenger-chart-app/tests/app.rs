//! A chart app driven by window events: navigation of the declared plots, tooltips, boxes,
//! lassos, and clicks of selections, the changes that the app reports, and updates through its
//! handle.

use avenger_style::{ColorScheme, Preferences};
mod support;

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use arrow::array::{ArrayRef, Float64Array, RecordBatch, StringArray};
use avenger_app::app::AvengerApp;
use avenger_chart::prelude::*;
use avenger_chart_app::{
    ChartApp, ChartAppState, ChartChange, ChartUpdate, ChartUpdates, Fit, Reports, ScaleIdentity,
    SelectionFocus,
};
use avenger_eventstream::window::{ElementState, WindowEvent, WindowResizeEvent};
use avenger_scenegraph::marks::mark::SceneMark;
use avenger_selection::{Condition, Resolution};

use support::*;

/// A facet row of the cars of each of `origins`, whose plots share the id `panel`, take the scale
/// `x` for `x`, and declare `tools`.
fn facets(
    origins: &[&str],
    x: impl Fn() -> ScaleBuilder,
    tools: impl Fn() -> Vec<ToolBuilder>,
) -> Chart {
    let panels = Node::partitions(
        &cars_of(origins),
        "origin",
        PartitionOrder::Appearance,
        |rows| {
            let symbols = CartesianLayer::symbol(
                rows,
                SymbolMark::builder()
                    .x(Encoding::scaled_field("weight").scale(x()))
                    .y("mpg"),
            );
            Ok(Plot::cartesian([symbols]).id("panel").tools(tools()))
        },
    )
    .unwrap();
    Chart::builder(
        Concat::new(Direction::Row)
            .facet("origin")
            .resolve(Resolve::builder().x(Sharing::Independent))
            .children(panels),
    )
    .build()
    .unwrap()
}

/// A scale of `x` in the share family `weight`.
fn weight_family() -> ScaleBuilder {
    Scale::builder().family("weight")
}

/// A scatter plot `plot` of the cars, with `tools`, in a chart with the modes `pan` and `box` of
/// the group `drag`.
fn scatter(cars: RecordBatch, tools: Vec<ToolBuilder>) -> Chart {
    let color = Encoding::scaled_field("origin").conditional([ConditionalValue::direct_value(
        Predicate::negate(Predicate::selected("brush")),
        "lightgray",
    )]);
    let symbols = CartesianLayer::symbol(
        cars,
        SymbolMark::builder().x("weight").y("mpg").color(color),
    );
    Chart::builder(Plot::cartesian([symbols]).id("plot").tools(tools))
        .selections([Selection::new("brush", SelectionResolution::Union)])
        .modes([
            Mode::new("pan").group("drag"),
            Mode::new("box").group("drag"),
        ])
        .build()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_drag_in_one_facet_pans_every_facet_of_its_family() {
    let (mut app, _, _) = app(facets(&["USA", "Japan"], weight_family, navigate_x)).await;
    let fitted = [domains(&app, 0), domains(&app, 1)];
    let from = center(&app, 0);
    send(&mut app, drag(from, [from[0] + 60.0, from[1] + 30.0])).await;

    let panned = [domains(&app, 0), domains(&app, 1)];
    // The facets share `x` through the family, and the navigation moves `x` alone.
    assert_eq!(panned[0][0], panned[1][0]);
    assert!(panned[0][0].0 < fitted[0][0].0, "{panned:?}");
    assert_eq!(panned[0][1], fitted[0][1]);
    assert_eq!(panned[1][1], fitted[1][1]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_double_click_returns_the_scales_to_their_fitted_domains() {
    let (mut app, _, _) = app(facets(&["USA", "Japan"], weight_family, navigate_x)).await;
    let fitted = domains(&app, 1);
    let at = center(&app, 1);
    send(&mut app, [moved(at), wheel(2.0)]).await;
    assert_ne!(domains(&app, 1), fitted);

    // The click stands apart from the wheel, so the next press is a double click.
    send(&mut app, double_click(at)).await;
    assert_eq!(domains(&app, 1), fitted);
    assert!(app.state().evaluator().scale_view(1, Channel::X).is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_settled_navigation_reports_the_domains_of_its_scales_in_one_change() {
    let (mut app, _, changes) = app(facets(&["USA", "Japan"], weight_family, navigate)).await;
    let from = center(&app, 0);
    send(&mut app, drag(from, [from[0] - 40.0, from[1] + 30.0])).await;

    let changes = changes.lock().unwrap();
    let [ChartChange {
        domains: settled,
        selections,
        settled: true,
        ..
    }] = &changes[..]
    else {
        panic!("one settled change, and not {changes:?}");
    };
    assert!(selections.is_empty());
    let usa = app.state().plots()[0].identity.clone();
    let scales: Vec<&ScaleIdentity> = settled.iter().map(|(scale, _)| scale).collect();
    assert_eq!(
        scales,
        [
            &ScaleIdentity::Family {
                family: "weight".into(),
                channel: Channel::X,
            },
            &ScaleIdentity::Plot {
                plot: usa,
                channel: Channel::Y,
                index: 0,
            },
        ]
    );
    let reported: Vec<(f64, f64)> = (settled.iter())
        .map(|(_, domain)| {
            let domain = domain.as_any().downcast_ref::<Float64Array>().unwrap();
            (domain.value(0), domain.value(1))
        })
        .collect();
    assert_eq!(
        reported,
        domains(&app, 0),
        "the reported domains are the shown ones"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_navigation_limits_of_a_scale_bound_its_view() {
    let limited = || {
        Scale::builder()
            .family("weight")
            .navigation(NavigationLimits::builder().data().min_span(500.0))
    };
    let (mut app, _, _) = app(facets(&["USA"], limited, navigate_x)).await;
    let fitted = domains(&app, 0)[0];
    let at = center(&app, 0);

    // The fitted domain bounds the view, so the view neither zooms out nor pans past it.
    send(&mut app, [moved(at), wheel(-2.0)]).await;
    assert_eq!(domains(&app, 0)[0], fitted);
    send(&mut app, [2.0; 8].map(wheel)).await;
    let (start, end) = domains(&app, 0)[0];
    assert!((end - start - 500.0).abs() < 1e-6, "{start} {end}");
    send(&mut app, drag(at, [at[0] + 4000.0, at[1]])).await;
    assert!((domains(&app, 0)[0].0 - fitted.0).abs() < 1e-6);
}

/// The position of the first row of `cars` in the plot at `plot`.
fn first_car(app: &AvengerApp<ChartAppState>, plot: usize, cars: &RecordBatch) -> [f32; 2] {
    let plot = &app.state().plots()[plot];
    let [x, y] = plot
        .coords
        .pixels([
            &cars.column_by_name("weight").unwrap().slice(0, 1),
            &cars.column_by_name("mpg").unwrap().slice(0, 1),
        ])
        .unwrap();
    [plot.rect[0] + x.value(0), plot.rect[1] + y.value(0)]
}

/// The tooltip scene's marks, above the focus rings and below popups.
fn tooltip_marks(app: &AvengerApp<ChartAppState>) -> &[SceneMark] {
    &app.scenes()[4].marks
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tooltip_shows_over_the_layers_that_declare_it() {
    // Two layers of one plot, where only the layer `heavy` declares a tooltip.
    let layer = |cars: RecordBatch, id: &str, tools: Vec<LayerToolBuilder>| {
        CartesianLayer::symbol(cars, SymbolMark::builder().x("weight").y("mpg"))
            .id(id)
            .tools(tools)
    };
    let (usa, japan) = (cars_of(&["USA"]), cars_of(&["Japan"]));
    let tooltip = Tooltip::builder().nearest(true).max_radius(10.0);
    let chart = Chart::builder(
        Plot::cartesian([
            layer(usa.clone(), "heavy", vec![tooltip.into()]),
            layer(japan.clone(), "light", Vec::new()),
        ])
        .id("plot"),
    )
    .build()
    .unwrap();
    let (mut app, _, _) = app(chart).await;
    let light = first_car(&app, 0, &japan);
    send(&mut app, [moved(light)]).await;
    assert!(tooltip_marks(&app).is_empty());
    let heavy = first_car(&app, 0, &usa);
    send(&mut app, [moved(heavy)]).await;
    assert!(!tooltip_marks(&app).is_empty());
}

/// The texts of the tooltip scene.
fn tooltip_texts(app: &AvengerApp<ChartAppState>) -> Vec<String> {
    fn texts(marks: &[SceneMark], out: &mut Vec<String>) {
        for mark in marks {
            match mark {
                SceneMark::Text(text) => out.extend(text.text.as_vec(text.len as usize, None)),
                SceneMark::Group(group) => texts(&group.marks, out),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    texts(tooltip_marks(app), &mut out);
    out
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tooltip_without_fields_titles_its_columns_as_their_encodings_do() {
    // `weight` has the title of its encoding, and `mpg` has none, so it keeps its column's name.
    let usa = cars_of(&["USA"]);
    let symbols = CartesianLayer::symbol(
        usa.clone(),
        SymbolMark::builder()
            .x(Encoding::scaled_field("weight").title("Weight (lb)"))
            .y("mpg"),
    )
    .tools([Tooltip::builder().nearest(true).max_radius(10.0)]);
    let chart = Chart::builder(Plot::cartesian([symbols])).build().unwrap();
    let (mut app, _, _) = app(chart).await;
    let car = first_car(&app, 0, &usa);
    send(&mut app, [moved(car)]).await;
    let texts = tooltip_texts(&app);
    assert!(texts.iter().any(|text| text == "Weight (lb)"), "{texts:?}");
    assert!(texts.iter().any(|text| text == "mpg"), "{texts:?}");
    assert!(!texts.iter().any(|text| text == "weight"), "{texts:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tooltip_of_a_lump_shows_its_category_or_the_other_label() {
    // Ports by tons, lumped to the top 2: Rotterdam and Hamburg are kept, and Antwerp and Le Havre
    // are the Other group.
    let fields = arrow::datatypes::Fields::from(vec![
        arrow::datatypes::Field::new("value", arrow::datatypes::DataType::Utf8, true),
        arrow::datatypes::Field::new("other", arrow::datatypes::DataType::Utf8, true),
        arrow::datatypes::Field::new("weight", arrow::datatypes::DataType::Float64, true),
        arrow::datatypes::Field::new("category_count", arrow::datatypes::DataType::Int64, false),
    ]);
    let port = arrow::array::StructArray::new(
        fields,
        vec![
            Arc::new(StringArray::from(vec![
                Some("Rotterdam"),
                Some("Hamburg"),
                None,
                None,
            ])),
            Arc::new(StringArray::from(vec![
                None,
                None,
                Some("Other"),
                Some("Other"),
            ])),
            Arc::new(Float64Array::from(vec![40.0, 30.0, 25.0, 25.0])),
            Arc::new(arrow::array::Int64Array::from(vec![1, 1, 2, 2])),
        ],
        None,
    );
    let ports = RecordBatch::try_from_iter([
        ("port", Arc::new(port) as arrow::array::ArrayRef),
        ("x", Arc::new(Float64Array::from(vec![1.0, 2.0, 3.0, 4.0]))),
    ])
    .unwrap();
    let tooltip = Tooltip::builder()
        .nearest(true)
        .max_radius(10.0)
        .title(TooltipTitle::builder().column("port"))
        .fields([TooltipField::builder()
            .column("port")
            .title("lump")
            .markup("#value (#count, #weight)")]);
    let symbols = CartesianLayer::symbol(
        ports.clone(),
        SymbolMark::builder().x("x").y("x").color("port"),
    )
    .id("ports")
    .tools([LayerToolBuilder::from(tooltip)]);
    let chart = Chart::builder(Plot::cartesian([symbols]).id("plot"))
        .build()
        .unwrap();
    let (mut app, _, _) = app(chart).await;
    let at = |app: &AvengerApp<ChartAppState>, row: usize| {
        let plot = &app.state().plots()[0];
        let x = ports.column_by_name("x").unwrap().slice(row, 1);
        let [x, y] = plot.coords.pixels([&x, &x]).unwrap();
        [plot.rect[0] + x.value(0), plot.rect[1] + y.value(0)]
    };

    let kept = at(&app, 0);
    send(&mut app, [moved(kept)]).await;
    let texts = tooltip_texts(&app);
    assert!(texts.iter().any(|text| text == "Rotterdam"), "{texts:?}");
    assert!(
        texts
            .iter()
            .any(|text| text.contains("Rotterdam") && text.contains("#(1)")),
        "{texts:?}"
    );

    let other = at(&app, 2);
    send(&mut app, [moved(other)]).await;
    let texts = tooltip_texts(&app);
    assert!(texts.iter().any(|text| text == "Other"), "{texts:?}");
    assert!(
        texts
            .iter()
            .any(|text| text.contains("Other") && text.contains("#(2)") && text.contains("\"25\"")),
        "{texts:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_click_of_the_other_bar_selects_the_values_outside_the_kept_categories() {
    // The counts of cars by their cylinders lumped to the top 2: 4 and 8 are kept, and 6, 3, and
    // 5 are the Other group.
    let fields = arrow::datatypes::Fields::from(vec![
        arrow::datatypes::Field::new("value", arrow::datatypes::DataType::Int64, true),
        arrow::datatypes::Field::new("other", arrow::datatypes::DataType::Utf8, true),
        arrow::datatypes::Field::new("weight", arrow::datatypes::DataType::Float64, true),
        arrow::datatypes::Field::new("category_count", arrow::datatypes::DataType::Int64, false),
    ]);
    let lumped = arrow::array::StructArray::new(
        fields,
        vec![
            Arc::new(arrow::array::Int64Array::from(vec![Some(4), Some(8), None])),
            Arc::new(StringArray::from(vec![None, None, Some("Other")])),
            Arc::new(Float64Array::from(vec![207.0, 108.0, 91.0])),
            Arc::new(arrow::array::Int64Array::from(vec![1, 1, 3])),
        ],
        None,
    );
    let counts = RecordBatch::try_from_iter([
        ("lumped", Arc::new(lumped) as arrow::array::ArrayRef),
        (
            "cars",
            Arc::new(Float64Array::from(vec![207.0, 108.0, 91.0])),
        ),
    ])
    .unwrap();
    let points = PointSelect::builder().channels([Channel::X]).toggle(true);
    let x = Encoding::scaled_field("lumped").selection_field("cylinders");
    let bars = CartesianLayer::bar(counts.clone(), BarMark::builder().x(x).y("cars"));
    let chart = Chart::builder(
        Plot::cartesian([bars])
            .id("plot")
            .tools([Select::point("brush", points)]),
    )
    .selections([Selection::new("brush", SelectionResolution::Union)])
    .build()
    .unwrap();
    let (mut app, _, _) = app(chart).await;
    // The middle of the bar of each row.
    let bar = |app: &AvengerApp<ChartAppState>, row: usize| {
        let plot = &app.state().plots()[0];
        let x = avenger_chart::lump::keys(counts.column(0))
            .unwrap()
            .slice(row, 1);
        let cars = counts
            .column(1)
            .as_any()
            .downcast_ref::<Float64Array>()
            .unwrap();
        let y: arrow::array::ArrayRef = Arc::new(Float64Array::from(vec![cars.value(row) / 2.0]));
        let [x, y] = plot.coords.pixels([&x, &y]).unwrap();
        [plot.rect[0] + x.value(0), plot.rect[1] + y.value(0)]
    };
    let set = |app: &AvengerApp<ChartAppState>| match &brush(app)[..] {
        [clause] => match &clause.conditions[..] {
            [avenger_selection::Condition::Set {
                columns,
                values,
                complement,
                ..
            }] => {
                assert_eq!(columns, &["cylinders".to_string()]);
                let numbers = |values: &arrow::array::ArrayRef| {
                    let values = values
                        .as_any()
                        .downcast_ref::<arrow::array::Int64Array>()
                        .unwrap();
                    values.iter().flatten().collect::<Vec<i64>>()
                };
                (numbers(&values[0]), *complement)
            }
            conditions => panic!("a set, and not {conditions:?}"),
        },
        clauses => panic!("one clause, and not {clauses:?}"),
    };

    // A click of the Other bar selects every value outside the kept 4 and 8, their complement.
    let other = bar(&app, 2);
    send(
        &mut app,
        [
            moved(other),
            mouse(ElementState::Pressed),
            mouse(ElementState::Released),
        ],
    )
    .await;
    assert_eq!(set(&app), (vec![4, 8], true));

    // A Shift click of the 4 bar adds it, so the complement leaves out only 8.
    std::thread::sleep(Duration::from_millis(600));
    let four = bar(&app, 0);
    send(&mut app, shift_click(four)).await;
    assert_eq!(set(&app), (vec![8], true));

    // Another Shift click of the Other bar removes the Other group.
    std::thread::sleep(Duration::from_millis(600));
    let other = bar(&app, 2);
    send(&mut app, shift_click(other)).await;
    assert_eq!(set(&app), (vec![4], false));
}

/// Counts of cars by their lumped cylinders: one row of each kept value, of the Other group where
/// `others` names it, and of the NULL category where both are NULL, with `cars` cars each. With
/// `valid`, a row where it is false is a NULL lump, as `'nulls', 'drop'` writes it.
fn lumped_counts(
    values: Vec<Option<i64>>,
    others: Vec<Option<&str>>,
    cars: Vec<f64>,
    valid: Option<Vec<bool>>,
) -> RecordBatch {
    let fields = arrow::datatypes::Fields::from(vec![
        arrow::datatypes::Field::new("value", arrow::datatypes::DataType::Int64, true),
        arrow::datatypes::Field::new("other", arrow::datatypes::DataType::Utf8, true),
        arrow::datatypes::Field::new("weight", arrow::datatypes::DataType::Float64, true),
        arrow::datatypes::Field::new("category_count", arrow::datatypes::DataType::Int64, true),
    ]);
    let counts: Vec<i64> = others
        .iter()
        .map(|other| if other.is_some() { 3 } else { 1 })
        .collect();
    let lumped = arrow::array::StructArray::new(
        fields,
        vec![
            Arc::new(arrow::array::Int64Array::from(values)),
            Arc::new(StringArray::from(others)),
            Arc::new(Float64Array::from(cars.clone())),
            Arc::new(arrow::array::Int64Array::from(counts)),
        ],
        valid.map(Into::into),
    );
    RecordBatch::try_from_iter([
        ("lumped", Arc::new(lumped) as arrow::array::ArrayRef),
        ("cars", Arc::new(Float64Array::from(cars))),
    ])
    .unwrap()
}

/// An app of bars of `counts` along the column `key`, which records the column `source` when it
/// has one, with a point selection `brush` through `x` that a Shift click toggles.
async fn bars_app(
    counts: &RecordBatch,
    key: &str,
    source: Option<&str>,
) -> AvengerApp<ChartAppState> {
    let x = match source {
        Some(source) => Encoding::scaled_field(key).selection_field(source),
        None => Encoding::scaled_field(key),
    };
    let points = PointSelect::builder().channels([Channel::X]).toggle(true);
    let bars = CartesianLayer::bar(counts.clone(), BarMark::builder().x(x).y("cars"));
    let chart = Chart::builder(
        Plot::cartesian([bars])
            .id("plot")
            .tools([Select::point("brush", points)]),
    )
    .selections([Selection::new("brush", SelectionResolution::Union)])
    .build()
    .unwrap();
    app(chart).await.0
}

/// The middle of the bar of `row` of `counts`, whose first column the bars' x encodes.
fn bar_of(app: &AvengerApp<ChartAppState>, counts: &RecordBatch, row: usize) -> [f32; 2] {
    let plot = &app.state().plots()[0];
    let column = counts.column(0);
    let x = avenger_chart::lump::keys(column).unwrap_or_else(|| column.clone());
    let cars = counts
        .column(1)
        .as_any()
        .downcast_ref::<Float64Array>()
        .unwrap();
    let y: arrow::array::ArrayRef = Arc::new(Float64Array::from(vec![cars.value(row) / 2.0]));
    let [x, y] = plot.coords.pixels([&x.slice(row, 1), &y]).unwrap();
    [plot.rect[0] + x.value(0), plot.rect[1] + y.value(0)]
}

/// A click at `at`.
async fn click_at(app: &mut AvengerApp<ChartAppState>, at: [f32; 2]) {
    send(
        app,
        [
            moved(at),
            mouse(ElementState::Pressed),
            mouse(ElementState::Released),
        ],
    )
    .await;
}

/// The values of the one set of the selection `brush` over the source `cylinders`, NULL as
/// `None`, sorted, and whether it is a complement.
fn cylinders_set(app: &AvengerApp<ChartAppState>) -> (Vec<Option<i64>>, bool) {
    match &brush(app)[..] {
        [clause] => match &clause.conditions[..] {
            [avenger_selection::Condition::Set {
                columns,
                values,
                complement,
                ..
            }] => {
                assert_eq!(columns, &["cylinders".to_string()]);
                let values = values[0]
                    .as_any()
                    .downcast_ref::<arrow::array::Int64Array>()
                    .unwrap();
                let mut values: Vec<Option<i64>> = values.iter().collect();
                values.sort();
                (values, *complement)
            }
            conditions => panic!("a set, and not {conditions:?}"),
        },
        clauses => panic!("one clause, and not {clauses:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_click_of_the_null_bar_of_a_column_selects_its_null_rows() {
    let counts = RecordBatch::try_from_iter([
        (
            "origin",
            Arc::new(StringArray::from(vec![Some("USA"), None, Some("Japan")]))
                as arrow::array::ArrayRef,
        ),
        (
            "cars",
            Arc::new(Float64Array::from(vec![249.0, 14.0, 79.0])),
        ),
    ])
    .unwrap();
    let mut app = bars_app(&counts, "origin", None).await;
    let at = bar_of(&app, &counts, 1);
    click_at(&mut app, at).await;
    let clauses = brush(&app);
    let [clause] = &clauses[..] else {
        panic!("one clause, and not {clauses:?}");
    };
    // The set matches the cars of another table without an origin, and no other car.
    let origins: arrow::array::ArrayRef = Arc::new(StringArray::from(vec![
        Some("Japan"),
        None,
        Some("USA"),
        None,
    ]));
    let matched = clause.conditions[0].matches(&[origins]).unwrap();
    let rows: Vec<usize> = (0..matched.len())
        .filter(|&row| matched.value(row))
        .collect();
    assert_eq!(rows, [1, 3]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_click_of_the_null_bar_of_a_lump_selects_null_and_the_other_bar_leaves_it_out() {
    // 4 and 8 are kept, 6, 3, and 5 are the Other group, and the NULL category is its own.
    let counts = lumped_counts(
        vec![Some(4), Some(8), None, None],
        vec![None, None, Some("Other"), None],
        vec![207.0, 108.0, 91.0, 5.0],
        None,
    );
    let mut app = bars_app(&counts, "lumped", Some("cylinders")).await;
    let null = bar_of(&app, &counts, 3);
    click_at(&mut app, null).await;
    assert_eq!(cylinders_set(&app), (vec![None], false));

    // A Shift click of the Other bar adds it, so the complement leaves out the kept 4 and 8.
    std::thread::sleep(Duration::from_millis(600));
    let other = bar_of(&app, &counts, 2);
    send(&mut app, shift_click(other)).await;
    assert_eq!(cylinders_set(&app), (vec![Some(4), Some(8)], true));

    // A click of the Other bar alone leaves out the kept 4 and 8 and the NULL category.
    std::thread::sleep(Duration::from_millis(600));
    click_at(&mut app, other).await;
    assert_eq!(cylinders_set(&app), (vec![None, Some(4), Some(8)], true));
}

/// The counts of four bins of ten along `mass`, a column of spans from 0 to 40.
fn histogram() -> RecordBatch {
    use arrow::datatypes::{DataType, Field, Fields};
    let edge = |name: &str| Field::new(name, DataType::Float64, true);
    let bins = arrow::array::StructArray::new(
        Fields::from(vec![edge("start"), edge("end")]),
        vec![
            Arc::new(Float64Array::from(vec![0.0, 10.0, 20.0, 30.0])),
            Arc::new(Float64Array::from(vec![10.0, 20.0, 30.0, 40.0])),
        ],
        None,
    );
    RecordBatch::try_from_iter([
        ("mass", Arc::new(bins) as arrow::array::ArrayRef),
        (
            "count",
            Arc::new(Float64Array::from(vec![4.0, 8.0, 6.0, 2.0])),
        ),
    ])
    .unwrap()
}

/// An app of the bars of the histogram, with the point selection `points` named `brush`.
async fn histogram_app(points: PointSelectBuilder) -> AvengerApp<ChartAppState> {
    let bars = CartesianLayer::bar(
        histogram(),
        BarMark::builder().x("mass").x2("mass").y("count"),
    );
    let chart = Chart::builder(
        Plot::cartesian([bars])
            .id("plot")
            .tools([Select::point("brush", points)]),
    )
    .selections([Selection::new("brush", SelectionResolution::Intersect)])
    .build()
    .unwrap();
    app(chart).await.0
}

/// The middle of the bar of the bin `bin` of the histogram.
fn bin_of(app: &AvengerApp<ChartAppState>, bin: usize) -> [f32; 2] {
    let plot = &app.state().plots()[0];
    let x: arrow::array::ArrayRef = Arc::new(Float64Array::from(vec![bin as f64 * 10.0 + 5.0]));
    let y: arrow::array::ArrayRef = Arc::new(Float64Array::from(vec![1.0]));
    let [x, y] = plot.coords.pixels([&x, &y]).unwrap();
    [plot.rect[0] + x.value(0), plot.rect[1] + y.value(0)]
}

/// The ends of the one range of `mass` that the selection `brush` holds, which leaves out its
/// end, or `None` without a clause.
fn mass_range(app: &AvengerApp<ChartAppState>) -> Option<(f64, f64)> {
    let clauses = brush(app);
    let clause = clauses.first()?;
    let [avenger_selection::Condition::Range {
        column,
        ends,
        exclude_start: false,
        exclude_end: true,
        cells: None,
        ..
    }] = &clause.conditions[..]
    else {
        panic!("a range without its end, and not {:?}", clause.conditions);
    };
    assert_eq!(column, "mass");
    let ends = ends.as_any().downcast_ref::<Float64Array>().unwrap();
    Some((ends.value(0), ends.value(1)))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_click_through_bins_selects_a_range_that_a_shift_click_extends_and_shrinks() {
    let points = PointSelect::builder().channels([Channel::X]).toggle(true);
    let mut app = histogram_app(points).await;
    // A click selects the range of its bin.
    let at = bin_of(&app, 1);
    click_at(&mut app, at).await;
    assert_eq!(mass_range(&app), Some((10.0, 20.0)));
    // Each click with Shift, and the range after it: a bin outside the range extends the range
    // to it, a bin inside it changes nothing, a bin at an end leaves it, and the only bin
    // clears the selection.
    for (bin, range) in [
        (3, Some((10.0, 40.0))),
        (2, Some((10.0, 40.0))),
        (3, Some((10.0, 30.0))),
        (1, Some((20.0, 30.0))),
        (2, None),
    ] {
        std::thread::sleep(Duration::from_millis(600));
        let at = bin_of(&app, bin);
        send(&mut app, shift_click(at)).await;
        assert_eq!(mass_range(&app), range, "after the bin {bin}");
    }
    // Without `toggle`, a click with Shift replaces the selection, as a click does.
    let mut app = histogram_app(PointSelect::builder().channels([Channel::X])).await;
    let at = bin_of(&app, 0);
    click_at(&mut app, at).await;
    assert_eq!(mass_range(&app), Some((0.0, 10.0)));
    std::thread::sleep(Duration::from_millis(600));
    let at = bin_of(&app, 2);
    send(&mut app, shift_click(at)).await;
    assert_eq!(mass_range(&app), Some((20.0, 30.0)));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_click_through_the_fill_selects_the_instances_of_that_fill() {
    let counts = RecordBatch::try_from_iter([
        (
            "origin",
            Arc::new(StringArray::from(vec!["USA", "Europe", "Japan"])) as arrow::array::ArrayRef,
        ),
        ("cars", Arc::new(Float64Array::from(vec![8.0, 6.0, 4.0]))),
        (
            "drive",
            Arc::new(StringArray::from(vec!["rear", "front", "front"])),
        ),
    ])
    .unwrap();
    let points = PointSelect::builder().channels([Channel::Fill]);
    let bars = CartesianLayer::bar(
        counts.clone(),
        BarMark::builder().x("origin").y("cars").fill("drive"),
    );
    let chart = Chart::builder(
        Plot::cartesian([bars])
            .id("plot")
            .tools([Select::point("brush", points)]),
    )
    .selections([Selection::new("brush", SelectionResolution::Union)])
    .build()
    .unwrap();
    let mut app = app(chart).await.0;
    // The click of the Europe bar selects by its fill, which the Japan bar shares.
    let europe = bar_of(&app, &counts, 1);
    click_at(&mut app, europe).await;
    let clauses = brush(&app);
    let [avenger_selection::Condition::Set {
        columns, values, ..
    }] = &clauses[0].conditions[..]
    else {
        panic!("a set, and not {:?}", clauses[0].conditions);
    };
    assert_eq!(columns, &["drive".to_string()]);
    let drives = values[0].as_any().downcast_ref::<StringArray>().unwrap();
    assert_eq!(drives.iter().collect::<Vec<_>>(), [Some("front")]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_click_through_lumps_under_the_name_of_their_source_selects_the_source() {
    // The lumps are a column `cylinders`, as a query that lumps a column in place writes them,
    // so their channel records that name without a selection field.
    let lumped = lumped_counts(
        vec![Some(4), Some(8), None],
        vec![None, None, Some("Other")],
        vec![207.0, 108.0, 91.0],
        None,
    );
    let counts = RecordBatch::try_from_iter([
        ("cylinders", lumped.column(0).clone()),
        ("cars", lumped.column(1).clone()),
    ])
    .unwrap();
    let mut app = bars_app(&counts, "cylinders", None).await;
    let kept = bar_of(&app, &counts, 0);
    click_at(&mut app, kept).await;
    assert_eq!(cylinders_set(&app), (vec![Some(4)], false));
    // A Shift click of the Other bar reads the kept bar back from the selection, and adds
    // the complement of the kept categories that the selection does not hold.
    std::thread::sleep(Duration::from_millis(600));
    let other = bar_of(&app, &counts, 2);
    send(&mut app, shift_click(other)).await;
    assert_eq!(cylinders_set(&app), (vec![Some(8)], true));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_click_of_the_other_bar_of_a_lump_that_drops_null_leaves_null_out() {
    // The last row is a NULL lump, the cars of an unknown number of cylinders that the lump drops.
    let counts = lumped_counts(
        vec![Some(4), Some(8), None, None],
        vec![None, None, Some("Other"), None],
        vec![207.0, 108.0, 91.0, 5.0],
        Some(vec![true, true, true, false]),
    );
    let mut app = bars_app(&counts, "lumped", Some("cylinders")).await;
    let other = bar_of(&app, &counts, 2);
    click_at(&mut app, other).await;
    assert_eq!(cylinders_set(&app), (vec![None, Some(4), Some(8)], true));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_box_writes_the_clause_of_its_plot_and_grays_the_rows_outside_it() {
    let select = vec![ToolBuilder::from(Select::interval(
        "brush",
        IntervalSelect::builder(),
    ))];
    let (mut app, _, changes) = app(scatter(cars(), select)).await;
    let [x, y, width, height] = app.state().plots()[0].rect;
    let from = [x + width * 0.25, y + height * 0.1];
    let to = [x + width * 0.6, y + height * 0.9];
    send(&mut app, drag(from, to)).await;

    let clauses = &app.state().evaluator().selections()["brush"].clauses;
    assert_eq!(clauses.len(), 1);
    assert_eq!(clauses[0].owner, "plot");
    assert_eq!(clauses[0].conditions.len(), 2);
    // The drag reports each move and its settle.
    let changes = changes.lock().unwrap();
    assert!(changes.len() >= 2, "{changes:?}");
    assert!(changes.last().unwrap().settled);
    assert_eq!(changes.last().unwrap().selection("brush").unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_throttle_uses_the_hosts_input_times() {
    let select = Select::interval("brush", IntervalSelect::builder()).throttle(1000);
    let (mut app, _, changes) = app(scatter(cars(), vec![ToolBuilder::from(select)])).await;
    let [x, y, w, h] = app.state().plots()[0].rect;
    let point = |fraction| moved([x + w * fraction, y + h * fraction]);
    let start = avenger_common::time::Instant::now();
    app.update_at(&point(0.1), start).await;
    app.update_at(&mouse(ElementState::Pressed), start).await;
    app.update_at(&point(0.3), start).await;
    app.update_at(&point(0.4), start + Duration::from_millis(999))
        .await;
    assert_eq!(changes.lock().unwrap().len(), 1);
    app.refresh_at(start + Duration::from_secs(1)).await;
    assert_eq!(changes.lock().unwrap().len(), 1);
    app.update_at(&point(0.5), start + Duration::from_secs(1))
        .await;
    assert_eq!(changes.lock().unwrap().len(), 2);
    app.update_at(
        &mouse(ElementState::Released),
        start + Duration::from_secs(1),
    )
    .await;
    assert!(changes.lock().unwrap().last().unwrap().settled);
}

/// The changes that a drag of ten moves of a box with `throttle` reports.
async fn drag_reports(throttle: u32) -> Vec<ChartChange> {
    let select = Select::interval("brush", IntervalSelect::builder()).throttle(throttle);
    let (mut app, _, changes) = app(scatter(cars(), vec![ToolBuilder::from(select)])).await;
    let [x, y, width, height] = app.state().plots()[0].rect;
    let at = |step: f32| {
        [
            x + width * (0.2 + 0.05 * step),
            y + height * (0.1 + 0.07 * step),
        ]
    };
    let mut events = vec![moved(at(0.0)), mouse(ElementState::Pressed)];
    events.extend((1..=10).map(|step| moved(at(step as f32))));
    events.push(mouse(ElementState::Released));
    send(&mut app, events).await;
    let changes = changes.lock().unwrap().clone();
    changes
}

#[tokio::test(flavor = "multi_thread")]
async fn a_box_reports_its_drag_at_most_once_in_its_throttle_and_always_its_settle() {
    // The moves within a minute of the first report join the settle's report.
    let throttled = drag_reports(60_000).await;
    assert_eq!(throttled.len(), 2, "{throttled:?}");
    assert_eq!(
        throttled.last().unwrap().selection("brush").unwrap().len(),
        1
    );
    assert!(throttled.last().unwrap().settled);
    // A throttle of zero reports every move.
    let every = drag_reports(0).await;
    assert!(every.len() >= 10, "{every:?}");
    assert!(every.last().unwrap().settled);
}

/// `change` after a trip through the bytes of the format, as a page sends it to its server.
fn through_format(change: &ChartChange) -> ChartChange {
    let bytes = change.to_message().unwrap().to_bytes().unwrap();
    ChartChange::from_message(&avenger_chart::ChangeMessage::from_bytes(bytes).unwrap()).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_change_of_a_box_crosses_the_format_with_its_clauses() {
    let select = vec![ToolBuilder::from(Select::interval(
        "brush",
        IntervalSelect::builder(),
    ))];
    let (mut app, focus, changes) = focus_app(scatter(cars(), select), Reports::Settled).await;
    let [x, y, width, height] = app.state().plots()[0].rect;
    let from = [x + width * 0.25, y + height * 0.1];
    send(&mut app, drag(from, [x + width * 0.6, y + height * 0.9])).await;
    let changes = changes.lock().unwrap();
    let change = changes.last().unwrap();
    let read = through_format(change);
    assert!(read.settled);
    assert_eq!(read.modes, None);
    // The box selects cells of one pixel, and the format writes each range by its ends alone.
    let written = change.selection("brush").unwrap();
    let cells = |clauses: &[avenger_selection::Clause]| -> Vec<bool> {
        (clauses[0].conditions.iter())
            .map(|condition| matches!(condition, Condition::Range { cells: Some(_), .. }))
            .collect()
    };
    assert_eq!(cells(written), [true, true]);
    let without: Vec<avenger_selection::Clause> = (written.iter().cloned())
        .map(|mut clause| {
            for condition in &mut clause.conditions {
                if let Condition::Range { cells, .. } = condition {
                    *cells = None;
                }
            }
            clause
        })
        .collect();
    let crossed = read.selection("brush").unwrap();
    assert_eq!(format!("{crossed:?}"), format!("{without:?}"));
    // The focus of the plot crosses the format too, and gives the clause its cells again.
    let focus = focus
        .lock()
        .unwrap()
        .iter()
        .flatten()
        .last()
        .cloned()
        .unwrap();
    let bytes = (SelectionFocus::to_message(Some(&focus)).unwrap())
        .to_bytes()
        .unwrap();
    let message = avenger_chart::FocusMessage::from_bytes(bytes).unwrap();
    let read = SelectionFocus::from_message(&message).unwrap();
    assert_eq!(read, focus);
    let restored = read.focus().unwrap().with_cells(crossed);
    assert_eq!(format!("{restored:?}"), format!("{written:?}"));
    // No focus crosses as a message without one.
    let none = SelectionFocus::to_message(None)
        .unwrap()
        .to_bytes()
        .unwrap();
    let none = avenger_chart::FocusMessage::from_bytes(none).unwrap();
    assert_eq!(SelectionFocus::from_message(&none), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_change_of_a_navigation_crosses_the_format_with_its_domains() {
    let (mut app, _, changes) = app(facets(&["USA", "Japan"], weight_family, navigate)).await;
    let from = center(&app, 0);
    send(&mut app, drag(from, [from[0] - 40.0, from[1] + 30.0])).await;
    let changes = changes.lock().unwrap();
    let change = changes.last().unwrap();
    assert!(!change.domains.is_empty());
    let read = through_format(change);
    assert_eq!(read.domains.len(), change.domains.len());
    for ((identity, domain), (expected, values)) in read.domains.iter().zip(&change.domains) {
        assert_eq!(identity, expected);
        assert_eq!(domain.to_data(), values.to_data());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_clauses_of_one_app_s_change_apply_to_another_with_its_resolution() {
    let select = || {
        vec![ToolBuilder::from(Select::interval(
            "brush",
            IntervalSelect::builder(),
        ))]
    };
    let (mut first, _, changes) = app_reporting(scatter(cars(), select()), Reports::Settled).await;
    let [x, y, width, height] = first.state().plots()[0].rect;
    let from = [x + width * 0.25, y + height * 0.1];
    send(&mut first, drag(from, [x + width * 0.6, y + height * 0.9])).await;
    let change = changes.lock().unwrap().last().unwrap().clone();

    let (mut second, updates, received) = app(scatter(cars(), select())).await;
    for (name, clauses) in change.selections {
        updates.set_clauses(&name, clauses);
    }
    // A selection that the chart does not define stays undefined.
    updates.set_clauses("elsewhere", Vec::new());
    refresh_until(&mut second, |app| {
        !app.state().evaluator().selections()["brush"]
            .clauses
            .is_empty()
    })
    .await;
    let selections = second.state().evaluator().selections();
    assert_eq!(
        format!("{:?}", selections["brush"]),
        format!("{:?}", first.state().evaluator().selections()["brush"])
    );
    assert!(!selections.contains_key("elsewhere"));
    assert!(
        received.lock().unwrap().is_empty(),
        "a host update is not a gesture"
    );
}

/// A scatter plot of the cars with the id `id`, alone or before a second plot `second`, in a
/// chart that declares the union selection `brush`.
fn brushed_plots(id: &str, with_second: bool) -> Chart {
    let plot = |id: &str| {
        let symbols = CartesianLayer::symbol(cars(), SymbolMark::builder().x("weight").y("mpg"));
        Plot::cartesian([symbols]).id(id)
    };
    let chart = match with_second {
        false => Chart::builder(plot(id)),
        true => Chart::builder(Concat::new(Direction::Row).children([plot(id), plot("second")])),
    };
    chart
        .selections([Selection::new("brush", SelectionResolution::Union)])
        .build()
        .unwrap()
}

/// A new chart keeps the clauses that owners outside it wrote, such as the brush of another chart
/// of its document, which the host set. It drops the clause of a plot that it no longer has, which
/// nothing could draw or clear.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_chart_keeps_the_clauses_of_owners_that_were_never_its_own() {
    let select = vec![ToolBuilder::from(Select::interval(
        "brush",
        IntervalSelect::builder(),
    ))];
    let (mut app, updates, _) = app(scatter(cars(), select)).await;
    let [x, y, width, height] = app.state().plots()[0].rect;
    let from = [x + width * 0.25, y + height * 0.1];
    send(&mut app, drag(from, [x + width * 0.6, y + height * 0.9])).await;
    let owners = |app: &AvengerApp<ChartAppState>| -> Vec<String> {
        let clauses = &app.state().evaluator().selections()["brush"].clauses;
        clauses.iter().map(|clause| clause.owner.clone()).collect()
    };
    assert_eq!(owners(&app), ["plot"]);

    let mut clauses = app.state().evaluator().selections()["brush"]
        .clauses
        .clone();
    let japan: arrow::array::ArrayRef = Arc::new(StringArray::from(vec!["Japan"]));
    clauses.push(
        avenger_selection::Clause::new("elsewhere")
            .condition(avenger_selection::Condition::values("origin", None, japan)),
    );
    updates.set_clauses("brush", clauses);
    refresh_until(&mut app, |app| owners(app).len() == 2).await;

    // The new chart has the plot of the brush, and no node `elsewhere`.
    updates.send(ChartUpdate::new(brushed_plots("plot", true)));
    refresh_until(&mut app, |app| app.state().plots().len() == 2).await;
    assert_eq!(owners(&app), ["plot", "elsewhere"]);

    // The next chart has another plot in the place of the plot of the brush.
    updates.send(ChartUpdate::new(brushed_plots("other", false)));
    refresh_until(&mut app, |app| app.state().plots().len() == 1).await;
    assert_eq!(owners(&app), ["elsewhere"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_modes_on_of_a_state_turn_on_and_turn_off_toggles() {
    let symbols = CartesianLayer::symbol(cars(), SymbolMark::builder().x("weight").y("mpg"));
    let chart = Chart::builder(Plot::cartesian([symbols]).id("plot"))
        .modes([
            Mode::new("pan").group("drag"),
            Mode::new("box").group("drag"),
            Mode::new("labels").on(true),
        ])
        .build()
        .unwrap();
    let (mut app, updates, _) = app(chart).await;
    assert_eq!(app.state().modes(), ["pan", "labels"]);
    updates.set_modes_on(vec!["box".to_string(), "elsewhere".to_string()]);
    refresh_until(&mut app, |app| app.state().modes() == ["box"]).await;
    updates.set_modes_on(vec!["pan".to_string(), "labels".to_string()]);
    refresh_until(&mut app, |app| app.state().modes() == ["pan", "labels"]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_views_of_one_app_s_change_apply_to_another_and_reset_to_the_fit() {
    let (mut first, _, changes) =
        app_reporting(scatter(cars(), navigate()), Reports::Settled).await;
    let from = center(&first, 0);
    send(&mut first, drag(from, [from[0] - 40.0, from[1] + 30.0])).await;
    let change = changes.lock().unwrap().last().unwrap().clone();
    assert!(!change.domains.is_empty());
    assert_eq!(
        first.state().evaluator().scale_views().len(),
        change.domains.len()
    );

    let (mut second, updates, _) = app(scatter(cars(), navigate())).await;
    let fitted = domains(&second, 0);
    updates.set_views(change.domains.clone());
    refresh_until(&mut second, |app| {
        app.state().evaluator().scale_view(0, Channel::X).is_some()
    })
    .await;
    assert_eq!(domains(&second, 0), domains(&first, 0));
    updates.reset_views();
    refresh_until(&mut second, |app| {
        app.state().evaluator().scale_views().is_empty()
    })
    .await;
    assert_eq!(domains(&second, 0), fitted);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_that_reports_settled_changes_reports_a_drag_once() {
    let select = vec![ToolBuilder::from(Select::interval(
        "brush",
        IntervalSelect::builder(),
    ))];
    let (mut app, _, changes) = app_reporting(scatter(cars(), select), Reports::Settled).await;
    let [x, y, width, height] = app.state().plots()[0].rect;
    send(
        &mut app,
        drag(
            [x + width * 0.25, y + height * 0.1],
            [x + width * 0.6, y + height * 0.9],
        ),
    )
    .await;
    let changes = changes.lock().unwrap();
    let [change] = &changes[..] else {
        panic!("one settled change, and not {changes:?}");
    };
    assert!(change.settled);
    assert_eq!(change.selection("brush").unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_mode_decides_whether_a_drag_pans_or_draws_a_box() {
    let tools = vec![
        ToolBuilder::from(Navigate::builder().modes(["pan"])),
        ToolBuilder::from(Select::interval("brush", IntervalSelect::builder()).modes(["box"])),
    ];
    let (mut app, updates, _) = app(scatter(cars(), tools)).await;
    let fitted = domains(&app, 0);
    let [x, y, width, height] = app.state().plots()[0].rect;
    let (from, to) = (
        [x + width * 0.25, y + height * 0.25],
        [x + width * 0.6, y + height * 0.75],
    );
    send(&mut app, drag(from, to)).await;
    assert_ne!(domains(&app, 0), fitted);
    assert!(app.state().evaluator().selections()["brush"]
        .clauses
        .is_empty());

    // The next press stands apart from the last release, so it is no double click.
    std::thread::sleep(Duration::from_millis(600));
    updates.set_mode("box", true);
    app.refresh().await;
    assert_eq!(app.state().modes(), ["box"]);
    let panned = domains(&app, 0);
    send(&mut app, drag(from, to)).await;
    assert_eq!(
        app.state().evaluator().selections()["brush"].clauses.len(),
        1
    );
    assert_eq!(domains(&app, 0), panned);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chart_navigates_while_a_navigation_of_a_plot_is_active() {
    // A navigation of the mode `pan`, which is on first in its group.
    let tools = vec![ToolBuilder::from(Navigate::builder().modes(["pan"]))];
    let (mut panned, updates, _) = app(scatter(cars(), tools)).await;
    assert!(panned.state().navigates());
    updates.set_mode("box", true);
    panned.refresh().await;
    assert!(!panned.state().navigates());
    updates.set_mode("pan", true);
    panned.refresh().await;
    assert!(panned.state().navigates());
    // A chart whose plot declares a box alone has no navigation.
    let tools = vec![Select::interval("brush", IntervalSelect::builder()).into()];
    let (boxed, _, _) = app(scatter(cars(), tools)).await;
    assert!(!boxed.state().navigates());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_active_box_takes_the_drag_and_the_navigation_the_wheel() {
    // Both tools are active in every mode.
    let tools = vec![
        ToolBuilder::from(Navigate::builder()),
        Select::interval("brush", IntervalSelect::builder()).into(),
    ];
    let (mut app, _, _) = app(scatter(cars(), tools)).await;
    let fitted = domains(&app, 0);
    let [x, y, width, height] = app.state().plots()[0].rect;
    let (from, to) = (
        [x + width * 0.25, y + height * 0.25],
        [x + width * 0.6, y + height * 0.75],
    );
    send(&mut app, drag(from, to)).await;
    assert_eq!(domains(&app, 0), fitted);
    assert_eq!(
        app.state().evaluator().selections()["brush"].clauses.len(),
        1
    );
    let at = center(&app, 0);
    send(&mut app, [moved(at), wheel(2.0)]).await;
    assert_ne!(domains(&app, 0), fitted);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_chart_keeps_the_views_of_the_scales_that_it_still_has() {
    let (mut app, updates, _) = app(facets(&["USA", "Japan"], weight_family, navigate)).await;
    let at = center(&app, 0);
    send(&mut app, [moved(at), wheel(2.0)]).await;
    let zoomed = domains(&app, 0);

    // The family keeps its view, and so does the shared `y`, whose first plot is still USA.
    updates.send(facets(&["USA", "Europe", "Japan"], weight_family, navigate));
    refresh_until(&mut app, |app| app.state().plots().len() == 3).await;
    for plot in 0..3 {
        assert_eq!(domains(&app, plot), zoomed);
    }

    // A chart with another family and other facets keeps neither view.
    let mass = || Scale::builder().family("mass");
    updates.send(facets(&["Europe", "Japan"], mass, navigate));
    refresh_until(&mut app, |app| app.state().plots().len() == 2).await;
    let evaluator = app.state().evaluator();
    assert!((0..2).all(|plot| [Channel::X, Channel::Y]
        .iter()
        .all(|channel| evaluator.scale_view(plot, *channel).is_none())));
    assert_ne!(domains(&app, 0)[0], zoomed[0]);
}

/// A scatter plot of `cars` without an id that navigates: the root, or the first of two plots in a
/// row, at another path.
fn unnamed(cars: RecordBatch, in_a_row: bool) -> Chart {
    let plot = || {
        let symbols =
            CartesianLayer::symbol(cars.clone(), SymbolMark::builder().x("weight").y("mpg"));
        Plot::cartesian([symbols]).tools(navigate())
    };
    match in_a_row {
        false => Chart::builder(plot()).build().unwrap(),
        true => Chart::builder(Concat::new(Direction::Row).children([plot(), plot()]))
            .build()
            .unwrap(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plot_without_an_id_keeps_its_view_while_the_chart_keeps_its_structure() {
    let (mut app, updates, _) = app(unnamed(cars(), false)).await;
    let at = center(&app, 0);
    send(&mut app, [moved(at), wheel(2.0)]).await;
    let zoomed = domains(&app, 0);
    assert!(app.state().evaluator().scale_view(0, Channel::X).is_some());

    // New rows in the same structure keep the view, by the plot's path.
    let fewer = cars_of(&["USA", "Japan"]);
    let rows = fewer.num_rows();
    updates.send(unnamed(fewer, false));
    refresh_until(&mut app, |app| {
        app.state().chart().tables()[0].num_rows() == rows
    })
    .await;
    assert_eq!(domains(&app, 0), zoomed);

    // The plot at another path starts at its fit.
    updates.send(unnamed(cars(), true));
    refresh_until(&mut app, |app| app.state().plots().len() == 2).await;
    let evaluator = app.state().evaluator();
    assert!((0..2).all(|plot| evaluator.scale_view(plot, Channel::X).is_none()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_view_stays_with_the_fields_of_its_scale() {
    let scatter = |x: &str, y: &str| {
        let symbols = CartesianLayer::symbol(cars(), SymbolMark::builder().x(x).y(y));
        Chart::builder(Plot::cartesian([symbols]).tools(navigate()))
            .build()
            .unwrap()
    };
    let (mut app, updates, _) = app(scatter("weight", "mpg")).await;
    let at = center(&app, 0);
    send(&mut app, [moved(at), wheel(2.0)]).await;
    assert!(app.state().evaluator().scale_view(0, Channel::X).is_some());

    // A chart of the same structure that scales other fields starts at its fit.
    updates.send(scatter("mpg", "weight"));
    refresh_until(&mut app, |app| {
        app.state().chart().tables()[0]
            .schema()
            .index_of("mpg")
            .is_ok()
            && app.state().evaluator().scale_view(0, Channel::X).is_none()
    })
    .await;
    assert!(app.state().evaluator().scale_view(0, Channel::Y).is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn updates_apply_in_the_order_of_their_calls_and_a_newer_chart_overtakes_an_older_one() {
    let (mut app, updates, _) = app(scatter(cars(), navigate())).await;
    // An older chart, a mode, and a newer chart that overtakes the older one.
    updates.send(scatter(cars_of(&["USA"]), navigate()));
    updates.set_mode("box", true);
    updates.send(scatter(cars_of(&["Japan"]), navigate()));
    let japan = cars_of(&["Japan"]).num_rows();
    refresh_until(&mut app, |app| {
        app.state().chart().tables()[0].num_rows() == japan
    })
    .await;
    assert_eq!(app.state().modes(), ["box"]);
    assert!(updates.error().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_prepared_chart_applies_while_a_newer_chart_prepares() {
    let (mut app, updates, _) = app(scatter(cars(), navigate())).await;
    let first = cars().num_rows();
    // A chart that is prepared before a build, and a newer chart just before the build, as a
    // host that sends a chart in each frame gives them.
    updates.send(scatter(cars_of(&["USA"]), navigate()));
    for _ in 0..500 {
        if !updates.pending() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(!updates.pending());
    updates.send(scatter(cars_of(&["Japan"]), navigate()));
    app.refresh().await;
    // The build shows the prepared chart, or the newer one when it is prepared too.
    assert_ne!(app.state().chart().tables()[0].num_rows(), first);
    let japan = cars_of(&["Japan"]).num_rows();
    refresh_until(&mut app, |app| {
        app.state().chart().tables()[0].num_rows() == japan
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chart_that_a_host_settles_applies_at_the_next_build() {
    let (mut app, updates, _) = app(scatter(cars(), navigate())).await;
    // A chart just before a build, as a host that takes a chart when its frame starts gives it,
    // and the wait of the host's frame for the chart to prepare.
    updates.send(scatter(cars_of(&["Japan"]), navigate()));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    tokio::task::block_in_place(|| updates.settle(deadline));
    assert!(!updates.pending());
    app.refresh().await;
    let japan = cars_of(&["Japan"]).num_rows();
    assert_eq!(app.state().chart().tables()[0].num_rows(), japan);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_chart_that_fails_to_prepare_keeps_the_chart_and_reports_its_error() {
    let (mut app, updates, _) = app(scatter(cars(), navigate())).await;
    // A chart whose formats need a provider that the label engine lacks.
    let symbols = CartesianLayer::symbol(cars(), SymbolMark::builder().x("weight").y("mpg"));
    let unformatted = Chart::builder(Plot::cartesian([symbols]))
        .number_format_syntax("icu")
        .datetime_format_syntax("d3")
        .build()
        .unwrap();
    updates.send(unformatted);
    refresh_until(&mut app, |_| updates.error().is_some()).await;
    assert_eq!(
        app.state().chart().tables()[0].num_rows(),
        cars().num_rows()
    );
    // A later mode still applies.
    updates.set_mode("box", true);
    app.refresh().await;
    assert_eq!(app.state().modes(), ["box"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_update_that_keeps_its_scales_keeps_the_home_of_a_double_click() {
    let (mut app, updates, _) = app(scatter(cars(), navigate())).await;
    let fitted = domains(&app, 0);
    let usa = cars_of(&["USA"]);
    let rows = usa.num_rows();
    updates.send(ChartUpdate::new(scatter(usa, navigate())).fit(Fit::Keep));
    refresh_until(&mut app, |app| {
        app.state().chart().tables()[0].num_rows() == rows
    })
    .await;
    assert_eq!(domains(&app, 0), fitted);

    let at = center(&app, 0);
    send(&mut app, [moved(at), wheel(2.0)]).await;
    assert_ne!(domains(&app, 0), fitted);
    send(&mut app, double_click(at)).await;
    assert_eq!(domains(&app, 0), fitted);
}

/// `cars` with their miles per gallon a million times larger, so the labels of their axis are
/// wider.
fn large_mpg(cars: &RecordBatch) -> RecordBatch {
    let larger = arrow::compute::kernels::numeric::mul(
        cars.column_by_name("mpg").unwrap(),
        &Float64Array::new_scalar(1e6),
    )
    .unwrap();
    let mut columns = cars.columns().to_vec();
    columns[cars.schema().index_of("mpg").unwrap()] = larger;
    RecordBatch::try_new(cars.schema(), columns).unwrap()
}

/// The left edge of the first plot of `app`.
fn left(app: &AvengerApp<ChartAppState>) -> f32 {
    app.state().plots()[0].rect[0]
}

/// Sends `chart` to `app` and waits until the app shows its rows, whose miles per gallon are
/// large or not.
async fn show(
    app: &mut AvengerApp<ChartAppState>,
    updates: &ChartUpdates,
    chart: Chart,
    large: bool,
) {
    updates.send(ChartUpdate::new(chart));
    refresh_until(app, |app| (domains(app, 0)[1].1 > 1e5) == large).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_app_holds_its_layout_until_a_refit_a_resize_or_a_double_click_home() {
    let wide_chart = || scatter(large_mpg(&cars()), navigate());
    let narrow_chart = || scatter(cars(), navigate());
    let (mut app, updates, _) = app(wide_chart()).await;
    let wide = left(&app);
    let narrow = left(&support::app(narrow_chart()).await.0);
    assert!(wide > narrow + 10.0, "{wide} {narrow}");

    // The narrower labels of an update keep the room of the wider labels before them.
    show(&mut app, &updates, narrow_chart(), false).await;
    assert_eq!(left(&app), wide);
    // A refit gives the labels the room that they need.
    updates.refit_layout();
    refresh_until(&mut app, |app| left(app) == narrow).await;

    // A resize refits the layout too.
    show(&mut app, &updates, wide_chart(), true).await;
    show(&mut app, &updates, narrow_chart(), false).await;
    assert_eq!(left(&app), wide);
    let resize = |size| WindowEvent::WindowResize(WindowResizeEvent { size });
    send(&mut app, [resize([SIZE[0] + 40.0, SIZE[1]])]).await;
    assert_eq!(left(&app), narrow);

    // The layout holds during a zoom, and a double click that returns the plot home refits it.
    show(&mut app, &updates, wide_chart(), true).await;
    show(&mut app, &updates, narrow_chart(), false).await;
    let at = center(&app, 0);
    send(&mut app, [moved(at), wheel(2.0)]).await;
    assert_eq!(left(&app), wide);
    send(&mut app, double_click(at)).await;
    assert_eq!(left(&app), narrow);
}

/// A host that scrolls holds the app at the width that the chart needs. That width is no resize,
/// so the layout holds at it.
#[tokio::test(flavor = "multi_thread")]
async fn a_width_that_the_chart_asked_for_holds_the_layout() {
    let chart = |cars: RecordBatch| {
        let symbols = CartesianLayer::symbol(cars, SymbolMark::builder().x("weight").y("mpg"));
        Chart::builder(Plot::cartesian([symbols]).width(400.0))
            .build()
            .unwrap()
    };
    let build = |chart: Chart, updates: ChartUpdates| async move {
        ChartApp::new(chart, cascade(), engine())
            .size([320.0, 300.0])
            .free_height(true)
            .updates(&updates)
            .build()
            .await
            .unwrap()
            .with_runtime(tokio::runtime::Handle::current())
            .unwrap()
    };
    let updates = ChartUpdates::new();
    let mut app = build(chart(large_mpg(&cars())), updates.clone()).await;
    let wide = app.state().min_width().unwrap();
    let narrow = (build(chart(cars()), ChartUpdates::new()).await.state())
        .min_width()
        .unwrap();
    assert!(wide > narrow + 10.0, "{wide} {narrow}");

    // The chart of the narrower labels needs the width of the wider ones, which it holds.
    show(&mut app, &updates, chart(cars()), false).await;
    assert_eq!(app.state().min_width(), Some(wide));
    let resize = |width: f32| {
        WindowEvent::WindowResize(WindowResizeEvent {
            size: [width, 300.0],
        })
    };
    send(&mut app, [resize(wide.ceil())]).await;
    assert_eq!(app.state().min_width(), Some(wide));
    // Another width refits the layout, so the chart needs the width of its own labels.
    send(&mut app, [resize(380.0)]).await;
    assert_eq!(app.state().min_width(), Some(narrow));
}

#[tokio::test(flavor = "multi_thread")]
async fn new_style_inputs_restyle_the_chart_without_a_new_chart() {
    let (mut app, updates, _) = app(scatter(cars(), navigate())).await;
    let marks = |app: &AvengerApp<ChartAppState>| app.scenes()[0].marks.len();
    let before = marks(&app);
    // A stylesheet that hides the axes.
    updates.send(ChartUpdate::styles(cascade_with("axis { display: none; }")));
    app.refresh().await;
    assert!(marks(&app) < before, "{} {before}", marks(&app));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_press_without_a_drag_leaves_the_scales_fitting() {
    let (mut app, updates, _) = app(scatter(cars(), navigate())).await;
    let at = center(&app, 0);
    send(
        &mut app,
        [
            moved(at),
            mouse(ElementState::Pressed),
            mouse(ElementState::Released),
        ],
    )
    .await;
    let usa = cars_of(&["USA"]);
    let rows = usa.num_rows();
    updates.send(scatter(usa.clone(), navigate()));
    refresh_until(&mut app, |app| {
        app.state().chart().tables()[0].num_rows() == rows
    })
    .await;
    let (alone, _, _) = self::app(scatter(usa, navigate())).await;
    assert_eq!(domains(&app, 0), domains(&alone, 0));
    assert!(app.state().evaluator().scale_view(0, Channel::X).is_none());
}

/// A scatter plot `plot` of the cars, whose layer `points` declares `layer_tools`, and whose plot
/// declares `tools`.
fn scatter_of(tools: Vec<ToolBuilder>, layer_tools: Vec<LayerToolBuilder>) -> Chart {
    let symbols = CartesianLayer::symbol(cars(), SymbolMark::builder().x("weight").y("mpg"))
        .id("points")
        .tools(layer_tools);
    Chart::builder(Plot::cartesian([symbols]).id("plot").tools(tools))
        .selections([Selection::new("brush", SelectionResolution::Union)])
        .build()
        .unwrap()
}

/// The clauses of the selection `brush`.
fn brush(app: &AvengerApp<ChartAppState>) -> Vec<avenger_selection::Clause> {
    app.state().evaluator().selections()["brush"]
        .clauses
        .clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_box_of_a_layer_writes_the_clause_of_the_layer() {
    let select = Select::interval("brush", IntervalSelect::builder());
    let (mut app, _, _) = app(scatter_of(Vec::new(), vec![select.into()])).await;
    let [x, y, width, height] = app.state().plots()[0].rect;
    send(
        &mut app,
        drag(
            [x + width * 0.2, y + height * 0.2],
            [x + width * 0.7, y + height * 0.8],
        ),
    )
    .await;
    let clauses = brush(&app);
    assert_eq!(clauses.len(), 1);
    assert_eq!(clauses[0].owner, "points");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lasso_writes_a_polygon_of_the_recorded_columns() {
    let lasso = Select::lasso("brush", LassoSelect::builder());
    let (mut app, _, _) = app(scatter_of(vec![lasso.into()], Vec::new())).await;
    let [x, y, width, height] = app.state().plots()[0].rect;
    let path = [
        [x + width * 0.2, y + height * 0.2],
        [x + width * 0.8, y + height * 0.25],
        [x + width * 0.7, y + height * 0.8],
        [x + width * 0.25, y + height * 0.7],
    ];
    let mut events = vec![moved(path[0]), mouse(ElementState::Pressed)];
    events.extend(path[1..].iter().map(|at| moved(*at)));
    events.push(mouse(ElementState::Released));
    send(&mut app, events).await;
    let clauses = brush(&app);
    assert_eq!(clauses.len(), 1);
    match &clauses[0].conditions[..] {
        [avenger_selection::Condition::Polygon {
            x_column, y_column, ..
        }] => assert_eq!((x_column.as_str(), y_column.as_str()), ("weight", "mpg")),
        conditions => panic!("a polygon, and not {conditions:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_click_of_a_point_selection_writes_the_keys_of_the_instance() {
    // The layer names the column that identifies its instances, and the click names no channel.
    let symbols = CartesianLayer::symbol(cars(), SymbolMark::builder().x("weight").y("mpg"))
        .id("points")
        .keys(["origin"]);
    let points = Select::point("brush", PointSelect::builder());
    let chart = Chart::builder(Plot::cartesian([symbols]).id("plot").tools([points]))
        .selections([Selection::new("brush", SelectionResolution::Union)])
        .build()
        .unwrap();
    let (mut app, _, _) = app(chart).await;
    let cars = cars();
    let at = first_car(&app, 0, &cars);
    send(
        &mut app,
        [
            moved(at),
            mouse(ElementState::Pressed),
            mouse(ElementState::Released),
        ],
    )
    .await;
    let clauses = brush(&app);
    assert_eq!(clauses.len(), 1);
    match &clauses[0].conditions[..] {
        [avenger_selection::Condition::Set {
            columns, values, ..
        }] => {
            assert_eq!(columns, &["origin".to_string()]);
            let value = values[0].as_any().downcast_ref::<StringArray>().unwrap();
            assert_eq!(value.value(0), "USA");
        }
        conditions => panic!("a set, and not {conditions:?}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_click_of_an_instance_whose_key_is_null_selects_the_null_rows() {
    // The cars, where the first car and one other have no name.
    let cars = cars();
    let names: Vec<Option<String>> = (0..cars.num_rows())
        .map(|row| (row != 0 && row != 5).then(|| format!("car {row}")))
        .collect();
    let named = RecordBatch::try_from_iter([
        ("weight", cars.column_by_name("weight").unwrap().clone()),
        ("mpg", cars.column_by_name("mpg").unwrap().clone()),
        (
            "name",
            Arc::new(StringArray::from(names)) as arrow::array::ArrayRef,
        ),
    ])
    .unwrap();
    let symbols = CartesianLayer::symbol(named.clone(), SymbolMark::builder().x("weight").y("mpg"))
        .id("points")
        .keys(["name"]);
    let points = Select::point("brush", PointSelect::builder());
    let chart = Chart::builder(Plot::cartesian([symbols]).id("plot").tools([points]))
        .selections([Selection::new("brush", SelectionResolution::Union)])
        .build()
        .unwrap();
    let (mut app, _, _) = app(chart).await;
    let at = first_car(&app, 0, &named);
    send(
        &mut app,
        [
            moved(at),
            mouse(ElementState::Pressed),
            mouse(ElementState::Released),
        ],
    )
    .await;
    let clauses = brush(&app);
    let [clause] = &clauses[..] else {
        panic!("one clause, and not {clauses:?}");
    };
    let [condition] = &clause.conditions[..] else {
        panic!("one condition, and not {clause:?}");
    };
    // The set holds a null, which matches both cars without a name and no other.
    let matched = condition
        .matches(&[named.column_by_name("name").unwrap().clone()])
        .unwrap();
    let rows: Vec<usize> = (0..matched.len())
        .filter(|&row| matched.value(row))
        .collect();
    assert_eq!(rows, [0, 5]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_box_in_a_polar_plot_writes_ranges_of_its_angle_and_its_radius() {
    let symbols = PolarLayer::symbol(
        cars(),
        PolarSymbolMark::builder().theta("weight").radius("mpg"),
    );
    let chart = Chart::builder(
        Plot::polar([symbols])
            .id("plot")
            .tools([Select::interval("brush", IntervalSelect::builder())]),
    )
    .selections([Selection::new("brush", SelectionResolution::Union)])
    .build()
    .unwrap();
    let (mut app, _, _) = app(chart).await;
    let [x, y, width, height] = app.state().plots()[0].rect;
    let middle = [x + width / 2.0, y + height / 2.0];
    send(
        &mut app,
        drag(
            [middle[0] + width * 0.05, middle[1] - height * 0.4],
            [middle[0] + width * 0.3, middle[1] - height * 0.1],
        ),
    )
    .await;
    let clauses = brush(&app);
    assert_eq!(clauses.len(), 1);
    let columns: Vec<String> = (clauses[0].conditions.iter())
        .flat_map(|condition| condition.columns().into_iter().map(str::to_string))
        .collect();
    assert_eq!(columns, ["weight", "mpg"]);
}

/// Under a free height, the chart lays out at the width of the app and at the height that it
/// needs, which the app gives as its content size, whatever the height of the app. Without it, a
/// chart with a plot takes the size of the app and has no content size.
#[tokio::test(flavor = "multi_thread")]
async fn a_free_height_gives_the_height_that_the_chart_needs_as_its_content_size() {
    let build = |free: bool| async move {
        ChartApp::new(scatter(cars(), Vec::new()), cascade(), engine())
            .size(SIZE)
            .free_height(free)
            .build()
            .await
            .unwrap()
            .with_runtime(tokio::runtime::Handle::current())
            .unwrap()
    };
    let fixed = build(false).await;
    assert_eq!(fixed.state().content_size(), None);
    assert!(fixed.state().plots()[0].rect[3] > 300.0);

    let mut free = build(true).await;
    let [width, height] = free.state().content_size().unwrap();
    assert_eq!(width, SIZE[0]);
    // A plot without a size has the height that the styles give it at the width of the app,
    // whatever the height of the app, here above it.
    let styled = free.state().plots()[0].rect[3];
    assert_eq!(styled, 450.0);
    assert!(height > styled && height < styled + 100.0, "{height}");
    // The height of the app does not change the layout, and its width does: the styles give a
    // plot alone in its chart less height in a narrower app.
    let resize = |size| WindowEvent::WindowResize(WindowResizeEvent { size });
    send(&mut free, [resize([SIZE[0], 200.0])]).await;
    assert_eq!(free.state().content_size(), Some([width, height]));
    send(&mut free, [resize([500.0, height])]).await;
    assert_eq!(free.state().plots()[0].rect[3], 300.0);
    assert_eq!(free.state().content_size(), Some([500.0, height - 150.0]));
    send(&mut free, [resize([400.0, height])]).await;
    assert_eq!(free.state().plots()[0].rect[3], 200.0);
}

/// A chart whose plot has a fixed width gives the width that it needs while the app is narrower
/// than it or near it, so a host that scrolls holds the app at that width. The width stays the
/// same once the app has it, and goes away in an app with room.
#[tokio::test(flavor = "multi_thread")]
async fn a_chart_wider_than_the_app_gives_the_width_that_it_needs() {
    let symbols = CartesianLayer::symbol(cars(), SymbolMark::builder().x("weight").y("mpg"));
    let chart = Chart::builder(Plot::cartesian([symbols]).width(400.0))
        .build()
        .unwrap();
    let mut app = ChartApp::new(chart, cascade(), engine())
        .size([320.0, 300.0])
        .free_height(true)
        .build()
        .await
        .unwrap()
        .with_runtime(tokio::runtime::Handle::current())
        .unwrap();
    let needed = app.state().min_width().unwrap();
    assert!(needed > 400.0 && needed < 480.0, "{needed}");
    // The chart lays out at the width of the app, past its right edge.
    assert_eq!(app.state().content_size().unwrap()[0], 320.0);

    let resize = |width: f32| {
        WindowEvent::WindowResize(WindowResizeEvent {
            size: [width, 300.0],
        })
    };
    // At the width that it needs, rounded up, the chart fits, and still needs that width.
    send(&mut app, [resize(needed.ceil())]).await;
    assert_eq!(app.state().min_width(), Some(needed));
    assert_eq!(app.state().content_size().unwrap()[0], needed.ceil());
    send(&mut app, [resize(needed.ceil())]).await;
    assert_eq!(app.state().min_width(), Some(needed));
    // In a narrower app it needs the same width, and in an app with room it needs none.
    send(&mut app, [resize(380.0)]).await;
    assert_eq!(app.state().min_width(), Some(needed));
    send(&mut app, [resize(needed + 60.0)]).await;
    assert_eq!(app.state().min_width(), None);
    // A plot without a size fits every app of the tests.
    let (free, ..) = support::app(scatter(cars(), Vec::new())).await;
    assert_eq!(free.state().min_width(), None);
}

/// The foci that an app reported, in order.
type Foci = Arc<Mutex<Vec<Option<SelectionFocus>>>>;

/// An app of `chart` that records its foci and its changes.
async fn focus_app(chart: Chart, reports: Reports) -> (AvengerApp<ChartAppState>, Foci, Changes) {
    let foci: Foci = Arc::new(Mutex::new(Vec::new()));
    let changes: Changes = Arc::new(Mutex::new(Vec::new()));
    let (heard, changed) = (foci.clone(), changes.clone());
    let app = ChartApp::new(chart, cascade(), engine())
        .size(SIZE)
        .reports(reports)
        .on_focus(move |focus| heard.lock().unwrap().push(focus.cloned()))
        .on_change(move |change| changed.lock().unwrap().push(change.clone()))
        .build()
        .await
        .unwrap()
        .with_runtime(tokio::runtime::Handle::current())
        .unwrap();
    (app, foci, changes)
}

/// Waits past the rest of the pointer that reports a focus, and runs the app's due streams.
async fn rest(app: &mut AvengerApp<ChartAppState>) {
    std::thread::sleep(Duration::from_millis(250));
    app.refresh().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_box_reports_its_focus_where_the_pointer_rests() {
    for (select, cell) in [
        (IntervalSelect::builder(), 1.0),
        (IntervalSelect::builder().cell(10.0), 10.0),
    ] {
        let chart = scatter_of(vec![Select::interval("brush", select).into()], Vec::new());
        let (mut app, foci, _) = focus_app(chart, Reports::Every).await;
        let at = center(&app, 0);
        // A pointer that moves over the plot reports nothing until it rests.
        send(&mut app, [moved(at), moved([at[0] + 5.0, at[1]])]).await;
        assert!(foci.lock().unwrap().is_empty());
        rest(&mut app).await;
        let reported = foci.lock().unwrap().clone();
        let [Some(focused)] = reported.as_slice() else {
            panic!("one focus, and not {reported:?}");
        };
        assert_eq!(focused.selection, "brush");
        let dimensions: Vec<(&str, Option<f64>)> = (focused.dimensions.iter())
            .map(|dimension| {
                let cell = dimension.grid.as_ref().map(|grid| grid.cell);
                (dimension.column.as_str(), cell)
            })
            .collect();
        assert_eq!(dimensions, [("weight", Some(cell)), ("mpg", Some(cell))]);
        // A rest at another place of the plot reports nothing more, and a rest outside every
        // plot reports no focus.
        send(&mut app, [moved([at[0] + 20.0, at[1]])]).await;
        rest(&mut app).await;
        assert_eq!(foci.lock().unwrap().len(), 1);
        send(&mut app, [moved([2.0, 2.0])]).await;
        rest(&mut app).await;
        assert_eq!(foci.lock().unwrap().last(), Some(&None));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_press_reports_its_focus_at_once_and_holds_it_until_its_release() {
    let select = Select::interval("brush", IntervalSelect::builder());
    let chart = scatter_of(vec![select.into()], Vec::new());
    let (mut app, foci, _) = focus_app(chart, Reports::Every).await;
    let at = center(&app, 0);
    send(&mut app, [moved(at), mouse(ElementState::Pressed)]).await;
    assert!(matches!(foci.lock().unwrap().as_slice(), [Some(_)]));
    // The drag leaves the plot and rests outside it, and the focus stays.
    send(&mut app, [moved([at[0] + 40.0, at[1]]), moved([2.0, 2.0])]).await;
    rest(&mut app).await;
    assert_eq!(foci.lock().unwrap().len(), 1);
    // The release outside every plot reports no focus.
    send(&mut app, [mouse(ElementState::Released)]).await;
    assert_eq!(foci.lock().unwrap().last(), Some(&None));
    assert_eq!(foci.lock().unwrap().len(), 2);
    // The box that the drag drew selects the cells of the focus.
    let clauses = brush(&app);
    let focus = foci.lock().unwrap()[0].clone().unwrap().focus().unwrap();
    let state = avenger_selection::SelectionState::new(Resolution::Intersect, clauses);
    assert!(!state.clauses.is_empty());
    assert!(focus.serves(&state));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_box_with_a_cell_of_0_selects_no_cells_and_reports_no_focus() {
    let select = Select::interval("brush", IntervalSelect::builder().cell(0.0));
    let chart = scatter_of(vec![select.into()], Vec::new());
    let (mut app, foci, _) = focus_app(chart, Reports::Every).await;
    let [x, y, width, height] = app.state().plots()[0].rect;
    let from = [x + width * 0.25, y + height * 0.1];
    send(&mut app, drag(from, [x + width * 0.6, y + height * 0.9])).await;
    rest(&mut app).await;
    assert!(foci.lock().unwrap().iter().all(Option::is_none));
    let clauses = brush(&app);
    assert_eq!(clauses.len(), 1);
    assert!(clauses[0]
        .conditions
        .iter()
        .all(|condition| matches!(condition, Condition::Range { cells: None, .. })));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lasso_of_rows_reports_focus_writes_cells_and_round_trips() {
    let select = Select::lasso("brush", LassoSelect::builder());
    let chart = scatter_of(vec![select.into()], Vec::new());
    let (mut app, foci, _) = focus_app(chart, Reports::Every).await;
    let [x, y, w, h] = app.state().plots()[0].rect;
    let path = [
        [x + w * 0.2, y + h * 0.2],
        [x + w * 0.7, y + h * 0.2],
        [x + w * 0.7, y + h * 0.8],
        [x + w * 0.2, y + h * 0.8],
    ];
    let mut events = vec![moved(path[0]), mouse(ElementState::Pressed)];
    for &pt in &path[1..] {
        events.push(moved(pt));
    }
    events.push(moved(path[0]));
    events.push(mouse(ElementState::Released));
    send(&mut app, events).await;

    let focus = foci.lock().unwrap()[0].clone().unwrap().focus().unwrap();
    let clauses = brush(&app);
    assert_eq!(clauses.len(), 1);
    assert!(matches!(
        &clauses[0].conditions[0],
        Condition::Polygon { cells: Some(_), .. }
    ));
    let state = avenger_selection::SelectionState::new(Resolution::Intersect, clauses.clone());
    assert!(focus.serves(&state));

    // Round-trip through the wire format (which drops `cells`) and restore with `with_cells`.
    let wire = avenger_chart_eval::change::clause_to_format(&clauses[0]).unwrap();
    let msg = avenger_chart::ChangeMessage::new(
        avenger_chart::proto::ChartChange::builder()
            .selections([avenger_chart::proto::SelectionClauses::new("brush").clauses([wire])]),
    )
    .unwrap();
    let bytes = msg.to_bytes().unwrap();
    let decoded = avenger_chart::ChangeMessage::from_bytes(bytes).unwrap();
    let lost = avenger_chart_eval::change::clause_from_format(
        &decoded,
        &decoded.message().selections[0].clauses[0],
    )
    .unwrap();
    assert!(matches!(
        &lost.conditions[0],
        Condition::Polygon { cells: None, .. }
    ));
    let restored = focus.with_cells(&[lost]);
    assert!(matches!(
        &restored[0].conditions[0],
        Condition::Polygon { cells: Some(_), .. }
    ));
    assert!(focus.serves(&avenger_selection::SelectionState::new(
        Resolution::Intersect,
        restored
    )));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lasso_with_a_cell_of_0_selects_no_cells_and_reports_no_focus() {
    let select = Select::lasso("brush", LassoSelect::builder().cell(0.0));
    let chart = scatter_of(vec![select.into()], Vec::new());
    let (mut app, foci, _) = focus_app(chart, Reports::Every).await;
    let [x, y, w, h] = app.state().plots()[0].rect;
    send(
        &mut app,
        [
            moved([x + w * 0.2, y + h * 0.2]),
            mouse(ElementState::Pressed),
            moved([x + w * 0.7, y + h * 0.2]),
            moved([x + w * 0.5, y + h * 0.8]),
            mouse(ElementState::Released),
        ],
    )
    .await;
    rest(&mut app).await;
    assert!(foci.lock().unwrap().iter().all(Option::is_none));
    let clauses = brush(&app);
    assert_eq!(clauses.len(), 1);
    assert!(matches!(
        &clauses[0].conditions[0],
        Condition::Polygon { cells: None, .. }
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_point_selection_of_categories_reports_a_focus_that_serves_each_subset() {
    // A box does not select along an axis of categories. A point selection does, and with
    // `toggle`, it holds any subset of the categories.
    let counts = RecordBatch::try_from_iter([
        (
            "origin",
            Arc::new(StringArray::from(vec!["USA", "Europe", "Japan"])) as ArrayRef,
        ),
        ("cars", Arc::new(Float64Array::from(vec![8.0, 6.0, 4.0]))),
    ])
    .unwrap();
    let points = PointSelect::builder().channels([Channel::X]).toggle(true);
    let bars = CartesianLayer::bar(counts.clone(), BarMark::builder().x("origin").y("cars"));
    let chart = Chart::builder(
        Plot::cartesian([bars])
            .id("plot")
            .tools([Select::point("brush", points)]),
    )
    .selections([Selection::new("brush", SelectionResolution::Intersect)])
    .build()
    .unwrap();
    let (mut app, foci, _) = focus_app(chart, Reports::Every).await;
    let first = bar_of(&app, &counts, 0);
    send(&mut app, [moved(first)]).await;
    rest(&mut app).await;
    let focus = foci.lock().unwrap().last().cloned().flatten().unwrap();
    let keys: Vec<(&str, bool)> = (focus.dimensions.iter())
        .map(|dimension| (dimension.column.as_str(), dimension.grid.is_some()))
        .collect();
    assert_eq!(keys, [("origin", false)]);
    let focus = focus.focus().unwrap();
    assert_eq!(
        (focus.selection.as_str(), focus.owner.as_str()),
        ("brush", "plot")
    );
    // The categories that the selection holds, and whether the focus serves its state.
    let held = |app: &AvengerApp<ChartAppState>| -> (Vec<String>, bool) {
        let clauses = brush(app);
        let mut categories = Vec::new();
        for clause in &clauses {
            for condition in &clause.conditions {
                let Condition::Set { values, .. } = condition else {
                    panic!("a set, and not {condition:?}");
                };
                let values = values[0].as_any().downcast_ref::<StringArray>().unwrap();
                categories.extend(values.iter().flatten().map(str::to_string));
            }
        }
        categories.sort();
        let state = avenger_selection::SelectionState::new(Resolution::Intersect, clauses);
        (categories, focus.serves(&state))
    };
    assert_eq!(held(&app), (vec![], true));
    // A click selects one category.
    let click = |at| {
        [
            moved(at),
            mouse(ElementState::Pressed),
            mouse(ElementState::Released),
        ]
    };
    send(&mut app, click(first)).await;
    assert_eq!(held(&app), (vec!["USA".to_string()], true));
    // A click with Shift adds a second, and another removes the first.
    std::thread::sleep(Duration::from_millis(600));
    let second = bar_of(&app, &counts, 1);
    send(&mut app, shift_click(second)).await;
    assert_eq!(
        held(&app),
        (vec!["Europe".to_string(), "USA".to_string()], true)
    );
    std::thread::sleep(Duration::from_millis(600));
    send(&mut app, shift_click(first)).await;
    assert_eq!(held(&app), (vec!["Europe".to_string()], true));
    // The focus stayed the same through the clicks.
    assert_eq!(foci.lock().unwrap().iter().flatten().count(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_navigation_of_a_selection_domain_moves_the_selection() {
    let symbols = CartesianLayer::symbol(
        cars(),
        SymbolMark::builder()
            .x(Encoding::scaled_field("weight")
                .scale(Scale::selection(SelectionDomain::new("brush", Channel::X))))
            .y("mpg"),
    );
    let chart = |id: &str| {
        Chart::builder(
            Plot::cartesian([symbols.clone()])
                .id(id)
                .tools([Navigate::builder().channels([Channel::X])]),
        )
        .selections([Selection::new("brush", SelectionResolution::Union)])
        .build()
    };
    // The clauses of the navigation name the plot by its id.
    let error = chart("").unwrap_err();
    assert!(
        error.to_string().contains(
            "a plot whose navigation moves a scale whose domain reads a selection has an id"
        ),
        "{error}"
    );
    let (mut app, _, changes) = app(chart("plot").unwrap()).await;
    let fitted = domains(&app, 0)[0];
    let at = center(&app, 0);
    send(&mut app, drag(at, [at[0] + 50.0, at[1]])).await;
    app.refresh().await;
    // The pan writes a range of `weight` to the selection, which the domain reads.
    let clauses = brush(&app);
    assert_eq!(clauses.len(), 1);
    assert_ne!(domains(&app, 0)[0], fitted);
    let changes = changes.lock().unwrap();
    assert!(changes
        .iter()
        .any(|change| change.selection("brush").is_some()));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_preferences_of_the_reader_reach_the_app() {
    let (mut app, updates, _) = app(scatter(cars(), navigate())).await;
    assert_eq!(app.state().preferences().color_scheme, ColorScheme::Light);
    let dark = Preferences {
        color_scheme: ColorScheme::Dark,
        ..Default::default()
    };
    updates.set_preferences(dark.clone());
    app.refresh().await;
    assert_eq!(app.state().preferences(), &dark);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_gutter_click_leaves_the_canvas_selection_alone() {
    let ball = CanvasLayer::symbol(
        cars().slice(0, 1),
        SymbolMark::builder().filled(true).size(100.),
    )
    .id("ball")
    .keys(["origin"])
    .tools([Select::point("brush", PointSelect::builder())]);
    let plot = CanvasPlot::new([ball]).options(Canvas::builder().view_box([100., 100.]));
    let chart = Chart::builder(Plot::canvas(plot).width(600.).height(300.))
        .selections([Selection::new("brush", SelectionResolution::Union)])
        .build()
        .unwrap();
    let (mut app, _, _) = app(chart).await;
    let [x, y, _, _] = app.state().plots()[0].rect;
    click_at(&mut app, [x + 300., y + 150.]).await;
    assert_eq!(brush(&app).len(), 1);
    click_at(&mut app, [x + 50., y + 150.]).await;
    assert_eq!(brush(&app).len(), 1);
    click_at(&mut app, [x + 200., y + 150.]).await;
    assert!(brush(&app).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_brush_in_the_margin_starts_at_the_inset_grid_origin() {
    let layer = CartesianLayer::symbol(cars(), SymbolMark::builder().x("weight").y("mpg"));
    let plot = Plot::cartesian(
        CartesianPlot::new([layer]).options(Cartesian::builder().inset_x(7.).inset_y(4.)),
    )
    .id("plot")
    .tools([Select::interval(
        "brush",
        IntervalSelect::builder().cell(10.),
    )]);
    let chart = Chart::builder(plot)
        .selections([Selection::new("brush", SelectionResolution::Union)])
        .build()
        .unwrap();
    let (mut app, _, _) = app(chart).await;
    let [x, y, _, _] = app.state().plots()[0].rect;
    send(&mut app, drag([x + 1., y + 2.], [x + 60., y + 51.])).await;
    let clauses = brush(&app);
    assert_eq!(clauses.len(), 1);
    assert_eq!(clauses[0].conditions.len(), 2);
    for condition in &clauses[0].conditions {
        let avenger_selection::Condition::Range {
            column,
            cells: Some(cells),
            ..
        } = condition
        else {
            panic!()
        };
        assert_eq!(cells.grid.origin, if column == "weight" { 7. } else { 4. });
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pan_tracks_the_full_drag_past_an_inset_margin() {
    let layer = CartesianLayer::symbol(
        cars(),
        SymbolMark::builder()
            .x(Encoding::scaled_field("weight").scale(Scale::explicit([1800., 4800.])))
            .y("mpg"),
    );
    let plot = Plot::cartesian(
        CartesianPlot::new([layer])
            .options(Cartesian::builder().inset_x(7.))
            .no_guides(),
    )
    .id("rail")
    .tools(navigate_x())
    .width(100.);
    let (mut app, _, _) = app(Chart::builder(plot).build().unwrap()).await;
    let [x, y, _, h] = app.state().plots()[0].rect;
    send(
        &mut app,
        drag([x + 50., y + h / 2.], [x + 136., y + h / 2.]),
    )
    .await;
    let [(low, high), _] = domains(&app, 0);
    assert!(
        (low + 1200.).abs() < 1e-5 && (high - 1800.).abs() < 1e-5,
        "{low}..{high}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn offsetting_an_absolute_plot_preserves_the_projection_origin_of_its_brush() {
    use avenger_chart::proto::{Layout, LayoutItem};
    let mut expected = None;
    for dx in [0., -20.] {
        let plot = || {
            Plot::cartesian(
                CartesianPlot::new([CartesianLayer::symbol(
                    cars(),
                    SymbolMark::builder().x("weight").y("mpg"),
                )])
                .no_guides(),
            )
            .width(180.)
            .height(120.)
        };
        let front = plot()
            .id("front")
            .tools([Select::interval("brush", IntervalSelect::builder())]);
        let chart = Chart::builder(
            Layout::builder().children([
                NodeBuilder::from(plot()),
                NodeBuilder::from(front).item(
                    LayoutItem::builder()
                        .position("absolute")
                        .top("0")
                        .left(format!("{dx}px")),
                ),
            ]),
        )
        .selections([Selection::new("brush", SelectionResolution::Union)])
        .build()
        .unwrap();
        let (mut app, _, _) = app(chart).await;
        // Drag from the same visible symbol before and after the offset.
        let front = &app.state().plots()[1];
        let [x, y, _, _] = front.rect;
        let table = cars().slice(1, 1);
        let [px, py] = front
            .coords
            .pixels([table.column(0), table.column(1)])
            .unwrap();
        let start = [x + px.value(0), y + py.value(0)];
        send(&mut app, [moved(start)]).await;
        assert_eq!(app.cursor(), avenger_common::cursor::CursorIcon::Crosshair);
        send(&mut app, drag(start, [x + 150., y + 95.])).await;
        let clauses = brush(&app);
        assert_eq!(clauses.len(), 1);
        let ends: Vec<_> = clauses[0]
            .conditions
            .iter()
            .map(|c| {
                let avenger_selection::Condition::Range { ends, .. } = c else {
                    panic!("expected a range")
                };
                ends.to_data()
            })
            .collect();
        if let Some(first) = expected {
            assert_eq!(ends, first);
        }
        expected = Some(ends);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn tooltip_author_css_styles_tooltip_box() {
    let usa = cars_of(&["USA"]);
    let symbols = CartesianLayer::symbol(usa.clone(), SymbolMark::builder().x("weight").y("mpg"))
        .tools([Tooltip::builder().nearest(true).max_radius(10.0)]);
    let chart = Chart::builder(Plot::cartesian([symbols])).build().unwrap();
    let (mut app, updates, _) = app(chart).await;
    updates.send(ChartUpdate::styles(cascade_with(
        "tooltip { background: #123456; }",
    )));
    app.refresh().await;

    let car = first_car(&app, 0, &usa);
    let changes = app
        .update(&moved(car), avenger_common::time::Instant::now())
        .await;
    assert!(!changes.scenes.contains(&0), "{:?}", changes.scenes);
    fn box_fill(marks: &[SceneMark]) -> Option<[f32; 4]> {
        marks.iter().find_map(|m| match m {
            SceneMark::Path(p) if p.name == "tooltip_box" => match p.fill.value() {
                avenger_common::value::ScalarOrArrayValue::Scalar(
                    avenger_color::ColorOrGradient::Color(c),
                ) => Some(*c),
                _ => None,
            },
            SceneMark::Group(g) => box_fill(&g.marks),
            _ => None,
        })
    }
    let fill = box_fill(tooltip_marks(&app)).expect("tooltip_box path mark");
    assert!(
        (fill[0] - 0x12 as f32 / 255.0).abs() < 0.01
            && (fill[1] - 0x34 as f32 / 255.0).abs() < 0.01
            && (fill[2] - 0x56 as f32 / 255.0).abs() < 0.01,
        "{fill:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn tooltip_resolves_selection_field_and_detail_aliases_and_titles() {
    let table = RecordBatch::try_from_iter([
        (
            "x",
            Arc::new(Float64Array::from(vec![1.0, 2.0])) as arrow::array::ArrayRef,
        ),
        ("y", Arc::new(Float64Array::from(vec![10.0, 20.0]))),
        ("color", Arc::new(StringArray::from(vec!["AA", "UA"]))),
        (
            "__detail_x",
            Arc::new(StringArray::from(vec!["tail-1", "tail-2"])),
        ),
    ])
    .unwrap();
    let symbols = CartesianLayer::symbol(
        table.clone(),
        SymbolMark::builder()
            .x(Encoding::scaled_field("x").selection_field("dep_time"))
            .y("y")
            .color(Encoding::scaled_field("color").selection_field("carrier")),
    )
    .detail([
        avenger_chart::proto::DetailField {
            column: "color".into(),
            field: "carrier".into(),
            title: None,
        },
        avenger_chart::proto::DetailField {
            column: "__detail_x".into(),
            field: "x".into(),
            title: Some("Tail Number".into()),
        },
    ])
    .tools([Tooltip::builder().nearest(true).max_radius(15.0)]);
    let chart = Chart::builder(Plot::cartesian([symbols])).build().unwrap();
    let (mut app, _, _) = app(chart).await;
    let plot = &app.state().plots()[0];
    let x = table.column_by_name("x").unwrap().slice(0, 1);
    let y = table.column_by_name("y").unwrap().slice(0, 1);
    let [px, py] = plot.coords.pixels([&x, &y]).unwrap();
    let pt = [plot.rect[0] + px.value(0), plot.rect[1] + py.value(0)];
    send(&mut app, [moved(pt)]).await;
    let texts = tooltip_texts(&app);
    assert!(texts.iter().any(|t| t == "dep_time"), "{texts:?}");
    assert!(
        texts.iter().filter(|t| t.as_str() == "carrier").count() == 1,
        "overlapping detail carrier should appear once: {texts:?}"
    );
    assert!(texts.iter().any(|t| t == "Tail Number"), "{texts:?}");
    assert!(texts.iter().any(|t| t == "tail-1"), "{texts:?}");
    assert!(
        !texts.iter().any(|t| t == "__detail_x"),
        "internal disambiguated name must not leak: {texts:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn tooltip_content_captures_resolve_selection_field_and_detail_aliases() {
    let table = RecordBatch::try_from_iter([
        (
            "x",
            Arc::new(Float64Array::from(vec![1.0, 2.0])) as arrow::array::ArrayRef,
        ),
        ("y", Arc::new(Float64Array::from(vec![10.0, 20.0]))),
        (
            "__detail_x",
            Arc::new(StringArray::from(vec!["tail-1", "tail-2"])),
        ),
    ])
    .unwrap();
    let symbols = CartesianLayer::symbol(
        table.clone(),
        SymbolMark::builder()
            .x(Encoding::scaled_field("x").selection_field("dep_time"))
            .y("y"),
    )
    .detail([avenger_chart::proto::DetailField {
        column: "__detail_x".into(),
        field: "tail".into(),
        title: None,
    }])
    .tools([Tooltip::builder().nearest(true).max_radius(15.0).content(
        avenger_chart::proto::TooltipContent {
            slot: 0,
            captures: vec![
                avenger_chart::proto::TooltipCapture {
                    column: "dep_time".into(),
                    param: "$__tooltip_0_0".into(),
                    internal: false,
                },
                avenger_chart::proto::TooltipCapture {
                    column: "tail".into(),
                    param: "$__tooltip_0_1".into(),
                    internal: false,
                },
            ],
        },
    )]);
    let chart = Chart::builder(Plot::cartesian([symbols])).build().unwrap();
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let captured = requests.clone();
    let mut app = avenger_chart_app::ChartApp::new(chart, cascade(), engine())
        .size(SIZE)
        .on_tooltip_request(move |req| {
            if let Some(req) = req {
                captured.lock().unwrap().push(req);
            }
        })
        .build()
        .await
        .unwrap();
    app.refresh().await;
    let plot = &app.state().plots()[0];
    let x = table.column_by_name("x").unwrap().slice(0, 1);
    let y = table.column_by_name("y").unwrap().slice(0, 1);
    let [px, py] = plot.coords.pixels([&x, &y]).unwrap();
    let pt = [plot.rect[0] + px.value(0), plot.rect[1] + py.value(0)];
    send(&mut app, [moved(pt)]).await;
    let reqs = requests.lock().unwrap();
    assert_eq!(reqs.len(), 1, "expected one custom tooltip request");
    let params: std::collections::HashMap<_, _> = reqs[0]
        .params
        .iter()
        .map(|(k, v)| (k.as_str(), v))
        .collect();
    let dep = params
        .get("__tooltip_0_0")
        .expect("aliased selection_field capture")
        .as_any()
        .downcast_ref::<Float64Array>()
        .unwrap();
    assert_eq!(dep.value(0), 1.0);
    let tail = params
        .get("__tooltip_0_1")
        .expect("aliased DetailField capture")
        .as_any()
        .downcast_ref::<StringArray>()
        .unwrap();
    assert_eq!(tail.value(0), "tail-1");
}

#[tokio::test(flavor = "multi_thread")]
async fn navigate_selection_syncs_mount_pan_resize_home_and_skips_noop_reinstall() {
    let vp_of = |app: &AvengerApp<ChartAppState>| {
        app.state().evaluator().selections()["vp"].clauses.clone()
    };
    let make_chart = |channels: &[Channel], throttle: u32, with_box_mode: bool| {
        let symbols = CartesianLayer::symbol(cars(), SymbolMark::builder().x("weight").y("mpg"));
        let mut nav = Navigate::builder().selection("vp").throttle(throttle);
        if !channels.is_empty() {
            nav = nav.channels(channels.to_vec());
        }
        let mut tools: Vec<ToolBuilder> = Vec::new();
        let mut modes = Vec::new();
        if with_box_mode {
            nav = nav.modes(["pan"]);
            tools.push(
                Select::interval("vp", IntervalSelect::builder())
                    .modes(["box"])
                    .into(),
            );
            modes.push(Mode::new("pan").group("drag"));
            modes.push(Mode::new("box").group("drag"));
        }
        tools.push(nav.into());
        Chart::builder(Plot::cartesian([symbols]).id("plot").tools(tools))
            .selections([Selection::new("vp", SelectionResolution::Intersect)])
            .modes(modes)
            .build()
            .unwrap()
    };

    // 1. Mount syncs both axes with settled=true, pan updates &vp, reinstall with same view
    //    emits zero spurious selection changes, resize syncs, and double-click home restores.
    use avenger_common::time::Instant;

    let chart = make_chart(&[], 0, false);
    let (mut base_app, updates, changes) = app(chart.clone()).await;
    let home = domains(&base_app, 0);
    let clauses = vp_of(&base_app);
    assert_eq!(clauses.len(), 1);
    assert_eq!(clauses[0].conditions.len(), 2);
    assert!(changes
        .lock()
        .unwrap()
        .iter()
        .any(|c| c.settled && c.selection("vp").is_some()));

    // Reinstalling an identical chart with preserved view emits zero new vp changes.
    changes.lock().unwrap().clear();
    updates.send(ChartUpdate::new(chart));
    tokio::task::block_in_place(|| updates.settle(Instant::now() + Duration::from_secs(5)));
    base_app.refresh().await;
    assert!(
        changes.lock().unwrap().is_empty(),
        "expected no spurious change on identical reinstall, got {:?}",
        *changes.lock().unwrap()
    );

    // Drag pan writes updated ranges and settles.
    let at = center(&base_app, 0);
    send(&mut base_app, drag(at, [at[0] + 60.0, at[1] + 20.0])).await;
    let panned = domains(&base_app, 0);
    assert_ne!(panned, home);
    let panned_clauses = vp_of(&base_app);
    assert_eq!(panned_clauses.len(), 1);
    assert!(changes
        .lock()
        .unwrap()
        .iter()
        .any(|c| c.selection("vp").is_some() && !c.settled));
    assert!(changes
        .lock()
        .unwrap()
        .iter()
        .any(|c| c.settled && !c.domains.is_empty()));

    // Resize keeps the panned domain and does not emit a spurious vp report.
    changes.lock().unwrap().clear();
    send(
        &mut base_app,
        [WindowEvent::WindowResize(WindowResizeEvent {
            size: [600.0, 300.0],
        })],
    )
    .await;
    // Double-click restores fitted home viewport and syncs vp back to home.
    std::thread::sleep(Duration::from_millis(600));
    let at = center(&base_app, 0);
    send(&mut base_app, double_click(at)).await;
    base_app.refresh().await;
    assert_eq!(domains(&base_app, 0), home);
    let restored = &vp_of(&base_app)[0].conditions;
    for (dim, cond) in restored.iter().enumerate() {
        let Condition::Range { ends, .. } = cond else {
            panic!("expected Range condition, got {cond:?}");
        };
        let arr = ends.as_any().downcast_ref::<Float64Array>().unwrap();
        assert!((arr.value(0) - home[dim].0.min(home[dim].1)).abs() < 1e-6);
        assert!((arr.value(1) - home[dim].0.max(home[dim].1)).abs() < 1e-6);
    }

    // 2. channels => [X] writes only x.
    let (x_app, _, _) = app(make_chart(&[Channel::X], 20, false)).await;
    let x_conds = &vp_of(&x_app)[0].conditions;
    assert_eq!(x_conds.len(), 1);
    assert_eq!(x_conds[0].columns(), ["weight"]);

    // 3. Disjoint mode switching: switching to box mode does not clobber box's clause;
    //    switching back to pan mode re-syncs the current viewport.
    let (mut m_app, m_updates, _) = app(make_chart(&[], 0, true)).await;
    m_updates.set_mode("box", true);
    m_app.refresh().await;
    let [px, py, pw, ph] = m_app.state().plots()[0].rect;
    send(
        &mut m_app,
        drag(
            [px + pw * 0.3, py + ph * 0.3],
            [px + pw * 0.5, py + ph * 0.5],
        ),
    )
    .await;
    let box_clause = vp_of(&m_app);
    assert_eq!(box_clause.len(), 1);
    m_updates.set_mode("pan", true);
    m_app.refresh().await;
    let pan_clause = vp_of(&m_app);
    assert_eq!(pan_clause.len(), 1);
    let Condition::Range { ends: box_x, .. } = &box_clause[0].conditions[0] else {
        panic!("expected Range");
    };
    let Condition::Range { ends: pan_x, .. } = &pan_clause[0].conditions[0] else {
        panic!("expected Range");
    };
    assert_ne!(box_x.to_data(), pan_x.to_data());

    // 4. Throttle suppresses rapid mid-gesture reports and settle flushes the final viewport.
    let (mut t_app, _, t_changes) = app(make_chart(&[], 5_000, false)).await;
    t_changes.lock().unwrap().clear();
    let at = center(&t_app, 0);
    let t0 = Instant::now() + Duration::from_secs(6);
    let _ = t_app.update(&moved(at), t0).await;
    t_app
        .update(
            &mouse(ElementState::Pressed),
            t0 + Duration::from_millis(10),
        )
        .await;
    t_app
        .update(
            &moved([at[0] + 20.0, at[1]]),
            t0 + Duration::from_millis(20),
        )
        .await;
    t_app
        .update(
            &moved([at[0] + 40.0, at[1]]),
            t0 + Duration::from_millis(30),
        )
        .await;
    let mid_reports = t_changes
        .lock()
        .unwrap()
        .iter()
        .filter(|c| c.selection("vp").is_some())
        .count();
    assert_eq!(
        mid_reports, 1,
        "expected 5000ms throttle to hold second move"
    );
    t_app
        .update(
            &mouse(ElementState::Released),
            t0 + Duration::from_millis(40),
        )
        .await;
    assert!(t_changes
        .lock()
        .unwrap()
        .iter()
        .any(|c| c.settled && c.selection("vp").is_some()));

    // 5. Same-chart conditional restyle reading `vp` reflects the mounted viewport on first build.
    let driver = Plot::cartesian([CartesianLayer::symbol(
        cars(),
        SymbolMark::builder().x("weight").y("mpg"),
    )])
    .id("driver")
    .tools([Navigate::builder().selection("vp").throttle(0)]);
    let follower_fill =
        Encoding::direct_value("lightgray").conditional([ConditionalValue::direct_value(
            Predicate::selected("vp"),
            "crimson",
        )]);
    let follower = Plot::cartesian([CartesianLayer::symbol(
        cars(),
        SymbolMark::builder()
            .x("weight")
            .y("mpg")
            .fill(follower_fill),
    )])
    .id("follower");
    let restyle_chart = Chart::builder(Concat::new(Direction::Row).children([driver, follower]))
        .selections([Selection::new("vp", SelectionResolution::Intersect)])
        .build()
        .unwrap();
    let (restyle_app, _, _) = app(restyle_chart).await;
    fn has_crimson(marks: &[SceneMark]) -> bool {
        use avenger_color::ColorOrGradient;
        marks.iter().any(|mark| match mark {
            SceneMark::Group(g) => has_crimson(&g.marks),
            SceneMark::Symbol(s) => s.fill.as_iter(s.fill.len(), None).any(|fill| {
                matches!(
                    fill,
                    &ColorOrGradient::Color([r, g, b, _]) if r > 0.8 && g < 0.2 && b < 0.3
                )
            }),
            _ => false,
        })
    }
    assert!(
        has_crimson(&restyle_app.scenes()[0].marks),
        "expected mounted vp selection restyle to paint crimson on initial build"
    );
}
