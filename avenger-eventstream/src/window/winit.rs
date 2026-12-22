use super::*;
use ::winit::{
    event::{
        ElementState as WinitElementState, Ime as WinitIme, MouseButton as WinitMouseButton,
        MouseScrollDelta as WinitMouseScrollDelta, TouchPhase as WinitTouchPhase,
        WindowEvent as WinitEvent,
    },
    keyboard::{Key as WinitKey, NamedKey as WinitNamedKey, NativeKeyCode, PhysicalKey},
};

impl WindowEvent {
    /// Convert a winit WindowEvent into an Avenger WindowEvent
    ///
    /// Avenger's window events use logical coordinates, so scale is required for
    /// the conversion.
    pub fn from_winit_event(event: WinitEvent, scale: f32) -> Option<Self> {
        match event {
            WinitEvent::Resized(size) => Some(Self::WindowResize(WindowResizeEvent {
                size: [size.width as f32 / scale, size.height as f32 / scale],
            })),

            WinitEvent::Moved(position) => Some(Self::WindowMoved(WindowMovedEvent {
                position: [
                    (position.x as f32 / scale) as i32,
                    (position.y as f32 / scale) as i32,
                ],
            })),

            WinitEvent::CloseRequested => Some(Self::WindowCloseRequested),

            WinitEvent::Focused(focused) => Some(Self::WindowFocused(focused)),

            WinitEvent::CursorMoved { position, .. } => {
                Some(Self::CursorMoved(WindowCursorMoved {
                    position: [position.x as f32 / scale, position.y as f32 / scale],
                }))
            }

            WinitEvent::CursorEntered { .. } => Some(Self::CursorEntered),

            WinitEvent::CursorLeft { .. } => Some(Self::CursorLeft),

            // A wheel's lines stay lines, and a trackpad's or a browser's pixels stay pixels, in
            // logical units, so a handler can tell them apart.
            WinitEvent::MouseWheel { delta, .. } => Some(Self::MouseWheel(WindowMouseWheel {
                delta: match delta {
                    WinitMouseScrollDelta::LineDelta(x, y) => MouseScrollDelta::LineDelta(x, y),
                    WinitMouseScrollDelta::PixelDelta(pos) => MouseScrollDelta::PixelDelta(
                        pos.x / f64::from(scale),
                        pos.y / f64::from(scale),
                    ),
                },
            })),

            WinitEvent::MouseInput { state, button, .. } => {
                Some(Self::MouseInput(WindowMouseInput {
                    state: match state {
                        WinitElementState::Pressed => ElementState::Pressed,
                        WinitElementState::Released => ElementState::Released,
                    },
                    button: match button {
                        WinitMouseButton::Left => MouseButton::Left,
                        WinitMouseButton::Right => MouseButton::Right,
                        WinitMouseButton::Middle => MouseButton::Middle,
                        WinitMouseButton::Back => MouseButton::Back,
                        WinitMouseButton::Forward => MouseButton::Forward,
                        WinitMouseButton::Other(val) => MouseButton::Other(val),
                    },
                }))
            }

            WinitEvent::KeyboardInput { event, .. } => {
                // Typed text without control characters, which Enter, Tab and Backspace type.
                let text = (event.text.as_ref())
                    .map(|text| text.chars().filter(|c| !c.is_control()).collect::<String>())
                    .filter(|text| !text.is_empty());
                Some(Self::KeyboardInput(WindowKeyboardInput {
                    physical: match event.physical_key {
                        PhysicalKey::Unidentified(NativeKeyCode::Unidentified) => None,
                        code => Some(format!("{code:?}").into()),
                    },
                    repeat: event.repeat,
                    text,
                    state: match event.state {
                        WinitElementState::Pressed => ElementState::Pressed,
                        WinitElementState::Released => ElementState::Released,
                    },
                    key: match event.logical_key {
                        WinitKey::Named(named) => Key::Named(named_key(named)?),
                        WinitKey::Character(c) => {
                            Key::Character(c.as_str().chars().next().unwrap_or('\0'))
                        }
                        _ => return None,
                    },
                }))
            }

            WinitEvent::Ime(WinitIme::Commit(text)) => Some(Self::Composed(text)),
            WinitEvent::Ime(WinitIme::Preedit(text, cursor)) => {
                Some(Self::Composing(WindowComposing {
                    text,
                    cursor: cursor.map(|(start, end)| start..end),
                }))
            }
            // Turning the input method off, as switching the input source does, ends its
            // composition.
            WinitEvent::Ime(WinitIme::Disabled) => Some(Self::Composing(WindowComposing {
                text: String::new(),
                cursor: None,
            })),

            WinitEvent::Touch(touch) => Some(Self::Touch(WindowTouch {
                phase: match touch.phase {
                    WinitTouchPhase::Started => TouchPhase::Started,
                    WinitTouchPhase::Moved => TouchPhase::Moved,
                    WinitTouchPhase::Ended => TouchPhase::Ended,
                    WinitTouchPhase::Cancelled => TouchPhase::Cancelled,
                },
                position: [
                    touch.location.x as f32 / scale,
                    touch.location.y as f32 / scale,
                ],
            })),

            _ => None,
        }
    }
}

fn named_key(key: WinitNamedKey) -> Option<NamedKey> {
    match key {
        // Function keys
        WinitNamedKey::F1 => Some(NamedKey::F1),
        WinitNamedKey::F2 => Some(NamedKey::F2),
        WinitNamedKey::F3 => Some(NamedKey::F3),
        WinitNamedKey::F4 => Some(NamedKey::F4),
        WinitNamedKey::F5 => Some(NamedKey::F5),
        WinitNamedKey::F6 => Some(NamedKey::F6),
        WinitNamedKey::F7 => Some(NamedKey::F7),
        WinitNamedKey::F8 => Some(NamedKey::F8),
        WinitNamedKey::F9 => Some(NamedKey::F9),
        WinitNamedKey::F10 => Some(NamedKey::F10),
        WinitNamedKey::F11 => Some(NamedKey::F11),
        WinitNamedKey::F12 => Some(NamedKey::F12),

        // Navigation
        WinitNamedKey::ArrowDown => Some(NamedKey::ArrowDown),
        WinitNamedKey::ArrowLeft => Some(NamedKey::ArrowLeft),
        WinitNamedKey::ArrowRight => Some(NamedKey::ArrowRight),
        WinitNamedKey::ArrowUp => Some(NamedKey::ArrowUp),
        WinitNamedKey::End => Some(NamedKey::End),
        WinitNamedKey::Home => Some(NamedKey::Home),
        WinitNamedKey::PageDown => Some(NamedKey::PageDown),
        WinitNamedKey::PageUp => Some(NamedKey::PageUp),

        // UI control
        WinitNamedKey::Backspace => Some(NamedKey::Backspace),
        WinitNamedKey::Delete => Some(NamedKey::Delete),
        WinitNamedKey::Enter => Some(NamedKey::Enter),
        WinitNamedKey::Escape => Some(NamedKey::Escape),
        WinitNamedKey::Tab => Some(NamedKey::Tab),
        WinitNamedKey::Space => Some(NamedKey::Space),

        // Modifiers
        WinitNamedKey::Alt => Some(NamedKey::Alt),
        WinitNamedKey::CapsLock => Some(NamedKey::CapsLock),
        WinitNamedKey::Control => Some(NamedKey::Control),
        WinitNamedKey::Shift => Some(NamedKey::Shift),
        WinitNamedKey::Meta => Some(NamedKey::Super),
        WinitNamedKey::Super => Some(NamedKey::Super),

        // Media
        WinitNamedKey::MediaPlayPause => Some(NamedKey::MediaPlayPause),
        WinitNamedKey::MediaStop => Some(NamedKey::MediaStop),
        WinitNamedKey::MediaTrackNext => Some(NamedKey::MediaTrackNext),
        WinitNamedKey::MediaTrackPrevious => Some(NamedKey::MediaTrackPrevious),

        // Volume
        WinitNamedKey::AudioVolumeDown => Some(NamedKey::AudioVolumeDown),
        WinitNamedKey::AudioVolumeMute => Some(NamedKey::AudioVolumeMute),
        WinitNamedKey::AudioVolumeUp => Some(NamedKey::AudioVolumeUp),

        _ => None,
    }
}
