//! Tests for the controlled `Layout.text_input` primitive operating on `KeyboardFocus::Instance`.

mod support;

use avenger_app::app::AvengerApp;
use avenger_chart::{
    events::{types, Event},
    proto::{Layout, TextInput},
    Chart,
};
use avenger_chart_app::ChartAppState;
use avenger_eventstream::window::{ElementState, Key, NamedKey, WindowEvent, WindowKeyboardInput};

use support::*;

async fn capturing(chart: Chart) -> AvengerApp<ChartAppState> {
    let (mut app, updates, _) = app(chart).await;
    updates.capture_events(true);
    app.refresh().await;
    app
}

fn text_key(ch: char) -> WindowEvent {
    WindowEvent::KeyboardInput(WindowKeyboardInput {
        physical: None,
        repeat: false,
        key: Key::Character(ch),
        state: ElementState::Pressed,
        text: Some(ch.to_string()),
    })
}

fn named_key(key: NamedKey, repeat: bool) -> WindowEvent {
    WindowEvent::KeyboardInput(WindowKeyboardInput {
        physical: None,
        repeat,
        key: Key::Named(key),
        state: ElementState::Pressed,
        text: None,
    })
}

fn text_input_chart(spec: TextInput) -> Chart {
    let field = Layout::builder()
        .id("q")
        .classes(["text-input"])
        .interactive(true)
        .text_input(spec);
    Chart::builder(field).build().unwrap()
}

fn semantic_events(
    app: &mut AvengerApp<ChartAppState>,
) -> Vec<(String, Option<String>, Option<String>)> {
    app.state_mut()
        .take_events()
        .into_iter()
        .filter(|e: &Event| matches!(e.ty.as_str(), types::INPUT | types::SUBMIT))
        .map(|e| (e.ty, e.mark_id, e.key_texts.into_iter().next().flatten()))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn controlled_text_input_edits_pastes_and_submits() {
    let chart = text_input_chart(TextInput {
        value: "".into(),
        placeholder: "Search".into(),
        submit: false,
        clear_on_submit: false,
        autofocus: false,
        disabled: false,
    });
    let mut app = capturing(chart).await;

    // Tab focuses the Layout.text_input as an Instance stop with KeyUse::Text.
    send(
        &mut app,
        [
            WindowEvent::WindowFocused(true),
            named_key(NamedKey::Tab, false),
        ],
    )
    .await;
    assert!(app.state().kept_keys().text_input);
    let _ = app.state_mut().take_events();

    // Typing emits semantic INPUT rows; Backspace edits; Paste normalizes newlines.
    send(
        &mut app,
        [
            text_key('h'),
            text_key('i'),
            named_key(NamedKey::Backspace, false),
            WindowEvent::Paste("ey\nthere".into()),
            named_key(NamedKey::Enter, false),
            named_key(NamedKey::Enter, true),
        ],
    )
    .await;

    let rows = semantic_events(&mut app);
    assert_eq!(
        rows,
        vec![
            (types::INPUT.into(), Some("q".into()), Some("h".into())),
            (types::INPUT.into(), Some("q".into()), Some("hi".into())),
            (types::INPUT.into(), Some("q".into()), Some("h".into())),
            (
                types::INPUT.into(),
                Some("q".into()),
                Some("hey there".into()),
            ),
            (
                types::SUBMIT.into(),
                Some("q".into()),
                Some("hey there".into()),
            ),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn submit_mode_defers_edits_reverts_on_escape_and_clears_on_submit() {
    let chart = text_input_chart(TextInput {
        value: "base".into(),
        placeholder: "".into(),
        submit: true,
        clear_on_submit: true,
        autofocus: false,
        disabled: false,
    });
    let mut app = capturing(chart).await;

    send(
        &mut app,
        [
            WindowEvent::WindowFocused(true),
            named_key(NamedKey::Tab, false),
        ],
    )
    .await;
    let _ = app.state_mut().take_events();

    // Tab selects all; typing replaces "base" with "x", Escape reverts to "base".
    send(
        &mut app,
        [
            text_key('x'),
            named_key(NamedKey::Escape, false),
            named_key(NamedKey::Enter, false),
        ],
    )
    .await;
    assert_eq!(
        semantic_events(&mut app),
        vec![(types::SUBMIT.into(), Some("q".into()), Some("base".into()))]
    );

    // clear_on_submit cleared the draft after Enter; pressing Enter again submits "".
    send(&mut app, [named_key(NamedKey::Enter, false)]).await;
    assert_eq!(
        semantic_events(&mut app),
        vec![(types::SUBMIT.into(), Some("q".into()), Some("".into()))]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn disabled_text_input_is_not_focusable() {
    let chart = text_input_chart(TextInput {
        value: "locked".into(),
        placeholder: "".into(),
        submit: false,
        clear_on_submit: false,
        autofocus: true,
        disabled: true,
    });
    let mut app = capturing(chart).await;

    send(
        &mut app,
        [
            WindowEvent::WindowFocused(true),
            named_key(NamedKey::Tab, false),
        ],
    )
    .await;
    assert!(!app.state().kept_keys().text_input);

    send(&mut app, [text_key('a')]).await;
    assert!(semantic_events(&mut app).is_empty());
}
