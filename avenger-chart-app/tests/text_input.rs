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

#[tokio::test(flavor = "multi_thread")]
async fn popup_dismiss_emits_no_stale_text_input_before_or_after_next_session() {
    use avenger_chart::proto::{Action, NodeBuilder, TextBox};

    let field = Layout::builder()
        .id("field")
        .classes(["text-input"])
        .interactive(true)
        .text_input(TextInput {
            value: "old".into(),
            placeholder: "".into(),
            submit: false,
            clear_on_submit: false,
            autofocus: true,
            disabled: false,
        });
    let popup = Layout::builder()
        .id("editor")
        .interactive(true)
        .action(Action {
            popup: true,
            disabled: false,
            select_mode: false,
            close_session: None,
        })
        .children([
            NodeBuilder::from(TextBox::new("Edit")),
            NodeBuilder::from(field),
        ]);
    let chart = Chart::builder(popup).build().unwrap();
    let mut app = capturing(chart).await;

    // Focus trigger and open popup session S1.
    send(
        &mut app,
        [
            WindowEvent::WindowFocused(true),
            named_key(NamedKey::Tab, false),
            named_key(NamedKey::Enter, false),
        ],
    )
    .await;
    let opened_1 = app.state_mut().take_events();
    let s1 = opened_1
        .iter()
        .find(|e| e.ty == types::POPUP_OPEN)
        .and_then(|e| e.popup_session.clone())
        .expect("expected popup_open for S1");

    // Type inside S1, then dismiss S1 with Escape, then immediately send stale keys/paste/Enter.
    send(
        &mut app,
        [
            text_key('a'),
            named_key(NamedKey::Escape, false),
            text_key('z'),
            WindowEvent::Paste("stale".into()),
        ],
    )
    .await;
    let first_batch = app.state_mut().take_events();
    let close_idx = first_batch
        .iter()
        .position(|e| e.ty == types::POPUP_CLOSE && e.popup_session.as_deref() == Some(&s1))
        .expect("expected popup_close for S1");
    // No input/submit from S1 may appear after popup_close(S1).
    assert!(
        first_batch[close_idx + 1..]
            .iter()
            .all(|e| !matches!(e.ty.as_str(), types::INPUT | types::SUBMIT)),
        "stale text event after popup_close(S1): {first_batch:?}"
    );

    // Re-open popup as session S2 and type 'b'.
    send(&mut app, [named_key(NamedKey::Enter, false)]).await;
    send(&mut app, [text_key('b')]).await;
    let second_batch = app.state_mut().take_events();
    let open2_idx = second_batch
        .iter()
        .position(|e| e.ty == types::POPUP_OPEN)
        .expect("expected popup_open for S2");
    let s2 = second_batch[open2_idx]
        .popup_session
        .clone()
        .expect("expected session id for S2");
    assert_ne!(s1, s2);
    // Every input/submit after popup_open(S2) must belong to S2, never S1.
    let s2_inputs: Vec<_> = second_batch[open2_idx + 1..]
        .iter()
        .filter(|e| matches!(e.ty.as_str(), types::INPUT | types::SUBMIT))
        .collect();
    assert!(
        !s2_inputs.is_empty(),
        "expected input in S2: {second_batch:?}"
    );
    assert!(
        s2_inputs
            .iter()
            .all(|e| e.popup_session.as_deref() == Some(&s2)),
        "stale session id in S2 inputs: {s2_inputs:?}"
    );
}
