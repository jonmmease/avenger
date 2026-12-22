//! The widgets of the movies: where they stand at two window sizes, and a click on a genre that
//! keeps its movies and reports its clause.

use std::{sync::Mutex, time::Duration};

use avenger_chart_app::ChartAppState;
use avenger_common::time::Instant;
use avenger_eventstream::window::{
    ElementState, MouseButton, WindowCursorMoved, WindowEvent, WindowMouseInput,
};
use avenger_scenegraph::marks::mark::SceneMark;

use super::*;

type App = avenger_app::app::AvengerApp<ChartAppState>;

/// The app of the chart at `size`, with each settled change's clauses in `heard`.
async fn app(size: [f32; 2], heard: Arc<Mutex<Vec<Vec<String>>>>) -> App {
    movie_app(size, move |clauses| heard.lock().unwrap().push(clauses))
        .build()
        .await
        .unwrap()
        .with_runtime(tokio::runtime::Handle::current())
        .unwrap()
}

/// The opacities of the symbols of the plot `name` of a scene.
fn opacities(marks: &[SceneMark], name: &str) -> Vec<f32> {
    marks
        .iter()
        .flat_map(|mark| match mark {
            SceneMark::Group(group) if group.name == name => (group.marks.iter())
                .filter_map(|mark| match mark {
                    SceneMark::Symbol(symbol) => Some(
                        (symbol.fill.as_vec(symbol.len as usize, None).into_iter())
                            .map(|fill| match fill {
                                avenger_color::ColorOrGradient::Color(color) => color[3],
                                _ => 1.0,
                            })
                            .collect::<Vec<_>>(),
                    ),
                    _ => None,
                })
                .flatten()
                .collect(),
            SceneMark::Group(group) => opacities(&group.marks, name),
            _ => Vec::new(),
        })
        .collect()
}

/// The position of the text `text` among `marks`, inside groups at `origin`.
fn text_in(marks: &[SceneMark], origin: [f32; 2], text: &str) -> Option<[f32; 2]> {
    marks.iter().find_map(|mark| match mark {
        SceneMark::Group(group) => text_in(
            &group.marks,
            [origin[0] + group.origin[0], origin[1] + group.origin[1]],
            text,
        ),
        SceneMark::Text(mark) if mark.text.as_vec(1, None)[0] == text => {
            let [x, y] = [mark.x.as_vec(1, None)[0], mark.y.as_vec(1, None)[0]];
            Some([origin[0] + x, origin[1] + y])
        }
        _ => None,
    })
}

/// The position of the text `text` in the scene of the widgets.
fn text_at(app: &App, text: &str) -> Option<[f32; 2]> {
    let scene = app
        .scene(avenger_chart_app::WIDGET_SCENE)
        .expect("widget scene");
    text_in(&scene.marks, scene.origin, text)
}

/// The rectangle of the widget `key`.
fn rect(app: &App, key: &str) -> [f32; 4] {
    let widget = (app.state().widgets().iter())
        .find(|widget| widget.id == key)
        .unwrap_or_else(|| panic!("the widget {key}"));
    widget.rect
}

#[tokio::test(flavor = "multi_thread")]
async fn the_sliders_share_a_row_above_the_plot_until_the_window_narrows() {
    let wide = app(SIZE, Arc::default()).await;
    let plot = wide.state().plots()[0].rect;
    let (years, rating, genres) = (
        rect(&wide, "years"),
        rect(&wide, "rating"),
        rect(&wide, "genres"),
    );
    assert_eq!(years[1], rating[1], "{years:?} {rating:?}");
    assert!(rating[0] >= years[0] + years[2], "{years:?} {rating:?}");
    assert!(years[1] + years[3] <= plot[1], "{years:?} {plot:?}");
    // The leaf of the genres stands right of the plot, at its width, with its items in a column.
    assert!(genres[0] >= plot[0] + plot[2], "{genres:?} {plot:?}");
    assert_eq!(genres[2], GENRES_WIDTH as f32);
    let (action, drama) = (text_at(&wide, "Action"), text_at(&wide, "Drama"));
    assert!(
        drama.unwrap()[1] > action.unwrap()[1],
        "{action:?} {drama:?}"
    );

    // A narrow window puts the rating on a row above the years.
    let narrow = app([480.0, 640.0], Arc::default()).await;
    let (years, rating) = (rect(&narrow, "years"), rect(&narrow, "rating"));
    assert!(rating[1] + rating[3] <= years[1], "{years:?} {rating:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_click_on_a_genre_keeps_its_movies_and_reports_its_clause() {
    let heard = Arc::new(Mutex::new(Vec::new()));
    let mut app = app(SIZE, heard.clone()).await;
    let before = opacities(
        &app.scene(avenger_chart_app::CHART_SCENE).unwrap().marks,
        "movies",
    );
    assert!(before.iter().all(|opacity| *opacity > 0.5), "{before:?}");

    let at = text_at(&app, "Drama").expect("the label of Drama");
    let events = [
        WindowEvent::CursorMoved(WindowCursorMoved { position: at }),
        WindowEvent::MouseInput(WindowMouseInput {
            state: ElementState::Pressed,
            button: MouseButton::Left,
        }),
        WindowEvent::MouseInput(WindowMouseInput {
            state: ElementState::Released,
            button: MouseButton::Left,
        }),
    ];
    for event in events {
        std::thread::sleep(Duration::from_millis(10));
        app.update(&event, Instant::now()).await;
    }
    for _ in 0..100 {
        app.refresh().await;
        if !app.state().evaluator().selections()[FILTER]
            .clauses
            .is_empty()
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // Only dramas stay bright after the first click.
    let after = opacities(
        &app.scene(avenger_chart_app::CHART_SCENE).unwrap().marks,
        "movies",
    );
    assert!(after.iter().any(|opacity| *opacity < 0.1), "{after:?}");
    assert!(after.iter().any(|opacity| *opacity > 0.5), "{after:?}");
    let heard = heard.lock().unwrap();
    assert_eq!(heard.as_slice(), [vec!["genre in [Drama]".to_string()]]);
}

#[test]
fn toggling_years_preserves_the_range_and_the_other_filters() {
    use arrow::array::{StringArray, StructArray};
    let span = StructArray::from(
        vec![("low", 1990.0), ("high", 2010.0)]
            .into_iter()
            .map(|(name, value)| {
                (
                    Arc::new(Field::new(name, DataType::Float64, true)),
                    Arc::new(Float64Array::from(vec![value])) as ArrayRef,
                )
            })
            .collect::<Vec<_>>(),
    );
    let mut values = BTreeMap::<String, ArrayRef>::new();
    let list = |items: Vec<&str>| avenger_chart::list_value(Arc::new(StringArray::from(items)));
    let all = list(vec!["years", "rating", "genres"]);
    values.insert("enabled".into(), all.clone());
    values.insert("years".into(), Arc::new(span));
    values.insert("rating".into(), Arc::new(Float64Array::from(vec![7.0])));
    values.insert("genres".into(), list(vec!["Drama"]));
    assert_eq!(filters(&values).len(), 3);
    values.insert("enabled".into(), list(vec!["rating", "genres"]));
    let remaining = filters(&values);
    assert_eq!(
        remaining
            .iter()
            .map(|c| c.owner.as_str())
            .collect::<Vec<_>>(),
        ["rating_filter", "genre_filter"]
    );

    values.insert("enabled".into(), all);
    let restored = filters(&values);
    let years = restored.iter().find(|c| c.owner == "year_filter").unwrap();
    let Condition::Range { ends, .. } = &years.conditions[0] else {
        panic!("expected a year range");
    };
    assert_eq!(ends.as_ref(), &Float64Array::from(vec![1990.0, 2010.0]));
}
