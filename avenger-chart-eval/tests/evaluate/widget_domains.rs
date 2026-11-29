//! The domains of widgets: a summary domain fits by its fit fields as the domain of a scale does,
//! and a slider or a range slider runs over dates and timestamps.

use std::sync::Arc;

use arrow::array::{
    Array, ArrayRef, AsArray, Date32Array, DurationMillisecondArray, DurationSecondArray,
    Float64Array, RecordBatch, StringArray, StructArray, TimestampMicrosecondArray,
    TimestampMillisecondArray,
};
use arrow::compute::cast;
use arrow::datatypes::{DataType, Field, Float64Type, TimeUnit};
use avenger_chart::prelude::*;
use avenger_chart_eval::{
    ChartEvaluator, EvalWarning, EvaluatedWidget, ScaleIdentity, WidgetSpec, WidgetValue, Written,
};
use avenger_scales::scales::domain_summary::{
    DomainOptions, DomainPin as ScalePin, Extents, IntervalOptions,
};
use avenger_selection::Condition as StateCondition;

use crate::support::*;

/// A summary of the values of `column` of `table`, which the renderer fits by its fit fields.
fn summary_of(table: &RecordBatch, column: &str) -> WidgetSummaryDomainBuilder {
    WidgetSummaryDomain::new(Value::list(table.column_by_name(column).unwrap().clone()))
}

/// A summary of the weights of the cars.
fn weights() -> WidgetSummaryDomainBuilder {
    summary_of(&cars(), "weight")
}

/// A summary of the origins of the cars.
fn car_origins() -> WidgetSummaryDomainBuilder {
    summary_of(&cars(), "origin")
}

/// A summary of the dates of the series.
fn series_dates() -> WidgetSummaryDomainBuilder {
    summary_of(&series(), "date")
}

/// A plot of the symbols of `table` by `x` and `y`, colored by `color`, which declares `widgets`,
/// in a chart with the selection `filter`.
fn chart_of(
    table: RecordBatch,
    [x, y]: [&str; 2],
    color: Option<EncodingBuilder>,
    widgets: Vec<WidgetBuilder>,
) -> Chart {
    let mark = SymbolMark::builder().x(x).y(y);
    let mark = match color {
        Some(color) => mark.color(color),
        None => mark,
    };
    let symbols = CartesianLayer::symbol(table, mark);
    Chart::builder(Plot::cartesian([symbols]).widgets(widgets))
        .number_format_syntax("d3")
        .datetime_format_syntax("d3")
        .selections([Selection::new("filter", SelectionResolution::Intersect)])
        .build()
        .unwrap()
}

/// The widgets of an evaluation of `chart` at 480 by 360, with its evaluator and its warnings.
fn widgets_of(chart: &Chart) -> (ChartEvaluator, Vec<EvaluatedWidget>, Vec<EvalWarning>) {
    let mut evaluator = evaluator(chart);
    let evaluated = evaluator.evaluate(&host([480.0, 360.0])).unwrap();
    (evaluator, evaluated.widgets, evaluated.warnings)
}

/// The domain of the color scale of the last evaluation of `evaluator`.
fn color_domain(evaluator: &ChartEvaluator) -> ArrayRef {
    let scales = evaluator.scales();
    let color = scales.iter().find(|scale| {
        matches!(
            &scale.identity,
            ScaleIdentity::Plot {
                channel: Channel::Color,
                ..
            } | ScaleIdentity::Family {
                channel: Channel::Color,
                ..
            }
        )
    });
    color.expect("a color scale").scale.config.domain.clone()
}

/// The numbers of `values`: the numbers themselves, or the whole numbers that hold dates and
/// timestamps.
fn numbers_of(values: &ArrayRef) -> Vec<f64> {
    let numbers = cast(values, &DataType::Float64)
        .or_else(|_| cast(&cast(values, &DataType::Int64)?, &DataType::Float64))
        .unwrap();
    numbers
        .as_primitive::<Float64Type>()
        .values()
        .iter()
        .copied()
        .collect()
}

/// The extent of a slider or a range slider.
#[track_caller]
fn extent(widget: &EvaluatedWidget) -> [f64; 2] {
    match &widget.spec {
        WidgetSpec::Slider { domain, .. } | WidgetSpec::RangeSlider { domain, .. } => *domain,
        spec => panic!("a slider: {spec:?}"),
    }
}

/// The labels of the items of a radio group or a check box list.
#[track_caller]
fn labels(widget: &EvaluatedWidget) -> Vec<String> {
    match &widget.spec {
        WidgetSpec::Radio { labels, .. } | WidgetSpec::Checkboxes { labels, .. } => labels.clone(),
        spec => panic!("a radio group or a check box list: {spec:?}"),
    }
}

/// The extent of a slider of the weights of the cars whose summary domain is `domain`, and the
/// domain of a linear color scale of the weights with the fit fields of `scale`.
#[track_caller]
fn weight_extents(domain: WidgetSummaryDomainBuilder, scale: ScaleBuilder) -> ([f64; 2], Vec<f64>) {
    let slider = Widget::slider(
        SliderWidget::new(
            SelectionTarget::new("filter", "weight"),
            WidgetDomain::summary(domain),
        )
        .comparison(SliderComparison::AtLeast),
    );
    let color = Encoding::scaled_field("weight").scale(scale.linear(LinearScale::builder()));
    let chart = chart_of(cars(), ["weight", "mpg"], Some(color), vec![slider]);
    let (evaluator, widgets, warnings) = widgets_of(&chart);
    assert!(warnings.is_empty(), "{warnings:#?}");
    (extent(&widgets[0]), numbers_of(&color_domain(&evaluator)))
}

/// The weights of the cars run from 1800 to 4790. Without fit fields, the extent of a slider is
/// the extent of the values, and `zero` holds zero, as a linear scale fits them.
#[test]
fn a_slider_without_fit_fields_runs_over_the_extent_of_its_values() {
    let (slider, scale) = weight_extents(weights(), Scale::builder());
    assert_eq!(slider, [1800.0, 4790.0]);
    assert_eq!(slider.to_vec(), scale);
    let (slider, scale) = weight_extents(weights().zero(true), Scale::builder().zero(true));
    assert_eq!(slider, [0.0, 4790.0]);
    assert_eq!(slider.to_vec(), scale);
}

#[test]
fn nice_rounds_the_ends_of_a_slider_as_a_scale_rounds_its_domain() {
    let (slider, scale) = weight_extents(weights().enabled(true), Scale::builder().enabled(true));
    assert_eq!(slider, [1800.0, 4800.0]);
    assert_eq!(slider.to_vec(), scale);
    // `false` leaves the extent of the values.
    let (slider, _) = weight_extents(weights().enabled(false), Scale::builder().enabled(false));
    assert_eq!(slider, [1800.0, 4790.0]);
}

#[test]
fn nice_count_rounds_the_ends_of_a_slider_to_the_values_of_its_count() {
    let (slider, scale) =
        weight_extents(weights().nice_count(2.0), Scale::builder().nice_count(2.0));
    assert_eq!(slider, [0.0, 6000.0]);
    assert_eq!(slider.to_vec(), scale);
    // A nice end at zero has no sign, so a readout shows none.
    assert!(slider[0].is_sign_positive());
}

#[test]
fn pin_holds_a_value_of_the_extent_of_a_slider() {
    let pin = |value: f64, position| DomainPin::new(value, position);
    let pins = [
        (PinPosition::Low, 1000.0, [1000.0, 4790.0]),
        (PinPosition::High, 6000.0, [1800.0, 6000.0]),
        // A pinned middle takes the narrowest extent that is symmetric about it.
        (PinPosition::Mid, 3000.0, [1210.0, 4790.0]),
    ];
    for (position, value, expected) in pins {
        let (slider, scale) = weight_extents(
            weights().pin(pin(value, position)),
            Scale::builder().pin(pin(value, position)),
        );
        let close =
            (slider.iter().zip(&expected)).all(|(end, expected)| (end - expected).abs() < 1e-9);
        assert!(close, "{position:?}: {slider:?}");
        assert_eq!(slider.to_vec(), scale, "{position:?}");
    }
    // The free end of a pinned fit is nice.
    let (slider, scale) = weight_extents(
        weights().pin(pin(1000.0, PinPosition::Low)).enabled(true),
        Scale::builder()
            .pin(pin(1000.0, PinPosition::Low))
            .enabled(true),
    );
    assert_eq!(slider, [1000.0, 5000.0]);
    assert_eq!(slider.to_vec(), scale);
}

/// A slider whose summary holds no values runs over its `domain_empty`, as a scale without values
/// takes it, and does not draw without one.
#[test]
fn domain_empty_is_the_extent_of_a_slider_without_values() {
    let chart = |domain: WidgetSummaryDomainBuilder, scale: ScaleBuilder| {
        let slider = Widget::slider(
            SliderWidget::new(
                SelectionTarget::new("filter", "weight"),
                WidgetDomain::summary(domain),
            )
            .comparison(SliderComparison::AtLeast),
        );
        let color = Encoding::scaled_field("weight").scale(scale.linear(LinearScale::builder()));
        chart_of(
            cars().slice(0, 0),
            ["weight", "mpg"],
            Some(color),
            vec![slider],
        )
    };
    let empty = || vec![10.0, 90.0];
    let no_weights = || summary_of(&cars().slice(0, 0), "weight");
    let (evaluator, widgets, warnings) = widgets_of(&chart(
        no_weights().domain_empty(empty()),
        Scale::builder().domain_empty(empty()),
    ));
    assert!(warnings.is_empty(), "{warnings:#?}");
    assert_eq!(extent(&widgets[0]), [10.0, 90.0]);
    assert_eq!(numbers_of(&color_domain(&evaluator)), [10.0, 90.0]);

    let (_, widgets, warnings) = widgets_of(&chart(no_weights(), Scale::builder()));
    assert!(widgets.is_empty(), "{widgets:#?}");
    assert!(
        matches!(&warnings[..], [EvalWarning::NotDrawn { reason, .. }]
            if reason.contains("holds no values")),
        "{warnings:#?}"
    );
}

/// The items of a radio group or a check box list of the origins of the cars whose summary domain
/// is `domain`, and the domain of an ordinal color scale of the origins with the fit fields of
/// `scale`.
#[track_caller]
fn origin_items(
    domain: WidgetSummaryDomainBuilder,
    scale: ScaleBuilder,
) -> (Vec<String>, Vec<String>) {
    let radio = Widget::radio(RadioWidget::new(
        SelectionTarget::new("filter", "origin"),
        WidgetDomain::summary(domain),
    ));
    let color = Encoding::scaled_field("origin").scale(scale.ordinal(OrdinalScale::builder()));
    let chart = chart_of(cars(), ["weight", "mpg"], Some(color), vec![radio]);
    let (evaluator, widgets, warnings) = widgets_of(&chart);
    assert!(warnings.is_empty(), "{warnings:#?}");
    let categories = color_domain(&evaluator);
    let categories = categories.as_string::<i32>().iter().flatten();
    (
        labels(&widgets[0]),
        categories.map(str::to_string).collect(),
    )
}

#[test]
fn sort_orders_the_items_as_a_scale_orders_its_categories() {
    let (items, scale) = origin_items(car_origins(), Scale::builder());
    assert_eq!(items, ["Europe", "Japan", "USA"]);
    assert_eq!(items, scale);
    let (items, scale) = origin_items(
        car_origins().direction(CategorySort::Ascending),
        Scale::builder().direction(CategorySort::Ascending),
    );
    assert_eq!(items, ["Europe", "Japan", "USA"]);
    assert_eq!(items, scale);
    let (items, scale) = origin_items(
        car_origins().direction(CategorySort::Descending),
        Scale::builder().direction(CategorySort::Descending),
    );
    assert_eq!(items, ["USA", "Japan", "Europe"]);
    assert_eq!(items, scale);
}

/// The preferred items that the values hold come first, in the order of the list, before the other
/// items, ascending. A preferred item without values is no item.
#[test]
fn preferred_items_come_first_in_their_order() {
    let preferred = || vec!["USA", "Mars", "Europe"];
    let (items, scale) = origin_items(
        car_origins().preferred(preferred()),
        Scale::builder().preferred(preferred()),
    );
    assert_eq!(items, ["USA", "Europe", "Japan"]);
    assert_eq!(items, scale);
}

/// A summary domain fits its values by its fit fields, and an explicit domain takes no fit. A null
/// is no item, in any order.
#[test]
fn a_summary_domain_fits_its_values_by_its_fit_fields() {
    let slider = |key: &str, domain: WidgetDomainBuilder| {
        Widget::range_slider(RangeSliderWidget::new(
            SelectionTarget::new("filter", "weight"),
            domain,
        ))
        .key(key)
    };
    let boxes = |key: &str, domain: WidgetDomainBuilder| {
        Widget::checkboxes(CheckboxesWidget::new(
            SelectionTarget::new("filter", "origin"),
            domain,
        ))
        .key(key)
    };
    let summary = |values: Vec<f64>| WidgetSummaryDomain::new(values);
    let origins = || {
        let origins = vec![Some("b"), None, Some("c"), Some("a"), Some("b")];
        WidgetSummaryDomain::new(Value::list(Arc::new(StringArray::from(origins))))
    };
    let widgets = vec![
        slider(
            "plain",
            WidgetDomain::summary(summary(vec![88.0, 12.0, 40.0])),
        ),
        slider(
            "nice",
            WidgetDomain::summary(summary(vec![88.0, 12.0]).enabled(true)),
        ),
        slider(
            "pinned",
            WidgetDomain::summary(
                summary(vec![88.0, 12.0]).pin(DomainPin::new(0.0, PinPosition::Low)),
            ),
        ),
        slider(
            "empty",
            WidgetDomain::summary(summary(Vec::new()).domain_empty(vec![0.0, 1.0])),
        ),
        // Values that coincide take a span about them, as a linear scale spreads them.
        slider("single", WidgetDomain::summary(summary(vec![50.0, 50.0]))),
        slider("explicit", WidgetDomain::explicit(vec![12.0, 88.0])),
        boxes("ascending", WidgetDomain::summary(origins())),
        boxes(
            "descending",
            WidgetDomain::summary(origins().direction(CategorySort::Descending)),
        ),
        boxes(
            "preferred",
            WidgetDomain::summary(origins().preferred(vec!["c", "z", "a"])),
        ),
        boxes("listed", WidgetDomain::explicit(vec!["c", "a", "b"])),
    ];
    let column = Concat::new(Direction::Column).children(
        widgets
            .into_iter()
            .map(|widget| NodeBuilder::from(WidgetNode::new(widget))),
    );
    let chart = Chart::builder(column)
        .selections([Selection::new("filter", SelectionResolution::Intersect)])
        .build()
        .unwrap();
    let (_, widgets, warnings) = widgets_of(&chart);
    assert!(warnings.is_empty(), "{warnings:#?}");
    let widget = |key: &str| {
        (widgets.iter().find(|widget| widget.key == key)).unwrap_or_else(|| panic!("`{key}`"))
    };
    assert_eq!(extent(widget("plain")), [12.0, 88.0]);
    assert_eq!(extent(widget("nice")), [10.0, 90.0]);
    assert_eq!(extent(widget("pinned")), [0.0, 88.0]);
    assert_eq!(extent(widget("empty")), [0.0, 1.0]);
    assert_eq!(extent(widget("single")), [47.5, 52.5]);
    assert_eq!(extent(widget("explicit")), [12.0, 88.0]);
    assert_eq!(labels(widget("ascending")), ["a", "b", "c"]);
    assert_eq!(labels(widget("descending")), ["c", "b", "a"]);
    assert_eq!(labels(widget("preferred")), ["c", "a", "b"]);
    assert_eq!(labels(widget("listed")), ["c", "a", "b"]);
}

// ---------------------------------------------------------------------------------------------
// Dates and timestamps

/// The days from the epoch of the first date of the series, the first of January of 2020, and of
/// their last date, 330 days later.
const FIRST_DAY: i32 = 18262;
const LAST_DAY: i32 = FIRST_DAY + 330;

const DAY_MS: i64 = 86_400_000;

fn days(days: &[i32]) -> ArrayRef {
    Arc::new(Date32Array::from(days.to_vec()))
}

/// A step of `milliseconds`, as a producer writes the step of a slider over dates or timestamps.
fn step_of(milliseconds: i64) -> Value {
    Value::scalar(Arc::new(DurationMillisecondArray::from(vec![milliseconds])))
}

/// A slider of the dates of the series, which selects the rows at or after its date.
fn date_slider(domain: WidgetSummaryDomainBuilder) -> SliderWidgetBuilder {
    SliderWidget::new(
        SelectionTarget::new("filter", "date"),
        WidgetDomain::summary(domain),
    )
    .comparison(SliderComparison::AtLeast)
}

/// The series by date and value with `widgets`, colored by `color`.
fn series_with(color: Option<EncodingBuilder>, widgets: Vec<WidgetBuilder>) -> Chart {
    chart_of(series(), ["date", "value"], color, widgets)
}

/// The extent of a slider of the dates of the series whose summary domain is `domain`, and the
/// domain
/// that a time scale of avenger-scales fits from the dates with `options`, in days.
#[track_caller]
fn date_extents(
    domain: WidgetSummaryDomainBuilder,
    options: IntervalOptions,
) -> ([f64; 2], Vec<f64>) {
    let chart = series_with(None, vec![Widget::slider(date_slider(domain))]);
    let (_, widgets, warnings) = widgets_of(&chart);
    assert!(warnings.is_empty(), "{warnings:#?}");
    let dates = series().column_by_name("date").unwrap().clone();
    let scale = avenger_scales::scales::time::TimeScale::unfitted((0.0, 1.0), dates.data_type());
    let summary = scale.summarize(&dates, Extents::None).unwrap();
    let fitted = scale
        .fit_domain(&DomainOptions::Interval(options), &summary)
        .unwrap();
    let domain = fitted.config.domain;
    assert_eq!(domain.data_type(), &DataType::Date32);
    (extent(&widgets[0]), numbers_of(&domain))
}

/// A slider over dates runs over the days of the domain that a time scale fits, with the pin of
/// its fit fields.
#[test]
fn a_slider_over_dates_fits_its_extent_as_a_time_scale_fits_its_domain() {
    let (first, last) = (f64::from(FIRST_DAY), f64::from(LAST_DAY));
    let (slider, scale) = date_extents(series_dates(), IntervalOptions::default());
    assert_eq!(slider, [first, last]);
    assert_eq!(slider.to_vec(), scale);

    let pinned = days(&[FIRST_DAY - 62]);
    let pin = DomainPin::new(Value::scalar(pinned.clone()), PinPosition::Low);
    let options = IntervalOptions {
        pin: Some(ScalePin::Low(pinned)),
        ..Default::default()
    };
    let (slider, scale) = date_extents(series_dates().pin(pin), options);
    assert_eq!(slider, [first - 62.0, last]);
    assert_eq!(slider.to_vec(), scale);

    // The type of the slider's values is the type of the values of its domain.
    let chart = series_with(None, vec![Widget::slider(date_slider(series_dates()))]);
    let (_, widgets, _) = widgets_of(&chart);
    let WidgetSpec::Slider { data_type, .. } = &widgets[0].spec else {
        panic!("a slider");
    };
    assert_eq!(data_type, &DataType::Date32);
}

/// A slider over dates whose summary holds no values runs over the dates of its `domain_empty`.
#[test]
fn domain_empty_is_the_extent_of_a_slider_over_dates_without_values() {
    let empty = Value::list(days(&[FIRST_DAY, FIRST_DAY + 31]));
    let no_dates = summary_of(&series().slice(0, 0), "date");
    let slider = Widget::slider(date_slider(no_dates.domain_empty(empty)));
    let chart = chart_of(series().slice(0, 0), ["date", "value"], None, vec![slider]);
    let (_, widgets, warnings) = widgets_of(&chart);
    assert!(warnings.is_empty(), "{warnings:#?}");
    assert_eq!(
        extent(&widgets[0]),
        [f64::from(FIRST_DAY), f64::from(FIRST_DAY + 31)]
    );
}

/// A time scale fits no nice ends and no zero, so a slider over dates that asks for them does not
/// draw, with the reason of the scale.
#[test]
fn a_slider_over_dates_with_nice_or_zero_does_not_draw() {
    let nice = IntervalOptions {
        nice: Some(10.0),
        ..Default::default()
    };
    let zero = IntervalOptions {
        zero: true,
        ..Default::default()
    };
    let fits = [
        (series_dates().enabled(true), nice),
        (series_dates().zero(true), zero),
    ];
    for (domain, options) in fits {
        // The error of a time scale of avenger-scales that fits the dates with the same options.
        let dates = series().column_by_name("date").unwrap().clone();
        let scale =
            avenger_scales::scales::time::TimeScale::unfitted((0.0, 1.0), dates.data_type());
        let summary = scale.summarize(&dates, Extents::None).unwrap();
        let error = scale
            .fit_domain(&DomainOptions::Interval(options), &summary)
            .expect_err("a time scale fits no nice ends and no zero")
            .to_string();
        assert!(error.contains("time scales do not support"), "{error}");

        let chart = series_with(None, vec![Widget::slider(date_slider(domain))]);
        let (_, widgets, warnings) = widgets_of(&chart);
        assert!(widgets.is_empty(), "{widgets:#?}");
        assert!(
            matches!(&warnings[..], [EvalWarning::NotDrawn { reason, .. }]
                if reason.contains(&error)),
            "{warnings:#?}"
        );
    }
}

/// The step of a slider over dates is a duration of any unit, in the days of the dates: the
/// nearest whole count of days, and one day at the least.
#[test]
fn the_step_of_a_slider_over_dates_is_a_duration_in_days() {
    let step = |step: Value| {
        let slider = Widget::slider(date_slider(series_dates()).step(step));
        let (_, widgets, warnings) = widgets_of(&series_with(None, vec![slider]));
        assert!(warnings.is_empty(), "{warnings:#?}");
        let WidgetSpec::Slider { step, .. } = &widgets[0].spec else {
            panic!("a slider");
        };
        *step
    };
    assert_eq!(step(step_of(7 * DAY_MS)), Some(7.0));
    let seconds = DurationSecondArray::from(vec![3 * 86_400]);
    assert_eq!(step(Value::scalar(Arc::new(seconds))), Some(3.0));
    assert_eq!(step(step_of(DAY_MS / 2)), Some(1.0));
}

/// A slider of a selection over dates writes the ends of its range as dates, and shows the date of
/// its clause.
#[test]
fn a_slider_over_dates_writes_a_clause_of_dates() {
    let at_least =
        Widget::slider(date_slider(series_dates()).step(step_of(7 * DAY_MS))).key("from");
    let week = Widget::slider(
        SliderWidget::new(
            SelectionTarget::new("filter", "date"),
            WidgetDomain::summary(series_dates()),
        )
        .comparison(SliderComparison::Equal)
        .step(step_of(7 * DAY_MS)),
    )
    .key("week");
    let chart = series_with(None, vec![at_least, week]);
    let (mut evaluator, widgets, warnings) = widgets_of(&chart);
    assert!(warnings.is_empty(), "{warnings:#?}");
    let [from, week] = &widgets[..] else {
        panic!("two widgets: {widgets:#?}");
    };
    let first = f64::from(FIRST_DAY);
    // Without a clause, the thumb stands at the start of the dates, which is its clear state.
    assert_eq!(evaluator.widget_value(from), WidgetValue::Number(first));
    assert!(from.clause_for(&WidgetValue::Number(first)).is_none());

    // The thumb two steps along writes the date 14 days after the first, and no high end.
    let moved = WidgetValue::Number(first + 14.0);
    let written = evaluator.write_widget(from, &moved);
    assert_eq!(written, Some(Written::Selection("filter".to_string())));
    evaluator.write_widget(week, &WidgetValue::Number(first + 28.0));
    let clauses = evaluator.selections()["filter"].clauses.clone();
    let ends_of = |widget: &EvaluatedWidget| {
        let clause = (clauses.iter().find(|clause| clause.owner == widget.owner())).unwrap();
        let [StateCondition::Range {
            ends, exclude_end, ..
        }] = &clause.conditions[..]
        else {
            panic!("a range: {clause:?}");
        };
        (ends.clone(), *exclude_end)
    };
    let (ends, exclude_end) = ends_of(from);
    assert_eq!(
        ends.as_ref(),
        &Date32Array::from(vec![Some(FIRST_DAY + 14), None]) as &dyn Array
    );
    assert!(!exclude_end);
    // An `equal` slider writes the bin of its step, without its end.
    let (ends, exclude_end) = ends_of(week);
    assert_eq!(
        ends.as_ref(),
        &Date32Array::from(vec![FIRST_DAY + 28, FIRST_DAY + 35]) as &dyn Array
    );
    assert!(exclude_end);

    // The widgets show the dates of their clauses, and the clauses match the rows of their dates.
    assert_eq!(evaluator.widget_value(from), moved);
    assert_eq!(
        evaluator.widget_value(week),
        WidgetValue::Number(first + 28.0)
    );
    let dates = series().column_by_name("date").unwrap().clone();
    let matched = |widget: &EvaluatedWidget| {
        let clause = (clauses.iter().find(|clause| clause.owner == widget.owner())).unwrap();
        let mask = (clause.conditions[0].matches(std::slice::from_ref(&dates))).unwrap();
        mask.true_count()
    };
    // Each of the three series has a date every 30 days: 12 dates, of which the first is before
    // the range of `from`, and one, 30 days after the first, is in the week of `week`.
    assert_eq!(matched(from), 33);
    assert_eq!(matched(week), 3);

    // A thumb without a step stands at the nearest date: less than half a day from the start of
    // the dates is the start, the clear state, and more is the next day.
    let free = Widget::slider(date_slider(series_dates()));
    let (_, widgets, _) = widgets_of(&series_with(None, vec![free]));
    let free = &widgets[0];
    assert!(free.clause_for(&WidgetValue::Number(first + 0.3)).is_none());
    let clause = free.clause_for(&WidgetValue::Number(first + 0.6));
    let Some([StateCondition::Range { ends, .. }]) =
        clause.as_ref().map(|clause| &clause.conditions[..])
    else {
        panic!("a range: {clause:?}");
    };
    assert_eq!(
        ends.as_ref(),
        &Date32Array::from(vec![Some(FIRST_DAY + 1), None]) as &dyn Array
    );

    // An initial clause of dates gives the slider its first value.
    let clause = Clause::new([Condition::range(
        ValueRange::new("date").low(Value::scalar(days(&[FIRST_DAY + 70]))),
    )])
    .owner("from");
    let symbols = CartesianLayer::symbol(series(), SymbolMark::builder().x("date").y("value"));
    let from = Widget::slider(date_slider(series_dates()).step(step_of(7 * DAY_MS))).key("from");
    let chart = Chart::builder(Plot::cartesian([symbols]).widgets([from]))
        .datetime_format_syntax("d3")
        .selections([Selection::new("filter", SelectionResolution::Intersect).initial([clause])])
        .build()
        .unwrap();
    let (evaluator, widgets, _) = widgets_of(&chart);
    assert_eq!(
        evaluator.widget_value(&widgets[0]),
        WidgetValue::Number(first + 70.0)
    );
}

/// The readout of a slider over dates shows the date of its thumb through its pattern, and without
/// a pattern in the default format of the label engine, as an axis of a time scale labels its
/// ticks.
#[test]
fn the_readout_of_a_slider_over_dates_shows_its_date() {
    let clause = |key: &str| {
        Clause::new([Condition::range(
            ValueRange::new("date").low(Value::scalar(days(&[FIRST_DAY + 70]))),
        )])
        .owner(key)
    };
    let patterned = Widget::slider(
        date_slider(series_dates())
            .step(step_of(7 * DAY_MS))
            .readout(Labels::builder().format("%Y-%m-%d")),
    )
    .key("patterned");
    let default =
        Widget::slider(date_slider(series_dates()).step(step_of(7 * DAY_MS))).key("default");
    let symbols = CartesianLayer::symbol(series(), SymbolMark::builder().x("date").y("value"));
    let chart = Chart::builder(Plot::cartesian([symbols]).widgets([patterned, default]))
        .datetime_format_syntax("d3")
        .selections([Selection::new("filter", SelectionResolution::Intersect)
            .initial([clause("patterned"), clause("default")])])
        .build()
        .unwrap();
    let evaluated = evaluate(&chart, [480.0, 360.0]);
    assert!(evaluated.warnings.is_empty(), "{:#?}", evaluated.warnings);
    let texts = scene_texts(&evaluated.scene.marks);
    // 70 days after the first of January of 2020 is the eleventh of March, a Wednesday.
    assert!(texts.iter().any(|text| text == "2020-03-11"), "{texts:?}");
    assert!(texts.iter().any(|text| text == "Wed 11"), "{texts:?}");
}

/// A slider of a variable over dates, from a summary of dates, sets a date.
#[test]
fn a_slider_of_a_variable_over_dates_sets_a_date() {
    let summary = WidgetSummaryDomain::new(Value::list(days(&[LAST_DAY, FIRST_DAY, FIRST_DAY])));
    let slider = SliderWidget::new(WidgetTarget::variable("at"), WidgetDomain::summary(summary))
        .step(step_of(DAY_MS))
        .readout(Labels::builder().format("%Y-%m-%d"));
    let chart = Chart::builder(WidgetNode::new(Widget::slider(slider)))
        .datetime_format_syntax("d3")
        .variables([Variable::new("at", Value::scalar(days(&[FIRST_DAY + 10])))])
        .build()
        .unwrap();
    let mut evaluator = evaluator(&chart);
    let evaluated = evaluator.evaluate(&host([300.0, 100.0])).unwrap();
    assert!(evaluated.warnings.is_empty(), "{:#?}", evaluated.warnings);
    let widget = &evaluated.widgets[0];
    let first = f64::from(FIRST_DAY);
    assert_eq!(extent(widget), [first, f64::from(LAST_DAY)]);
    assert_eq!(
        evaluator.widget_value(widget),
        WidgetValue::Number(first + 10.0)
    );
    let texts = scene_texts(&evaluated.scene.marks);
    assert!(texts.iter().any(|text| text == "2020-01-11"), "{texts:?}");

    let written = evaluator.write_widget(widget, &WidgetValue::Number(first + 45.0));
    assert_eq!(written, Some(Written::Variable("at".to_string())));
    assert_eq!(
        evaluator.variables()["at"].as_ref(),
        &Date32Array::from(vec![FIRST_DAY + 45]) as &dyn Array
    );
    assert_eq!(
        evaluator.widget_value(widget),
        WidgetValue::Number(first + 45.0)
    );
}

/// A slider over the dates of a `Date64` runs over their milliseconds, and sets a `Date64`.
#[test]
fn a_slider_over_dates_of_milliseconds_runs_over_their_milliseconds() {
    use arrow::array::Date64Array;

    let date = |day: i32| i64::from(day) * DAY_MS;
    let dates = |days: &[i32]| -> ArrayRef {
        Arc::new(Date64Array::from_iter_values(
            days.iter().map(|day| date(*day)),
        ))
    };
    let summary = WidgetSummaryDomain::new(Value::list(dates(&[FIRST_DAY, LAST_DAY])));
    let slider = SliderWidget::new(WidgetTarget::variable("at"), WidgetDomain::summary(summary))
        .step(step_of(DAY_MS));
    let chart = Chart::builder(WidgetNode::new(Widget::slider(slider)))
        .datetime_format_syntax("d3")
        .variables([Variable::new("at", Value::scalar(dates(&[FIRST_DAY + 10])))])
        .build()
        .unwrap();
    let mut evaluator = evaluator(&chart);
    let evaluated = evaluator.evaluate(&host([300.0, 100.0])).unwrap();
    assert!(evaluated.warnings.is_empty(), "{:#?}", evaluated.warnings);
    let widget = &evaluated.widgets[0];
    let WidgetSpec::Slider {
        domain,
        step,
        data_type,
        ..
    } = &widget.spec
    else {
        panic!("a slider: {:?}", widget.spec);
    };
    assert_eq!(*domain, [date(FIRST_DAY) as f64, date(LAST_DAY) as f64]);
    assert_eq!(*step, Some(DAY_MS as f64));
    assert_eq!(data_type, &DataType::Date64);
    assert_eq!(
        evaluator.widget_value(widget),
        WidgetValue::Number(date(FIRST_DAY + 10) as f64)
    );
    evaluator.write_widget(widget, &WidgetValue::Number(date(FIRST_DAY + 45) as f64));
    assert_eq!(
        evaluator.variables()["at"].as_ref(),
        dates(&[FIRST_DAY + 45]).as_ref()
    );
}

const HOUR_MS: i64 = 3_600_000;

/// 48 readings, one each hour from the start of the first of January of 2020, as timestamps of
/// milliseconds.
fn readings() -> RecordBatch {
    let start = i64::from(FIRST_DAY) * DAY_MS;
    let at =
        TimestampMillisecondArray::from_iter_values((0..48).map(|hour| start + hour * HOUR_MS));
    let level = Float64Array::from_iter_values((0..48).map(|hour| f64::from(hour % 7)));
    RecordBatch::try_from_iter([
        ("at", Arc::new(at) as ArrayRef),
        ("level", Arc::new(level) as ArrayRef),
    ])
    .unwrap()
}

/// A range slider of a selection over timestamps runs over the units of its values, steps by a
/// duration, and writes the ends of its range as timestamps.
#[test]
fn a_range_slider_over_timestamps_writes_a_range_of_timestamps() {
    let slider = Widget::range_slider(
        RangeSliderWidget::new(
            SelectionTarget::new("filter", "at"),
            WidgetDomain::summary(summary_of(&readings(), "at")),
        )
        .step(step_of(HOUR_MS))
        .readout(Labels::builder().format("%m-%d %H:%M")),
    );
    let chart = chart_of(readings(), ["at", "level"], None, vec![slider]);
    let mut evaluator = evaluator(&chart);
    let evaluated = evaluator.evaluate(&host([480.0, 360.0])).unwrap();
    assert!(evaluated.warnings.is_empty(), "{:#?}", evaluated.warnings);
    let widget = &evaluated.widgets[0];
    let start = (i64::from(FIRST_DAY) * DAY_MS) as f64;
    let hour = HOUR_MS as f64;
    let WidgetSpec::RangeSlider {
        domain,
        step,
        data_type,
        ..
    } = &widget.spec
    else {
        panic!("a range slider: {:?}", widget.spec);
    };
    assert_eq!(*domain, [start, start + 47.0 * hour]);
    assert_eq!(*step, Some(hour));
    assert_eq!(data_type, &DataType::Timestamp(TimeUnit::Millisecond, None));
    // Both thumbs at the ends are the clear state, and the readout shows both ends.
    let whole = WidgetValue::Range(*domain);
    assert_eq!(evaluator.widget_value(widget), whole);
    assert!(widget.clause_for(&whole).is_none());
    let texts = scene_texts(&evaluated.scene.marks);
    assert!(
        texts
            .iter()
            .any(|text| text.contains("01-01 00:00") && text.contains("01-02 23:00")),
        "{texts:?}"
    );

    let range = WidgetValue::Range([start + 6.0 * hour, start + 12.0 * hour]);
    evaluator.write_widget(widget, &range);
    let clauses = &evaluator.selections()["filter"].clauses;
    let [StateCondition::Range { ends, .. }] = &clauses[0].conditions[..] else {
        panic!("a range: {clauses:?}");
    };
    let expected = [6, 12].map(|hours| i64::from(FIRST_DAY) * DAY_MS + hours * HOUR_MS);
    assert_eq!(
        ends.as_ref(),
        &TimestampMillisecondArray::from(expected.to_vec()) as &dyn Array
    );
    assert_eq!(evaluator.widget_value(widget), range);
    // The range holds the seven readings from 6 hours to 12 hours, with both ends.
    let at = readings().column_by_name("at").unwrap().clone();
    let mask = clauses[0].conditions[0].matches(&[at]).unwrap();
    assert_eq!(mask.true_count(), 7);
}

/// A range slider of a variable over timestamps with a timezone sets a struct of timestamps.
#[test]
fn a_range_slider_of_a_variable_over_timestamps_sets_timestamps() {
    let zoned = |values: Vec<i64>| -> ArrayRef {
        Arc::new(TimestampMicrosecondArray::from(values).with_timezone("UTC"))
    };
    let data_type = DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into()));
    let hour = HOUR_MS * 1000;
    let first = StructArray::from(vec![
        (
            Arc::new(Field::new("low", data_type.clone(), true)),
            zoned(vec![2 * hour]),
        ),
        (
            Arc::new(Field::new("high", data_type.clone(), true)),
            zoned(vec![20 * hour]),
        ),
    ]);
    let slider = RangeSliderWidget::new(
        WidgetTarget::variable("span"),
        WidgetDomain::summary(WidgetSummaryDomain::new(Value::list(zoned(vec![
            0,
            24 * hour,
        ])))),
    )
    .step(step_of(HOUR_MS));
    let chart = Chart::builder(WidgetNode::new(Widget::range_slider(slider)))
        .datetime_format_syntax("d3")
        .variables([Variable::new("span", Value::scalar(Arc::new(first)))])
        .build()
        .unwrap();
    let mut evaluator = evaluator(&chart);
    let evaluated = evaluator.evaluate(&host([300.0, 100.0])).unwrap();
    assert!(evaluated.warnings.is_empty(), "{:#?}", evaluated.warnings);
    let widget = &evaluated.widgets[0];
    let hours = |hours: i64| (hours * hour) as f64;
    assert_eq!(extent(widget), [0.0, hours(24)]);
    assert_eq!(
        evaluator.widget_value(widget),
        WidgetValue::Range([hours(2), hours(20)])
    );
    let WidgetSpec::RangeSlider { step, .. } = &widget.spec else {
        panic!("a range slider");
    };
    assert_eq!(*step, Some(hours(1)));

    evaluator.write_widget(widget, &WidgetValue::Range([hours(5), hours(9)]));
    let span = evaluator.variables()["span"].as_struct();
    let end = |name: &str| span.column_by_name(name).unwrap().clone();
    assert_eq!(end("low").as_ref(), zoned(vec![5 * hour]).as_ref());
    assert_eq!(end("high").as_ref(), zoned(vec![9 * hour]).as_ref());
}

// ---------------------------------------------------------------------------------------------
// Images

/// A slider over dates above its plot, with the date of its clause in its readout, and a range
/// slider over the same dates, whose readout shows both ends in the default format.
#[test]
fn a_slider_and_a_range_slider_over_dates_draw_their_dates() {
    let from = Widget::slider(
        date_slider(series_dates())
            .step(step_of(7 * DAY_MS))
            .readout(Labels::builder().format("%b %d, %Y")),
    )
    .key("from")
    .title("From");
    let between = Widget::range_slider(
        RangeSliderWidget::new(
            SelectionTarget::new("filter", "date"),
            WidgetDomain::summary(series_dates()),
        )
        .step(step_of(DAY_MS)),
    )
    .key("between")
    .title("Between");
    let low = |day: i32| ValueRange::new("date").low(Value::scalar(days(&[day])));
    let clauses = [
        Clause::new([Condition::range(low(FIRST_DAY + 105))]).owner("from"),
        Clause::new([Condition::range(
            low(FIRST_DAY + 45).high(Value::scalar(days(&[FIRST_DAY + 200]))),
        )])
        .owner("between"),
    ];
    let lines = CartesianLayer::line(
        series(),
        LineMark::builder().x("date").y("value").color("symbol"),
    );
    let chart = Chart::builder(Plot::cartesian([lines]).widgets([from, between]))
        .number_format_syntax("d3")
        .datetime_format_syntax("d3")
        .selections([Selection::new("filter", SelectionResolution::Intersect).initial(clauses)])
        .build()
        .unwrap();
    let evaluated = render(&chart, [480.0, 320.0], "widget-date-slider");
    assert!(evaluated.warnings.is_empty(), "{:#?}", evaluated.warnings);
    let [from, between] = &evaluated.widgets[..] else {
        panic!("two widgets: {:#?}", evaluated.widgets);
    };
    let evaluator = evaluator(&chart);
    let first = f64::from(FIRST_DAY);
    assert_eq!(
        evaluator.widget_value(from),
        WidgetValue::Number(first + 105.0)
    );
    assert_eq!(
        evaluator.widget_value(between),
        WidgetValue::Range([first + 45.0, first + 200.0])
    );
    let texts = scene_texts(&evaluated.scene.marks);
    assert!(texts.iter().any(|text| text == "Apr 15, 2020"), "{texts:?}");
}

/// A radio group whose items sort descending, beside its plot.
#[test]
fn a_radio_group_lists_its_items_in_descending_order() {
    let radio = Widget::radio(
        RadioWidget::new(
            SelectionTarget::new("filter", "origin"),
            WidgetDomain::summary(
                summary_of(&cars_dataset(), "origin").direction(CategorySort::Descending),
            ),
        )
        .clear_label("All"),
    )
    .key("origin")
    .orient(Side::Right);
    let clause =
        Clause::new([Condition::set([SetColumn::new("origin", ["Japan"])])]).owner("origin");
    let symbols = CartesianLayer::symbol(
        cars_dataset(),
        SymbolMark::builder().x("weight").y("mpg").color("origin"),
    );
    let chart = Chart::builder(Plot::cartesian([symbols]).widgets([radio]))
        .number_format_syntax("d3")
        .datetime_format_syntax("d3")
        .selections([Selection::new("filter", SelectionResolution::Intersect).initial([clause])])
        .build()
        .unwrap();
    let evaluated = render(&chart, [480.0, 320.0], "widget-radio-descending");
    assert!(evaluated.warnings.is_empty(), "{:#?}", evaluated.warnings);
    let [radio] = &evaluated.widgets[..] else {
        panic!("one widget: {:#?}", evaluated.widgets);
    };
    assert_eq!(labels(radio), ["USA", "Japan", "Europe"]);
    // The clause of Japan chooses the second item.
    assert_eq!(
        evaluator(&chart).widget_value(radio),
        WidgetValue::Item(Some(1))
    );
}
