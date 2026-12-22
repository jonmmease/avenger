use std::ops::Range;
use std::path::PathBuf;

#[cfg(feature = "winit_support")]
mod winit;

/// Native window events, in logical coordinates
#[derive(Debug, Clone, PartialEq)]
pub enum WindowEvent {
    WindowResize(WindowResizeEvent),
    WindowMoved(WindowMovedEvent),
    WindowFocused(bool),
    WindowCloseRequested,
    MouseInput(WindowMouseInput),
    /// The host canceled a pointer gesture without moving keyboard focus.
    MouseCancel,
    CursorMoved(WindowCursorMoved),
    CursorEntered,
    CursorLeft,
    MouseWheel(WindowMouseWheel),
    KeyboardInput(WindowKeyboardInput),
    /// Text that the user pasted from the clipboard.
    Paste(String),
    /// Text that an input method composed from key presses, such as `é` from Option+E and E
    /// on macOS. The host lets input methods compose only while a text entry has focus.
    Composed(String),
    /// Text that an input method is still composing, such as the accent after Option+E.
    Composing(WindowComposing),
    Touch(WindowTouch),
    FileChanged(WindowFileChangedEvent),
}

impl WindowEvent {
    pub fn position(&self) -> Option<[f32; 2]> {
        match self {
            Self::CursorMoved(event) => Some(event.position),
            Self::Touch(event) => Some(event.position),
            _ => None,
        }
    }

    pub fn skip_if_render_pending(&self) -> bool {
        !matches!(
            self,
            Self::MouseInput(_) | Self::MouseCancel
                | Self::KeyboardInput(_)
                | Self::Paste(_)
                | Self::Composed(_)
                | Self::Composing(_)
                | Self::FileChanged(_)
                // No later event replaces the pointer's leaving.
                | Self::CursorLeft
                // A lost focus cancels a press.
                | Self::WindowFocused(_)
                // The scene must match the window's last size.
                | Self::WindowResize(_)
        )
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct WindowResizeEvent {
    pub size: [f32; 2],
}

#[derive(Debug, Clone, PartialEq)]
pub struct WindowMovedEvent {
    pub position: [i32; 2],
}

#[derive(Debug, Clone, PartialEq)]
pub struct WindowMouseInput {
    pub state: ElementState,
    pub button: MouseButton,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WindowCursorMoved {
    pub position: [f32; 2],
}

#[derive(Debug, Clone, PartialEq)]
pub struct WindowMouseWheel {
    pub delta: MouseScrollDelta,
}

/// Text that an input method is still composing, which replaces the text that it composed before.
/// Empty text ends the composition, as the input method commits or cancels it.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowComposing {
    pub text: String,
    /// The input method's cursor in `text`, as a byte range, or `None` to hide the caret.
    pub cursor: Option<Range<usize>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WindowKeyboardInput {
    /// Host key code, independent of modifiers and keyboard layout.
    pub physical: Option<std::sync::Arc<str>>,
    /// True only for a repeated keydown reported by the host.
    pub repeat: bool,
    pub key: Key,
    pub state: ElementState,
    /// The text that a key press types, such as `é` after a dead key, or `None` for a key that
    /// types nothing, such as an arrow key, and for a release.
    pub text: Option<String>,
}

/// Match a repeat or release to its press without changing the key reported to SQL.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum KeyId {
    Physical(std::sync::Arc<str>),
    Logical(Key),
}

impl WindowKeyboardInput {
    pub(crate) fn id(&self) -> KeyId {
        match &self.physical {
            Some(code) => KeyId::Physical(code.clone()),
            None => KeyId::Logical(match self.key {
                Key::Character(c) => Key::Character(c.to_ascii_lowercase()),
                other => other,
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct WindowTouch {
    pub phase: TouchPhase,
    pub position: [f32; 2],
}

#[derive(Debug, Hash, Eq, PartialEq, Clone, Copy)]
pub enum Key {
    Named(NamedKey),
    Character(char),
}

#[derive(Debug, Hash, Eq, PartialEq, Clone, Copy)]
pub enum NamedKey {
    // Function keys
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    // Navigation
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    ArrowUp,
    End,
    Home,
    PageDown,
    PageUp,
    // UI control
    Backspace,
    Delete,
    Enter,
    Escape,
    Tab,
    Space,
    // Modifiers
    Alt,
    CapsLock,
    Control,
    Shift,
    Super,

    // Media
    MediaPlayPause,
    MediaStop,
    MediaTrackNext,
    MediaTrackPrevious,
    // Volume
    AudioVolumeDown,
    AudioVolumeMute,
    AudioVolumeUp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TouchPhase {
    Started,
    Moved,
    Ended,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElementState {
    Pressed,
    Released,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
    Other(u16),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MouseScrollDelta {
    LineDelta(f32, f32),
    PixelDelta(f64, f64),
}

impl MouseScrollDelta {
    /// One wheel line in logical pixels.
    pub const PIXELS_PER_NOTCH: f64 = 100.0;

    /// Horizontal and vertical travel in notches. Positive deltas move content right and down.
    pub fn notches(self) -> [f64; 2] {
        match self {
            Self::LineDelta(x, y) => [f64::from(x), f64::from(y)],
            Self::PixelDelta(x, y) => [x / Self::PIXELS_PER_NOTCH, y / Self::PIXELS_PER_NOTCH],
        }
    }
}

/// Event for file system changes
#[derive(Debug, Clone, PartialEq)]
pub struct WindowFileChangedEvent {
    /// Path to the file that changed
    pub file_path: PathBuf,
    /// Error message if the file couldn't be read
    pub error: Option<String>,
}
